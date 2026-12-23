//! The podcasts on disk: SQLite (`podcasts.db`), beside it `covers/`, `files/` (downloads) and `publish.json`.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::feed::{self, Feed};

pub struct Store {
    pub db: Connection,
    pub dir: PathBuf,
}

pub type Res<T> = rusqlite::Result<T>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS feeds (
  id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL DEFAULT '', author TEXT NOT NULL DEFAULT '',
  about TEXT NOT NULL DEFAULT '', link TEXT NOT NULL DEFAULT '', image TEXT NOT NULL DEFAULT '', cover TEXT NOT NULL DEFAULT '',
  etag TEXT NOT NULL DEFAULT '', modified TEXT NOT NULL DEFAULT '', checked INTEGER NOT NULL DEFAULT 0,
  error TEXT NOT NULL DEFAULT '', sub INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS episodes (
  id INTEGER PRIMARY KEY, feed INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE, guid TEXT NOT NULL,
  title TEXT NOT NULL, url TEXT NOT NULL, ts INTEGER NOT NULL, secs INTEGER NOT NULL, notes TEXT NOT NULL,
  chapters TEXT NOT NULL DEFAULT '', chapters_url TEXT NOT NULL DEFAULT '',
  transcript_url TEXT NOT NULL DEFAULT '', transcript_type TEXT NOT NULL DEFAULT '',
  pos REAL NOT NULL DEFAULT 0, heard INTEGER NOT NULL DEFAULT 0, new INTEGER NOT NULL DEFAULT 0, told INTEGER NOT NULL DEFAULT 1,
  file TEXT NOT NULL DEFAULT '', played INTEGER NOT NULL DEFAULT 0, UNIQUE(feed, guid));
CREATE INDEX IF NOT EXISTS ep_feed ON episodes(feed, ts DESC);
CREATE INDEX IF NOT EXISTS ep_new ON episodes(new) WHERE new = 1;
CREATE INDEX IF NOT EXISTS ep_pos ON episodes(played) WHERE played > 0;
CREATE TABLE IF NOT EXISTS queue (n INTEGER PRIMARY KEY, episode INTEGER NOT NULL UNIQUE REFERENCES episodes(id) ON DELETE CASCADE);
CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);
PRAGMA user_version = 1;";

/// The columns of a row in a list ([`ep_row`]).
const EP: &str = "e.id, e.feed, e.title, f.title, e.ts, e.secs, e.pos, e.heard, e.new, e.file, f.cover";

fn ep_row(r: &Row) -> Res<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "feed": r.get::<_, i64>(1)?, "title": r.get::<_, String>(2)?, "podcast": r.get::<_, String>(3)?,
        "ts": r.get::<_, i64>(4)?, "secs": r.get::<_, i64>(5)?, "pos": r.get::<_, f64>(6)?, "heard": r.get::<_, bool>(7)?,
        "new": r.get::<_, bool>(8)?, "file": !r.get::<_, String>(9)?.is_empty(), "cover": r.get::<_, String>(10)?,
    }))
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A new subscription begins with its newest episode as new (when it isn't old), so there is something to start with.
fn first_new(db: &Connection, feed: i64) -> Res<()> {
    db.execute(
        "UPDATE episodes SET new = 1 WHERE heard = 0 AND pos = 0 AND ts > ?2 AND id = (SELECT id FROM episodes WHERE feed = ?1 ORDER BY ts DESC, id LIMIT 1)",
        [feed, now() - 14 * 86400],
    )?;
    Ok(())
}

/// What playing an episode needs.
#[derive(Clone, Debug, Default)]
pub struct Ep {
    pub id: i64,
    pub feed: i64,
    pub title: String,
    pub podcast: String,
    pub url: String,
    pub file: String,
    pub secs: f64,
    pub pos: f64,
    pub cover: String,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store, String> {
        use std::os::unix::fs::DirBuilderExt;
        for d in [dir.to_path_buf(), dir.join("covers"), dir.join("files")] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let db = Connection::open(dir.join("podcasts.db")).map_err(|e| e.to_string())?;
        Self::with(db, dir)
    }

    fn with(db: Connection, dir: &Path) -> Result<Store, String> {
        let init = || -> Res<()> {
            db.busy_timeout(std::time::Duration::from_secs(5))?;
            db.pragma_update(None, "journal_mode", "WAL")?;
            db.pragma_update(None, "synchronous", "NORMAL")?;
            db.pragma_update(None, "foreign_keys", true)?;
            db.execute_batch(SCHEMA)
        };
        init().map_err(|e| format!("podcasts.db: {e}"))?;
        Ok(Store { db, dir: dir.to_path_buf() })
    }

    pub fn get(&self, k: &str) -> String {
        self.db.query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get(0)).unwrap_or_default()
    }

    pub fn set(&self, k: &str, v: &str) {
        let _ = self.db.execute("INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2", [k, v]);
    }

    /// The feed's id; added when it isn't there.
    pub fn feed_id(&self, url: &str) -> Res<i64> {
        self.db.execute("INSERT OR IGNORE INTO feeds(url) VALUES(?1)", [url])?;
        self.db.query_row("SELECT id FROM feeds WHERE url = ?1", [url], |r| r.get(0))
    }

    /// Stores a fetched feed; returns how many episodes are new since the last time.
    pub fn update(&mut self, id: i64, f: &Feed, etag: &str, modified: &str, quiet: bool) -> Res<usize> {
        let (checked, sub): (i64, bool) = self.db.query_row("SELECT checked, sub FROM feeds WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let newest: i64 = self.db.query_row("SELECT coalesce(max(ts), 0) FROM episodes WHERE feed = ?1", [id], |r| r.get(0))?;
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE feeds SET title = ?2, author = ?3, about = ?4, link = ?5, image = ?6, etag = ?7, modified = ?8, checked = ?9, error = '' WHERE id = ?1",
            params![id, f.title, f.author, f.about, f.link, f.image, etag, modified, now()],
        )?;
        let mut n = 0;
        for e in &f.episodes {
            let ch = if e.chapters.is_empty() { String::new() } else { feed::chapters_json(&e.chapters).to_string() };
            let there: Option<i64> = tx.query_row("SELECT id FROM episodes WHERE feed = ?1 AND guid = ?2", params![id, e.guid], |r| r.get(0)).optional()?;
            if let Some(ep) = there {
                // A length measured by playing stays when the feed has none.
                tx.execute(
                    "UPDATE episodes SET title = ?2, url = ?3, ts = CASE WHEN ?4 > 0 THEN ?4 ELSE ts END, secs = CASE WHEN ?5 > 0 THEN ?5 ELSE secs END,
                     notes = ?6, chapters = CASE WHEN ?7 != '' THEN ?7 ELSE chapters END, chapters_url = ?8, transcript_url = ?9, transcript_type = ?10 WHERE id = ?1",
                    params![ep, e.title, e.url, e.ts, e.secs, e.notes, ch, e.chapters_url, e.transcript_url, e.transcript_type],
                )?;
                continue;
            }
            // Known before: a feed whose old episodes got new ids brings nothing new.
            let ts = if e.ts > 0 { e.ts } else if checked > 0 { now() } else { 0 };
            let new = checked > 0 && sub && ts > newest - 2 * 86400 && ts > now() - 30 * 86400;
            n += new as usize;
            tx.execute(
                "INSERT INTO episodes(feed, guid, title, url, ts, secs, notes, chapters, chapters_url, transcript_url, transcript_type, new, told)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![id, e.guid, e.title, e.url, ts, e.secs, e.notes, ch, e.chapters_url, e.transcript_url, e.transcript_type, new, !new || quiet],
            )?;
        }
        if checked == 0 && sub {
            first_new(&tx, id)?;
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn failed(&self, id: i64, error: &str) {
        let _ = self.db.execute("UPDATE feeds SET error = ?2 WHERE id = ?1", params![id, error]);
    }

    /// Subscribes or ends it.
    pub fn subscribe(&self, id: i64, on: bool) -> Res<()> {
        self.db.execute("UPDATE feeds SET sub = ?2 WHERE id = ?1", params![id, on])?;
        self.db.execute("UPDATE episodes SET new = 0 WHERE feed = ?1", [id])?;
        if on {
            first_new(&self.db, id)?;
        }
        Ok(())
    }

    /// (id, address, etag, last-modified) of the feeds to fetch.
    pub fn to_fetch(&self, id: Option<i64>) -> Res<Vec<(i64, String, String, String)>> {
        let mut q = self.db.prepare("SELECT id, url, etag, modified FROM feeds WHERE CASE WHEN ?1 IS NULL THEN sub = 1 ELSE id = ?1 END")?;
        q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }

    pub fn feeds(&self) -> Res<Vec<Value>> {
        let mut q = self.db.prepare(
            "SELECT id, title, url, cover, error, (SELECT count(*) FROM episodes WHERE feed = feeds.id AND new = 1) FROM feeds
             WHERE sub = 1 ORDER BY title COLLATE NOCASE",
        )?;
        q.query_map([], |r| {
            let (title, url): (String, String) = (r.get(1)?, r.get(2)?);
            Ok(json!({ "id": r.get::<_, i64>(0)?, "title": if title.is_empty() { &url } else { &title }, "cover": r.get::<_, String>(3)?,
                       "error": r.get::<_, String>(4)?, "new": r.get::<_, i64>(5)? }))
        })?
        .collect()
    }

    pub fn feed(&self, id: i64) -> Res<Value> {
        self.db.query_row(
            "SELECT id, title, author, about, link, cover, error, sub, checked, url, (SELECT count(*) FROM episodes WHERE feed = feeds.id) FROM feeds WHERE id = ?1",
            [id],
            |r| {
                Ok(json!({ "id": id, "title": r.get::<_, String>(1)?, "author": r.get::<_, String>(2)?, "about": r.get::<_, String>(3)?,
                    "link": r.get::<_, String>(4)?, "cover": r.get::<_, String>(5)?, "error": r.get::<_, String>(6)?, "sub": r.get::<_, bool>(7)?,
                    "checked": r.get::<_, i64>(8)?, "url": r.get::<_, String>(9)?, "count": r.get::<_, i64>(10)? }))
            },
        )
    }

    fn list(&self, cond: &str, p: impl rusqlite::Params) -> Res<Vec<Value>> {
        let mut q = self.db.prepare(&format!("SELECT {EP} FROM episodes e JOIN feeds f ON f.id = e.feed {cond}"))?;
        q.query_map(p, ep_row)?.collect()
    }

    pub fn of_feed(&self, feed: i64, from: i64, n: i64) -> Res<Vec<Value>> {
        self.list("WHERE e.feed = ?1 ORDER BY e.ts DESC, e.id LIMIT ?3 OFFSET ?2", [feed, from, n])
    }

    pub fn started(&self, n: i64) -> Res<Vec<Value>> {
        self.list("WHERE e.played > 0 AND e.heard = 0 AND e.pos > 0 ORDER BY e.played DESC LIMIT ?1", [n])
    }

    pub fn fresh(&self) -> Res<Vec<Value>> {
        self.list("WHERE e.new = 1 AND f.sub = 1 ORDER BY e.ts DESC LIMIT 200", [])
    }

    pub fn downloads(&self) -> Res<Vec<Value>> {
        self.list("WHERE e.file != '' ORDER BY e.ts DESC", [])
    }

    pub fn queue(&self) -> Res<Vec<Value>> {
        self.list("JOIN queue q ON q.episode = e.id ORDER BY q.n", [])
    }

    pub fn row(&self, id: i64) -> Res<Value> {
        self.db.query_row(&format!("SELECT {EP} FROM episodes e JOIN feeds f ON f.id = e.feed WHERE e.id = ?1"), [id], ep_row)
    }

    /// Episodes of subscribed podcasts by title.
    pub fn find(&self, q: &str) -> Res<Vec<Value>> {
        let like = format!("%{}%", q.replace(['%', '_'], " ").replace(['\'', '’'], ""));
        self.list("WHERE f.sub = 1 AND REPLACE(REPLACE(e.title, '''', ''), '’', '') LIKE ?1 ORDER BY e.ts DESC LIMIT 30", [like])
    }

    pub fn ep(&self, id: i64) -> Res<Ep> {
        self.db.query_row(
            "SELECT e.id, e.feed, e.title, f.title, e.url, e.file, e.secs, e.pos, f.cover FROM episodes e JOIN feeds f ON f.id = e.feed WHERE e.id = ?1",
            [id],
            |r| {
                Ok(Ep { id: r.get(0)?, feed: r.get(1)?, title: r.get(2)?, podcast: r.get(3)?, url: r.get(4)?, file: r.get(5)?, secs: r.get::<_, i64>(6)? as f64,
                    pos: r.get(7)?, cover: r.get(8)? })
            },
        )
    }

    /// The whole episode for its page: notes with links, chapters, where a transcript is.
    pub fn details(&self, id: i64) -> Res<Value> {
        let mut v = self.row(id)?;
        let (html, ch, curl, turl, link): (String, String, String, String, String) = self.db.query_row(
            "SELECT e.notes, e.chapters, e.chapters_url, e.transcript_url, f.link FROM episodes e JOIN feeds f ON f.id = e.feed WHERE e.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        let (text, links) = feed::notes(&html);
        let mut c = feed::chapters_from(&serde_json::from_str(&ch).unwrap_or_default());
        if c.is_empty() {
            c = feed::chapters_in(&text);
        }
        v["notes"] = json!(text);
        v["links"] = json!(links);
        v["chapters"] = feed::chapters_json(&c);
        // Fetched once and then kept in `chapters`.
        v["chapters_url"] = json!(if ch.is_empty() { curl } else { String::new() });
        v["transcript"] = json!(!turl.is_empty());
        v["link"] = json!(link);
        Ok(v)
    }

    pub fn transcript_at(&self, id: i64) -> Res<(String, String)> {
        self.db.query_row("SELECT transcript_url, transcript_type FROM episodes WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    pub fn set_chapters(&self, id: i64, c: &[feed::Chapter]) {
        let _ = self.db.execute("UPDATE episodes SET chapters = ?2 WHERE id = ?1", params![id, feed::chapters_json(c).to_string()]);
    }

    /// Where listening stands; it counts as begun and no longer as new.
    pub fn at(&self, id: i64, pos: f64, secs: f64) {
        let _ = self.db.execute(
            "UPDATE episodes SET pos = ?2, secs = CASE WHEN ?3 > 1 THEN ?3 ELSE secs END, played = ?4, new = 0, heard = 0 WHERE id = ?1",
            params![id, pos, secs as i64, now()],
        );
    }

    /// Marks as heard (or not); returns its download, which then goes.
    pub fn heard(&self, id: i64, on: bool) -> Option<PathBuf> {
        let _ = self.db.execute("UPDATE episodes SET heard = ?2, pos = 0, new = 0 WHERE id = ?1", params![id, on]);
        if on {
            self.dequeue(id);
            return self.drop_file(id);
        }
        None
    }

    pub fn drop_file(&self, id: i64) -> Option<PathBuf> {
        let f = self.ep(id).ok()?.file;
        if f.is_empty() {
            return None;
        }
        let _ = self.db.execute("UPDATE episodes SET file = '' WHERE id = ?1", [id]);
        Some(self.dir.join("files").join(f))
    }

    pub fn set_file(&self, id: i64, name: &str) {
        let _ = self.db.execute("UPDATE episodes SET file = ?2 WHERE id = ?1", params![id, name]);
    }

    /// The cover to fetch: its address and the file name it gets. None: it is there or there is none.
    pub fn cover_wanted(&self, feed: i64) -> Option<(String, String)> {
        let q = "SELECT image, cover FROM feeds WHERE id = ?1";
        let (image, cover): (String, String) = self.db.query_row(q, [feed], |r| Ok((r.get(0)?, r.get(1)?))).ok()?;
        let h = image.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
        let name = format!("{feed}-{h:016x}.jpg");
        (!image.is_empty() && cover != name).then_some((image, name))
    }

    pub fn set_cover(&self, feed: i64, name: &str) {
        let _ = self.db.execute("UPDATE feeds SET cover = ?2 WHERE id = ?1", params![feed, name]);
    }

    /// Puts an episode at the end of the queue, or first.
    pub fn enqueue(&self, id: i64, first: bool) {
        self.dequeue(id);
        let n = if first { "(SELECT coalesce(min(n), 0) - 1 FROM queue)" } else { "(SELECT coalesce(max(n), 0) + 1 FROM queue)" };
        let _ = self.db.execute(&format!("INSERT INTO queue(n, episode) VALUES({n}, ?1)"), [id]);
    }

    pub fn dequeue(&self, id: i64) {
        let _ = self.db.execute("DELETE FROM queue WHERE episode = ?1", [id]);
    }

    pub fn next_up(&self) -> Option<i64> {
        self.db.query_row("SELECT episode FROM queue ORDER BY n LIMIT 1", [], |r| r.get(0)).ok()
    }

    /// New episodes nobody was told about yet; they count as told after this.
    pub fn untold(&self) -> Res<Vec<Value>> {
        let v = self.list("WHERE e.told = 0 AND e.new = 1 AND f.sub = 1 ORDER BY e.ts", [])?;
        self.db.execute("UPDATE episodes SET told = 1 WHERE told = 0", [])?;
        Ok(v)
    }

    /// Forgets podcasts that were only looked at.
    pub fn sweep(&self) -> Res<()> {
        self.db.execute(
            "DELETE FROM feeds WHERE sub = 0 AND NOT EXISTS (SELECT 1 FROM episodes e WHERE e.feed = feeds.id AND
             ((e.played > 0 AND e.heard = 0) OR e.file != '' OR e.id IN (SELECT episode FROM queue)))",
            [],
        )?;
        let mut q = self.db.prepare("SELECT cover FROM feeds WHERE cover != '' UNION SELECT file FROM episodes WHERE file != ''")?;
        let keep: std::collections::HashSet<String> = q.query_map([], |r| r.get(0))?.collect::<Res<_>>()?;
        for d in ["covers", "files"] {
            for e in std::fs::read_dir(self.dir.join(d)).into_iter().flatten().flatten() {
                // A young file may belong to a check that runs right now.
                let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 3600));
                if old && !keep.contains(&*e.file_name().to_string_lossy()) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }

    /// What luneod shows of the podcasts (docs/apps.md): each by name, the episode to go on with, what plays.
    pub fn publish(&self, playing: Option<Value>) {
        let feeds = self.feeds().unwrap_or_default();
        let p = self.dir.join("publish.json");
        let old = std::fs::read_to_string(&p).unwrap_or_default();
        // A check beside the running service leaves its part alone.
        let playing = playing.unwrap_or_else(|| serde_json::from_str::<Value>(&old).map(|o| o["playing"].clone()).unwrap_or_default());
        let mut entries = Vec::new();
        if let Some(e) = self.started(1).unwrap_or_default().pop() {
            let (title, podcast) = (e["title"].as_str().unwrap_or(""), e["podcast"].as_str().unwrap_or(""));
            let left = ((e["secs"].as_f64().unwrap_or(0.0) - e["pos"].as_f64().unwrap_or(0.0)) / 60.0) as i64;
            let detail = if left > 0 { format!("{title} · {podcast} · {left} min left") } else { format!("{title} · {podcast}") };
            entries.push(json!({ "key": "resume", "title": "Continue listening", "detail": detail, "words": format!("weiterhören podcast play {podcast} {title}"),
                                 "glyph": "play", "action": "play", "idle": true }));
        }
        entries.extend(feeds.iter().map(|f| {
            let detail = match f["new"].as_i64().unwrap_or(0) {
                0 => "Podcast".to_string(),
                1 => "Podcast · 1 new episode".into(),
                n => format!("Podcast · {n} new episodes"),
            };
            json!({ "key": f["id"].to_string(), "title": f["title"], "detail": detail, "words": "podcast", "action": "open", "params": { "feed": f["id"] } })
        }));
        let v = json!({ "entries": entries, "playing": playing, "timer": !feeds.is_empty() }).to_string();
        if old == v {
            return;
        }
        let tmp = self.dir.join(format!("publish.json.{}", std::process::id()));
        if std::fs::write(&tmp, v).and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
            eprintln!("luneo-pod: can't write {}", p.display());
        }
        // Its name before the apps had one interface.
        let _ = std::fs::remove_file(self.dir.join("index.json"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::Episode;

    fn ep(n: i64, ts: i64) -> Episode {
        Episode { guid: format!("g{n}"), title: format!("E{n}"), url: format!("https://x.example/{n}.mp3"), ts, secs: 100, ..Default::default() }
    }

    fn store(t: &str) -> Store {
        let d = std::env::temp_dir().join(format!("luneo-pod-{t}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Store::open(&d).unwrap()
    }

    #[test]
    fn new_only_after_the_first_look() {
        let mut s = store("new");
        let id = s.feed_id("https://x.example/f").unwrap();
        let t = now();
        let mut f = Feed { title: "F".into(), episodes: vec![ep(1, t - 9000), ep(2, t - 5000)], ..Default::default() };
        assert_eq!(s.update(id, &f, "", "", false).unwrap(), 0);
        s.subscribe(id, true).unwrap();
        assert_eq!(s.fresh().unwrap().len(), 1);
        assert!(s.untold().unwrap().is_empty());
        f.episodes.push(ep(3, t - 100));
        assert_eq!(s.update(id, &f, "", "", false).unwrap(), 1);
        // An old episode under another id isn't news.
        f.episodes.push(ep(4, t - 40 * 86400));
        assert_eq!(s.update(id, &f, "", "", false).unwrap(), 0);
        let v = s.untold().unwrap();
        assert_eq!((v.len(), v[0]["title"].as_str()), (1, Some("E3")));
        assert!(s.untold().unwrap().is_empty());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }

    #[test]
    fn positions_queue_and_sweep() {
        let mut s = store("pos");
        let id = s.feed_id("https://x.example/f").unwrap();
        let t = now();
        s.update(id, &Feed { title: "F".into(), episodes: vec![ep(1, t - 9), ep(2, t - 5), ep(3, t)], ..Default::default() }, "", "", true).unwrap();
        let ids: Vec<i64> = s.of_feed(id, 0, 9).unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect();
        s.at(ids[0], 42.0, 90.0);
        assert_eq!(s.ep(ids[0]).unwrap().pos, 42.0);
        assert_eq!(s.started(9).unwrap().len(), 1);
        s.enqueue(ids[1], false);
        s.enqueue(ids[2], true);
        assert_eq!(s.next_up(), Some(ids[2]));
        s.set_file(ids[2], "3.mp3");
        std::fs::write(s.dir.join("files/3.mp3"), "x").unwrap();
        std::fs::write(s.dir.join("files/young"), "x").unwrap();
        let hours = std::time::SystemTime::now() - std::time::Duration::from_secs(9000);
        for f in ["files/stray", "files/3.mp3"] {
            std::fs::File::create(s.dir.join(f)).unwrap().set_modified(hours).unwrap();
        }
        // Not subscribed, but begun: it stays.
        s.sweep().unwrap();
        assert!(s.dir.join("files/3.mp3").exists() && s.dir.join("files/young").exists() && !s.dir.join("files/stray").exists());
        assert_eq!(s.heard(ids[2], true), Some(s.dir.join("files/3.mp3")));
        assert_eq!(s.next_up(), Some(ids[1]));
        s.heard(ids[1], true);
        s.heard(ids[0], true);
        s.sweep().unwrap();
        assert!(s.feed(id).is_err());
        std::fs::remove_dir_all(&s.dir).unwrap();
    }
}
