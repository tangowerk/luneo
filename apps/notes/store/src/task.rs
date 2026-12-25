//! Tasks: boxes in any note, with an optional date behind them: `- [ ] Call back @2026-12-28 10:00`. Typed, the date may be a
//! word (`@tomorrow`, `@mo 10:00`, `@28.12.`); [`settle`] writes it out, so that the file says the same on any day.

/// Days since 1970, and minutes of the day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Due {
    pub day: i64,
    pub min: Option<u16>,
}

/// A box that isn't ticked.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    /// The byte its line begins at.
    pub at: usize,
    /// The whole line as it is in the note.
    pub line: String,
    /// What it says, without marks and date.
    pub text: String,
    pub due: Option<Due>,
}

/// The local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub day: i64,
    pub min: u16,
}

fn tm(epoch: i64) -> libc::tm {
    let s = epoch as libc::time_t;
    // SAFETY: an all-zero tm is valid, localtime_r only writes into it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&s, &mut tm);
        tm
    }
}

pub fn local(epoch: i64) -> Now {
    let t = tm(epoch);
    Now { day: days(i64::from(t.tm_year) + 1900, i64::from(t.tm_mon) + 1, i64::from(t.tm_mday)), min: (t.tm_hour * 60 + t.tm_min) as u16 }
}

pub fn epoch_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

pub fn now() -> Now {
    local(epoch_now())
}

/// Seconds since 1970 of a local day and minute.
pub fn epoch(day: i64, min: u16) -> i64 {
    let (y, m, d) = civil(day);
    // SAFETY: a zeroed tm with the fields set; mktime reads and normalises it.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        (t.tm_year, t.tm_mon, t.tm_mday) = ((y - 1900) as i32, m as i32 - 1, d as i32);
        (t.tm_hour, t.tm_min, t.tm_isdst) = (i32::from(min / 60), i32::from(min % 60), -1);
        libc::mktime(&mut t) as i64
    }
}

fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil(day: i64) -> (i64, i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

/// A day that exists.
fn date(y: i64, m: i64, d: i64) -> Option<i64> {
    let n = days(y, m, d);
    ((1970..=9999).contains(&y) && (1..=12).contains(&m) && civil(n) == (y, m, d)).then_some(n)
}

const DAYS: [(&str, &[&str]); 7] = [
    ("Mon", &["mo", "mon", "montag", "monday"]), ("Tue", &["di", "tue", "dienstag", "tuesday"]), ("Wed", &["mi", "wed", "mittwoch", "wednesday"]),
    ("Thu", &["do", "thu", "donnerstag", "thursday"]), ("Fri", &["fr", "fri", "freitag", "friday"]), ("Sat", &["sa", "sat", "samstag", "saturday"]),
    ("Sun", &["so", "sun", "sonntag", "sunday"]),
];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn weekday(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

impl Due {
    /// As it is written in the file.
    pub fn written(&self) -> String {
        let (y, m, d) = civil(self.day);
        let time = self.min.map_or(String::new(), |t| format!(" {}", clock(t)));
        format!("@{y:04}-{m:02}-{d:02}{time}")
    }

    /// Short, as seen from today.
    pub fn label(&self, today: i64) -> String {
        let (y, m, d) = civil(self.day);
        let day = match self.day - today {
            0 => "today".to_string(),
            1 => "tomorrow".into(),
            -1 => "yesterday".into(),
            2..=6 => DAYS[weekday(self.day)].0.into(),
            _ if y == civil(today).0 => format!("{d} {}", MONTHS[m as usize - 1]),
            _ => format!("{d} {} {y}", MONTHS[m as usize - 1]),
        };
        match self.min {
            Some(t) if self.day == today => clock(t),
            Some(t) => format!("{day} {}", clock(t)),
            None => day,
        }
    }

    pub fn over(&self, n: Now) -> bool {
        self.day < n.day || self.day == n.day && self.min.is_some_and(|m| m <= n.min)
    }
}

pub fn clock(min: u16) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

/// Where an `@` that begins a word is.
fn ats(line: &str) -> impl Iterator<Item = usize> {
    line.match_indices('@').map(|(i, _)| i).filter(|i| line[..*i].chars().next_back().is_none_or(char::is_whitespace))
}

/// The written out date in a line: its bytes and what it says.
pub fn due_in(line: &str) -> Option<(usize, usize, Due)> {
    ats(line).find_map(|i| {
        let r = &line[i + 1..];
        let day = iso(r.get(..10)?)?;
        if r[10..].starts_with(|c: char| c.is_alphanumeric() || c == '-') {
            return None;
        }
        let min = r.get(10..16).and_then(|t| t.strip_prefix(' ')).and_then(hm).filter(|_| !r[16..].starts_with(|c: char| c.is_alphanumeric()));
        Some((i, i + if min.is_some() { 17 } else { 11 }, Due { day, min }))
    })
}

fn iso(s: &str) -> Option<i64> {
    let mut p = s.split('-').map(number);
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    p.next().is_none().then_some(())?;
    date(y, m, d)
}

fn number(s: &str) -> Option<i64> {
    (!s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

fn hm(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    let (h, m) = (number(h)?, number(m).filter(|_| m.len() == 2)?);
    (h < 24 && m < 60).then_some((h * 60 + m) as u16)
}

/// A time at the beginning of `words`, and how many of them it takes: `10:00`, `10h`, `10 Uhr`, `9am`.
fn time(words: &[&str]) -> Option<(u16, usize)> {
    let w = words.first()?.to_lowercase();
    let next = words.get(1).map(|w| w.to_lowercase()).unwrap_or_default();
    if let Some(t) = hm(&w) {
        return Some((t, if next == "uhr" { 2 } else { 1 }));
    }
    let digits = w.len() - w.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (n, unit) = (number(&w[..digits])?, &w[digits..]);
    let (unit, used) = if unit.is_empty() { (next.as_str(), 2) } else { (unit, 1) };
    let h = match unit {
        "h" | "uhr" => n,
        "am" if (1..=12).contains(&n) => n % 12,
        "pm" if (1..=12).contains(&n) => n % 12 + 12,
        _ => return None,
    };
    (h < 24).then_some(((h * 60) as u16, used))
}

/// The day a word means. A weekday is the next one; .1: it may also be today, when the time is still to come.
fn day(w: &str, n: Now) -> Option<(i64, bool)> {
    let w = w.to_lowercase();
    if let Some(i) = DAYS.iter().position(|d| d.1.contains(&w.as_str())) {
        let ahead = (i as i64 - weekday(n.day) as i64).rem_euclid(7);
        return Some(if ahead == 0 { (n.day + 7, true) } else { (n.day + ahead, false) });
    }
    let plain = match w.as_str() {
        "heute" | "today" => Some(n.day),
        "morgen" | "tomorrow" => Some(n.day + 1),
        "übermorgen" | "uebermorgen" => Some(n.day + 2),
        _ => w.strip_prefix('+').and_then(number).map(|d| n.day + d).or_else(|| iso(&w)),
    };
    if let Some(d) = plain {
        return Some((d, false));
    }
    let mut p = w.trim_end_matches('.').split('.').map(number);
    let (d, m, y) = (p.next()??, p.next()??, p.next());
    if p.next().is_some() {
        return None;
    }
    match y {
        Some(y) => date(y.map(|y| if y < 100 { 2000 + y } else { y })?, m, d),
        // Without a year it is the next one.
        None => {
            let this = civil(n.day).0;
            date(this, m, d).filter(|x| *x >= n.day).or_else(|| (this + 1..this + 9).find_map(|y| date(y, m, d)))
        }
    }
    .map(|d| (d, false))
}

/// The line with the date it names in words written out. None: there is none, or it is written out already.
pub fn settle(line: &str, n: Now) -> Option<String> {
    if due_in(line).is_some() {
        return None;
    }
    ats(line).find_map(|i| {
        let rest = &line[i + 1..];
        if rest.starts_with(char::is_whitespace) {
            return None;
        }
        // Words with where they end; punctuation behind one isn't part of it.
        let mut words: Vec<(&str, usize)> = Vec::new();
        let mut at = 0;
        for w in rest.split(' ').take(3) {
            let t = w.trim_end_matches([',', ';', '!', '?', ')', ':']);
            words.push((t, at + t.len()));
            at += w.len() + 1;
            if t.len() < w.len() {
                break;
            }
        }
        // "tomorrow." ends a sentence, "28.12." is a date.
        if day(words[0].0, n).is_none() {
            let t = words[0].0.trim_end_matches('.');
            words[0] = (t, t.len());
        }
        let plain: Vec<&str> = words.iter().map(|w| w.0).collect();
        let named = day(plain[0], n);
        let (due, used) = match named {
            Some((d, today)) => {
                let t = time(&plain[1..]);
                let d = if today && t.is_some_and(|t| t.0 > n.min) { n.day } else { d };
                (Due { day: d, min: t.map(|t| t.0) }, 1 + t.map_or(0, |t| t.1))
            }
            None => {
                let (t, used) = time(&plain)?;
                (Due { day: if t > n.min { n.day } else { n.day + 1 }, min: Some(t) }, used)
            }
        };
        let end = i + 1 + words[used - 1].1;
        Some(format!("{}{}{}", &line[..i], due.written(), &line[end..]))
    })
}

/// What follows the box of a line, and whether it is ticked.
pub fn boxed(line: &str) -> Option<(bool, &str)> {
    let l = line.trim_start();
    let l = ["- ", "* ", "+ "].iter().find_map(|m| l.strip_prefix(m))?;
    [("[ ] ", false), ("[x] ", true), ("[X] ", true)].iter().find_map(|(m, on)| Some((*on, l.strip_prefix(m)?)))
}

/// The line with its box ticked or not.
pub fn ticked(line: &str, on: bool) -> String {
    let (from, to) = if on { ("[ ]", "[x]") } else { ("[x]", "[ ]") };
    line.replacen(from, to, 1)
}

/// The line with another date.
pub fn moved(line: &str, due: Due) -> String {
    match due_in(line) {
        Some((a, b, _)) => format!("{}{}{}", &line[..a], due.written(), &line[b..]),
        None => format!("{} {}", line.trim_end(), due.written()),
    }
}

/// The open boxes of a text.
pub fn open(text: &str) -> Vec<Task> {
    let mut out = Vec::new();
    for (l, code) in crate::text::lines(text) {
        let Some((false, _)) = boxed(l).filter(|_| !code) else { continue };
        let due = due_in(l);
        let bare = due.map_or_else(|| l.to_string(), |(a, b, _)| format!("{}{}", &l[..a], &l[b..]));
        let said = boxed(&bare).map_or("", |b| b.1).replace("**", "").replace("~~", "").replace('`', "");
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        if !said.is_empty() {
            out.push(Task { at: l.as_ptr() as usize - text.as_ptr() as usize, line: l.into(), text: said, due: due.map(|d| d.2) });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Friday, 25 December 2026, 14:30.
    fn n() -> Now {
        Now { day: date(2026, 12, 25).unwrap(), min: 14 * 60 + 30 }
    }

    #[test]
    fn days_and_back() {
        assert_eq!((days(1970, 1, 1), days(2000, 3, 1)), (0, 11_017));
        for d in (-1000..60_000).step_by(7) {
            let (y, m, x) = civil(d);
            assert_eq!(days(y, m, x), d);
        }
        assert_eq!(DAYS[weekday(n().day)].0, "Fri");
        assert_eq!((date(2027, 2, 29), date(2028, 2, 29).is_some()), (None, true));
        let e = epoch(n().day, 870);
        assert_eq!(local(e), n());
    }

    #[test]
    fn dates_in_words() {
        for (w, to) in [
            ("@heute", "@2026-12-25"), ("@morgen 10:00", "@2026-12-26 10:00"), ("@Übermorgen", "@2026-12-27"), ("@mo", "@2026-12-28"), ("@Monday 9am", "@2026-12-28 09:00"),
            ("@fr", "@2027-01-01"), ("@fr 16:00", "@2026-12-25 16:00"), ("@fr 9:00", "@2027-01-01 09:00"), ("@28.12.", "@2026-12-28"), ("@28.12. 10 Uhr", "@2026-12-28 10:00"),
            ("@1.2.", "@2027-02-01"), ("@1.2.2028", "@2028-02-01"), ("@29.2.", "@2028-02-29"), ("@+3", "@2026-12-28"), ("@15:00", "@2026-12-25 15:00"), ("@8:00", "@2026-12-26 08:00"),
            ("@18h", "@2026-12-25 18:00"), ("@morgen, dann mehr", "@2026-12-26, dann mehr"), ("@morgen 3 Eier", "@2026-12-26 3 Eier"), ("@tomorrow.", "@2026-12-26."), ("@2026-1-5", "@2026-01-05"),
        ] {
            assert_eq!(settle(&format!("- [ ] a {w}"), n()), Some(format!("- [ ] a {to}")), "{w}");
        }
        for w in ["@", "@ morgen", "@peter", "a@morgen.de", "@31.2.", "@25:00", "@2026-12-28", "@10", "@1.2.3.4", "@é", "@+99999"] {
            assert_eq!(settle(&format!("- [ ] a {w}"), n()), None, "{w}");
        }
    }

    #[test]
    fn dates_written_out() {
        let d = |l: &str| due_in(l).map(|(a, b, d)| (l[a..b].to_string(), d.written()));
        for w in ["@2026-12-28 10:00", "@2026-12-28"] {
            assert_eq!(d(&format!("a {w} ü")), Some((w.into(), w.into())));
        }
        assert_eq!(d("a @2026-12-28 10:0ü").unwrap().0, "@2026-12-28");
        for l in ["a@2026-12-28", "@2026-13-01", "@2026-12-2ü", "@2026-12-288", "@"] {
            assert_eq!(d(l), None, "{l}");
        }
        let due = |w: &str| due_in(w).unwrap().2.label(n().day);
        assert_eq!([due("@2026-12-25 15:00"), due("@2026-12-26 10:00"), due("@2026-12-29"), due("@2027-01-02"), due("@2026-11-02")], ["15:00", "tomorrow 10:00", "Tue", "2 Jan 2027", "2 Nov"]);
        assert!(due_in("@2026-12-25 14:30").unwrap().2.over(n()) && !due_in("@2026-12-25").unwrap().2.over(n()));
    }

    #[test]
    fn open_boxes_of_a_text() {
        let t = "# Ü\n- [ ] **Käse** kaufen @2026-12-28 10:00\n- [x] weg\n  * [ ] `tief`\n- [ ] \n```\n- [ ] code\n```\n- [ ] Ende";
        let o = open(t);
        assert_eq!(o.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["Käse kaufen", "tief", "Ende"]);
        assert!(o.iter().all(|x| t[x.at..].starts_with(&x.line)));
        assert_eq!(o[0].due, Some(Due { day: n().day + 3, min: Some(600) }));
        assert_eq!(ticked(&o[1].line, true), "  * [x] `tief`");
        assert_eq!(moved(&o[0].line, Due { day: n().day, min: None }), "- [ ] **Käse** kaufen @2026-12-25");
        assert_eq!(moved(&o[2].line, Due { day: n().day, min: None }), "- [ ] Ende @2026-12-25");
    }
}
