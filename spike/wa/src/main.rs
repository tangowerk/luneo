//! WhatsApp spike (B-116): link as a device, load history, count what arrives.
//! Prints counts only, never message text, names or numbers.
//! Usage: spike-wa [--full]   (store: $XDG_STATE_HOME/luneo/whatsapp-spike/wa.db, QR as PNG next to it)

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use wacore::store::DevicePropsOverride;
use wacore::store::device::default_history_sync_config;
use waproto::whatsapp::device_props::PlatformType;
use whatsapp_rust::prelude::*;

#[derive(Default)]
struct Stats {
    hist_chunks: AtomicU64,
    hist_convs: AtomicU64,
    hist_msgs: AtomicU64,
    hist_bytes: AtomicU64,
    live_msgs: AtomicU64,
    live_from_me: AtomicU64,
    receipts: AtomicU64,
    presence: AtomicU64,
    other: AtomicU64,
    chats: Mutex<HashSet<String>>,
}

fn store_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/state"));
    base.join("luneo/whatsapp-spike")
}

fn t(start: Instant) -> String {
    format!("{:7.1}s", start.elapsed().as_secs_f64())
}

fn main() {
    let full = std::env::args().any(|a| a == "--full");
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let dir = store_dir();
    std::fs::create_dir_all(&dir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async move {
        let start = Instant::now();
        let st = Arc::new(Stats::default());
        let db = dir.join("wa.db");
        let store = SqliteStore::open(db.to_str().unwrap()).await.expect("sqlite");

        let mut props = DevicePropsOverride::new().with_os("luneo");
        props = if full {
            props.with_platform_type(PlatformType::UWP).with_require_full_sync(true).with_history_sync_config({
                let mut c = default_history_sync_config();
                c.full_sync_days_limit = Some(365);
                c.on_demand_ready = Some(true);
                c.complete_on_demand_ready = Some(true);
                c
            })
        } else {
            props.with_platform_type(PlatformType::Chrome)
        };

        let qr_png = dir.join("qr.png");
        let s = st.clone();
        let bot = Bot::builder()
            .with_backend(store)
            .with_device_props(props)
            .on_event(move |ev, _client| {
                let s = s.clone();
                let qr_png = qr_png.clone();
                async move {
                    match &*ev {
                        Event::PairingQrCode(q) => {
                            let ok = std::process::Command::new("qrencode")
                                .args(["-s", "10", "-m", "4", "-o"]).arg(&qr_png).arg(&q.code).status();
                            println!("{} QR ready ({:?} s valid): {} {:?}", t(start), q.timeout.as_secs(), qr_png.display(), ok.map(|s| s.success()));
                        }
                        Event::PairSuccess(_) => println!("{} paired", t(start)),
                        Event::PairError(_) => println!("{} pair error", t(start)),
                        Event::Connected(_) => println!("{} connected", t(start)),
                        Event::Disconnected(_) => println!("{} disconnected", t(start)),
                        Event::LoggedOut(_) => println!("{} LOGGED OUT", t(start)),
                        Event::OfflineSyncCompleted(_) => println!("{} offline sync completed", t(start)),
                        Event::HistorySync(h) => {
                            s.hist_chunks.fetch_add(1, Relaxed);
                            if let Some(hs) = h.get() {
                                let msgs: usize = hs.conversations.iter().map(|c| c.messages.len()).sum();
                                s.hist_convs.fetch_add(hs.conversations.len() as u64, Relaxed);
                                s.hist_msgs.fetch_add(msgs as u64, Relaxed);
                                let mut chats = s.chats.lock().unwrap();
                                for c in &hs.conversations {
                                    chats.insert(c.id.clone());
                                }
                                println!("{} history chunk type={:?} order={:?} progress={:?} convs={} msgs={} pushnames={} (distinct chats so far {})",
                                    t(start), hs.sync_type, hs.chunk_order, hs.progress, hs.conversations.len(), msgs, hs.pushnames.len(), chats.len());
                            }
                            s.hist_bytes.fetch_add(h.decompressed_size() as u64, Relaxed);
                        }
                        Event::Messages(b) => {
                            for m in b.messages.iter() {
                                s.live_msgs.fetch_add(1, Relaxed);
                                if m.info.source.is_from_me {
                                    s.live_from_me.fetch_add(1, Relaxed);
                                }
                            }
                        }
                        Event::Receipt(_) => { s.receipts.fetch_add(1, Relaxed); }
                        Event::Presence(_) | Event::ChatPresence(_) => { s.presence.fetch_add(1, Relaxed); }
                        _ => { s.other.fetch_add(1, Relaxed); }
                    }
                }
            })
            .build()
            .await
            .expect("bot");

        let client = bot.client();
        // Automatic presence shows the account online and silences the phone's notifications.
        client.set_presence_policy(whatsapp_rust::PresencePolicy::Manual);
        let h = bot.spawn();
        let s = st.clone();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        let mut usr1 = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1()).unwrap();
        let mut usr2 = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined2()).unwrap();
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = usr1.recv() => {}
                _ = usr2.recv() => {
                    // Only ever to the account's own chat ("Message yourself").
                    let Some(me) = client.pn() else { println!("not linked"); continue };
                    let me = me.to_non_ad();
                    use whatsapp_rust::proto_helpers::MessageBuilderExt;
                    let msg = waproto::whatsapp::Message::text("luneo spike: test message to myself");
                    let t0 = Instant::now();
                    let r = client.send(whatsapp_rust::SendRequest::new(&me, msg)).await;
                    println!("{} self-send: ok={} in {} ms", t(start), r.is_ok(), t0.elapsed().as_millis());
                    if let Err(e) = r { println!("  error kind: {}", format!("{e:?}").chars().take(120).collect::<String>()); }
                    continue;
                }
                _ = term.recv() => break,
                _ = tokio::signal::ctrl_c() => break,
            }
            println!("{} stats: hist chunks={} convs={} msgs={} bytes={} live={} (mine {}) receipts={} presence={} other={} linked={}",
                t(start), s.hist_chunks.load(Relaxed), s.hist_convs.load(Relaxed), s.hist_msgs.load(Relaxed), s.hist_bytes.load(Relaxed),
                s.live_msgs.load(Relaxed), s.live_from_me.load(Relaxed), s.receipts.load(Relaxed), s.presence.load(Relaxed), s.other.load(Relaxed),
                client.pn().is_some());
        }
        println!("{} stopping", t(start));
        let _ = h.shutdown().await;
    });
}
