//! `--demo`: invented chats and no network, for UI tests (a guest luneod runs luneo-wa this way, so it never
//! opens the user's real account). Sends are stored and other chats answer after two seconds.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::Shared;
use crate::body::Body;

pub const OWN: &str = "4900000000000@s.whatsapp.net";

fn text(t: &str) -> Body {
    Body { kind: "text", text: t.into(), ..Default::default() }
}

/// Fills the in-memory store with invented chats.
pub fn seed(sh: &Shared) {
    *sh.own.lock().unwrap() = vec![OWN.to_string()];
    let now = crate::now_s();
    let st = sh.store.lock().unwrap();
    *st.own.borrow_mut() = vec![OWN.to_string()];
    let people = [
        ("4900000000001@s.whatsapp.net", "Lena"),
        ("4900000000002@s.whatsapp.net", "Jonas"),
        ("4900000000003@s.whatsapp.net", "Werkstatt Becker"),
        ("4900000000004@s.whatsapp.net", "Sami"),
        ("4900000000005@s.whatsapp.net", "Hausverwaltung"),
        ("4900000000006@s.whatsapp.net", "Mia"),
        ("4900000000007@s.whatsapp.net", "Papa"),
        ("4900000000008@s.whatsapp.net", "Mara"),
    ];
    for (j, n) in people {
        st.set_name(j, n, 2);
    }
    let lena = people[0].0;
    st.put(lena, "l1", now - 86400 - 3600, false, lena, &text("Hey! Wie war die Woche?"), None, 0, false);
    st.put(lena, "l2", now - 86400 - 3000, true, "", &text("Lang 😅 aber gut. Bei dir?"), None, 3, false);
    st.put(lena, "l3", now - 900, false, lena, &Body { kind: "image", text: "Schau mal, der hat jetzt auch samstags auf".into(), media: true, size: Some((800, 600)), ..Default::default() }, None, 0, true);
    st.put(lena, "l4", now - 600, false, lena, &Body { kind: "voice", secs: 8, media: true, ..Default::default() }, None, 0, true);
    st.put(lena, "l5", now - 500, false, lena, &Body { kind: "video", secs: 6, media: true, size: Some((640, 360)), ..Default::default() }, None, 0, true);
    st.put(lena, "l5", now - 560, false, lena, &text("Kommst du morgen mit zum Markt? So gegen zehn? https://example.org/markt"), None, 0, true);

    let fam = "120363000000000001@g.us";
    st.chat_meta(fam, Some("Familie"), true);
    st.put(fam, "f1", now - 7200, false, people[6].0, &text("Seid ihr Sonntag da?"), None, 0, true);
    st.put(fam, "f2", now - 3700, false, people[6].0, &Body { kind: "image", text: "Fotos vom Wochenende".into(), media: true, ..Default::default() }, None, 0, true);
    st.react(fam, "f2", people[7].0, "❤️");
    st.put(fam, "f2b", now - 3650, false, people[6].0, &text("Tickets fürs Konzert: https://www.example.org/konzert/18234 und die Anfahrt www.example.com/weg"), None, 0, true);
    // Group senders known by their LID only (B-116): one the phone mapped to a contact (shows the contact's
    // name), one with a push name, one nobody knows (a neutral "Member XY", never the LID).
    let (lid_known, lid_pushed, lid_unknown) = ("201000000000001@lid", "201000000000002@lid", "201000000000003@lid");
    st.alias(lid_known, people[7].0);
    st.set_name(lid_pushed, "Tante Ruth", 1);
    st.put(fam, "f3", now - 3500, false, lid_known, &text("Ich bringe Kuchen mit"), None, 0, true);
    st.put(fam, "f4", now - 3400, false, lid_pushed, &text("Wir kommen gegen drei"), None, 0, true);
    st.put(fam, "f5", now - 3300, false, lid_unknown, &text("Wer holt Oma ab?"), None, 0, true);
    // Answers: to a text, a picture, and with a voice message.
    st.put(fam, "f6", now - 3200, true, "", &Body { quote: st.quote(fam, "f5"), ..text("Ich!") }, None, 3, false);
    st.put(fam, "f7", now - 3100, false, lid_pushed, &Body { quote: st.quote(fam, "f2"), ..text("Schöne Bilder, die nehme ich für das Album. Hast du noch mehr davon?") }, None, 0, true);
    st.put(fam, "f8", now - 3000, false, people[6].0, &Body { kind: "voice", secs: 5, media: true, quote: st.quote(fam, "f6"), ..Default::default() }, None, 0, true);

    let jonas = people[1].0;
    st.put(jonas, "j1", now - 5400, false, jonas, &text("Donnerstag 19 Uhr passt dir?"), None, 0, false);
    st.put(jonas, "j2", now - 5300, true, "", &text("Passt, bis Donnerstag"), None, 3, false);

    let run = "120363000000000002@g.us";
    st.chat_meta(run, Some("Laufgruppe Nord"), true);
    st.set_flags(run, Some(-1), None, None);
    for (i, (who, t)) in [(people[7].0, "Sonntag 9 Uhr am Park?"), (people[3].0, "Bin dabei"), (people[7].0, "Super, bis dann")].iter().enumerate() {
        st.put(run, &format!("r{i}"), now - 9000 + i as i64 * 60, false, who, &text(t), None, 0, true);
    }

    let shop = people[2].0;
    st.put(shop, "w1", now - 86400 * 2, false, shop, &Body { kind: "voice", secs: 24, media: true, ..Default::default() }, None, 0, false);
    st.put(shop, "w2", now - 86400 * 2 + 30, false, shop, &text("Ihr Wagen ist fertig, Sie können ihn ab 8 Uhr abholen."), None, 0, false);

    st.put(OWN, "s1", now - 86400 * 2, true, "", &text("Liste: Batterien, Kaffee, Kabel USB-C"), None, 1, false);
    st.set_flags(OWN, None, Some(true), None);

    let sami = people[3].0;
    st.put(sami, "m1", now - 86400 * 3, false, sami, &text("Haha ja genau 😄"), None, 0, false);
    let hv = people[4].0;
    st.put(hv, "h1", now - 86400 * 4, false, hv, &text("Ablesung Heizung am 15.12. zwischen 8 und 12 Uhr"), None, 0, false);
    // Documents for the viewer (a two-page PDF and a text file, made by `media`).
    st.put(hv, "h2", now - 86400 * 4 + 60, false, hv, &Body { kind: "document", text: "Ablesung-Termine.pdf".into(), media: true, ..Default::default() }, None, 0, false);
    st.put(hv, "h3", now - 86400 * 4 + 120, false, hv, &Body { kind: "document", text: "Hausordnung.txt".into(), media: true, ..Default::default() }, None, 0, false);
    st.put(hv, "h4", now - 86400 * 4 + 180, false, hv, &Body { kind: "document", text: "Mietvertrag.docx".into(), media: true, ..Default::default() }, None, 0, false);
    let mia = people[5].0;
    st.put(mia, "i1", now - 86400 * 5, true, "", &text("Danke dir!"), None, 3, false);
    // Lots of history in one chat, to scroll.
    for i in 0..120 {
        let mine = i % 3 == 0;
        st.put(mia, &format!("old{i}"), now - 86400 * 40 + i * 3600, mine, if mine { "" } else { mia }, &text(&format!("Ältere Nachricht Nummer {i}")), None, 3, false);
    }
}

/// The "phone": lines written to `phone-in` in the store directory arrive as messages the account
/// wrote on its phone, in the own chat (`text`) or another one (`chat<TAB>text`). Tests of the
/// control from the phone (M17c) use it; `in<TAB>chat<TAB>text` arrives from the contact instead.
/// The file is read and removed every 300 ms.
pub fn phone(sh: &Arc<Shared>) {
    let s = sh.clone();
    let path = sh.dir.join("phone-in");
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let _ = std::fs::remove_file(&path);
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                // `in<TAB>chat<TAB>text`: the contact wrote it (tests of reply drafts, M17b).
                let (mine, line) = match line.strip_prefix("in\t") {
                    Some(rest) => (false, rest),
                    None => (true, line),
                };
                let (chat, body) = line.split_once('\t').unwrap_or((OWN, line));
                let id = format!("phone{}", crate::now_s() * 1000 + rand_ms());
                s.store.lock().unwrap().put(chat, &id, crate::now_s(), mine, "", &text_body(body), None, 1, !mine);
                if let Some(m) = s.store.lock().unwrap().message(chat, &id) {
                    s.emit(json!({ "ev": "msg", "msg": m }));
                }
                s.emit_chat(chat);
            }
        }
    });
}

/// Handles a command in demo mode; None: not a demo-specific command.
pub fn command(sh: &Arc<Shared>, cmd: &str, v: &Value) -> Option<Value> {
    let chat = v["chat"].as_str().unwrap_or("").to_string();
    Some(match cmd {
        "link" => {
            let s = sh.clone();
            tokio::spawn(async move {
                s.emit(json!({ "ev": "qr", "code": "2@luneo-demo-pairing-code,not-a-real-one", "valid_s": 60 }));
                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                seed(&s);
                s.status("connected");
                s.emit(json!({ "ev": "chats_changed" }));
            });
            json!({ "ok": true })
        }
        "unlink" => {
            // Like a real unlink: nothing of the demo account stays.
            if let Ok(st) = crate::store::Store::open(std::path::Path::new(":memory:")) {
                *sh.store.lock().unwrap() = st;
            }
            sh.own.lock().unwrap().clear();
            *sh.hist.lock().unwrap() = (0, 0, 0);
            sh.status("unlinked");
            json!({ "ok": true })
        }
        "send" => {
            let text = v["text"].as_str().unwrap_or("").trim().to_string();
            if text.is_empty() {
                return Some(json!({ "ok": false, "error": "empty" }));
            }
            let quote = match crate::quoting(sh, &chat, v) {
                Ok((_, q)) => q,
                Err(e) => return Some(json!({ "ok": false, "error": e })),
            };
            let id = format!("demo{}", crate::now_s() * 1000 + rand_ms());
            let reply_id = id.clone();
            sh.store.lock().unwrap().put(&chat, &id, crate::now_s(), true, "", &Body { quote, ..text_body(&text) }, None, 1, false);
            if let Some(m) = sh.store.lock().unwrap().message(&chat, &id) {
                sh.emit(json!({ "ev": "msg", "msg": m }));
            }
            sh.emit_chat(&chat);
            if chat != OWN {
                let s = sh.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    let rid = format!("demo{}", crate::now_s() * 1000 + rand_ms());
                    let st = s.store.lock().unwrap();
                    let quote = st.quote(&chat, &id);
                    st.status(&chat, &[id], 3);
                    let b = Body { quote, ..text_body(&format!("(demo) Antwort auf: {text}")) };
                    st.put(&chat, &rid, crate::now_s(), false, &chat, &b, None, 0, true);
                    let m = st.message(&chat, &rid);
                    drop(st);
                    if let Some(m) = m {
                        s.emit(json!({ "ev": "msg", "msg": m }));
                    }
                    s.emit_chat(&chat);
                });
            }
            json!({ "ok": true, "id": reply_id })
        }
        "send_file" => {
            let path = std::path::PathBuf::from(v["path"].as_str().unwrap_or(""));
            let caption = v["caption"].as_str().unwrap_or("").trim().to_string();
            let p = match if v["voice"].as_bool() == Some(true) { crate::outgoing::prepare_voice(&path) } else { crate::outgoing::prepare(&path) } {
                Ok(p) => p,
                Err(e) => return Some(json!({ "ok": false, "error": e })),
            };
            // Test hook: what would go out (kind, type, size, thumbnail), never the content.
            let (w, h) = p.size.unwrap_or((0, 0));
            let thumb = p.thumb.as_ref().map_or(0, Vec::len);
            eprintln!("luneo-wa demo: send_file kind={} mime={} {w}x{h} bytes={} thumb={thumb} gif={}", p.kind, p.mime, p.data.len(), p.gif);
            let id = format!("demo{}", crate::now_s() * 1000 + rand_ms());
            let quote = match crate::quoting(sh, &chat, v) {
                Ok((_, q)) => q,
                Err(e) => return Some(json!({ "ok": false, "error": e })),
            };
            let cached = crate::stored_sent(sh, &chat, &id, &p, &caption, None, quote);
            if let Some(m) = sh.store.lock().unwrap().message(&chat, &id) {
                sh.emit(json!({ "ev": "msg", "msg": m }));
            }
            sh.emit_chat(&chat);
            json!({ "ok": true, "id": id, "path": cached, "kind": p.kind, "mime": p.mime, "width": w, "height": h, "thumb": thumb })
        }
        // C1 actions: what the real account would do, without the network.
        "react" | "revoke" | "delete" | "forward" => {
            let id = v["id"].as_str().unwrap_or("");
            let Some((from_me, _, _)) = sh.store.lock().unwrap().key(&chat, id) else {
                return Some(json!({ "ok": false, "error": "no such message" }));
            };
            eprintln!("luneo-wa demo: {cmd}");
            match cmd {
                "react" => {
                    let emoji = v["emoji"].as_str().unwrap_or("");
                    crate::acted(sh, &chat, |st| st.react(&chat, id, "", emoji));
                }
                "revoke" if !from_me => return Some(json!({ "ok": false, "error": "only own messages are deleted for everyone" })),
                "revoke" => crate::acted(sh, &chat, |st| st.revoke(&chat, id)),
                "delete" => crate::deleted(sh, &chat, id),
                _ => {
                    if let Err(e) = crate::forwardable(sh, &chat, id) {
                        return Some(json!({ "ok": false, "error": e }));
                    }
                    let mut sent = Vec::new();
                    for to in v["to"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                        let new = format!("demo{}", crate::now_s() * 1000 + rand_ms());
                        crate::forwarded(sh, &chat, id, to, &new);
                        sent.push(json!({ "chat": to, "id": new }));
                    }
                    return Some(json!({ "ok": true, "sent": sent }));
                }
            }
            json!({ "ok": true })
        }
        // The "phone" answers once per chat with 30 older messages, after that with none.
        "history" => {
            let Some((first, _, ts)) = sh.store.lock().unwrap().oldest(&chat) else {
                return Some(json!({ "ok": false, "error": "no stored message to start from" }));
            };
            let s = sh.clone();
            let c = chat.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let mut n = 0;
                if !first.starts_with("phone") {
                    let st = s.store.lock().unwrap();
                    for i in 0..30 {
                        let mine = i % 4 == 0;
                        let body = text(&format!("Vom Handy nachgeladen, Nummer {i}"));
                        st.put(&c, &format!("phone{i}"), ts - (30 - i) * 600, mine, if mine { "" } else { &c }, &body, None, 3, false);
                        n += 1;
                    }
                }
                s.emit(json!({ "ev": "older", "chat": c, "count": n }));
            });
            json!({ "ok": true, "chat": chat })
        }
        "read" => {
            sh.store.lock().unwrap().set_unread(&chat, 0);
            sh.emit_chat(&chat);
            json!({ "ok": true })
        }
        // Voice messages: spoken by espeak-ng when it is installed (to test transcription); images and
        // videos: ffmpeg test patterns (the video silent).
        "media" => {
            let id = v["id"].as_str().unwrap_or("");
            let kind = sh.store.lock().unwrap().message(&chat, id).map(|m| m.kind).unwrap_or_default();
            // Sent from this computer: the cached file.
            let mine = std::fs::read_dir(sh.dir.join("media")).ok().and_then(|d| {
                d.flatten().map(|e| e.path()).find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(&id.replace(|c: char| !c.is_ascii_alphanumeric(), "")))
            });
            if let Some(p) = mine {
                let mime = crate::outgoing::mime_of(p.extension().and_then(|e| e.to_str()).unwrap_or(""));
                return Some(json!({ "ok": true, "path": p, "mime": mime, "id": id, "chat": chat }));
            }
            if kind == "image" || kind == "video" {
                let name = id.replace(|c: char| !c.is_ascii_alphanumeric(), "");
                let (path, args): (_, Vec<&str>) = if kind == "image" {
                    (sh.dir.join(format!("demo-{name}.png")), vec!["-f", "lavfi", "-i", "testsrc2=size=1600x1200", "-frames:v", "1"])
                } else {
                    (
                        sh.dir.join(format!("demo-{name}.mp4")),
                        vec!["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-t", "6", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"],
                    )
                };
                // Into a temporary file first: luneod must never see a half-written one.
                let tmp = crate::tmp_beside(&path).with_extension(path.extension().and_then(|e| e.to_str()).unwrap_or("bin"));
                let ok = path.exists()
                    || (std::process::Command::new("ffmpeg").args(["-nostdin", "-loglevel", "error", "-y"]).args(&args).arg(&tmp).status().is_ok_and(|s| s.success())
                        && std::fs::rename(&tmp, &path).is_ok());
                let _ = std::fs::remove_file(&tmp);
                return Some(if ok {
                    json!({ "ok": true, "path": path, "mime": if kind == "image" { "image/png" } else { "video/mp4" }, "id": id, "chat": chat })
                } else {
                    json!({ "ok": false, "error": "demo: ffmpeg failed", "id": id, "chat": chat })
                });
            }
            if kind == "document" {
                let name = sh.store.lock().unwrap().message(&chat, id).map(|m| m.text).unwrap_or_default();
                let safe = id.replace(|c: char| !c.is_ascii_alphanumeric(), "");
                let (ext, bytes, mime) = if name.ends_with(".pdf") {
                    ("pdf", pdf(&["Ablesung Heizung", "", "Haus A: 15.12., 8-10 Uhr", "Haus B: 15.12., 10-12 Uhr"], &["Seite 2", "", "Bitte Zugang zu allen Heizkoerpern."]), "application/pdf")
                } else if name.ends_with(".txt") {
                    let t: String = (1..=60).map(|i| format!("{i}. Regel der Hausordnung: Ruhezeiten, Treppenhaus, Muell und Fahrraeder.\n")).collect();
                    ("txt", t.into_bytes(), "text/plain")
                } else {
                    ("bin", b"PK\x03\x04 demo".to_vec(), "application/vnd.openxmlformats-officedocument.wordprocessingml.document")
                };
                let path = sh.dir.join(format!("demo-{safe}.{ext}"));
                return Some(match std::fs::write(&path, bytes) {
                    Ok(()) => json!({ "ok": true, "path": path, "mime": mime, "id": id, "chat": chat }),
                    Err(e) => json!({ "ok": false, "error": e.to_string(), "id": id, "chat": chat }),
                });
            }
            let voice = kind == "voice";
            let path = sh.dir.join(format!("demo-{}.wav", id.replace(|c: char| !c.is_ascii_alphanumeric(), "")));
            let tmp = crate::tmp_beside(&path);
            let spoken = voice
                && std::process::Command::new("espeak-ng")
                    .args(["-v", "de", "-w"])
                    .arg(&tmp)
                    .arg("Ich bin gleich da, bring bitte Brot mit.")
                    .status()
                    .is_ok_and(|s| s.success())
                && std::fs::rename(&tmp, &path).is_ok();
            let _ = std::fs::remove_file(&tmp);
            if spoken {
                json!({ "ok": true, "path": path, "mime": "audio/wav", "id": id, "chat": chat })
            } else {
                json!({ "ok": false, "error": "demo: no media", "id": id, "chat": chat })
            }
        }
        _ => return None,
    })
}

/// A small PDF with one page per list of lines (Helvetica, ASCII only), for the viewer's document test.
fn pdf(pages: &[&str], more: &[&str]) -> Vec<u8> {
    let all = [pages, more];
    let n = all.len();
    let mut objs: Vec<String> = Vec::new();
    // 1 catalog, 2 pages, 3 font, then per page: page object and its content stream.
    objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    for (i, lines) in all.iter().enumerate() {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", 5 + 2 * i));
        let mut st = String::from("BT /F1 24 Tf 60 760 Td 30 TL");
        for l in lines.iter() {
            st.push_str(&format!(" ({}) Tj T*", l.replace('\\', "").replace('(', "").replace(')', "")));
        }
        st.push_str(" ET");
        objs.push(format!("<< /Length {} >>\nstream\n{st}\nendstream", st.len()));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn text_body(t: &str) -> Body {
    text(t)
}

fn rand_ms() -> i64 {
    // Unique within a run even for several ids in one millisecond.
    static N: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_millis() as i64) * 1000 + n % 1000
}
