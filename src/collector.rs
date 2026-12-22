//! Read-only collector: Rust handles CDP and protocol parsing; Chrome renders the live room.
//! Video is never decoded. The protocol decoder is a heuristic for this framework's fixtures/version.

use crate::events::{AudienceEvent, Counts, EventKind, Provenance, RunState, Update, now_ms};
use crate::parse::{allocate_likes, diff_new, is_junk_name, norm_key, parse_like};
use crate::protocol::{decode_live_frame, is_explicit_avatar_url};
use anyhow::{Context, Result, bail};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

pub fn valid_room(room: &str) -> bool {
    let room = room.trim();
    (1..=80).contains(&room.len()) && room.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// Accepts a raw room number or a live.douyin.com URL and returns the room slug.
/// `0` is the live home page (room chosen after login); an empty input also maps to `0`.
pub fn parse_room_input(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() { return Some("0".into()); }
    if text.contains("://") || text.starts_with("live.douyin.com") || text.starts_with("www.douyin.com") {
        let candidate = if text.starts_with("live.douyin.com") || text.starts_with("www.douyin.com") { format!("https://{text}") } else { text.to_string() };
        let url = url::Url::parse(&candidate).ok()?;
        if !matches!(url.host_str(), Some("live.douyin.com" | "www.douyin.com" | "v.douyin.com")) { return None; }
        let path_segment = url.path_segments().and_then(|mut parts| parts.find(|part| !part.is_empty()));
        if let Some(segment) = path_segment {
            let segment = segment.split('?').next().unwrap_or(segment);
            if valid_room(segment) { return Some(segment.to_string()); }
        }
        if let Some((_, value)) = url.query_pairs().find(|(key, _)| key == "room_id" || key == "roomId") {
            if valid_room(&value) { return Some(value.into_owned()); }
        }
        return None;
    }
    let cleaned = text.trim_matches(|c: char| c == '/' || c == ' ' || c == '\t');
    valid_room(cleaned).then(|| cleaned.to_string())
}

/// Finds Chrome or Edge from a user override, env var, or the usual Windows install paths.
/// Returns the first browser executable that exists, with its label for display.
pub fn detect_browser_label(override_path: Option<&Path>) -> Option<(PathBuf, &'static str)> {
    let path = detect_browser(override_path)?;
    let label = if path.to_string_lossy().to_lowercase().contains("msedge") { "Edge" } else { "Chrome" };
    Some((path, label))
}

pub fn sanitize_diagnostic(message: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| vec![
        (Regex::new(r"(?i)(?:https?|wss?)://\S+").unwrap(), "<endpoint>"),
        (Regex::new(r"(?i)\b(?:bearer\s+|token[=:]\s*)[^\s,;]+").unwrap(), "<redacted>"),
        (Regex::new(r"[A-Za-z0-9_-]{36,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}").unwrap(), "<redacted>"),
        (Regex::new(r"(?i)(access_token|session|secret)\s*[=:]\s*\S+").unwrap(), "<redacted>"),
    ]);
    let mut current = message.chars().take(1200).collect::<String>();
    for (pattern, replacement) in patterns { current = pattern.replace_all(&current, *replacement).into_owned(); }
    current
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserMode {
    /// Use a browser that already exposes a CDP port; launch our own only when none is found.
    Auto,
    /// Always launch our own isolated-profile browser on the configured port.
    LaunchOwn,
    /// Never launch; only attach to a browser already started with remote debugging.
    AttachOnly,
}

#[derive(Clone)]
pub struct Config {
    pub room: String,
    pub cdp_ports: Vec<u16>,
    pub chrome_path: Option<PathBuf>,
    pub launch_chrome: bool,
    pub browser_mode: BrowserMode,
    pub profile_root: PathBuf,
    pub poll_ms: u64,
    pub fixture_cdp_url: Option<String>,
}

pub fn profile_dir(app_dir: &Path) -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| app_dir.to_path_buf())
        .join("RustLiveDesktop").join("browser-profile")
}

impl Config {
    pub fn desktop(room: String, app_dir: &Path) -> Self {
        Self { room, cdp_ports: vec![9223, 9110, 9222], chrome_path: None, launch_chrome: true,
            browser_mode: BrowserMode::Auto, profile_root: profile_dir(app_dir), poll_ms: 160, fixture_cdp_url: None }
    }
    pub fn cache_file(&self) -> PathBuf { self.profile_root.join("avatar-cache.json") }
    pub fn room_file(&self) -> PathBuf { self.profile_root.join("room.txt") }
    pub fn room_url(&self) -> String {
        if self.room == "0" { "https://live.douyin.com/".into() } else { format!("https://live.douyin.com/{}", self.room) }
    }
}

pub fn load_avatar_cache(file: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(file).ok().and_then(|text| serde_json::from_str(&text).ok())
        .filter(|m: &HashMap<String, String>| m.len() <= 3000)
        .map(|m| m.into_iter().filter(|(k, v)| !k.is_empty() && v.starts_with("https://") && v.len() < 4096).collect())
        .unwrap_or_default()
}

pub fn detect_browser(override_path: Option<&Path>) -> Option<PathBuf> {
    override_path.filter(|p| p.is_file()).map(PathBuf::from)
        .or_else(|| std::env::var_os("RUST_LIVE_CHROME").map(PathBuf::from).filter(|p| p.is_file()))
        .or_else(|| {
            let mut paths = Vec::new();
            for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
                if let Some(base) = std::env::var_os(var) {
                    let base = PathBuf::from(base);
                    paths.push(base.join("Google/Chrome/Application/chrome.exe"));
                    paths.push(base.join("Microsoft/Edge/Application/msedge.exe"));
                }
            }
            paths.into_iter().find(|p| p.is_file())
        })
}

fn loopback_port_endpoint(url: &str, port: u16) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false; };
    parsed.scheme() == "ws" && parsed.port_or_known_default() == Some(port)
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && parsed.path().starts_with("/devtools/") && !parsed.path().contains("..") && parsed.query().is_none() && parsed.fragment().is_none()
        && parsed.username().is_empty() && parsed.password().is_none()
}

async fn select_target(config: &Config) -> Option<String> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(1200)).build().ok()?;
    for port in &config.cdp_ports {
        let request = client.get(format!("http://127.0.0.1:{port}/json/list")).timeout(Duration::from_millis(1500)).send();
        let Ok(response) = request.await else { continue; };
        if !response.status().is_success() { continue; }
        let Ok(Value::Array(pages)) = response.json::<Value>().await else { continue; };
        let valid: Vec<&Value> = pages.iter().filter(|page| page["type"] == "page"
            && page["webSocketDebuggerUrl"].as_str().is_some_and(|url| loopback_port_endpoint(url, *port))).collect();
        if config.room != "0" {
            let exact = valid.iter().find(|page| page["url"].as_str().is_some_and(|u| url::Url::parse(u).ok().is_some_and(|url| url.scheme() == "https" && url.host_str() == Some("live.douyin.com") && url.path() == format!("/{}", config.room))));
            if let Some(page) = exact { return page["webSocketDebuggerUrl"].as_str().map(str::to_owned); }
        }
        if let Some(page) = valid.iter().find(|page| page["url"].as_str().is_some_and(|u| url::Url::parse(u).ok().is_some_and(|url| url.scheme() == "https" && url.host_str() == Some("live.douyin.com")))) {
            return page["webSocketDebuggerUrl"].as_str().map(str::to_owned);
        }
    }
    None
}

async fn spawn_browser(config: &Config, browser: &Path) -> Result<tokio::process::Child> {
    let port = *config.cdp_ports.first().context("未配置调试端口")?;
    std::fs::create_dir_all(&config.profile_root)?;
    tokio::fs::write(config.room_file(), &config.room).await?;
    let mut command = tokio::process::Command::new(browser);
    command
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", config.profile_root.display()))
        .args(["--no-first-run", "--no-default-browser-check", "--new-window", "--remote-allow-origins=*"])
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(config.room_url())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn().context("无法启动 Chrome/Edge")
}

struct BrowserLaunch { child: tokio::process::Child }
impl BrowserLaunch {
    async fn terminate(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

struct RoomState {
    last_room_info: Option<(String, Option<String>, Option<String>, Option<String>)>,
    seen_lines: HashSet<String>,
    primed: bool,
    like_baseline: Option<u128>,
    roster: Vec<String>,
    roster_keys: HashSet<String>,
    last_protocol_like_at: Option<Instant>,
    cursor: usize,
    avatar_cache: HashMap<String, String>,
    saved_cache: bool,
    recent_events: HashMap<(String, String), Instant>,
    like_pending: HashMap<String, (String, u128)>,
    /// Last combo tick seen per (user, gift, combo id). Douyin repeats the
    /// same gift message as the combo counter climbs, so identical combo ids
    /// with a non-increasing count are dropped instead of double-counted.
    combos: HashMap<(String, String, Option<u64>), u64>,
    /// Gift events emitted by the DOM side within the recent window, keyed by
    /// (user, gift, count). Used to suppress a protocol copy of the same gift.
    dom_gifts: HashMap<(String, String, u64), Instant>,
    next_seq: u64,
}

impl RoomState {
    fn new(avatars: HashMap<String, String>) -> Self {
        Self { last_room_info: None, seen_lines: HashSet::new(), primed: false, like_baseline: None, roster: Vec::new(),
            roster_keys: HashSet::new(), last_protocol_like_at: None, cursor: 0, avatar_cache: avatars,
            saved_cache: true, recent_events: HashMap::new(), like_pending: HashMap::new(), combos: HashMap::new(),
            dom_gifts: HashMap::new(), next_seq: 1 }
    }
    fn clear_room(&mut self) {
        self.last_room_info = None;
        self.seen_lines.clear();
        self.primed = false;
        self.like_baseline = None;
        self.roster.clear();
        self.roster_keys.clear();
        self.like_pending.clear();
        self.combos.clear();
        self.dom_gifts.clear();
        self.last_protocol_like_at = None;
    }
    fn touch_roster(&mut self, name: &str) {
        let key = norm_key(name);
        if !key.is_empty() && self.roster_keys.insert(key) {
            self.roster.push(name.to_string());
            if self.roster.len() > 500 {
                for seen in self.roster.drain(..self.roster.len() - 500) { self.roster_keys.remove(&norm_key(&seen)); }
            }
        }
    }
    fn remember_avatar(&mut self, name: &str, url: &str) {
        let key = norm_key(name);
        if !key.is_empty() && url.starts_with("https://") && url.len() < 4096 && self.avatar_cache.get(&key).map(String::as_str) != Some(url) {
            if self.avatar_cache.len() >= 3000 && !self.avatar_cache.contains_key(&key) {
                if let Some(oldest) = self.avatar_cache.keys().next().cloned() { self.avatar_cache.remove(&oldest); }
            }
            self.avatar_cache.insert(key, url.into());
            self.saved_cache = false;
        }
    }
    fn reach_avatar(&mut self, name: &str, url: &str) {
        if is_explicit_avatar_url(url) && url.starts_with("https://") { self.remember_avatar(name, url); }
    }
    fn remember_event(&mut self, channel: Provenance, signature: String, now: Instant) -> bool {
        self.recent_events.retain(|_, when| now.saturating_duration_since(*when) < Duration::from_secs(15));
        if self.recent_events.len() > 2000 { self.recent_events.clear(); }
        let key = (format!("{channel:?}"), signature);
        if self.recent_events.get(&key).is_some_and(|when| now.saturating_duration_since(*when) < Duration::from_secs(3)) { return false; }
        self.recent_events.insert(key, now);
        true
    }
    fn emit(&mut self, sink: &EventSink, room: &str, source_seq: u64, kind: EventKind, name: &str, provenance: Provenance, now: u64) {
        self.emit_inner(sink, room, source_seq, kind, name, provenance, now, true);
    }
    fn emit_inner(&mut self, sink: &EventSink, room: &str, source_seq: u64, kind: EventKind, name: &str, provenance: Provenance, now: u64, dedup: bool) {
        if is_junk_name(name) { return; }
        let gift_signature = match &kind {
            EventKind::Gift { gift, count, .. } => Some(crate::parse::gift_signature(name, gift, *count)),
            _ => None,
        };
        let signature = match &gift_signature {
            Some(gift) => format!("{}|{}|{}", kind.channel(), norm_key(name), gift),
            None => format!("{}|{}|{}", kind.channel(), norm_key(name), kind.detail()),
        };
        if dedup && !self.remember_event(provenance, signature, Instant::now()) { return; }
        let event = AudienceEvent {
            seq: self.next_seq, source_seq, name: name.into(), avatar: self.avatar_cache.get(&norm_key(name)).cloned(),
            room: room.into(), kind, ts: now, provenance,
        };
        self.next_seq += 1;
        sink.publish(event);
    }
    fn remember_dom_gift(&mut self, player: &str, gift: &str, count: u64) {
        let now = Instant::now();
        self.dom_gifts.retain(|_, when| now.saturating_duration_since(*when) < Duration::from_secs(8));
        if self.dom_gifts.len() > 500 { self.dom_gifts.clear(); }
        self.dom_gifts.insert((norm_key(player), norm_key(gift), count), now);
    }
    fn dom_duplicate_gift(&self, player: &str, gift: &str, count: u64) -> bool {
        self.dom_gifts.get(&(norm_key(player), norm_key(gift), count))
            .is_some_and(|when| Instant::now().saturating_duration_since(*when) < Duration::from_secs(8))
    }
    /// Returns true if this gift is a fresh send (or a combo tick whose count
    /// increased). Repeats of the same combo id with the same total are skipped.
    fn accept_gift_combo(&mut self, player: &str, gift: &str, combo_id: Option<u64>, count: u64) -> bool {
        let key = (norm_key(player), norm_key(gift), combo_id);
        match self.combos.get(&key) {
            Some(previous) if *previous >= count => false,
            _ => {
                if self.combos.len() > 2000 { self.combos.clear(); }
                self.combos.insert(key, count);
                true
            }
        }
    }
    fn flush_likes(&mut self, sink: &EventSink, room: &str, now: u64) {
        let pending = std::mem::take(&mut self.like_pending);
        for (_, (name, count)) in pending {
            self.emit(sink, room, 0, EventKind::Like { count: u64::try_from(count).unwrap_or(u64::MAX) }, &name, Provenance::AllocatedLike, now);
        }
    }
    fn save_avatar_cache(&mut self, file: &Path) -> Result<()> {
        if self.saved_cache { return Ok(()); }
        if let Some(parent) = file.parent() { std::fs::create_dir_all(parent)?; }
        let payload = serde_json::to_vec(&self.avatar_cache)?;
        atomic_write(file, &payload)?;
        self.saved_cache = true;
        Ok(())
    }
}

fn atomic_write(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = file.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    if let Err(error) = std::fs::rename(&temporary, file) {
        #[cfg(windows)]
        {
            // std::fs::rename cannot replace an existing Windows file.
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                if let Err(error) = std::fs::remove_file(file) { let _ = std::fs::remove_file(temporary); return Err(error); }
                if let Err(error) = std::fs::rename(&temporary, file) { let _ = std::fs::remove_file(temporary); return Err(error); }
                return Ok(());
            }
        }
        let _ = std::fs::remove_file(temporary);
        return Err(error);
    }
    Ok(())
}

struct EventSink { ui: broadcast::Sender<Update>, ws: broadcast::Sender<Value>, counts: Arc<Mutex<Counts>> }
impl EventSink {
    fn publish(&self, event: AudienceEvent) {
        self.counts.lock().add(&event.kind, event.provenance);
        let _ = self.ui.send(Update::Event(event.clone()));
        let _ = self.ws.send(serde_json::to_value(&event).expect("event is serializable"));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedLine { Comment { name: String, text: String }, Gift { name: String, gift: String, count: u64 }, Join { name: String }, Follow { name: String } }

fn valid_name_prefix(name: &str) -> bool { !is_junk_name(name) && !name.contains(':') && !name.contains('：') }

fn valid_gift(raw: &str) -> Option<(String, u64)> {
    let grant = raw.strip_prefix('了').unwrap_or(raw).trim();
    let (prefix, number) = match grant.rsplit_once(|c| matches!(c, 'x' | 'X' | '×' | '*' | '✕' | '✖')) {
        Some((prefix, number)) => (prefix.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, 'x' | 'X' | '×' | '*' | '✕' | '✖')).trim(), number.trim().parse::<u64>().ok()?.max(1)),
        None => (grant, 1),
    };
    // 真实页面常把数量渲染成「嘉年华 ×20」或「嘉年华x20」；若上面拆分失败，再尝试拆尾部的数量后缀。
    let (prefix, number) = match prefix.rsplit_once(|c: char| matches!(c, 'x' | 'X' | '×' | '*' | '✕' | '✖')) {
        Some((before, tail)) if number == 1 && tail.trim().chars().all(|c| c.is_ascii_digit()) && !tail.trim().is_empty() => {
            (before.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, 'x' | 'X' | '×' | '*' | '✕' | '✖')).trim(), tail.trim().parse::<u64>().ok()?.max(1))
        },
        _ => (prefix, number),
    };
    let prefix = prefix.trim();
    (!prefix.is_empty() && prefix.chars().count() <= 20).then(|| (prefix.into(), number))
}

/// 解析一条弹幕行。先按原规则；失败时回退到「去空白 + 合并相邻文本节点」的紧凑形式，
/// 适配把「用户名 / 送出了 / 礼物名」拆成多个 span 渲染的真实页面。
fn parse_line(text: &str) -> Option<ParsedLine> {
    fn from_compact(compact: &str) -> Option<ParsedLine> {
        for marker in ["送出了", "送出", "送给主播", "赠送"] {
            if let Some(index) = compact.find(marker) {
                let name = compact[..index].trim_end_matches(|c: char| c == ':' || c == '：').trim();
                if let Some((gift, count)) = valid_gift(&compact[index + marker.len()..]).filter(|_| valid_name_prefix(name)) {
                    return Some(ParsedLine::Gift { name: name.into(), gift, count });
                }
            }
        }
        for suffix in ["关注了直播间", "关注了主播"] {
            if let Some(name) = compact.strip_suffix(suffix).filter(|n| valid_name_prefix(n)) {
                return Some(ParsedLine::Follow { name: (*name).into() });
            }
        }
        for suffix in ["加入了直播间", "加入直播间", "进入直播间", "进入了直播间", "来了"] {
            if let Some(name) = compact.strip_suffix(suffix).filter(|n| valid_name_prefix(n)) {
                return Some(ParsedLine::Join { name: (*name).into() });
            }
        }
        let colon = compact.find([':', '：'])?;
        let name = &compact[..colon];
        let body = compact[colon..].trim_start_matches([':', '：']);
        ((1..=30).contains(&name.chars().count()) && valid_name_prefix(name) && !body.is_empty())
            .then(|| ParsedLine::Comment { name: name.into(), text: body.into() })
    }
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let processed = compact.as_str();
    for marker in ["送出了", "送出"] {
        let Some(index) = processed.find(marker) else { continue; };
        let name = processed[..index].trim_end_matches(|c: char| c.is_whitespace() || c == ':' || c == '：').trim();
        if let Some((gift, count)) = valid_gift(&processed[index + marker.len()..]).filter(|_| valid_name_prefix(name)) {
            return Some(ParsedLine::Gift { name: name.into(), gift, count });
        }
    }
    for suffix in ["关注了直播间", "关注了主播"] {
        if let Some(name) = processed.strip_suffix(suffix).map(str::trim).filter(|n| valid_name_prefix(n)) {
            return Some(ParsedLine::Follow { name: name.into() });
        }
    }
    for suffix in ["加入了直播间", "加入直播间", "进入直播间", "进入了直播间", "来了"] {
        if let Some(name) = processed.strip_suffix(suffix).map(str::trim).filter(|n| valid_name_prefix(n)) {
            return Some(ParsedLine::Join { name: name.into() });
        }
    }
    let colon = processed.find([':', '：'])?;
    let name = &processed[..colon];
    let body = processed[colon..].trim_start_matches([':', '：']).trim();
    if (1..=30).contains(&name.chars().count()) && valid_name_prefix(name) && !body.is_empty() {
        return Some(ParsedLine::Comment { name: name.into(), text: body.into() });
    }
    // 回退：去掉所有空白和零宽字符后再匹配一次，兼容「用户名 送出了 嘉年华 x 2」这类被拆开的 DOM 文本。
    let tight: String = processed.chars().filter(|c| !c.is_whitespace() && !matches!(c, '\u{200B}' | '\u{200D}' | '\u{FEFF}')).collect();
    if tight.is_empty() { return None; }
    from_compact(&tight)
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DomSnapshot {
    #[serde(default)] title: Option<String>,
    #[serde(default)] anchor: Option<String>,
    #[serde(default)] anchor_avatar: Option<String>,
    #[serde(default)] lines: Vec<String>,
    #[serde(default)] avatars: Vec<AvatarEntry>,
    #[serde(default)] like_text: Option<String>,
}
#[derive(serde::Deserialize, Default)]
struct AvatarEntry { src: String, #[serde(default)] name: Option<String> }

fn handle_snapshot(state: &mut RoomState, snapshot: DomSnapshot, sink: &EventSink, room: &str, now_ms: u64) {
    let info = (
        room.to_string(),
        snapshot.title.as_ref().map(|s| s.chars().take(200).collect::<String>()),
        snapshot.anchor.as_ref().map(|s| s.chars().take(80).collect::<String>()),
        snapshot.anchor_avatar.as_ref().filter(|s| s.len() < 4096 && s.starts_with("https://") && is_explicit_avatar_url(s)).cloned(),
    );
    if state.last_room_info.as_ref() != Some(&info) {
        let _ = sink.ui.send(Update::RoomInfo {
            room: info.0.clone(), title: info.1.clone(), anchor: info.2.clone(), anchor_avatar: info.3.clone(),
        });
        state.last_room_info = Some(info);
    }
    for AvatarEntry { src, name } in &snapshot.avatars {
        if let Some(name) = name.as_ref() { state.reach_avatar(name, src); }
    }
    let fresh = diff_new(&mut state.seen_lines, &snapshot.lines, 4000);
  
    let like_total = snapshot.like_text.as_deref().and_then(parse_like).map(u128::from);
    if !state.primed {
        state.primed = true;
        for line in &fresh {
            let name = match parse_line(line) { Some(ParsedLine::Comment { name, .. } | ParsedLine::Gift { name, .. } | ParsedLine::Join { name } | ParsedLine::Follow { name }) => name, None => continue };
            state.touch_roster(&name);
        }
        state.like_baseline = like_total;
        return;
    }
    for line in fresh {
        let Some(parsed) = parse_line(&line) else { continue; };
        let (kind, name) = match parsed {
            ParsedLine::Comment { name, text } => (EventKind::Comment { text }, name),
            ParsedLine::Gift { name, gift, count } => (EventKind::gift(gift, count), name),
            ParsedLine::Join { name } => (EventKind::Join, name),
            ParsedLine::Follow { name } => (EventKind::Follow, name),
        };
                state.touch_roster(&name);
                if let EventKind::Gift { gift, count, .. } = &kind {
                    state.remember_dom_gift(&name, gift, *count);
                }
                state.emit(sink, room, 0, kind, &name, Provenance::DomInferred, now_ms);
    }
    if let Some(now_total) = like_total {
        match state.like_baseline {
            None => state.like_baseline = Some(now_total),
            Some(baseline) if now_total > baseline => {
                state.like_baseline = Some(now_total);
                if state.last_protocol_like_at.is_none_or(|when| when.elapsed() >= Duration::from_millis(1200)) {
                    for (name, count) in allocate_likes(u64::try_from(now_total - baseline).unwrap_or(u64::MAX), &state.roster, &mut state.cursor, 3) {
                        let entry = state.like_pending.entry(norm_key(&name)).or_insert((name, 0));
                        entry.1 = entry.1.saturating_add(u128::from(count));
                    }
                }
            },
            Some(baseline) => if now_total < baseline { state.like_baseline = Some(now_total); },
        }
    }
}



struct Collection { state: RoomState, sink: EventSink }
impl Collection {
    fn flush_likes(&mut self, room: &str, now: u64) {
        self.state.flush_likes(&self.sink, room, now);
    }
    fn apply_snapshot(&mut self, snapshot: DomSnapshot, room: &str, now: u64) {
        handle_snapshot(&mut self.state, snapshot, &self.sink, room, now);
    }
    fn on_envelope(&mut self, envelope: crate::protocol::Envelope, room: &str, now: u64) {
        let sink = &self.sink;
        let state = &mut self.state;
        for (name, avatar) in &envelope.users {
            if let Some(avatar) = avatar { state.reach_avatar(name, avatar); }
            if !is_junk_name(name) && state.roster_keys.contains(&norm_key(name)) { state.touch_roster(name); }
        }
        let first = envelope.users.iter().find(|(name, _)| !is_junk_name(name)).map(|(name, _)| name.as_str());
        match envelope.method.as_str() {
            "WebcastLikeMessage" => {
                state.last_protocol_like_at = Some(Instant::now());
                if let Some(name) = first { state.emit(sink, room, 0, EventKind::Like { count: envelope.count.unwrap_or(1).max(1) }, name, Provenance::ProtocolObserved, now); }
            }
            "WebcastGiftMessage" => {
                let Some(name) = first else { return; };
                let gift = crate::gifts::clean_gift_name(envelope.gift.as_deref().unwrap_or("礼物"));
                let count = envelope.count.unwrap_or(1).max(1);
                if !state.dom_duplicate_gift(name, &gift, count) && state.accept_gift_combo(name, &gift, envelope.combo_id, count) {
                    state.touch_roster(name);
                    state.emit_inner(sink, room, 0, EventKind::gift(gift, count), name, Provenance::ProtocolObserved, now, false);
                }
            },
            "WebcastChatMessage" => {
                if let (Some(name), Some(text)) = (first, envelope.text.clone()) {
                    if !text.trim().is_empty() {
                        state.emit(sink, room, 0, EventKind::Comment { text }, name, Provenance::ProtocolObserved, now);
                    }
                }
            },
            "WebcastMemberMessage" => if let Some(name) = first { state.emit(sink, room, 0, EventKind::Join, name, Provenance::ProtocolObserved, now); },
            "WebcastSocialMessage" => if let Some(name) = first { state.emit(sink, room, 0, EventKind::Follow, name, Provenance::ProtocolObserved, now); },
            "WebcastRoomUserSeqMessage" => if let Some(people) = envelope.people {
                let stats = *sink.counts.lock();
                let _ = sink.ui.send(Update::Stats { people, counts: stats, room: room.into() });
                let _ = sink.ws.send(json!({"type": "stats", "room": room, "people": people, "stats": stats}));
            },
            _ => {},
        }
    }
}

pub struct WsTransport {
    sender: mpsc::UnboundedSender<WsMessage>,
    replies: mpsc::UnboundedReceiver<Value>,
    deferred: std::collections::VecDeque<Value>,
    _io: tokio::task::JoinHandle<()>,
    _writer: tokio::task::JoinHandle<()>,
}

impl WsTransport {
    pub async fn connect(url: &str) -> Result<Self> {
        let (socket, _) = connect_async(url).await.context("无法连接调试通道")?;
            let (mut writer, mut reader) = socket.split();
        let (sender, mut outbox) = mpsc::unbounded_channel::<WsMessage>();
        let (reply_tx, replies) = mpsc::unbounded_channel::<Value>();
        let forward = tokio::spawn(async move {
            while let Some(message) = outbox.recv().await {
                if writer.send(message).await.is_err() { break; }
            }
            let _ = writer.close().await;
        });
        let receive = tokio::spawn(async move {
            while let Some(Ok(message)) = reader.next().await {
                match message {
                    WsMessage::Text(text) => if let Ok(value) = serde_json::from_str::<Value>(&text) { let _ = reply_tx.send(value); },
                    WsMessage::Close(_) => break,
                    _ => {},
                }
            }
        });
        Ok(Self { sender, replies, deferred: std::collections::VecDeque::new(), _io: receive, _writer: forward })
    }
}

pub enum StartMode { Real(Config), Mock { interval_ms: u64 } }
impl Clone for StartMode {
    fn clone(&self) -> Self {
        match self {
            Self::Real(config) => Self::Real(config.clone()),
            Self::Mock { interval_ms } => Self::Mock { interval_ms: *interval_ms },
        }
    }
}

pub struct CollectorHandle {
    stop: Option<oneshot::Sender<()>>,
    updates: broadcast::Receiver<Update>,
    events: broadcast::Sender<Value>,
    counts: Arc<Mutex<Counts>>,
    done: Option<oneshot::Receiver<()>>,
    mode: Arc<parking_lot::RwLock<Option<StartMode>>>,
    mock_inject: Option<mpsc::UnboundedSender<Vec<AudienceEvent>>>,
    pub room_tx: watch::Sender<String>,
}

impl CollectorHandle {
    pub fn mock(self: &Self) -> bool { matches!(*self.mode.read(), Some(StartMode::Mock { .. })) }
    pub fn inject_mock_samples(&self) -> bool {
        if !self.mock() { return false; }
        let Some(tx) = self.mock_inject.as_ref() else { return false; };
        let Some(mut samples) = Some(crate::events::mock_sample_events()) else { return false; };
        for (i, sample) in samples.iter_mut().enumerate() { sample.source_seq = 900_000 + i as u64; }
        tx.send(samples).is_ok()
    }
    pub fn switch_room(&self, room: &str) -> Result<bool> {
        if !self.mock() && !valid_room(room) { bail!("无效房间号"); }
        Ok(self.room_tx.send(room.trim().to_string()).is_ok())
    }
    pub fn stop_request(&mut self) { if let Some(stop) = self.stop.take() { let _ = stop.send(()); } }
    pub fn updates(&mut self) -> broadcast::Receiver<Update> {
        let fresh = self.updates.resubscribe();
        std::mem::replace(&mut self.updates, fresh)
    }
    pub fn events(&self) -> broadcast::Sender<Value> { self.events.clone() }
    pub fn counts(&self) -> Counts { *self.counts.lock() }
    pub async fn finished(mut self) { if let Some(done) = self.done.take() { let _ = done.await; } }

    pub async fn create_with_cdp_fixture(room: String, endpoint: String, directory: &Path) -> Result<Self> {
        let mut config = Config::desktop(room, directory);
        config.launch_chrome = false;
        config.cdp_ports.clear();
        config.fixture_cdp_url = Some(endpoint);
        config.poll_ms = 120;
        let (events, _) = broadcast::channel(256);
        Self::create(StartMode::Real(config), events).await
    }
    pub async fn create_with_cdp_fixture_and_events(room: String, endpoint: String, directory: &Path, events: broadcast::Sender<Value>) -> Result<Self> {
        let mut config = Config::desktop(room, directory);
        config.launch_chrome = false;
        config.cdp_ports.clear();
        config.fixture_cdp_url = Some(endpoint);
        config.poll_ms = 80;
        Self::create(StartMode::Real(config), events).await
    }
    pub async fn create(mode: StartMode, events: broadcast::Sender<Value>) -> Result<Self> {
        let is_mock = matches!(mode, StartMode::Mock { .. });
        let mode_for_handle = if is_mock { Some(mode.clone()) } else { None };
        let initial_room = match &mode { StartMode::Mock { .. } => "mock".into(), StartMode::Real(c) => c.room.clone() };
        let (ui, updates) = broadcast::channel(1024);
        let _startup_receiver = updates.resubscribe();
        // Keep one receiver subscribed during worker startup so its first updates
        // cannot be silently dropped; the original `updates` is retained by handle.
        let (stop_tx, stop_for_worker) = oneshot::channel::<()>();
        let (started_tx, started_rx) = oneshot::channel();
        let (room_tx, room_rx) = watch::channel(initial_room);
        let (done_tx, done_rx) = oneshot::channel();
        let counts = Arc::new(Mutex::new(Counts::default()));
        let (mock_inject, mock_rx) = if is_mock { let (tx, rx) = mpsc::unbounded_channel(); (Some(tx), Some(rx)) } else { (None, None) };
        let worker_updates = ui.clone();
        let worker_counts = counts.clone();
        let worker_events = events.clone();
        tokio::spawn(async move {
            let result = run_collector(mode, room_rx, stop_for_worker, worker_events, worker_counts, worker_updates.clone(), mock_rx, Some(started_tx)).await;
            if let Err(error) = &result {
                let _ = worker_updates.send(Update::Log { line: sanitize_diagnostic(&format!("{error:#}")), error: true });
            }
            let status = Update::State { state: RunState::Stopped, message: if result.is_err() { "采集已停止；请查看错误日志" } else { "采集已停止" }.into() };
            let _ = worker_updates.send(status);
            let _ = done_tx.send(());
            // Dropping worker_updates/worker_events closes both buses after queued updates become visible.
        });
        tokio::time::timeout(Duration::from_secs(15), started_rx).await
            .context("采集启动失败或超时；请查看是否有浏览器或端口占用")??;
        Ok(Self { stop: Some(stop_tx), updates, events, counts, done: Some(done_rx), mode: Arc::new(parking_lot::RwLock::new(mode_for_handle)), mock_inject, room_tx })
    }
}

fn apply_poll_reply(msg: &Value, serial: Option<&str>) -> Option<(DomSnapshot, String)> {
    if msg.get("error").is_some() { return None; }
    let room = serial?;
    let value = msg["result"]["result"]["value"].as_str()?;
    Some((serde_json::from_str(value).ok()?, room.to_string()))
}

fn flush_likes(collection: &mut Collection, room: &str, now: u64) {
    let sink = &collection.sink;
    collection.state.flush_likes(sink, room, now);
}

async fn send_command(writer: &mpsc::UnboundedSender<WsMessage>, id: u64, method: &str, params: Value, session: Option<&str>) -> Result<()> {
    let mut command = json!({"id": id, "method": method, "params": params});
    if let Some(session) = session { command["sessionId"] = Value::String(session.into()); }
    writer.send(WsMessage::Text(command.to_string().into())).context("CDP 发送通道关闭")
}

async fn next_reply(session: &mut WsTransport) -> Option<Value> {
    if let Some(value) = session.deferred.pop_front() { return Some(value); }
    session.replies.recv().await
}

async fn wait_reply(mut session: WsTransport, id: u64, stop: &mut watch::Receiver<bool>) -> Result<(Value, WsTransport)> {
        let wait = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let value = match session.replies.recv().await {
                    Some(value) => value,
                    None => return Err(anyhow::anyhow!("CDP 连接关闭")),
                };
                if value["id"].as_u64() != Some(id) {
                    session.deferred.push_back(value);
                    continue;
                }
                if let Some(error) = value.get("error") { bail!("CDP 拒绝 {}: {}", error["message"].as_str().unwrap_or("unknown"), error["code"]); }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
        });
        tokio::select! {
            _ = wait_closed(stop) => bail!("已停止"),
            result = wait => {
                let reply = result.map_err(|_| anyhow::anyhow!("CDP 响应超时"))??;
                Ok((reply, session))
            },
        }
}

async fn wait_closed(stop: &mut watch::Receiver<bool>) {
    if !*stop.borrow() { let _ = stop.wait_for(|closed| *closed).await; }
}

async fn run_cdp(mut session: WsTransport, config: &Config, collection: Arc<tokio::sync::Mutex<Collection>>, mut room_changes: watch::Receiver<String>, mut stop: watch::Receiver<bool>, ui: &broadcast::Sender<Update>, startup_ready: &mut Option<oneshot::Sender<()>>) -> Result<()> {
    let mut next_id = 1u64;
    for (method, params) in [
        ("Page.enable", json!({})), ("Runtime.enable", json!({})), ("Network.enable", json!({})),
        ("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true})),
    ] {
        let id = next_id;
        next_id += 1;
        send_command(&session.sender, id, method, params, None).await?;
        let (_, returned) = wait_reply(session, id, &mut stop).await?;
        session = returned;
    }
    let initial_room = room_changes.borrow_and_update().clone();
    let id = next_id;
    next_id += 1;
    send_command(&session.sender, id, "Page.navigate", json!({"url": format!("https://live.douyin.com/{initial_room}")}), None).await?;
    let (_, returned) = wait_reply(session, id, &mut stop).await?;
    session = returned;
    let mut serial = Some(initial_room);
    if let Some(ready) = startup_ready.take() { let _ = ready.send(()); }
    let _ = ui.send(Update::State { state: RunState::Connected, message: "已连接；先同步历史，再采集新事件".into() });

    let mut poll_interval = tokio::time::interval(Duration::from_millis(config.poll_ms.max(60)));
    poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll_interval.tick().await;
    let mut poll: Option<(u64, String, bool)> = None;
    let mut poll_error_reported_at: Option<Instant> = None;
    let mut flush_interval = tokio::time::interval(Duration::from_millis(300));
    flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    flush_interval.tick().await;
    loop {
        tokio::select! {
            biased;
            _ = wait_closed(&mut stop) => return Ok(()),
            changed = room_changes.changed() => {
                if changed.is_err() { return Ok(()); }
                let room = room_changes.borrow_and_update().clone();
                let _ = ui.send(Update::State { state: RunState::SwitchingRoom, message: room.clone() });
                if !valid_room(&room) || serial.as_deref() == Some(room.as_str()) { continue; }
                // Remember the room being left: the watch channel has already changed.
                let old_room = serial.clone().unwrap_or_else(|| room.clone());
                { let mut guard = collection.lock().await; guard.flush_likes(&old_room, now_ms()); guard.state.clear_room(); }
                poll = None;
                let id = next_id;
                next_id += 1;
                send_command(&session.sender, id, "Page.navigate", json!({"url": format!("https://live.douyin.com/{room}")}), None).await?;
                let (_, returned) = wait_reply(session, id, &mut stop).await?;
                session = returned;
                serial = Some(room);
                let _ = ui.send(Update::State { state: RunState::Connected, message: "已切到新房间，等待新事件".into() });
            }
            _ = poll_interval.tick(), if poll.is_none() && serial.is_some() => {
                let room = serial.as_ref().unwrap().clone();
                let id = next_id;
                next_id += 1;
                poll = Some((id, room, false));
                send_command(&session.sender, id, "Runtime.evaluate", json!({
                    "expression": format!("({})();", env!("COLLECT_SCRIPT_JS")), "returnByValue": true,
                }), None).await?;
            }
            _ = flush_interval.tick() => {
                let Some(room) = serial.as_ref() else { continue; };
                let room = room.clone();
                let mut guard = collection.lock().await;
                guard.flush_likes(&room, now_ms());
                if !guard.state.saved_cache { let _ = guard.state.save_avatar_cache(&config.cache_file()); }
                guard.sink.counts.lock().stats += 1;
                let counts = *guard.sink.counts.lock();
                let _ = ui.send(Update::Stats { people: 0, counts, room });
            }
            incoming = next_reply(&mut session) => {
                let Some(msg) = incoming else { bail!("CDP 连接关闭"); };
                if let Some((id, room, _)) = poll.as_ref() {
                    if *id == msg["id"].as_u64().unwrap_or(0) {
                        let id = *id;
                        let room = room.clone();
                        poll = None;
                        if let Some(err) = msg.get("error") {
                            if poll_error_reported_at.is_none_or(|when| when.elapsed() >= Duration::from_secs(8)) {
                                let _ = ui.send(Update::Log { line: format!("DOM 采集失败: {}", err["message"].as_str().unwrap_or("页面错误")), error: true });
                                poll_error_reported_at = Some(Instant::now());
                            }
                        } else if let Some((snapshot, reply_room)) = apply_poll_reply(&msg, serial.as_deref()) {
                            if id == msg["id"].as_u64().unwrap_or(0) && reply_room == room {
                                let mut guard = collection.lock().await;
                                guard.apply_snapshot(snapshot, &reply_room, now_ms());
                                let counts = *guard.sink.counts.lock();
                                let _ = ui.send(Update::Stats { people: 0, counts, room: reply_room });
                            }
                        }
                        continue;
                    }
                }
                process_cdp_message(&msg, &mut next_id, &session.sender, &collection, serial.as_deref(), now_ms()).await?;
            }
        }
    }
}

async fn process_cdp_message(msg: &Value, next_id: &mut u64, sender: &mpsc::UnboundedSender<WsMessage>, collection: &Arc<tokio::sync::Mutex<Collection>>, room: Option<&str>, now: u64) -> Result<()> {
    let Some(room) = room else { return Ok(()); };
    if msg["method"] == "Target.attachedToTarget" {
        // Session targets are enabled lazily after attach; do not drop frames while waiting.
        if let Some(session_id) = msg["params"]["sessionId"].as_str() {
            let id = *next_id;
            *next_id += 1;
            send_command(sender, id, "Network.enable", json!({}), Some(session_id)).await?;
        }
    } else if msg["method"] == "Network.webSocketFrameReceived" && msg["params"]["response"]["opcode"] == 2 {
        let Some(encoded) = msg["params"]["response"]["payloadData"].as_str() else { return Ok(()); };
        let mut guard = collection.lock().await;
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            guard.sink.counts.lock().decode_errors += 1;
            return Ok(());
        };
        let envelopes = decode_live_frame(&bytes);
        guard.sink.counts.lock().protocol_frames += 1;
        guard.sink.counts.lock().envelopes += envelopes.len() as u64;
        for envelope in envelopes { guard.on_envelope(envelope, room, now); }
    }
    Ok(())
}

async fn collect_session(config: &Config, collection: Arc<tokio::sync::Mutex<Collection>>, stop: &mut watch::Receiver<bool>, room_changes: &mut watch::Receiver<String>, ui: &broadcast::Sender<Update>, launch: &mut Option<BrowserLaunch>, ready: &mut Option<oneshot::Sender<()>>) -> Result<()> {
    let mut last_error: Option<String> = None;
    let mut launch_attempted = launch.is_some();
    while !*stop.borrow() {
        let _ = ui.send(Update::State { state: RunState::Reconnecting, message: "查找本机直播间窗口…".into() });
        let maybe_endpoint = if let Some(url) = &config.fixture_cdp_url { Some(url.clone()) } else {
            let mut found = select_target(config).await;
            let should_launch = found.is_none() && !launch_attempted && config.launch_chrome && config.browser_mode != BrowserMode::AttachOnly;
            if should_launch {
                let Some(exe) = detect_browser(config.chrome_path.as_deref()) else {
                    if config.browser_mode == BrowserMode::LaunchOwn { bail!("未找到 Chrome/Edge，请安装，或在高级设置里指定浏览器路径"); }
                    bail!("找不到已开启调试端口的 Chrome/Edge；自动启动失败：未找到浏览器");
                };
                let _ = ui.send(Update::State { state: RunState::LaunchingBrowser, message: "独立浏览器配置正在打开，请在该窗口内登录抖音；登录后回到此处等待采集".into() });
                let child = spawn_browser(config, &exe).await?;
                let pid = child.id().unwrap_or(0);
                *launch = Some(BrowserLaunch { child });
                launch_attempted = true;
                let _ = ui.send(Update::Log { line: format!("已启动独立浏览器（PID {pid}，首次使用需在浏览器内登录抖音）"), error: false });
                for _ in 0..50 {
                    if *stop.borrow() { return Ok(()); }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    found = select_target(config).await;
                    if found.is_some() { break; }
                }
                if found.is_none() {
                    if let Some(browser) = launch.as_mut() { browser.terminate().await; }
                    *launch = None;
                    bail!("浏览器已打开但没有进入直播间页面；请确认登录/网络正常，或改用其他模式（高级设置）后重试");
                }
            }
            found
        };
        let Some(endpoint) = maybe_endpoint else {
            let hint = match config.browser_mode {
                BrowserMode::AttachOnly => "未找到已开启调试端口的浏览器。请先关闭全部浏览器，再用桌面端「开始」自动启动，或改用高级设置里的「自动/专用浏览器」",
                BrowserMode::LaunchOwn => "专用浏览器未找到可挂接的直播间页面；请确认浏览器路径正确并已登录",
                BrowserMode::Auto => "没有找到可挂接的直播间页面；请点击开始后按提示自动打开专用浏览器",
            };
            bail!("{hint}");
        };
        let transport = match WsTransport::connect(&endpoint).await {
            // DEBUG
            Ok(connection) => connection,
            Err(error) => {
                let message = sanitize_diagnostic(&format!("{error:#}"));
                if last_error.as_ref() != Some(&message) { let _ = ui.send(Update::Log { line: message.clone(), error: true }); last_error = Some(message); }
                tokio::select! { _ = wait_closed(stop) => return Ok(()), _ = tokio::time::sleep(Duration::from_secs(3)) => {}, }
                continue;
            }
        };
        last_error = None;
        let mut startup_ready = ready.take();
        let result = run_cdp(transport, config, collection.clone(), room_changes.clone(), stop.clone(), ui, &mut startup_ready).await;
        if let Some(sender) = startup_ready {
            // A failed connection must release the caller to read the error instead of hanging startup.
            let _ = sender.send(());
        }
        if *stop.borrow() { return Ok(()); }
        let message = sanitize_diagnostic(&result.err().map_or_else(|| "调试会话断开".into(), |error| format!("{error:#}")));
        if last_error.as_ref() != Some(&message) { let _ = ui.send(Update::Log { line: format!("连接中断，稍后重连: {message}"), error: true }); last_error = Some(message); }
        let room = room_changes.borrow_and_update().clone();
        let mut guard = collection.lock().await;
        guard.state.clear_room();
        flush_likes(&mut guard, &room, now_ms());
        let _ = guard.state.save_avatar_cache(&config.cache_file());
        drop(guard);
        tokio::select! { _ = wait_closed(stop) => return Ok(()), _ = tokio::time::sleep(Duration::from_secs(2)) => {}, }
    }
    Ok(())
}

async fn run_collector(mode: StartMode, room_rx: watch::Receiver<String>, stop: oneshot::Receiver<()>, events: broadcast::Sender<Value>, counts: Arc<Mutex<Counts>>, ui: broadcast::Sender<Update>, mock_inject: Option<mpsc::UnboundedReceiver<Vec<AudienceEvent>>>, mut session_ready: Option<oneshot::Sender<()>>) -> Result<()> {
    let (stop_watch_tx, stop_watch) = watch::channel(false);
    tokio::spawn(async move {
        if stop.await.is_ok() { let _ = stop_watch_tx.send(true); }
    });
    match mode {
        StartMode::Mock { interval_ms } => {
            let mut stop = stop_watch;
            let sink = EventSink { ui, ws: events, counts };
            let mut source = crate::events::MockSource::new("mock", interval_ms);
            let mut seq = 1_u64;
            let mut tick = tokio::time::interval(Duration::from_millis(source.interval_ms));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            let _ = sink.ui.send(Update::State { state: RunState::Connected, message: "模拟模式已启动；此数据不连接抖音".into() });
            for mut sample in crate::events::mock_sample_events() {
                sample.seq = seq; sample.source_seq = seq; sample.ts = now_ms(); seq += 1;
                sink.publish(sample);
            }
            let _ = sink.ui.send(Update::Stats { people: source.people, counts: *sink.counts.lock(), room: "mock".into() });
            if let Some(ready) = session_ready.take() { let _ = ready.send(()); }
            let mut injected = mock_inject;
            loop {
                tokio::select! {
                    _ = wait_closed(&mut stop) => { if let Some(ready) = session_ready.take() { let _ = ready.send(()); } break; },
                    batch = async { if let Some(rx) = injected.as_mut() { rx.recv().await } else { std::future::pending().await } } => {
                        let Some(samples) = batch else { break; };
                        for mut sample in samples {
                            sample.seq = seq; sample.source_seq = seq + 1_000_000; sample.ts = now_ms(); sample.room = "mock".into(); seq += 1;
                            sink.publish(sample);
                        }
                        let _ = sink.ui.send(Update::Stats { people: source.people, counts: *sink.counts.lock(), room: "mock".into() });
                    },
                    _ = tick.tick() => {
                        let event = source.next_event(seq, now_ms()); seq += 1;
                        sink.publish(event);
                        let _ = sink.ui.send(Update::Stats { people: source.people, counts: *sink.counts.lock(), room: "mock".into() });
                    },
                }
            }
            Ok(())
        },
        StartMode::Real(config) => {
            let collection = Arc::new(tokio::sync::Mutex::new(Collection {
                state: RoomState::new(load_avatar_cache(&config.cache_file())),
                sink: EventSink { ui: ui.clone(), ws: events, counts },
            }));
            let mut launch: Option<BrowserLaunch> = None;
        let mut room_rx = room_rx;
        let mut stop = stop_watch;
        let mut ready = session_ready.take();
        let result = collect_session(&config, collection.clone(), &mut stop, &mut room_rx, &ui, &mut launch, &mut ready).await;
            if let Some(sender) = ready.take() { let _ = sender.send(()); }
            {
                let mut guard = collection.lock().await;
                let room = room_rx.borrow().clone();
                guard.flush_likes(&room, now_ms());
                guard.state.saved_cache = false;
                let _ = guard.state.save_avatar_cache(&config.cache_file());
            }
            if let Some(mut process) = launch { process.terminate().await; }
            result
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_parse_and_no_system_messages() {
        assert_eq!(parse_line("小明：主播好"), Some(ParsedLine::Comment { name: "小明".into(), text: "主播好".into() }));
        assert_eq!(parse_line("小明：送出 玫瑰 x3"), Some(ParsedLine::Gift { name: "小明".into(), gift: "玫瑰".into(), count: 3 }));
        assert_eq!(parse_line("小明 送出了嘉年华"), Some(ParsedLine::Gift { name: "小明".into(), gift: "嘉年华".into(), count: 1 }));
        assert_eq!(parse_line("丙 送出了 嘉年华 ×2"), Some(ParsedLine::Gift { name: "丙".into(), gift: "嘉年华".into(), count: 2 }));
        assert_eq!(parse_line("丙 送出了 玫瑰x10"), Some(ParsedLine::Gift { name: "丙".into(), gift: "玫瑰".into(), count: 10 }));
        assert_eq!(parse_line("丁 送出 小心心 x1"), Some(ParsedLine::Gift { name: "丁".into(), gift: "小心心".into(), count: 1 }));
        assert_eq!(parse_line("戊 送 嘉年华 ×3"), None);        assert_eq!(parse_line("小明 关注了主播"), Some(ParsedLine::Follow { name: "小明".into() }));
        assert_eq!(parse_line("小明 进入直播间"), Some(ParsedLine::Join { name: "小明".into() }));
        assert_eq!(parse_line("欢迎来到直播间：理性消费"), None);
        assert_eq!(parse_line("没有冒号"), None);
    }
    #[test]
    fn protocol_gift_combo_and_dom_cross_dedup() {
        let (events, _) = broadcast::channel(16);
        let (ui, _) = broadcast::channel(16);
        let sink = EventSink { ui, ws: events, counts: Arc::new(Mutex::new(Counts::default())) };
        let mut collection = Collection { state: RoomState::new(HashMap::new()), sink };
        // 通过 decode_live_frame 走一遍真实帧解码路径（gift 名/数量/combo 从原始字段读出）。
        let varint = |mut v: u64| { let mut b = Vec::new(); loop { let mut x = (v & 127) as u8; v >>= 7; if v != 0 { x |= 128; } b.push(x); if v == 0 { return b; } } };
        let num = |n: u64, v: u64| [varint(n << 3), varint(v)].concat();
        let bytes = |n: u64, d: &[u8]| [varint((n << 3) | 2), varint(d.len() as u64), d.to_vec()].concat();
        let text = |n: u64, s: &str| bytes(n, s.as_bytes());
        let user = |name: &str| [num(1, 4138), text(3, name), bytes(9, &text(1, "https://p3.douyinpic.com/aweme-avatar/x_100x100.jpeg")), num(2, 1)].concat();
        let gift_frame = |name: &str, gift: &str, count: u64, combo: u64| {
            let display = [text(1, gift), text(2, "gift-id")].concat();
            let body = [bytes(1, &user(name)), bytes(2, &display), num(5, count), num(6, combo)].concat();
            bytes(1, &[text(1, "WebcastGiftMessage"), bytes(2, &body)].concat())
        };
        let frame = gift_frame("礼物观众", "嘉年华", 3, 1);
        for (seq, raw) in [&frame, &frame, &gift_frame("礼物观众", "嘉年华", 5, 1), &gift_frame("礼物观众", "嘉年华", 4, 1)].into_iter().enumerate() {
            collection.sink.counts.lock().protocol_frames += 1;
            for e in crate::protocol::decode_live_frame(raw) { collection.on_envelope(e, "123", 10 + seq as u64); }
        }
        assert_eq!(collection.sink.counts.lock().gift, 2, "combo ticks with the same or smaller count must collapse");
        assert_eq!(collection.sink.counts.lock().protocol_frames, 4);
        // DOM 推断先看到「丙 送出了 嘉年华 ×2」；随后协议直读同一笔应被跨通道去重。
        handle_snapshot(&mut collection.state, DomSnapshot { lines: vec![], ..Default::default() }, &collection.sink, "123", 20);
        handle_snapshot(&mut collection.state, DomSnapshot { lines: vec!["丙 送出了 嘉年华 ×2".into()], ..Default::default() }, &collection.sink, "123", 30);
        assert_eq!(collection.sink.counts.lock().gift, 3);
        for e in crate::protocol::decode_live_frame(&gift_frame("丙", "嘉年华", 2, 9)) { collection.on_envelope(e, "123", 40); }
        assert_eq!(collection.sink.counts.lock().gift, 3, "protocol copy of a gift already seen in DOM must not double count");
        // 协议直读的弹幕也走同一出口。
        let chat_body = [bytes(1, &user("丙")), text(3, "主播好")].concat();
        let chat_frame = bytes(1, &[text(1, "WebcastChatMessage"), bytes(2, &chat_body)].concat());
        for e in crate::protocol::decode_live_frame(&chat_frame) { collection.on_envelope(e, "123", 50); }
        assert_eq!(collection.sink.counts.lock().comment, 1);
    }
    #[test]
    fn dom_likes_are_not_direct_like_data() {
        let (events, _) = broadcast::channel(16);
        let (ui, _) = broadcast::channel(16);
        let sink = EventSink { ui, ws: events, counts: Arc::new(Mutex::new(Counts::default())) };
        let mut state = RoomState::new(HashMap::new());
        handle_snapshot(&mut state, DomSnapshot { lines: vec!["甲：旧消息".into()], like_text: Some("10".into()), ..Default::default() }, &sink, "123", 100);
        assert_eq!(sink.counts.lock().comment, 0);
        handle_snapshot(&mut state, DomSnapshot { lines: vec!["甲：旧消息".into(), "甲：新消息".into()], like_text: Some("14".into()), ..Default::default() }, &sink, "123", 200);
        assert_eq!(sink.counts.lock().comment, 1);
        state.flush_likes(&sink, "123", 300);
        assert_eq!(sink.counts.lock().allocated_like, 1);
        assert_eq!(sink.counts.lock().like, 0);
    }
    #[test]
    fn a_poll_reply_cannot_carry_the_previous_room_snapshot() {
        let reply = json!({"id": 7, "result": {"result": {"value": r#"{"lines":["甲：测试"],"avatars":[]}"#}}});
        assert_eq!(apply_poll_reply(&reply, Some("room-b")).unwrap().1, "room-b");
        assert!(apply_poll_reply(&reply, None).is_none());
        assert!(apply_poll_reply(&json!({"id": 7, "error": {"message": "denied"}}), Some("room-b")).is_none());
    }
    #[test]
    fn health_and_browser_endpoint_guard() {
        assert!(!sanitize_diagnostic("failed wss://x.y/secret?token=abc").contains("secret"));
        assert!(loopback_port_endpoint("ws://127.0.0.1:9222/devtools/page/abc", 9222));
        assert!(!loopback_port_endpoint("ws://example.com:9222/devtools/page/abc", 9222));
        assert!(!loopback_port_endpoint("ws://127.0.0.1:9222@example.com/x", 9222));
    }
    #[test]
    fn room_metadata_survives_snapshot_and_rejects_non_https_avatar() {
        let (ws, _) = broadcast::channel(16);
        let (ui, mut rx) = broadcast::channel(16);
        let sink = EventSink { ui, ws, counts: Arc::new(Mutex::new(Counts::default())) };
        let mut state = RoomState::new(HashMap::new());
        let snapshot: DomSnapshot = serde_json::from_value(json!({
            "title": "测试主播正在直播", "anchor": "测试主播",
            "anchorAvatar": "http://example.com/avatar/test.jpg", "lines": []
        })).unwrap();
        handle_snapshot(&mut state, snapshot, &sink, "123", 100);
        match rx.try_recv().unwrap() {
            Update::RoomInfo { room, title, anchor, anchor_avatar } => {
                assert_eq!(room, "123");
                assert_eq!(title.as_deref(), Some("测试主播正在直播"));
                assert_eq!(anchor.as_deref(), Some("测试主播"));
                assert!(anchor_avatar.is_none());
            }
            other => panic!("expected room metadata, got {other:?}"),
        }
        let same_snapshot = || serde_json::from_value::<DomSnapshot>(json!({
            "title": "测试主播正在直播", "anchor": "测试主播",
            "anchorAvatar": "http://example.com/avatar/test.jpg", "lines": []
        })).unwrap();
        handle_snapshot(&mut state, same_snapshot(), &sink, "123", 200);
        assert!(matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Empty)), "unchanged metadata must not flood the UI");
        state.clear_room();
        handle_snapshot(&mut state, same_snapshot(), &sink, "456", 300);
        assert!(matches!(rx.try_recv(), Ok(Update::RoomInfo { room, .. }) if room == "456"));
    }
    #[test]
    fn room_input_accepts_permalink_and_raw_room() {
        assert_eq!(parse_room_input("https://live.douyin.com/456789").as_deref(), Some("456789"));
        assert_eq!(parse_room_input("live.douyin.com/456789?room_id=111").as_deref(), Some("456789"));
        assert_eq!(parse_room_input("https://live.douyin.com/?room_id=abc-12").as_deref(), Some("abc-12"));
        assert_eq!(parse_room_input("758123456").as_deref(), Some("758123456"));
        assert_eq!(parse_room_input("room_test-1").as_deref(), Some("room_test-1"));
        assert_eq!(parse_room_input("  ").as_deref(), Some("0"));
        assert_eq!(parse_room_input("https://example.com/123").as_deref(), None);
        assert_eq!(parse_room_input("https://live.douyin.com/").as_deref(), None);
        assert_eq!(parse_room_input("房间号中文"), None);
        assert_eq!(parse_room_input("bad room"), None);
    }
}
