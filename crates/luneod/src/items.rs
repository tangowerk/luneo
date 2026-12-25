//! The notifications luneo keeps, for the panel and the frame: `needs` (deviations that last until their source clears
//! them: agent waiting, battery low …) and `notice` (dismissable; notifications later).
//! Kept in memory only. Every change bumps `rev`, so surfaces know when to repaint.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Stays until its source removes it.
    Needs,
    /// Can be dismissed; read once the panel was open.
    #[default]
    Notice,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    #[default]
    Normal,
    /// Toast stays until clicked; marker shows the warn dot.
    Urgent,
}

/// Where Enter / a click on the item leads.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// Focus a window by address (0x…).
    Window(String),
    /// Focus a workspace by id.
    Workspace(i64),
    /// Run a shell command.
    Command(String),
    /// Open a folder or file with the default app (xdg-open).
    Open(String),
    /// Run a luneo action: name and params.
    Run(String, serde_json::Value),
    /// Fold out details below the body (the item stays): the button then reads `label` and
    /// runs `then` (crash toasts: plain words first, the technical part on demand).
    #[schemars(skip)]
    Expand { details: String, label: String, then: Box<Target> },
}

impl Target {
    /// What a click on it does, for confirmations: the command, path or action with its
    /// parameters; None for plain jumps (window, workspace).
    pub fn describe(&self) -> Option<String> {
        match self {
            Target::Window(_) | Target::Workspace(_) => None,
            Target::Command(c) => Some(format!("runs the command `{c}`")),
            Target::Open(p) => Some(format!("opens {p:?}")),
            Target::Run(name, params) => Some(format!("runs {name} {params}")),
            Target::Expand { then, .. } => then.describe().map(|d| format!("folds out, then {d}")),
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub source: String,
    pub title: String,
    pub body: String,
    pub urgency: Urgency,
    pub target: Option<Target>,
    /// Label of the jump button (default "Jump").
    pub action: Option<String>,
    /// Can the user dismiss it (notices always; needs only if the source allows).
    pub dismissable: bool,
    /// Unix seconds of creation (for "now / 5 min").
    pub created: u64,
    pub read: bool,
    /// Clicked in the panel (`[notify] click = "open"`): it stays, dimmed.
    pub opened: bool,
    #[serde(skip)]
    pub added: Option<Instant>,
    /// Desktop notification data (notices from the notification server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notif: Option<Box<crate::notify::Notif>>,
}

#[derive(Default)]
pub struct Items {
    list: Vec<Item>,
    next: u64,
    /// Bumped on every change.
    pub rev: u64,
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What an `add` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Added {
    New,
    /// Same id existed; content replaced (no new toast unless it got more urgent).
    Replaced { escalated: bool },
}

impl Items {
    /// Needs first (urgent first), then notices by triage (needs you, later, quiet; B-060),
    /// newest first within each.
    pub fn sorted(&self) -> Vec<&Item> {
        let mut v: Vec<&Item> = self.list.iter().collect();
        v.sort_by_key(|i| {
            let class = if i.kind == Kind::Needs { crate::notify::triage::Triage::Need } else { crate::notify::triage::of(i) };
            (
                i.kind != Kind::Needs,
                i.kind == Kind::Needs && i.urgency != Urgency::Urgent,
                i.id != crate::notify::digest::ID,
                class,
                std::cmp::Reverse(i.created),
                std::cmp::Reverse(i.id.clone()),
            )
        });
        v
    }

    pub fn get(&self, id: &str) -> Option<&Item> {
        self.list.iter().find(|i| i.id == id)
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Adds or replaces (same id). Returns the id and what happened.
    pub fn add(&mut self, mut item: Item) -> (String, Added) {
        if item.id.is_empty() {
            self.next += 1;
            item.id = format!("{}-{}", item.source, self.next);
        }
        item.created = unix_now();
        item.added = Some(Instant::now());
        self.rev += 1;
        let id = item.id.clone();
        if let Some(old) = self.list.iter_mut().find(|i| i.id == item.id) {
            let escalated = item.urgency == Urgency::Urgent && old.urgency != Urgency::Urgent;
            item.read = old.read && !escalated;
            if !escalated {
                item.created = old.created;
            }
            *old = item;
            return (id, Added::Replaced { escalated });
        }
        self.list.push(item);
        (id, Added::New)
    }

    pub fn remove(&mut self, id: &str) -> Option<Item> {
        let i = self.list.iter().position(|i| i.id == id)?;
        self.rev += 1;
        Some(self.list.remove(i))
    }

    /// Removes all items of `source`; returns how many.
    pub fn remove_source(&mut self, source: &str) -> usize {
        let n = self.list.len();
        self.list.retain(|i| i.source != source);
        let removed = n - self.list.len();
        if removed > 0 {
            self.rev += 1;
        }
        removed
    }

    /// Dismisses all dismissable items ("Clear all").
    pub fn clear(&mut self) -> usize {
        let n = self.list.len();
        self.list.retain(|i| !i.dismissable);
        let removed = n - self.list.len();
        if removed > 0 {
            self.rev += 1;
        }
        removed
    }

    /// Folds out an item's details ([`Target::Expand`]). Returns whether it had any.
    pub fn expand(&mut self, id: &str) -> bool {
        let Some(i) = self.list.iter_mut().find(|i| i.id == id) else { return false };
        // Any other target stays: the click runs it.
        let Some(Target::Expand { details, label, then }) = i.target.take_if(|t| matches!(t, Target::Expand { .. })) else { return false };
        i.body = if i.body.is_empty() { details } else { format!("{}\n{details}", i.body) };
        i.action = Some(label);
        i.target = Some(*then);
        i.read = true;
        self.rev += 1;
        true
    }

    /// New body text for an item (digest summary arriving later); keeps its place and state.
    pub fn update_body(&mut self, id: &str, body: String) {
        if let Some(i) = self.list.iter_mut().find(|i| i.id == id) {
            i.body = body;
            self.rev += 1;
        }
    }

    /// Marks an item as opened (clicked; it stays in the panel, dimmed).
    pub fn set_opened(&mut self, id: &str) {
        if let Some(i) = self.list.iter_mut().find(|i| i.id == id)
            && !i.opened
        {
            i.opened = true;
            i.read = true;
            self.rev += 1;
        }
    }

    /// An item of before luneod started: when it came, and whether it was opened.
    pub fn set_since(&mut self, id: &str, created: u64, opened: bool) {
        if let Some(i) = self.list.iter_mut().find(|i| i.id == id) {
            (i.created, i.opened, i.read) = (created, opened, true);
            self.rev += 1;
        }
    }

    pub fn set_unread(&mut self, id: &str) {
        if let Some(i) = self.list.iter_mut().find(|i| i.id == id)
            && i.read
        {
            i.read = false;
            self.rev += 1;
        }
    }

    pub fn mark_read(&mut self) {
        let mut changed = false;
        for i in &mut self.list {
            changed |= !i.read;
            i.read = true;
        }
        if changed {
            self.rev += 1;
        }
    }

    /// Marker content: (anything pending, urgent present, count).
    pub fn pending(&self) -> (bool, bool, usize) {
        let pend: Vec<&Item> = self.list.iter().filter(|i| i.kind == Kind::Needs || !i.read).collect();
        let urgent = pend.iter().any(|i| i.urgency == Urgency::Urgent);
        (!pend.is_empty(), urgent, pend.len())
    }

    pub fn all(&self) -> &[Item] {
        &self.list
    }
}

/// Item with defaults, for built-in sources.
pub fn needs(id: &str, source: &str, title: impl Into<String>, body: impl Into<String>, urgency: Urgency) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Needs,
        source: source.into(),
        title: title.into(),
        body: body.into(),
        urgency,
        target: None,
        action: None,
        dismissable: false,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    }
}

/// "now", "5 min", "2 h", "3 d" since `created`.
pub fn age(created: u64) -> String {
    let s = unix_now().saturating_sub(created);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86400 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(id: &str) -> Item {
        Item { kind: Kind::Notice, dismissable: true, ..needs(id, "test", "t", "", Urgency::Normal) }
    }

    #[test]
    fn needs_sort_before_notices_and_urgent_first() {
        let mut it = Items::default();
        it.add(notice("a"));
        it.add(needs("b", "s", "b", "", Urgency::Normal));
        it.add(needs("c", "s", "c", "", Urgency::Urgent));
        let ids: Vec<&str> = it.sorted().iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "a"]);
    }

    #[test]
    fn expand_folds_out_details_once() {
        let mut it = Items::default();
        let mut n = notice("a");
        n.body = "plain".into();
        n.action = Some("Details".into());
        n.target = Some(Target::Expand { details: "tech".into(), label: "Full report".into(), then: Box::new(Target::Command("x".into())) });
        it.add(n);
        assert!(it.expand("a"));
        let a = it.get("a").unwrap();
        assert_eq!((a.body.as_str(), a.action.as_deref()), ("plain\ntech", Some("Full report")));
        assert!(matches!(&a.target, Some(Target::Command(c)) if c == "x"));
        assert!(!it.expand("a"));
        // A click that finds nothing to fold out leaves the target for its action.
        assert!(matches!(&it.get("a").unwrap().target, Some(Target::Command(c)) if c == "x"));
        assert!(!it.expand("missing"));
    }

    #[test]
    fn replace_keeps_read_unless_escalated() {
        let mut it = Items::default();
        it.add(notice("a"));
        it.mark_read();
        assert_eq!(it.add(notice("a")).1, Added::Replaced { escalated: false });
        assert!(it.get("a").unwrap().read);
        let mut u = notice("a");
        u.urgency = Urgency::Urgent;
        assert_eq!(it.add(u).1, Added::Replaced { escalated: true });
        assert!(!it.get("a").unwrap().read);
    }

    #[test]
    fn pending_counts_needs_and_unread() {
        let mut it = Items::default();
        it.add(notice("a"));
        it.add(needs("b", "s", "b", "", Urgency::Urgent));
        assert_eq!(it.pending(), (true, true, 2));
        it.mark_read();
        assert_eq!(it.pending(), (true, true, 1));
        assert_eq!(it.clear(), 1);
        it.remove_source("s");
        assert_eq!(it.pending(), (false, false, 0));
    }
}
