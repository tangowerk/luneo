//! One authentication conversation with polkit's `polkit-agent-helper-1`.
//!
//! The helper (root) runs the PAM stack `polkit-1` for the chosen user and reports success to
//! polkitd itself; we only relay the conversation. Since polkit 126 it is socket-activated
//! (`/run/polkit/agent-helper.socket`: we write the user name and the cookie, one per line);
//! older systems exec the setuid helper with the user name in argv and the cookie on stdin.
//! The helper then writes lines `PAM_PROMPT_ECHO_OFF <text>`, `PAM_PROMPT_ECHO_ON <text>`,
//! `PAM_ERROR_MSG <text>`, `PAM_TEXT_INFO <text>` (text C-escaped) and finally `SUCCESS` or
//! `FAILURE`; each prompt is answered with one line.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

use calloop::channel::Sender;

use crate::pam::Secret;

const SOCKET: &str = "/run/polkit/agent-helper.socket";
const HELPERS: [&str; 2] = ["/usr/lib/polkit-1/polkit-agent-helper-1", "/usr/libexec/polkit-agent-helper-1"];

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Prompt { text: String, echo: bool },
    Info(String),
    Error(String),
    /// The conversation ended: authenticated or not.
    Done(bool),
}

pub struct Session {
    /// Where answers go (socket, or the helper's stdin).
    writer: Box<dyn Write + Send>,
    stream: Option<UnixStream>,
    child: Option<Child>,
}

/// Starts a conversation for `user`; events arrive tagged with `seq`.
/// `socket` overrides the helper socket (demo mode only: tests with a fake helper).
pub fn start(user: &str, cookie: &str, seq: u64, tx: Sender<(u64, Event)>, socket: Option<&str>) -> Result<Session, String> {
    if user.contains('\n') || cookie.contains('\n') {
        return Err("bad user or cookie".into());
    }
    let sock = socket.unwrap_or(SOCKET);
    if std::path::Path::new(sock).exists() {
        match UnixStream::connect(sock) {
            Ok(s) => {
                let mut w = s.try_clone().map_err(|e| e.to_string())?;
                let r = s.try_clone().map_err(|e| e.to_string())?;
                w.write_all(format!("{user}\n{cookie}\n").as_bytes()).map_err(|e| format!("helper socket: {e}"))?;
                read_thread(BufReader::new(r), seq, tx)?;
                return Ok(Session { writer: Box::new(w), stream: Some(s), child: None });
            }
            Err(e) => eprintln!("luneo-polkit: {sock}: {e}; trying the setuid helper"),
        }
    }
    let bin = HELPERS.iter().find(|p| std::path::Path::new(p).exists()).ok_or("polkit-agent-helper-1 not found")?;
    let mut child = Command::new(bin)
        .arg(user)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("{bin}: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("helper: no stdin")?;
    let stdout = child.stdout.take().ok_or("helper: no stdout")?;
    stdin.write_all(format!("{cookie}\n").as_bytes()).map_err(|e| format!("helper: {e}"))?;
    read_thread(BufReader::new(stdout), seq, tx)?;
    Ok(Session { writer: Box::new(stdin), stream: None, child: Some(child) })
}

fn read_thread(mut r: impl BufRead + Send + 'static, seq: u64, tx: Sender<(u64, Event)>) -> Result<(), String> {
    std::thread::Builder::new()
        .name("polkit-helper".into())
        .spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send((seq, Event::Done(false)));
                        return;
                    }
                    Ok(_) => {}
                }
                let ev = parse(line.trim_end_matches('\n'));
                let done = matches!(ev, Event::Done(_));
                if tx.send((seq, ev)).is_err() || done {
                    return;
                }
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One helper line; anything unknown ends the conversation (like polkit's own agent).
pub fn parse(line: &str) -> Event {
    let arg = |p: &str| line.strip_prefix(p).map(unescape);
    if let Some(t) = arg("PAM_PROMPT_ECHO_OFF ") {
        Event::Prompt { text: t, echo: false }
    } else if let Some(t) = arg("PAM_PROMPT_ECHO_ON ") {
        Event::Prompt { text: t, echo: true }
    } else if let Some(t) = arg("PAM_ERROR_MSG ") {
        Event::Error(t)
    } else if let Some(t) = arg("PAM_TEXT_INFO ") {
        Event::Info(t)
    } else if line.starts_with("SUCCESS") {
        Event::Done(true)
    } else {
        if !line.starts_with("FAILURE") {
            eprintln!("luneo-polkit: unexpected helper line");
        }
        Event::Done(false)
    }
}

/// Reverses g_strescape (as g_strcompress does): `\n`, `\t`, `\\`, `\"`, octal `\NNN` …
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        match b[i] {
            b'0'..=b'7' => {
                let mut v: u32 = 0;
                let mut n = 0;
                while n < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    n += 1;
                }
                out.push(v as u8);
                continue;
            }
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(11),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Session {
    /// Answers the pending prompt. The secret goes straight from its buffer to the helper.
    pub fn respond(&mut self, answer: &Secret) -> Result<(), String> {
        self.writer.write_all(answer.bytes()).map_err(|e| e.to_string())?;
        self.writer.write_all(b"\n").map_err(|e| e.to_string())?;
        self.writer.flush().map_err(|e| e.to_string())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(s) = &self.stream {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(parse("PAM_PROMPT_ECHO_OFF Password: "), Event::Prompt { text: "Password: ".into(), echo: false });
        assert_eq!(parse("PAM_TEXT_INFO Place your finger on the reader"), Event::Info("Place your finger on the reader".into()));
        assert_eq!(parse("PAM_ERROR_MSG a\\nb"), Event::Error("a\nb".into()));
        assert_eq!(parse("SUCCESS"), Event::Done(true));
        assert_eq!(parse("FAILURE"), Event::Done(false));
        assert_eq!(parse("garbage"), Event::Done(false));
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape(r#"a\tb\\c\"d\303\244"#), "a\tb\\c\"dä");
        assert_eq!(unescape("trailing\\"), "trailing\\");
    }
}
