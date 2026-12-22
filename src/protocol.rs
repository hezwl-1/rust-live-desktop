//! Generic protobuf traversal for the undocumented wire data in this framework.
//! This is best-effort decoding, not a maintained typed Douyin client schema.

use std::io::Read;
use flate2::read::GzDecoder;

const MAX_DEPTH: usize = 8;

#[derive(Clone, Debug)]
pub struct DecodedField {
    pub wire: u8,
    pub value: Value,
}

#[derive(Clone, Debug)]
pub enum Value { Int(u64), Bytes(Vec<u8>), Fixed }

pub type Fields = Vec<(u64, Vec<DecodedField>)>;

fn read_varint(buf: &[u8], index: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *buf.get(*index)?;
        *index += 1;
        result |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 { return Some(result); }
    }
    None
}

pub fn pb_decode(buf: &[u8]) -> Option<Fields> {
    let mut fields = Fields::new();
    let mut index = 0;
    while index < buf.len() {
        let tag = read_varint(buf, &mut index)?;
        let number = tag >> 3;
        let wire = (tag & 7) as u8;
        if number == 0 || number > u64::from(u32::MAX) { return None; }
        let value = match wire {
            0 => Value::Int(read_varint(buf, &mut index)?),
            2 => {
                let len = usize::try_from(read_varint(buf, &mut index)?).ok()?;
                let end = index.checked_add(len)?;
                let value = buf.get(index..end)?.to_vec();
                index = end;
                Value::Bytes(value)
            },
            1 | 5 => {
                let end = index.checked_add(if wire == 1 { 8 } else { 4 })?;
                buf.get(index..end)?;
                index = end;
                Value::Fixed
            },
            _ => return None,
        };
        if let Some((_, items)) = fields.iter_mut().find(|(n, _)| *n == number) {
            items.push(DecodedField { wire, value });
        } else {
            fields.push((number, vec![DecodedField { wire, value }]));
        }
    }
    Some(fields)
}

fn get<'a>(fields: &'a Fields, number: u64) -> Option<&'a DecodedField> {
    fields.iter().find(|(n, _)| *n == number).and_then(|(_, e)| e.first())
}

fn as_string(entry: Option<&DecodedField>) -> Option<String> {
    let Value::Bytes(bytes) = &entry?.value else { return None; };
    let s = std::str::from_utf8(bytes).ok()?;
    if s.chars().any(|c| c == '\u{FFFD}' || matches!(c, '\0'..='\u{0008}' | '\u{000E}'..='\u{001F}')) { return None; }
    Some(s.to_string())
}

fn varint(fields: &Fields, number: u64) -> Option<u64> {
    match get(fields, number)?.value { Value::Int(v) => Some(v), _ => None }
}

fn some_string(fields: &Fields, number: u64) -> Option<String> {
    as_string(get(fields, number)).filter(|s| !s.trim().is_empty())
}

/// Best-effort gift name lookup: field 2 is the gift display struct in the
/// observed WebcastGiftMessage layout; nested field 1 holds the Chinese name.
/// Some variants embed the name under field 15 or repeat the display struct
/// at field 1, so try the common locations before giving up.
fn gift_name_from(fields: &Fields) -> Option<String> {
    fn candidate_from_display(buf: &[u8]) -> Option<String> {
        let inner = pb_decode(buf)?;
        for number in [1, 2, 3, 4, 15] {
            if let Some(name) = some_string(&inner, number) { return Some(name); }
        }
        None
    }
    for number in [2, 15] {
        for (_, entries) in fields.iter().filter(|(n, _)| *n == number) {
            for entry in entries {
                if let Value::Bytes(buf) = &entry.value {
                    if let Some(name) = candidate_from_display(buf) { return Some(name); }
                }
            }
        }
    }
    // Flat variants sometimes put the room/gift label directly on the message.
    for number in [3, 4, 5, 15] {
        if let Some(name) = some_string(fields, number).filter(|s| s.chars().count() <= 30 && !s.contains("http")) {
            return Some(name);
        }
    }
    None
}

/// Best-effort gift quantity lookup: field 5 is the send count in the common
/// layout; some variants use field 6. The framework's fixture uses field 5.
fn gift_count_from(fields: &Fields) -> Option<u64> {
    varint(fields, 5).filter(|v| *v > 0).or_else(|| varint(fields, 6).filter(|v| *v > 0))
}

pub fn is_avatar_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) { return false; }
    let known_cdn = ["douyinpic", "byteimg", "pstatp"].iter().any(|n| lower.contains(n));
    let marker = ["avatar", "aweme-avatar", "tos-cn-avt", "user-avatar"].iter().any(|n| lower.contains(n));
    known_cdn && (marker || url.split('/').any(|segment| {
        let mut xs = segment.split(['x', 'X']);
        let dimensions = (|| { Some((xs.next()?.parse::<u32>().ok()?, xs.next()?.parse::<u32>().ok()?)) })();
        dimensions.is_some_and(|(w, h)| w > 0 && h > 0)
    }))
}

pub fn is_explicit_avatar_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    ["douyinpic", "byteimg", "pstatp"].iter().any(|n| lower.contains(n))
        && ["aweme-avatar", "tos-cn-avt", "user-avatar", "/avatar/"].iter().any(|n| lower.contains(n))
}

fn avatar_from_image(buf: &[u8]) -> Option<String> {
    let fields = pb_decode(buf)?;
    let mut fallback = None;
    for (_, entries) in fields {
        for entry in entries {
            let Some(s) = as_string(Some(&entry)) else { continue; };
            if is_explicit_avatar_url(&s) { return Some(s); }
            if fallback.is_none() && is_avatar_url(&s) { fallback = Some(s); }
        }
    }
    fallback
}

fn looks_like_nickname(s: &str) -> bool {
    (1..=30).contains(&s.chars().count()) && !s.contains("http:") && !s.contains("https:")
        && !(s.chars().all(|c| c.is_ascii_digit()))
}

fn collect_users_inner(buf: &[u8], depth: usize, out: &mut Vec<(String, Option<String>)>) {
    if buf.is_empty() || depth > MAX_DEPTH { return; }
    let Some(fields) = pb_decode(buf) else { return; };
    let nick = as_string(get(&fields, 3));
    if let Some(name) = nick.filter(|s| looks_like_nickname(s)) {
        let mut avatar = None;
        for number in [9, 10, 11, 6, 5, 4] {
            for entry in fields.iter().filter(|(n, _)| *n == number).flat_map(|(_, e)| e.iter()) {
                if let Value::Bytes(value) = &entry.value {
                    avatar = avatar_from_image(value);
                    if avatar.is_some() { break; }
                }
            }
            if avatar.is_some() { break; }
        }
        if avatar.is_some() || fields.len() >= 4 { out.push((name, avatar)); }
    }
    for (_, entries) in fields {
        for entry in entries {
            if let Value::Bytes(value) = entry.value {
                if value.len() > 2 { collect_users_inner(&value, depth + 1, out); }
            }
        }
    }
}

pub fn collect_users(buf: &[u8]) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    collect_users_inner(buf, 0, &mut out);
    out
}

fn each_inner(buf: &[u8], depth: usize, cb: &mut impl FnMut(String, Vec<u8>)) {
    if buf.is_empty() || depth > 6 { return; }
    let Some(fields) = pb_decode(buf) else { return; };
    let method = as_string(get(&fields, 1));
    let body = match get(&fields, 2).map(|e| &e.value) { Some(Value::Bytes(v)) => Some(v), _ => None };
    if let (Some(method), Some(body)) = (method, body) {
        if method.starts_with("Webcast") && method.ends_with("Message")
            && method[7..method.len() - 7].chars().all(|c| c.is_ascii_alphabetic()) {
            cb(method, body.clone());
            return;
        }
    }
    for (_, entries) in fields {
        for entry in entries {
            if let Value::Bytes(value) = entry.value {
                if value.len() > 2 { each_inner(&value, depth + 1, cb); }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Envelope {
    pub method: String,
    pub users: Vec<(String, Option<String>)>,
    pub count: Option<u64>,
    pub people: Option<u64>,
    /// Gift display name (best-effort, None when the payload is unrecognised).
    pub gift: Option<String>,
    /// Gift combo/send receipt identifier used to collapse repeated combo ticks.
    pub combo_id: Option<u64>,
    /// Chat message text (WebcastChatMessage field 3).
    pub text: Option<String>,
}

pub fn decode_live_frame(buf: &[u8]) -> Vec<Envelope> {
    if buf.is_empty() { return Vec::new(); }
    let mut chunks = Vec::new();
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == 0x1f && buf[i + 1] == 0x8b {
            let mut decoded = Vec::new();
            if GzDecoder::new(&buf[i..]).take(16 * 1024 * 1024).read_to_end(&mut decoded).is_ok()
                && !decoded.is_empty() { chunks.push(decoded); }
        }
    }
    if chunks.is_empty() { chunks.push(buf.to_vec()); }
    let mut result = Vec::new();
    for chunk in chunks {
        each_inner(&chunk, 0, &mut |method, body| {
            let users = collect_users(&body);
            let fields = pb_decode(&body);
            let count = if method == "WebcastLikeMessage" {
                fields.as_ref().and_then(|f| varint(f, 2).or(varint(f, 3))).or(Some(1))
            } else if method == "WebcastGiftMessage" {
                fields.as_ref().and_then(gift_count_from)
            } else { None };
            let people = if method == "WebcastRoomUserSeqMessage" {
                fields.as_ref().and_then(|f| varint(f, 2).or(varint(f, 3)))
            } else { None };
            let gift = if method == "WebcastGiftMessage" { fields.as_ref().and_then(gift_name_from) } else { None };
            let combo_id = if method == "WebcastGiftMessage" { fields.as_ref().and_then(|f| varint(f, 6).filter(|_| varint(f, 5).is_some())) } else { None };
            let text = if method == "WebcastChatMessage" { fields.as_ref().and_then(|f| some_string(f, 3)) } else { None };
            result.push(Envelope { method, users, count, people, gift, combo_id, text });
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    const AVATAR: &str = "https://p3.douyinpic.com/aweme-avatar/tos-cn-avt-0015_abc~c5_100x100.jpeg";
    fn varint_bytes(mut v: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 { b |= 0x80; }
            bytes.push(b);
            if v == 0 { break; }
        }
        bytes
    }
    fn num(n: u64, v: u64) -> Vec<u8> { [varint_bytes(n << 3), varint_bytes(v)].concat() }
    fn bytes(n: u64, data: &[u8]) -> Vec<u8> { [varint_bytes((n << 3) | 2), varint_bytes(data.len() as u64), data.to_vec()].concat() }
    fn string(n: u64, text: &str) -> Vec<u8> { bytes(n, text.as_bytes()) }
    fn sample(method: &str) -> Vec<u8> {
        let mut user = [num(1, 123456), string(3, "测试观众"), bytes(9, &string(1, AVATAR))].concat();
        user.extend(num(2, 1));
        let mut body = [bytes(1, &user), num(2, 7)].concat();
        body.extend(bytes(3, &[]));
        let env = [string(1, method), bytes(2, &body)].concat();
        bytes(1, &env)
    }
    #[test]
    fn pb_basic_fields_and_malformed() {
        let fields = pb_decode(&[num(1, 150), string(2, "hello")].concat()).unwrap();
        assert_eq!(varint(&fields, 1), Some(150));
        assert!(pb_decode(&[0x08, 0x80]).is_none());
        assert!(pb_decode(&[0x0a, 5, 0]).is_none());
    }
    #[test]
    fn envelope_users_and_counts() {
        for method in ["WebcastLikeMessage", "WebcastGiftMessage", "WebcastMemberMessage", "WebcastRoomUserSeqMessage"] {
            let samples = decode_live_frame(&sample(method));
            assert_eq!(samples.len(), 1);
            assert_eq!(samples[0].method, method);
            assert_eq!(samples[0].users[0], ("测试观众".into(), Some(AVATAR.into())));
            if method == "WebcastRoomUserSeqMessage" { assert_eq!(samples[0].people, Some(7)); }
            else if method == "WebcastGiftMessage" { assert_eq!(samples[0].count, None); }
            else if method == "WebcastLikeMessage" { assert_eq!(samples[0].count, Some(7)); }
            else { assert_eq!(samples[0].count, None); }
        }
    }
    #[test]
    fn gzip_and_urls() {
        assert!(is_avatar_url(AVATAR));
        assert!(is_explicit_avatar_url(AVATAR));
        assert!(!is_avatar_url("https://example.com/avatar.png"));
        assert!(!is_avatar_url("https://p3.douyinpic.com/obj/gift-icon.png"));
        let raw = sample("WebcastChatMessage");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw).unwrap();
        let encoded = encoder.finish().unwrap();
        assert_eq!(decode_live_frame(&encoded)[0].method, "WebcastChatMessage");
        assert!(decode_live_frame(&encoded[..17]).is_empty());
    }
    #[test]
    fn gift_display_combo_and_chat_text() {
        // Synthetic WebcastGiftMessage: user in field 1, gift display struct in field 2,
        // count in field 5, combo id in field 6.
        let user = [num(1, 4138), string(3, "礼物测试观众"), bytes(9, &string(1, AVATAR)), num(2, 1)].concat();
        let display = [string(1, "嘉年华"), string(2, "gift-id")].concat();
        let body = [bytes(1, &user), bytes(2, &display), num(5, 3), num(6, 777)].concat();        let frame = bytes(1, &[string(1, "WebcastGiftMessage"), bytes(2, &body)].concat());
        let decoded = decode_live_frame(&frame);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].users[0].0, "礼物测试观众");
        assert_eq!(decoded[0].gift.as_deref(), Some("嘉年华"));
        assert_eq!(decoded[0].count, Some(3));
        assert_eq!(decoded[0].combo_id, Some(777));

        // Chat body field 3 is the visible text.
        let chat = [bytes(1, &user), string(3, "主播好"), num(5, 1)].concat();
        let frame = bytes(1, &[string(1, "WebcastChatMessage"), bytes(2, &chat)].concat());
        let decoded = decode_live_frame(&frame);
        assert_eq!(decoded[0].text.as_deref(), Some("主播好"));
    }
}
