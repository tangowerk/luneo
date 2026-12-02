//! Drives the OSD surface without the daemon (M3a).
//!
//! osd-demo [--theme ember|lunar|glass] [--output NAME] [--hold] [--hidden] [--tour]
//!   --hold    no auto-hide (visible-idle measurements)
//!   --hidden  start hidden
//!   --tour    walk through all themes and OSD kinds, then exit
//!   --snapshot DIR [--scale S]  render every theme × demo value offscreen to DIR/*.pam, then exit
//! stdin: `volume 62`, `brightness 30`, `mic 80`, `mic mute`, `kbd 33`, `theme glass`, `hide`, `quit`
//! SIGUSR1 prints metrics (JSON), SIGUSR2 hides / shows the next demo value.

use std::io::BufRead;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use luneod::app::{self, App};
use luneod::osd::{OsdKind, OsdState};
use luneod::theme::{self, ThemeName};

const DEMO: [(OsdKind, u8, bool); 6] = [
    (OsdKind::Volume, 62, false),
    (OsdKind::Brightness, 45, false),
    (OsdKind::Mic, 80, false),
    (OsdKind::KbdBacklight, 33, false),
    (OsdKind::Volume, 62, true),
    (OsdKind::Mic, 0, true),
];

fn main() {
    let mut theme = ThemeName::Ember;
    let (mut output, mut hold, mut hidden, mut tour) = (None, false, false, false);
    let (mut snapshot, mut scale) = (None::<String>, 1.25f32);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--theme" => theme = args.next().as_deref().and_then(ThemeName::parse).unwrap_or(theme),
            "--output" => output = args.next(),
            "--hold" => hold = true,
            "--hidden" => hidden = true,
            "--tour" => tour = true,
            "--snapshot" => snapshot = args.next(),
            "--scale" => scale = args.next().and_then(|v| v.parse().ok()).unwrap_or(scale),
            other => eprintln!("unknown argument {other}"),
        }
    }

    let (mut app, mut event_loop) = match app::connect(*theme::theme(theme)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("osd-demo: {e}");
            std::process::exit(1);
        }
    };
    if let Some(dir) = snapshot {
        for t in ThemeName::ALL {
            app.set_theme(*theme::theme(t));
            for (i, &(kind, value, muted)) in DEMO.iter().enumerate() {
                let px = app.snapshot_osd(OsdState { kind, value, muted }, scale);
                let (w, h, data) = px.expect("snapshot");
                let path = format!("{dir}/{t:?}-{i}.pam").to_lowercase();
                let mut out = format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
                // PAM is straight alpha.
                for p in data.as_chunks::<4>().0 {
                    let a = p[3] as u32;
                    let un = |c: u8| ((c as u32 * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8;
                    out.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), p[3]]);
                }
                std::fs::write(&path, out).expect("write snapshot");
            }
        }
        println!("{}", app.metrics_json());
        return;
    }
    app.output = output;
    app.hold = hold;
    let handle = event_loop.handle();

    let mut step = 0usize;
    let signals = Signals::new(&[Signal::SIGUSR1, Signal::SIGUSR2, Signal::SIGTERM, Signal::SIGINT]).expect("signals");
    handle
        .insert_source(signals, move |ev, _, app: &mut App| match ev.signal() {
            Signal::SIGUSR1 => {
                println!("{}", app.metrics_json());
            }
            Signal::SIGUSR2 => {
                if app.osd_visible() {
                    app.hide_osd();
                } else {
                    step = (step + 1) % DEMO.len();
                    let (kind, value, muted) = DEMO[step];
                    app.show_osd(OsdState { kind, value, muted });
                }
            }
            _ => app.exit = true,
        })
        .expect("signal source");

    // stdin may be a file or /dev/null (not pollable): then there are no commands.
    handle
        .insert_source(Generic::new(std::io::stdin(), Interest::READ, Mode::Level), |_, _, app: &mut App| {
            let mut line = String::new();
            if std::io::stdin().lock().read_line(&mut line).unwrap_or(0) == 0 {
                return Ok(PostAction::Remove); // EOF
            }
            command(app, line.trim());
            Ok(PostAction::Continue)
        })
        .ok();

    if tour {
        let mut i = 0usize;
        handle
            .insert_source(Timer::immediate(), move |_, _, app: &mut App| {
                let per_theme = DEMO.len();
                if i == ThemeName::ALL.len() * per_theme {
                    app.exit = true;
                    return TimeoutAction::Drop;
                }
                app.set_theme(*theme::theme(ThemeName::ALL[i / per_theme]));
                let (kind, value, muted) = DEMO[i % per_theme];
                app.show_osd(OsdState { kind, value, muted });
                i += 1;
                TimeoutAction::ToDuration(Duration::from_millis(2200))
            })
            .expect("tour timer");
    } else if !hidden {
        let (kind, value, muted) = DEMO[0];
        app.show_osd(OsdState { kind, value, muted });
    }

    while !app.exit {
        event_loop.dispatch(None, &mut app).expect("dispatch");
    }
    println!("{}", app.metrics_json());
}

fn command(app: &mut App, line: &str) {
    let mut it = line.split_whitespace();
    let Some(cmd) = it.next() else { return };
    let arg = it.next();
    match cmd {
        "theme" => match arg.and_then(ThemeName::parse) {
            Some(t) => app.set_theme(*theme::theme(t)),
            None => eprintln!("theme ember|lunar|glass"),
        },
        "hide" => app.hide_osd(),
        "free" => app.free_osd(),
        "metrics" => println!("{}", app.metrics_json()),
        "quit" => app.exit = true,
        _ => match OsdKind::parse(cmd) {
            Some(kind) => {
                let muted = arg == Some("mute");
                let value = arg.and_then(|v| v.parse::<u8>().ok()).map(|v| v.min(100));
                let value = value.or(app.osd_state.filter(|s| s.kind == kind).map(|s| s.value)).unwrap_or(50);
                app.show_osd(OsdState { kind, value, muted });
            }
            None => eprintln!("unknown command: {line}"),
        },
    }
}
