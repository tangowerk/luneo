//! The order of the full search (All): first how well the name fits, only then how often something
//! is used. A habit never lifts a weak hit over a strong one ("podcas" listed "Restart luneo-wm",
//! often used and matching by scattered letters, before Podcasts).

use super::*;

/// How well an entry fits the query, best last.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Fit {
    /// Only its letters occur, in order ("chrme"). Shown when nothing else fits.
    Loose,
    /// Every query word occurs somewhere, also inside a word.
    Inside,
    /// Every query word starts one of its keywords.
    Keyword,
    /// Every query word starts a word of the title.
    Word,
    /// The title starts with the query.
    Start,
    /// The title is the query.
    Whole,
    /// Chosen for just this query before, more than once.
    Learned,
}

/// Rows without a heading at the top: the best hits of every kind.
pub(super) const BEST: usize = 4;
/// Loose hits shown at most.
const LOOSE: usize = 6;

/// Lowercase without accents ("Lautstärke" is found by "lautstarke").
pub(super) fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(nucleo_matcher::chars::normalize).collect()
}

/// `w` starts a word of `text` (both folded).
fn starts_word(text: &str, w: &str) -> bool {
    text.match_indices(w).any(|(i, _)| !text[..i].chars().next_back().is_some_and(char::is_alphanumeric))
}

/// The fit of an entry's folded `title` and `hay` for the folded query; None: a query word doesn't occur.
pub(super) fn fit_of(title: &str, hay: &str, q: &str) -> Option<Fit> {
    if title == q {
        return Some(Fit::Whole);
    }
    if title.starts_with(q) {
        return Some(Fit::Start);
    }
    q.split_whitespace()
        .map(|w| {
            if starts_word(title, w) {
                Some(Fit::Word)
            } else if starts_word(hay, w) {
                Some(Fit::Keyword)
            } else {
                (title.contains(w) || hay.contains(w)).then_some(Fit::Inside)
            }
        })
        .min()?
}

/// Kinds with long texts or thousands of rows count one step less where only a word fits: "Open the
/// Music window" is no better answer to "music" than an app with that keyword.
pub(super) fn for_kind(fit: Fit, kind: Kind) -> Fit {
    match fit {
        Fit::Word if words_only(kind) => Fit::Keyword,
        Fit::Keyword if words_only(kind) => Fit::Inside,
        f => f,
    }
}

/// The order inside one fit: the kind, then use (at most ~40, growing ever slower), short titles first.
pub(super) fn inside(e: &Entry, used: f32, picked_before: bool) -> f32 {
    let kind = match e.kind {
        _ if e.is_app() => 30.0,
        Kind::Window => 25.0,
        Kind::System | Kind::Menu => 20.0,
        Kind::Optional | Kind::Device | Kind::Sound | Kind::Net => 15.0,
        Kind::Key => 12.0,
        Kind::Setting => 5.0,
        Kind::Bookmark => 2.0,
        Kind::History => -8.0,
        _ => 0.0,
    };
    let used = (8.0 * used.max(0.0).ln_1p()).min(40.0);
    kind + used + if picked_before { 25.0 } else { 0.0 } - e.title.chars().count().min(60) as f32 * 0.1
}

/// Ranks the entries for the query: (fit, index), best first. `score`: an entry's use; `picks`: what
/// was chosen for this query or a longer one, (query, key, weight).
pub(super) fn ranked(base: &[Entry], matcher: &mut Matcher, q: &str, score: impl Fn(&str) -> f32, picks: &[(String, String, f32)]) -> Vec<(Fit, usize)> {
    let fq = fold(q.trim());
    // The one chosen most for just this query, at least twice and not long ago.
    let learned = picks.iter().filter(|(p, _, w)| *p == fq && *w >= 1.0).max_by(|a, b| a.2.total_cmp(&b.2)).map(|(_, k, _)| k.as_str());
    let mut v: Vec<(Fit, f32, usize)> = Vec::new();
    for (i, e) in base.iter().enumerate() {
        let fit = if learned == Some(e.key.as_str()) {
            Fit::Learned
        } else {
            let (title, hay) = e.folded.get_or_init(|| (fold(&e.title), fold(&e.hay)));
            let Some(f) = fit_of(title, hay, &fq) else { continue };
            for_kind(f, e.kind)
        };
        v.push((fit, inside(e, score(&e.key), picks.iter().any(|(_, k, _)| *k == e.key)), i));
    }
    if v.is_empty() && !looks_like_path(q) {
        let pat = Pattern::parse(q.trim(), CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        for (i, e) in base.iter().enumerate().filter(|(_, e)| !words_only(e.kind)) {
            if let Some(s) = pat.score(Utf32Str::new(&e.title, &mut buf), matcher) {
                v.push((Fit::Loose, s as f32 + inside(e, score(&e.key), false) * 0.2, i));
            }
        }
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        v.truncate(LOOSE);
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    v.into_iter().map(|(f, _, i)| (f, i)).collect()
}

/// A query that names a file ("podcasts.md", "docs/").
pub(super) fn looks_like_path(q: &str) -> bool {
    q.contains('.') || q.contains('/')
}

/// The ranked entries as rows: the best few without a heading (their kind stands on the right), the
/// rest under group headings in the order of their best hit.
pub(super) fn rows(ranked: Vec<(Fit, Entry)>) -> Vec<Entry> {
    let best = ranked.iter().take(BEST).take_while(|(f, _)| *f >= Fit::Keyword || *f == Fit::Loose).count().max(1).min(ranked.len());
    let mut v: Vec<Entry> = ranked.into_iter().map(|(_, e)| e).collect();
    let rest = v.split_off(best);
    for e in &mut v {
        // Its heading names it where the kind has no tag of its own (a feature's rows).
        e.group.clear();
    }
    v.extend(grouped(rest));
    v
}

/// Where the files go: after everything else; a query that names a file has them before what fits
/// less than by its beginning.
pub(super) fn files_at(fits: &[Fit], q: &str, rows: usize) -> usize {
    if looks_like_path(q) { fits.iter().take(BEST).take_while(|f| **f >= Fit::Start).count() } else { rows }
}

/// The query as its choice is remembered; None: not remembered (prefixes, long texts, secrets).
pub(super) fn learnable(p: &Palette, key: &str) -> Option<String> {
    let q = p.query.trim();
    let plain = p.mode == Mode::All && p.secret.is_none() && !q.starts_with(['=', '>', '?', '<', '@', '+']);
    let ok = plain && !q.is_empty() && q.chars().count() <= 24 && p.base.iter().any(|e| e.key == key);
    ok.then(|| fold(q))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(kind: Kind, key: &str, title: &str, hay: &str) -> Entry {
        Entry::new(kind, key, title, "", Run::None).hay(hay)
    }

    fn base() -> Vec<Entry> {
        let mut app = e(Kind::System, "app:podcasts", "Podcasts", "Podcasts podcast folgen episodes hören listen");
        app.tag = Some("app");
        vec![
            e(Kind::System, "menu:restartwm", "Restart luneo-wm", "restart luneo-wm compositor reload apps close desktop"),
            app,
            e(Kind::Action, "act:podcasts.open", "Open the Podcasts window", "podcasts open Open the Podcasts window (at podcast feed)"),
            e(Kind::App, "app:chrome", "Google Chrome", "Google Chrome Web Browser internet google-chrome-stable"),
            e(Kind::App, "app:calc", "LibreOffice Calc", "LibreOffice Calc Spreadsheet chart sum formula"),
            e(Kind::App, "app:kitty", "kitty", "kitty Terminal emulator shell"),
            e(Kind::System, "mode:network", "Network", "network net wifi wlan vpn"),
            e(Kind::System, "mode:audio", "Audio", "audio sound lautstärke"),
        ]
    }

    fn order(q: &str, used: &str, picks: &[(String, String, f32)]) -> Vec<String> {
        let b = base();
        let mut m = Matcher::new(nucleo_matcher::Config::DEFAULT);
        ranked(&b, &mut m, q, |k| if k == used { 200.0 } else { 0.0 }, picks).into_iter().map(|(_, i)| b[i].key.clone()).collect()
    }

    #[test]
    fn a_habit_does_not_beat_the_name() {
        for q in ["pod", "podcas", "podcasts", "Podcasts "] {
            assert_eq!(order(q, "menu:restartwm", &[]), ["app:podcasts", "act:podcasts.open"], "{q}");
        }
        assert_eq!(order("wlan", "menu:restartwm", &[]), ["mode:network"]);
        assert_eq!(order("chrome", "", &[]), ["app:chrome"], "no Calc by scattered letters");
        assert_eq!(order("lautstarke", "", &[]), ["mode:audio"]);
        assert_eq!(order("term", "", &[]), ["app:kitty"]);
    }

    #[test]
    fn scattered_letters_only_when_nothing_else_fits() {
        assert_eq!(order("chrme", "", &[]).first().map(String::as_str), Some("app:chrome"));
        assert!(order("podcasts.md", "", &[]).is_empty(), "a file name finds files");
    }

    #[test]
    fn choices_are_learned() {
        let picks = |q: &str, w: f32| vec![(q.to_string(), "app:calc".to_string(), w)];
        assert_eq!(order("c", "", &[])[0], "app:chrome");
        assert_eq!(order("c", "", &picks("c", 4.0))[0], "app:calc");
        assert_eq!(order("pod", "", &picks("pod", 4.0))[0], "app:calc", "also what the name doesn't say");
        assert_eq!(order("pod", "", &picks("podx", 4.0))[0], "app:podcasts", "another query's choice doesn't");
    }

    #[test]
    fn fits() {
        assert_eq!(fit_of("audio output", "audio output usb-c", "audio output"), Some(Fit::Whole));
        assert_eq!(fit_of("audio output", "usb-c speaker", "output usb"), Some(Fit::Keyword));
        assert_eq!(fit_of("theme picker", "", "picker theme"), Some(Fit::Word));
        assert_eq!(fit_of("look.gap", "look gap", "gap"), Some(Fit::Word));
        assert_eq!(fit_of("screensaver", "", "saver"), Some(Fit::Inside));
        assert_eq!(fit_of("audio", "sound", "audio x"), None);
        // Take 9 #66: a shopping page must not match by scattered letters.
        assert_eq!(fit_of("amazon.de: meine bestellungen", "amazon.de/gp/your-account", "music moebius fm"), None);
        assert_eq!(for_kind(Fit::Word, Kind::History), Fit::Keyword);
    }

    #[test]
    fn best_first_then_groups_then_files() {
        let v: Vec<(Fit, Entry)> = (0..6).map(|i| (Fit::Word, e(if i % 2 == 0 { Kind::Key } else { Kind::Setting }, &format!("k{i}"), "x", "x"))).collect();
        let r = rows(v);
        assert!(r[..BEST].iter().all(|e| e.group.is_empty()) && r[BEST..].iter().all(|e| !e.group.is_empty()));
        assert_eq!(files_at(&[Fit::Inside], "pod", 5), 5);
        assert_eq!(files_at(&[Fit::Inside], "pod.md", 5), 0);
        assert_eq!(files_at(&[Fit::Whole, Fit::Inside], "look.gap", 5), 1, "the setting named exactly stays first");
        assert!(rows(Vec::new()).is_empty());
    }
}
