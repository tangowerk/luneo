//! `luneo`: command line interface to luneod (typed JSON lines over the session socket).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use luneo_proto::{Request, Response, kv, level, method, value};
use serde_json::{Value as Json, json};

const USAGE: &str = "\
usage: luneo [--json] <command>   (luneo --version)

  volume [+|-|+N|-N|N|mute|unmute|toggle]   default output (+/- use osd.volume_step)
  mic [+|-|+N|-N|N|mute|unmute|toggle]      default input (no argument: toggle mute)
  brightness [+|-|+N|-N|N|max|min]          display backlight
  app list                                  the apps: place, address, name, monitor, notes
  app show N|ADDRESS [MONITOR] [--beside]   show an app (place N or 0x…) here or on MONITOR,
                                            --beside: next to the focused one (dual view)
  app dual [on|off]                         dual view on the active monitor (default: toggle)
  app ratio R | swap                        dual view: left share 0.2–0.8 / swap the halves
  app place [ADDRESS] N                     move an app (default the focused) to place N
  app monitor [ADDRESS] MONITOR             move an app to MONITOR (name, left, right, up, down)
  app note TEXT                             pin a note to the focused app
  close [--yes]                             close the focused app or dialog (no undo)
  close-all [--yes]                         close every app
  restart-wm [--yes]                        restart luneo-wm and luneod without logging out
                                            (every app closes)
  launch [--focus REGEX] [--here] [--] CMD  run CMD; --focus: focus (or restore) the newest
                                            window whose class matches instead; --here:
                                            start in the focused terminal's directory
  url URL…                                  open web links as browser apps (the http/https
                                            handler: luneo's Chrome extension, else Chrome)
  kbd [cycle|+|-|N]                         keyboard backlight (default: next level)
  output next|<sink>                        audio output (next: cycle, with OSD)
  lock                                      lock the screen (luneo-lock)
  agent stop                                kill switch: end every agent's screen and input access
  media <play-pause|next|prev>              media player that started playing last (MPRIS)
  awake [on|off]                            stay awake: no idle lock/suspend (default: toggle)
  theme <name>                              config.set theme.name (ember, lunar, glass, wopr, daylight, own ones)
  set <key> <value> | unset <key>           edit luneo.toml (dotted keys)
  osd <volume|brightness|mic|kbd> <value>   show the OSD only
  panel [toggle|show|hide] [MODE] [QUERY]   the panel (default: toggle); MODE: clipboard |
                                            emoji | menu (System menu) | folder, or a luneo
                                            app: setup | themes | keys | audio | network |
                                            bluetooth and the features' (music, chats, games,
                                            podcasts, printers, agents, ai …);
                                            other words are searched for
  capture [MODE] [TARGET] [SECONDS] [[--output] OUTPUT]
                                            MODE: screenshot | edit | text | ask | explain |
                                            translate | color | record,
                                            TARGET: select (overlay) | monitor | window;
                                            ask/explain/translate without TARGET: the
                                            focused monitor
  record [toggle|stop|pause|TARGET [OUTPUT]] screen recording: toggle = overlay in record
                                            mode, or stop the running one; pause toggles
  dictate [start|ai|toggle|stop|cancel|last|undo]
                                            speech to text (default: toggle); ai: a spoken
                                            command for the AI; last: type the last text again
  edit [FILE|clipboard]                     annotation editor for an image (default: the
                                            latest screenshot)
  item <title> [key=value …]                add a notification of luneo (source=cli, kind=notice;
                                            kind=needs urgency=urgent body=… id=…
                                            target='{\"command\":\"…\"}' action=…)
  item rm <id> | item rm source=<s>         remove them
  items | items clear                       list them / dismiss all that may be

  ask [--dry-run] [--new] <text …>         ask the AI (headless; --dry-run: calls are
                                            dry runs; --new: new conversation)
  mcp [--profile full|core] [--scope S] [--guest]
                                            MCP server on stdin/stdout (for agents, e.g.
                                            claude mcp add -s user luneo -- luneo mcp);
                                            core: the smaller tool set of luneo's own AI;
                                            --scope read|testmonitor|app:ID|desktop: the
                                            access it asks for; --guest: the guest desktop
                                            of scripts/wm-guest.sh (tests)

  run <action> [key=value …] [--dry-run] [--yes]
  undo [--dry-run]       revert the newest journal entry
  journal [n]            newest journal entries
  actions                list actions with their params schema
  introspect             surfaces, state, config, actions as JSON
  wait [--timeout S] COND  wait until introspect meets COND (default 5 s; exit 1 on timeout,
                         3 when luneod isn't reachable or the connection fails):
                         PATH [OP VALUE] [&& …], e.g. 'ui.search.query == network',
                         'ui.search.results.0.title ~= Daumen', 'ui.panel.open == false';
                         OP: == != ~= (contains) > >= < <=; no OP: truthy
  subscribe [prefix …]   print events until interrupted
  events [kind …]        follow desktop events as JSON lines (notification, window, process);
                         under a coding agent luneo asks once for read access (until then no
                         texts or titles). For Claude Code's Monitor tool
  view FILE|- [--no-wait]   from a coding agent: show the user a view (JSON: title, blocks), print the answer
  view answer N [--timeout S | --wait] | withdraw N
  reload                 re-read luneo.toml now
  doctor [--all] [--json]  system check: what luneo needs outside your home, what's missing
  uninstall [--dry-run] [--yes] [--delete-data]
                         undo what luneo changed outside its own files (theme includes, GTK,
                         Claude Code hook …); TTY-safe
  claude-statusline      Claude Code's status line command (keeps the limits for the Agents window)
  test-output create NAME WxH [--app-id A] [--ready F] [--pid P]… [--exec CMD…] | shot NAME FILE
                         luneo-wm: hold a test monitor while this runs / capture one
  ping
  raw <method> [json]    send any request";

mod browserhost;
mod mcp;
mod restore;
mod statusline;
mod testout;
mod view;

struct Conn {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next: u64,
}

impl Conn {
    fn open() -> Result<Conn, String> {
        Conn::open_at(luneo_proto::socket_path()?)
    }

    fn open_at(path: std::path::PathBuf) -> Result<Conn, String> {
        let stream = UnixStream::connect(&path).map_err(|e| format!("luneod not reachable at {}: {e}", path.display()))?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        Ok(Conn { stream, reader, next: 1 })
    }

    fn call(&mut self, method: &str, params: Json) -> Result<Response, String> {
        self.send(method, params)?;
        self.response()
    }

    /// Writes a request. An error here means luneod never got it (safe to retry on a new connection).
    fn send(&mut self, method: &str, params: Json) -> Result<u64, String> {
        let id = self.next;
        self.next += 1;
        let mut line = serde_json::to_vec(&Request { id, method: method.into(), params }).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.stream.write_all(&line).map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// The reply to the request sent last (events in between are skipped). An error here may come after
    /// luneod ran the request.
    fn response(&mut self) -> Result<Response, String> {
        loop {
            let v = self.read()?;
            if v.get("event").is_none() {
                return serde_json::from_value(v).map_err(|e| e.to_string());
            }
        }
    }

    fn read(&mut self) -> Result<Json, String> {
        let mut s = String::new();
        if self.reader.read_line(&mut s).map_err(|e| e.to_string())? == 0 {
            return Err("luneod closed the connection".into());
        }
        serde_json::from_str(&s).map_err(|e| e.to_string())
    }
}

/// `luneo doctor`: the system check (B-095), grouped; exit 1 when something required is missing.
fn doctor(raw_json: bool, all: bool) -> ExitCode {
    use luneo_proto::doctor::{self, Level};
    let daemon = Conn::open().ok().and_then(|mut c| c.call(method::INTROSPECT, Json::Null).ok()).and_then(|r| r.result);
    let checks = doctor::run(daemon.as_ref());
    if raw_json {
        println!("{}", serde_json::to_string_pretty(&checks).unwrap_or_default());
    } else {
        let mut group = "";
        for c in &checks {
            if !all && c.level == Level::Ok {
                continue;
            }
            if c.group != group {
                group = c.group;
                println!("{group}");
            }
            let mark = match c.level {
                Level::Ok => "ok  ",
                Level::Missing => "MISS",
                Level::Warn => "WARN",
                Level::Optional => "opt ",
            };
            let detail = if c.detail.is_empty() { String::new() } else { format!(" ({})", c.detail) };
            println!("  {mark} {}: {}{detail}", c.label, c.what);
        }
        if daemon.is_none() {
            println!("luneod isn't reachable: checks that need it were skipped");
        }
        let need = doctor::packages(&checks, false);
        let want = doctor::packages(&checks, true);
        if !need.is_empty() {
            println!("Install what's missing: sudo pacman -S --needed {}", need.join(" "));
        }
        if want.len() > need.len() {
            println!("With the optional features: sudo pacman -S --needed {}", want.join(" "));
        }
        let shown = checks.iter().filter(|c| c.level != Level::Ok).count();
        if shown == 0 {
            println!("Everything luneo needs is in place ({} checks; --all lists them).", checks.len());
        }
    }
    if checks.iter().any(|c| c.level == Level::Missing) { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// `luneo wait`: polls introspect until the condition holds (tests: no sleeps).
fn wait(args: &[String], raw_json: bool) -> ExitCode {
    let mut timeout = 5.0f64;
    let mut parts = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--timeout" {
            match it.next().and_then(|v| v.parse::<f64>().ok()) {
                Some(t) => timeout = t.clamp(0.0, 600.0),
                None => {
                    eprintln!("luneo: --timeout SECONDS");
                    return ExitCode::from(2);
                }
            }
        } else {
            parts.push(a.as_str());
        }
    }
    let cond = match luneo_proto::cond::Cond::parse(&parts.join(" ")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneo: {e}");
            return ExitCode::from(2);
        }
    };
    // Exit 3: no luneod, or the connection broke (1 stays "the condition didn't hold in time").
    const NO_DAEMON: u8 = 3;
    let mut conn = match Conn::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneo: {e}");
            return ExitCode::from(NO_DAEMON);
        }
    };
    let start = std::time::Instant::now();
    let limit = std::time::Duration::from_secs_f64(timeout);
    loop {
        // A luneod that stops answering ends the wait at its timeout, not never.
        let left = limit.saturating_sub(start.elapsed()).max(std::time::Duration::from_millis(100));
        let _ = conn.stream.set_read_timeout(Some(left));
        let (state, late) = match conn.call(method::INTROSPECT, Json::Null) {
            Ok(Response { result: Some(r), .. }) => (r, false),
            Ok(_) => (Json::Null, false),
            Err(_) if start.elapsed() >= limit => (Json::Null, true),
            Err(e) => {
                eprintln!("luneo: {e}");
                return ExitCode::from(NO_DAEMON);
            }
        };
        let (ok, value) = if late { (false, Json::Null) } else { cond.eval(&state) };
        let ms = start.elapsed().as_millis();
        if ok || start.elapsed().as_secs_f64() >= timeout {
            if raw_json {
                println!("{}", json!({ "ok": ok, "ms": ms, "value": value }));
            } else if ok {
                println!("ok after {ms} ms: {}", value);
            } else {
                eprintln!("timeout after {ms} ms: {} = {}", cond.paths().join(", "), value);
            }
            return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// luneo's old Claude Code PermissionRequest hook (M14c, gone since B-189): luneod takes it out of
/// Claude Code's settings at start; until then it gives no decision (Claude Code asks in its terminal).
fn claude_permission() -> ExitCode {
    use std::io::Read;
    let _ = std::io::stdin().read_to_string(&mut String::new());
    ExitCode::SUCCESS
}

/// Terminals tried when `xdg-terminal-exec` is missing (as luneod's spawn::TERMINALS), with the
/// words before a command.
const TERMINALS: &[(&str, &[&str])] = &[
    ("kitty", &[]),
    ("foot", &[]),
    ("ghostty", &["-e"]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("konsole", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("xterm", &["-e"]),
];

fn installed(prog: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
}

/// `luneo url URL…`: the http/https link handler luneod installs (luneo-links.desktop): each link
/// goes to luneod (`browser.open`: luneo's Chrome extension, ~65 ms to the page); without luneod,
/// or when it can't, Chrome starts with the links itself.
fn url(urls: &[String], dry_run: bool) -> ExitCode {
    if urls.is_empty() {
        eprintln!("usage: luneo url URL…");
        return ExitCode::from(2);
    }
    if dry_run {
        urls.iter().for_each(|u| println!("would open {u}"));
        return ExitCode::SUCCESS;
    }
    let mut left: Vec<&String> = Vec::new();
    let mut conn = Conn::open().ok();
    for u in urls {
        let done = conn.as_mut().and_then(|c| c.call(method::RUN, json!({ "name": "browser.open", "params": { "url": u } })).ok()).is_some_and(|r| r.error.is_none());
        if !done {
            left.push(u);
        }
    }
    if left.is_empty() {
        return ExitCode::SUCCESS;
    }
    let Some(prog) = ["google-chrome-stable", "google-chrome", "chromium"].into_iter().find(|p| installed(p)) else {
        eprintln!("luneo url: no Chrome or Chromium installed");
        return ExitCode::FAILURE;
    };
    use std::os::unix::process::CommandExt;
    // luneo-links.desktop is the http(s) handler: Chrome isn't "the default browser" (no infobar).
    let e = std::process::Command::new(prog).arg("--no-default-browser-check").args(left).exec();
    eprintln!("luneo url: {prog}: {e}");
    ExitCode::FAILURE
}

/// `luneo launch [--focus R] [--here] [--] cmd…` without luneod: starts the command itself, in its
/// own session (a leading `xdg-terminal-exec` becomes the first installed terminal).
fn launch_direct(args: &[String]) -> ExitCode {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "--focus" => i += 2,
            "--here" => i += 1,
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    let mut cmd = args.get(i..).unwrap_or_default().join(" ");
    if cmd.is_empty() {
        eprintln!("launch [--focus REGEX] [--here] [--] <command …>");
        return ExitCode::from(2);
    }
    if let Some(rest) = cmd.strip_prefix("xdg-terminal-exec").filter(|r| r.is_empty() || r.starts_with(' '))
        && !installed("xdg-terminal-exec")
    {
        let rest = rest.trim().to_string();
        match TERMINALS.iter().find(|(t, _)| installed(t)) {
            Some((t, pre)) if rest.is_empty() => cmd = t.to_string(),
            Some((t, pre)) => cmd = format!("{t} {}{rest}", pre.iter().map(|p| format!("{p} ")).collect::<String>()),
            None => {
                eprintln!("luneo: no terminal installed (xdg-terminal-exec, kitty, foot, alacritty, konsole …)");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!("luneo: luneod isn't running; starting {cmd:?} directly");
    use std::os::unix::process::CommandExt;
    let r = std::process::Command::new("sh")
        .args(["-c", &cmd])
        .stdin(std::process::Stdio::null())
        .process_group(0)
        .spawn();
    match r {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("luneo: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `luneo restart-wm` without luneod: what luneod's system.restart_wm does (luneo-session's marker,
/// then stop luneo-wm.service; luneo-session starts the session again without the greeter).
fn restart_wm_direct(yes: bool) -> ExitCode {
    if !yes {
        eprintln!("luneo: luneod isn't running. `luneo restart-wm --yes` restarts luneo-wm directly (closes every app).");
        return ExitCode::from(3);
    }
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        eprintln!("luneo: no XDG_RUNTIME_DIR");
        return ExitCode::FAILURE;
    };
    if let Err(e) = std::fs::write(std::path::Path::new(&dir).join("luneo-session-restart"), b"") {
        eprintln!("luneo: {e}");
        return ExitCode::FAILURE;
    }
    eprintln!("luneo: luneod isn't running; restarting luneo-wm directly");
    luneo_proto::session::hold_lid_switch(|p| luneo_proto::spawn::command(p));
    match std::process::Command::new("systemctl").args(["--user", "--no-block", "stop", "luneo-wm.service"]).status() {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("luneo: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `luneo app …` (B-199): the stage's app actions.
fn app_cmd(args: &[String]) -> Result<(&'static str, Json), String> {
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--beside").collect();
    let beside = args.iter().any(|a| a == "--beside");
    let target = |t: &str| if t.starts_with("0x") { json!({ "address": t }) } else { t.parse::<usize>().map_or(json!({ "address": t }), |n| json!({ "place": n })) };
    let usage = "app list | show N|ADDRESS [MONITOR] [--beside] | dual [on|off] | ratio R | swap | place [ADDRESS] N | monitor [ADDRESS] MONITOR | note TEXT";
    match words.as_slice() {
        ["list"] | [] => Ok(("app.list", json!({}))),
        ["show", t, rest @ ..] => {
            let mut p = target(t);
            p["beside"] = json!(beside);
            if let [m] = rest {
                p["monitor"] = json!(m);
            }
            Ok(("app.show", p))
        }
        ["dual"] => Ok(("app.dual", json!({}))),
        ["dual", s] => Ok(("app.dual", json!({ "state": s }))),
        ["ratio", r] => r.parse::<f64>().map(|r| ("app.ratio", json!({ "ratio": r }))).map_err(|_| usage.to_string()),
        ["swap"] => Ok(("app.swap", json!({}))),
        ["place", n] => n.parse::<usize>().map(|n| ("app.place", json!({ "place": n }))).map_err(|_| usage.to_string()),
        ["place", a, n] => n.parse::<usize>().map(|n| ("app.place", json!({ "address": a, "place": n }))).map_err(|_| usage.to_string()),
        ["monitor", m] => Ok(("app.monitor", json!({ "monitor": m }))),
        ["monitor", a, m] => Ok(("app.monitor", json!({ "address": a, "monitor": m }))),
        ["note", text @ ..] if !text.is_empty() => Ok(("app.note", json!({ "text": text.join(" ") }))),
        _ => Err(usage.into()),
    }
}

/// `luneo panel [toggle|show] WORDS`: the call, and the one to make when luneod answers that the first word is no
/// mode (then everything is search text). Which modes there are only luneod knows (features bring their own).
fn panel_calls(verb: &str, words: &[&str]) -> ((&'static str, Json), Option<(&'static str, Json)>) {
    let Some((mode, query)) = words.split_first() else {
        return ((if verb == "show" { "panel.show" } else { "panel.toggle" }, json!({})), None);
    };
    let first = match query {
        [] if verb == "toggle" => ("panel.toggle", json!({ "mode": mode })),
        [] => ("panel.show", json!({ "mode": mode })),
        _ => ("panel.show", json!({ "mode": mode, "query": query.join(" ") })),
    };
    (first, Some(("panel.show", json!({ "query": words.join(" ") }))))
}

fn run_action(name: &str, params: Json, dry_run: bool, confirm: bool) -> (String, Json) {
    (method::RUN.into(), json!({ "name": name, "params": params, "dry_run": dry_run, "confirm": confirm }))
}

fn main() -> ExitCode {
    // `luneo … | head`: a closed pipe ends luneo quietly, as it does other shell tools (Rust ignores
    // SIGPIPE, so println! panicked and the panel reported a crash; os-tester 0.5.0 F1).
    // SAFETY: before any thread starts; SIG_DFL is a valid disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Before the global flags are taken out: --exec's command keeps all of its arguments.
    if args.first().is_some_and(|a| a == "test-output") {
        return testout::run(&args[1..]);
    }
    // Chrome starts the Native Messaging host with the extension's origin (browserhost.rs).
    if let Some(origin) = args.first().filter(|a| a.starts_with("chrome-extension://")) {
        return browserhost::run(&origin.clone());
    }
    let mut flag = |f: &str| {
        let had = args.iter().any(|a| a == f);
        args.retain(|a| a != f);
        had
    };
    let (raw_json, dry_run, yes, new) = (flag("--json"), flag("--dry-run"), flag("--yes"), flag("--new"));
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!("luneo {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args[0] == "mcp" {
        let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
        let guest = args.iter().any(|a| a == "--guest");
        // The guest desktop is for luneo's development only (B-211): its MCP too.
        if guest && let Some((agent, dir)) = luneo_proto::devonly::outside_agent(std::process::id() as i32) {
            eprintln!("luneo mcp: {}", luneo_proto::devonly::refusal("the luneo guest desktop", &agent, &dir));
            return ExitCode::FAILURE;
        }
        return mcp::serve(flag("--profile"), flag("--scope"), guest);
    }
    if args[0] == "claude-statusline" {
        return statusline::run();
    }
    if args[0] == "claude-permission" {
        return claude_permission();
    }
    if args[0] == "doctor" {
        return doctor(raw_json, args.iter().any(|a| a == "--all"));
    }
    if args[0] == "uninstall" {
        // `--restore` was required before 2026-12-06; still accepted.
        if args[1..].iter().any(|a| a != "--restore" && a != "--delete-data") {
            eprintln!("usage: luneo uninstall [--dry-run] [--yes] [--delete-data]");
            return ExitCode::from(2);
        }
        return restore::run(dry_run, yes, args.iter().any(|a| a == "--delete-data"));
    }
    if args[0] == "view" {
        return view::run(&args[1..]);
    }
    if args[0] == "wait" {
        return wait(&args[1..], raw_json);
    }
    if args[0] == "events" {
        return events(&args[1..]);
    }
    // Without luneod a launch bind still opens its program (B-132: a fresh install whose luneod
    // doesn't come up must not leave the user without a terminal).
    if args[0] == "launch" && !dry_run && Conn::open().is_err() {
        return launch_direct(&args[1..]);
    }
    // luneod refuses to start while an older luneo-wm runs (it binds exactly its luneo_wm_v1 version):
    // the restart that fixes that must not need luneod.
    if args[0] == "restart-wm" && !dry_run && Conn::open().is_err() {
        return restart_wm_direct(yes);
    }
    if args[0] == "url" {
        return url(&args[1..], dry_run);
    }
    if args[0] == "ask" {
        return ask(&args[1..].join(" "), dry_run, new, raw_json);
    }
    let a = |i: usize| args.get(i).map(String::as_str);
    // What to ask when luneod finds the first request's parameters wrong.
    let mut otherwise = None;
    let act = |r: Result<(&str, Json), String>| r.map(|(n, p)| run_action(n, p, dry_run, yes));

    let req: Result<(String, Json), String> = match args[0].as_str() {
        "volume" => act(level(Some("output"), a(1).unwrap_or("+"))),
        "mic" => act(level(Some("input"), a(1).unwrap_or("toggle"))),
        "brightness" => act(level(None, a(1).unwrap_or("+"))),
        "app" => act(app_cmd(&args[1..])),
        "close" => act(Ok(("window.close", json!({})))),
        "close-all" => act(Ok(("window.close_all", json!({})))),
        "restart-wm" => act(Ok(("system.restart_wm", json!({})))),
        "kbd" => match a(1).unwrap_or("cycle") {
            "cycle" => act(Ok(("keyboard.backlight", json!({ "cycle": true })))),
            "+" => act(Ok(("keyboard.backlight", json!({ "step": 1 })))),
            "-" => act(Ok(("keyboard.backlight", json!({ "step": -1 })))),
            v => match v.parse::<u8>() {
                Ok(n) => act(Ok(("keyboard.backlight", json!({ "value": n })))),
                Err(_) => Err(format!("kbd [cycle|+|-|N], got {v:?}")),
            },
        },
        "output" => match a(1) {
            Some(n) => act(Ok(("audio.output", json!({ "name": n })))),
            None => Err("output next|<sink name>".into()),
        },
        "launch" => {
            let mut focus = None;
            let mut here = false;
            let mut i = 1;
            while let Some(arg) = a(i) {
                match arg {
                    "--focus" => {
                        focus = a(i + 1);
                        i += 2;
                    }
                    "--here" => {
                        here = true;
                        i += 1;
                    }
                    "--" => {
                        i += 1;
                        break;
                    }
                    _ => break,
                }
            }
            let cmd = args.get(i..).unwrap_or_default().join(" ");
            if cmd.is_empty() {
                Err("launch [--focus REGEX] [--here] [--] <command …>".into())
            } else {
                act(Ok(("app.run", json!({ "command": cmd, "focus": focus, "here": here }))))
            }
        }
        "lock" => act(Ok(("system.lock", json!({})))),
        "agent" => match a(1) {
            Some("stop") => act(Ok(("agent.stop", json!({})))),
            _ => Err("agent stop".into()),
        },
        "media" => match a(1) {
            Some(c) => act(Ok(("media.control", json!({ "cmd": c })))),
            None => Err("media play-pause|next|prev".into()),
        },
        "awake" => match a(1) {
            None => act(Ok(("system.stay_awake", json!({})))),
            Some("on") => act(Ok(("system.stay_awake", json!({ "on": true })))),
            Some("off") => act(Ok(("system.stay_awake", json!({ "on": false })))),
            Some(v) => Err(format!("awake [on|off], got {v:?}")),
        },
        "theme" => match a(1) {
            Some(t) => act(Ok(("config.set", json!({ "key": "theme.name", "value": t })))),
            None => Err("theme <name> (ember, lunar, glass, wopr or a user theme)".into()),
        },
        "set" => match (a(1), a(2)) {
            (Some(k), Some(v)) => act(Ok(("config.set", json!({ "key": k, "value": value(v) })))),
            _ => Err("set <key> <value>".into()),
        },
        "unset" => match a(1) {
            Some(k) => act(Ok(("config.unset", json!({ "key": k })))),
            None => Err("unset <key>".into()),
        },
        "osd" => match (a(1), a(2).and_then(|v| v.parse::<u8>().ok())) {
            (Some(k), Some(v)) => act(Ok(("osd.show", json!({ "kind": k, "value": v })))),
            _ => Err("osd <kind> <value>".into()),
        },
        "capture" => {
            let mut p = serde_json::Map::new();
            let mut it = args[1..].iter();
            while let Some(w) = it.next() {
                let w = w.as_str();
                if w == "--output" {
                    if let Some(o) = it.next() {
                        p.insert("output".into(), json!(o));
                    }
                    continue;
                }
                let key = match w {
                    "screenshot" | "edit" | "text" | "ask" | "explain" | "translate" | "color" | "colour" | "record" => "mode",
                    "select" | "monitor" | "window" => "target",
                    _ if w.parse::<u32>().is_ok() => "delay",
                    _ => "output",
                };
                let v = if key == "delay" { json!(w.parse::<u32>().unwrap_or(0)) } else { json!(w) };
                p.insert(key.into(), v);
            }
            // An output, or asking the AI (the focused monitor, not the one under the pointer),
            // goes straight to a monitor; `select` still opens the overlay.
            let ask = matches!(p.get("mode").and_then(Json::as_str), Some("ask" | "explain" | "translate"));
            if (p.contains_key("output") || ask) && !p.contains_key("target") {
                p.insert("target".into(), json!("monitor"));
            }
            act(Ok(("capture.start", Json::Object(p))))
        }
        "edit" => match a(1) {
            None => act(Ok(("capture.edit", json!({})))),
            Some("clipboard") => act(Ok(("capture.edit", json!({ "clipboard": true })))),
            Some(f) => {
                // The daemon resolves paths: make relative ones absolute here.
                let p = std::path::Path::new(f);
                let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
                act(Ok(("capture.edit", json!({ "file": abs }))))
            }
        },
        "dictate" => match a(1) {
            None | Some("toggle") => act(Ok(("dictation.start", json!({})))),
            Some("start") => act(Ok(("dictation.start", if a(2).is_some() { json!({ "hold": a(2) }) } else { json!({}) }))),
            Some("ai") => act(Ok(("dictation.start", if a(2).is_some() { json!({ "hold": a(2), "ai": true }) } else { json!({ "ai": true }) }))),
            Some("stop") => act(Ok(("dictation.stop", json!({})))),
            Some("cancel") => act(Ok(("dictation.cancel", json!({})))),
            Some("last") => act(Ok(("dictation.last", json!({})))),
            Some("undo") => act(Ok(("dictation.undo", json!({})))),
            Some(v) => Err(format!("dictate [start [HELD-KEYSYM]|ai [HELD-KEYSYM]|toggle|stop|cancel|last|undo], got {v:?}")),
        },
        "record" => match a(1) {
            None | Some("toggle") => act(Ok(("capture.start", json!({ "mode": "record" })))),
            Some("stop") => act(Ok(("capture.stop", json!({})))),
            Some("pause" | "resume") => act(Ok(("capture.pause", json!({})))),
            Some(t @ ("monitor" | "window" | "select")) => {
                let mut p = json!({ "mode": "record", "target": t });
                if let Some(o) = a(2) {
                    p["output"] = json!(o);
                }
                act(Ok(("capture.start", p)))
            }
            Some(v) => Err(format!("record [toggle|stop|pause|select|monitor [OUTPUT]|window], got {v:?}")),
        },
        "panel" => {
            // panel [toggle|show|hide] [MODE] [QUERY …]
            let rest: Vec<&str> = args[1..].iter().map(String::as_str).collect();
            let (verb, rest) = match rest.split_first() {
                Some((v @ (&"toggle" | &"show" | &"hide"), r)) => (*v, r),
                _ => ("toggle", &rest[..]),
            };
            match verb {
                "hide" if rest.is_empty() => act(Ok(("panel.hide", json!({})))),
                "hide" => Err("panel hide takes no mode or query".into()),
                _ => {
                    let (first, text) = panel_calls(verb, rest);
                    otherwise = text.map(|(name, p)| run_action(name, p, dry_run, yes));
                    act(Ok(first))
                }
            }
        }
        "item" => match a(1) {
            Some("rm") => match a(2) {
                Some(s) if s.starts_with("source=") => act(Ok(("notify.remove", json!({ "source": &s[7..] })))),
                Some(id) => act(Ok(("notify.remove", json!({ "id": id })))),
                None => Err("item rm <id> | item rm source=<s>".into()),
            },
            Some(title) => kv(&args[2..]).map(|mut p| {
                p["title"] = json!(title);
                if p.get("source").is_none() {
                    p["source"] = json!("cli");
                }
                run_action("notify.add", p, dry_run, yes)
            }),
            None => Err("item <title> [key=value …]".into()),
        },
        "items" => match a(1) {
            Some("clear") => act(Ok(("notify.clear", json!({})))),
            _ => Ok((method::INTROSPECT.into(), Json::Null)),
        },
        "run" => match a(1) {
            Some(n) => kv(&args[2..]).map(|p| run_action(n, p, dry_run, yes)),
            None => Err("run <action> [key=value …]".into()),
        },
        "undo" => Ok((method::UNDO.into(), json!({ "dry_run": dry_run }))),
        "journal" => Ok((method::JOURNAL.into(), json!({ "limit": a(1).and_then(|v| v.parse::<usize>().ok()).unwrap_or(20) }))),
        "actions" => Ok((method::ACTIONS.into(), Json::Null)),
        "introspect" => Ok((method::INTROSPECT.into(), Json::Null)),
        "reload" => Ok((method::RELOAD.into(), Json::Null)),
        "ping" => Ok((method::PING.into(), Json::Null)),
        "subscribe" => Ok((method::SUBSCRIBE.into(), json!({ "events": &args[1..] }))),
        "raw" => match (a(1), a(2).map(serde_json::from_str::<Json>)) {
            (Some(_), Some(Err(e))) => Err(format!("params: {e}")),
            (Some(m), p) => Ok((m.to_string(), p.and_then(Result::ok).unwrap_or(Json::Null))),
            (None, _) => Err("raw <method> [json]".into()),
        },
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };
    let (m, params) = match req {
        Ok(r) => r,
        Err(e) => {
            eprintln!("luneo: {e}");
            return ExitCode::from(2);
        }
    };
    let call = |mut c: Conn| {
        let mut r = c.call(&m, params)?;
        let no_mode = !r.ok && r.error.as_ref().is_some_and(|e| e.code == luneo_proto::code::INVALID_PARAMS);
        if no_mode && let Some((m, params)) = otherwise {
            r = c.call(&m, params)?;
        }
        Ok((c, r))
    };
    let resp = match Conn::open().and_then(call) {
        Ok((conn, r)) => {
            if r.ok && m == method::SUBSCRIBE {
                return follow(conn);
            }
            r
        }
        Err(e) => {
            eprintln!("luneo: {e}");
            return ExitCode::FAILURE;
        }
    };
    if !resp.ok {
        let e = resp.error.unwrap_or_else(|| luneo_proto::Error::new("unknown", "no error given"));
        if raw_json {
            println!("{}", json!({ "code": e.code, "message": e.message }));
        } else {
            eprintln!("luneo: {} ({})", e.message, e.code);
        }
        return ExitCode::FAILURE;
    }
    let mut result = resp.result.unwrap_or(Json::Null);
    if args[0] == "items" && a(1) != Some("clear") {
        result = result.get("items").cloned().unwrap_or(Json::Null);
    }
    match result.get("effect").and_then(Json::as_str) {
        Some(e) if !raw_json => {
            let dry = if result.get("dry_run").and_then(Json::as_bool) == Some(true) { " (dry run)" } else { "" };
            println!("{e}{dry}");
        }
        _ => println!("{}", serde_json::to_string_pretty(&result).unwrap_or_default()),
    }
    ExitCode::SUCCESS
}

/// `luneo ask`: starts a headless request and prints its steps and answer.
fn ask(text: &str, dry_run: bool, new: bool, raw_json: bool) -> ExitCode {
    if text.trim().is_empty() {
        eprintln!("luneo: ask <text>");
        return ExitCode::from(2);
    }
    let res = (|| -> Result<Json, String> {
        let mut c = Conn::open()?;
        let r = c.call(method::SUBSCRIBE, json!({ "events": ["ai."] }))?;
        if !r.ok {
            return Err("subscribe failed".into());
        }
        let (m, p) = run_action("ai.ask", json!({ "text": text, "dry_run": dry_run, "new": new }), false, false);
        let r = c.call(&m, p)?;
        if !r.ok {
            return Err(r.error.map_or("ask failed".into(), |e| e.message));
        }
        let session = r.result.as_ref().and_then(|v| v["state"]["session"].as_u64());
        loop {
            let ev = c.read()?;
            match ev["event"].as_str() {
                Some("ai.step") if !raw_json => {
                    let d = &ev["data"];
                    let note = if d["irreversible"] == true { " (not undoable)" } else { "" };
                    println!(
                        "{} {}{note}",
                        if d["ok"] == true { "•" } else { "×" },
                        d["effect"].as_str().unwrap_or("")
                    );
                }
                Some("ai.done") if ev["data"]["session"].as_u64() == session => return Ok(ev["data"].clone()),
                _ => {}
            }
        }
    })();
    match res {
        Ok(d) if raw_json => {
            println!("{d}");
            ExitCode::SUCCESS
        }
        Ok(d) => {
            if let Some(a) = d["answer"].as_str().filter(|a| !a.trim().is_empty()) {
                println!("{}", a.trim());
            }
            if let Some(e) = d["error"].as_str() {
                eprintln!("luneo: {e}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("luneo: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `luneo events`: desktop events (B-191) as one JSON line each on stdout; notes on stderr.
fn events(kinds: &[String]) -> ExitCode {
    for k in kinds {
        if !matches!(k.as_str(), "notification" | "window" | "process") {
            eprintln!("luneo events: unknown kind {k:?} (notification, window, process)");
            return ExitCode::from(2);
        }
    }
    let mut conn = match Conn::open() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("luneo: {e}");
            return ExitCode::from(3);
        }
    };
    if let Err(e) = conn.send(method::MCP_CALL, json!({ "tool": "event_follow", "agent": "luneo-events" })) {
        eprintln!("luneo: {e}");
        return ExitCode::from(3);
    }
    let mut out = std::io::stdout().lock();
    loop {
        let v = match conn.read() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("luneo events: {e}");
                return ExitCode::FAILURE;
            }
        };
        match v["event"].as_str() {
            Some(name) => {
                let Some(kind) = name.strip_prefix("event.") else { continue };
                if kinds.is_empty() || kinds.iter().any(|k| k == kind) {
                    let _ = writeln!(out, "{}", v["data"]);
                    let _ = out.flush();
                }
            }
            // The answer to the follow request (or to its access question).
            None => {
                let text = v["result"]["text"].as_str().or(v["error"]["message"].as_str()).unwrap_or("");
                eprintln!("luneo events: {text}");
            }
        }
    }
}

/// Prints events until the daemon goes away.
fn follow(mut conn: Conn) -> ExitCode {
    loop {
        match conn.read() {
            Ok(ev) => println!("{ev}"),
            Err(e) => {
                eprintln!("luneo: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_words_are_a_mode_first_and_search_text_otherwise() {
        assert_eq!(panel_calls("toggle", &[]), (("panel.toggle", json!({})), None));
        let text = |q: &str| Some(("panel.show", json!({ "query": q })));
        assert_eq!(panel_calls("toggle", &["games"]), (("panel.toggle", json!({ "mode": "games" })), text("games")));
        assert_eq!(panel_calls("show", &["games"]), (("panel.show", json!({ "mode": "games" })), text("games")));
        let both = ("panel.show", json!({ "mode": "setup", "query": "screen saver" }));
        assert_eq!(panel_calls("toggle", &["setup", "screen", "saver"]), (both, text("setup screen saver")));
    }
}
