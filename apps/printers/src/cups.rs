//! CUPS through its own command line tools (`lpstat` takes about a second, a network printer's options several): what it
//! knows (added queues and the driverless printers it finds on the network), the default printer, options and queue,
//! and the changes. Everything here waits for the tools: the window calls it off its loop.
//!
//! Adding and removing a queue (`lpadmin`) needs CUPS' admin rights, which members of its SystemGroup (wheel on Arch)
//! have over the local socket; the default printer and options are the user's own (`lpoptions`, ~/.cups/lpoptions).
//! `LUNEO_CUPS_BIN` names a directory with fake tools (tests, guest); without it a guest only reads.

use luneo_proto::spawn::command;
use serde_json::{Value, json};

/// A printer CUPS can print to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Printer {
    /// Queue name (`Brother_MFC_L3740CDW_series`).
    pub name: String,
    /// Device URI (`dnssd://…`, `ipp://…`).
    pub uri: String,
    /// A queue added for good; false: one CUPS found on the network and sets up on demand.
    pub added: bool,
    /// idle, printing, stopped.
    pub state: String,
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    /// `queue-N`.
    pub id: String,
    pub printer: String,
    pub user: String,
    pub bytes: u64,
}

/// One printer option the page offers (paper, two-sided, colour, quality).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Opt {
    pub key: String,
    pub choices: Vec<String>,
    pub current: String,
}

/// The options luneo shows, in this order: (CUPS key, label).
pub const OPTION_KEYS: [(&str, &str); 4] =
    [("PageSize", "Paper"), ("Duplex", "Two-sided"), ("ColorModel", "Colour"), ("cupsPrintQuality", "Quality")];

/// What CUPS says.
#[derive(Clone, Debug, Default)]
pub struct Cups {
    /// lpstat exists.
    pub installed: bool,
    /// The scheduler answered.
    pub running: bool,
    pub printers: Vec<Printer>,
    pub jobs: Vec<Job>,
}

/// The directory of the CUPS tools (fake ones from `LUNEO_CUPS_BIN`).
fn fake_dir() -> Option<String> {
    std::env::var("LUNEO_CUPS_BIN").ok().filter(|s| !s.is_empty())
}

fn tool(name: &str) -> String {
    fake_dir().map_or_else(|| name.to_string(), |d| format!("{d}/{name}"))
}

/// A guest desktop without fake tools: the printers are the real ones.
fn guest() -> bool {
    std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0")
}

fn installed() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    fake_dir().is_some() || std::env::split_paths(&path).any(|d| d.join("lpstat").is_file())
}

/// Runs `argv`: whether it succeeded, and what it printed (errors last).
fn output(argv: &[String]) -> Result<(Option<i32>, String), String> {
    let (prog, args) = argv.split_first().ok_or("nothing to run")?;
    let out = command(prog).args(args).env("LC_ALL", "C").stdin(std::process::Stdio::null()).output().map_err(|e| format!("{prog}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    Ok((out.status.code(), text))
}

fn last_line(out: &str, none: &str) -> String {
    out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(none).trim().to_string()
}

/// A printer's name as people read it: `Brother_MFC_L3740CDW_series` → `Brother MFC L3740CDW series`.
pub fn label(name: &str) -> String {
    name.replace('_', " ")
}

/// Parses the four sections of `refresh`'s script (separated by `@@`): `lpstat -r`, `lpstat -l -e`
/// (name, kind, …, uri), `lpstat -p` (states), `lpstat -d` and `lpstat -o`.
pub fn parse(out: &str) -> (bool, Vec<Printer>, Vec<Job>) {
    let parts: Vec<&str> = out.split("@@\n").collect();
    let sec = |i: usize| parts.get(i).copied().unwrap_or("");
    let running = sec(0).lines().any(|l| l.trim() == "scheduler is running");
    let mut printers: Vec<Printer> = Vec::new();
    for l in sec(1).lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        // "NAME permanent ipp://… URI" or "NAME network none dnssd://…".
        if w.len() < 3 || w[0].starts_with("lpstat:") {
            continue;
        }
        let uri = w.iter().rev().find(|x| x.contains("://")).copied().unwrap_or("").to_string();
        printers.push(Printer { name: w[0].into(), uri, added: w[1] == "permanent", state: "idle".into(), default: false });
    }
    for l in sec(2).lines() {
        let Some(rest) = l.strip_prefix("printer ") else { continue };
        let Some((name, st)) = rest.split_once(' ') else { continue };
        let state = if st.starts_with("disabled") {
            "stopped"
        } else if st.starts_with("now printing") {
            "printing"
        } else {
            "idle"
        };
        match printers.iter_mut().find(|p| p.name == name) {
            Some(p) => p.state = state.into(),
            None => printers.push(Printer { name: name.into(), added: true, state: state.into(), ..Default::default() }),
        }
    }
    let default = sec(3).lines().find_map(|l| l.strip_prefix("system default destination: ")).map(str::trim);
    for p in &mut printers {
        p.default = Some(p.name.as_str()) == default;
    }
    let mut jobs = Vec::new();
    for l in sec(4).lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        if w.len() < 3 || w[0].starts_with("lpstat:") {
            continue;
        }
        let Some((printer, n)) = w[0].rsplit_once('-') else { continue };
        if n.parse::<u32>().is_err() {
            continue;
        }
        jobs.push(Job { id: w[0].into(), printer: printer.into(), user: w[1].into(), bytes: w[2].parse().unwrap_or(0) });
    }
    printers.sort_by(|a, b| b.default.cmp(&a.default).then(b.added.cmp(&a.added)).then(a.name.cmp(&b.name)));
    (running, printers, jobs)
}

/// Parses `lpoptions -p X -l` (`Key/Label: a *b c`) to the options luneo shows.
pub fn parse_opts(out: &str) -> Vec<Opt> {
    let mut v = Vec::new();
    for (key, _) in OPTION_KEYS {
        let Some(line) = out.lines().find(|l| l.split('/').next() == Some(key)) else { continue };
        let Some((_, vals)) = line.split_once(": ") else { continue };
        let mut current = String::new();
        let choices: Vec<String> = vals
            .split_whitespace()
            .filter(|c| !c.starts_with("Custom."))
            .map(|c| match c.strip_prefix('*') {
                Some(c) => {
                    current = c.to_string();
                    c.to_string()
                }
                None => c.to_string(),
            })
            .collect();
        if choices.len() > 1 {
            v.push(Opt { key: key.into(), choices, current });
        }
    }
    v
}

/// A choice as people read it.
pub fn choice_label(key: &str, c: &str) -> String {
    match (key, c) {
        ("Duplex", "None") => "off".into(),
        ("Duplex", "DuplexNoTumble") => "long edge".into(),
        ("Duplex", "DuplexTumble") => "short edge".into(),
        ("ColorModel", "RGB" | "CMYK" | "Color") => "colour".into(),
        ("ColorModel", "Gray" | "Grayscale") => "black and white".into(),
        _ => c.replace('.', " "),
    }
}

/// A change luneo makes in CUPS.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Add(String),
    Remove(String),
    Default(String),
    Option(String, String, String),
    TestPage(String),
    Cancel(String),
}

impl Change {
    fn argv(&self, p: Option<&Printer>) -> Result<Vec<String>, String> {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        Ok(match self {
            Change::Add(n) => {
                let uri = p.map(|p| p.uri.clone()).filter(|u| !u.is_empty()).ok_or_else(|| format!("no address known for {n}"))?;
                s(&[&tool("lpadmin"), "-p", n, "-E", "-v", &uri, "-m", "everywhere"])
            }
            Change::Remove(n) => s(&[&tool("lpadmin"), "-x", n]),
            Change::Default(n) => s(&[&tool("lpoptions"), "-d", n]),
            Change::Option(n, k, v) => s(&[&tool("lpoptions"), "-p", n, "-o", &format!("{k}={v}")]),
            Change::TestPage(n) => {
                let page = ["/usr/share/cups/data/testprint", "/usr/share/cups/data/default-testpage.pdf"]
                    .into_iter()
                    .find(|f| std::path::Path::new(f).is_file())
                    .ok_or("CUPS' test page is missing")?;
                s(&[&tool("lp"), "-d", n, "-t", "luneo test page", page])
            }
            Change::Cancel(id) => s(&[&tool("cancel"), id]),
        })
    }

    pub fn describe(&self) -> String {
        match self {
            Change::Add(n) => format!("adding {}", label(n)),
            Change::Remove(n) => format!("removing {}", label(n)),
            Change::Default(n) => format!("{} is the default printer", label(n)),
            Change::Option(n, k, v) => {
                let what = OPTION_KEYS.iter().find(|(key, _)| key == k).map_or(k.as_str(), |(_, l)| l);
                format!("{}: {what} {}", label(n), choice_label(k, v))
            }
            Change::TestPage(n) => format!("test page to {}", label(n)),
            Change::Cancel(id) => format!("cancelling {id}"),
        }
    }
}

/// Reads printers, default and queue.
pub fn read() -> Cups {
    if !installed() {
        return Cups::default();
    }
    let l = tool("lpstat");
    let script = format!("{l} -r; echo @@; {l} -l -e; echo @@; {l} -p; echo @@; {l} -d; echo @@; {l} -o");
    let out = output(&["sh".into(), "-c".into(), script]).map(|o| o.1).unwrap_or_default();
    let (running, printers, jobs) = parse(&out);
    Cups { installed: true, running, printers, jobs }
}

/// Reads one printer's options.
pub fn options(name: &str) -> Result<Vec<Opt>, String> {
    let (code, out) = output(&[tool("lpoptions"), "-p".into(), name.into(), "-l".into()])?;
    if code == Some(0) { Ok(parse_opts(&out)) } else { Err(last_line(&out, "no options")) }
}

impl Cups {
    pub fn printer(&self, name: &str) -> Result<&Printer, String> {
        let known = || self.printers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
        self.printers.iter().find(|p| p.name == name).ok_or_else(|| format!("no printer {name:?} (known: {})", known()))
    }

    pub fn jobs_of(&self, name: &str) -> usize {
        self.jobs.iter().filter(|j| j.printer == name).count()
    }

    /// For agents: names, states, jobs (no document names).
    pub fn state(&self) -> Value {
        json!({
            "installed": self.installed,
            "running": self.running,
            "printers": self.printers.iter().map(|p| json!({
                "name": p.name, "label": label(&p.name), "added": p.added, "state": p.state, "default": p.default, "jobs": self.jobs_of(&p.name),
            })).collect::<Vec<_>>(),
            "jobs": self.jobs.iter().map(|j| json!({ "id": j.id, "printer": j.printer, "bytes": j.bytes })).collect::<Vec<_>>(),
        })
    }

    /// Makes a change; the text says what was done.
    pub fn change(&self, c: &Change) -> Result<String, String> {
        if guest() && fake_dir().is_none() {
            return Err("not on a guest desktop: the printers are the real ones".into());
        }
        if !installed() {
            return Err("CUPS isn't installed: the Printers window sets printing up".into());
        }
        let p = match c {
            Change::Cancel(id) if !self.jobs.iter().any(|j| j.id == *id) => return Err(format!("no print job {id}")),
            Change::Cancel(_) | Change::Option(..) => None,
            Change::Add(n) | Change::Remove(n) | Change::Default(n) | Change::TestPage(n) => Some(self.printer(n)?),
        };
        if let (Change::Remove(n), Some(p)) = (c, p)
            && !p.added
        {
            return Err(format!("{} isn't added: it only shows while it is on the network", label(n)));
        }
        let (code, out) = output(&c.argv(p)?)?;
        if code == Some(0) {
            return Ok(c.describe());
        }
        let l = last_line(&out, "failed");
        let denied = l.contains("Forbidden") || l.contains("not authorized");
        Err(format!("{}: {}", c.describe(), if denied { "not allowed: CUPS wants an admin (group wheel or sys)" } else { &l }))
    }
}

/// Sets printing up through the root helper (pkexec, admin password).
pub fn set_up() -> Result<String, String> {
    if guest() {
        return Err("not on a guest desktop: this sets up the real machine".into());
    }
    let helper = luneo_proto::helper("printing-setup");
    if !helper.is_file() || luneo_proto::polkit_action("org.luneo.printing-setup").is_none() {
        return Err("run: sudo pacman -S cups avahi nss-mdns && sudo systemctl enable --now cups.socket avahi-daemon (and add mdns_minimal to /etc/nsswitch.conf)".into());
    }
    let (code, out) = output(&["pkexec".into(), helper.to_string_lossy().into_owned()])?;
    match code {
        Some(0) => Ok("printing is set up".into()),
        Some(126 | 127) => Err("not set up: the password dialog was cancelled".into()),
        _ => Err(last_line(&out, "setup failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "scheduler is running\n@@\n\
Brother_DCP_J562DW network none dnssd://Brother%20DCP-J562DW._ipp._tcp.local/?uuid=e3\n\
Office permanent ipp://10.0.0.5/ipp/print ipp://10.0.0.5/ipp/print\n\
@@\n\
printer Brother_DCP_J562DW is idle.  enabled since Fri 18 Dec 2026 01:05:56 AM CET\n\
printer Office now printing Office-7.  enabled since Fri 18 Dec 2026\n\
@@\n\
system default destination: Office\n\
@@\n\
Office-7                user           1024   Fri 18 Dec 2026 01:10:00 AM CET\n";

    #[test]
    fn parses_lpstat() {
        let (running, p, j) = parse(OUT);
        assert!(running);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].name.as_str(), p[0].added, p[0].default, p[0].state.as_str()), ("Office", true, true, "printing"));
        assert_eq!(p[0].uri, "ipp://10.0.0.5/ipp/print");
        assert_eq!((p[1].added, p[1].state.as_str()), (false, "idle"));
        assert!(p[1].uri.starts_with("dnssd://"));
        assert_eq!(j, vec![Job { id: "Office-7".into(), printer: "Office".into(), user: "user".into(), bytes: 1024 }]);
        let (r, p, j) = parse("scheduler is not running\n@@\nlpstat: No destinations added.\n@@\n@@\nno system default destination\n@@\n");
        assert!(!r && p.is_empty() && j.is_empty());
    }

    #[test]
    fn parses_options() {
        let out = "PageSize/Media Size: 3x5 *A4 A5 Letter Custom.WIDTHxHEIGHT\nInputSlot/Media Source: *Auto Main\n\
ColorModel/Output Mode: *RGB Gray\nDuplex/Duplex: *None DuplexNoTumble DuplexTumble\nOutputBin/OutputBin: *FaceDown\n";
        let o = parse_opts(out);
        assert_eq!(o.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), vec!["PageSize", "Duplex", "ColorModel"]);
        assert_eq!(o[0].current, "A4");
        assert_eq!(o[0].choices, vec!["3x5", "A4", "A5", "Letter"]);
        assert_eq!(choice_label("Duplex", "DuplexNoTumble"), "long edge");
        assert_eq!(choice_label("ColorModel", "Gray"), "black and white");
        assert_eq!(label("Brother_MFC_L3740CDW_series"), "Brother MFC L3740CDW series");
    }
}
