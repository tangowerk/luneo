//! What a WhatsApp message shows: kind, text, media facts. Built from the protobuf once, stored by `store`.

use wacore::proto_helpers::MessageExt;
use waproto::whatsapp as wa;

/// The message another one answers, as it was when it was quoted.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Quote {
    pub id: String,
    /// Who wrote it (JID).
    pub from: String,
    /// What it said, in one string (`preview`, all lines of a text).
    pub text: String,
}

/// Longest quoted text kept, in characters.
const QUOTE_MAX: usize = 300;

/// A message's visible content.
#[derive(Debug, Default, Clone)]
pub struct Body {
    /// text, image, video, voice, audio, document, sticker, location, contact, poll, other
    pub kind: &'static str,
    /// Text or caption (a document's file name when it has no caption).
    pub text: String,
    /// Length of voice/audio/video in seconds.
    pub secs: u32,
    /// Inline JPEG thumbnail of an image/video/sticker (WhatsApp sends it with the message).
    pub thumb: Option<Vec<u8>>,
    /// Size of an image/video in pixels.
    pub size: Option<(u32, u32)>,
    /// The message can be downloaded (`media` command).
    pub media: bool,
    /// It answers this message.
    pub quote: Option<Quote>,
}

/// What a message does to another one, instead of being shown itself.
pub enum Effect {
    /// Show it.
    Show(Body),
    /// Deleted for everyone: the message with this id.
    Revoke(String),
    /// Edited: the message with this id now reads this text.
    Edit(String, String),
    /// A reaction (emoji, empty = removed) to the message with this id.
    React(String, String),
    /// Nothing to show (receipts in disguise, key distribution, history notices …).
    Skip,
}

/// Classifies a message.
pub fn effect(m: &wa::Message) -> Effect {
    let m = m.get_base_message();
    if let Some(p) = m.protocol_message.as_option() {
        use wa::message::protocol_message::Type;
        let target = p.key.as_option().and_then(|k| k.id.clone()).unwrap_or_default();
        return match p.r#type.map(|t| t.into()) {
            Some(Type::REVOKE) if !target.is_empty() => Effect::Revoke(target),
            Some(Type::MESSAGE_EDIT) if !target.is_empty() => {
                let text = p.edited_message.as_option().map(|e| body(e).text).unwrap_or_default();
                Effect::Edit(target, text)
            }
            _ => Effect::Skip,
        };
    }
    if let Some(r) = m.reaction_message.as_option() {
        let target = r.key.as_option().and_then(|k| k.id.clone()).unwrap_or_default();
        if target.is_empty() {
            return Effect::Skip;
        }
        return Effect::React(target, r.text.clone().unwrap_or_default());
    }
    let b = Body { quote: quote(m), ..body(m) };
    if b.kind == "other" && b.text.is_empty() { Effect::Skip } else { Effect::Show(b) }
}

fn dims(w: Option<u32>, h: Option<u32>) -> Option<(u32, u32)> {
    Some((w?, h?)).filter(|(w, h)| *w > 0 && *h > 0)
}

/// The visible content of a (base) message.
pub fn body(m: &wa::Message) -> Body {
    let m = m.get_base_message();
    if let Some(t) = m.text_content() {
        return Body { kind: "text", text: t.to_string(), ..Default::default() };
    }
    let caption = m.get_caption().unwrap_or_default().to_string();
    if let Some(i) = m.image_message.as_option().or(m.instant_image_message.as_option()) {
        return Body {
            kind: "image",
            text: caption,
            thumb: i.jpeg_thumbnail.clone().map(|b| b.to_vec()),
            size: dims(i.width, i.height),
            media: true,
            ..Default::default()
        };
    }
    if let Some(v) = m.video_message.as_option().or(m.ptv_message.as_option()).or(m.instant_video_message.as_option()) {
        return Body {
            kind: "video",
            text: caption,
            secs: v.seconds.unwrap_or(0),
            thumb: v.jpeg_thumbnail.clone().map(|b| b.to_vec()),
            size: dims(v.width, v.height),
            media: true,
            ..Default::default()
        };
    }
    if let Some(a) = m.audio_message.as_option() {
        let kind = if a.ptt.unwrap_or(false) { "voice" } else { "audio" };
        return Body { kind, secs: a.seconds.unwrap_or(0), media: true, ..Default::default() };
    }
    if let Some(d) = m.document_message.as_option() {
        let name = d.file_name.clone().or(d.title.clone()).unwrap_or_default();
        let text = if caption.is_empty() { name } else { caption };
        return Body { kind: "document", text, media: true, ..Default::default() };
    }
    if let Some(s) = m.sticker_message.as_option() {
        return Body { kind: "sticker", thumb: s.png_thumbnail.clone().map(|b| b.to_vec()), media: true, ..Default::default() };
    }
    if let Some(l) = m.location_message.as_option() {
        let text = l.name.clone().or(l.address.clone()).unwrap_or_default();
        return Body { kind: "location", text, ..Default::default() };
    }
    if let Some(c) = m.contact_message.as_option() {
        return Body { kind: "contact", text: c.display_name.clone().unwrap_or_default(), ..Default::default() };
    }
    let poll = [&m.poll_creation_message, &m.poll_creation_message_v2, &m.poll_creation_message_v3]
        .into_iter()
        .find_map(|p| p.as_option());
    if let Some(p) = poll {
        return Body { kind: "poll", text: p.name.clone().unwrap_or_default(), ..Default::default() };
    }
    Body { kind: "other", ..Default::default() }
}

/// The message `m` answers.
pub fn quote(m: &wa::Message) -> Option<Quote> {
    let c = m.context_info()?;
    let id = c.stanza_id.clone().filter(|s| !s.is_empty())?;
    let b = body(c.quoted_message.as_option()?);
    Some(Quote { id, from: c.participant.clone().unwrap_or_default(), text: quote_text(b.kind, &b.text, b.secs) })
}

/// The quote in a stored protobuf.
pub fn quote_in(raw: &[u8]) -> Option<Quote> {
    use waproto::protobuf::Message as _;
    quote(&wa::Message::decode_from_slice(raw).ok()?)
}

/// What a quote of such a message says.
pub fn quote_text(kind: &str, text: &str, secs: u32) -> String {
    let s = if kind == "text" { text.trim().to_string() } else { preview(kind, text, secs) };
    if s.chars().count() > QUOTE_MAX { s.chars().take(QUOTE_MAX).chain(['…']).collect() } else { s }
}

/// Facts of a stored voice message or document: loudness over time, file size, pages.
pub fn facts(raw: &[u8]) -> (Vec<u8>, u64, u64) {
    use waproto::protobuf::Message as _;
    let Ok(m) = wa::Message::decode_from_slice(raw) else { return Default::default() };
    let m = m.get_base_message();
    if let Some(a) = m.audio_message.as_option() {
        return (a.waveform.clone().map(|w| w.to_vec()).unwrap_or_default(), 0, 0);
    }
    if let Some(d) = m.document_message.as_option() {
        return (Vec::new(), d.file_length.unwrap_or(0), d.page_count.unwrap_or(0) as u64);
    }
    Default::default()
}

/// One line for a chat list ("📷 Photo", "🎤 0:24", the text …).
pub fn preview(kind: &str, text: &str, secs: u32) -> String {
    let t = text.lines().next().unwrap_or("");
    let dur = format!("{}:{:02}", secs / 60, secs % 60);
    match kind {
        "text" => t.to_string(),
        "image" if t.is_empty() => "📷 Photo".into(),
        "image" => format!("📷 {t}"),
        "video" if t.is_empty() => format!("🎥 Video {dur}"),
        "video" => format!("🎥 {t}"),
        "voice" => format!("🎤 {dur}"),
        "audio" => format!("🎵 Audio {dur}"),
        "document" => format!("📄 {t}"),
        "sticker" => "Sticker".into(),
        "location" => format!("📍 {t}"),
        "contact" => format!("👤 {t}"),
        "poll" => format!("📊 {t}"),
        _ => t.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::proto_helpers::{MessageBuilderExt, build_quote_context};

    #[test]
    fn answers_carry_what_they_quote() {
        let ctx = build_quote_context("Q1", "4900000000001@s.whatsapp.net", &wa::Message::text("first\nsecond"));
        let Effect::Show(b) = effect(&wa::Message::text_with_context("yes", ctx)) else { panic!("not shown") };
        let q = b.quote.unwrap();
        assert_eq!((b.text.as_str(), q.id.as_str(), q.from.as_str()), ("yes", "Q1", "4900000000001@s.whatsapp.net"));
        assert_eq!(q.text, "first\nsecond");
        // Context without a quoted message (forwarded, mentions) is no quote.
        assert_eq!(quote(&wa::Message::text_with_context("hi", wa::ContextInfo::default())), None);
        assert_eq!(quote(&wa::Message::text("hi")), None);
        assert_eq!(quote_text("voice", "", 24), "🎤 0:24");
        assert_eq!(quote_text("text", &"ä".repeat(400), 0).chars().count(), 301);
    }
}
