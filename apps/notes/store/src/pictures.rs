//! Pictures in notes: files in `Pictures/`, shown by a line `![…](../Pictures/NAME)` as other Markdown programs read it too.

use std::path::PathBuf;

use crate::{Store, free, private_dirs, text, write_beside};

/// The folder pictures are kept in.
pub const PICTURES: &str = "Pictures";
/// A larger picture isn't taken.
pub const MAX_PICTURE: usize = 32 << 20;

/// What a picture is called in its folder: nothing in it that a link would have to escape.
fn plain(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || "._".contains(c) { c } else { '-' }).collect();
    let mut out = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-").trim_matches('.').to_string();
    while out.len() > 100 {
        out.pop();
    }
    if out.is_empty() { "picture".into() } else { out }
}

/// `%20` and the like as what they stand for.
fn decoded(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap_or_else(|_| s.into())
}

/// The way from `folder` to a file, both beneath the notes folder.
fn way(folder: &str, file: &str) -> String {
    let (f, t): (Vec<&str>, Vec<&str>) = (folder.split('/').filter(|p| !p.is_empty()).collect(), file.split('/').collect());
    let same = f.iter().zip(&t[..t.len() - 1]).take_while(|(a, b)| a == b).count();
    let s = "../".repeat(f.len() - same) + &t[same..].join("/");
    if s.contains([' ', '(', ')']) { format!("<{s}>") } else { s }
}

/// The byte ranges of the links of all pictures in a text, code left out.
fn links(t: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (l, _) in text::lines(t).filter(|l| !l.1) {
        let at = l.as_ptr() as usize - t.as_ptr() as usize;
        let mut from = 0;
        while let Some(i) = l[from..].find("![").map(|i| i + from) {
            from = i + 2;
            if let Some((a, b)) = text::link_at(l, i + 1).map(|k| k.1) {
                out.push((at + a, at + b));
                from = b;
            }
        }
    }
    out
}

impl Store {
    /// Keeps a picture (PNG or JPEG). Returns its file beneath the notes folder.
    pub fn keep_picture(&self, name: &str, data: &[u8]) -> Result<String, String> {
        let ext = match data {
            d if d.starts_with(b"\x89PNG") => "png",
            [0xff, 0xd8, ..] => "jpg",
            _ => return Err("not a PNG or JPEG picture".into()),
        };
        if data.len() > MAX_PICTURE {
            return Err(format!("larger than {} MB", MAX_PICTURE >> 20));
        }
        let dir = self.dir(PICTURES)?;
        private_dirs(&dir)?;
        let tmp = write_beside(&dir, data)?;
        let r = free(&dir, &plain(name), ext, |to| std::fs::hard_link(&tmp, to));
        let _ = std::fs::remove_file(&tmp);
        r.map(|n| format!("{PICTURES}/{n}"))
    }

    /// The line that shows the picture `file` in a note of `folder`.
    pub fn picture_line(folder: &str, file: &str) -> String {
        format!("![]({})", way(folder, file))
    }

    /// Where a link in a note of `folder` leads beneath the notes folder. None: elsewhere.
    fn target(folder: &str, link: &str) -> Option<String> {
        if link.starts_with('/') || link.contains("://") {
            return None;
        }
        let link = decoded(link);
        let mut at: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
        for p in link.split('/') {
            match p {
                "" | "." => {}
                ".." => _ = at.pop()?,
                p => at.push(p),
            }
        }
        Some(at.join("/"))
    }

    /// The file of a picture in a note of `folder`: only one beneath the notes folder.
    pub fn picture(&self, folder: &str, link: &str) -> Option<PathBuf> {
        self.dir(&Self::target(folder, link)?).ok().filter(|p| p.is_file())
    }

    /// A text that moves from one folder to another, its pictures still found. None: nothing to change.
    pub fn relinked(&self, t: &str, from: &str, to: &str) -> Option<String> {
        let mut out = t.to_string();
        for (a, b) in links(t).into_iter().rev() {
            if self.picture(from, &t[a..b]).is_some()
                && let Some(file) = Self::target(from, &t[a..b])
            {
                // The brackets of `<a b.png>` go with it.
                let wrapped = t[..a].ends_with('<') && t[b..].starts_with('>');
                let r = if wrapped { a - 1..b + 1 } else { a..b };
                out.replace_range(r, &way(to, &file));
            }
        }
        (out != t).then_some(out)
    }

    /// Removes the pictures of texts that are gone for good (each with the folder it was in) unless a note still names them,
    /// one in the trash too.
    pub(crate) fn drop_pictures(&self, gone: &[(String, String)]) {
        let mut files: Vec<String> = Vec::new();
        for (folder, t) in gone {
            // Only what luneo put there: a picture elsewhere is the user's own.
            files.extend(links(t).into_iter().filter_map(|(a, b)| Self::target(folder, &t[a..b])).filter(|f| f.strip_prefix(PICTURES).is_some_and(|r| r.starts_with('/') && !r[1..].contains('/'))));
        }
        if files.is_empty() {
            return;
        }
        let mut kept = Vec::new();
        self.walk("", crate::DEPTH, &mut |_| {}, &mut |rel| kept.push(self.root().join(rel)));
        for (_, sub) in self.trash_entries() {
            let base = self.trash_entry(&sub);
            base.walk("", crate::DEPTH, &mut |_| {}, &mut |rel| kept.push(base.root().join(rel)));
        }
        for p in kept {
            // What can't be read may name any of them.
            let Ok(b) = std::fs::read(&p) else { return };
            let t = String::from_utf8_lossy(&b);
            let d = decoded(&t);
            files.retain(|f| !f.rsplit('/').next().is_some_and(|n| t.contains(n) || d.contains(n)));
        }
        for f in files {
            if let Ok(p) = self.dir(&f) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}
