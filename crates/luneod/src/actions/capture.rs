//! Screenshots and recordings: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "capture.start",
        class: Class::ReadOnly,
        summary: "Screenshot, text recognition, ask the AI about the screen, colour picker, or screen recording (target select opens the selection overlay; record while recording stops it)",
        schema: schema::<CaptureParams>,
        run: capture_start,
        guest: true,
    },
    Def {
        name: "capture.edit",
        class: Class::ReadOnly,
        summary: "Open the annotation editor (arrows, boxes, text, numbers, pixelate, crop) for an image: a file, the clipboard image, or by default the latest screenshot",
        schema: schema::<EditParams>,
        run: capture_edit,
        guest: true,
    },
    Def {
        name: "capture.stop",
        class: Class::ReadOnly,
        summary: "Stop the running screen recording (the file is kept)",
        schema: schema::<Empty>,
        run: capture_stop,
        guest: true,
    },
    Def {
        name: "capture.pause",
        class: Class::ReadOnly,
        summary: "Pause or resume the running screen recording",
        schema: schema::<Empty>,
        run: capture_pause,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureParams {
    /// screenshot (default), edit, text, ask, explain, translate, color or record.
    mode: Option<String>,
    /// select (overlay, default), monitor or window (the active one).
    target: Option<String>,
    /// Monitor for target monitor (default: the focused one).
    output: Option<String>,
    /// Seconds to wait (with a countdown) before a monitor or window capture.
    delay: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct EditParams {
    /// Image file (PNG or JPEG); default: the latest screenshot.
    file: Option<String>,
    /// Edit the image on the clipboard instead.
    clipboard: Option<bool>,
    /// Edit this clipboard history entry (an image).
    clipboard_id: Option<u64>,
}

pub(super) fn capture_start(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::capture::{Mode, Target};
    let p: CaptureParams = params(p)?;
    let mode = match p.mode.as_deref() {
        None => Mode::Shot,
        Some(m) => Mode::parse(m)
            .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("mode {m:?}: expected screenshot, text, ask, color or record")))?,
    };
    let target = match p.target.as_deref() {
        None | Some("select") => Target::Select,
        Some("monitor") => Target::Monitor(p.output.clone()),
        Some("window") => Target::Window,
        Some(t) => return Err(Error::new(code::INVALID_PARAMS, format!("target {t:?}: expected select, monitor or window"))),
    };
    let delay = p.delay.unwrap_or(0).min(30);
    if !dry {
        crate::capture::start(app, mode, target.clone(), delay).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("capture {mode:?} {target:?}"), inverse: None, key: None, state: Json::Null })
}

pub(super) fn capture_edit(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::clipboard::Kind;
    let p: EditParams = params(p)?;
    crate::capture::edit::check().map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    let (file, out) = if let Some(f) = &p.file {
        (std::path::PathBuf::from(crate::capture::expand_home(f)), None)
    } else if p.clipboard == Some(true) || p.clipboard_id.is_some() {
        let entries = app.clip.entries();
        let e = match p.clipboard_id {
            Some(id) => entries.iter().find(|e| e.id == id),
            None => entries.first(),
        };
        let Some(e) = e.filter(|e| e.kind == Kind::Image).cloned() else {
            return Err(failed("the clipboard holds no image".to_string()));
        };
        (app.clip.path(&e), Some(crate::capture::edit::clipboard_out(app)))
    } else {
        let Some(f) = crate::capture::edit::last_screenshot(app) else {
            return Err(failed("no screenshot found".to_string()));
        };
        (f, None)
    };
    if !dry {
        // From the clipboard: the result goes back there (saving or closing with changes).
        match out {
            Some(o) => crate::capture::edit::open_clipboard(app, &file, o),
            None => crate::capture::edit::open(app, &file, None, None),
        }
        .map_err(failed)?;
    }
    Ok(Outcome { effect: format!("editor opened for {}", file.display()), inverse: None, key: None, state: Json::Null })
}

pub(super) fn capture_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !crate::capture::video::running(app) {
        return Err(failed("no recording is running".to_string()));
    }
    if !dry {
        crate::capture::video::stop(app);
    }
    Ok(Outcome { effect: "recording stopped".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn capture_pause(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !crate::capture::video::running(app) {
        return Err(failed("no recording is running".to_string()));
    }
    let effect = if dry {
        "recording paused/resumed".to_string()
    } else {
        match crate::capture::video::toggle_pause(app) {
            Some(true) => "recording paused".into(),
            Some(false) => "recording resumed".into(),
            None => return Err(failed("the recording is still starting".to_string())),
        }
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}
