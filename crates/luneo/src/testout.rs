//! `luneo test-output`: luneo-wm's virtual test outputs through luneod (B-11). luneo-wm gives
//! virtual outputs to luneod only; this holds one for as long as it runs (scripts/wm-guest.sh on
//! a luneo-wm host) and captures test outputs.

use std::process::ExitCode;

use luneo_proto::method;
use serde_json::{Value as Json, json};

use super::Conn;

pub const USAGE: &str = "\
usage: luneo test-output create NAME WxH [--scale S] [--app-id A] [--ready FILE] [--pid P]… [--exec CMD…]
       luneo test-output shot NAME FILE.png

  create   a virtual output NAME (LUNEO-TEST-…) on luneo-wm, held until this command ends;
           windows of the processes given with --pid, and with --exec of CMD (run as a child,
           its end ends this command with its status), go there; --app-id: only windows with
           this app id; --ready writes NAME to FILE once the output exists
  shot     a PNG of a test output (LUNEO-TEST-…) through luneod's capture";

pub fn run(args: &[String]) -> ExitCode {
    let r = match args.first().map(String::as_str) {
        Some("create") => create(&args[1..]),
        Some("shot") => shot(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("luneo test-output: {e}");
            ExitCode::FAILURE
        }
    }
}

fn call(conn: &mut Conn, params: Json) -> Result<Json, String> {
    let r = conn.call(method::TEST_OUTPUT, params)?;
    match r.error {
        Some(e) => Err(e.message),
        None => Ok(r.result.unwrap_or(Json::Null)),
    }
}

/// The arguments of `create`.
#[derive(Debug, Default, PartialEq)]
struct Create {
    name: String,
    w: i64,
    h: i64,
    scale: f64,
    app_id: String,
    ready: Option<String>,
    pids: Vec<i32>,
    exec: Option<Vec<String>>,
}

fn parse_create(args: &[String]) -> Result<Create, String> {
    let a = |i: usize| args.get(i);
    let name = a(0).ok_or("missing NAME (LUNEO-TEST-…)")?.clone();
    let (w, h) = a(1).and_then(|s| s.split_once('x')).ok_or("missing size WxH")?;
    let (w, h) = (w.parse().map_err(|_| "bad width")?, h.parse().map_err(|_| "bad height")?);
    let mut c = Create { name, w, h, scale: 1.0, ..Default::default() };
    let mut i = 2;
    while let Some(arg) = a(i) {
        let v = || a(i + 1).ok_or(format!("{arg}: missing value"));
        match arg.as_str() {
            "--scale" => c.scale = v()?.parse().map_err(|_| "bad scale")?,
            "--app-id" => c.app_id = v()?.clone(),
            "--ready" => c.ready = Some(v()?.clone()),
            "--pid" => c.pids.push(v()?.parse().map_err(|_| "bad pid")?),
            "--exec" => {
                c.exec = Some(args[i + 1..].to_vec()).filter(|x| !x.is_empty());
                c.exec.as_ref().ok_or("--exec: missing command")?;
                break;
            }
            other => return Err(format!("unknown argument {other}")),
        }
        i += 2;
    }
    Ok(c)
}

fn create(args: &[String]) -> Result<(), String> {
    let c = parse_create(args)?;
    let mut conn = Conn::open()?;
    // With --exec this process is claimed: its child (and the child's children) descend from it.
    call(
        &mut conn,
        json!({
            "action": "create", "name": c.name, "width": c.w, "height": c.h, "scale": c.scale,
            "app_id": c.app_id, "pids": c.pids, "claim_self": c.exec.is_some(),
        }),
    )?;
    println!("{}", json!({ "output": c.name }));
    if let Some(f) = &c.ready {
        std::fs::write(f, format!("{}\n", c.name)).map_err(|e| format!("{f}: {e}"))?;
    }
    if let Some(cmd) = c.exec {
        let mut child = luneo_proto::spawn::command(&cmd[0]).args(&cmd[1..]).spawn().map_err(|e| format!("{}: {e}", cmd[0]))?;
        // Its end ends the output (this process exits with its status).
        std::thread::spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
            std::process::exit(code);
        });
    }
    // The output lasts while this connection is open: hold it until killed or luneod goes.
    loop {
        conn.read()?;
    }
}

fn shot(args: &[String]) -> Result<(), String> {
    let (Some(name), Some(file)) = (args.first(), args.get(1)) else { return Err("shot NAME FILE.png".into()) };
    let file = std::path::absolute(file).map_err(|e| format!("{file}: {e}"))?;
    let r = call(&mut Conn::open()?, json!({ "action": "shot", "name": name, "file": file }))?;
    println!("{r}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn create_takes_the_holder_line_of_wm_guest() {
        let c = parse_create(&v("LUNEO-TEST-wm-b 800x600 --app-id g --ready /tmp/r --pid 7 --exec run.sh --scale 2")).unwrap();
        assert_eq!(
            c,
            Create {
                name: "LUNEO-TEST-wm-b".into(),
                w: 800,
                h: 600,
                scale: 1.0,
                app_id: "g".into(),
                ready: Some("/tmp/r".into()),
                pids: vec![7],
                exec: Some(v("run.sh --scale 2")),
            }
        );
        assert!(parse_create(&v("LUNEO-TEST-x 800")).is_err());
        assert!(parse_create(&v("LUNEO-TEST-x 800x600 --exec")).is_err());
        assert!(parse_create(&v("LUNEO-TEST-x 800x600 --bogus 1")).is_err());
    }
}
