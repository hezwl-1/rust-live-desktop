//! Typed UI events and the deterministic mock source for gameplay testing.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Reconstructed by matching DOM text; not verified platform metadata.
    DomInferred,
    /// Read from a protocol field using heuristic schema traversal.
    ProtocolObserved,
    /// Assigns page-wide like increments to audience members; not a real liker identity.
    AllocatedLike,
    Mock,
}

impl Provenance {
    pub fn label(self) -> &'static str {
        match self {
            Self::DomInferred => "DOM 推断",
            Self::ProtocolObserved => "协议直读",
            Self::AllocatedLike => "规则分配 · 非实名",
            Self::Mock => "模拟数据",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Comment { text: String },
    /// `gift_price` 是礼物目录里的单次钻石价格（`gift_price_known` 为 false 表示目录未收录，
    /// 此时 `gift_icon` 为空、价格不做推测）。
    Gift {
        gift: String,
        count: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gift_price: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gift_price_known: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gift_icon: Option<String>,
    },
    Like { count: u64 },
    Join,
    Follow,
}

impl EventKind {
    /// 构造礼物事件并从内置礼物目录补齐单次价格与图标（未收录的礼物价格标记为未知）。
    pub fn gift(gift: impl Into<String>, count: u64) -> Self {
        let gift = gift.into();
        match crate::gifts::lookup(&gift) {
            Some(info) => Self::Gift {
                gift, count,
                gift_price: Some(info.price),
                gift_price_known: Some(true),
                gift_icon: Some(info.emoji.clone()),
            },
            None => Self::Gift {
                gift, count,
                gift_price: None,
                gift_price_known: Some(false),
                gift_icon: None,
            },
        }
    }
    /// 该礼物事件的总价（单次价格 × 数量）；价格未知时为 None。
    pub fn gift_total_price(&self) -> Option<u64> {
        match self {
            Self::Gift { gift_price: Some(price), count, .. } => Some(price.saturating_mul(*count)),
            _ => None,
        }
    }
    /// 礼物事件的完整展示：`嘉年华 ×2 · 60000钻`；未知价格显示「价格未知」。
    pub fn gift_summary(&self) -> Option<String> {
        match self {
            Self::Gift { gift, count, gift_price, gift_icon, .. } => {
                let icon = gift_icon.as_deref().map_or_else(String::new, |e| format!("{e} "));
                Some(match gift_price {
                    Some(price) => format!("{icon}{gift} ×{count} · {}钻", price.saturating_mul(*count)),
                    None => format!("{icon}{gift} ×{count} · 价格未知"),
                })
            },
            _ => None,
        }
    }
}

impl EventKind {
    pub fn channel(&self) -> &'static str {
        match self { Self::Comment { .. } => "comment", Self::Gift { .. } => "gift", Self::Like { .. } => "like", Self::Join => "join", Self::Follow => "follow" }
    }
    pub fn detail(&self) -> String {
        match self {
            Self::Comment { text } => text.clone(),
            Self::Gift { gift, count, gift_price, .. } => match gift_price {
                Some(price) => format!("{gift} × {count} · {}钻", price.saturating_mul(*count)),
                None => format!("{gift} × {count} · 价格未知"),
            },
            Self::Like { count } => format!("× {count}"),
            Self::Join => "进入直播间".into(),
            Self::Follow => "关注了主播".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudienceEvent {
    pub seq: u64,
    pub source_seq: u64,
    #[serde(flatten)]
    pub kind: EventKind,
    pub name: String,
    pub avatar: Option<String>,
    pub ts: u64,
    pub provenance: Provenance,
    pub room: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub comment: u64,
    pub gift: u64,
    pub like: u64,
    pub join: u64,
    pub follow: u64,
    /// Allocated like items (not a claim about real viewers).
    pub allocated_like: u64,
    pub stats: u64,
    pub protocol_frames: u64,
    pub envelopes: u64,
    pub decode_errors: u64,
}

impl Counts {
    pub fn add(&mut self, kind: &EventKind, provenance: Provenance) {
        match kind {
            EventKind::Comment { .. } => self.comment += 1,
            EventKind::Gift { .. } => self.gift += 1,
            EventKind::Like { .. } if provenance == Provenance::AllocatedLike => self.allocated_like += 1,
            EventKind::Like { .. } => self.like += 1,
            EventKind::Join => self.join += 1,
            EventKind::Follow => self.follow += 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState { Stopped, Starting, Connected, LaunchingBrowser, Reconnecting, SwitchingRoom, Stopping }

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "已停止", Self::Starting => "正在启动", Self::Connected => "采集中",
            Self::LaunchingBrowser => "正在打开浏览器", Self::Reconnecting => "正在重连",
            Self::SwitchingRoom => "正在切房", Self::Stopping => "正在停止",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Update {
    State { state: RunState, message: String },
    Event(AudienceEvent),
    RoomInfo { room: String, title: Option<String>, anchor: Option<String>, anchor_avatar: Option<String> },
    Stats { people: u64, counts: Counts, room: String },
    Log { line: String, error: bool },
    /// All producing tasks must drop their `Update` senders before the UI treats shutdown as final.
    Closed,
}

#[derive(Clone)]
struct MockViewer { name: &'static str, avatar: Option<String> }
const MOCK_GIFTS: &[&str] = &["小心心", "玫瑰", "棒棒糖", "嘉年华", "跑车"];
const MOCK_COMMENTS: &[&str] = &["主播好", "这波操作可以", "666", "刚进来，什么情况", "前排"];

pub struct MockSource { pub interval_ms: u64, pub room: String, pub people: u64, rng: u64, next_source_seq: u64 }

impl MockSource {
    pub fn new(room: impl Into<String>, interval_ms: u64) -> Self {
        Self {
            interval_ms: interval_ms.max(10), room: room.into(), people: 128, rng: 0x4d595df4d0f33173,
            next_source_seq: 1,
        }
    }
    fn next(&mut self) -> u64 {
        // Small deterministic xorshift64*, independent of the platform's RNG.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545f4914f6cdd1d)
    }
    pub fn next_event(&mut self, seq: u64, now_ms: u64) -> AudienceEvent {
        let r = self.next();
        let viewer = MockViewer { name: ["小明同学", "阿强", "夜猫子", "奶茶三分糖", "星辰大海", "风一样的男子", "路人甲"][(r as usize) % 7], avatar: None };
        let pct = ((r >> 16) % 100) as u8;
        let count = 1 + ((r >> 28) % 8) as u64;
        let kind = if pct < 45 { EventKind::Comment { text: MOCK_COMMENTS[(r >> 32) as usize % MOCK_COMMENTS.len()].into() } }
            else if pct < 60 { EventKind::gift(MOCK_GIFTS[(r >> 32) as usize % MOCK_GIFTS.len()], count) }
            else if pct < 80 { EventKind::Like { count } }
            else if pct < 92 { self.people += 1; EventKind::Join }
            else { EventKind::Follow };
        let source_seq = self.next_source_seq;
        self.next_source_seq += 1;
        AudienceEvent { seq, source_seq, kind, name: viewer.name.into(), avatar: viewer.avatar, ts: now_ms, provenance: Provenance::Mock, room: self.room.clone() }
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[derive(Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default)]
    pub room: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub chrome_path: String,
    #[serde(default = "default_cdp_ports")]
    pub cdp_ports: String,
    /// "auto" | "own" | "attach"
    #[serde(default = "default_browser_mode")]
    pub browser_mode: String,
}
fn default_port() -> u16 { 8765 }
fn default_cdp_ports() -> String { "9223,9110,9222".into() }
fn default_browser_mode() -> String { "auto".into() }

impl Default for Preferences {
    fn default() -> Self {
        Self { room: String::new(), port: default_port(), chrome_path: String::new(), cdp_ports: default_cdp_ports(), browser_mode: default_browser_mode() }
    }
}

pub fn load_preferences(path: &std::path::Path) -> Preferences {
    let fallback = Preferences::default();
    let Ok(text) = std::fs::read_to_string(path) else { return fallback; };
    match serde_json::from_str(&text) {
        Ok(p) => p,
        Err(_) => fallback,
    }
}

pub fn mock_sample_events() -> Vec<AudienceEvent> {
    let room = "mock".to_string();
    let events = [
        EventKind::Comment { text: "主播好".into() },
        EventKind::gift("玫瑰", 3),
        EventKind::Like { count: 5 },
        EventKind::Join,
        EventKind::Follow,
    ];
    events.into_iter().enumerate().map(|(idx, kind)| AudienceEvent {
        seq: idx as u64, source_seq: idx as u64, kind, name: ["小明同学", "阿强", "夜猫子", "奶茶三分糖", "星辰大海"][idx].into(),
        avatar: None, ts: now_ms(), provenance: Provenance::Mock, room: room.clone(),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mock_has_no_duplicate_ids_and_all_types() {
        let mut mock = MockSource::new("mock", 20);
        let mut counts = Counts::default();
        let mut source_seqs = std::collections::HashSet::new();
        for seq in 1..=500 {
            let ev = mock.next_event(seq, 123);
            counts.add(&ev.kind, ev.provenance);
            assert_eq!(ev.seq, seq);
            assert!(source_seqs.insert(ev.source_seq));
        }
        assert!(counts.comment > 0 && counts.gift > 0 && counts.like > 0 && counts.join > 0 && counts.follow > 0);
    }
}
