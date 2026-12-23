//! Diagnosis tools for coding agents (M13c, MCP group `debug`): process figures like
//! scripts/measure-*.sh, the journal, core dumps, system health and the output of programs
//! started with `app:exec`. All only read; the author decided they need no grant (SPEC 2026-12-05).
//!
//! Everything runs on a helper thread (`capture::out::background`): /proc reads are cheap, but
//! sampling waits and journalctl/coredumpctl may take a moment.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::capture::agent::Reply;

pub const PROCESS: &str = "debug_process";
pub const JOURNAL: &str = "debug_journal";
pub const CORES: &str = "debug_coredumps";
pub const HEALTH: &str = "debug_health";
pub const OUTPUT: &str = "debug_output";

const SAMPLE_MAX: f64 = 30.0;
const LINES_DEFAULT: usize = 60;
const LINES_MAX: usize = 500;
/// A reply stays below ~8k tokens.
const REPLY_MAX: usize = 30_000;

pub fn is_tool(name: &str) -> bool {
    matches!(name, PROCESS | JOURNAL | CORES | HEALTH | OUTPUT)
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": PROCESS,
            "description": "Figures of running processes (like scripts/measure-luneod.sh): memory as PSS / Pss_Anon / RSS / swap from smaps_rollup, threads, CPU time, state, age, open fds. `pid`, or `name` (process name or executable basename; all matches, at most 20). sample: seconds (≤ 30) to watch: adds CPU % and wakeups per second (context switches of all threads) over that time. children: true also lists the child processes.",
            "inputSchema": { "type": "object", "properties": {
                "pid": { "type": "integer" },
                "name": { "type": "string" },
                "sample": { "type": "number", "description": "seconds to measure CPU % and wakeups/s (default 0: no sampling)" },
                "children": { "type": "boolean" }
            } }
        }),
        json!({
            "name": JOURNAL,
            "description": "Read the systemd journal (newest last): `unit` (a user unit like luneod or app-…, with system: true a system unit), `pid`, `since` (\"-10min\", \"2026-12-05 14:00\", \"today\"), `grep` (regular expression, case-insensitive), `priority` (err, warning, info …: that or more important), `lines` (default 60, at most 500). system: true reads the system journal instead of the user's (as far as the user may).",
            "inputSchema": { "type": "object", "properties": {
                "unit": { "type": "string" },
                "pid": { "type": "integer" },
                "since": { "type": "string" },
                "grep": { "type": "string" },
                "priority": { "type": "string" },
                "lines": { "type": "integer" },
                "system": { "type": "boolean" }
            } }
        }),
        json!({
            "name": CORES,
            "description": "Core dumps saved by systemd-coredump: without `pid` the list since `since` (default \"-1day\"); with `pid` the details of that crash (signal, executable, command line, stack trace of the crashing thread).",
            "inputSchema": { "type": "object", "properties": {
                "pid": { "type": "integer" },
                "since": { "type": "string" }
            } }
        }),
        json!({
            "name": HEALTH,
            "description": "System health at a glance: load, CPU / memory / IO pressure (PSI), memory and swap, temperatures, battery, disk space, failed systemd units (user and system), uptime.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": OUTPUT,
            "description": "stdout/stderr of a program started with app:exec: by its `pid` (from the app:exec reply) or the log `file`; `lines` from the end (default 60, at most 500), `grep` filters (regular expression). Also says whether it still runs or its exit code.",
            "inputSchema": { "type": "object", "properties": {
                "pid": { "type": "integer" },
                "file": { "type": "string" },
                "lines": { "type": "integer" },
                "grep": { "type": "string" }
            } }
        }),
    ]
}

pub fn call(app: &mut App, tool: &str, args: Json, reply: Reply) {
    let tool = tool.to_string();
    let target = (tool == OUTPUT).then(|| output_target(app, &args));
    crate::capture::out::background(
        app,
        "luneo-diag",
        move || match tool.as_str() {
            PROCESS => process(&args),
            JOURNAL => journal(&args),
            CORES => cores(&args),
            HEALTH => Ok(health()),
            _ => match target {
                Some(Ok((path, state))) => output(&path, &state, &args),
                Some(Err(e)) => Err(e),
                None => Err("unknown tool".into()),
            },
        },
        move |app: &mut App, r: Result<String, String>| reply(app, r.map(|t| (clip(t), Vec::new()))),
    );
}

fn clip(mut s: String) -> String {
    if s.len() > REPLY_MAX {
        let mut cut = s.len() - REPLY_MAX;
        while !s.is_char_boundary(cut) {
            cut += 1;
        }
        s = format!("… (first {cut} bytes left out)\n{}", &s[cut..]);
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Processes

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// kB fields of a /proc key: value file.
fn kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok())
}

fn mb(kb: Option<u64>) -> String {
    kb.map_or("?".into(), |k| format!("{:.1} MB", k as f64 / 1024.0))
}

/// Fields of /proc/<pid>/stat after the command name.
fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let s = read(format!("/proc/{pid}/stat"));
    let rest = &s[s.rfind(')')? + 2..];
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// utime + stime in clock ticks.
fn cpu_ticks(pid: u32) -> Option<u64> {
    let f = stat_fields(pid)?;
    // fields after the name start at stat field 3 (state): utime is field 14, stime 15.
    Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
}

/// Voluntary + involuntary context switches of all threads.
fn switches(pid: u32) -> u64 {
    let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return 0 };
    rd.flatten()
        .map(|t| {
            let s = read(t.path().join("status"));
            kb(&s, "voluntary_ctxt_switches").unwrap_or(0) + kb(&s, "nonvoluntary_ctxt_switches").unwrap_or(0)
        })
        .sum()
}

fn hz() -> f64 {
    // SAFETY: plain sysconf.
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 { v as f64 } else { 100.0 }
}

fn uptime_s() -> f64 {
    read("/proc/uptime").split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

fn comm(pid: u32) -> String {
    read(format!("/proc/{pid}/comm")).trim().to_string()
}

fn cmdline(pid: u32) -> String {
    let c = read(format!("/proc/{pid}/cmdline")).replace('\0', " ");
    let c = c.trim();
    if c.chars().count() > 200 { format!("{}…", c.chars().take(200).collect::<String>()) } else { c.to_string() }
}

fn pids() -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut v: Vec<u32> = rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
    v.sort_unstable();
    v
}

fn children_of(pid: u32) -> Vec<u32> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return v };
    for t in rd.flatten() {
        for c in read(t.path().join("children")).split_whitespace() {
            if let Ok(c) = c.parse() {
                v.push(c);
            }
        }
    }
    v
}

fn find_by_name(name: &str) -> Vec<u32> {
    let me = std::process::id();
    pids()
        .into_iter()
        .filter(|&p| p != me)
        .filter(|&p| {
            comm(p) == name
                || std::fs::read_link(format!("/proc/{p}/exe"))
                    .ok()
                    .and_then(|e| e.file_name().map(|n| n.to_string_lossy() == name))
                    .unwrap_or(false)
        })
        .take(20)
        .collect()
}

fn describe(pid: u32) -> String {
    let status = read(format!("/proc/{pid}/status"));
    if status.is_empty() {
        return format!("pid {pid}: gone or not readable");
    }
    let smaps = read(format!("/proc/{pid}/smaps_rollup"));
    let threads = kb(&status, "Threads").unwrap_or(0);
    let state = status.lines().find_map(|l| l.strip_prefix("State:")).unwrap_or("?").trim().to_string();
    let f = stat_fields(pid).unwrap_or_default();
    let ticks = cpu_ticks(pid).unwrap_or(0) as f64 / hz();
    let start = f.get(19).and_then(|v| v.parse::<f64>().ok()).map(|t| uptime_s() - t / hz());
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count().to_string()).unwrap_or("?".into());
    let mem = if smaps.is_empty() {
        format!("RSS {} (smaps not readable)", mb(kb(&status, "VmRSS")))
    } else {
        format!(
            "PSS {} (anon {}, file {}), RSS {}, swap {}",
            mb(kb(&smaps, "Pss")),
            mb(kb(&smaps, "Pss_Anon")),
            mb(kb(&smaps, "Pss_File")),
            mb(kb(&smaps, "Rss")),
            mb(kb(&smaps, "Swap"))
        )
    };
    format!(
        "pid {pid} {} [{state}]: {mem}; {threads} threads, {fds} fds, CPU time {ticks:.1} s, running {}\n  {}",
        comm(pid),
        start.map_or("?".into(), age),
        cmdline(pid)
    )
}

fn age(s: f64) -> String {
    let s = s.max(0.0) as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..86400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

fn process(args: &Json) -> Result<String, String> {
    let list: Vec<u32> = match (args["pid"].as_u64(), args["name"].as_str()) {
        (Some(p), _) => vec![p as u32],
        (None, Some(n)) => find_by_name(n),
        (None, None) => return Err("pid or name needed".into()),
    };
    if list.is_empty() {
        return Err(format!("no process named {:?}", args["name"].as_str().unwrap_or("")));
    }
    let sample = args["sample"].as_f64().unwrap_or(0.0).clamp(0.0, SAMPLE_MAX);
    let before: Vec<(u64, u64)> = list.iter().map(|&p| (switches(p), cpu_ticks(p).unwrap_or(0))).collect();
    let t0 = Instant::now();
    if sample > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(sample));
    }
    let dt = t0.elapsed().as_secs_f64();
    let mut out = Vec::new();
    for (i, &p) in list.iter().enumerate() {
        let mut s = describe(p);
        if sample > 0.0 {
            let (w0, c0) = before[i];
            let (w1, c1) = (switches(p), cpu_ticks(p).unwrap_or(c0));
            s.push_str(&format!(
                "\n  over {dt:.1} s: {:.2} wakeups/s, CPU {:.2} %",
                w1.saturating_sub(w0) as f64 / dt,
                c1.saturating_sub(c0) as f64 / hz() / dt * 100.0
            ));
        }
        if args["children"].as_bool() == Some(true) {
            for c in children_of(p) {
                for line in describe(c).lines() {
                    s.push_str(&format!("\n    {line}"));
                }
            }
        }
        out.push(s);
    }
    Ok(out.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// Journal and core dumps

fn run(cmd: &mut Command) -> Result<String, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.output().map_err(|e| format!("{name}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && text.trim().is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{name}: {}", err.trim()));
    }
    Ok(text)
}

fn lines(args: &Json) -> usize {
    args["lines"].as_u64().map_or(LINES_DEFAULT, |n| n as usize).clamp(1, LINES_MAX)
}

/// Rejects option-like values (they go to journalctl as separate arguments, never through a shell).
fn arg(v: &str) -> Result<&str, String> {
    if v.starts_with('-') && !v.chars().skip(1).all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("{v:?}: not a value"));
    }
    Ok(v)
}

fn journal(args: &Json) -> Result<String, String> {
    let mut cmd = crate::spawn::command("journalctl");
    cmd.args(["--no-pager", "-q", "-o", "short-iso"]);
    let system = args["system"].as_bool() == Some(true);
    if !system {
        cmd.arg("--user");
    }
    if let Some(u) = args["unit"].as_str() {
        cmd.args(["-u", arg(u)?]);
    }
    if let Some(p) = args["pid"].as_u64() {
        cmd.arg(format!("_PID={p}"));
    }
    if let Some(s) = args["since"].as_str() {
        cmd.arg(format!("--since={}", arg(s)?));
    }
    if let Some(g) = args["grep"].as_str() {
        cmd.args(["-i", "-g", arg(g)?]);
    }
    if let Some(p) = args["priority"].as_str() {
        cmd.args(["-p", arg(p)?]);
    }
    cmd.args(["-n", &lines(args).to_string()]);
    let text = run(&mut cmd)?;
    Ok(if text.trim().is_empty() { "no entries".into() } else { text })
}

fn cores(args: &Json) -> Result<String, String> {
    if let Some(pid) = args["pid"].as_u64() {
        let text = run(crate::spawn::command("coredumpctl").args(["info", "--no-pager", &pid.to_string()]))?;
        // The crashing thread's stack comes first; other threads follow at length.
        let mut out = Vec::new();
        let mut threads = 0;
        for l in text.lines() {
            if l.trim_start().starts_with("Stack trace of thread") {
                threads += 1;
                if threads > 1 {
                    out.push("  … (other threads left out)".to_string());
                    break;
                }
            }
            out.push(l.to_string());
        }
        return Ok(out.join("\n"));
    }
    let since = args["since"].as_str().unwrap_or("-1day");
    let text = run(crate::spawn::command("coredumpctl").args(["list", "--no-pager", "--no-legend", &format!("--since={}", arg(since)?)]))
        .unwrap_or_default();
    // coredumpctl pads its columns widely.
    let text: Vec<String> = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    Ok(if text.is_empty() { format!("no core dumps since {since}") } else { text.join("\n") })
}

// ---------------------------------------------------------------------------------------------
// Health

fn health() -> String {
    let mut s = String::new();
    let load = read("/proc/loadavg");
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    s.push_str(&format!(
        "Load: {} ({cpus} CPUs), up {}\n",
        load.split_whitespace().take(3).collect::<Vec<_>>().join(" "),
        age(uptime_s())
    ));
    let mut psi = Vec::new();
    for r in ["cpu", "memory", "io"] {
        let t = read(format!("/proc/pressure/{r}"));
        if let Some(l) = t.lines().next() {
            let avg = |k: &str| l.split_whitespace().find_map(|f| f.strip_prefix(k)).unwrap_or("?").to_string();
            psi.push(format!("{r} {}/{}/{} %", avg("avg10="), avg("avg60="), avg("avg300=")));
        }
    }
    s.push_str(&format!("Pressure (some, avg 10 s/60 s/300 s): {}\n", psi.join("; ")));
    let mi = read("/proc/meminfo");
    s.push_str(&format!(
        "Memory: {} available of {}; swap {} free of {}\n",
        gb(kb(&mi, "MemAvailable")),
        gb(kb(&mi, "MemTotal")),
        gb(kb(&mi, "SwapFree")),
        gb(kb(&mi, "SwapTotal"))
    ));
    s.push_str(&format!("Temperatures: {}\n", temps()));
    if let Some(b) = battery() {
        s.push_str(&format!("Battery: {b}\n"));
    }
    s.push_str(&format!("Disks: {}\n", disks()));
    let failed = |user: bool| {
        let mut c = crate::spawn::command("systemctl");
        if user {
            c.arg("--user");
        }
        c.args(["list-units", "--failed", "--no-legend", "--plain", "--no-pager"]);
        run(&mut c).map(|t| t.lines().filter_map(|l| l.split_whitespace().next().map(str::to_string)).collect::<Vec<_>>())
    };
    for (label, user) in [("Failed user units", true), ("Failed system units", false)] {
        match failed(user) {
            Ok(v) if v.is_empty() => s.push_str(&format!("{label}: none\n")),
            Ok(v) => s.push_str(&format!("{label}: {}\n", v.join(", "))),
            Err(e) => s.push_str(&format!("{label}: {e}\n")),
        }
    }
    s
}

fn gb(kb: Option<u64>) -> String {
    kb.map_or("?".into(), |k| format!("{:.1} GB", k as f64 / 1048576.0))
}

/// The hottest sensor per hwmon device (°C).
fn temps() -> String {
    let Ok(rd) = std::fs::read_dir("/sys/class/hwmon") else { return "unknown".into() };
    let mut v: Vec<(String, f64)> = Vec::new();
    for d in rd.flatten() {
        let p = d.path();
        let name = read(p.join("name")).trim().to_string();
        let Ok(files) = std::fs::read_dir(&p) else { continue };
        let max = files
            .flatten()
            .filter(|f| {
                let n = f.file_name();
                let n = n.to_string_lossy();
                n.starts_with("temp") && n.ends_with("_input")
            })
            .filter_map(|f| read(f.path()).trim().parse::<f64>().ok())
            .map(|m| m / 1000.0)
            .filter(|c| *c > -40.0 && *c < 150.0)
            .fold(None, |a: Option<f64>, c| Some(a.map_or(c, |a| a.max(c))));
        if let Some(c) = max {
            v.push((name, c));
        }
    }
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    if v.is_empty() {
        return "no sensors".into();
    }
    v.iter().map(|(n, c)| format!("{n} {c:.0} °C")).collect::<Vec<_>>().join(", ")
}

fn battery() -> Option<String> {
    let rd = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let p = rd.flatten().map(|e| e.path()).find(|p| read(p.join("type")).trim() == "Battery")?;
    let cap = read(p.join("capacity")).trim().to_string();
    let status = read(p.join("status")).trim().to_string();
    let power = read(p.join("power_now")).trim().parse::<f64>().ok().map(|uw| format!(", {:.1} W", uw / 1e6));
    let health = match (read(p.join("energy_full")).trim().parse::<f64>(), read(p.join("energy_full_design")).trim().parse::<f64>()) {
        (Ok(f), Ok(d)) if d > 0.0 => format!(", health {:.0} %", f / d * 100.0),
        _ => String::new(),
    };
    Some(format!("{cap} % {status}{}{health}", power.unwrap_or_default()))
}

fn disks() -> String {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    for m in ["/", home.as_str(), "/tmp"] {
        let Ok(c) = std::ffi::CString::new(m) else { continue };
        // SAFETY: statvfs fills the struct we own.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            continue;
        }
        if seen.contains(&st.f_fsid) {
            continue;
        }
        seen.push(st.f_fsid);
        let total = st.f_blocks as f64 * st.f_frsize as f64;
        let free = st.f_bavail as f64 * st.f_frsize as f64;
        if total > 0.0 {
            out.push(format!("{m} {:.0} GB free of {:.0} GB ({:.0} % used)", free / 1e9, total / 1e9, (1.0 - free / total) * 100.0));
        }
    }
    out.join("; ")
}

// ---------------------------------------------------------------------------------------------
// Output of app:exec

/// The log file and a state line for `debug:output` (read on the loop: the pid map lives there).
fn output_target(app: &App, args: &Json) -> Result<(PathBuf, String), String> {
    if let Some(pid) = args["pid"].as_u64() {
        let pid = pid as u32;
        let path = app.cap.launch.logs.get(&pid).cloned().ok_or(format!("pid {pid} wasn't started with app:exec here"))?;
        let state = match crate::capture::launch::exit_of(app, pid) {
            Some(Some(c)) => format!("exited with code {c}"),
            Some(None) => "killed by a signal".into(),
            None if Path::new(&format!("/proc/{pid}")).exists() => "still running".into(),
            None => "ended".into(),
        };
        return Ok((path, state));
    }
    let file = args["file"].as_str().ok_or("pid or file needed")?;
    let path = PathBuf::from(file);
    // Only logs app:exec wrote: this is no general file reader.
    let dir = crate::capture::launch::log_folder();
    let ok = path.parent().is_some_and(|p| p == dir) && path.extension().is_some_and(|e| e == "log");
    if !ok {
        return Err(format!("file must be an app:exec log in {}", dir.display()));
    }
    Ok((path, String::new()))
}

fn output(path: &Path, state: &str, args: &Json) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let re = match args["grep"].as_str() {
        Some(g) => Some(regex_lite::RegexBuilder::new(g).case_insensitive(true).build().map_err(|e| e.to_string())?),
        None => None,
    };
    let all: Vec<&str> = text.lines().filter(|l| re.as_ref().is_none_or(|r| r.is_match(l))).collect();
    let n = lines(args);
    let shown = &all[all.len().saturating_sub(n)..];
    let mut head = format!("{} ({} lines", path.display(), text.lines().count());
    if re.is_some() {
        head.push_str(&format!(", {} matching", all.len()));
    }
    head.push(')');
    if !state.is_empty() {
        head.push_str(&format!("; {state}"));
    }
    Ok(format!("{head}\n{}", shown.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_proc_fields() {
        assert_eq!(kb("Pss:   1234 kB\nRss: 9 kB", "Pss"), Some(1234));
        assert_eq!(kb("Threads:\t7", "Threads"), Some(7));
        let me = std::process::id();
        assert!(cpu_ticks(me).is_some());
        assert!(describe(me).contains("PSS"));
    }

    #[test]
    fn rejects_options() {
        assert!(arg("--output=x").is_err());
        assert!(arg("-10min").is_ok());
        assert!(arg("luneod").is_ok());
    }
}
