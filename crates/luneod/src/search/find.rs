//! The search: what a query finds, in which order, and what can be done with an entry.

use super::*;

/// Entries computed from the query itself: prefixes and commands with arguments.
pub(super) fn dynamic(app: &mut App, q: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let qt = q.trim_start();
    if let Some(expr) = qt.strip_prefix('=') {
        let e = match calc::eval(expr) {
            Ok(v) => {
                let s = calc::format(v);
                Entry::new(Kind::Calc, "calc", format!("= {s}"), "enter copies", Run::Copy(s))
            }
            Err(e) if expr.trim().is_empty() => Entry::new(Kind::Calc, "calc", "Calculator", e, Run::None),
            Err(e) => {
                let mut x = Entry::new(Kind::Calc, "calc", format!("= {}", expr.trim()), e, Run::None);
                x.warn = true;
                x
            }
        };
        return vec![e];
    }
    if let Some(cmd) = qt.strip_prefix('>') {
        let cmd = cmd.trim().to_string();
        if cmd.is_empty() {
            return vec![Entry::new(Kind::Shell, "shell", "Run a shell command", "enter: terminal · ctrl+enter: background", Run::None)];
        }
        let mut e = Entry::new(Kind::Shell, "shell", cmd.clone(), "enter: terminal · ctrl+enter: background", Run::Terminal(cmd.clone()));
        e.alt = Some(Run::Shell(cmd));
        return vec![e];
    }
    if let Some(t) = qt.strip_prefix('<') {
        let t = t.trim().to_string();
        let mut e = match crate::ai::provider_label(app) {
            Err(e) => {
                let mut x = Entry::new(Kind::Ai, "ai", "Ask the AI", e, Run::None);
                x.warn = true;
                x
            }
            Ok(l) if t.is_empty() => Entry::new(Kind::Ai, "ai", "Ask the AI: type a request", l, Run::None),
            Ok(l) => Entry::new(Kind::Ai, "ai", t.clone(), l, Run::Ai(t)),
        };
        e.order = 0;
        return vec![e];
    }
    if let Some(rest) = qt.strip_prefix('@') {
        return agent_entries(app, rest);
    }
    if let Some(rest) = qt.strip_prefix('+') {
        return note_entries(app, rest.trim());
    }
    if let Some(s) = qt.strip_prefix('?') {
        let s = s.trim().to_string();
        let run = if s.is_empty() { Run::None } else { Run::Web(s.clone()) };
        return vec![Entry::new(Kind::Web, "web", if s.is_empty() { "Search the web".into() } else { s.clone() }, "web search", run)];
    }
    // An address opens as an app of its own (B-199 step 4); editing a browser app's address, it
    // opens in that app first.
    if let Some(u) = crate::browser::address(qt) {
        if let Some(win) = app.ui.search.open.as_ref().and_then(|p| p.nav) {
            let mut e = Entry::new(Kind::Web, "web:here", u.clone(), "open here", Run::Navigate(win, u.clone()));
            e.order = 0;
            out.push(e);
        }
        let mut e = Entry::new(Kind::Web, "web", u.clone(), "open as new app", Run::Url(u));
        e.order = 0;
        out.push(e);
    }

    let words: Vec<&str> = qt.split_whitespace().collect();
    // `claude luneo`: a new agent session in a project (B-189).
    if let Some(agent) = words.first().and_then(|w| crate::optional::Agent::parse(w)) {
        out.extend(new_session_entries(app, agent, &words[1..]));
    }
    if words.len() < 2 {
        return out;
    }
    let rest = &words[1..];
    // `music <words>`: an app that is on searches for them.
    for (m, f) in crate::optional::finders(words[0]) {
        let q = rest.join(" ");
        let c = call(&format!("{}.{}", m.id, f.action), json!({ f.param.as_str(): q }));
        let mut e = Entry::new(Kind::System, format!("find:{}", m.id), format!("{}: {q}", f.label), format!("enter opens {} with these results", m.name), c);
        e.order = 0;
        e.glyph = Some(&m.glyph);
        out.push(e);
    }
    // Shortcuts shared with the CLI.
    let shortcut = match words[0] {
        "volume" => Some(luneo_proto::level(Some("output"), rest[0])),
        "mic" => Some(luneo_proto::level(Some("input"), rest[0])),
        "brightness" => Some(luneo_proto::level(None, rest[0])),
        _ => None,
    };
    if let Some(r) = shortcut {
        out.push(checked(app, Kind::Action, &format!("act:{}", words[0]), qt.trim(), r.map(|(n, p)| Call { name: n.into(), params: p })));
    }
    // `action.name k=v …`
    if let Some(def) = actions::find(words[0]) {
        let call = luneo_proto::kv(&rest.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(|p| Call { name: def.name.into(), params: p });
        out.push(checked(app, Kind::Action, &format!("act:{}", def.name), qt.trim(), call));
    }
    // `<setting words> <value>`: the best matching config key.
    let head = words[..words.len() - 1].join(" ");
    let val = luneo_proto::value(words[words.len() - 1]);
    let val_is_text = val.is_string();
    let mut best: Option<(u32, String)> = None;
    let mut keys: Vec<String> = config_keys(app).into_iter().map(|(k, _)| k).collect();
    keys.push("theme.name".into());
    if let Some(p) = app.ui.search.open.as_mut() {
        let pat = Pattern::parse(&head, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        for k in keys {
            let hay = k.replace(['.', '_'], " ");
            if let Some(s) = pat.score(Utf32Str::new(&hay, &mut buf), &mut p.matcher)
                && best.as_ref().is_none_or(|b| s > b.0)
            {
                best = Some((s, k));
            }
        }
    }
    if let Some((_, key)) = best {
        let call = Call { name: "config.set".into(), params: json!({ "key": key, "value": val }) };
        let e = checked(app, Kind::Setting, &format!("set:{key}"), &format!("{key} = {}", words[words.len() - 1]), Ok(call));
        // A guessed key the value doesn't fit is noise ("log out" → look.gap = out, os-tester 0.5.0
        // F2); named exactly, its error helps.
        // A free text takes any word: only when its key is named (os-tester 0.8.0 S1: "desktop access").
        let free = val_is_text && !crate::config::has_choices(&key);
        if names_key(&head, &key) || !e.warn && !free {
            out.push(e);
        }
    }
    out
}

/// The words name the config key itself (`look gap`, `look.gap`), not just fuzzily.
pub(super) fn names_key(head: &str, key: &str) -> bool {
    let norm = |s: &str| s.to_lowercase().replace(['.', '_'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    norm(head) == norm(key)
}

/// Entry for a parsed call, validated by a dry run (errors show in the detail).
pub(super) fn checked(app: &mut App, kind: Kind, key: &str, title: &str, call: Result<Call, String>) -> Entry {
    let call = match call {
        Ok(c) => c,
        Err(e) => {
            let mut x = Entry::new(kind, key, title, e, Run::None);
            x.warn = true;
            return x;
        }
    };
    match actions::run(app, call.clone(), true, false, false) {
        Ok(r) => Entry::new(kind, key, title, r.effect, Run::Call(call)),
        Err(e) => {
            let mut x = Entry::new(kind, key, title, e.message, Run::None);
            x.warn = true;
            x
        }
    }
}

/// Ranks the base entries for the query and prepends the dynamic ones.
pub(super) fn search(app: &mut App) {
    let Some(p) = app.ui.search.open.as_ref() else { return };
    let q = p.query.clone();
    let all = p.mode == Mode::All;
    crate::files::query_changed(app, if all { &q } else { "" });
    let Some(p) = app.ui.search.open.as_ref() else { return };
    let picker = p.mode != Mode::All;
    // Folder mode: a typed path lists that folder's folders instead of filtering.
    let typed = if p.mode == Mode::Folder { dirs::typed(app, &q) } else { None };
    let path = typed.is_some();
    let dynamic = match typed {
        Some(v) => v,
        None if picker => Vec::new(),
        None => dynamic(app, &q),
    };
    let prefixed = path
        || (!picker && (matches!(q.trim_start().chars().next(), Some('=' | '>' | '?' | '<' | '@' | '+'))));
    // The AI provider for "Ask the AI" (B-208 step 2), read before the search is borrowed.
    let fr = app.ui.search.frecency.as_ref();
    let Some(p) = app.ui.search.open.as_mut() else { return };
    let mut scored: Vec<(f32, usize)> = Vec::new();
    let mut fits: Vec<rank::Fit> = Vec::new();
    if prefixed {
        // Only the prefix entry.
    } else if picker && q.trim().is_empty() {
        // Emoji: recently used first.
        let recent = |e: &Entry| if p.mode == Mode::Emoji || dirs::recent(p.mode) { fr.map_or(0.0, |f| f.score(&e.key)) } else { 0.0 };
        scored = p.base.iter().enumerate().map(|(i, e)| (recent(e) * 1e6 - i as f32, i)).collect();
    } else if q.trim().is_empty() {
        for (i, e) in p.base.iter().enumerate() {
            let f = fr.map_or(0.0, |f| f.score(&e.key));
            if f > 0.0 {
                scored.push((1000.0 + f, i));
            } else if e.kind == Kind::Window && e.order > 0 {
                // Windows by focus history (the focused one, 0, last).
                scored.push((500.0 - e.order as f32, i));
            } else if e.kind == Kind::Undo {
                scored.push((400.0, i));
            }
        }
    } else if !picker {
        let picks = fr.map(|f| f.picks(&rank::fold(q.trim()))).unwrap_or_default();
        let r = rank::ranked(&p.base, &mut p.matcher, &q, |k| fr.map_or(0.0, |f| f.score(k)), &picks);
        fits = r.iter().map(|(f, _)| *f).collect();
        // Already in order: the position is the score.
        scored = r.into_iter().enumerate().map(|(n, (_, i))| (-(n as f32), i)).collect();
    } else {
        let pat = Pattern::parse(q.trim(), CaseMatching::Ignore, Normalization::Smart);
        let ql = q.trim().to_lowercase();
        let mut buf = Vec::new();
        for (i, e) in p.base.iter().enumerate() {
            if let Some(s) = pat.score(Utf32Str::new(&e.hay, &mut buf), &mut p.matcher) {
                // A match in the title counts more than one spread over the other words.
                let st = pat.score(Utf32Str::new(&e.title, &mut buf), &mut p.matcher).unwrap_or(0);
                let f = fr.map_or(0.0, |f| f.score(&e.key));
                let mut score = s.max(st * 3 / 2) as f32 + e.kind.bias() + 6.0 * f.min(40.0);
                // A title that starts with the query ("term" → Terminal) beats a hit deep inside a long
                // action summary.
                // A German search ranks by the German name (B-011).
                let title = match &e.emoji {
                    Some(x) if crate::emoji::german_query(q.trim(), &x.words_de, &x.words_en) => &x.name_de,
                    _ => &e.title,
                };
                let tl = title.to_lowercase();
                if tl.starts_with(&ql) {
                    score += 40.0;
                }
                // The whole title ("screensaver" → Screensaver) beats its settings (screensaver.fps).
                if tl == ql {
                    score += 60.0;
                }
                if p.mode == Mode::Emoji {
                    // Keywords are words: a whole word beats a word start beats a fuzzy hit.
                    score += word_bonus(&e.hay, q.trim());
                }
                scored.push((score, i));
            }
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut results = dynamic;
    let fuzzy = !prefixed && !q.trim().is_empty();
    let pat = Pattern::parse(q.trim(), CaseMatching::Ignore, Normalization::Smart);
    let mut buf = Vec::new();
    // Browser pages are many: a few of each, the best ones, so they don't push the rest out (B-199).
    let (mut nb, mut nh) = (0, 0);
    let capped = scored.into_iter().filter(|(_, i)| match p.base[*i].kind {
        Kind::Bookmark => {
            nb += 1;
            nb <= BOOKMARK_ROWS
        }
        Kind::History => {
            nh += 1;
            nh <= HISTORY_ROWS
        }
        _ => true,
    });
    let loose = fits.first() == Some(&rank::Fit::Loose);
    let mut found: Vec<(rank::Fit, Entry)> = Vec::new();
    for (n, i) in capped.take(MAX_RESULTS) {
        let mut e = p.base[i].clone();
        // A German search shows the German name (B-011).
        if let Some(x) = &e.emoji
            && crate::emoji::german_query(q.trim(), &x.words_de, &x.words_en)
        {
            e.title = x.name_de.clone();
            if let Some((Preview::Emoji(_, name, _), _)) = &mut e.preview {
                *name = x.name_de.clone();
            }
        }
        if fuzzy && !picker && !loose {
            let mut idx: Vec<u32> = q.split_whitespace().flat_map(|w| word_hl(&e.title, w)).collect();
            idx.sort_unstable();
            idx.dedup();
            e.hl = idx;
            found.push((fits.get(-n as usize).copied().unwrap_or(rank::Fit::Inside), e));
            continue;
        }
        if fuzzy {
            let mut idx = Vec::new();
            pat.indices(Utf32Str::new(&e.title, &mut buf), &mut p.matcher, &mut idx);
            idx.sort_unstable();
            idx.dedup();
            e.hl = idx;
        }
        if loose { found.push((rank::Fit::Loose, e)) } else { results.push(e) }
    }
    found.retain(|(_, e)| offered(e));
    let fits: Vec<rank::Fit> = found.iter().map(|(f, _)| *f).collect();
    let lead = results.len();
    results.extend(rank::rows(found));
    // Files found for this query (B-126), after everything else (rank::files_at).
    if fuzzy && !picker {
        let last = crate::files::words_of(&q).pop().unwrap_or_default();
        let at = lead + rank::files_at(&fits, &q, results.len() - lead);
        let mut files = Vec::new();
        // Until the walk for this query is done the hits are the last one's: only what still fits.
        for h in app.ui.files.hits.iter().filter(|h| h.name.to_lowercase().contains(&last)).take(FILE_ROWS) {
            let path = h.path.to_string_lossy().into_owned();
            let mut e = Entry::new(Kind::File, format!("file:{path}"), h.name.clone(), h.dir.clone(), call("file.open", json!({ "path": path })));
            e.alt = Some(call("file.open", json!({ "path": path, "folder": true })));
            if h.is_dir {
                e.glyph = Some("\u{f024b}");
            }
            e.hl = word_hl(&h.name, &last);
            files.push(e);
        }
        results.splice(at..at, grouped(files));
    }
    results.retain(offered);
    let sel = 0;
    p.results = results;
    p.sel = sel;
    p.scroll = 0;
}

/// Whether what a row does isn't a part of luneo that is switched off (Setup → Features).
fn offered(e: &Entry) -> bool {
    match &e.run {
        Run::Call(c) => crate::optional::gone_call(&c.name, &c.params).is_none(),
        Run::Ai(_) => crate::optional::part("ai"),
        _ => true,
    }
}

/// Rows of bookmarks and of history pages a search shows at most.
pub(super) const BOOKMARK_ROWS: usize = 6;

pub(super) const HISTORY_ROWS: usize = 5;

/// Browser bookmarks and history (B-199 step 4b): searched by title, host and path.
pub(super) fn page_entries(app: &App) -> Vec<Entry> {
    use crate::browser::pages::short_url;
    let (bm, hist) = crate::browser::pages::rows(app);
    let row = |kind: Kind, p: &crate::browser::pages::Page| {
        let short = short_url(&p.url);
        let title = if p.title.trim().is_empty() { short.clone() } else { p.title.clone() };
        let detail = if p.folder.is_empty() { short.clone() } else { format!("{short} · {}", p.folder) };
        let key = format!("{}:{}", kind.tag(), p.url);
        let mut e = Entry::new(kind, key, title.clone(), detail, Run::Url(p.url.clone())).hay(format!("{title} {short}"));
        e.order = 0;
        e
    };
    let mut v: Vec<Entry> = bm.into_iter().map(|p| row(Kind::Bookmark, p)).collect();
    v.extend(hist.into_iter().map(|p| row(Kind::History, p)));
    v
}

/// Char indices of `word` in `title` (case ignored), for highlighting.
pub(super) fn word_hl(title: &str, word: &str) -> Vec<u32> {
    let t: Vec<char> = title.chars().flat_map(char::to_lowercase).collect();
    let w: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
    if w.is_empty() || t.len() != title.chars().count() {
        return Vec::new();
    }
    t.windows(w.len()).position(|x| x == w.as_slice()).map(|at| (at as u32..(at + w.len()) as u32).collect()).unwrap_or_default()
}

/// Files found for the current query arrived: show them, keeping the selected row, the first one too:
/// what Enter runs doesn't change under the user's hand.
pub fn files_ready(app: &mut App) {
    let Some(p) = app.ui.search.open.as_ref().filter(|p| p.mode == Mode::All) else { return };
    let key = p.results.get(p.sel).map(|e| e.key.clone());
    search(app);
    if let Some(p) = app.ui.search.open.as_mut()
        && let Some(i) = key.and_then(|k| p.results.iter().position(|e| e.key == k))
    {
        p.sel = i;
    }
    draw(app);
}

/// Search results of the full search under group headings (Apps, Windows, Keys …): groups in the
/// order of their best hit, ranking kept inside each; entries without a group stay first.
pub(super) fn grouped(results: Vec<Entry>) -> Vec<Entry> {
    let mut order: Vec<String> = Vec::new();
    for e in &results {
        let g = e.heading();
        if !g.is_empty() && !order.iter().any(|o| o == g) {
            order.push(g.to_string());
        }
    }
    let (mut out, rest): (Vec<Entry>, Vec<Entry>) = results.into_iter().partition(|e| e.heading().is_empty());
    for g in order {
        for e in rest.iter().filter(|e| e.heading() == g) {
            let mut e = e.clone();
            e.group = g.clone();
            // The heading names the kind: no tag on the right.
            e.tag = Some("");
            out.push(e);
        }
    }
    out
}

/// Bonus for `q` (lowercase words) found as whole words or word starts in `hay`.
pub(super) fn word_bonus(hay: &str, q: &str) -> f32 {
    let q = q.to_lowercase();
    let words: Vec<String> = hay.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).collect();
    let mut bonus = 0.0;
    for qw in q.split_whitespace() {
        if words.iter().any(|w| *w == qw) {
            bonus += 400.0;
        } else if words.iter().any(|w| w.starts_with(qw)) {
            bonus += 200.0;
        }
    }
    // Earlier words (the name) count a little more.
    if words.first().is_some_and(|w| q.split_whitespace().next().is_some_and(|qw| w.starts_with(qw))) {
        bonus += 50.0;
    }
    bonus
}

pub(super) fn sub_actions(e: &Entry, app: &App) -> Vec<Entry> {
    let sub = |title: &str, run: Run| Entry::new(Kind::Sub, "", title, "", run);
    let mut v = Vec::new();
    match (&e.kind, &e.run) {
        // An agent session (B-189): jump in, its test monitor, its folder, a new session there.
        (Kind::Action, Run::Call(c)) if c.name == "session.jump" => {
            let pid = c.params["pid"].as_i64().unwrap_or(0);
            v.push(sub("Jump in", e.run.clone()));
            if let Some(s) = app.core.agents.list.iter().find(|s| s.pid == pid) {
                if crate::agents::monitor(app, s).is_some() {
                    v.push(sub("Watch its test monitor", Run::Call(Call { name: "session.mirror".into(), params: json!({ "pid": pid }) })));
                }
                let dir = crate::folders::expand(&s.dir);
                v.push(sub("Open its folder", Run::Call(Call { name: "file.open".into(), params: json!({ "path": dir, "folder": true }) })));
                for a in crate::optional::Agent::all().filter(|a| a.program().is_some()) {
                    let call = Call { name: "session.new".into(), params: json!({ "agent": a.command(), "dir": s.dir }) };
                    v.push(sub(&format!("New {} session here", a.label()), Run::Call(call)));
                }
            }
        }
        (Kind::App, Run::Call(c)) => {
            let id = c.params["id"].as_str().unwrap_or_default().to_string();
            v.push(sub("Open or focus", e.run.clone()));
            v.push(sub("Open a new window", Run::Call(launch(&id, None, false))));
            if let Some(a) = app.ui.search.apps.get(&id) {
                for (aid, name) in &a.actions {
                    v.push(sub(name, Run::Call(launch(&id, Some(aid), false))));
                }
            }
        }
        (Kind::File, Run::Call(c)) => {
            let path = c.params["path"].as_str().unwrap_or_default().to_string();
            v.push(sub("Open", e.run.clone()));
            v.push(sub("Show in its folder", call("file.open", json!({ "path": path, "folder": true }))));
            v.push(sub("Copy the path", Run::Copy(path)));
        }
        (Kind::Window, Run::Call(c)) => {
            let addr = c.params["address"].clone();
            v.push(sub("Show", e.run.clone()));
            v.push(sub("Show beside the focused app", call("app.show", json!({ "address": addr, "beside": true }))));
            v.push(sub("Project folder …", call("panel.show", json!({ "mode": "folder", "window": addr }))));
            v.push(sub("Close", Run::Call(Call { name: "window.close".into(), params: json!({ "address": addr }) })));
            v.push(sub("Force quit …", Run::Call(Call { name: "window.kill".into(), params: json!({ "address": addr }) })));
        }
        (Kind::Action, Run::Call(c)) => {
            v.push(sub("Run", e.run.clone()));
            v.push(sub("Dry run (show the effect)", Run::DryRun(c.clone())));
        }
        (Kind::Action, Run::Complete(_)) => v.push(sub("Enter parameters", e.run.clone())),
        (Kind::Clip, Run::Clip(id)) => {
            let image = app.clip.peek(*id).is_some_and(|c| c.kind == crate::clipboard::Kind::Image);
            v.push(sub("Paste", e.run.clone()));
            if image && crate::capture::edit::on() {
                v.push(sub("Edit", Run::Call(Call { name: "capture.edit".into(), params: json!({ "clipboard_id": id }) })));
            }
        }
        (Kind::Emoji, Run::Emoji(base)) => {
            if let Some(x) = e.emoji.as_ref().filter(|x| x.tones.len() == 5) {
                v.push(sub(&format!("{base}  {}", e.title), e.run.clone()));
                for (t, name) in x.tones.iter().zip(crate::emoji::TONE_NAMES) {
                    v.push(sub(&format!("{t}  {name} skin tone"), Run::Emoji(t.clone())));
                }
            }
        }
        (Kind::Menu | Kind::System, Run::Menu(id)) => v = menu_sub(app, id),
        (Kind::Device, _) => {
            let addr = e.key.trim_start_matches("bt:");
            if let Ok(d) = crate::bluetooth::find(app, addr) {
                let p = json!({ "device": d.address });
                if d.paired {
                    if d.connected {
                        v.push(sub("Disconnect", call("bluetooth.disconnect", p.clone())));
                    } else {
                        v.push(sub("Connect", call("bluetooth.connect", p.clone())));
                    }
                    let t = if d.trusted { "Trusted: on (reconnects by itself)" } else { "Trusted: off" };
                    v.push(sub(t, call("bluetooth.trust", json!({ "device": d.address, "on": !d.trusted }))));
                    v.push(sub("Forget device", call("bluetooth.forget", p)));
                } else {
                    v.push(sub("Pair and connect", call("bluetooth.pair", p)));
                }
            }
        }
        (Kind::Sound, _) => {
            let Some(a) = &app.core.audio else { return v };
            let Some(params) = sound_params(e) else { return v };
            let muted = e.level.is_some_and(|l| l.1);
            let mut m = params.clone();
            m["mute"] = json!(!muted);
            if let Some(id) = e.key.strip_prefix("snd:app:") {
                v.push(sub(if muted { "Unmute" } else { "Mute" }, call("audio.mute", m)));
                let st = a.streams().into_iter().find(|s| s.id.to_string() == id);
                for o in a.outputs() {
                    if st.as_ref().is_some_and(|s| s.output.as_ref() == Some(&o.name) && s.pinned) {
                        continue;
                    }
                    v.push(sub(&format!("Play on {}", device_title(&o.desc)), call("audio.move", json!({ "app": id, "output": o.name }))));
                }
                if st.is_some_and(|s| s.pinned) {
                    v.push(sub("Follow the default output", call("audio.move", json!({ "app": id }))));
                }
            } else {
                let input = e.key.starts_with("snd:input:");
                let name = params["device"].as_str().unwrap_or("").to_string();
                let is_default = if input { a.default_input() } else { a.default_output() }.as_deref() == Some(name.as_str());
                if !is_default {
                    v.push(sub("Make default", call(if input { "audio.input" } else { "audio.output" }, json!({ "name": name }))));
                }
                v.push(sub(if muted { "Unmute" } else { "Mute" }, call("audio.mute", m)));
                for pct in [100, 50] {
                    let mut p = params.clone();
                    p["value"] = json!(pct);
                    v.push(sub(&format!("Volume {pct} %"), call("audio.volume", p)));
                }
            }
        }
        (Kind::Net, _) => {
            let Some(n) = &app.core.network else { return v };
            if let Some(uuid) = e.key.strip_prefix("net:") {
                let Some(s) = n.saved.iter().find(|s| s.uuid == uuid) else { return v };
                let p = json!({ "network": s.uuid });
                if n.active_of(&s.uuid).is_some() {
                    v.push(sub("Disconnect", call("network.disconnect", p.clone())));
                } else {
                    v.push(sub("Connect", call("network.connect", p.clone())));
                }
                let t = if s.autoconnect { "Connects by itself: on" } else { "Connects by itself: off" };
                v.push(sub(t, call("network.autoconnect", json!({ "network": s.uuid, "on": !s.autoconnect }))));
                v.push(sub("Forget (deletes its password)", call("network.forget", p)));
            } else if e.key.starts_with("wifi:") {
                v.push(sub(if matches!(e.run, Run::WifiPassword(_)) { "Join (asks for the password)" } else { "Join" }, e.run.clone()));
            }
        }
        (Kind::Setting, _) => {
            v.push(sub("Set", e.run.clone()));
            let key = if e.key.starts_with("theme:") { "theme.name".to_string() } else { e.key.trim_start_matches("set:").to_string() };
            v.push(sub("Reset to default", Run::Call(Call { name: "config.unset".into(), params: json!({ "key": key }) })));
        }
        _ => {}
    }
    v
}
