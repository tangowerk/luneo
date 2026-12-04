//! Reading an accessibility tree (breadth first, one pipelined batch per level) and writing it
//! as Playwright-like indented lines: `- button "Send" [focused] ref=e12`.

use std::time::{Duration, Instant};

use super::bus::{self, ACCESSIBLE, Bus, COMPONENT, Call, Obj, TEXT, VALUE};

/// AT-SPI role names by number (atspi-constants, 2.x).
pub const ROLES: [&str; 131] = [
    "invalid", "accelerator label", "alert", "animation", "arrow", "calendar", "canvas", "check box",
    "check menu item", "color chooser", "column header", "combo box", "date editor", "desktop icon",
    "desktop frame", "dial", "dialog", "directory pane", "drawing area", "file chooser", "filler",
    "focus traversable", "font chooser", "frame", "glass pane", "html container", "icon", "image",
    "internal frame", "label", "layered pane", "list", "list item", "menu", "menu bar", "menu item",
    "option pane", "page tab", "page tab list", "panel", "password text", "popup menu", "progress bar",
    "button", "radio button", "radio menu item", "root pane", "row header", "scroll bar", "scroll pane",
    "separator", "slider", "spin button", "split pane", "status bar", "table", "table cell",
    "table column header", "table row header", "tearoff menu item", "terminal", "text", "toggle button",
    "tool bar", "tool tip", "tree", "tree table", "unknown", "viewport", "window", "extended", "header",
    "footer", "paragraph", "ruler", "application", "autocomplete", "editbar", "embedded", "entry",
    "chart", "caption", "document frame", "heading", "page", "section", "redundant object", "form",
    "link", "input method window", "table row", "tree item", "document spreadsheet",
    "document presentation", "document text", "document web", "document email", "comment", "list box",
    "grouping", "image map", "notification", "info bar", "level bar", "title bar", "block quote",
    "audio", "video", "definition", "article", "landmark", "log", "marquee", "math", "rating", "timer",
    "static", "math fraction", "math root", "subscript", "superscript", "description list",
    "description term", "description value", "footnote", "content deletion", "content insertion",
    "mark", "suggestion", "push button menu", "switch",
];

// State bits (AtspiStateType).
pub const S_ACTIVE: u64 = 1 << 1;
pub const S_CHECKED: u64 = 1 << 4;
pub const S_COLLAPSED: u64 = 1 << 5;
pub const S_DEFUNCT: u64 = 1 << 6;
pub const S_EDITABLE: u64 = 1 << 7;
pub const S_ENABLED: u64 = 1 << 8;
pub const S_EXPANDABLE: u64 = 1 << 9;
pub const S_EXPANDED: u64 = 1 << 10;
pub const S_FOCUSABLE: u64 = 1 << 11;
pub const S_FOCUSED: u64 = 1 << 12;
pub const S_MULTI_LINE: u64 = 1 << 17;
pub const S_PRESSED: u64 = 1 << 20;
pub const S_SELECTABLE: u64 = 1 << 22;
pub const S_SELECTED: u64 = 1 << 23;
pub const S_SENSITIVE: u64 = 1 << 24;
pub const S_SHOWING: u64 = 1 << 25;
pub const S_VISIBLE: u64 = 1 << 30;
pub const S_INDETERMINATE: u64 = 1 << 32;
pub const S_REQUIRED: u64 = 1 << 33;
pub const S_INVALID_ENTRY: u64 = 1 << 36;
pub const S_CHECKABLE: u64 = 1 << 41;
pub const S_READ_ONLY: u64 = 1 << 43;

/// ATSPI_COORD_TYPE_WINDOW: relative to the toplevel window.
pub const COORD_WINDOW: u32 = 1;

/// Most nodes read for one tree.
pub const MAX_NODES: usize = 8000;
const MAX_DEPTH: usize = 80;
/// Text read per node.
const TEXT_CHARS: i32 = 400;
/// Shown per text or value.
const SHOW_CHARS: usize = 160;

pub fn role_name(r: u32) -> &'static str {
    ROLES.get(r as usize).copied().unwrap_or("unknown")
}

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub obj: Option<Obj>,
    pub role: u32,
    pub states: u64,
    pub name: String,
    /// Own text (Text interface, embedded-object characters removed).
    pub text: String,
    pub value: Option<f64>,
    /// x, y, w, h relative to the window.
    pub ext: Option<(i32, i32, i32, i32)>,
    pub children: Vec<usize>,
    pub depth: usize,
    /// More children than were read (node cap).
    pub cut: bool,
}

impl Node {
    pub fn role(&self) -> &'static str {
        role_name(self.role)
    }

    pub fn has(&self, s: u64) -> bool {
        self.states & s != 0
    }

    pub fn interactive(&self) -> bool {
        is_interactive(self.role()) || self.has(S_EDITABLE) || (self.has(S_FOCUSABLE) && !self.name.is_empty() && !is_noise(self.role()))
    }

    /// Text field: its text is the value.
    pub fn field(&self) -> bool {
        matches!(self.role(), "entry" | "password text" | "spin button" | "combo box") || (self.has(S_EDITABLE) && self.role() == "text")
    }
}

fn is_interactive(role: &str) -> bool {
    matches!(
        role,
        "button" | "toggle button" | "push button menu" | "check box" | "radio button" | "switch" | "link"
            | "entry" | "password text" | "combo box" | "spin button" | "slider" | "menu item"
            | "check menu item" | "radio menu item" | "page tab" | "list item" | "tree item"
            | "table cell" | "scroll bar" | "dial" | "autocomplete"
    )
}

/// Roles that only group others: folded away when they have no name or text.
fn is_noise(role: &str) -> bool {
    matches!(
        role,
        "panel" | "section" | "filler" | "grouping" | "unknown" | "redundant object" | "html container"
            | "layered pane" | "root pane" | "glass pane" | "scroll pane" | "viewport" | "invalid" | "form"
            | "landmark" | "article" | "block quote" | "static" | "embedded" | "internal frame" | "split pane"
            | "option pane" | "description list" | "definition"
    )
}

/// Reads the visible subtree under `root`, at most `cap` nodes. Index 0 is the root.
pub fn read(b: &Bus, root: &Obj, cap: usize, deadline: Instant) -> Vec<Node> {
    let mut nodes = vec![Node { obj: Some(root.clone()), ..Node::default() }];
    let mut level = vec![0usize];
    while !level.is_empty() && Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(50));
        let mut calls = Vec::with_capacity(level.len() * 5);
        for &i in &level {
            let o = nodes[i].obj.clone().expect("read nodes have an object");
            calls.push(Call::new(&o, ACCESSIBLE, "GetRole"));
            calls.push(Call::new(&o, ACCESSIBLE, "GetState"));
            calls.push(Call::prop(&o, ACCESSIBLE, "Name"));
            calls.push(Call::new(&o, ACCESSIBLE, "GetChildren"));
            calls.push(Call::new(&o, COMPONENT, "GetExtents").arg(COORD_WINDOW));
        }
        let replies = b.batch(&calls, left);
        let mut kids: Vec<(usize, Vec<Obj>)> = Vec::new();
        for (k, &i) in level.iter().enumerate() {
            let r = &replies[k * 5..k * 5 + 5];
            let n = &mut nodes[i];
            n.role = r[0].as_ref().and_then(|m| m.read1::<u32>().ok()).unwrap_or(0);
            n.states = r[1].as_ref().map(bus::states).unwrap_or(0);
            n.name = r[2].as_ref().and_then(bus::prop_str).map(|s| clean(&s)).unwrap_or_default();
            n.ext = r[4].as_ref().and_then(bus::extents);
            // Hidden subtrees (other tabs, closed menus, scrolled-out content) are skipped.
            let shown = i == 0 || n.has(S_SHOWING);
            if shown && !n.has(S_DEFUNCT) && n.depth < MAX_DEPTH {
                let c = r[3].as_ref().map(bus::obj_list).unwrap_or_default();
                kids.push((i, c.into_iter().filter(|o| !o.is_null()).collect()));
            }
        }
        let mut next = Vec::new();
        for (i, c) in kids {
            let depth = nodes[i].depth + 1;
            for o in c {
                if nodes.len() >= cap {
                    nodes[i].cut = true;
                    break;
                }
                let j = nodes.len();
                nodes.push(Node { obj: Some(o), depth, ..Node::default() });
                nodes[i].children.push(j);
                next.push(j);
            }
        }
        level = next;
    }
    // Drop what isn't showing (its children were never read).
    for i in 1..nodes.len() {
        if !nodes[i].has(S_SHOWING) {
            nodes[i].children.clear();
        }
    }
    read_texts(b, &mut nodes, deadline);
    nodes
}

/// Own text of nameless nodes and fields, current values of value widgets.
fn read_texts(b: &Bus, nodes: &mut [Node], deadline: Instant) {
    let want: Vec<usize> = (0..nodes.len())
        .filter(|&i| reachable(nodes, i) && (nodes[i].name.is_empty() || nodes[i].field() || nodes[i].role() == "terminal"))
        .collect();
    let values: Vec<usize> = (0..nodes.len())
        .filter(|&i| reachable(nodes, i) && matches!(nodes[i].role(), "slider" | "spin button" | "scroll bar" | "progress bar" | "level bar" | "dial"))
        .collect();
    let mut calls: Vec<Call> = want
        .iter()
        .map(|&i| Call::new(nodes[i].obj.as_ref().expect("object"), TEXT, "GetText").arg(0i32).arg(TEXT_CHARS))
        .collect();
    calls.extend(values.iter().map(|&i| Call::prop(nodes[i].obj.as_ref().expect("object"), VALUE, "CurrentValue")));
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(300));
    let replies = b.batch(&calls, left);
    for (k, &i) in want.iter().enumerate() {
        if let Some(t) = replies[k].as_ref().and_then(|m| m.read1::<String>().ok()) {
            nodes[i].text = clean(&t);
        }
    }
    for (k, &i) in values.iter().enumerate() {
        nodes[i].value = replies[want.len() + k].as_ref().and_then(bus::prop_f64);
    }
}

/// Whether node `i` is part of the shown tree (it and its parents showing). Nodes are only
/// ever children of showing nodes (see [`read`]), so its own state decides.
fn reachable(nodes: &[Node], i: usize) -> bool {
    i == 0 || nodes[i].has(S_SHOWING)
}

/// Removes embedded-object characters and collapses whitespace.
pub fn clean(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut space = false;
    for c in t.chars() {
        if c == '\u{fffc}' || c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    out
}

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut t: String = s.chars().take(n).collect();
    t.push('…');
    t
}

fn quote(s: &str) -> String {
    format!("\"{}\"", short(s, SHOW_CHARS).replace('\\', "\\\\").replace('"', "\\\""))
}

/// State words shown after the name.
fn state_words(n: &Node) -> Vec<&'static str> {
    let mut v = Vec::new();
    if n.has(S_FOCUSED) {
        v.push("focused");
    }
    if n.has(S_INDETERMINATE) && (n.has(S_CHECKABLE) || matches!(n.role(), "check box" | "check menu item")) {
        v.push("mixed");
    } else if n.has(S_CHECKED) {
        v.push("checked");
    } else if n.has(S_CHECKABLE) || matches!(n.role(), "check box" | "radio button" | "switch" | "check menu item" | "radio menu item") {
        v.push("unchecked");
    }
    if n.has(S_PRESSED) {
        v.push("pressed");
    }
    if n.has(S_SELECTED) {
        v.push("selected");
    }
    if n.has(S_EXPANDED) {
        v.push("expanded");
    } else if n.has(S_EXPANDABLE) || n.has(S_COLLAPSED) {
        v.push("collapsed");
    }
    if n.interactive() && !n.has(S_ENABLED) && !n.has(S_SENSITIVE) {
        v.push("disabled");
    }
    if n.has(S_READ_ONLY) && n.field() {
        v.push("read-only");
    }
    if n.has(S_REQUIRED) {
        v.push("required");
    }
    if n.has(S_INVALID_ENTRY) {
        v.push("invalid");
    }
    v
}

/// One node's line content (without indent and ref); None: folded away.
pub fn describe(n: &Node) -> Option<String> {
    let role = n.role();
    let text = if n.field() || n.text == n.name { "" } else { n.text.as_str() };
    if is_noise(role) && n.name.is_empty() && text.is_empty() {
        return None;
    }
    if role == "image" && n.name.is_empty() {
        return None;
    }
    let mut s = String::from(role);
    if !n.name.is_empty() {
        s += " ";
        s += &quote(&n.name);
    }
    let words = state_words(n);
    if !words.is_empty() {
        s += &format!(" [{}]", words.join(", "));
    }
    if n.field() {
        if role == "password text" {
            if !n.text.is_empty() {
                s += " value=(hidden)";
            }
        } else {
            s += &format!(" value={}", quote(&n.text));
        }
    }
    if let Some(v) = n.value {
        s += &format!(" value={}", fmt_num(v));
    }
    if !text.is_empty() {
        s += ": ";
        s += &short(text, SHOW_CHARS);
    }
    Some(s)
}

pub fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e12 { format!("{}", v as i64) } else { format!("{v:.3}").trim_end_matches('0').to_string() }
}

/// Writes the tree as lines. `refs` gives each printed node its ref; stops near `budget`
/// characters and says how much was left out.
pub fn write(nodes: &[Node], interactive_only: bool, budget: usize, refs: &mut dyn FnMut(&Obj) -> u32) -> String {
    let mut out = String::new();
    let mut left_out = 0usize;
    let mut cut_at: Option<u32> = None;
    // Explicit stack: (node, indent).
    let mut stack = vec![(0usize, 0usize, None::<usize>)];
    while let Some((i, indent, parent)) = stack.pop() {
        let n = &nodes[i];
        // Text and icon children that repeat their parent's name (Chromium's static text in
        // labels and headings, GTK's icon + label in buttons and list items).
        let own = if n.name.is_empty() { n.text.as_str() } else { n.name.as_str() };
        let repeated = matches!(n.role(), "static" | "label" | "image" | "icon")
            && n.children.is_empty()
            && parent.is_some_and(|p| !own.is_empty() && (nodes[p].name.contains(own) || nodes[p].text.contains(own)));
        // Nameless, textless leaves say nothing (Chrome's hidden toolbar slots, empty notices).
        let empty_leaf = i != 0
            && n.children.is_empty()
            && n.name.is_empty()
            && n.text.is_empty()
            && !n.field()
            && (!n.interactive() || (!n.has(S_ENABLED) && !n.has(S_SENSITIVE)));
        let line = if empty_leaf || repeated || (interactive_only && i != 0 && !n.interactive()) { None } else { describe(n) };
        let line_shown = line.is_some();
        let child_indent = if line_shown { indent + 1 } else { indent };
        if let Some(l) = line {
            if out.len() + l.len() > budget {
                left_out += 1;
                if cut_at.is_none() {
                    // The first node that didn't fit: its parent's subtree can be loaded by ref.
                    cut_at = n.obj.as_ref().map(&mut *refs);
                }
                continue;
            }
            let r = n.obj.as_ref().map(&mut *refs).unwrap_or(0);
            out += &"  ".repeat(indent);
            out += "- ";
            out += &l;
            out += &format!(" ref=e{r}\n");
            if n.cut {
                out += &"  ".repeat(indent + 1);
                out += "- … (more children not read: load this ref)\n";
            }
        }
        // Folded nodes pass their own printed ancestor on.
        let shown_parent = if line_shown { Some(i) } else { parent };
        for &c in n.children.iter().rev() {
            stack.push((c, child_indent, shown_parent));
        }
    }
    if left_out > 0 {
        out += &format!(
            "… {left_out} more nodes left out (size limit){}\n",
            cut_at.map_or(String::new(), |r| format!("; window_tree with ref=e{r} or a parent's ref shows them"))
        );
    }
    out
}

/// Nodes matching all given criteria (role exact or substring, name / text case-insensitive
/// substring).
pub fn find(nodes: &[Node], role: Option<&str>, name: Option<&str>, text: Option<&str>) -> Vec<usize> {
    let lc = |s: &str| s.to_lowercase();
    let (role, name, text) = (role.map(lc), name.map(lc), text.map(lc));
    (0..nodes.len())
        .filter(|&i| reachable(nodes, i))
        .filter(|&i| {
            let n = &nodes[i];
            role.as_ref().is_none_or(|r| n.role() == r || n.role().contains(r.as_str()))
                && name.as_ref().is_none_or(|q| lc(&n.name).contains(q.as_str()))
                && text.as_ref().is_none_or(|q| lc(&n.text).contains(q.as_str()) || lc(&n.name).contains(q.as_str()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_table_matches_atspi() {
        assert_eq!(role_name(43), "button");
        assert_eq!(role_name(79), "entry");
        assert_eq!(role_name(95), "document web");
        assert_eq!(role_name(130), "switch");
    }

    #[test]
    fn clean_drops_object_chars_and_collapses_space() {
        assert_eq!(clean("  a\u{fffc} b\n\n c "), "a b c");
        assert_eq!(clean("\u{fffc}"), "");
    }

    #[test]
    fn folds_nameless_containers_and_marks_states() {
        let panel = Node { role: 39, ..Node::default() };
        assert_eq!(describe(&panel), None);
        let b = Node { role: 43, name: "Send".into(), states: S_FOCUSED | S_ENABLED | S_SHOWING, ..Node::default() };
        assert_eq!(describe(&b).unwrap(), "button \"Send\" [focused]");
        let e = Node { role: 79, name: "To".into(), text: "kc".into(), states: S_ENABLED | S_EDITABLE, ..Node::default() };
        assert_eq!(describe(&e).unwrap(), "entry \"To\" value=\"kc\"");
        let p = Node { role: 73, text: "Hello world".into(), ..Node::default() };
        assert_eq!(describe(&p).unwrap(), "paragraph: Hello world");
    }

    #[test]
    fn folds_children_repeating_the_parent() {
        let nodes = vec![
            Node { role: 43, name: "Recent Recent".into(), obj: Some(Obj::new(":1", "/0")), states: S_ENABLED, children: vec![3], ..Node::default() },
            Node { role: 27, name: "Recent".into(), obj: Some(Obj::new(":1", "/1")), states: S_SHOWING, depth: 1, ..Node::default() },
            Node { role: 29, name: "Recent".into(), obj: Some(Obj::new(":1", "/2")), states: S_SHOWING, depth: 1, ..Node::default() },
            Node { role: 39, obj: Some(Obj::new(":1", "/3")), states: S_SHOWING, children: vec![1, 2], depth: 1, ..Node::default() },
        ];
        assert_eq!(write(&nodes, false, 10_000, &mut |_| 1), "- button \"Recent Recent\" ref=e1\n");
    }

    #[test]
    fn writes_indented_lines_with_refs_and_respects_budget() {
        let mut nodes = vec![
            Node { role: 23, name: "Win".into(), obj: Some(Obj::new(":1.1", "/0")), children: vec![1], ..Node::default() },
            Node { role: 39, obj: Some(Obj::new(":1.1", "/1")), states: S_SHOWING, children: vec![2], depth: 1, ..Node::default() },
            Node { role: 43, name: "OK".into(), obj: Some(Obj::new(":1.1", "/2")), states: S_SHOWING | S_ENABLED, depth: 2, ..Node::default() },
        ];
        let mut next = 0;
        let mut refs = |_: &Obj| {
            next += 1;
            next
        };
        let s = write(&nodes, false, 10_000, &mut refs);
        assert_eq!(s, "- frame \"Win\" ref=e1\n  - button \"OK\" ref=e2\n");
        nodes[2].name = "x".repeat(50);
        let s = write(&nodes, false, 30, &mut |_| 7);
        assert!(s.contains("1 more nodes left out"), "{s}");
    }
}
