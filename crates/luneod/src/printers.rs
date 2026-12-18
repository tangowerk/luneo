//! Printers through CUPS (B-125): what CUPS knows (added queues and the driverless printers it
//! finds on the network), the user's default printer and options, the print queue, and the
//! changes Setup → Printers, the palette and MCP make.
//!
//! Everything runs CUPS' own command line tools as children (`lpstat` alone takes about a second,
//! a printer's options several): reads and changes never block the loop. Adding and removing a
//! queue (`lpadmin`) needs CUPS' admin rights, which members of its SystemGroup (wheel on Arch)
//! have over the local socket; the default printer and options are the user's own
//! (`lpoptions`, ~/.cups/lpoptions). `LUNEO_CUPS_BIN` names a directory with fake tools (tests,
//! guest); without it a guest only reads.

use serde_json::{Value as Json, json};

use crate::app::App;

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

#[derive(Default)]
pub struct State {
    /// CUPS answered (scheduler running).
    pub running: bool,
    /// lpstat exists.
    pub installed: bool,
    pub printers: Vec<Printer>,
    pub jobs: Vec<Job>,
    /// A read is running.
    pub reading: bool,
    /// Read at least once.
    pub read_once: bool,
    /// Options of one printer: (printer, options); None while not read.
    pub opts: Option<(String, Vec<Opt>)>,
    pub opts_reading: Option<String>,
    /// A change runs: what it does.
    pub busy: Option<String>,
    /// The last change's outcome: (text, error).
    pub last: Option<(String, bool)>,
}

/// The directory of the CUPS tools (fake ones from `LUNEO_CUPS_BIN`).
fn fake_dir() -> Option<String> {
    std::env::var("LUNEO_CUPS_BIN").ok().filter(|s| !s.is_empty())
}

fn tool(name: &str) -> String {
    fake_dir().map_or_else(|| name.to_string(), |d| format!("{d}/{name}"))
}

pub fn installed() -> bool {
    fake_dir().is_some() || crate::spawn::has("lpstat")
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

/// Reads printers, default and queue again (in the background).
pub fn refresh(app: &mut App) {
    let s = &mut app.core.printers;
    s.installed = installed();
    if !s.installed || s.reading {
        if !s.installed {
            s.read_once = true;
        }
        return;
    }
    s.reading = true;
    let l = tool("lpstat");
    let script = format!("export LC_ALL=C; {l} -r; echo @@; {l} -l -e; echo @@; {l} -p; echo @@; {l} -d; echo @@; {l} -o");
    let res = crate::fingerprint::run(
        app,
        &["sh", "-c", &script],
        None,
        Box::new(|app, _code, out| {
            let (running, printers, jobs) = parse(&out);
            let s = &mut app.core.printers;
            s.reading = false;
            s.read_once = true;
            s.running = running;
            s.printers = printers;
            s.jobs = jobs;
            crate::card::refresh(app);
        }),
    );
    if res.is_err() {
        app.core.printers.reading = false;
    }
}

/// Reads one printer's options (in the background; several seconds for a network printer).
pub fn read_opts(app: &mut App, name: &str) {
    if app.core.printers.opts_reading.as_deref() == Some(name) {
        return;
    }
    app.core.printers.opts_reading = Some(name.to_string());
    let lpo = tool("lpoptions");
    let n = name.to_string();
    let res = crate::fingerprint::run(
        app,
        &["env", "LC_ALL=C", &lpo, "-p", name, "-l"],
        None,
        Box::new(move |app, _code, out| {
            let s = &mut app.core.printers;
            if s.opts_reading.as_deref() == Some(n.as_str()) {
                s.opts_reading = None;
            }
            s.opts = Some((n, parse_opts(&out)));
            crate::card::refresh(app);
        }),
    );
    if let Err(e) = res {
        app.core.printers.opts_reading = None;
        app.core.printers.last = Some((e, true));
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

    fn printer(&self) -> Option<&str> {
        match self {
            Change::Add(n) | Change::Remove(n) | Change::Default(n) | Change::Option(n, ..) | Change::TestPage(n) => Some(n),
            Change::Cancel(_) => None,
        }
    }
}

/// Starts a change; the outcome lands in `last` (and the setup note), then everything is read again.
pub fn change(app: &mut App, c: Change) -> Result<String, String> {
    if crate::guest() && fake_dir().is_none() {
        return Err("not on a guest desktop: the printers are the real ones".into());
    }
    if !installed() {
        return Err("CUPS isn't installed: Setup → Printers sets printing up".into());
    }
    if let Some(b) = &app.core.printers.busy {
        return Err(format!("still busy: {b}"));
    }
    let p = c.printer().and_then(|n| app.core.printers.printers.iter().find(|p| p.name == n).cloned());
    if let Some(n) = c.printer()
        && p.is_none()
    {
        return Err(format!("no printer {n:?} (known: {})", names(app).join(", ")));
    }
    if let (Change::Remove(n), Some(p)) = (&c, &p)
        && !p.added
    {
        return Err(format!("{} isn't added: it only shows while it is on the network", label(n)));
    }
    if let Change::Cancel(id) = &c
        && !app.core.printers.jobs.iter().any(|j| &j.id == id)
    {
        return Err(format!("no print job {id}"));
    }
    let argv = c.argv(p.as_ref())?;
    let what = c.describe();
    let done = what.clone();
    let opt = match &c {
        Change::Option(n, k, v) => Some((n.clone(), k.clone(), v.clone())),
        _ => None,
    };
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    crate::fingerprint::run(
        app,
        &refs,
        None,
        Box::new(move |app, code, out| {
            app.core.printers.busy = None;
            let last = if code == Some(0) {
                if let (Some((n, k, v)), Some((on, opts))) = (&opt, app.core.printers.opts.as_mut())
                    && on == n
                    && let Some(o) = opts.iter_mut().find(|o| &o.key == k)
                {
                    o.current = v.clone();
                }
                (format!("{done}: done"), false)
            } else {
                let l = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed").trim().to_string();
                let l = if l.contains("Forbidden") || l.contains("not authorized") { "not allowed: CUPS wants an admin (group wheel or sys)".into() } else { l };
                (format!("{done}: {l}"), true)
            };
            crate::setup::note(app, &last.0, last.1);
            app.core.printers.last = Some(last);
            refresh(app);
        }),
    )?;
    app.core.printers.busy = Some(what.clone());
    Ok(what)
}

pub fn names(app: &App) -> Vec<String> {
    app.core.printers.printers.iter().map(|p| p.name.clone()).collect()
}

/// The printer state for introspection, MCP and the AI: names, states, jobs (no document names).
pub fn state(app: &App) -> Json {
    let s = &app.core.printers;
    json!({
        "installed": s.installed,
        "running": s.running,
        "read": s.read_once,
        "reading": s.reading,
        "printers": s.printers.iter().map(|p| json!({
            "name": p.name, "label": label(&p.name), "added": p.added, "state": p.state, "default": p.default,
            "jobs": s.jobs.iter().filter(|j| j.printer == p.name).count(),
        })).collect::<Vec<_>>(),
        "jobs": s.jobs.iter().map(|j| json!({ "id": j.id, "printer": j.printer, "bytes": j.bytes })).collect::<Vec<_>>(),
        "options": s.opts.as_ref().map(|(n, o)| json!({
            "printer": n,
            "options": o.iter().map(|o| json!({ "key": o.key, "current": o.current, "choices": o.choices })).collect::<Vec<_>>(),
        })),
        "options_reading": s.opts_reading,
        "busy": s.busy,
        "last": s.last.as_ref().map(|(t, e)| json!({ "text": t, "error": e })),
    })
}

/// Sets printing up through the root helper (pkexec, admin password).
pub fn setup(app: &mut App) -> Result<(), String> {
    if crate::guest() {
        return Err("not on a guest desktop: this sets up the real machine".into());
    }
    let helper = luneo_proto::helper("printing-setup");
    if !helper.is_file() || luneo_proto::polkit_action("org.luneo.printing-setup").is_none() {
        return Err("run: sudo pacman -S cups avahi nss-mdns && sudo systemctl enable --now cups.socket avahi-daemon (and add mdns_minimal to /etc/nsswitch.conf)".into());
    }
    if app.core.printers.busy.is_some() {
        return Err("still busy".into());
    }
    let h = helper.to_string_lossy().into_owned();
    crate::fingerprint::run(
        app,
        &["pkexec", &h],
        None,
        Box::new(|app, code, out| {
            app.core.printers.busy = None;
            let last = match code {
                Some(0) => ("printing is set up".to_string(), false),
                Some(126 | 127) => ("not set up: the password dialog was cancelled".to_string(), true),
                _ => (out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("setup failed").trim().to_string(), true),
            };
            crate::setup::note(app, &last.0, last.1);
            app.core.printers.last = Some(last);
            refresh(app);
        }),
    )?;
    app.core.printers.busy = Some("setting up printing".into());
    Ok(())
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
