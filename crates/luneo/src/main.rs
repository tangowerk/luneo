//! `luneo`: command line interface to luneod (typed JSON lines over the session socket).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use luneo_proto::{Request, Response, method};
use serde_json::{Value as Json, json};

const USAGE: &str = "\
usage: luneo [--json] <command>

  volume [+|-|+N|-N|N|mute|unmute|toggle]   default output (+/- use osd.volume_step)
  mic [+|-|+N|-N|N|mute|unmute|toggle]      default input (no argument: toggle mute)
  brightness [+|-|+N|-N|N]                  display backlight
  workspace <id>                            switch workspace
  close [--yes]                             close the active window (irreversible)
  theme <ember|lunar|glass>                 config.set theme.name
  set <key> <value> | unset <key>           edit luneo.toml (dotted keys)
  osd <volume|brightness|mic|kbd> <value>   show the OSD only
  panel [toggle|show|hide] [pointer]        info panel (default: toggle, keyboard mode)
  item <title> [key=value …]                add a column item (source=cli, kind=notice;
                                            kind=needs urgency=urgent body=… id=…
                                            target='{\"command\":\"…\"}' action=…)
  item rm <id> | item rm source=<s>         remove items
  items | items clear                       list items / dismiss all dismissable

  run <action> [key=value …] [--dry-run] [--yes]
  undo [--dry-run]       revert the newest journal entry
  journal [n]            newest journal entries
  actions                list actions with their params schema
  introspect             surfaces, state, config, actions as JSON
  subscribe [prefix …]   print events until interrupted
  reload                 re-read luneo.toml now
  ping
  raw <method> [json]    send any request";

struct Conn {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next: u64,
}

impl Conn {
    fn open() -> Result<Conn, String> {
        let path = luneo_proto::socket_path()?;
        let stream = UnixStream::connect(&path).map_err(|e| format!("luneod not reachable at {}: {e}", path.display()))?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        Ok(Conn { stream, reader, next: 1 })
    }

    fn call(&mut self, method: &str, params: Json) -> Result<Response, String> {
        let id = self.next;
        self.next += 1;
        let mut line = serde_json::to_vec(&Request { id, method: method.into(), params }).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.stream.write_all(&line).map_err(|e| e.to_string())?;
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

/// JSON when it parses, else a string.
fn value(v: &str) -> Json {
    serde_json::from_str(v).unwrap_or_else(|_| Json::String(v.into()))
}

/// `key=value` arguments → JSON object.
fn kv(args: &[String]) -> Result<Json, String> {
    let mut m = serde_json::Map::new();
    for a in args {
        let (k, v) = a.split_once('=').ok_or_else(|| format!("expected key=value, got {a:?}"))?;
        m.insert(k.into(), value(v));
    }
    Ok(Json::Object(m))
}

/// Action + params for volume/mic (`target` set) or brightness from `+`, `-`, `+N`, `-N`, `N`
/// and the mute words.
fn level(target: Option<&str>, arg: &str) -> Result<(&'static str, Json), String> {
    let mut p = serde_json::Map::new();
    if let Some(t) = target {
        p.insert("target".into(), json!(t));
    }
    let (k, v) = match arg {
        "mute" | "unmute" | "toggle" if target.is_some() => {
            if arg != "toggle" {
                p.insert("mute".into(), json!(arg == "mute"));
            }
            return Ok(("audio.mute", Json::Object(p)));
        }
        "+" => ("step", json!(1)),
        "-" => ("step", json!(-1)),
        a if a.starts_with('+') || a.starts_with('-') => ("delta", json!(a.parse::<i32>().map_err(|_| format!("not a number: {a}"))?)),
        a => ("value", json!(a.parse::<u8>().map_err(|_| format!("expected +, -, +N, -N or N, got {a}"))?)),
    };
    p.insert(k.into(), v);
    Ok((if target.is_some() { "audio.volume" } else { "display.brightness" }, Json::Object(p)))
}

fn run_action(name: &str, params: Json, dry_run: bool, confirm: bool) -> (String, Json) {
    (method::RUN.into(), json!({ "name": name, "params": params, "dry_run": dry_run, "confirm": confirm }))
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |f: &str| {
        let had = args.iter().any(|a| a == f);
        args.retain(|a| a != f);
        had
    };
    let (raw_json, dry_run, yes) = (flag("--json"), flag("--dry-run"), flag("--yes"));
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let a = |i: usize| args.get(i).map(String::as_str);
    let act = |r: Result<(&str, Json), String>| r.map(|(n, p)| run_action(n, p, dry_run, yes));

    let req: Result<(String, Json), String> = match args[0].as_str() {
        "volume" => act(level(Some("output"), a(1).unwrap_or("+"))),
        "mic" => act(level(Some("input"), a(1).unwrap_or("toggle"))),
        "brightness" => act(level(None, a(1).unwrap_or("+"))),
        "workspace" => match a(1).and_then(|v| v.parse::<i64>().ok()) {
            Some(id) => act(Ok(("workspace.focus", json!({ "id": id })))),
            None => Err("workspace <id>".into()),
        },
        "close" => act(Ok(("window.close", json!({})))),
        "theme" => match a(1) {
            Some(t) => act(Ok(("config.set", json!({ "key": "theme.name", "value": t })))),
            None => Err("theme <ember|lunar|glass>".into()),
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
        "panel" => {
            let verb = a(1).unwrap_or("toggle");
            let mode = if args.iter().any(|x| x == "pointer") { json!({ "mode": "pointer" }) } else { json!({}) };
            match verb {
                "toggle" | "pointer" => act(Ok(("panel.toggle", mode))),
                "show" => act(Ok(("panel.show", mode))),
                "hide" => act(Ok(("panel.hide", json!({})))),
                v => Err(format!("panel [toggle|show|hide], got {v:?}")),
            }
        }
        "item" => match a(1) {
            Some("rm") => match a(2) {
                Some(s) if s.starts_with("source=") => act(Ok(("item.remove", json!({ "source": &s[7..] })))),
                Some(id) => act(Ok(("item.remove", json!({ "id": id })))),
                None => Err("item rm <id> | item rm source=<s>".into()),
            },
            Some(title) => kv(&args[2..]).map(|mut p| {
                p["title"] = json!(title);
                if p.get("source").is_none() {
                    p["source"] = json!("cli");
                }
                run_action("item.add", p, dry_run, yes)
            }),
            None => Err("item <title> [key=value …]".into()),
        },
        "items" => match a(1) {
            Some("clear") => act(Ok(("item.clear", json!({})))),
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
    let resp = match Conn::open().and_then(|mut c| c.call(&m, params).map(|r| (c, r))) {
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
