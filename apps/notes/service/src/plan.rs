//! What to say now, and when to look again.

use std::path::PathBuf;

use luneo_notes_store::task::{self, Task};
use luneo_notes_store::{Note, id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A task with a date, and the note it is in.
#[derive(Clone, Debug)]
pub struct Item {
    pub path: String,
    pub title: String,
    pub task: Task,
}

pub fn items(notes: &[Note]) -> Vec<Item> {
    let one = |n: &Note| task::open(&n.text).into_iter().filter(|t| t.due.is_some()).map(|task| Item { path: n.path.clone(), title: n.title.clone(), task }).collect::<Vec<_>>();
    notes.iter().flat_map(one).collect()
}

/// What was said already.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Every task due up to here (seconds since 1970).
    until: i64,
    /// The last day (since 1970) whose morning notification is through.
    pub morning: i64,
}

fn file() -> PathBuf {
    luneo_proto::apps::dir("notes").join("reminded.json")
}

impl State {
    /// The first time nothing old is brought up.
    pub fn read(now: i64) -> State {
        let s = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
        s.unwrap_or(State { until: now, morning: task::local(now).day })
    }

    pub fn keep(&self) {
        let p = file();
        let tmp = p.with_extension("tmp");
        let r = p.parent().map_or(Ok(()), std::fs::create_dir_all);
        let r = r.and_then(|()| std::fs::write(&tmp, serde_json::to_vec(self).unwrap_or_default())).and_then(|()| std::fs::rename(&tmp, &p));
        if let Err(e) = r {
            eprintln!("luneo-remind: {}: {e}", p.display());
        }
    }
}

pub struct Plan {
    pub toasts: Vec<Value>,
    pub state: State,
    pub next: Option<i64>,
}

/// More tasks than this at once (after days away) come in one notification.
const SINGLE: usize = 3;

pub fn plan(items: &[Item], s: &State, now: i64, morning: Option<u16>) -> Plan {
    let n = task::local(now);
    // A clock that ran ahead and was put right.
    let until = s.until.min(now);
    let at = |i: &Item| i.task.due.and_then(|d| Some(task::epoch(d.day, d.min?)));
    let mut due: Vec<(i64, &Item)> = items.iter().filter_map(|i| Some((at(i)?, i))).collect();
    due.sort_by_key(|d| d.0);
    let new: Vec<&Item> = due.iter().filter(|d| d.0 > until && d.0 <= now).map(|d| d.1).collect();
    let mut toasts = Vec::new();
    if new.len() > SINGLE {
        toasts.push(many(&format!("{} tasks are due", new.len()), &new, n.day, "due"));
    } else {
        toasts.extend(new.iter().map(|i| one(i)));
    }
    let mut state = State { until: now, morning: s.morning.min(n.day) };
    let mut next = due.iter().map(|d| d.0).find(|t| *t > now);
    if let Some(m) = morning {
        if n.min >= m && state.morning < n.day {
            state.morning = n.day;
            // Those said a moment ago aren't repeated.
            let mut day: Vec<&Item> = items.iter().filter(|i| !new.iter().any(|x| std::ptr::eq(*x, *i))).filter(|i| i.task.due.is_some_and(|d| d.day < n.day || d.day == n.day && d.min.is_none())).collect();
            day.sort_by_key(|i| i.task.due);
            let old = day.iter().filter(|i| i.task.due.is_some_and(|d| d.day < n.day)).count();
            let title = match (day.len() - old, old) {
                (t, 0) => format!("{t} for today"),
                (0, o) => format!("{o} overdue"),
                (t, o) => format!("{t} for today, {o} overdue"),
            };
            if !day.is_empty() {
                toasts.push(many(&title, &day, n.day, "morning"));
            }
        }
        // The next morning there is something to say; one with a time is overdue the day after.
        let first = n.day + i64::from(state.morning >= n.day);
        let days = items.iter().filter_map(|i| i.task.due).map(|d| (d.day + i64::from(d.min.is_some())).max(first)).min();
        next = next.into_iter().chain(days.map(|d| task::epoch(d, m))).min();
    }
    Plan { toasts, state, next }
}

fn one(i: &Item) -> Value {
    let place = |cmd: &str| json!({ "cmd": cmd, "path": i.path, "at": i.task.at, "line": i.task.line });
    let mut later = place("later");
    later["minutes"] = json!(60);
    let time = i.task.due.and_then(|d| d.min).map_or(String::new(), task::clock);
    json!({
        "tag": format!("{}:{}", i.path, i.task.line), "title": i.task.text, "body": format!("{time} · {}", i.title), "icon": "appointment-soon",
        "buttons": [
            { "label": "Open", "action": "open", "params": { "note": id(&i.path) } },
            { "label": "Done", "send": place("done") },
            { "label": "In 1 hour", "send": later },
        ],
    })
}

fn many(title: &str, items: &[&Item], today: i64, tag: &str) -> Value {
    const LINES: usize = 6;
    let line = |i: &&Item| {
        let when = i.task.due.filter(|d| d.day != today).map_or(String::new(), |d| format!(" ({})", d.label(today)));
        format!("{}{when}", i.task.text)
    };
    let mut body: Vec<String> = items.iter().take(LINES).map(line).collect();
    if items.len() > LINES {
        body.push(format!("and {} more", items.len() - LINES));
    }
    json!({ "tag": tag, "title": title, "body": body.join(", "), "icon": "appointment-soon", "buttons": [{ "label": "Open", "action": "tasks" }] })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items_of(lines: &[&str]) -> Vec<Item> {
        task::open(&lines.join("\n")).into_iter().map(|task| Item { path: "a.md".into(), title: "A".into(), task }).collect()
    }

    fn at(s: &str) -> i64 {
        let d = task::due_in(s).unwrap().2;
        task::epoch(d.day, d.min.unwrap())
    }

    #[test]
    fn a_time_is_said_once_and_the_rest_in_the_morning() {
        let t = items_of(&["- [ ] Anruf @2026-12-28 10:00", "- [ ] Müll @2026-12-28", "- [ ] Alt @2026-12-20", "- [ ] Später @2027-03-01"]);
        let s = State { until: at("@2026-12-27 20:00"), morning: task::local(at("@2026-12-27 20:00")).day };
        let m = Some(8 * 60);
        // In the evening before: nothing, the next is the morning.
        let p = plan(&t, &s, at("@2026-12-27 20:00"), m);
        assert_eq!((p.toasts.len(), p.next, p.state), (0, Some(at("@2026-12-28 08:00")), s));
        let p = plan(&t, &p.state, at("@2026-12-28 08:00"), m);
        assert_eq!((p.toasts.len(), &p.toasts[0]["title"], &p.toasts[0]["body"]), (1, &json!("1 for today, 1 overdue"), &json!("Alt (20 Dec), Müll")));
        assert_eq!(p.next, Some(at("@2026-12-28 10:00")));
        let p = plan(&t, &p.state, at("@2026-12-28 10:00"), m);
        assert_eq!((p.toasts.len(), &p.toasts[0]["title"], &p.toasts[0]["body"]), (1, &json!("Anruf"), &json!("10:00 · A")));
        // Never twice; the morning after it all is overdue.
        let p = plan(&t, &p.state, at("@2026-12-28 10:01"), m);
        assert_eq!((p.toasts.len(), p.next), (0, Some(at("@2026-12-29 08:00"))));
        let p = plan(&t, &p.state, at("@2026-12-29 09:30"), m);
        assert_eq!((p.toasts.len(), &p.toasts[0]["title"]), (1, &json!("3 overdue")));
    }

    #[test]
    fn after_days_away_one_for_all() {
        let l: Vec<String> = (10..18).map(|h| format!("- [ ] T{h} @2026-12-28 {h}:00")).collect();
        let t = items_of(&l.iter().map(String::as_str).collect::<Vec<_>>());
        let s = State { until: at("@2026-12-27 20:00"), morning: 0 };
        let p = plan(&t, &s, at("@2026-12-28 17:30"), Some(480));
        assert_eq!((p.toasts.len(), &p.toasts[0]["title"]), (1, &json!("8 tasks are due")));
        assert!(p.toasts[0]["body"].as_str().unwrap().ends_with("and 2 more"));
        // Without the morning's: only times wake it.
        let p = plan(&t, &s, at("@2026-12-28 08:30"), None);
        assert_eq!((p.toasts.len(), p.next), (0, Some(at("@2026-12-28 10:00"))));
        assert_eq!(plan(&[], &s, 1000, Some(480)).next, None);
    }
}
