//! Hibernate after suspend, asked once (C-05). The battery default `hibernate_after_s = 7200`
//! needs the root helper `sleep-delay` (pkexec) before a suspend; a newcomer never asked for
//! that. Until the user decided, an idle or lid suspend is a plain suspend, and after the next
//! resume luneo asks one question ("Hibernate after 2 h" / "Just suspend"). The answer goes to
//! `[idle.battery] hibernate_after_s` through `config.set`, so Setup → Idle shows it and the
//! question never comes again. Dismissing it asks again after a later suspend, at most once a day.
//!
//! Already decided: `hibernate_after_s` written in luneo.toml (`[idle.ac]` or `[idle.battery]`),
//! or luneo's sleep.conf holds a `HibernateDelaySec` (an earlier luneo applied it).
//!
//! Guest test hook: `LUNEO_GUEST_SLEEP=<dir>` (guest only) treats the guest as on battery, reads
//! sleep.conf from `<dir>/luneo.conf`, the helper from `<dir>/sleep-delay`, logind's
//! `CanSuspendThenHibernate` from `<dir>/can` (default "yes"), and replaces the suspend by a log
//! line plus a resume one second later. It never runs pkexec or logind.

use crate::app::App;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

/// luneo's sleep.conf drop-in (written by the `sleep-delay` helper).
const SLEEP_CONF: &str = "/etc/systemd/sleep.conf.d/luneo.conf";
/// The delay the "Hibernate" answer stores (the battery default).
const ANSWER_S: u32 = crate::config::IdleTimes::BATTERY.hibernate_after_s;
/// A dismissed question comes back at most this often.
const AGAIN_S: u64 = 86_400;
const APP: &str = "luneo";
const TAG: &str = "luneo:hibernate-ask";

#[derive(Default)]
pub struct State {
    /// The last suspend was plain because the user hasn't decided: ask after resume.
    armed: bool,
    /// Resumed, waiting for the unlock to ask.
    due: bool,
    /// The question's notification id (0: none shown).
    nid: u32,
}

/// What an idle or lid suspend does about hibernation.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Plan {
    /// Use this delay (0: plain suspend), as configured.
    Use(u32),
    /// Plain suspend, then ask (undecided, and hibernation can be offered).
    PlainAsk,
    /// Plain suspend, never ask (undecided, nothing to offer: no helper or logind says no).
    Plain,
}

/// The decision, without side effects. `after`: the configured delay for the current power
/// source; `explicit`: written in luneo.toml; `written`: sleep.conf's delay; `can` is only
/// asked for when needed (a blocking D-Bus call).
pub fn plan(after: u32, explicit: bool, written: Option<u32>, helper: bool, can: impl FnOnce() -> Option<String>) -> Plan {
    if after == 0 {
        return Plan::Use(0);
    }
    if explicit || written.is_some() {
        return Plan::Use(after);
    }
    if helper && can().as_deref() == Some("yes") { Plan::PlainAsk } else { Plan::Plain }
}

/// The guest's fake sleep directory (`LUNEO_GUEST_SLEEP`), only in a guest.
fn fake() -> Option<PathBuf> {
    crate::guest().then(|| std::env::var_os("LUNEO_GUEST_SLEEP")).flatten().filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn is_fake() -> bool {
    fake().is_some()
}

/// On battery (or the guest's fake battery).
pub fn on_battery(app: &App) -> bool {
    is_fake() || crate::power::on_battery(app)
}

fn conf_path() -> PathBuf {
    fake().map(|d| d.join("luneo.conf")).unwrap_or_else(|| SLEEP_CONF.into())
}

/// The `HibernateDelaySec` luneo's sleep.conf holds.
pub fn sleep_conf_delay() -> Option<u32> {
    parse_delay(&std::fs::read_to_string(conf_path()).ok()?)
}

fn parse_delay(t: &str) -> Option<u32> {
    t.lines().find_map(|l| l.trim().strip_prefix("HibernateDelaySec=")).and_then(|v| v.trim().parse().ok())
}

pub fn helper() -> PathBuf {
    fake().map(|d| d.join("sleep-delay")).unwrap_or_else(|| luneo_proto::helper("sleep-delay"))
}

/// logind's `CanSuspendThenHibernate` (the guest's fake answer).
pub fn can(app: &App) -> Option<String> {
    match fake() {
        Some(d) => Some(std::fs::read_to_string(d.join("can")).map(|s| s.trim().to_string()).unwrap_or_else(|_| "yes".into())),
        None => crate::lock::can(app, "CanSuspendThenHibernate"),
    }
}

/// The user decided for battery (or an earlier luneo applied a delay): no question. Only
/// `[idle.battery]` counts: an AC value says nothing about battery (review C-05).
pub fn decided(app: &App) -> bool {
    app.core.config.idle.hibernate_written(true) || sleep_conf_delay().is_some()
}

/// The plan for the current power source (only that source's written value decides).
pub fn current(app: &App) -> Plan {
    let battery = on_battery(app);
    let idle = &app.core.config.idle;
    plan(idle.times(battery).hibernate_after_s, idle.hibernate_written(battery), sleep_conf_delay(), helper().is_file(), || can(app))
}

/// Before an idle or lid suspend: the delay to use. Arms the question when undecided.
pub fn before_sleep(app: &mut App) -> u32 {
    match current(app) {
        Plan::Use(s) => s,
        Plan::PlainAsk => {
            app.core.lock.ask.armed = true;
            0
        }
        Plan::Plain => 0,
    }
}

/// Woke up: ask now, or once the screen is unlocked.
pub fn resumed(app: &mut App) {
    let s = &mut app.core.lock.ask;
    if !std::mem::take(&mut s.armed) {
        return;
    }
    s.due = true;
    if !crate::lock::is_locked(app) {
        ask(app);
    }
}

/// The screen was unlocked: a question waiting for it comes now.
pub fn unlocked(app: &mut App) {
    if app.core.lock.ask.due {
        ask(app);
    }
}

fn marker() -> PathBuf {
    crate::apptheme::out_dir().with_file_name("hibernate-asked")
}

fn asked_at() -> Option<u64> {
    std::fs::read_to_string(marker()).ok()?.trim().parse().ok()
}

/// Ask again? Never asked, or the last time is a day ago (a clock set back counts as due).
fn due_again(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|t| now < t || now - t >= AGAIN_S)
}

fn ask(app: &mut App) {
    app.core.lock.ask.due = false;
    // Answered in Setup meanwhile, or nothing to offer any more.
    if decided(app) || !helper().is_file() || app.core.notify.is_none() {
        return;
    }
    let now = crate::items::unix_now();
    if !due_again(asked_at(), now) {
        return;
    }
    let m = marker();
    if let Some(d) = m.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&m, now.to_string());
    let nid = crate::notify::notify(
        app,
        crate::notify::Request {
            app: APP.into(),
            summary: "Hibernate on battery?".into(),
            body: "After 2 h of suspend on battery, luneo can save your session to disk, so the battery doesn't run flat. Setup → Idle changes it later.".into(),
            actions: vec![("hibernate".into(), "Hibernate after 2 h".into()), ("suspend".into(), "Just suspend".into())],
            tag: Some(TAG.into()),
            icon: "battery".into(),
            ..Default::default()
        },
    );
    app.core.lock.ask.nid = nid;
}

/// A button of the question (`notify::invoke`): true when it was ours.
pub fn action(app: &mut App, nid: u32, key: &str) -> bool {
    if nid == 0 || app.core.lock.ask.nid != nid {
        return false;
    }
    let v = match key {
        "hibernate" => ANSWER_S,
        "suspend" => 0,
        _ => return true, // the click on the body: no answer (closes like a dismissal)
    };
    app.core.lock.ask.nid = 0;
    let call = luneo_proto::Call {
        name: "config.set".into(),
        params: json!({ "key": "idle.battery.hibernate_after_s", "value": v }),
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        eprintln!("luneod: hibernate answer: {}", e.message);
    }
    true
}

/// Guest fake suspend: logs what a real one would do, resumes a second later.
pub fn fake_sleep(app: &mut App, after: u32) -> Result<(), String> {
    let what = match after {
        0 => "plain suspend".to_string(),
        s if sleep_conf_delay() == Some(s) => "suspend-then-hibernate".to_string(),
        s if helper().is_file() => format!("pkexec sleep-delay {s}, then suspend-then-hibernate"),
        _ => "suspend-then-hibernate (systemd's delay)".to_string(),
    };
    eprintln!("luneod: fake sleep: {what}");
    let t = calloop::timer::Timer::from_duration(Duration::from_secs(1));
    let _ = app.handle().insert_source(t, |_, _, app: &mut App| {
        eprintln!("luneod: fake resume");
        crate::idle::resumed_from_sleep(app);
        resumed(app);
        calloop::timer::TimeoutAction::Drop
    });
    Ok(())
}

/// For introspect (`.idle.hibernate.ask`).
pub fn state(app: &App) -> serde_json::Value {
    let s = &app.core.lock.ask;
    json!({
        "decided": decided(app),
        "explicit": { "ac": app.core.config.idle.hibernate_written(false), "battery": app.core.config.idle.hibernate_written(true) },
        "armed": s.armed,
        "due": s.due,
        "shown": s.nid != 0 && app.core.items.get(&crate::notify::item_id(s.nid)).is_some(),
        "asked_at": asked_at(),
        "fake": is_fake(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yes() -> Option<String> {
        Some("yes".into())
    }

    #[test]
    fn decided_keeps_todays_behaviour() {
        // Explicit config (the author's or an answer) or a delay in sleep.conf: use the value.
        assert_eq!(plan(7200, true, None, true, yes), Plan::Use(7200));
        assert_eq!(plan(7200, false, Some(7200), true, yes), Plan::Use(7200));
        assert_eq!(plan(7200, false, Some(3600), false, || None), Plan::Use(7200));
        assert_eq!(plan(0, true, Some(7200), true, yes), Plan::Use(0));
    }

    #[test]
    fn undecided_is_a_plain_suspend_that_asks() {
        assert_eq!(plan(7200, false, None, true, yes), Plan::PlainAsk);
    }

    #[test]
    fn nothing_to_offer_never_asks() {
        assert_eq!(plan(7200, false, None, false, yes), Plan::Plain);
        assert_eq!(plan(7200, false, None, true, || Some("no".into())), Plan::Plain);
        assert_eq!(plan(7200, false, None, true, || Some("challenge".into())), Plan::Plain);
        assert_eq!(plan(7200, false, None, true, || None), Plan::Plain);
    }

    #[test]
    fn logind_only_asked_when_needed() {
        let never = || -> Option<String> { panic!("asked logind") };
        assert_eq!(plan(0, false, None, true, never), Plan::Use(0));
        assert_eq!(plan(7200, true, None, true, never), Plan::Use(7200));
        assert_eq!(plan(7200, false, None, false, never), Plan::Plain);
    }

    #[test]
    fn once_a_day() {
        assert!(due_again(None, 1000));
        assert!(!due_again(Some(1000), 1000 + AGAIN_S - 1));
        assert!(due_again(Some(1000), 1000 + AGAIN_S));
        assert!(due_again(Some(5000), 1000));
    }

    #[test]
    fn explicit_only_when_written() {
        let set = |t: &str| crate::config::Config::parse(t).expect("parses").idle.hibernate_set;
        assert_eq!(set(""), [false, false]);
        assert_eq!(set("[idle.battery]\nlock_after_s = 300\n"), [false, false]);
        assert_eq!(set("[idle.battery]\nhibernate_after_s = 0\n"), [false, true]);
        assert_eq!(set("[idle.battery]\nhibernate_after_s = 7200\n"), [false, true]);
        assert_eq!(set("[idle.ac]\nhibernate_after_s = 3600\n"), [true, false]);
        // Unanswered: the battery default stays 7200, but the plan is a plain suspend.
        let c = crate::config::Config::parse("").expect("parses");
        assert_eq!(c.idle.battery.hibernate_after_s, 7200);
        assert_eq!(plan(c.idle.battery.hibernate_after_s, c.idle.hibernate_written(true), None, true, yes), Plan::PlainAsk);
    }

    #[test]
    fn ac_value_does_not_decide_battery() {
        // Setup's AC row nudged to 0 (written explicitly): battery stays undecided, no pkexec.
        let c = crate::config::Config::parse("[idle.ac]\nhibernate_after_s = 0\n").expect("parses");
        assert!(c.idle.hibernate_written(false) && !c.idle.hibernate_written(true));
        let i = &c.idle;
        assert_eq!(plan(i.times(true).hibernate_after_s, i.hibernate_written(true), None, true, yes), Plan::PlainAsk);
        assert_eq!(plan(i.times(false).hibernate_after_s, i.hibernate_written(false), None, true, yes), Plan::Use(0));
        // An explicit AC delay is used on AC.
        let c = crate::config::Config::parse("[idle.ac]\nhibernate_after_s = 3600\n").expect("parses");
        let i = &c.idle;
        assert_eq!(plan(i.times(false).hibernate_after_s, i.hibernate_written(false), None, true, yes), Plan::Use(3600));
        assert_eq!(plan(i.times(true).hibernate_after_s, i.hibernate_written(true), None, true, yes), Plan::PlainAsk);
    }

    #[test]
    fn delay_parse() {
        assert_eq!(parse_delay("[Sleep]\nHibernateDelaySec=7200\n"), Some(7200));
        assert_eq!(parse_delay("[Sleep]\n"), None);
    }
}
