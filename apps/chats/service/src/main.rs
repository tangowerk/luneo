//! luneo-wa: the service of luneo's chats (docs/b116-whatsapp.md). A linked device over WhatsApp's unofficial
//! multi-device protocol (whatsapp-rust); luneod starts it while the app is on. The Chats window and luneod reach it
//! over its socket (serve.rs, JSON lines); what it does on the desktop is in desk.rs. Diagnostics go to stderr, never
//! message text, names or numbers. In a test guest it always shows invented chats, never the user's account.
//!
//! Usage: luneo-wa [--dir DIR] [--demo | --demo-unlinked] [--stdio]   (DIR: default $XDG_STATE_HOME/luneo/whatsapp;
//! --stdio: commands on stdin, events on stdout, without a desktop)
//! Environment: LUNEO_WA_SELF_ONLY=1 refuses to send anywhere but the account's own chat (tests).

mod body;
mod control;
mod crypt;
mod demo;
mod desk;
mod outgoing;
mod serve;
mod store;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use wacore::proto_helpers::{MessageBuilderExt, MessageExt};
use wacore::store::DevicePropsOverride;
use wacore::types::events::Event;
use wacore::types::presence::ReceiptType;
use waproto::protobuf::Message as _;
use waproto::whatsapp as wa;
use waproto::whatsapp::device_props::PlatformType;
use whatsapp_rust::prelude::*;

use body::Effect;
use store::Store;

/// This file in the store's directory: the user turned read receipts off.
const NO_RECEIPTS: &str = "no-read-receipts";

type Out = mpsc::UnboundedSender<serve::Line>;

struct Shared {
    dir: PathBuf,
    store: Mutex<Store>,
    /// The account's own JIDs (phone number and LID), for the own chat and "mine".
    own: Mutex<Vec<String>>,
    self_only: bool,
    /// `--demo`: invented chats, no network (crate::demo).
    demo: bool,
    out: Out,
    /// History chunks seen since start (for the Setup page while it loads).
    hist: Mutex<(u32, u32, u32)>,
    /// How the stores were opened (encryption at rest, crate::crypt).
    crypt: Mutex<Crypt>,
    /// Groups whose member list was asked this session (LID senders without a number).
    /// Per group the LIDs its member list was already asked for (once per sender and session).
    asked_groups: Mutex<std::collections::HashMap<String, std::collections::HashSet<String>>>,
    /// Chats whose messages the phone is asked for again (their quotes are missing): pages left, asked when.
    refill: Mutex<std::collections::HashMap<String, (u8, std::time::Instant)>>,
    /// Chats with an open `history` question.
    older: Mutex<std::collections::HashSet<String>>,
}

/// The stores' encryption, as `status` reports it.
#[derive(Default)]
struct Crypt {
    /// The Secret Service may be asked (never for the demo outside a guest).
    use_keyring: bool,
    /// ready, locked, absent, error, off (not asked).
    keyring: String,
    prep: crypt::Prep,
    /// `chats.db` is open on disk (false: in memory, the demo or after unlink).
    on_disk: bool,
    /// The demo keeps its chats in files (`LUNEO_WA_DEMO_STORE`, tests of the encryption).
    demo_store: bool,
}

impl Shared {
    fn emit(&self, v: Value) {
        let _ = self.out.send(serve::Line { to: None, text: v.to_string() });
    }

    fn own(&self) -> Vec<String> {
        self.own.lock().unwrap().clone()
    }

    fn emit_chat(&self, id: &str) {
        let own = self.own();
        if let Some(c) = self.store.lock().unwrap().chat(id, &own) {
            self.emit(json!({ "ev": "chat", "chat": c }));
        }
    }

    fn status(&self, state: &str) {
        let (chats, msgs, since) = self.store.lock().unwrap().counts();
        let (chunks, hc, hm) = *self.hist.lock().unwrap();
        // The own chat ("Message yourself") exists before it has any message.
        let own_chat = self.own().first().cloned().unwrap_or_default();
        let store = {
            let c = self.crypt.lock().unwrap();
            json!({ "encrypted": c.on_disk && c.prep.encrypted(), "on_disk": c.on_disk, "keyring": c.keyring, "locked": c.prep.locked,
                "key_lost": c.prep.key_lost, "converted": c.prep.converted, "error": c.prep.error })
        };
        self.emit(json!({ "ev": "status", "state": state, "own_chat": own_chat, "chats": chats, "messages": msgs, "since": since,
            "history": { "chunks": chunks, "chats": hc, "messages": hm }, "store": store }));
    }
}

fn jid_str(j: &Jid) -> String {
    j.to_non_ad_string()
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// WebMessageInfo.Status → own message status (0 pending, 1 sent, 2 delivered, 3 read, 4 played).
fn wmi_status(s: Option<i32>) -> u8 {
    match s.unwrap_or(0) {
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 0,
    }
}

/// Applies one message (history or live) to the store; returns the chat that changed.
#[allow(clippy::too_many_arguments)]
fn apply(st: &Store, chat: &str, id: &str, ts: i64, mine: bool, sender: &str, m: &wa::Message, status: u8, live: bool) -> Option<String> {
    match body::effect(m) {
        Effect::Show(b) => {
            let raw = b.media.then(|| m.get_base_message().encode_to_vec());
            st.put(chat, id, ts, mine, if mine { "" } else { sender }, &b, raw.as_deref(), status, live && !mine).then(|| chat.to_string())
        }
        Effect::Revoke(t) => st.revoke(chat, &t).then(|| chat.to_string()),
        Effect::Edit(t, text) => st.edit(chat, &t, &text, mine, sender).then(|| chat.to_string()),
        Effect::React(t, e) => {
            let who = if mine { String::new() } else if sender.is_empty() { chat.to_string() } else { st.canon(sender) };
            st.react(chat, &t, &who, &e).then(|| chat.to_string())
        }
        Effect::Skip => None,
    }
}

fn skip_chat(id: &str) -> bool {
    id.ends_with("@broadcast") || id.ends_with("@newsletter") || id.is_empty()
}

/// Returns the chats to ask the phone about again, with the pages left (`refill`).
fn history(sh: &Shared, hs: &wa::HistorySync) -> Vec<(String, u8)> {
    // One transaction for the whole chunk (thousands of rows otherwise sync one by one).
    let refill: Vec<String> = sh.refill.lock().unwrap().keys().cloned().collect();
    let (msgs, older, again) = {
        let st = sh.store.lock().unwrap();
        st.batch(|st| history_into(st, hs, &refill))
    };
    let mut next = Vec::new();
    for (chat, from) in again {
        let st = sh.store.lock().unwrap();
        st.quotes_checked(&chat, from);
        eprintln!("luneo-wa: messages sent again, the chat now has {} quotes", st.quotes(&chat));
        drop(st);
        let mut r = sh.refill.lock().unwrap();
        if let Some((left, _)) = r.remove(&chat)
            && left > 1
        {
            next.push((chat.clone(), left - 1));
        }
        drop(r);
        sh.emit(json!({ "ev": "changed", "chat": chat }));
    }
    for (chat, n) in older {
        // Nobody asked for older ones: the phone has none of the messages it was asked for again.
        if !sh.older.lock().unwrap().remove(&chat) && sh.refill.lock().unwrap().remove(&chat).is_some() {
            sh.store.lock().unwrap().quotes_checked(&chat, None);
            continue;
        }
        sh.emit(json!({ "ev": "older", "chat": chat, "count": n }));
    }
    let mut h = sh.hist.lock().unwrap();
    h.0 += 1;
    h.1 += hs.conversations.len() as u32;
    h.2 += msgs;
    let (chunks, hc, hm) = *h;
    drop(h);
    // Counts only (no names, numbers or text).
    eprintln!("luneo-wa: history chunk {:?}: {} chats, {} messages", hs.sync_type, hs.conversations.len(), msgs);
    sh.emit(json!({ "ev": "history", "chunks": chunks, "chats": hc, "messages": hm, "progress": hs.progress }));
    // Messages sent again change no chat in the list.
    if msgs > 0 || hs.sync_type != wa::history_sync::HistorySyncType::ON_DEMAND {
        sh.emit(json!({ "ev": "chats_changed" }));
    }
    next
}

/// Pages asked for again per opened chat (50 messages each).
const REFILL_PAGES: u8 = 4;

/// Asks the phone once more for a chat's messages that were stored without their quotes (before 2026-12-23).
fn refill(sh: &Arc<Shared>, client: &Arc<Client>, chat: &str, pages: u8) {
    let Some((id, mine, ts)) = sh.store.lock().unwrap().quotes_todo(chat) else { return };
    let Ok(jid) = chat.parse::<Jid>() else { return };
    let mut r = sh.refill.lock().unwrap();
    // One question at a time; one the phone never answered counts for two minutes.
    if r.get(chat).is_some_and(|(_, at)| at.elapsed().as_secs() < 120) {
        return;
    }
    r.insert(chat.to_string(), (pages, std::time::Instant::now()));
    drop(r);
    let (sh, client, chat) = (sh.clone(), client.clone(), chat.to_string());
    tokio::spawn(async move {
        match client.fetch_message_history(&jid, &id, mine, ts * 1000, 50).await {
            Ok(_) => eprintln!("luneo-wa: asked the phone for messages with missing quotes"),
            Err(_) => drop(sh.refill.lock().unwrap().remove(&chat)),
        }
    });
}

/// What a history chunk brought: new messages, for answers to `history` (chat, new) per chat, and for
/// answers to `refill` (chat, time of the oldest message).
type Brought = (u32, Vec<(String, u32)>, Vec<(String, Option<i64>)>);

/// Stores a history chunk; `refill`: chats that wait for messages sent again.
fn history_into(st: &Store, hs: &wa::HistorySync, refill: &[String]) -> Brought {
    let mut again = Vec::new();
    let mut msgs = 0u32;
    let mut older = Vec::new();
    // An answer to `history` (older messages of one chat): leaves unread counts and flags alone.
    let on_demand = hs.sync_type == wa::history_sync::HistorySyncType::ON_DEMAND;
    for p in &hs.pushnames {
        if let (Some(id), Some(n)) = (&p.id, &p.pushname) {
            st.set_name(id, n, 1);
        }
    }
    for m in &hs.phone_number_to_lid_mappings {
        if let (Some(pn), Some(lid)) = (&m.pn_jid, &m.lid_jid) {
            st.alias(pn, lid);
        }
    }
    for c in &hs.conversations {
        if skip_chat(&c.id) {
            continue;
        }
        for other in [&c.lid_jid, &c.pn_jid].into_iter().flatten() {
            st.alias(&c.id, other);
        }
        let chat = st.canon(&c.id);
        let group = chat.ends_with("@g.us");
        st.chat_meta(&chat, c.name.as_deref().or(c.display_name.as_deref()), group);
        let muted = c.mute_end_time.map(|t| if t == u64::MAX { -1 } else { (t / 1000) as i64 });
        if !on_demand {
            st.set_flags(&chat, muted, c.pinned.map(|p| p > 0), c.archived);
        }
        // Older chats come without messages: their timestamp still orders the list.
        if let Some(ts) = c.last_msg_timestamp.or(c.conversation_timestamp).filter(|t| *t > 0) {
            st.touch(&chat, ts as i64);
        }
        let before = msgs;
        let oldest = st.oldest(&chat).map(|o| o.2);
        for hm in &c.messages {
            let Some(w) = hm.message.as_option() else { continue };
            let Some(k) = w.key.as_option() else { continue };
            let Some(m) = w.message.as_option() else { continue };
            let mine = k.from_me.unwrap_or(false);
            let sender = k.participant.clone().or(w.participant.clone()).unwrap_or_else(|| c.id.clone());
            if let Some(pn) = &w.push_name
                && !mine
            {
                st.set_name(&sender, pn, 1);
            }
            let ts = w.message_timestamp.unwrap_or(0) as i64;
            let id = k.id.clone().unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            if apply(st, &chat, &id, ts, mine, &sender, m, wmi_status(w.status.map(|s| waproto::protobuf::Enumeration::to_i32(&s))), false).is_some() {
                msgs += 1;
            }
        }
        if on_demand {
            // Counts only: what the phone sent for the chat, how much was new, and how old (days).
            let ts: Vec<i64> = c.messages.iter().filter_map(|hm| hm.message.as_option()?.message_timestamp.map(|t| t as i64)).collect();
            let age = |t: Option<&i64>| t.map_or(-1, |t| (now_s() - t) / 86400);
            // Why messages drop out: no body (system lines like "X added Y"), or nothing to show.
            let mut why = std::collections::BTreeMap::<String, u32>::new();
            for hm in &c.messages {
                let Some(w) = hm.message.as_option() else { continue };
                let k = match w.message.as_option() {
                    None => format!("stub {:?}", w.message_stub_type),
                    Some(m) => match body::effect(m) {
                        Effect::Show(b) => format!("show {}", b.kind),
                        Effect::Skip => "skip".into(),
                        _ => "change".into(),
                    },
                };
                *why.entry(k).or_default() += 1;
            }
            eprintln!("luneo-wa: older messages by kind: {why:?}");
            let anchor = st.oldest(&chat).map(|a| (now_s() - a.2) / 86400);
            eprintln!(
                "luneo-wa: older messages: phone sent {} ({} new), ages {}..{} days, oldest stored {:?} days",
                c.messages.len(),
                msgs - before,
                age(ts.iter().max()),
                age(ts.iter().min()),
                anchor
            );
            // Older ones than all stored answer `history`, the others `refill`.
            let is_again = ts.iter().max().is_none_or(|t| oldest.is_some_and(|o| *t >= o));
            if is_again && refill.contains(&chat) {
                again.push((chat, ts.iter().min().copied()));
            } else {
                older.push((chat, msgs - before));
            }
        } else if let Some(n) = c.unread_count {
            st.set_unread(&chat, n);
        }
    }
    (msgs, older, again)
}

fn on_event(sh: &Arc<Shared>, ev: &Event, client: &Arc<Client>) {
    match ev {
        Event::PairingQrCode(q) => sh.emit(json!({ "ev": "qr", "code": q.code, "valid_s": q.timeout.as_secs() })),
        Event::PairingQrCodesExhausted(_) => sh.status("qr_expired"),
        Event::PairSuccess(_) => sh.status("paired"),
        Event::PairError(_) => sh.status("pair_failed"),
        Event::Connected(_) => {
            let own: Vec<String> = [client.pn(), client.lid()].into_iter().flatten().map(|j| jid_str(&j)).collect();
            if own.len() == 2 {
                sh.store.lock().unwrap().alias(&own[0], &own[1]);
            }
            *sh.store.lock().unwrap().own.borrow_mut() = own.clone();
            *sh.own.lock().unwrap() = own;
            sh.status("connected");
        }
        Event::Disconnected(_) => sh.status("disconnected"),
        Event::LoggedOut(_) => {
            sh.status("logged_out");
            eprintln!("luneo-wa: logged out by WhatsApp");
        }
        Event::ClientOutdated(_) => sh.status("outdated"),
        Event::HistorySync(h) => {
            if let Some(hs) = h.get() {
                for (chat, pages) in history(sh, hs) {
                    refill(sh, client, &chat, pages);
                }
            }
        }
        Event::Messages(batch) => {
            for m in batch.messages.iter() {
                let src = &m.info.source;
                let chat_raw = jid_str(&src.chat);
                if skip_chat(&chat_raw) {
                    continue;
                }
                let sender = jid_str(&src.sender);
                let chat = {
                    let st = sh.store.lock().unwrap();
                    if let Some(alt) = &src.sender_alt {
                        st.alias(&sender, &jid_str(alt));
                    }
                    if !src.is_from_me && !m.info.push_name.is_empty() {
                        st.set_name(&sender, &m.info.push_name, 1);
                    }
                    let chat = st.canon(&chat_raw);
                    st.chat_meta(&chat, None, src.is_group);
                    chat
                };
                let id = m.info.id.to_string();
                let ts = m.info.timestamp.as_secs();
                let status = if src.is_from_me { 1 } else { 0 };
                let changed = apply(&sh.store.lock().unwrap(), &chat, &id, ts, src.is_from_me, &sender, &m.message, status, true);
                // After apply: unresolved_lids lists the senders of stored messages, this one included.
                if src.is_group && !src.is_from_me && sender.ends_with("@lid") && sh.store.lock().unwrap().unresolved(&sender) {
                    resolve_lids(sh, client, &chat);
                }
                if let Some(c) = changed {
                    let msg = sh.store.lock().unwrap().message(&c, &id);
                    if let Some(msg) = msg {
                        sh.emit(json!({ "ev": "msg", "msg": msg }));
                    } else {
                        // An edit/revoke/reaction: the target changed.
                        sh.emit(json!({ "ev": "changed", "chat": c }));
                    }
                    sh.emit_chat(&c);
                }
            }
        }
        Event::Receipt(r) => {
            let chat = sh.store.lock().unwrap().canon(&jid_str(&r.source.chat));
            let ids: Vec<String> = r.message_ids.iter().map(|i| i.to_string()).collect();
            match r.r#type {
                // Read on another of the user's devices.
                ReceiptType::ReadSelf | ReceiptType::PlayedSelf => {
                    sh.store.lock().unwrap().set_unread(&chat, 0);
                    sh.emit_chat(&chat);
                }
                ReceiptType::Delivered | ReceiptType::Read | ReceiptType::Played => {
                    let s = match r.r#type {
                        ReceiptType::Delivered => 2,
                        ReceiptType::Read => 3,
                        _ => 4,
                    };
                    if sh.store.lock().unwrap().status(&chat, &ids, s) {
                        sh.emit(json!({ "ev": "receipt", "chat": chat, "ids": ids, "status": s }));
                    }
                }
                _ => {}
            }
        }
        Event::MuteUpdate(u) => {
            let id = sh.store.lock().unwrap().canon(&jid_str(&u.jid));
            let a = &u.action;
            let until = if a.muted.unwrap_or(false) { a.mute_end_timestamp.map_or(-1, |t| if t <= 0 { -1 } else { t / 1000 }) } else { 0 };
            sh.store.lock().unwrap().set_flags(&id, Some(until), None, None);
            sh.emit_chat(&id);
        }
        Event::PinUpdate(u) => {
            let id = sh.store.lock().unwrap().canon(&jid_str(&u.jid));
            sh.store.lock().unwrap().set_flags(&id, None, u.action.pinned, None);
            sh.emit_chat(&id);
        }
        Event::ArchiveUpdate(u) => {
            let id = sh.store.lock().unwrap().canon(&jid_str(&u.jid));
            sh.store.lock().unwrap().set_flags(&id, None, None, u.action.archived);
            sh.emit_chat(&id);
        }
        // Deleted for me on the phone (or another linked device).
        Event::DeleteMessageForMeUpdate(u) => {
            let chat = sh.store.lock().unwrap().canon(&jid_str(&u.chat_jid));
            deleted(sh, &chat, &u.message_id);
        }
        Event::MarkChatAsReadUpdate(u) => {
            let id = sh.store.lock().unwrap().canon(&jid_str(&u.jid));
            if u.action.read.unwrap_or(false) {
                sh.store.lock().unwrap().set_unread(&id, 0);
                sh.emit_chat(&id);
            }
        }
        Event::ContactUpdate(u) => {
            let jid = jid_str(&u.jid);
            let st = sh.store.lock().unwrap();
            let a = &u.action;
            if let Some(n) = a.full_name.as_deref().or(a.first_name.as_deref()) {
                st.set_name(&jid, n, 2);
            }
            for other in [&a.lid_jid, &a.pn_jid].into_iter().flatten() {
                st.alias(&jid, other);
            }
        }
        _ => {}
    }
}

/// Group senders known only by a LID get their phone number: from whatsapp-rust's LID↔PN mapping (local
/// store), then, once per unknown sender and session, from the group's member list (one query to WhatsApp). Who stays
/// unknown keeps a neutral label (store::member_label); names from push names/contacts win over numbers.
fn resolve_lids(sh: &Shared, client: &Arc<Client>, chat: &str) {
    let lids = sh.store.lock().unwrap().unresolved_lids(chat);
    if lids.is_empty() {
        return;
    }
    let ask_group = chat.ends_with("@g.us") && {
        let mut a = sh.asked_groups.lock().unwrap();
        let seen = a.entry(chat.to_string()).or_default();
        lids.iter().fold(false, |new, l| seen.insert(l.clone()) || new)
    };
    let (c, chat) = (client.clone(), chat.to_string());
    let Some(sh) = SHARED.get().cloned() else { return };
    tokio::spawn(async move {
        let mut found = 0;
        for l in &lids {
            let Ok(j) = l.parse::<Jid>() else { continue };
            if let Ok(Some(e)) = c.get_lid_pn_entry(&j).await {
                sh.store.lock().unwrap().alias(l, &format!("{}@s.whatsapp.net", e.phone_number));
                found += 1;
            }
        }
        if found < lids.len()
            && ask_group
            && let Ok(g) = chat.parse::<Jid>()
        {
            match c.groups().fetch_metadata(&g).await {
                Ok(meta) => {
                    let st = sh.store.lock().unwrap();
                    for p in &meta.participants {
                        let lid = if p.jid.server.is_lid_family() { Some(&p.jid) } else { p.lid.as_ref() };
                        let pn = if p.jid.server.is_pn_family() { Some(&p.jid) } else { p.phone_number.as_ref() };
                        if let (Some(lid), Some(pn)) = (lid, pn) {
                            let lid = jid_str(lid);
                            if lids.contains(&lid) && st.unresolved(&lid) {
                                st.alias(&lid, &jid_str(pn));
                                found += 1;
                            }
                        }
                    }
                }
                Err(e) => eprintln!("luneo-wa: group members: {e}"),
            }
        }
        // Counts only.
        eprintln!("luneo-wa: group senders by LID only: {}, resolved {found}", lids.len());
        if found > 0 {
            sh.emit(json!({ "ev": "changed", "chat": chat }));
            sh.emit_chat(&chat);
        }
    });
}

/// The one Shared of the process, for tasks started from callbacks that only hold a reference.
static SHARED: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();

struct Link {
    handle: BotHandle,
    client: Arc<Client>,
}

async fn start(sh: &Arc<Shared>) -> Result<Link, String> {
    let backend = session_store(sh).await?;
    // The browser row, plus what WA Web fills in at runtime: without these the phone sent only a little
    // recent history, no image thumbnails, and ignored requests for older messages. Sent when linking.
    let mut hist = wacore::store::device::default_history_sync_config();
    hist.on_demand_ready = Some(true);
    hist.complete_on_demand_ready = Some(true);
    hist.recent_sync_days_limit = Some(90);
    hist.thumbnail_sync_days_limit = Some(90);
    let props = DevicePropsOverride::new()
        .with_os("luneo")
        .with_platform_type(PlatformType::Chrome)
        .with_history_sync_config(hist);
    let s = sh.clone();
    let bot = Bot::builder()
        .with_backend(backend)
        .with_device_props(props)
        .on_event(move |ev, client| {
            let s = s.clone();
            async move { on_event(&s, &ev, &client) }
        })
        .build()
        .await
        .map_err(|e| format!("client: {e}"))?;
    let client = bot.client();
    // Automatic presence shows the account online on every connect and silences the phone's notifications.
    client.set_presence_policy(whatsapp_rust::PresencePolicy::Manual);
    let handle = bot.spawn();
    Ok(Link { handle, client })
}

fn ext_for(kind: &str, mime: &str) -> &'static str {
    match (kind, mime) {
        (_, m) if m.contains("png") => "png",
        (_, m) if m.contains("webp") => "webp",
        (_, m) if m.contains("ogg") => "ogg",
        (_, m) if m.contains("mp4") => "mp4",
        (_, m) if m.contains("mpeg") => "mp3",
        (_, m) if m.contains("pdf") => "pdf",
        (_, m) if m.starts_with("text/") => "txt",
        ("image", _) => "jpg",
        _ => "bin",
    }
}

/// A temporary name next to `path` (same directory, so a rename replaces it atomically).
pub(crate) fn tmp_beside(path: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.{}-{n}.tmp", std::process::id()))
}

/// Writes a file luneod may read at any moment: into a temporary file, then renamed over the name.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = tmp_beside(path);
    std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A file name for a message id that can't escape the directory.
fn safe(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric()).take(64).collect()
}

async fn media(sh: &Arc<Shared>, client: &Arc<Client>, chat: &str, id: &str) -> Result<(PathBuf, String), String> {
    let (raw, _) = sh.store.lock().unwrap().raw(chat, id);
    let raw = raw.ok_or("no media")?;
    let m = wa::Message::decode_from_slice(&raw).map_err(|_| "stored message unreadable")?;
    let limits = whatsapp_rust::download::DownloadLimits::new(128 << 20, 128 << 20);
    let (kind, mime, bytes) = if let Some(i) = m.image_message.as_option().or(m.instant_image_message.as_option()) {
        ("image", i.mimetype.clone().unwrap_or_default(), client.download(i, limits).await)
    } else if let Some(v) = m.video_message.as_option().or(m.ptv_message.as_option()).or(m.instant_video_message.as_option()) {
        ("video", v.mimetype.clone().unwrap_or_default(), client.download(v, limits).await)
    } else if let Some(a) = m.audio_message.as_option() {
        ("audio", a.mimetype.clone().unwrap_or_default(), client.download(a, limits).await)
    } else if let Some(d) = m.document_message.as_option() {
        ("document", d.mimetype.clone().unwrap_or_default(), client.download(d, limits).await)
    } else if let Some(s) = m.sticker_message.as_option() {
        ("image", s.mimetype.clone().unwrap_or_default(), client.download(s, limits).await)
    } else {
        return Err("not a media message".into());
    };
    let bytes = bytes.map_err(|e| format!("download: {}", format!("{e}").chars().take(160).collect::<String>()))?;
    let dir = sh.dir.join("media");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{}.{}", safe(id), ext_for(kind, &mime)));
    // Up to 128 MB: written off the runtime's threads.
    let p = path.clone();
    tokio::task::spawn_blocking(move || write_atomic(&p, &bytes)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    Ok((path, mime))
}

/// A sent file: stored like a received message (its proto kept for later downloads), the
/// bytes cached under media/ so luneod shows it at once. Returns the cached file.
fn stored_sent(sh: &Shared, chat: &str, id: &str, p: &outgoing::Prepared, caption: &str, raw: Option<&[u8]>, quote: Option<body::Quote>) -> Option<PathBuf> {
    let text = if caption.is_empty() && p.kind == "document" { p.name.clone() } else { caption.to_string() };
    let b = body::Body { kind: p.kind, text, secs: p.secs, thumb: p.thumb.clone(), size: p.size, media: true, quote };
    sh.store.lock().unwrap().put(chat, id, now_s(), true, "", &b, raw, 1, false);
    let dir = sh.dir.join("media");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.{}", safe(id), ext_for(p.kind, &p.mime)));
    write_atomic(&path, &p.data).ok()?;
    Some(path)
}

/// Uploads a prepared file and sends it.
async fn send_file(client: &Arc<Client>, to: &Jid, p: &outgoing::Prepared, caption: &str, ctx: Option<wa::ContextInfo>) -> Result<(String, wa::Message), String> {
    use whatsapp_rust::media as m;
    let ty = match p.kind {
        "image" => wacore::download::MediaType::Image,
        "video" => wacore::download::MediaType::Video,
        "audio" | "voice" => wacore::download::MediaType::Audio,
        _ => wacore::download::MediaType::Document,
    };
    let err = |e: &dyn std::fmt::Display| format!("{e}").chars().take(160).collect::<String>();
    let up = client.upload(p.data.clone(), ty, whatsapp_rust::upload::UploadOptions::new()).await.map_err(|e| err(&e))?;
    let cap = (!caption.is_empty()).then(|| caption.to_string());
    let mut msg = match p.kind {
        "image" => {
            let mut o = m::ImageOptions::default().with_mimetype(p.mime.clone());
            if let Some(t) = &p.thumb {
                o = o.with_jpeg_thumbnail(t.clone());
            }
            if let Some(c) = &cap {
                o = o.with_caption(c.clone());
            }
            m::image_message(up, o)
        }
        "video" => {
            let mut o = m::VideoOptions::default().with_mimetype(p.mime.clone()).with_duration_seconds(p.secs).with_gif_playback(p.gif);
            if let Some(t) = &p.thumb {
                o = o.with_jpeg_thumbnail(t.clone());
            }
            if let Some(c) = &cap {
                o = o.with_caption(c.clone());
            }
            m::video_message(up, o)
        }
        "audio" => m::audio_message(up, m::AudioOptions::default().with_mimetype(p.mime.clone()).with_duration_seconds(p.secs)),
        "voice" => {
            let mut o = m::AudioOptions::default().with_mimetype(p.mime.clone()).with_duration_seconds(p.secs).with_ptt(true);
            if let Some(w) = &p.waveform {
                o = o.with_waveform(w.clone());
            }
            m::audio_message(up, o)
        }
        _ => {
            let mut o = m::DocumentOptions::default().with_mimetype(p.mime.clone()).with_file_name(p.name.clone()).with_title(p.name.clone());
            if let Some(c) = &cap {
                o = o.with_caption(c.clone());
            }
            m::document_message(up, o)
        }
    };
    if let (Some((w, h)), Some(i)) = (p.size, msg.image_message.as_option_mut()) {
        i.width = Some(w);
        i.height = Some(h);
    }
    if let (Some((w, h)), Some(v)) = (p.size, msg.video_message.as_option_mut()) {
        v.width = Some(w);
        v.height = Some(h);
    }
    if let Some(c) = ctx {
        msg.set_context_info(c);
    }
    let r = client.send(whatsapp_rust::SendRequest::new(to, msg.clone())).await.map_err(|e| err(&e))?;
    Ok((r.message_id.to_string(), msg))
}

/// whatsapp-rust's store, keyed when the session store is encrypted (`PRAGMA key` first on every connection).
async fn session_store(sh: &Shared) -> Result<SqliteStore, String> {
    let db = sh.dir.join("session.db");
    let key = sh.crypt.lock().unwrap().prep.key("session.db").map(crypt::key_sql);
    let mut cfg = whatsapp_rust_sqlite_storage::SqliteDatabaseConfig::default();
    if let Some(sql) = key {
        cfg = cfg.with_connection_init(move |c| {
            use diesel::connection::SimpleConnection;
            c.batch_execute(&sql)?;
            c.batch_execute("SELECT count(*) FROM sqlite_master;")?;
            Ok(())
        });
    }
    let db = whatsapp_rust_sqlite_storage::SqliteDatabase::open(db.to_str().ok_or("path")?, cfg).await.map_err(|e| format!("session store: {e}"))?;
    Ok(db.store(1))
}

/// Asks the keyring (when allowed), prepares the stores (converting plain ones) and opens `chats.db` from disk.
/// An encrypted store without its key stays closed: chats in memory, `locked` in the status.
async fn open_stores(sh: &Arc<Shared>) {
    let use_keyring = sh.crypt.lock().unwrap().use_keyring;
    let dir = sh.dir.clone();
    let (kr, prep) = tokio::task::spawn_blocking(move || {
        // A new key only while no encrypted store exists: else it would replace the one that store needs.
        let kr = if use_keyring { crypt::keyring(!crypt::has_encrypted(&dir)) } else { crypt::Keyring::Absent };
        if let crypt::Keyring::Error(e) = &kr {
            eprintln!("luneo-wa: keyring: {e}");
        }
        let mut prep = crypt::prepare(&dir, kr.key());
        if let crypt::Keyring::Error(e) = &kr {
            prep.error.get_or_insert_with(|| format!("keyring: {e}"));
        }
        if prep.locked && matches!(kr, crypt::Keyring::Ready(_) | crypt::Keyring::Missing) {
            prep.key_lost = true;
            prep.error = Some("the keyring no longer has this store's key".into());
        }
        (kr, prep)
    })
    .await
    .unwrap_or((crypt::Keyring::Error("keyring check failed".into()), crypt::Prep::default()));
    let word = if use_keyring { kr.word() } else { "off" };
    eprintln!("luneo-wa: keyring {word}, store {}", if prep.locked { "locked" } else if prep.encrypted() { "encrypted" } else { "plain" });
    let mut on_disk = false;
    if !prep.locked {
        match Store::open_keyed(&sh.dir.join("chats.db"), prep.key("chats.db")) {
            Ok(s) => {
                *sh.store.lock().unwrap() = s;
                on_disk = true;
            }
            Err(e) => eprintln!("luneo-wa: chats.db: {e}"),
        }
    }
    let mut c = sh.crypt.lock().unwrap();
    c.keyring = word.into();
    c.prep = prep;
    c.on_disk = on_disk;
}

fn thumb(sh: &Shared, chat: &str, id: &str) -> Option<PathBuf> {
    let (_, t) = sh.store.lock().unwrap().raw(chat, id);
    let t = t?;
    let dir = sh.dir.join("thumbs");
    std::fs::create_dir_all(&dir).ok()?;
    let ext = if t.starts_with(b"\x89PNG") { "png" } else { "jpg" };
    let path = dir.join(format!("{}.{ext}", safe(id)));
    if !path.exists() {
        write_atomic(&path, &t).ok()?;
    }
    Some(path)
}

/// Unlink: the stores' files and their key go; chats stay in memory until the next link.
async fn unlink_store(sh: &Arc<Shared>) {
    if let Ok(s) = Store::open(Path::new(":memory:")) {
        *sh.store.lock().unwrap() = s;
    }
    wipe(&sh.dir);
    let use_keyring = sh.crypt.lock().unwrap().use_keyring;
    if use_keyring {
        match tokio::task::spawn_blocking(crypt::delete_key).await {
            Ok(Ok(n)) => eprintln!("luneo-wa: store key deleted ({n})"),
            Ok(Err(e)) => eprintln!("luneo-wa: store key: {e}"),
            Err(_) => {}
        }
    }
    let mut c = sh.crypt.lock().unwrap();
    c.on_disk = false;
    c.prep = crypt::Prep::default();
}

fn wipe(dir: &Path) {
    for name in ["session.db", "session.db-wal", "session.db-shm", "chats.db", "chats.db-wal", "chats.db-shm"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    for sub in ["media", "thumbs"] {
        let _ = std::fs::remove_dir_all(dir.join(sub));
    }
    // Leftovers of a conversion and the demo's media files.
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.contains(".enc-tmp") || n.starts_with("demo-") || n.starts_with("session.db") || n.starts_with("chats.db") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn reply(sh: &Shared, req: &Value, cmd: &str, ok: bool, extra: Value) {
    let (to, req) = serve::origin(req);
    let mut r = json!({ "ev": "reply", "req": req, "cmd": cmd, "ok": ok });
    if let (Some(o), Value::Object(e)) = (r.as_object_mut(), extra) {
        o.extend(e);
    }
    let _ = sh.out.send(serve::Line { to, text: r.to_string() });
}

/// Where a command runs. Network and file work (`Chat`, `Free`) runs beside the stdin loop, so a
/// download or upload never holds up `chats`/`open`; replies carry `req`. Sends of one chat queue
/// up in order (`Chat`).
enum Lane {
    Now,
    Chat,
    Free,
}

fn lane(cmd: &str) -> Lane {
    match cmd {
        "send" | "send_file" | "react" | "revoke" | "delete" | "forward" => Lane::Chat,
        "media" | "history" | "read" => Lane::Free,
        _ => Lane::Now,
    }
}

type Job = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// Runs the `Chat`/`Free` commands; `busy` has one clone per queued or running job (quit waits for them).
#[derive(Default)]
struct Runner {
    lanes: std::collections::HashMap<String, mpsc::UnboundedSender<Job>>,
    busy: Arc<()>,
}

impl Runner {
    fn run(&mut self, sh: &Arc<Shared>, link: &Option<Link>, lane: Lane, v: Value) {
        let client = link.as_ref().map(|l| l.client.clone());
        let busy = self.busy.clone();
        let chat = v["chat"].as_str().unwrap_or("").to_string();
        let job: Job = Box::pin(slow(sh.clone(), client, v, busy));
        match lane {
            Lane::Chat => {
                let tx = self.lanes.entry(chat).or_insert_with(|| {
                    let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
                    tokio::spawn(async move {
                        while let Some(j) = rx.recv().await {
                            j.await;
                        }
                    });
                    tx
                });
                let _ = tx.send(job);
            }
            _ => {
                tokio::spawn(job);
            }
        }
    }

    /// Waits (at most `limit`) until the queued and running jobs are done.
    async fn drain(&self, limit: std::time::Duration) {
        let end = tokio::time::Instant::now() + limit;
        while Arc::strong_count(&self.busy) > 1 && tokio::time::Instant::now() < end {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

/// The commands that wait for the network or for files (see `Lane`).
async fn slow(sh: Arc<Shared>, client: Option<Arc<Client>>, v: Value, _busy: Arc<()>) {
    let sh = &sh;
    let cmd = v["cmd"].as_str().unwrap_or("").to_string();
    let req = v.get("req").cloned().unwrap_or(Value::Null);
    let chat = v["chat"].as_str().unwrap_or("").to_string();
    let reply = |ok: bool, extra: Value| reply(sh, &req, &cmd, ok, extra);
    if sh.demo {
        // The demo runs ffmpeg/espeak-ng: off the runtime's threads.
        let (s, c) = (sh.clone(), cmd.clone());
        let r = tokio::task::spawn_blocking(move || demo::command(&s, &c, &v)).await.ok().flatten();
        let mut r = r.unwrap_or_else(|| json!({ "ok": false, "error": "demo: failed" }));
        let ok = r["ok"].as_bool().unwrap_or(false);
        if let Some(o) = r.as_object_mut() {
            o.remove("ok");
        }
        return reply(ok, r);
    }
    let Some(client) = client else {
        let mut e = json!({ "error": "not linked" });
        if cmd == "media" {
            e["id"] = v["id"].clone();
            e["chat"] = json!(chat);
        }
        return reply(false, e);
    };
    match cmd.as_str() {
        // Older messages than the stored ones: the phone answers later with a history chunk (`older` event).
        "history" => {
            let anchor = sh.store.lock().unwrap().oldest(&chat);
            match (anchor, chat.parse::<Jid>()) {
                (Some((id, mine, ts)), Ok(jid)) => match client.fetch_message_history(&jid, &id, mine, ts * 1000, 50).await {
                    Ok(_) => {
                        sh.older.lock().unwrap().insert(chat.clone());
                        eprintln!("luneo-wa: asked the phone for older messages");
                        reply(true, json!({ "chat": chat }))
                    }
                    Err(e) => reply(false, json!({ "error": format!("{e}").chars().take(160).collect::<String>() })),
                },
                (None, _) => reply(false, json!({ "error": "no stored message to start from" })),
                (_, Err(_)) => reply(false, json!({ "error": "bad chat id" })),
            }
        }
        "send" => {
            let text = v["text"].as_str().unwrap_or("").trim().to_string();
            if text.is_empty() {
                reply(false, json!({ "error": "empty" }));
            } else if sh.self_only && !sh.own().contains(&chat) {
                reply(false, json!({ "error": "LUNEO_WA_SELF_ONLY: only the own chat" }));
            } else {
                match (chat.parse::<Jid>(), quoting(sh, &chat, &v)) {
                    (Err(_), _) => reply(false, json!({ "error": "bad chat id" })),
                    (_, Err(e)) => reply(false, json!({ "error": e })),
                    (Ok(to), Ok((ctx, quote))) => match client.send(whatsapp_rust::SendRequest::new(&to, match ctx {
                        Some(c) => wa::Message::text_with_context(text.clone(), c),
                        None => wa::Message::text(text.clone()),
                    })).await {
                        Ok(r) => {
                            let id = r.message_id.to_string();
                            let b = body::Body { kind: "text", text, quote, ..Default::default() };
                            sh.store.lock().unwrap().put(&chat, &id, now_s(), true, "", &b, None, 1, false);
                            reply(true, json!({ "id": id }));
                            if let Some(msg) = sh.store.lock().unwrap().message(&chat, &id) {
                                sh.emit(json!({ "ev": "msg", "msg": msg }));
                            }
                            sh.emit_chat(&chat);
                        }
                        Err(e) => reply(false, json!({ "error": format!("{e}").chars().take(160).collect::<String>() })),
                    },
                }
            }
        }
        // A file from disk: image, video, audio or document, with an optional caption; `voice`: a
        // recording sent as a voice note.
        "send_file" => {
            let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
            let voice = v["voice"].as_bool() == Some(true);
            let caption = v["caption"].as_str().unwrap_or("").trim().to_string();
            if sh.self_only && !sh.own().contains(&chat) {
                reply(false, json!({ "error": "LUNEO_WA_SELF_ONLY: only the own chat" }));
            } else {
                let prep = tokio::task::spawn_blocking(move || if voice { outgoing::prepare_voice(&path) } else { outgoing::prepare(&path) }).await.map_err(|e| e.to_string()).and_then(|r| r);
                match (prep, chat.parse::<Jid>(), quoting(sh, &chat, &v)) {
                    (Err(e), _, _) | (_, _, Err(e)) => reply(false, json!({ "error": e })),
                    (_, Err(_), _) => reply(false, json!({ "error": "bad chat id" })),
                    (Ok(p), Ok(to), Ok((ctx, quote))) => match send_file(&client, &to, &p, &caption, ctx).await {
                        Ok((id, msg)) => {
                            let raw = msg.encode_to_vec();
                            let cached = stored_sent(sh, &chat, &id, &p, &caption, Some(&raw), quote);
                            eprintln!("luneo-wa: sent a file ({}, {} kB)", p.kind, p.data.len() / 1024);
                            reply(true, json!({ "id": id, "path": cached, "kind": p.kind }));
                            if let Some(m) = sh.store.lock().unwrap().message(&chat, &id) {
                                sh.emit(json!({ "ev": "msg", "msg": m }));
                            }
                            sh.emit_chat(&chat);
                        }
                        Err(e) => reply(false, json!({ "error": e })),
                    },
                }
            }
        }
        "react" | "revoke" | "delete" | "forward" => {
            let r = act(sh, &client, &cmd, &chat, &v).await;
            match r {
                Ok(extra) => reply(true, extra),
                Err(e) => reply(false, json!({ "error": e.chars().take(160).collect::<String>() })),
            }
        }
        "read" => {
            // Only the messages still counted unread get a receipt; `receipts: false` marks them read here only.
            let n = sh.store.lock().unwrap().chat(&chat, &sh.own()).map_or(0, |c| c.unread).min(50);
            let pending = if n > 0 { sh.store.lock().unwrap().unread_incoming(&chat, n) } else { Vec::new() };
            let group = chat.ends_with("@g.us");
            let mut ok = true;
            if v["receipts"].as_bool().unwrap_or_else(|| !sh.dir.join(NO_RECEIPTS).exists())
                && let Ok(cj) = chat.parse::<Jid>()
            {
                if group {
                    // Group receipts go per sender.
                    let mut by: std::collections::BTreeMap<String, Vec<String>> = Default::default();
                    for (id, s) in pending {
                        by.entry(s).or_default().push(id);
                    }
                    for (s, ids) in by {
                        let sj = s.parse::<Jid>().ok();
                        let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
                        ok &= client.mark_as_read(&cj, sj.as_ref(), &refs).await.is_ok();
                    }
                } else if !pending.is_empty() {
                    let refs: Vec<&str> = pending.iter().map(|(i, _)| i.as_str()).collect();
                    ok &= client.mark_as_read(&cj, None, &refs).await.is_ok();
                }
            }
            sh.store.lock().unwrap().set_unread(&chat, 0);
            reply(ok, json!({}));
            sh.emit_chat(&chat);
        }
        "media" => {
            let id = v["id"].as_str().unwrap_or("");
            match media(sh, &client, &chat, id).await {
                Ok((p, mime)) => reply(true, json!({ "path": p, "mime": mime, "id": id, "chat": chat })),
                Err(e) => reply(false, json!({ "error": e, "id": id, "chat": chat })),
            }
        }
        _ => reply(false, json!({ "error": "unknown command" })),
    }
}

/// C1 message actions on a stored message `id` of `chat`: `react` (emoji, empty removes the own one),
/// `revoke` (delete for everyone, own messages only), `delete` (for me, synced to the phone) and
/// `forward` (to `to`: a list of chats). luneod names a message by chat + id only; the key comes from the store.
async fn act(sh: &Shared, client: &Client, cmd: &str, chat: &str, v: &Value) -> Result<Value, String> {
    let id = v["id"].as_str().unwrap_or("");
    let (from_me, sender, ts) = sh.store.lock().unwrap().key(chat, id).ok_or("no such message")?;
    let cj: Jid = chat.parse().map_err(|_| "bad chat id")?;
    let sj: Option<Jid> = if !from_me && chat.ends_with("@g.us") { sender.parse().ok() } else { None };
    let mid = whatsapp_rust::MessageId::new(id).map_err(|e| e.to_string())?;
    let target = whatsapp_rust::MessageRef::new(&cj, mid, sj.as_ref(), from_me).map_err(|e| e.to_string())?;
    let own = sh.own();
    let guard = |c: &str| if sh.self_only && !own.iter().any(|o| o == c) { Err("LUNEO_WA_SELF_ONLY: only the own chat".to_string()) } else { Ok(()) };
    match cmd {
        "react" => {
            guard(chat)?;
            let emoji = v["emoji"].as_str().unwrap_or("");
            client.send_reaction(&target, emoji).await.map_err(|e| e.to_string())?;
            acted(sh, chat, |st| st.react(chat, id, "", emoji));
            Ok(json!({}))
        }
        "revoke" => {
            guard(chat)?;
            if !from_me {
                return Err("only own messages are deleted for everyone".into());
            }
            client.revoke_message(&target).await.map_err(|e| e.to_string())?;
            acted(sh, chat, |st| st.revoke(chat, id));
            Ok(json!({}))
        }
        "delete" => {
            client.chat_actions().delete_message_for_me(&target, true, Some(ts)).await.map_err(|e| e.to_string())?;
            deleted(sh, chat, id);
            Ok(json!({}))
        }
        "forward" => {
            let m = forwardable(sh, chat, id)?;
            let mut sent = Vec::new();
            for to in v["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                guard(to)?;
                let tj: Jid = to.parse().map_err(|_| "bad chat id")?;
                let r = client.forward_message(tj, &m).await.map_err(|e| e.to_string())?;
                let new = r.message_id.to_string();
                forwarded(sh, chat, id, to, &new);
                sent.push(json!({ "chat": to, "id": new }));
            }
            Ok(json!({ "sent": sent }))
        }
        _ => Err("unknown command".into()),
    }
}

/// The quote a `send` or `send_file` asks for (`quote`: the id of a message of the same chat): what goes
/// out with the message, and what is stored with it.
fn quoting(sh: &Shared, chat: &str, v: &Value) -> Result<(Option<wa::ContextInfo>, Option<body::Quote>), String> {
    let Some(id) = v["quote"].as_str().filter(|s| !s.is_empty()) else { return Ok((None, None)) };
    let q = sh.store.lock().unwrap().quote(chat, id).ok_or("the quoted message is gone")?;
    // Places, contacts and polls aren't kept whole: quoted as their text.
    let m = forwardable(sh, chat, id).unwrap_or_else(|_| wa::Message::text(q.text.clone()));
    Ok((Some(wacore::proto_helpers::build_quote_context(id, q.from.clone(), &m)), Some(q)))
}

/// What forwarding sends: the stored protobuf of a media message, a text as a text.
fn forwardable(sh: &Shared, chat: &str, id: &str) -> Result<wa::Message, String> {
    let st = sh.store.lock().unwrap();
    let msg = st.message(chat, id).ok_or("no such message")?;
    if msg.deleted {
        return Err("the message was deleted".into());
    }
    if let (Some(raw), _) = st.raw(chat, id) {
        return wa::Message::decode_from_slice(&raw).map_err(|_| "stored message unreadable".to_string());
    }
    if msg.kind == "text" && !msg.text.is_empty() {
        return Ok(wa::Message::text(msg.text));
    }
    Err(format!("a {} message can't be forwarded from here", msg.kind))
}

/// After an own action WhatsApp sends no event back: apply it to the store and tell luneod.
fn acted(sh: &Shared, chat: &str, f: impl FnOnce(&Store) -> bool) {
    if f(&sh.store.lock().unwrap()) {
        sh.emit(json!({ "ev": "changed", "chat": chat }));
        sh.emit_chat(chat);
    }
}

/// Deleted for me: gone from the store; luneod drops it from an open chat (a reload keeps older shown ones).
fn deleted(sh: &Shared, chat: &str, id: &str) {
    if sh.store.lock().unwrap().delete(chat, id) {
        sh.emit(json!({ "ev": "deleted", "chat": chat, "id": id }));
        sh.emit_chat(chat);
    }
}

/// A forwarded copy lands in the target chat like a sent message.
fn forwarded(sh: &Shared, from: &str, id: &str, to: &str, new: &str) {
    let ok = sh.store.lock().unwrap().copy(from, id, to, new, now_s());
    if let Some(m) = ok.then(|| sh.store.lock().unwrap().message(to, new)).flatten() {
        sh.emit(json!({ "ev": "msg", "msg": m }));
        sh.emit_chat(to);
    }
}

/// The quick commands, answered in order on the stdin loop. False: quit.
async fn command(sh: &Arc<Shared>, link: &mut Option<Link>, v: Value) -> bool {
    let cmd = v["cmd"].as_str().unwrap_or("");
    let req = v.get("req").cloned().unwrap_or(Value::Null);
    let chat = v["chat"].as_str().unwrap_or("").to_string();
    let reply = |ok: bool, extra: Value| reply(sh, &req, cmd, ok, extra);
    // The demo with files (tests of the encryption): unlink removes them and the key, link makes new ones.
    if sh.demo && sh.crypt.lock().unwrap().demo_store {
        if cmd == "unlink" {
            unlink_store(sh).await;
        } else if cmd == "link" && !sh.crypt.lock().unwrap().on_disk {
            open_stores(sh).await;
            demo_session(sh).await;
        }
    }
    if sh.demo
        && let Some(mut r) = demo::command(sh, cmd, &v)
    {
        let ok = r["ok"].as_bool().unwrap_or(false);
        if let Some(o) = r.as_object_mut() {
            o.remove("ok");
        }
        reply(ok, r);
        return true;
    }
    match cmd {
        "link" => {
            // After an unlink the stores are closed: a new link starts new ones (with a new key).
            if link.is_none() && !sh.crypt.lock().unwrap().on_disk {
                open_stores(sh).await;
            }
            if sh.crypt.lock().unwrap().prep.locked {
                reply(false, json!({ "error": "the store is locked: unlock the keyring" }));
            } else if link.is_none() {
                match start(sh).await {
                    Ok(l) => {
                        *link = Some(l);
                        reply(true, json!({}));
                    }
                    Err(e) => reply(false, json!({ "error": e })),
                }
            } else {
                reply(true, json!({ "already": true }));
            }
        }
        "unlink" => {
            if let Some(l) = link.take() {
                let _ = l.client.logout().await;
                let _ = l.handle.shutdown().await;
            }
            // The store must be closed before its files go; a new link opens it again (`link`).
            unlink_store(sh).await;
            *sh.hist.lock().unwrap() = (0, 0, 0);
            reply(true, json!({}));
            sh.status("unlinked");
        }
        "status" => {
            let state = match link {
                None if sh.crypt.lock().unwrap().prep.locked => "store_locked",
                None => "unlinked",
                Some(l) if l.client.pn().is_some() => {
                    if l.client.is_logged_in() { "connected" } else { "disconnected" }
                }
                Some(_) => "linking",
            };
            sh.status(state);
        }
        "chats" => {
            let own = sh.own();
            let chats = sh.store.lock().unwrap().chats(v["limit"].as_u64().unwrap_or(300) as u32, &own);
            reply(true, json!({ "chats": chats }));
        }
        // `before`/`before_id`: the oldest message shown (its ts and id); the page ends right before it.
        "open" => {
            let limit = v["limit"].as_u64().unwrap_or(60) as u32;
            let before = v["before"].as_i64().unwrap_or(0);
            let before_id = v["before_id"].as_str().filter(|s| !s.is_empty());
            let msgs = sh.store.lock().unwrap().messages(&chat, limit, before, before_id);
            if let Some(l) = link.as_ref() {
                if chat.ends_with("@g.us") {
                    resolve_lids(sh, &l.client, &chat);
                }
                if l.client.is_logged_in() {
                    refill(sh, &l.client, &chat, REFILL_PAGES);
                }
            }
            reply(true, json!({ "chat": chat, "before": before, "before_id": before_id, "messages": msgs }));
        }
        // Text search over the stored messages (the Chats window); `after` pages with the last hit's time.
        "search" => {
            let hits = sh.store.lock().unwrap().search(v["q"].as_str().unwrap_or(""), v["limit"].as_u64().unwrap_or(40) as usize);
            reply(true, json!({ "hits": hits }));
        }
        // The messages from a bit before `id` up to the newest (a search hit in an old part of the chat).
        "around" => {
            let msgs = sh.store.lock().unwrap().around(&chat, v["id"].as_str().unwrap_or(""), v["limit"].as_u64().unwrap_or(2000) as u32);
            reply(!msgs.is_empty(), json!({ "chat": chat, "messages": msgs }));
        }
        // What the user typed but didn't send, per chat; `ai`: a suggestion by the AI (`if_empty`: only
        // when nothing is typed there). An empty text removes it.
        "draft" => {
            let text = v["text"].as_str().unwrap_or("");
            let ai = v["ai"].as_bool() == Some(true);
            let st = sh.store.lock().unwrap();
            // `if_empty`: only without a text of the user's; `if_text`: only while it is still that text.
            let now = st.draft(&chat).map(|d| d.text.trim().to_string()).unwrap_or_default();
            let ok = (v["if_empty"].as_bool() != Some(true) || now.is_empty()) && v["if_text"].as_str().is_none_or(|t| t.trim() == now);
            if ok {
                st.set_draft(&chat, text, ai);
            }
            drop(st);
            reply(ok, json!({}));
            if ok {
                let from = serve::origin(&req).0;
                sh.emit(json!({ "ev": "draft", "chat": chat, "text": text, "ai": ai, "from": from }));
            }
        }
        // What the user set in Setup → Features; kept for starts without luneod.
        "options" => {
            let f = sh.dir.join(NO_RECEIPTS);
            let r = match v["receipts"].as_bool() {
                Some(false) => std::fs::create_dir_all(&sh.dir).and_then(|_| std::fs::write(&f, "")),
                Some(true) if f.exists() => std::fs::remove_file(&f),
                _ => Ok(()),
            };
            reply(r.is_ok(), json!({}));
        }
        "drafts" => {
            let d = sh.store.lock().unwrap().drafts();
            reply(true, json!({ "drafts": d }));
        }
        // luneod transcribed a voice message: kept with it, the chat view gets the message again.
        "transcript" => {
            let id = v["id"].as_str().unwrap_or("");
            let text = v["text"].as_str().unwrap_or("").trim();
            let ok = sh.store.lock().unwrap().set_transcript(&chat, id, text);
            reply(ok, json!({}));
            if let Some(m) = sh.store.lock().unwrap().message(&chat, id) {
                sh.emit(json!({ "ev": "msg_changed", "msg": m }));
            }
        }
        "thumb" => {
            let id = v["id"].as_str().unwrap_or("");
            match thumb(sh, &chat, id) {
                Some(p) => reply(true, json!({ "path": p, "id": id, "chat": chat })),
                None => reply(false, json!({ "error": "no thumbnail", "id": id, "chat": chat })),
            }
        }
        "quit" => return false,
        _ => reply(false, json!({ "error": "unknown command" })),
    }
    true
}

/// The demo with files: whatsapp-rust's session store is created like a real one (schema only, no
/// network), so the encryption covers both stores in tests.
async fn demo_session(sh: &Arc<Shared>) {
    if sh.crypt.lock().unwrap().prep.locked {
        return;
    }
    if let Err(e) = session_store(sh).await {
        eprintln!("luneo-wa: demo: {e}");
    }
}

/// An exit systemd answers by starting luneo-wa again.
const EXIT_RESTART: i32 = 75;

/// A locked store: asks the keyring every 30 s (never making a key); once it has the key that opens the
/// stores luneo-wa ends with EXIT_RESTART and systemd starts it again, which opens them. A key that doesn't
/// open them (keyring reset) keeps it waiting: only unlink or the old keyring helps then.
fn wait_for_key(sh: &Arc<Shared>) {
    if !sh.crypt.lock().unwrap().use_keyring {
        return;
    }
    let sh = sh.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            // Unlinked meanwhile: the stores are gone, a new link makes its own key.
            if !sh.crypt.lock().unwrap().prep.locked {
                return;
            }
            let d = sh.dir.clone();
            let fits = move || match crypt::keyring(false) {
                crypt::Keyring::Ready(k) => crypt::key_opens(&d, &k),
                _ => false,
            };
            if tokio::task::spawn_blocking(fits).await.unwrap_or(false) {
                eprintln!("luneo-wa: keyring has the store key, starting again");
                std::process::exit(EXIT_RESTART);
            }
        }
    });
}

fn default_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("luneo/whatsapp")
}

fn main() {
    let mut dir = default_dir();
    // 0: real, 1: demo linked, 2: demo that starts unlinked (link shows a fake code).
    let mut demo = 0;
    let mut stdio = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from).unwrap_or(dir),
            "--stdio" => stdio = true,
            "--demo" => demo = 1,
            "--demo-unlinked" => demo = 2,
            "--version" => {
                println!("luneo-wa {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => {
                eprintln!("usage: luneo-wa [--dir DIR] [--demo | --demo-unlinked] [--stdio]");
                std::process::exit(2);
            }
        }
    }
    // A guest shares HOME with the user: never the real account.
    if demo == 0 && std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0") {
        demo = if std::env::var_os("LUNEO_WA_DEMO_UNLINKED").is_some() { 2 } else { 1 };
    }
    let socket = match luneo_proto::apps::socket("luneo-wa") {
        _ if stdio => None,
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("luneo-wa: {e}");
            std::process::exit(1);
        }
    };
    // Keys and messages: only the user may read them.
    unsafe { libc::umask(0o077) };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("luneo-wa: {}: {e}", dir.display());
        std::process::exit(1);
    }
    // The real store is opened (and converted) once the runtime runs: open_stores.
    let store = Store::open(Path::new(":memory:")).expect("in-memory store");
    // `LUNEO_WA_DEMO_STORE=1`: the demo keeps its chats in files and keys them like the real store. It may ask
    // a keyring only inside a guest, whose session bus is its own: never the user's keyring.
    let demo_store = demo > 0 && std::env::var_os("LUNEO_WA_DEMO_STORE").is_some_and(|v| v != "0");
    let in_guest = std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0")
        && std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok_and(|a| a.contains("/luneo-wm-guest"));
    let use_keyring = demo == 0 || (demo_store && in_guest);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio");
    rt.block_on(async move {
        let (tx, mut rx) = mpsc::unbounded_channel::<serve::Line>();
        let sh = Arc::new(Shared {
            self_only: std::env::var_os("LUNEO_WA_SELF_ONLY").is_some_and(|v| v != "0"),
            dir: dir.clone(),
            store: Mutex::new(store),
            own: Mutex::new(Vec::new()),
            demo: demo > 0,
            out: tx,
            hist: Mutex::new((0, 0, 0)),
            crypt: Mutex::new(Crypt { use_keyring, demo_store, ..Default::default() }),
            asked_groups: Mutex::default(),
            refill: Mutex::default(),
            older: Mutex::default(),
        });
        let _ = SHARED.set(sh.clone());
        // The commands of every client (or of stdin), handled one after the other below.
        let (cmd_tx, mut cmds) = mpsc::unbounded_channel::<Value>();
        if let Some(path) = &socket {
            let hub = Arc::new(serve::Hub::default());
            if let Err(e) = serve::listen(path, hub.clone(), cmd_tx.clone()) {
                eprintln!("luneo-wa: {e}");
                std::process::exit(1);
            }
            let (me, heard) = hub.desk();
            desk::start(sh.clone(), cmd_tx.clone(), me, heard);
            tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    hub.route(line);
                }
            });
        } else {
            // One writer, so lines never interleave.
            tokio::spawn(async move {
                use std::io::Write;
                while let Some(line) = rx.recv().await {
                    let mut o = std::io::stdout().lock();
                    if writeln!(o, "{}", line.text).and_then(|_| o.flush()).is_err() {
                        std::process::exit(0);
                    }
                }
            });
            tokio::spawn(stdin_commands(sh.clone(), cmd_tx.clone()));
        }
        // Only the readers keep the queue open: stdin's end closes it.
        let _keep = socket.is_some().then_some(cmd_tx);
        let mut link = None;
        // A stored session connects at once; without one nothing touches the network until `link`.
        if demo > 0 {
            demo::phone(&sh);
        }
        if demo == 0 || (demo == 1 && demo_store) {
            open_stores(&sh).await;
            let c = sh.crypt.lock().unwrap();
            if demo == 0 && !c.on_disk && !c.prep.locked {
                eprintln!("luneo-wa: chats.db can't be opened");
                std::process::exit(1);
            }
        }
        let locked = sh.crypt.lock().unwrap().prep.locked;
        if locked {
            // Encrypted, but the keyring is locked or gone: nothing opens until it has the key again.
            sh.status("store_locked");
            wait_for_key(&sh);
        } else if demo == 1 {
            if demo_store {
                demo_session(&sh).await;
            }
            demo::seed(&sh);
            sh.status("connected");
        } else if demo == 2 {
            sh.status("unlinked");
        } else if dir.join("session.db").exists() {
            match start(&sh).await {
                Ok(l) => link = Some(l),
                Err(e) => eprintln!("luneo-wa: {e}"),
            }
            sh.status("connecting");
        } else {
            sh.status("unlinked");
        }
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
        let mut runner = Runner::default();
        loop {
            tokio::select! {
                v = cmds.recv() => match v {
                    Some(v) => match lane(v["cmd"].as_str().unwrap_or("")) {
                        Lane::Now => if !command(&sh, &mut link, v).await { break },
                        l => runner.run(&sh, &link, l, v),
                    },
                    // stdin ended.
                    None => break,
                },
                _ = term.recv() => break,
            }
        }
        // Sends already accepted still go out (bounded: a stuck upload doesn't keep the process).
        runner.drain(std::time::Duration::from_secs(15)).await;
        if let Some(l) = link.take() {
            let _ = l.handle.shutdown().await;
        }
        if let Some(p) = &socket {
            let _ = std::fs::remove_file(p);
        }
    });
}

/// Commands as JSON lines on stdin (`--stdio`).
async fn stdin_commands(sh: Arc<Shared>, tx: mpsc::UnboundedSender<Value>) {
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if l.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&l) {
            Ok(v) => {
                if tx.send(v).is_err() {
                    return;
                }
            }
            Err(_) => sh.emit(json!({ "ev": "reply", "ok": false, "error": "not JSON" })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> (Arc<Shared>, mpsc::UnboundedReceiver<serve::Line>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let sh = Shared {
            dir: PathBuf::from("/nonexistent"),
            store: Mutex::new(Store::open(Path::new(":memory:")).unwrap()),
            own: Mutex::new(Vec::new()),
            self_only: true,
            demo: false,
            out: tx,
            hist: Mutex::new((0, 0, 0)),
            crypt: Mutex::new(Crypt::default()),
            asked_groups: Mutex::default(),
            refill: Mutex::default(),
            older: Mutex::default(),
        };
        (Arc::new(sh), rx)
    }

    fn wmi(chat: &str, id: &str, ts: u64, mine: bool, m: wa::Message) -> wa::HistorySyncMsg {
        let mut k = wa::MessageKey::default();
        k.remote_jid = Some(chat.into());
        k.from_me = Some(mine);
        k.id = Some(id.into());
        let mut w = wa::WebMessageInfo::default();
        w.key = waproto::protobuf::MessageField::some(k);
        w.message = waproto::protobuf::MessageField::some(m);
        w.message_timestamp = Some(ts);
        let mut h = wa::HistorySyncMsg::default();
        h.message = waproto::protobuf::MessageField::some(w);
        h
    }

    #[test]
    fn history_import() {
        let (sh, mut rx) = shared();
        let chat = "4900000000010@s.whatsapp.net";
        let mut c = wa::Conversation::default();
        c.id = chat.into();
        c.unread_count = Some(1);
        c.pinned = Some(1);
        c.messages = vec![
            wmi(chat, "a", 100, false, wa::Message::text("hello")),
            wmi(chat, "b", 101, true, wa::Message::text("hi back")),
            wmi(chat, "c", 102, false, wa::Message::text("question?")),
        ];
        let mut p = wa::Pushname::default();
        p.id = Some(chat.into());
        p.pushname = Some("Sample".into());
        let mut hs = wa::HistorySync::default();
        hs.conversations = vec![c];
        hs.pushnames = vec![p];
        history(&sh, &hs);
        let chats = sh.store.lock().unwrap().chats(10, &[]);
        assert_eq!(chats.len(), 1);
        let ch = &chats[0];
        assert_eq!((ch.name.as_str(), ch.unread, ch.pinned, ch.preview.as_str()), ("Sample", 1, true, "question?"));
        assert_eq!(sh.store.lock().unwrap().messages(chat, 10, 0, None).len(), 3);
        let ev: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).map(|l| l.text).collect();
        assert!(ev.iter().any(|e| e.contains("\"history\"") && e.contains("\"messages\":3")), "{ev:?}");
    }

    #[test]
    fn messages_sent_again_bring_their_quotes() {
        let (sh, mut rx) = shared();
        let chat = "4900000000012@s.whatsapp.net";
        {
            let st = sh.store.lock().unwrap();
            for (id, ts, t) in [("a", 100, "asked"), ("b", 101, "answer"), ("c", 102, "later")] {
                apply(&st, chat, id, ts, false, chat, &wa::Message::text(t), 0, false);
            }
        }
        sh.refill.lock().unwrap().insert(chat.into(), (4, std::time::Instant::now()));
        let ctx = wacore::proto_helpers::build_quote_context("a", chat, &wa::Message::text("asked"));
        let mut c = wa::Conversation::default();
        c.id = chat.into();
        c.messages = vec![wmi(chat, "a", 100, false, wa::Message::text("asked")), wmi(chat, "b", 101, false, wa::Message::text_with_context("answer", ctx))];
        let mut hs = wa::HistorySync::default();
        hs.sync_type = wa::history_sync::HistorySyncType::ON_DEMAND;
        hs.conversations = vec![c];
        assert_eq!(history(&sh, &hs), vec![(chat.to_string(), 3)]);
        assert_eq!(sh.store.lock().unwrap().message(chat, "b").unwrap().quote.unwrap().text, "asked");
        assert_eq!(sh.store.lock().unwrap().messages(chat, 10, 0, None).len(), 3, "none twice");
        let ev: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).map(|l| l.text).collect();
        assert!(ev.iter().any(|e| e.contains("\"changed\"")) && !ev.iter().any(|e| e.contains("\"older\"")), "{ev:?}");
        // Only messages older than all stored ones, and nobody asked for those: done with this chat.
        let mut old = hs.clone();
        old.conversations[0].messages = vec![wmi(chat, "z", 5, false, wa::Message::text("z"))];
        sh.refill.lock().unwrap().insert(chat.into(), (4, std::time::Instant::now()));
        assert!(history(&sh, &old).is_empty() && sh.refill.lock().unwrap().is_empty());
        assert!(!std::iter::from_fn(|| rx.try_recv().ok()).any(|l| l.text.contains("\"older\"")));
        // Not waiting for any: an answer to `history` as before.
        history(&sh, &hs);
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|l| l.text.contains("\"older\"")));
    }

    #[test]
    fn effects_apply_to_stored_messages() {
        let (sh, _rx) = shared();
        let chat = "4900000000011@s.whatsapp.net";
        apply(&sh.store.lock().unwrap(), chat, "x", 5, false, chat, &wa::Message::text("orig"), 0, true);
        let mut r = wa::message::ReactionMessage::default();
        let mut k = wa::MessageKey::default();
        k.id = Some("x".into());
        r.key = waproto::protobuf::MessageField::some(k);
        r.text = Some("❤️".into());
        let mut m = wa::Message::default();
        m.reaction_message = waproto::protobuf::MessageField::some(r);
        assert!(apply(&sh.store.lock().unwrap(), chat, "y", 6, false, chat, &m, 0, true).is_some());
        let x = sh.store.lock().unwrap().message(chat, "x").unwrap();
        assert_eq!(x.reaction, "❤️");
        assert!(sh.store.lock().unwrap().message(chat, "y").is_none(), "a reaction is no message");
        assert_eq!(sh.store.lock().unwrap().chat(chat, &[]).unwrap().unread, 1);
    }

    #[test]
    fn file_names_stay_inside() {
        assert_eq!(safe("../../etc/passwd"), "etcpasswd");
        assert_eq!(safe("3EB0ABC123"), "3EB0ABC123");
    }
}
