//! Printers: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "printer.list",
        class: Class::ReadOnly,
        summary: "Printers through CUPS: added ones and driverless printers found on the network (name, added, state, default, jobs) and the print queue. Reading runs in the background (about a second): while \"reading\" is true call it again",
        schema: schema::<Empty>,
        run: printer_list,
        guest: true,
    },
    Def {
        name: "printer.options",
        class: Class::ReadOnly,
        summary: "A printer's options luneo sets (PageSize, Duplex, ColorModel, cupsPrintQuality): current value and choices. Network printers take several seconds: while \"reading\" names it, call again",
        schema: schema::<PrinterParams>,
        run: printer_options,
        guest: true,
    },
    Def {
        name: "printer.set",
        class: Class::Reversible,
        summary: "Change a printer (name from printer.list): default: true makes it the user's default printer; added: true adds a found printer for good (driverless), false removes an added one; option + value set one of printer.options for this user (e.g. Duplex DuplexNoTumble). Runs in the background, printer.list shows the outcome (last)",
        schema: schema::<PrinterSetParams>,
        run: printer_set,
        guest: true,
    },
    Def {
        name: "printer.test_page",
        class: Class::Irreversible,
        summary: "Print CUPS' test page on a printer (uses paper)",
        schema: schema::<PrinterParams>,
        run: printer_test_page,
        guest: true,
    },
    Def {
        name: "printer.cancel",
        class: Class::Irreversible,
        summary: "Cancel a print job (id from printer.list jobs)",
        schema: schema::<PrinterJobParams>,
        run: printer_cancel,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PrinterParams {
    /// Printer (queue) name from printer.list.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PrinterSetParams {
    /// Printer (queue) name from printer.list.
    name: String,
    /// true: the user's default printer.
    default: Option<bool>,
    /// true: add a found printer for good; false: remove an added one.
    added: Option<bool>,
    /// Option key from printer.options (PageSize, Duplex, ColorModel, cupsPrintQuality).
    option: Option<String>,
    /// The option's new value, one of its choices.
    value: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PrinterJobParams {
    /// Job id from printer.list (`queue-N`).
    job: String,
}

pub(super) fn printer_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    crate::printers::refresh(app);
    let st = crate::printers::state(app);
    Ok(Outcome { effect: format!("{} printers", app.core.printers.printers.len()), inverse: None, key: None, state: st })
}

pub(super) fn printer_known(app: &App, name: &str) -> Result<crate::printers::Printer, Error> {
    app.core.printers.printers.iter().find(|p| p.name == name).cloned().ok_or_else(|| {
        let names = crate::printers::names(app);
        Error::new(code::INVALID_PARAMS, format!("no printer {name:?} (known: {}; printer.list reads again)", names.join(", ")))
    })
}

pub(super) fn printer_options(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: PrinterParams = params(p)?;
    printer_known(app, &p.name)?;
    let s = &app.core.printers;
    let have = s.opts.as_ref().filter(|(n, _)| *n == p.name).map(|(_, o)| o.clone());
    if have.is_none() {
        crate::printers::read_opts(app, &p.name);
    }
    let reading = app.core.printers.opts_reading.clone();
    Ok(Outcome {
        effect: format!("options of {}", p.name),
        inverse: None,
        key: None,
        state: json!({
            "printer": p.name,
            "reading": reading,
            "options": have.map(|o| o.iter().map(|o| json!({ "key": o.key, "current": o.current, "choices": o.choices })).collect::<Vec<_>>()),
        }),
    })
}

pub(super) fn printer_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    use crate::printers::Change;
    let p: PrinterSetParams = params(p)?;
    let pr = printer_known(app, &p.name)?;
    let n = p.name.clone();
    let (change, inverse) = match (p.default, p.added, p.option, p.value) {
        (Some(true), None, None, None) => {
            let old = app.core.printers.printers.iter().find(|x| x.default).map(|x| x.name.clone()).filter(|o| *o != n);
            (Change::Default(n), old.map(|o| call("printer.set", json!({ "name": o, "default": true }))))
        }
        (None, Some(true), None, None) => (Change::Add(n.clone()), Some(call("printer.set", json!({ "name": n, "added": false })))),
        (None, Some(false), None, None) => (Change::Remove(n.clone()), pr.added.then(|| call("printer.set", json!({ "name": n, "added": true })))),
        (None, None, Some(k), Some(v)) => {
            let opts = app.core.printers.opts.as_ref().filter(|(on, _)| *on == n).map(|(_, o)| o.clone());
            let old = match &opts {
                Some(o) => {
                    let o = o.iter().find(|o| o.key == k).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("{n} has no option {k}")))?;
                    if !o.choices.contains(&v) {
                        return Err(Error::new(code::INVALID_PARAMS, format!("{k} takes {}", o.choices.join(", "))));
                    }
                    Some(o.current.clone())
                }
                None => None,
            };
            let inv = old.map(|o| call("printer.set", json!({ "name": n, "option": k, "value": o })));
            (Change::Option(n, k, v), inv)
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of: default: true, added: true|false, option + value")),
    };
    let what = change.describe();
    // Each kind of change is its own journal entry; stepping through one option coalesces.
    let key = match &change {
        Change::Default(_) => "printer.default".to_string(),
        Change::Option(n, k, _) => format!("printer.option:{n}:{k}"),
        Change::Add(n) | Change::Remove(n) => format!("printer.added:{n}"),
        _ => "printer.set".into(),
    };
    if !dry {
        crate::printers::change(app, change).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("{what} (running; printer.list shows the outcome)"), inverse, key: Some(key), state: json!({ "printer": p.name }) })
}

pub(super) fn printer_test_page(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PrinterParams = params(p)?;
    printer_known(app, &p.name)?;
    let c = crate::printers::Change::TestPage(p.name.clone());
    let what = c.describe();
    if !dry {
        crate::printers::change(app, c).map_err(failed)?;
    }
    Ok(Outcome { effect: what, inverse: None, key: None, state: json!({ "printer": p.name }) })
}

pub(super) fn printer_cancel(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PrinterJobParams = params(p)?;
    let c = crate::printers::Change::Cancel(p.job.clone());
    let what = c.describe();
    if !dry {
        crate::printers::change(app, c).map_err(failed)?;
    }
    Ok(Outcome { effect: what, inverse: None, key: None, state: json!({ "job": p.job }) })
}
