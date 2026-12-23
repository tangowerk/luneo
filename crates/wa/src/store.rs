//! luneo's own copy of the chats and messages (whatsapp-rust keeps only the session).
//! One SQLite file next to the session store, 0600 like everything in the directory.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde::Serialize;

use crate::body::{Body, Quote, preview};

pub struct Store {
    db: Connection,
    /// The account's own addresses, once connected.
    pub own: std::cell::RefCell<Vec<String>>,
}

/// A chat for the list.
#[derive(Serialize, Debug, Clone)]
pub struct Chat {
    pub id: String,
    pub name: String,
    pub group: bool,
    /// The account's own chat ("Message yourself").
    #[serde(rename = "self")]
    pub own: bool,
    pub last_ts: i64,
    pub preview: String,
    pub preview_mine: bool,
    pub unread: u32,
    pub muted: bool,
    pub pinned: bool,
    pub archived: bool,
}

/// A message for the chat view.
#[derive(Serialize, Debug, Clone)]
pub struct Msg {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub mine: bool,
    /// Sender's name in groups (empty for one's own and in 1:1 chats).
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub secs: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    pub media: bool,
    pub thumb: bool,
    /// Own messages: 0 pending, 1 sent, 2 delivered, 3 read, 4 played.
    pub status: u8,
    /// The reactions: each emoji once (first come first), then the count when more than one person reacted.
    pub reaction: String,
    /// The user's own reaction (empty: none).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub my_reaction: String,
    pub edited: bool,
    pub deleted: bool,
    /// A voice message's text (transcribed by luneod; empty until then).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub transcript: String,
    /// A voice message's loudness over its length (WhatsApp sends 64 values, 0..100).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wave: Vec<u8>,
    /// A document's size and page count, where the sender's app told them.
    #[serde(skip_serializing_if = "is_zero")]
    pub bytes: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub pages: u64,
    /// The message it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<Quoted>,
}

/// A quoted message for the chat view.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Quoted {
    pub id: String,
    pub mine: bool,
    /// The author's name in groups (empty for one's own and in 1:1 chats).
    pub sender: String,
    pub text: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A message found by its text.
#[derive(Serialize, Debug, Clone)]
pub struct Found {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub mine: bool,
    /// The sender's name in groups.
    pub sender: String,
    /// The line around the hit.
    pub text: String,
    /// Where the hit is in `text` (bytes).
    pub at: (usize, usize),
}

/// A message typed but not sent.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Draft {
    pub chat: String,
    pub text: String,
    pub ai: bool,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chats (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', is_group INT NOT NULL DEFAULT 0,
  last_ts INT NOT NULL DEFAULT 0, unread INT NOT NULL DEFAULT 0, muted_until INT NOT NULL DEFAULT 0,
  pinned INT NOT NULL DEFAULT 0, archived INT NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS msgs (chat TEXT NOT NULL, id TEXT NOT NULL, ts INT NOT NULL, from_me INT NOT NULL, sender TEXT NOT NULL,
  kind TEXT NOT NULL, text TEXT NOT NULL, secs INT NOT NULL DEFAULT 0, w INT, h INT, media INT NOT NULL DEFAULT 0,
  thumb BLOB, raw BLOB, status INT NOT NULL DEFAULT 0, reaction TEXT NOT NULL DEFAULT '', edited INT NOT NULL DEFAULT 0,
  deleted INT NOT NULL DEFAULT 0, PRIMARY KEY (chat, id));
DROP INDEX IF EXISTS msgs_ts;
CREATE INDEX IF NOT EXISTS msgs_ts_id ON msgs (chat, ts, id);
CREATE TABLE IF NOT EXISTS names (jid TEXT PRIMARY KEY, name TEXT NOT NULL, prio INT NOT NULL);
CREATE TABLE IF NOT EXISTS alias (jid TEXT PRIMARY KEY, canon TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS reacts (chat TEXT NOT NULL, id TEXT NOT NULL, who TEXT NOT NULL, emoji TEXT NOT NULL,
  seq INTEGER NOT NULL, PRIMARY KEY (chat, id, who));
CREATE TABLE IF NOT EXISTS drafts (chat TEXT PRIMARY KEY, text TEXT NOT NULL, ai INT NOT NULL DEFAULT 0);
";

/// The user part of a JID as a phone number when it is one ("491701234567@s.whatsapp.net" → "+49 170 1234567").
fn number(jid: &str) -> String {
    let user = jid.split(['@', ':']).next().unwrap_or("");
    if jid.ends_with("@s.whatsapp.net") && user.chars().all(|c| c.is_ascii_digit()) {
        format!("+{user}")
    } else {
        String::new()
    }
}

const MEMBER: &str = "Member ";

/// A short neutral label for a group sender known only by a LID (no name, no number): stable per person,
/// so two unknown members stay apart, and never the LID itself.
/// The reactions' summary: each emoji once in order, then the count when more than one person reacted.
fn summary(all: &[String]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for e in all {
        if !seen.contains(&e.as_str()) {
            seen.push(e);
        }
    }
    let s = seen.concat();
    if all.len() > 1 { format!("{s} {}", all.len()) } else { s }
}

fn member_label(jid: &str) -> String {
    let h = jid.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    format!("{MEMBER}{}{}", A[(h % 32) as usize] as char, A[((h >> 5) % 32) as usize] as char)
}

/// The line of `text` that contains `q` (any case), shortened in front of a late hit, and where the hit is.
fn excerpt(text: &str, q: &str) -> Option<(String, (usize, usize))> {
    let q: Vec<char> = q.chars().flat_map(char::to_lowercase).collect();
    for line in text.lines() {
        // Lower case can have another length: every lowered char remembers the byte it came from.
        let low: Vec<(char, usize, usize)> =
            line.char_indices().flat_map(|(i, c)| c.to_lowercase().map(move |l| (l, i, i + c.len_utf8()))).collect();
        let Some(k) = low.windows(q.len()).position(|w| w.iter().zip(&q).all(|(a, b)| a.0 == *b)) else { continue };
        let (lo, hi) = (low[k].1, low[k + q.len() - 1].2);
        let start = line[..lo].char_indices().rev().nth(24).map_or(0, |(i, _)| line[i..lo].find(' ').map_or(i, |s| i + s + 1));
        let end = line[hi..].char_indices().nth(120).map_or(line.len(), |(i, _)| hi + i);
        let lead = if start > 0 { "… " } else { "" };
        let at = (lo - start + lead.len(), hi - start + lead.len());
        return Some((format!("{lead}{}", &line[start..end]), at));
    }
    None
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        Store::open_keyed(path, None)
    }

    /// Opens the store; `key`: SQLCipher key (hex) of an encrypted store (crate::crypt).
    pub fn open_keyed(path: &Path, key: Option<&str>) -> rusqlite::Result<Store> {
        let db = Connection::open(path)?;
        if let Some(k) = key {
            db.execute_batch(&crate::crypt::key_sql(k))?;
        }
        db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        db.execute_batch(SCHEMA)?;
        // Added after the first stores existed (B-116 voice messages).
        let has_transcript = db.prepare("SELECT transcript FROM msgs LIMIT 0").is_ok();
        if !has_transcript {
            db.execute_batch("ALTER TABLE msgs ADD COLUMN transcript TEXT NOT NULL DEFAULT ''")?;
        }
        // C1: reactions per person (`reacts`), the own one kept beside the summary.
        if db.prepare("SELECT my_react FROM msgs LIMIT 0").is_err() {
            db.execute_batch("ALTER TABLE msgs ADD COLUMN my_react TEXT NOT NULL DEFAULT ''")?;
        }
        // Quotes: files keep their protobuf, so what older ones answer is read from it; older texts don't.
        if db.prepare("SELECT q_id FROM msgs LIMIT 0").is_err() {
            let tx = db.unchecked_transaction()?;
            for c in ["q_id", "q_from", "q_text"] {
                tx.execute_batch(&format!("ALTER TABLE msgs ADD COLUMN {c} TEXT NOT NULL DEFAULT ''"))?;
            }
            let mut found = Vec::new();
            {
                let mut st = tx.prepare("SELECT rowid, raw FROM msgs WHERE raw IS NOT NULL")?;
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    if let Some(q) = crate::body::quote_in(&r.get::<_, Vec<u8>>(1)?) {
                        found.push((r.get::<_, i64>(0)?, q));
                    }
                }
            }
            for (row, q) in found {
                tx.execute("UPDATE msgs SET q_id = ?2, q_from = ?3, q_text = ?4 WHERE rowid = ?1", params![row, q.id, q.from, q.text])?;
            }
            tx.commit()?;
        }
        // Texts stored without their quote: the phone sends them again, from `q_todo` back (`quotes_todo`).
        if db.prepare("SELECT q_todo FROM chats LIMIT 0").is_err() {
            db.execute_batch("ALTER TABLE chats ADD COLUMN q_todo INT NOT NULL DEFAULT 0; UPDATE chats SET q_todo = last_ts;")?;
        }
        db.set_prepared_statement_cache_capacity(48);
        Ok(Store { db, own: Default::default() })
    }

    /// Runs a statement through the statement cache; the number of changed rows (0 on errors).
    fn exec<P: Params>(&self, sql: &str, p: P) -> usize {
        self.db.prepare_cached(sql).and_then(|mut st| st.execute(p)).unwrap_or(0)
    }

    /// One row through the statement cache (None when there is none or on errors).
    fn row<T, P: Params>(&self, sql: &str, p: P, f: impl FnOnce(&Row) -> rusqlite::Result<T>) -> Option<T> {
        self.db.prepare_cached(sql).and_then(|mut st| st.query_row(p, f).optional()).ok().flatten()
    }

    /// Writes that belong together (a history chunk) in one transaction: one sync instead of one per row.
    pub fn batch<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        let tx = self.db.unchecked_transaction().ok();
        let r = f(self);
        if let Some(tx) = tx {
            let _ = tx.commit();
        }
        r
    }

    /// The chat id a JID is kept under (a LID and a phone-number JID of one person are one chat).
    pub fn canon(&self, jid: &str) -> String {
        self.row("SELECT canon FROM alias WHERE jid = ?1", [jid], |r| r.get(0)).unwrap_or_else(|| jid.to_string())
    }

    /// Records that `a` and `b` are the same person; the one that already has a chat stays the id.
    pub fn alias(&self, a: &str, b: &str) {
        if a.is_empty() || b.is_empty() || a == b {
            return;
        }
        let (a, b) = (self.canon(a), self.canon(b));
        if a == b {
            return;
        }
        let has = |j: &str| self.row("SELECT 1 FROM chats WHERE id = ?1", [j], |_| Ok(())).is_some();
        // The one with a chat stays; with both (or neither) the phone-number JID does.
        let b_wins = match (has(&a), has(&b)) {
            (false, true) => true,
            (true, false) => false,
            _ => b.ends_with("@s.whatsapp.net") && !a.ends_with("@s.whatsapp.net"),
        };
        let (keep, other) = if b_wins { (b, a) } else { (a, b) };
        self.exec("INSERT OR REPLACE INTO alias (jid, canon) VALUES (?1, ?2)", params![other, keep]);
        // Aliases of `other` follow it (canon is a single hop), or its chat would split off again.
        self.exec("UPDATE alias SET canon = ?1 WHERE canon = ?2", params![keep, other]);
        // A chat that already exists under the other id moves over.
        if has(&other) {
            self.exec("UPDATE OR IGNORE msgs SET chat = ?1 WHERE chat = ?2", params![keep, other]);
            self.exec(
                "UPDATE chats SET last_ts = max(last_ts, (SELECT last_ts FROM chats WHERE id = ?2)),
                   unread = unread + (SELECT unread FROM chats WHERE id = ?2) WHERE id = ?1",
                params![keep, other],
            );
            self.exec("DELETE FROM chats WHERE id = ?1", [&other]);
            self.exec("DELETE FROM msgs WHERE chat = ?1", [&other]);
        }
    }

    /// A name for a JID; a higher `prio` (2 address book, 1 push name) wins.
    pub fn set_name(&self, jid: &str, name: &str, prio: u8) {
        if jid.is_empty() || name.trim().is_empty() {
            return;
        }
        self.exec(
            "INSERT INTO names (jid, name, prio) VALUES (?1, ?2, ?3)
             ON CONFLICT (jid) DO UPDATE SET name = excluded.name, prio = excluded.prio WHERE excluded.prio >= names.prio",
            params![jid, name.trim(), prio],
        );
    }

    fn name_of(&self, jid: &str) -> String {
        let canon = self.canon(jid);
        for j in [jid, canon.as_str()] {
            if let Some(n) = self.row("SELECT name FROM names WHERE jid = ?1", [j], |r| r.get::<_, String>(0)) {
                return n;
            }
        }
        // Any alias of it with a name.
        let n: Option<String> = self.row(
            "SELECT n.name FROM alias a JOIN names n ON n.jid = a.jid WHERE a.canon = ?1 ORDER BY n.prio DESC LIMIT 1",
            [&canon],
            |r| r.get(0),
        );
        if let Some(n) = n {
            return n;
        }
        // A phone number of it or of any alias (a LID resolved to its number).
        let pn: Option<String> = self.row(
            "SELECT jid FROM alias WHERE canon = ?1 AND jid LIKE '%@s.whatsapp.net' LIMIT 1",
            [&canon],
            |r| r.get(0),
        );
        for j in [jid, canon.as_str()].into_iter().chain(pn.as_deref()) {
            let n = number(j);
            if !n.is_empty() {
                return n;
            }
        }
        if jid.ends_with("@lid") { member_label(jid) } else { String::new() }
    }

    /// A LID sender without a name or a phone number.
    pub fn unresolved(&self, jid: &str) -> bool {
        jid.ends_with("@lid") && self.name_of(jid).starts_with(MEMBER)
    }

    /// Group senders of `chat` known only by their LID (no name, no phone number), for resolving.
    pub fn unresolved_lids(&self, chat: &str) -> Vec<String> {
        let Ok(mut st) = self.db.prepare_cached("SELECT DISTINCT sender FROM msgs WHERE chat = ?1 AND from_me = 0 AND sender LIKE '%@lid'") else {
            return Vec::new();
        };
        let senders: Vec<String> = st.query_map([chat], |r| r.get(0)).map(|m| m.flatten().collect()).unwrap_or_default();
        senders.into_iter().filter(|j| self.unresolved(j)).collect()
    }

    /// Creates the chat if needed and updates what is given.
    pub fn chat_meta(&self, id: &str, name: Option<&str>, group: bool) {
        self.exec("INSERT OR IGNORE INTO chats (id, is_group) VALUES (?1, ?2)", params![id, group]);
        if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
            self.exec("UPDATE chats SET name = ?2 WHERE id = ?1", params![id, n.trim()]);
        }
    }

    /// The chat's last activity as WhatsApp reports it (history without messages for older chats).
    pub fn touch(&self, id: &str, ts: i64) {
        self.exec("UPDATE chats SET last_ts = max(last_ts, ?2) WHERE id = ?1", params![id, ts]);
    }

    pub fn set_unread(&self, id: &str, n: u32) {
        self.exec("UPDATE chats SET unread = ?2 WHERE id = ?1", params![id, n]);
    }

    pub fn set_flags(&self, id: &str, muted_until: Option<i64>, pinned: Option<bool>, archived: Option<bool>) {
        self.exec("INSERT OR IGNORE INTO chats (id) VALUES (?1)", [id]);
        if let Some(m) = muted_until {
            self.exec("UPDATE chats SET muted_until = ?2 WHERE id = ?1", params![id, m]);
        }
        if let Some(p) = pinned {
            self.exec("UPDATE chats SET pinned = ?2 WHERE id = ?1", params![id, p]);
        }
        if let Some(a) = archived {
            self.exec("UPDATE chats SET archived = ?2 WHERE id = ?1", params![id, a]);
        }
    }

    /// Stores a message; false if it was already there. `unread` counts it as unread in its chat.
    #[allow(clippy::too_many_arguments)]
    pub fn put(&self, chat: &str, id: &str, ts: i64, mine: bool, sender: &str, b: &Body, raw: Option<&[u8]>, status: u8, unread: bool) -> bool {
        let (w, h) = b.size.map_or((None, None), |(w, h)| (Some(w), Some(h)));
        let q = b.quote.clone().unwrap_or_default();
        let n = self.exec(
            "INSERT OR IGNORE INTO msgs (chat, id, ts, from_me, sender, kind, text, secs, w, h, media, thumb, raw, status, q_id, q_from, q_text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![chat, id, ts, mine, sender, b.kind, b.text, b.secs, w, h, b.media, b.thumb, raw, status, q.id, q.from, q.text],
        );
        if n == 0 {
            // Stored before quotes were kept and sent again by the phone.
            if !q.id.is_empty() {
                let sql = "UPDATE msgs SET q_id = ?3, q_from = ?4, q_text = ?5 WHERE chat = ?1 AND id = ?2 AND q_id = '' AND deleted = 0";
                self.exec(sql, params![chat, id, q.id, q.from, q.text]);
            }
            return false;
        }
        self.exec("INSERT OR IGNORE INTO chats (id) VALUES (?1)", [chat]);
        self.exec("UPDATE chats SET last_ts = max(last_ts, ?2) WHERE id = ?1", params![chat, ts]);
        if mine {
            // Writing from any device means the chat was read there.
            self.set_unread(chat, 0);
        } else if unread {
            self.exec("UPDATE chats SET unread = unread + 1 WHERE id = ?1", [chat]);
        }
        true
    }

    /// A voice message's transcript (from luneod).
    pub fn set_transcript(&self, chat: &str, id: &str, text: &str) -> bool {
        self.exec("UPDATE msgs SET transcript = ?3 WHERE chat = ?1 AND id = ?2", params![chat, id, text]) > 0
    }

    /// Edits, revokes and reactions: true when the target message changed.
    pub fn revoke(&self, chat: &str, id: &str) -> bool {
        self.exec("UPDATE msgs SET deleted = 1, text = '', thumb = NULL, raw = NULL, q_id = '', q_from = '', q_text = '' WHERE chat = ?1 AND id = ?2", params![chat, id]) > 0
    }

    /// Only the author edits a message: `mine`/`sender` are those of the edit itself. In a 1:1 chat the
    /// other side is the only other author; in groups the sender must be the original one (or an alias).
    pub fn edit(&self, chat: &str, id: &str, text: &str, mine: bool, sender: &str) -> bool {
        let sql = "SELECT from_me, sender FROM msgs WHERE chat = ?1 AND id = ?2";
        let Some((from_me, orig)) = self.row(sql, params![chat, id], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?))) else {
            return false;
        };
        let author = if from_me || mine {
            from_me && mine
        } else if chat.ends_with("@g.us") {
            !sender.is_empty() && (orig == sender || self.canon(&orig) == self.canon(sender))
        } else {
            true
        };
        if !author {
            eprintln!("luneo-wa: ignored an edit from someone other than the author");
            return false;
        }
        self.exec("UPDATE msgs SET text = ?3, edited = 1 WHERE chat = ?1 AND id = ?2", params![chat, id, text]) > 0
    }

    /// `who`: "" for the user, else the reacting person (canonical JID); an empty emoji removes theirs.
    pub fn react(&self, chat: &str, id: &str, who: &str, emoji: &str) -> bool {
        let sql = "SELECT reaction FROM msgs WHERE chat = ?1 AND id = ?2";
        let Some(old) = self.row(sql, params![chat, id], |r| r.get::<_, String>(0)) else {
            return false;
        };
        let none: bool = self.row("SELECT count(*) = 0 FROM reacts WHERE chat = ?1 AND id = ?2", params![chat, id], |r| r.get(0)).unwrap_or(true);
        if none && !old.is_empty() {
            // A summary from before per-person reactions: keep it as one unknown person's.
            let first = old.split(' ').next().unwrap_or("");
            self.exec("INSERT OR IGNORE INTO reacts VALUES (?1, ?2, '?', ?3, 0)", params![chat, id, first]);
        }
        if emoji.is_empty() {
            self.exec("DELETE FROM reacts WHERE chat = ?1 AND id = ?2 AND who = ?3", params![chat, id, who]);
        } else {
            let seq = "INSERT OR REPLACE INTO reacts VALUES (?1, ?2, ?3, ?4, (SELECT coalesce(max(seq), 0) + 1 FROM reacts))";
            self.exec(seq, params![chat, id, who, emoji]);
        }
        let mut all: Vec<String> = Vec::new();
        if let Ok(mut st) = self.db.prepare_cached("SELECT emoji FROM reacts WHERE chat = ?1 AND id = ?2 ORDER BY seq") {
            all = st.query_map(params![chat, id], |r| r.get(0)).map(|it| it.flatten().collect()).unwrap_or_default();
        }
        let mine = if who.is_empty() { Some(emoji) } else { None };
        let sum = summary(&all);
        let sql = "UPDATE msgs SET reaction = ?3, my_react = coalesce(?4, my_react) WHERE chat = ?1 AND id = ?2";
        self.exec(sql, params![chat, id, sum, mine]) > 0
    }

    /// Delete for me: the message is gone from this store (and its reactions).
    pub fn delete(&self, chat: &str, id: &str) -> bool {
        self.exec("DELETE FROM reacts WHERE chat = ?1 AND id = ?2", params![chat, id]);
        self.exec("DELETE FROM msgs WHERE chat = ?1 AND id = ?2", params![chat, id]) > 0
    }

    /// A forwarded copy: the message `id` of `from` as an own message `new` in `to` (media keeps its
    /// protobuf, so the copy downloads like the original). False when the source is gone.
    pub fn copy(&self, from: &str, id: &str, to: &str, new: &str, ts: i64) -> bool {
        let sql = "INSERT OR REPLACE INTO msgs (chat, id, ts, from_me, sender, kind, text, secs, w, h, media, thumb, raw, status, transcript)
            SELECT ?3, ?4, ?5, 1, '', kind, text, secs, w, h, media, thumb, raw, 1, transcript FROM msgs WHERE chat = ?1 AND id = ?2";
        if self.exec(sql, params![from, id, to, new, ts]) == 0 {
            return false;
        }
        self.exec("INSERT OR IGNORE INTO chats (id) VALUES (?1)", [to]);
        self.exec("UPDATE chats SET last_ts = max(last_ts, ?2) WHERE id = ?1", params![to, ts]);
        true
    }

    /// What WhatsApp needs to address a stored message: (from_me, sender JID ("" for own), ts).
    pub fn key(&self, chat: &str, id: &str) -> Option<(bool, String, i64)> {
        let sql = "SELECT from_me, sender, ts FROM msgs WHERE chat = ?1 AND id = ?2";
        self.row(sql, params![chat, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// Raises the status of own messages (never lowers it).
    pub fn status(&self, chat: &str, ids: &[String], status: u8) -> bool {
        let mut any = false;
        for id in ids {
            any |= self.exec("UPDATE msgs SET status = ?3 WHERE chat = ?1 AND id = ?2 AND status < ?3", params![chat, id, status]) > 0;
        }
        any
    }

    /// A chat row of CHAT_SQL: the chat's columns, then its newest message's (NULL without one).
    fn chat_row(&self, r: &Row, own: &[String]) -> rusqlite::Result<Chat> {
        let id: String = r.get(0)?;
        let name: String = r.get(1)?;
        let muted_until: i64 = r.get(5)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut c = Chat {
            name: if name.is_empty() { self.name_of(&id) } else { name },
            group: r.get(2)?,
            own: own.contains(&id),
            last_ts: r.get(3)?,
            unread: r.get(4)?,
            // -1 = muted forever.
            muted: muted_until == -1 || muted_until > now,
            pinned: r.get(6)?,
            archived: r.get(7)?,
            preview: String::new(),
            preview_mine: false,
            id,
        };
        if let Some(kind) = r.get::<_, Option<String>>(8)? {
            let (text, secs, mine, deleted, sender): (String, u32, bool, bool, String) =
                (r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?);
            let p = if deleted { "🚫 deleted".to_string() } else { preview(&kind, &text, secs) };
            c.preview = if c.group && !mine && !sender.is_empty() {
                let who = self.name_of(&sender);
                // First names only; a neutral label ("Member Y6") stays whole, or unknown members look alike.
                let first = if who.starts_with(MEMBER) { who.clone() } else { who.split_whitespace().next().unwrap_or("").to_string() };
                if first.is_empty() { p } else { format!("{first}: {p}") }
            } else {
                p
            };
            c.preview_mine = mine;
        }
        Ok(c)
    }

    /// Chats with their newest message in one query (the correlated subquery walks the (chat, ts, id) index).
    const CHAT_SQL: &str = "SELECT c.id, c.name, c.is_group, c.last_ts, c.unread, c.muted_until, c.pinned, c.archived,
          m.kind, m.text, m.secs, m.from_me, m.deleted, m.sender FROM chats c
        LEFT JOIN msgs m ON m.rowid = (SELECT rowid FROM msgs WHERE chat = c.id ORDER BY ts DESC, id DESC LIMIT 1)";

    /// Chats with messages, pinned first, then newest; `own` are the account's own JIDs.
    pub fn chats(&self, limit: u32, own: &[String]) -> Vec<Chat> {
        let sql = format!(
            "{} WHERE c.id NOT LIKE '%@broadcast' AND c.id NOT LIKE '%@newsletter' ORDER BY c.pinned DESC, c.last_ts DESC LIMIT ?1",
            Self::CHAT_SQL
        );
        let Ok(mut st) = self.db.prepare_cached(&sql) else { return Vec::new() };
        st.query_map([limit], |r| self.chat_row(r, own)).map(|it| it.flatten().collect()).unwrap_or_default()
    }

    pub fn chat(&self, id: &str, own: &[String]) -> Option<Chat> {
        self.row(&format!("{} WHERE c.id = ?1", Self::CHAT_SQL), [id], |r| self.chat_row(r, own))
    }

    fn msg_row(&self, r: &Row) -> rusqlite::Result<Msg> {
        let w: Option<u32> = r.get(8)?;
        let h: Option<u32> = r.get(9)?;
        let sender: String = r.get(4)?;
        let mine: bool = r.get(3)?;
        let raw: Option<Vec<u8>> = r.get(18)?;
        let (wave, bytes, pages) = raw.map(|b| crate::body::facts(&b)).unwrap_or_default();
        let chat: String = r.get(0)?;
        Ok(Msg {
            id: r.get(1)?,
            ts: r.get(2)?,
            mine,
            sender: if mine || sender.is_empty() { String::new() } else { self.name_of(&sender) },
            kind: r.get(5)?,
            text: r.get(6)?,
            secs: r.get(7)?,
            size: w.zip(h),
            media: r.get(10)?,
            thumb: r.get::<_, Option<Vec<u8>>>(11)?.is_some(),
            status: r.get(12)?,
            reaction: r.get(13)?,
            edited: r.get(14)?,
            deleted: r.get(15)?,
            transcript: r.get(16)?,
            my_reaction: r.get(17)?,
            wave,
            bytes,
            pages,
            quote: self.quoted(&chat, r.get(19)?, r.get(20)?, r.get(21)?),
            chat,
        })
    }

    fn quoted(&self, chat: &str, id: String, from: String, text: String) -> Option<Quoted> {
        if id.is_empty() {
            return None;
        }
        let group = chat.ends_with("@g.us");
        let who = self.canon(&from);
        let mine = match self.key(chat, &id) {
            Some((mine, _, _)) => mine,
            None => self.own.borrow().iter().any(|o| *o == from || self.canon(o) == who),
        };
        let sender = if mine || !group || from.is_empty() { String::new() } else { self.name_of(&from) };
        Some(Quoted { id, mine, sender, text })
    }

    /// The quote an answer to the stored message `id` carries.
    pub fn quote(&self, chat: &str, id: &str) -> Option<Quote> {
        let m = self.message(chat, id).filter(|m| !m.deleted)?;
        let (_, sender, _) = self.key(chat, id)?;
        // One's own under the kind of address (LID or number) the chat's others have.
        let from = if m.mine {
            let sql = "SELECT count(*) > 0 FROM msgs WHERE chat = ?1 AND sender LIKE '%@lid'";
            let lid = chat.ends_with("@lid") || self.row(sql, [chat], |r| r.get(0)).unwrap_or(false);
            let own = self.own.borrow();
            own.iter().find(|o| o.ends_with("@lid") == lid).or(own.first()).cloned().unwrap_or_default()
        } else if sender.is_empty() {
            chat.to_string()
        } else {
            sender
        };
        Some(Quote { id: id.into(), from, text: crate::body::quote_text(&m.kind, &m.text, m.secs) })
    }

    const MSG_COLS: &str =
        "chat, id, ts, from_me, sender, kind, text, secs, w, h, media, thumb, status, reaction, edited, deleted, transcript, my_react,
         CASE WHEN kind IN ('voice', 'document') THEN raw END, q_id, q_from, q_text";

    /// The newest `limit` messages older than the cursor, oldest first. The cursor is the oldest shown
    /// message: `before` its ts (0 = from the newest) and `before_id` its id. Without an id only the second
    /// counts (older clients); with it, messages sharing that second come on the next page too.
    pub fn messages(&self, chat: &str, limit: u32, before: i64, before_id: Option<&str>) -> Vec<Msg> {
        let (before, before_id) = if before <= 0 { (i64::MAX, None) } else { (before, before_id) };
        let sql = format!(
            "SELECT {} FROM msgs WHERE chat = ?1 AND (ts < ?2 OR (ts = ?2 AND ?3 IS NOT NULL AND id < ?3))
             ORDER BY ts DESC, id DESC LIMIT ?4",
            Self::MSG_COLS
        );
        let Ok(mut st) = self.db.prepare_cached(&sql) else { return Vec::new() };
        let mut v: Vec<Msg> =
            st.query_map(params![chat, before, before_id, limit], |r| self.msg_row(r)).map(|it| it.flatten().collect()).unwrap_or_default();
        // Groups: names of senders resolved in msg_row; the 1:1 sender is the chat itself.
        v.reverse();
        v
    }

    /// From a few messages before `id` up to the newest, oldest first (at most `limit`, the newest of them then).
    pub fn around(&self, chat: &str, id: &str, limit: u32) -> Vec<Msg> {
        const BEFORE: i64 = 30;
        let n: Option<i64> = self.row(
            "SELECT count(*) FROM msgs m, (SELECT ts, id FROM msgs WHERE chat = ?1 AND id = ?2) x
             WHERE m.chat = ?1 AND (m.ts > x.ts OR (m.ts = x.ts AND m.id >= x.id))",
            params![chat, id],
            |r| r.get(0),
        );
        match n {
            Some(n) if n > 0 => self.messages(chat, (n + BEFORE).min(limit as i64) as u32, 0, None),
            _ => Vec::new(),
        }
    }

    /// Messages whose text, caption or transcript contains `q` (any case, umlauts too), newest first.
    pub fn search(&self, q: &str, limit: usize) -> Vec<Found> {
        let q = q.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let Ok(mut st) = self.db.prepare_cached(
            "SELECT chat, id, ts, from_me, sender, text, transcript FROM msgs
             WHERE deleted = 0 AND (text <> '' OR transcript <> '') AND chat NOT LIKE '%@broadcast' AND chat NOT LIKE '%@newsletter'
             ORDER BY ts DESC",
        ) else {
            return Vec::new();
        };
        let Ok(mut rows) = st.query([]) else { return Vec::new() };
        let mut out = Vec::new();
        while let Ok(Some(r)) = rows.next() {
            let get = |i: usize| r.get_ref(i).ok().and_then(|v| v.as_str().ok()).unwrap_or("");
            let Some((text, at)) = [get(5), get(6)].into_iter().find_map(|t| excerpt(t, q)) else { continue };
            let mine = r.get(3).unwrap_or(false);
            let sender = get(4);
            out.push(Found {
                chat: get(0).to_string(),
                id: get(1).to_string(),
                ts: r.get(2).unwrap_or(0),
                mine,
                sender: if mine || !get(0).ends_with("@g.us") { String::new() } else { self.name_of(sender) },
                text,
                at,
            });
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Keeps what is typed in a chat (empty: nothing).
    pub fn set_draft(&self, chat: &str, text: &str, ai: bool) {
        if text.is_empty() {
            self.exec("DELETE FROM drafts WHERE chat = ?1", [chat]);
        } else {
            self.exec("INSERT OR REPLACE INTO drafts (chat, text, ai) VALUES (?1, ?2, ?3)", params![chat, text, ai]);
        }
    }

    pub fn draft(&self, chat: &str) -> Option<Draft> {
        self.row("SELECT chat, text, ai FROM drafts WHERE chat = ?1", [chat], |r| Ok(Draft { chat: r.get(0)?, text: r.get(1)?, ai: r.get(2)? }))
    }

    pub fn drafts(&self) -> Vec<Draft> {
        let Ok(mut st) = self.db.prepare_cached("SELECT chat, text, ai FROM drafts") else { return Vec::new() };
        st.query_map([], |r| Ok(Draft { chat: r.get(0)?, text: r.get(1)?, ai: r.get(2)? })).map(|it| it.flatten().collect()).unwrap_or_default()
    }

    pub fn message(&self, chat: &str, id: &str) -> Option<Msg> {
        self.row(&format!("SELECT {} FROM msgs WHERE chat = ?1 AND id = ?2", Self::MSG_COLS), params![chat, id], |r| self.msg_row(r))
    }

    /// The stored protobuf of a media message and its inline thumbnail.
    pub fn raw(&self, chat: &str, id: &str) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        self.row("SELECT raw, thumb FROM msgs WHERE chat = ?1 AND id = ?2", params![chat, id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap_or((None, None))
    }

    /// The chat's oldest stored message: (id, from_me, ts), the anchor for asking the phone for older ones.
    pub fn oldest(&self, chat: &str) -> Option<(String, bool, i64)> {
        self.row("SELECT id, from_me, ts FROM msgs WHERE chat = ?1 ORDER BY ts ASC, id ASC LIMIT 1", params![chat], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
    }

    /// Where to ask the phone for messages again whose quotes may be missing: the message after them
    /// (id, from_me, ts). None: nothing to do.
    pub fn quotes_todo(&self, chat: &str) -> Option<(String, bool, i64)> {
        let todo: i64 = self.row("SELECT q_todo FROM chats WHERE id = ?1", [chat], |r| r.get(0)).filter(|t| *t > 0)?;
        let row = |r: &Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        self.row("SELECT id, from_me, ts FROM msgs WHERE chat = ?1 AND ts > ?2 ORDER BY ts, id LIMIT 1", params![chat, todo], row)
            .or_else(|| self.row("SELECT id, from_me, ts FROM msgs WHERE chat = ?1 ORDER BY ts DESC, id DESC LIMIT 1", [chat], row))
            // Before the oldest one there is nothing of ours.
            .filter(|a: &(String, bool, i64)| self.oldest(chat).is_some_and(|o| o.0 != a.0))
    }

    /// How many of a chat's messages quote another one.
    pub fn quotes(&self, chat: &str) -> u32 {
        self.row("SELECT count(*) FROM msgs WHERE chat = ?1 AND q_id != ''", [chat], |r| r.get(0)).unwrap_or(0)
    }

    /// The phone sent messages back to `from` again (None: it has no more).
    pub fn quotes_checked(&self, chat: &str, from: Option<i64>) {
        let oldest = self.oldest(chat).map_or(0, |o| o.2);
        // Nothing older than before: no progress, no more questions.
        let todo = from.map_or(0, |t| if t <= oldest { 0 } else { t - 1 });
        self.exec("UPDATE chats SET q_todo = CASE WHEN ?2 < q_todo THEN ?2 ELSE 0 END WHERE id = ?1", params![chat, todo]);
    }

    /// Incoming messages of a chat newer than the last own one, for read receipts: (id, sender).
    pub fn unread_incoming(&self, chat: &str, limit: u32) -> Vec<(String, String)> {
        let Ok(mut st) = self.db.prepare_cached(
            "SELECT id, sender FROM msgs WHERE chat = ?1 AND from_me = 0
               AND ts >= coalesce((SELECT max(ts) FROM msgs WHERE chat = ?1 AND from_me = 1), 0)
             ORDER BY ts DESC LIMIT ?2",
        ) else {
            return Vec::new();
        };
        st.query_map(params![chat, limit], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.flatten().collect()).unwrap_or_default()
    }

    /// Counts for status lines.
    pub fn counts(&self) -> (u32, u32, i64) {
        self.row("SELECT (SELECT count(*) FROM chats WHERE id NOT LIKE '%@broadcast' AND id NOT LIKE '%@newsletter'), (SELECT count(*) FROM msgs), (SELECT coalesce(min(ts), 0) FROM msgs)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap_or((0, 0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Body;

    fn text(t: &str) -> Body {
        Body { kind: "text", text: t.into(), ..Default::default() }
    }

    fn mem() -> Store {
        Store::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn put_counts_unread_and_own_message_reads() {
        let s = mem();
        let c = "4900000000001@s.whatsapp.net";
        assert!(s.put(c, "a", 10, false, c, &text("hi"), None, 0, true));
        assert!(!s.put(c, "a", 10, false, c, &text("hi"), None, 0, true), "duplicate ignored");
        assert!(s.put(c, "b", 11, false, c, &text("there"), None, 0, true));
        assert_eq!(s.chat(c, &[]).unwrap().unread, 2);
        assert!(s.put(c, "c", 12, true, "", &text("answer"), None, 1, false));
        let ch = s.chat(c, &[]).unwrap();
        assert_eq!((ch.unread, ch.preview.as_str(), ch.preview_mine), (0, "answer", true));
        assert_eq!(ch.name, "+4900000000001", "no name known: the number");
    }

    #[test]
    fn quotes_name_their_author() {
        let s = mem();
        let (g, a, b, me) = ("1@g.us", "201@lid", "202@lid", "900@lid");
        *s.own.borrow_mut() = vec!["49@s.whatsapp.net".into(), me.into()];
        s.set_name(a, "Ada", 1);
        s.put(g, "1", 10, false, a, &text("one\ntwo"), None, 0, false);
        s.put(g, "2", 11, true, "", &text("mine"), None, 1, false);
        let answer = |id: &str, q: Quote| s.put(g, id, 12, false, b, &Body { quote: Some(q), ..text("ok") }, None, 0, false);
        let q = s.quote(g, "1").unwrap();
        assert_eq!((q.from.as_str(), q.text.as_str()), (a, "one\ntwo"));
        assert!(answer("3", q));
        let q = s.quote(g, "2").unwrap();
        assert_eq!(q.from, me, "the own address of the group's kind");
        answer("4", q);
        answer("5", Quote { id: "gone".into(), from: me.into(), text: "old".into() });
        let get = |id: &str| s.message(g, id).unwrap().quote;
        assert_eq!(get("3"), Some(Quoted { id: "1".into(), mine: false, sender: "Ada".into(), text: "one\ntwo".into() }));
        assert!(get("4").unwrap().mine && get("5").unwrap().mine && get("1").is_none());
        // Stored without its quote, then sent again with it.
        s.put(g, "6", 13, false, b, &text("ok"), None, 0, false);
        assert!(!answer("6", s.quote(g, "1").unwrap()) && get("6").is_some());
        s.revoke(g, "3");
        assert_eq!(get("3"), None);
        s.revoke(g, "1");
        assert!(s.quote(g, "1").is_none(), "deleted messages aren't quoted");
    }

    #[test]
    fn missing_quotes_are_asked_for_page_by_page() {
        let s = mem();
        let c = "4900000000001@s.whatsapp.net";
        for i in 1..=9 {
            s.put(c, &format!("m{i}"), i * 10, false, c, &text("x"), None, 0, false);
        }
        assert_eq!(s.quotes_todo(c), None, "a new store has them all");
        s.exec("UPDATE chats SET q_todo = 80 WHERE id = ?1", [c]);
        assert_eq!(s.quotes_todo(c).unwrap().0, "m9");
        s.quotes_checked(c, Some(50));
        assert_eq!(s.quotes_todo(c).unwrap().0, "m5");
        s.quotes_checked(c, Some(10));
        assert_eq!(s.quotes_todo(c), None);
        s.exec("UPDATE chats SET q_todo = 95 WHERE id = ?1", [c]);
        assert_eq!(s.quotes_todo(c).unwrap().0, "m9", "none after them: the newest");
        s.quotes_checked(c, None);
        assert_eq!(s.quotes_todo(c), None);
        s.put("one", "x", 5, false, c, &text("x"), None, 0, false);
        s.exec("UPDATE chats SET q_todo = 5 WHERE id = 'one'", []);
        assert_eq!(s.quotes_todo("one"), None, "a single message: nothing before it");
    }

    #[test]
    fn an_older_store_learns_the_quotes_of_its_files() {
        use wacore::proto_helpers::{MessageBuilderExt, MessageExt, build_quote_context};
        use waproto::{protobuf::Message as _, whatsapp as wa};
        let dir = std::env::temp_dir().join(format!("luneo-wa-quotes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.db");
        let c = "4900000000001@s.whatsapp.net";
        let mut m = wa::Message::default();
        m.audio_message = waproto::protobuf::MessageField::some(Default::default());
        assert!(m.set_context_info(build_quote_context("Q", c, &wa::Message::text("asked"))));
        {
            let s = Store::open(&p).unwrap();
            s.put(c, "v", 1, false, c, &Body { kind: "voice", media: true, ..Default::default() }, Some(&m.encode_to_vec()), 0, false);
            s.put(c, "t", 2, false, c, &text("plain"), None, 0, false);
            s.db.execute_batch("ALTER TABLE msgs DROP COLUMN q_id; ALTER TABLE msgs DROP COLUMN q_from; ALTER TABLE msgs DROP COLUMN q_text").unwrap();
        }
        let s = Store::open(&p).unwrap();
        assert_eq!(s.message(c, "v").unwrap().quote.unwrap().text, "asked");
        assert!(s.message(c, "t").unwrap().quote.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alias_merges_lid_chat_into_phone_chat() {
        let s = mem();
        let pn = "4900000000002@s.whatsapp.net";
        let lid = "123456789@lid";
        s.put(pn, "a", 10, false, pn, &text("old"), None, 0, false);
        s.put(lid, "b", 20, false, lid, &text("new"), None, 0, true);
        s.alias(lid, pn);
        assert_eq!(s.canon(lid), pn);
        let msgs = s.messages(pn, 10, 0, None);
        assert_eq!(msgs.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(s.chats(10, &[]).len(), 1);
        s.set_name(lid, "Test Person", 1);
        assert_eq!(s.chat(pn, &[]).unwrap().name, "Test Person", "name of an alias");
    }

    #[test]
    fn lid_only_senders_get_a_neutral_label() {
        let s = mem();
        let g = "120363000000000009@g.us";
        let lid = "98765432109876@lid";
        s.put(g, "a", 10, false, lid, &text("hi"), None, 0, true);
        let m = s.message(g, "a").unwrap();
        assert!(m.sender.starts_with("Member ") && !m.sender.contains("98765"), "{}", m.sender);
        assert_eq!(s.unresolved_lids(g), vec![lid.to_string()]);
        // Resolved to a phone number: the number shows.
        s.alias(lid, "4900000000077@s.whatsapp.net");
        assert_eq!(s.message(g, "a").unwrap().sender, "+4900000000077");
        assert!(s.unresolved_lids(g).is_empty());
        // A push name wins over the number.
        s.set_name(lid, "Kim", 1);
        assert_eq!(s.message(g, "a").unwrap().sender, "Kim");
    }

    #[test]
    fn names_prefer_address_book() {
        let s = mem();
        let j = "4900000000003@s.whatsapp.net";
        s.set_name(j, "Address Book", 2);
        s.set_name(j, "push", 1);
        assert_eq!(s.name_of(j), "Address Book");
    }

    #[test]
    fn edits_revokes_reactions_and_status() {
        let s = mem();
        let c = "120363000000000000@g.us";
        s.chat_meta(c, Some("Group"), true);
        s.put(c, "a", 10, false, "4900000000004@s.whatsapp.net", &text("first"), None, 0, false);
        s.put(c, "m", 11, true, "", &text("mine"), None, 1, false);
        let author = "4900000000004@s.whatsapp.net";
        assert!(!s.edit(c, "a", "forged", false, "4900000000009@s.whatsapp.net"), "only the author edits");
        assert!(!s.edit(c, "a", "forged", true, ""), "not my message");
        assert!(!s.edit(c, "m", "forged", false, author), "nor mine for others");
        assert!(s.edit(c, "a", "first!", false, author));
        assert!(s.react(c, "a", author, "👍"));
        assert!(s.status(c, &["m".into()], 3));
        assert!(!s.status(c, &["m".into()], 2), "status never goes down");
        let a = s.message(c, "a").unwrap();
        assert_eq!((a.text.as_str(), a.edited, a.reaction.as_str()), ("first!", true, "👍"));
        assert!(s.revoke(c, "a"));
        assert!(s.message(c, "a").unwrap().deleted);
        assert_eq!(s.message(c, "m").unwrap().status, 3);
        let ch = s.chat(c, &[]).unwrap();
        assert_eq!((ch.name.as_str(), ch.group), ("Group", true));
    }

    #[test]
    fn reactions_per_person_and_delete_for_me() {
        let s = mem();
        let c = "120363000000000000@g.us";
        s.put(c, "a", 10, false, "4900000000004@s.whatsapp.net", &text("hi"), None, 0, false);
        assert!(s.react(c, "a", "4900000000004@s.whatsapp.net", "👍"));
        assert!(s.react(c, "a", "", "❤️"));
        assert!(s.react(c, "a", "4900000000005@s.whatsapp.net", "👍"));
        let m = s.message(c, "a").unwrap();
        assert_eq!((m.reaction.as_str(), m.my_reaction.as_str()), ("👍❤️ 3", "❤️"));
        assert!(s.react(c, "a", "", ""));
        let m = s.message(c, "a").unwrap();
        assert_eq!((m.reaction.as_str(), m.my_reaction.as_str()), ("👍 2", ""));
        assert_eq!(s.key(c, "a"), Some((false, "4900000000004@s.whatsapp.net".into(), 10)));
        assert!(s.delete(c, "a"));
        assert!(s.message(c, "a").is_none() && s.key(c, "a").is_none());
        assert!(!s.react(c, "a", "", "👍"), "no message, no reaction");
        s.put(c, "b", 11, false, "4900000000004@s.whatsapp.net", &text("pass it on"), None, 0, false);
        assert!(s.copy(c, "b", "4900000000006@s.whatsapp.net", "fw1", 20));
        let f = s.message("4900000000006@s.whatsapp.net", "fw1").unwrap();
        assert_eq!((f.text.as_str(), f.mine, f.status), ("pass it on", true, 1));
        assert!(!s.copy(c, "gone", "x", "fw2", 20));
    }

    #[test]
    fn old_summary_survives_the_first_new_reaction() {
        let s = mem();
        let c = "4900000000004@s.whatsapp.net";
        s.put(c, "a", 10, false, c, &text("hi"), None, 0, false);
        s.exec("UPDATE msgs SET reaction = '😂' WHERE id = 'a'", []);
        assert!(s.react(c, "a", "", "👍"));
        assert_eq!(s.message(c, "a").unwrap().reaction, "😂👍 2");
    }

    #[test]
    fn edit_by_alias_of_the_author() {
        let s = mem();
        let c = "120363000000000001@g.us";
        let pn = "4900000000006@s.whatsapp.net";
        s.put(c, "a", 10, false, pn, &text("x"), None, 0, false);
        s.alias("777@lid", pn);
        assert!(s.edit(c, "a", "y", false, "777@lid"));
        // 1:1: the other side is the only other author.
        s.put(pn, "b", 10, false, pn, &text("x"), None, 0, false);
        assert!(s.edit(pn, "b", "y", false, "777@lid"));
    }

    #[test]
    fn alias_chains_follow_a_merge() {
        let s = mem();
        let (pn, lid, lid2) = ("4900000000007@s.whatsapp.net", "111@lid", "222@lid");
        s.put(lid, "a", 10, false, lid, &text("x"), None, 0, false);
        s.alias(lid2, lid);
        assert_eq!(s.canon(lid2), lid);
        // The LID chat merges into the phone-number chat: the second LID must follow.
        s.put(pn, "b", 11, false, pn, &text("y"), None, 0, false);
        s.alias(lid, pn);
        assert_eq!(s.canon(lid2), pn);
        s.put(&s.canon(lid2), "c", 12, false, lid2, &text("z"), None, 0, false);
        assert_eq!(s.chats(10, &[]).len(), 1);
    }

    #[test]
    fn paging_keeps_messages_of_one_second() {
        let s = mem();
        let c = "4900000000008@s.whatsapp.net";
        for i in 0..5 {
            s.put(c, &format!("x{i}"), 100, false, c, &text("same second"), None, 0, false);
        }
        s.put(c, "y", 101, false, c, &text("newer"), None, 0, false);
        let p1 = s.messages(c, 3, 0, None);
        assert_eq!(p1.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["x3", "x4", "y"]);
        let first = &p1[0];
        let p2 = s.messages(c, 3, first.ts, Some(&first.id));
        assert_eq!(p2.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["x0", "x1", "x2"]);
        assert!(s.messages(c, 3, first.ts, None).is_empty(), "seconds only: the old behaviour");
        let ch = s.chat(c, &[]).unwrap();
        assert_eq!(ch.preview, "newer");
    }

    #[test]
    fn search_finds_any_case_and_marks_the_hit() {
        let s = mem();
        let c = "4900000000001@s.whatsapp.net";
        s.put(c, "a", 1, false, c, &text("Der Zug fährt um HALB\nund ÜBERMORGEN auch"), None, 0, false);
        s.put(c, "b", 2, true, "", &text("nichts"), None, 0, false);
        s.put(c, "v", 3, false, c, &Body { kind: "voice", secs: 3, ..Default::default() }, None, 0, false);
        s.set_transcript(c, "v", "bis übermorgen dann");
        let f = s.search("übermorgen", 10);
        assert_eq!(f.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["v", "a"]);
        assert_eq!(&f[1].text[f[1].at.0..f[1].at.1], "ÜBERMORGEN");
        assert_eq!(s.search("  ", 10).len(), 0);
        assert_eq!(s.search("e", 1).len(), 1);
        let long = format!("{} Treffer hier", "wort ".repeat(40));
        let (t, at) = excerpt(&long, "treffer").unwrap();
        assert!(t.starts_with("… ") && t.len() < 80 && &t[at.0..at.1] == "Treffer", "{t}");
    }

    #[test]
    fn around_reaches_an_old_message() {
        let s = mem();
        let c = "4900000000001@s.whatsapp.net";
        for i in 0..200 {
            s.put(c, &format!("m{i:03}"), 100 + i, false, c, &text("x"), None, 0, false);
        }
        let v = s.around(c, "m050", 2000);
        assert_eq!((v.len(), v[0].id.as_str(), v.last().unwrap().id.as_str()), (180, "m020", "m199"));
        assert!(s.around(c, "nope", 2000).is_empty());
    }

    #[test]
    fn drafts_are_kept_and_removed() {
        let s = mem();
        s.set_draft("a", "halb fertig", false);
        s.set_draft("b", "Vorschlag", true);
        assert_eq!(s.draft("a").unwrap().text, "halb fertig");
        assert_eq!(s.drafts().len(), 2);
        s.set_draft("a", "", false);
        assert!(s.draft("a").is_none() && s.draft("b").unwrap().ai);
    }

    #[test]
    fn unread_incoming_after_last_own() {
        let s = mem();
        let c = "4900000000005@s.whatsapp.net";
        s.put(c, "1", 1, false, c, &text("x"), None, 0, true);
        s.put(c, "2", 2, true, "", &text("y"), None, 1, false);
        s.put(c, "3", 3, false, c, &text("z"), None, 0, true);
        assert_eq!(s.unread_incoming(c, 10).into_iter().map(|(i, _)| i).collect::<Vec<_>>(), ["3"]);
    }
}
