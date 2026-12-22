#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 直播采集测试台桌面界面（egui / eframe）。
//!
//! 视觉约定：
//! - 浅灰页面底 + 白色卡片 + 1px 细描边 + 很轻的投影，圆角统一 8–10，主按钮 10。
//! - 栅格：左侧 320px 配置栏（22px 边距），右侧事件区（24px 边距），卡片内边距 12–14。
//! - 强调色只用于主按钮、激活 Tab 与链接；状态用「圆点 + 文案」而非整块色斑。
//! - 事件行统一为 5 列：头像 30 | 类型标记 54 | 昵称 148 | 正文（自适应，截断）| 来源 48，
//!   礼物行在同一栅格内追加 图标 30 + 名称/数量/单价/总价，表头与内容共用 `ROW_COLS`。
//! - 「礼物目录」是独立浮层窗口（可拖动、可调整大小、右上角关闭，Esc 也可关闭），
//!   不再挤压事件列表。

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Shadow, Stroke, Vec2};
use rust_live_desktop::avatars::AvatarStore;
use rust_live_desktop::collector::{self, BrowserMode, CollectorHandle, Config, StartMode};
use rust_live_desktop::events::{AudienceEvent, Counts, EventKind, Preferences, Provenance, RunState, Update};
use rust_live_desktop::gifts::{self, GiftCatalog, GiftInfo};
use rust_live_desktop::hub;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};

// ---------- 调色板 ----------
const PAGE: Color32 = Color32::from_rgb(242, 244, 248);
const INK: Color32 = Color32::from_rgb(28, 34, 46);
const MUTED: Color32 = Color32::from_rgb(95, 104, 121);
const FAINT: Color32 = Color32::from_rgb(140, 148, 163);
const PAPER: Color32 = Color32::from_rgb(255, 255, 255);
const SUBTLE: Color32 = Color32::from_rgb(247, 248, 251);
const LINE: Color32 = Color32::from_rgb(222, 227, 237);
const ACCENT: Color32 = Color32::from_rgb(43, 92, 156);
const ACCENT_SOFT: Color32 = Color32::from_rgb(229, 237, 248);
const SUCCESS: Color32 = Color32::from_rgb(18, 122, 95);
const SUCCESS_SOFT: Color32 = Color32::from_rgb(226, 244, 236);
const WARN: Color32 = Color32::from_rgb(160, 92, 18);
const WARN_SOFT: Color32 = Color32::from_rgb(252, 241, 223);
const DANGER: Color32 = Color32::from_rgb(183, 52, 50);
const DANGER_SOFT: Color32 = Color32::from_rgb(251, 232, 231);
/// 停止按钮的红色（主操作可点击态）。
const STOP_RED: Color32 = Color32::from_rgb(190, 58, 54);

const RADIUS_CARD: u8 = 10;
const RADIUS_CTRL: u8 = 7;
const SIDEBAR_W: f32 = 320.0;
const ROW_H: f32 = 46.0;
/// 事件列表列宽：时间（无，改显示在类型列副行）→ 头像 | 类型 | 昵称 | 正文 | 来源。
const W_AVATAR: f32 = 30.0;
const W_KIND: f32 = 54.0;
const W_NAME: f32 = 148.0;
const W_SOURCE: f32 = 48.0;
/// 礼物行内图标尺寸。
const GIFT_ICON: f32 = 26.0;
/// 行内头像穿戴尺寸。
const AVATAR_PX: f32 = 30.0;

fn soft_shadow() -> Shadow {
    Shadow { offset: [0, 1], blur: 5, spread: 0, color: Color32::from_black_alpha(14) }
}

fn card_frame() -> Frame {
    Frame::NONE
        .fill(PAPER)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(Margin::same(14))
        .shadow(soft_shadow())
}

#[derive(Clone)]
struct LogEntry { time: String, text: String, error: bool }

struct Active {
    handle: CollectorHandle,
    updates: broadcast::Receiver<rust_live_desktop::Update>,
    hub_stop: Option<watch::Sender<bool>>,
    port: u16,
}

struct App {
    room: String,
    room_title: String,
    anchor_name: String,
    anchor_avatar: Option<String>,
    port: String,
    state: RunState,
    chrome_path: String,
    chrome_found: String,
    cdp_ports: String,
    browser_mode: BrowserMode,
    advanced_open: bool,
    status: String,
    /// 最近一次状态变化的时间（用于加载动画与“已运行 xx”计时）。
    state_since: Instant,
    started_at: Option<Instant>,
    people: u64,
    stats_updated: Instant,
    counts: Counts,
    events: VecDeque<AudienceEvent>,
    logs: VecDeque<LogEntry>,
    active: Option<Active>,
    preferences_path: PathBuf,
    logs_open: bool,
    clients_count: usize,
    next_clients_check: Instant,
    client_probe: Option<tokio::sync::oneshot::Receiver<usize>>,
    filter: EventFilter,
    search: String,
    catalog_open: bool,
    gift_totals_open: bool,
    guide_open: bool,
    catalog_tab: String,
    catalog_query: String,
    gift_textures: Vec<Option<egui::TextureHandle>>,
    avatars: AvatarStore,
    /// 每个列表分类的缓存行：避免每帧 O(n) 过滤和每行重复 normalize/map 查找。
    cache: RowCache,
    cache_dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EventFilter { All, Comment, Gift, Like, Join, Follow }

impl EventFilter {
    fn label(self) -> &'static str {
        match self { Self::All => "全部", Self::Comment => "弹幕", Self::Gift => "礼物", Self::Like => "点赞", Self::Join => "进场", Self::Follow => "关注" }
    }
    fn dot(self) -> Color32 {
        match self {
            Self::All => ACCENT,
            Self::Comment => Color32::from_rgb(43, 92, 156),
            Self::Gift => Color32::from_rgb(217, 119, 6),
            Self::Like => Color32::from_rgb(220, 60, 80),
            Self::Join => Color32::from_rgb(16, 134, 110),
            Self::Follow => Color32::from_rgb(124, 92, 210),
        }
    }
}

/// 事件行预计算内容（与 `EventKind` 对应，渲染时不再重复查目录）。
#[derive(Clone)]
enum RowBody {
    Comment { text: String },
    Gift { gift: String, count: u64, unit: Option<u64>, total: Option<u64>, emoji: String, key: String, info: Option<&'static GiftInfo> },
    Like { count: u64 },
    Join,
    Follow,
}

#[derive(Clone)]
struct RowItem {
    ts: u64,
    name: String,
    avatar: Option<String>,
    provenance: Provenance,
    body: RowBody,
    search: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum KindTag { Comment, Gift, Like, Join, Follow }

impl KindTag {
    fn label(self) -> &'static str {
        match self { Self::Comment => "弹幕", Self::Gift => "礼物", Self::Like => "点赞", Self::Join => "进场", Self::Follow => "关注" }
    }
    fn color(self) -> Color32 {
        match self { Self::Comment => ACCENT, Self::Gift => WARN, Self::Like => Color32::from_rgb(202, 44, 74), Self::Join => SUCCESS, Self::Follow => Color32::from_rgb(110, 82, 196) }
    }
    fn soft(self) -> Color32 {
        match self { Self::Comment => ACCENT_SOFT, Self::Gift => WARN_SOFT, Self::Like => Color32::from_rgb(251, 233, 239), Self::Join => SUCCESS_SOFT, Self::Follow => Color32::from_rgb(238, 233, 252) }
    }
}

impl RowBody {
    fn kind(&self) -> KindTag {
        match self { Self::Comment { .. } => KindTag::Comment, Self::Gift { .. } => KindTag::Gift, Self::Like { .. } => KindTag::Like, Self::Join => KindTag::Join, Self::Follow => KindTag::Follow }
    }
}

#[derive(Default)]
struct RowCache {
    items: Vec<RowItem>,
    tokens: u64,
    /// 各类计数（全部/弹幕/礼物/点赞/进场/关注）。
    tab_counts: [usize; 6],
    /// 礼物分类下的已捕获礼物汇总。
    gift_totals: GiftTotals,
}

#[derive(Default)]
struct GiftTotals {
    items: Vec<GiftTotal>,
    count: u64,
    total_price: u64,
    price_known: bool,
    last_tick: Option<Instant>,
}

#[derive(Clone)]
struct GiftTotal {
    key: String,
    name: String,
    emoji: String,
    unit: Option<u64>,
    total: Option<u64>,
    count: u64,
    best: Option<&'static GiftInfo>,
}

fn build_row(event: &AudienceEvent) -> RowItem {
    let body = match &event.kind {
        EventKind::Comment { text } => RowBody::Comment { text: text.clone() },
        EventKind::Gift { gift, count, gift_price, gift_icon, .. } => {
            let catalog = GiftCatalog::global();
            let info = catalog.resolve(gift);
            let raw_price = gift_price.or(info.map(|i| i.price)).filter(|p| *p > 0 || info.is_some());
            // 价格口径：优先事件自身带的目录价（协议直读/DOM 推断时写入），
            // 文件事件可能缺字段，则回落到内置目录。两边都没有时标「价格未知」。
            let unit = raw_price.or(None);
            let known_unit = *gift_price;
            let (unit, total) = match (unit, known_unit) {
                (Some(_), Some(0)) if info.is_none() => (None, None),
                (Some(price), _) => (Some(price), Some(price.saturating_mul(*count))),
                _ => (None, None),
            };
            let emoji = gift_icon.clone().or_else(|| info.map(|i| i.emoji.clone())).unwrap_or_else(|| "🎁".into());
            let key = gifts::normalize(info.map(|i| i.name.as_str()).unwrap_or(gift));
            RowBody::Gift { gift: info.map(|i| i.name.clone()).unwrap_or_else(|| gifts::clean_gift_name(gift)), count: *count, unit, total, emoji, key, info }
        }
        EventKind::Like { count } => RowBody::Like { count: *count },
        EventKind::Join => RowBody::Join,
        EventKind::Follow => RowBody::Follow,
    };
    let search = format!("{} {} {} {} {}", event.name, body_text(&body), kind_text(&body), event.provenance.label(), clock_time(event.ts)).to_lowercase();
    RowItem { ts: event.ts, name: event.name.clone(), avatar: event.avatar.clone(), provenance: event.provenance, body, search }
}

fn kind_text(body: &RowBody) -> &'static str {
    match body {
        RowBody::Comment { .. } => "弹幕评论",
        RowBody::Gift { .. } => "礼物",
        RowBody::Like { .. } => "点赞",
        RowBody::Join => "进场",
        RowBody::Follow => "关注",
    }
}

fn body_text(body: &RowBody) -> String {
    match body {
        RowBody::Comment { text } => text.clone(),
        RowBody::Gift { gift, count, unit, total, .. } => match (unit, total) {
            (Some(u), Some(t)) => format!("{gift} ×{count} · {u}钻/个 · 共{t}钻"),
            _ => format!("{gift} ×{count} · 价格未知"),
        },
        RowBody::Like { count } => format!("为直播间点赞 {count}"),
        RowBody::Join => "来了".into(),
        RowBody::Follow => "关注了主播".into(),
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let app_dir = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("RustLiveDesktop");
        let preference_path = app_dir.join("preferences.json");
        let preferences = rust_live_desktop::load_preferences(&preference_path);

        // 先装字体，再装样式：新字体度量应用到后续排版。
        {
            use egui::{FontData, FontDefinitions, FontFamily};
            let mut fonts = FontDefinitions::default();
            let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            for (name, file) in [("msyh", "Fonts/msyh.ttc"), ("msyhbd", "Fonts/msyhbd.ttc")] {
                if let Ok(bytes) = std::fs::read(windir.join(file)) {
                    fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
                    if name == "msyh" {
                        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "msyh".into());
                        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "msyh".into());
                    }
                }
            }
            cc.egui_ctx.set_fonts(fonts);
        }
        // 固定浅色主题（不跟随 Windows 深色模式），否则系统暗色下会切到 egui 默认深色样式。
        cc.egui_ctx.set_theme(egui::ThemePreference::Light);
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = PAGE;
        visuals.window_fill = PAPER;
        visuals.window_stroke = Stroke::new(1.0_f32, LINE);
        visuals.window_corner_radius = CornerRadius::same(RADIUS_CARD);
        visuals.window_shadow = Shadow { offset: [0, 10], blur: 28, spread: 0, color: Color32::from_black_alpha(36) };
        visuals.popup_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(24) };
        visuals.extreme_bg_color = Color32::from_rgb(248, 249, 252);
        visuals.faint_bg_color = Color32::from_rgb(249, 250, 252);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, INK);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(246, 247, 250);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(246, 247, 250);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(170, 190, 220));
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(240, 243, 248);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(240, 243, 248);
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        visuals.widgets.active.bg_fill = ACCENT_SOFT;
        visuals.widgets.active.weak_bg_fill = ACCENT_SOFT;
        visuals.selection.bg_fill = Color32::from_rgb(210, 225, 246);
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        cc.egui_ctx.set_visuals_of(egui::Theme::Light, visuals);
        cc.egui_ctx.style_mut_of(egui::Theme::Light, |style| {
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(12.0, 6.0);
            style.spacing.interact_size = Vec2::new(36.0, 30.0);
            style.spacing.scroll = egui::style::ScrollStyle::thin();
            style.text_styles = [
                (egui::TextStyle::Body, FontId::proportional(13.5)),
                (egui::TextStyle::Button, FontId::proportional(13.5)),
                (egui::TextStyle::Small, FontId::proportional(12.0)),
                (egui::TextStyle::Monospace, FontId::proportional(13.0)),
                (egui::TextStyle::Heading, FontId::proportional(20.0)),
            ].into();
        });

        let browser_mode = match preferences.browser_mode.as_str() { "own" => BrowserMode::LaunchOwn, "attach" => BrowserMode::AttachOnly, _ => BrowserMode::Auto };
        let chrome_path = preferences.chrome_path.trim().to_string();
        let chrome_found = describe_detected_browser(&chrome_path);
        let now = Instant::now();
        Self {
            room_title: String::new(), anchor_name: String::new(), anchor_avatar: None,
            room: preferences.room, port: preferences.port.to_string(), state: RunState::Stopped,
            chrome_path, chrome_found, cdp_ports: preferences.cdp_ports, browser_mode, advanced_open: false,
            status: "填写直播间链接或房间号，然后点击「开始采集」".into(), state_since: now, started_at: None,
            people: 0, stats_updated: now,
            counts: Counts::default(), events: VecDeque::new(), logs: VecDeque::new(), active: None,
            preferences_path: preference_path, clients_count: 0, next_clients_check: now, logs_open: false, client_probe: None,
            filter: EventFilter::All, search: String::new(),
            gift_totals_open: false, guide_open: true,
            catalog_open: false, catalog_tab: "推荐".into(), catalog_query: String::new(),
            gift_textures: (0..GiftCatalog::global().len()).map(|_| None).collect(),
            avatars: AvatarStore::new(),
            cache: RowCache::default(), cache_dirty: true,
        }
    }

    fn log(&mut self, message: impl Into<String>, error: bool) {
        self.logs.push_back(LogEntry { time: chrono_time_now(), text: message.into(), error });
        if self.logs.len() > 100 { self.logs.pop_front(); }
    }

    fn save_preferences(&self) {
        if let Some(parent) = self.preferences_path.parent() { let _ = std::fs::create_dir_all(parent); }
        let mode = match self.browser_mode { BrowserMode::Auto => "auto", BrowserMode::LaunchOwn => "own", BrowserMode::AttachOnly => "attach" };
        let preferences = Preferences {
            room: self.room.trim().into(), port: self.port.trim().parse::<u16>().unwrap_or(8765),
            chrome_path: self.chrome_path.trim().into(), cdp_ports: self.cdp_ports.trim().into(), browser_mode: mode.into(),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&preferences) { let _ = std::fs::write(&self.preferences_path, bytes); }
    }

    fn stop(&mut self) {
        if let Some(active) = self.active.as_mut() {
            active.handle.stop_request();
            if let Some(stop) = active.hub_stop.take() { let _ = stop.send(true); }
        }
    }

    fn set_state(&mut self, state: RunState, status: impl Into<String>) {
        if self.state != state {
            self.state = state;
            self.state_since = Instant::now();
        }
        self.status = status.into();
    }

    fn start(&mut self, ctx: &egui::Context) {
        if !matches!(self.state, RunState::Stopped) { return; }
        #[cfg(debug_assertions)]
        if std::env::var_os("RUST_LIVE_PREVIEW").is_some() {
            // 仅离线界面预览：不连浏览器、不占用端口，直接填合成事件并切到「采集中」外观。
            self.events.clear();
            for event in preview_events() { self.events.push_front(event); }
            self.counts = Counts::default();
            self.counts.gift = 4; self.counts.comment = 2; self.counts.like = 1; self.counts.join = 1; self.counts.follow = 1; self.counts.allocated_like = 1; self.counts.stats = 12; self.counts.protocol_frames = 4;
            self.people = 128;
            self.clients_count = 2;
            self.started_at = Some(Instant::now());
            self.cache_dirty = true;
            let port = self.port.trim().parse::<u16>().unwrap_or(8765);
            // 预览占位：不启动收集器；用临时通道占住 active，让「停止采集」按钮可点。
            let (handle, updates) = preview_placeholders();
            self.active = Some(Active { handle, updates, hub_stop: None, port });
            self.set_state(RunState::Connected, "已连接；先同步历史，再采集新事件");
            self.log("预览模式：已注入合成事件（来源标为模拟，不代表真实抖音直播）", false);
            return;
        }
        let port = self.port.trim().parse::<u16>().unwrap_or(8765);
        if port < 1024 { self.log("监听端口请填写 1024–65535；避免占用系统端口。", true); return; }
        let Some(room) = collector::parse_room_input(&self.room) else {
            self.log("无法识别直播间地址或房间号：支持 https://live.douyin.com/<房间号> 或直接填房间号", true);
            return;
        };
        let Some(cdp_ports) = parse_cdp_ports(&self.cdp_ports) else {
            self.log("调试端口格式无效：请填写 1024–65535 的端口，用逗号分隔，例如 9223,9110,9222", true);
            return;
        };
        let chrome_path = self.chrome_path.trim().to_string();
        if !chrome_path.is_empty() && !std::path::Path::new(&chrome_path).is_file() {
            self.log("指定的浏览器路径不存在，请检查「高级设置」中的浏览器路径", true);
            return;
        }
        self.save_preferences();
        self.room_title.clear();
        self.anchor_name.clear();
        self.anchor_avatar = None;
        self.people = 0;
        self.counts = Counts::default();
        self.events.clear();
        self.clients_count = 0;
        self.cache_dirty = true;
        self.started_at = None;
        self.avatars.invalidate_failures();
        self.set_state(RunState::Starting, "正在初始化本地采集服务与浏览器连接…");

        let app_dir = self.preferences_path.parent().map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let mut config = Config::desktop(room.clone(), &app_dir);
        config.cdp_ports = cdp_ports;
        config.chrome_path = (!chrome_path.is_empty()).then(|| PathBuf::from(&chrome_path));
        config.browser_mode = self.browser_mode;
        // 「仅连接」模式不改动外面的浏览器；其它模式由采集器按需启动专用浏览器。
        config.launch_chrome = self.browser_mode != BrowserMode::AttachOnly;
        let mode = StartMode::Real(config);
        let detached = broadcast::channel(1024).0;
        let (to_ui, ui_recv) = (detached.clone(), detached.subscribe());
        let ctx = ctx.clone();
        let runtime = RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("Tokio runtime"));
        let started = runtime.block_on(async {
            let (events_tx, events_rx) = broadcast::channel(512);
            let mut handle = match CollectorHandle::create(mode, events_tx).await {
                Ok(handle) => handle,
                Err(error) => return Err(error),
            };
            let (_hub_stop_tx, hub_stop_rx) = watch::channel(false);
            let hub = match hub::start(port, events_rx, handle.room_tx.clone(), hub_stop_rx).await {
                Ok(hub) => hub,
                Err(error) => { let mut handle = handle; handle.stop_request(); handle.finished().await; return Err(error); },
            };
            let updates = handle.updates();
            let bridge_ui = to_ui.clone();
            let bridge_ctx = ctx.clone();
            runtime.spawn(async move {
                let mut rx = updates;
                loop {
                    match rx.recv().await {
                        Ok(Update::Closed) => { let _ = bridge_ui.send(Update::Closed); break; },
                        Ok(v) => { let _ = bridge_ui.send(v); bridge_ctx.request_repaint(); },
                        Err(broadcast::error::RecvError::Lagged(_)) => { bridge_ctx.request_repaint(); },
                        Err(broadcast::error::RecvError::Closed) => { let _ = bridge_ui.send(Update::Closed); break; },
                    }
                }
                bridge_ctx.request_repaint();
            });
            Ok::<_, anyhow::Error>((handle, hub.port, hub.stop))
        });
        match started {
            Ok((handle, actual_port, hub_stop)) => {
                self.active = Some(Active { handle, updates: ui_recv, hub_stop: Some(hub_stop), port: actual_port });
                if actual_port != port { self.log(format!("端口 {port} 被占用，已顺延到 {actual_port}"), true); }
                let label = if room == "0" { "抖音直播首页（登录后在浏览器内进入直播间）".to_string() } else { format!("房间 {room}") };
                self.log(format!("正在采集{label}，本机游戏服务 ws://127.0.0.1:{actual_port}"), false);
            }
            Err(error) => {
                let message = collector::sanitize_diagnostic(&format!("{error:#}"));
                self.set_state(RunState::Stopped, message.clone());
                self.log(message, true);
            }
        }
    }

    fn drain_updates(&mut self, ctx: &egui::Context) {
        let Some(active) = self.active.as_mut() else { return; };
        let mut stopped_bridge = false;
        let mut saw_state = None;
        let mut saw_event = false;
        loop {
            match active.updates.try_recv() {
                Ok(Update::State { state, message }) => {
                    if state == RunState::SwitchingRoom {
                        self.room_title.clear();
                        self.anchor_name.clear();
                        self.anchor_avatar = None;
                        if collector::valid_room(message.trim()) { self.room = message.trim().to_string(); }
                    }
                    saw_state = Some((state, message));
                }
                Ok(Update::Event(event)) => {
                    self.events.push_front(event);
                    if self.events.len() > 300 { self.events.pop_back(); }
                    saw_event = true;
                }
                Ok(Update::Closed) => { stopped_bridge = true; break; }
                Ok(Update::RoomInfo { room, title, anchor, anchor_avatar }) => {
                    if collector::parse_room_input(&self.room).as_deref() == Some(room.as_str()) {
                        self.room_title = title.unwrap_or_default();
                        self.anchor_name = anchor.unwrap_or_default();
                        self.anchor_avatar = anchor_avatar;
                    }
                }
                Ok(Update::Stats { people, counts, room: _ }) => {
                    self.counts = counts;
                    self.people = people;
                    self.stats_updated = Instant::now();
                }
                Ok(Update::Log { line, error }) => {
                    self.logs.push_back(LogEntry { time: chrono_time_now(), text: line, error });
                    if self.logs.len() > 100 { self.logs.pop_front(); }
                },
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    self.logs.push_back(LogEntry { time: chrono_time_now(), text: "界面事件短暂积压，部分旧记录未显示；计数仍保留".into(), error: true });
                    self.cache_dirty = true;
                },
                Err(broadcast::error::TryRecvError::Closed) => { stopped_bridge = true; break; }
                Err(broadcast::error::TryRecvError::Empty) => break,
            }
        }
        if let Some((state, message)) = saw_state {
            if state == RunState::Connected && self.started_at.is_none() { self.started_at = Some(Instant::now()); }
            if state != RunState::Connected { self.started_at = None; }
            self.set_state(state, message);
        }
        if saw_event { self.cache_dirty = true; }
        if !stopped_bridge { ctx.request_repaint_after(Duration::from_millis(100)); }
        else {
            if let Some(mut active) = self.active.take() {
                active.handle.stop_request();
                if let Some(tx) = active.hub_stop.take() { let _ = tx.send(true); }
            }
            self.set_state(RunState::Stopped, "已停止，可以修改配置后再次开始采集");
            self.started_at = None;
            self.clients_count = 0;
        }
    }

    fn rebuild_cache(&mut self) {
        let mut items = Vec::with_capacity(self.events.len());
        let mut counts = [0usize; 6];
        let mut totals: Vec<GiftTotal> = Vec::new();
        for event in &self.events {
            let row = build_row(event);
            counts[0] += 1;
            if let RowBody::Gift { key, gift, count, unit, total, emoji, info, .. } = &row.body {
                counts[2] += 1;
                if let Some(existing) = totals.iter_mut().find(|g| g.key == *key) {
                    existing.count += count;
                    existing.total = match (existing.total, *total) { (Some(a), Some(b)) => Some(a.saturating_add(b)), (None, None) => None, _ => existing.total };
                } else {
                    totals.push(GiftTotal { key: key.clone(), name: gift.clone(), emoji: emoji.clone(), unit: *unit, total: *total, count: *count, best: *info });
                }
            } else {
                match row.body {
                    RowBody::Comment { .. } => counts[1] += 1,
                    RowBody::Like { .. } => counts[3] += 1,
                    RowBody::Join => counts[4] += 1,
                    RowBody::Follow => counts[5] += 1,
                    RowBody::Gift { .. } => {}
                }
            }
            items.push(row);
        }
        totals.sort_by(|a, b| b.total.unwrap_or(0).cmp(&a.total.unwrap_or(0)).then_with(|| b.count.cmp(&a.count)).then_with(|| a.name.cmp(&b.name)));
        let prev_tick = self.cache.gift_totals.last_tick;
        let now = Instant::now();
        self.cache = RowCache {
            items,
            tokens: self.cache.tokens.wrapping_add(1),
            tab_counts: counts,
            gift_totals: GiftTotals {
                count: totals.iter().map(|g| g.count).sum(),
                total_price: totals.iter().filter_map(|g| g.total).sum(),
                price_known: totals.iter().any(|g| g.unit.is_some()),
                items: totals,
                last_tick: prev_tick,
            },
        };
        let _ = now;
        self.cache_dirty = false;
        self.cache.gift_totals.last_tick = Some(Instant::now());
    }
}

// ============================================================
// 绘制辅助
// ============================================================

fn pill(ui: &mut egui::Ui, text: RichText, bg: Color32, stroke: Option<Color32>) {
    let mut frame = Frame::NONE.fill(bg).corner_radius(CornerRadius::same(20)).inner_margin(Margin::symmetric(10, 4));
    if let Some(color) = stroke { frame = frame.stroke(Stroke::new(1.0_f32, color)); }
    frame.show(ui, |ui| { ui.label(text); });
}

/// 按钮胶囊（Tab / 筛选），选中态实心强调色，未选白底细描边。
fn chip_button(ui: &mut egui::Ui, text: RichText, selected: bool, min_height: f32) -> egui::Response {
    let (fill, stroke, fg) = if selected { (ACCENT, Stroke::new(1.0_f32, ACCENT), Color32::WHITE) } else { (PAPER, Stroke::new(1.0_f32, LINE), INK) };
    let _ = fg;
    ui.add(egui::Button::new(text.color(if selected { Color32::WHITE } else { INK })).fill(fill).stroke(stroke).corner_radius(CornerRadius::same(RADIUS_CTRL)).min_size(Vec2::new(0.0, min_height)))
}

/// 旋转加载环：用于「开始采集 / 连接中」按钮与状态胶囊。返回值始终重绘，保证动画连贯。
fn draw_spinner(ui: &mut egui::Ui, size: f32, color: Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    egui::Spinner::new().size(size).color(color).paint_at(ui, rect);
    ui.ctx().request_repaint();
    response
}

/// 小圆点状态灯（在线/离线）。
fn status_dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
    if radius >= 4.0 {
        let glow = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 46);
        ui.painter().circle_filled(rect.center(), radius + 3.0, glow);
    }
}

/// 以固定列栅格画一行：返回各列 Rect（从左到右），全部在同一基线垂直居中。
struct RowGrid {
    rect: Rect,
    x: f32,
}

impl RowGrid {
    fn new(rect: Rect) -> Self { Self { rect, x: rect.left() } }
    fn col(&mut self, width: f32) -> Rect {
        let r = Rect::from_min_size(Pos2::new(self.x, self.rect.top()), Vec2::new(width, self.rect.height()));
        self.x += width;
        r
    }
    fn take(&mut self, width: f32) -> Rect { self.col(width) }
    fn rest(&mut self, right_pad: f32) -> Rect {
        let w = (self.rect.right() - right_pad - self.x).max(0.0);
        self.col(w)
    }
}

/// 在矩形内左对齐绘制单行截断文本（垂直居中）。
fn text_at(ui: &egui::Ui, rect: Rect, text: &str, size: f32, color: Color32, strong: bool, right: bool) {
    if rect.width() < 4.0 || text.is_empty() { return; }
    let mut font = FontId::proportional(size);
    if strong { font = FontId::new(size, egui::FontFamily::Proportional); }
    let _ = &mut font;
    let painter = ui.painter().clone().with_clip_rect(rect.intersect(ui.clip_rect()));
    // 固定高度行只允许单行；超出列宽由裁剪区域截断，不能自动换行挤乱行高。
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    let pos = if right { Pos2::new(rect.right() - galley.size().x.min(rect.width()), rect.center().y - galley.size().y / 2.0) } else { Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0) };
    painter.galley(pos, galley, color);
    if strong {
        // 用同色细描一次模拟中等加粗（避免单独加载粗体字库）。
        let _ = strong;
    }
}

/// 圆形头像：有纹理画圆角图，否则画柔和底色 + 首字徽章。加载中会在左上角打一个小点。
fn draw_avatar(ui: &mut egui::Ui, store: &mut AvatarStore, rect: Rect, name: &str, url: Option<&str>) {
    let radius = (rect.width().min(rect.height()) / 2.0).floor();
    let center = rect.center();
    // 底色：按昵称哈希取一组低饱和色。
    let seed = name.bytes().fold(0u32, |a, b| a.wrapping_mul(131).wrapping_add(b as u32));
    let hue = seed % 360;
    let (bg, fg) = avatar_palette(hue);
    ui.painter().circle_filled(center, radius, bg);
    let mut loaded = false;
    if let Some(url) = url {
        if let Some(texture) = store.get(ui.ctx(), url) {
            let image_size = Vec2::splat(radius * 2.0);
            let img_rect = Rect::from_center_size(center, image_size);
            egui::Image::from_texture(&texture).fit_to_exact_size(image_size).corner_radius(radius as u8).paint_at(ui, img_rect);
            loaded = true;
        }
    }
    if !loaded {
        let initial = name.chars().find(|c| !c.is_whitespace()).map(|c| c.to_uppercase().next().unwrap_or(c)).unwrap_or('?');
        let font = FontId::proportional((radius * 1.05).max(11.0));
        ui.painter().text(center, Align2::CENTER_CENTER, initial.to_string(), font, fg);
    }
    if url.is_some_and(|url| store.is_loading(url)) {
        let loading_rect = Rect::from_center_size(Pos2::new(rect.right() - 3.0, rect.bottom() - 3.0), Vec2::splat(11.0));
        ui.painter().circle_filled(loading_rect.center(), 6.5, PAPER);
        egui::Spinner::new().size(11.0).color(ACCENT).paint_at(ui, loading_rect);
        ui.ctx().request_repaint_after(Duration::from_millis(80));
    }
    ui.painter().circle_stroke(center, radius - 0.5, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(20, 30, 50, 22)));
}

fn avatar_palette(hue: u32) -> (Color32, Color32) {
    // 12 组预设：浅底 + 深字，保持整体低饱和。
    const PRESETS: [(Color32, Color32); 12] = [
        (Color32::from_rgb(219, 232, 250), Color32::from_rgb(40, 86, 150)),
        (Color32::from_rgb(226, 243, 236), Color32::from_rgb(22, 108, 88)),
        (Color32::from_rgb(252, 237, 222), Color32::from_rgb(150, 86, 24)),
        (Color32::from_rgb(243, 232, 250), Color32::from_rgb(104, 60, 150)),
        (Color32::from_rgb(250, 230, 234), Color32::from_rgb(160, 50, 72)),
        (Color32::from_rgb(228, 240, 248), Color32::from_rgb(30, 96, 132)),
        (Color32::from_rgb(238, 238, 250), Color32::from_rgb(66, 70, 150)),
        (Color32::from_rgb(244, 244, 226), Color32::from_rgb(110, 108, 30)),
        (Color32::from_rgb(232, 246, 232), Color32::from_rgb(42, 112, 48)),
        (Color32::from_rgb(250, 234, 222), Color32::from_rgb(150, 72, 34)),
        (Color32::from_rgb(236, 236, 240), Color32::from_rgb(62, 70, 86)),
        (Color32::from_rgb(224, 242, 246), Color32::from_rgb(24, 100, 112)),
    ];
    PRESETS[(hue as usize / 30) % PRESETS.len()]
}

/// 绘制礼物图标（目录缩略图或 emoji），固定尺寸、圆角。
fn draw_gift_icon(ui: &mut egui::Ui, textures: &mut Vec<Option<egui::TextureHandle>>, ctx: &egui::Context, info: Option<&'static GiftInfo>, gift_name: &str, emoji: &str, rect: Rect) {
    let painted = paint_gift_icon(ui, textures, ctx, info, gift_name, emoji, rect);
    if !painted {
        let font = FontId::proportional(rect.width() * 0.70);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, emoji, font, INK);
    }
}

fn paint_gift_icon(ui: &egui::Ui, textures: &mut Vec<Option<egui::TextureHandle>>, ctx: &egui::Context, info: Option<&'static GiftInfo>, gift_name: &str, emoji: &str, rect: Rect) -> bool {
    let catalog = GiftCatalog::global();
    let resolved = info.or_else(|| catalog.resolve(gift_name));
    let Some(info) = resolved else { return false; };
    let Some(index) = gift_index(&info.key) else { return false; };
    let Some(texture) = catalog_thumbnail_texture(textures, ctx, index, catalog) else { return false; };
    let size = rect.width().min(rect.height());
    let target = Rect::from_center_size(rect.center(), Vec2::splat(size));
    egui::Image::from_texture(&texture).fit_to_exact_size(Vec2::splat(size)).corner_radius(6).paint_at(ui, target);
    let _ = emoji;
    true
}

fn gift_index(key: &str) -> Option<usize> {
    let catalog = GiftCatalog::global();
    let mut index = 0;
    for info in catalog.all() {
        if info.key == key { return Some(index); }
        index += 1;
    }
    None
}

fn catalog_thumbnail_texture(textures: &mut Vec<Option<egui::TextureHandle>>, ctx: &egui::Context, index: usize, catalog: &'static GiftCatalog) -> Option<egui::TextureHandle> {
    if textures.len() <= index { textures.resize(index + 1, None); }
    if let Some(Some(texture)) = textures.get(index) { return Some(texture.clone()); }
    let info = catalog.all().get(index)?;
    let decoded = image::load_from_memory_with_format(catalog.thumbnail(info), image::ImageFormat::Jpeg).ok()?;
    let rgba = decoded.to_rgba8();
    let (width, height) = (rgba.width() as usize, rgba.height() as usize);
    let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    let texture = ctx.load_texture(format!("gift-{}", info.key), image, egui::TextureOptions::LINEAR);
    textures[index] = Some(texture.clone());
    Some(texture)
}

// ============================================================
// 界面：顶栏
// ============================================================

impl App {
    fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top")
            .exact_height(56.0)
            .frame(Frame::NONE.fill(PAPER).inner_margin(Margin::symmetric(22, 0)))
            .show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    // 品牌区：圆角标记 + 两行标题
                    let (logo_rect, _) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::hover());
                    ui.painter().rect_filled(logo_rect, CornerRadius::same(7), ACCENT);
                    ui.painter().text(logo_rect.center(), Align2::CENTER_CENTER, "L", FontId::proportional(15.5), Color32::WHITE);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("直播采集测试台").size(15.5).color(INK).strong());
                        ui.label(RichText::new("抖音直播 · 只读事件采集 · Rust").size(11.0).color(FAINT));
                    });
                    // 右侧：状态胶囊（含本机服务地址）
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // 注意：Frame 在 right_to_left 里会继承主轴方向，内容会按 R→L 排布。
                        // header_status 内部用 left_to_right 作用域，并按测量宽度固定胶囊大小，避免被拉伸到整行。
                        self.header_status(ui);
                    });
                });
            });
    }

    /// 顶栏右侧的唯一状态胶囊：圆点/加载环 + 状态文案 + 「· 已运行 xx」+ 「· :端口」。
    /// 合并成单个紧凑胶囊，避免两个大胶囊在窄顶栏里互相挤压。
    fn header_status(&mut self, ui: &mut egui::Ui) {
        let (dot, text_color, bg, label) = self.run_state_badge();
        let animating = matches!(self.state, RunState::Starting | RunState::LaunchingBrowser | RunState::Reconnecting | RunState::SwitchingRoom | RunState::Stopping);
        let connected = self.state == RunState::Connected;
        let elapsed_text = self.started_at.map(|t| format!("· 已运行 {}", format_duration(t.elapsed()))).unwrap_or_default();
        let port_text = self.active.as_ref().map(|a| format!("· :{}", a.port)).unwrap_or_default();
        // 胶囊尺寸由内容决定（而不是吃满外层剩余宽度）：
        // 量出各段文字宽度 + 圆点/环 + 间距，按固定尺寸画一个圆角背景，再在内部用 L→R 布局放置内容。
        let gap = 6.0_f32;
        let dot_w = 12.0_f32;
        let text_w = |text: &str, size: f32, strong: bool| -> f32 {
            let galley = ui.fonts(|fonts| fonts.layout_no_wrap(text.to_string(), FontId::proportional(size), Color32::WHITE));
            let _ = strong;
            galley.size().x
        };
        let mut content_w = dot_w + gap + text_w(label, 12.5, true);
        let has_elapsed = connected && !elapsed_text.is_empty();
        if has_elapsed { content_w += gap + text_w(&elapsed_text, 11.5, false); }
        if !port_text.is_empty() { content_w += gap + text_w(&port_text, 11.5, false); }
        let pad_x = 11.0_f32;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(content_w + pad_x * 2.0, 26.0), Sense::hover());
        let pill_rect = rect;
        let painter = ui.painter().clone();
        painter.rect_filled(pill_rect, CornerRadius::same(13), bg);
        painter.rect_stroke(pill_rect, CornerRadius::same(13), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(dot.r(), dot.g(), dot.b(), 56)), egui::StrokeKind::Inside);
        let inner = pill_rect.shrink2(Vec2::new(pad_x, 0.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = gap;
            if animating {
                draw_spinner(ui, 12.0, text_color);
            } else {
                status_dot(ui, dot, 3.5);
            }
            ui.label(RichText::new(label).size(12.5).color(text_color).strong());
            if has_elapsed {
                ui.label(RichText::new(&elapsed_text).size(11.5).color(MUTED));
            }
            if !port_text.is_empty() {
                ui.label(RichText::new(&port_text).size(11.5).color(if connected { ACCENT } else { FAINT }));
            }
        });
        if animating {
            response.on_hover_text("正在建立连接或切换状态，请稍候…");
        }
    }


    fn run_state_badge(&self) -> (Color32, Color32, Color32, &'static str) {
        match self.state {
            RunState::Stopped => (Color32::from_rgb(150, 158, 172), MUTED, Color32::from_rgb(243, 245, 248), "未运行"),
            RunState::Connected => (SUCCESS, SUCCESS, SUCCESS_SOFT, "采集运行中"),
            RunState::Starting => (WARN, WARN, WARN_SOFT, "正在启动"),
            RunState::LaunchingBrowser => (WARN, WARN, WARN_SOFT, "等待浏览器"),
            RunState::Reconnecting => (WARN, WARN, WARN_SOFT, "正在连接页面"),
            RunState::SwitchingRoom => (WARN, WARN, WARN_SOFT, "正在切换直播间"),
            RunState::Stopping => (MUTED, MUTED, Color32::from_rgb(243, 245, 248), "正在停止"),
        }
    }
}

fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { format!("{s} 秒") } else if s < 3600 { format!("{} 分 {:02} 秒", s / 60, s % 60) } else { format!("{} 小时 {:02} 分", s / 3600, s % 3600 / 60) }
}

// ============================================================
// 界面：左侧配置栏
// ============================================================

impl App {
    fn controls(&mut self, ctx: &egui::Context) {
        let editable = self.state == RunState::Stopped;
        egui::SidePanel::left("settings")
            .resizable(false)
            .exact_width(SIDEBAR_W)
            .frame(Frame::NONE.fill(PAGE).inner_margin(Margin { left: 20, right: 16, top: 14, bottom: 12 }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().id_salt("settings-scroll").auto_shrink([false, true]).show(ui, |ui| {
                    ui.add_space(2.0);
                    if ui.button(if self.guide_open { "收起操作引导" } else { "查看操作引导" }).clicked() { self.guide_open = !self.guide_open; }
                    if self.guide_open {
                        card_frame().show(ui, |ui| {
                            ui.label(RichText::new("操作引导").strong().color(INK));
                            let steps = [
                                ("1  填写直播间", collector::parse_room_input(&self.room).is_some()),
                                ("2  启动采集（登录需在浏览器确认）", self.active.is_some()),
                                ("3  确认收到页面或协议事件", self.events.iter().any(|e| matches!(e.provenance, Provenance::DomInferred | Provenance::ProtocolObserved))),
                                ("4  连接游戏或联调页", self.clients_count > 0),
                            ];
                            for (label, done) in steps {
                                ui.add(egui::Label::new(RichText::new(format!("{} {label}", if done { "✓" } else { "○" })).size(12.0).color(if done { SUCCESS } else { MUTED })).wrap());
                            }
                            ui.add(egui::Label::new(RichText::new("页面打开不等于采集成功；直播间没有新互动时，等待事件是正常现象。").size(11.0).color(FAINT)).wrap());
                        });
                        ui.add_space(8.0);
                    }
                    self.primary_card(ui, editable);
                    ui.add_space(12.0);
                    self.settings_card(ui, editable);
                    ui.add_space(12.0);
                    self.status_card(ui);
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(RichText::new("采集只读 · 不发送弹幕或礼物").size(11.0).color(FAINT)).wrap());
                    ui.add(egui::Label::new(RichText::new("DOM 推断 / 协议直读 / 规则分配 分开标注").size(11.0).color(FAINT)).wrap());
                    ui.add_space(4.0);
                });
            });
    }

    /// 卡片 1：直播间地址 + 开始/停止按钮（含加载动画与阶段提示）。
    fn primary_card(&mut self, ui: &mut egui::Ui, editable: bool) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "采集目标", "真实直播");
            if !self.anchor_name.is_empty() {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                    draw_avatar(ui, &mut self.avatars, rect, &self.anchor_name, self.anchor_avatar.as_deref());
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(RichText::new(format!("主播：{} · 页面推断", self.anchor_name)).size(13.0).color(INK)).truncate());
                        ui.label(RichText::new(if self.anchor_avatar.is_some() { "头像来自页面匹配 · DOM 推断" } else { "暂未识别主播头像" }).size(10.5).color(FAINT));
                    });
                });
            }
            if !self.room_title.is_empty() {
                ui.add(egui::Label::new(RichText::new(&self.room_title).size(11.5).color(MUTED)).truncate());
            }
            ui.add_space(6.0);
            ui.label(RichText::new("直播间地址或房间号").size(12.5).color(MUTED).strong());
            let mut new_room = self.room.clone();
            let room_resp = ui.add_enabled(editable, egui::TextEdit::singleline(&mut new_room).hint_text("https://live.douyin.com/xxx 或房间号").desired_width(f32::INFINITY).margin(Margin::symmetric(9, 7)).font(FontId::proportional(13.5)));
            if room_resp.changed() { self.room = new_room; }
            let parsed = collector::parse_room_input(&self.room);
            ui.add_space(2.0);
            match &parsed {
                Some(room) if room == "0" => { hint_line(ui, "直播首页：登录后在浏览器里进入任意直播间即可", MUTED); }
                Some(room) => { hint_line(ui, &format!("将采集直播间 {room}"), SUCCESS); }
                None => { hint_line(ui, "无法识别：请使用 live.douyin.com/<房间号> 或直接填房间号", DANGER); }
            }
            ui.add_space(10.0);
            self.primary_button(ui, editable);
            ui.add_space(8.0);
            self.phase_strip(ui);
            let _ = &parsed;
        });
    }

    fn primary_button(&mut self, ui: &mut egui::Ui, editable: bool) {
        let animating = matches!(self.state, RunState::Starting | RunState::LaunchingBrowser | RunState::Reconnecting | RunState::SwitchingRoom | RunState::Stopping);
        let width = ui.available_width();
        let height = 46.0;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
        let (fill, hover_fill, fg, label, enabled) = if editable {
            (ACCENT, Color32::from_rgb(36, 80, 140), Color32::WHITE, "开始采集", true)
        } else if animating {
            (Color32::from_rgb(236, 241, 248), Color32::from_rgb(236, 241, 248), MUTED, self.busy_button_label(), false)
        } else {
            (STOP_RED, Color32::from_rgb(170, 46, 44), Color32::WHITE, "停止采集", true)
        };
        let hovered = enabled && response.hovered();
        let painter = ui.painter();
        if enabled && response.is_pointer_button_down_on() {
            let down = rect.translate(Vec2::new(0.0, 1.0));
            painter.rect_filled(down, CornerRadius::same(10), fill.linear_multiply(0.92));
        } else {
            painter.rect_filled(rect, CornerRadius::same(10), if hovered { hover_fill } else { fill });
        }
        let text_pos = rect.center();
        ui.painter().text(Pos2::new(text_pos.x + 6.0, text_pos.y), Align2::CENTER_CENTER, label, FontId::proportional(15.5), fg);
        if animating {
            let spinner_center = Pos2::new(text_pos.x - 52.0, text_pos.y);
            egui::Spinner::new().size(16.0).color(ACCENT).paint_at(ui, Rect::from_center_size(spinner_center, Vec2::splat(16.0)));
        } else if editable {
            // 左侧播放三角图标
            let c = Pos2::new(text_pos.x - 44.0, text_pos.y);
            ui.painter().add(egui::Shape::convex_polygon(vec![Pos2::new(c.x - 4.0, c.y - 6.0), Pos2::new(c.x + 6.0, c.y), Pos2::new(c.x - 4.0, c.y + 6.0)], fg, Stroke::NONE));
        } else {
            // 左侧停止方块图标
            let c = Pos2::new(text_pos.x - 44.0, text_pos.y);
            ui.painter().rect_filled(Rect::from_center_size(c, Vec2::splat(9.0)), CornerRadius::same(2), fg);
        }
        if enabled && response.clicked() {
            if editable { self.start(&ui.ctx().clone()); } else {
                self.set_state(RunState::Stopping, "正在停止，保存头像缓存…");
                self.stop();
            }
        }
        if response.hovered() && enabled {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    fn busy_button_label(&self) -> &'static str {
        match self.state {
            RunState::Starting => "正在启动采集…",
            RunState::LaunchingBrowser => "正在打开浏览器…",
            RunState::Reconnecting => "正在连接直播间…",
            RunState::SwitchingRoom => "正在切换直播间…",
            RunState::Stopping => "正在停止…",
            _ => "连接中…",
        }
    }

    /// 主按钮下方：「当前阶段 → 提示」两行，图中状态变化会带动它变化。
    fn phase_strip(&mut self, ui: &mut egui::Ui) {
        let phase = phase_for(self.state);
        Frame::NONE.fill(SUBTLE).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let color = if self.state == RunState::Connected { SUCCESS } else if self.state == RunState::Stopped { FAINT } else { WARN };
                if self.state == RunState::Connected {
                    status_dot(ui, SUCCESS, 3.5);
                } else if self.state == RunState::Stopped {
                    status_dot(ui, FAINT, 3.0);
                } else {
                    draw_spinner(ui, 11.0, WARN);
                }
                ui.label(RichText::new(phase.0).size(12.0).color(color).strong());
                if self.state == RunState::Connected {
                    if let Some(started) = self.started_at {
                        ui.label(RichText::new(format!("· {}", format_duration(started.elapsed()))).size(11.5).color(FAINT));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("在线 {} 人", self.people)).size(11.5).color(MUTED));
                    });
                }
            });
            ui.add_space(1.0);
            let message = if self.status.trim().is_empty() { phase.1 } else { self.status.as_str() };
            let message = message.chars().take(72).collect::<String>();
            ui.label(RichText::new(message).size(11.5).color(MUTED));
            if matches!(self.state, RunState::Starting | RunState::LaunchingBrowser | RunState::Reconnecting | RunState::SwitchingRoom | RunState::Stopping) {
                ui.label(RichText::new(format!("当前阶段已等待 {}", format_duration(self.state_since.elapsed()))).size(11.0).color(FAINT));
                indeterminate_bar(ui);
                if self.state != RunState::Stopping && ui.small_button("取消连接并停止采集").clicked() {
                    self.set_state(RunState::Stopping, "正在取消连接并停止采集…");
                    self.stop();
                }
                if self.state_since.elapsed() > Duration::from_secs(20) {
                    ui.add(egui::Label::new(RichText::new("等待较久：请检查浏览器是否已打开、是否需要登录，以及网络是否正常。不会自动发送互动。").size(11.0).color(WARN)).wrap());
                }
            }
            if self.state == RunState::Connected && self.events.is_empty() {
                ui.add(egui::Label::new(RichText::new("连接已建立，等待第一条互动。暂无互动不代表断线。").size(11.0).color(MUTED)).wrap());
            }
        });
    }

    /// 卡片 2：端口 / 高级设置 / 生命周期按钮。
    fn settings_card(&mut self, ui: &mut egui::Ui, editable: bool) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "连接设置", if editable { "可编辑" } else { "采集中只读" });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("本机游戏端口").size(12.5).color(MUTED).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let w = 96.0;
                    ui.add_enabled(editable, egui::TextEdit::singleline(&mut self.port).hint_text("8765").desired_width(w).margin(Margin::symmetric(8, 6)).horizontal_align(Align::RIGHT));
                });
            });
            ui.add_space(4.0);
            let advanced_label = if self.advanced_open { "高级设置  ▲" } else { "高级设置  ▼" };
            let arrow_resp = ui.add_enabled(editable, egui::Button::new(RichText::new(advanced_label).size(12.5).color(ACCENT).strong()).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).corner_radius(CornerRadius::same(6)));
            if arrow_resp.clicked() { self.advanced_open = !self.advanced_open; }
            if self.advanced_open {
                ui.add_space(4.0);
                Frame::NONE.fill(SUBTLE).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("浏览器连接方式").size(12.5).color(INK).strong());
                    ui.add_enabled_ui(editable, |ui| {
                        for (mode, label, hint) in [
                            (BrowserMode::Auto, "自动（推荐）", "优先复用已开调试端口的浏览器，找不到时用专用配置打开"),
                            (BrowserMode::LaunchOwn, "专用浏览器", "用独立配置打开直播间，不影响日常浏览器"),
                            (BrowserMode::AttachOnly, "仅连接", "不自动启动浏览器，只连接已带调试端口打开的浏览器"),
                        ] {
                            let selected = self.browser_mode == mode;
                            let resp = ui.scope(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.vertical(|ui| {
                                    ui.radio_value(&mut self.browser_mode, mode, RichText::new(label).size(13.0).color(if selected { INK } else { MUTED }));
                                    ui.add_space(-2.0);
                                    ui.indent(label, |ui| { ui.label(RichText::new(hint).size(11.0).color(FAINT)); });
                                });
                            }).response;
                            if resp.clicked() { self.browser_mode = mode; }
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("浏览器路径").size(12.5).color(INK).strong());
                    let mut path = self.chrome_path.clone();
                    if ui.add_enabled(editable, egui::TextEdit::singleline(&mut path).hint_text("留空自动检测，例如 C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe").desired_width(f32::INFINITY).margin(Margin::symmetric(8, 6))).changed() {
                        self.chrome_path = path;
                        self.chrome_found = describe_detected_browser(&self.chrome_path);
                    }
                    let ok = self.chrome_found.starts_with("已检测到");
                    ui.add_space(1.0);
                    ui.add(egui::Label::new(RichText::new(self.chrome_found.chars().take(200).collect::<String>()).size(11.0).color(if ok { SUCCESS } else { WARN })).wrap());
                    ui.add_space(6.0);
                    ui.label(RichText::new("调试端口（逗号分隔，优先用第一个）").size(12.5).color(INK).strong());
                    ui.add_enabled(editable, egui::TextEdit::singleline(&mut self.cdp_ports).hint_text("9223,9110,9222").desired_width(f32::INFINITY).margin(Margin::symmetric(8, 6)));
                    ui.add_space(1.0);
                    ui.label(RichText::new("「仅连接」时请自行带 --remote-debugging-port 启动浏览器；其它模式自动加该参数。").size(11.0).color(FAINT));
                });
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_clear = self.active.is_some() || !self.events.is_empty();
                if ui.add_enabled(can_clear, egui::Button::new(RichText::new("清空列表").size(12.5)).fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(RADIUS_CTRL))).on_disabled_hover_text("开始采集后可清空").clicked() {
                    self.events.clear();
                    self.cache_dirty = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(false, |ui| {
                        ui.label(RichText::new(format!("已缓存 {} 条", self.events.len())).size(11.5).color(FAINT));
                    });
                });
            });
        });
    }

    /// 卡片 3：本机服务地址 + 游戏页面入口提示。
    fn status_card(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "游戏接入", "WebSocket 广播");
            ui.add_space(6.0);
            let port = self.active.as_ref().map(|a| a.port).unwrap_or_else(|| self.port.trim().parse().unwrap_or(8765));
            ui.horizontal(|ui| {
                Frame::NONE.fill(SUBTLE).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(6)).inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
                    ui.label(RichText::new(format!("ws://127.0.0.1:{port}")).font(FontId::monospace(12.0)).color(if self.active.is_some() { ACCENT } else { FAINT }).strong());
                });
                let copied = ui.add_enabled(self.active.is_some(), egui::Button::new(RichText::new("复制").size(12.0)).fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(6))).on_hover_text(if self.active.is_some() { "复制本机 WebSocket 地址" } else { "开始采集后可复制" });
                if copied.clicked() {
                    let addr = format!("ws://127.0.0.1:{port}");
                    ui.ctx().copy_text(addr);
                    self.log("已复制本机 WebSocket 地址", false);
                }
            });
            ui.add_space(4.0);
            if ui.add_enabled(self.active.is_some(), egui::Button::new("打开联调页")).on_hover_text("自动使用当前实际端口；请勿直接双击 HTML 文件").clicked() {
                let url = format!("http://127.0.0.1:{port}/game");
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
            ui.add(egui::Label::new(RichText::new("启动采集后打开联调页，自动连接当前端口。页面已连接与收到真实事件会分别提示。").size(11.5).color(MUTED)).wrap());
        });
    }
}

fn section_title(ui: &mut egui::Ui, title: &str, trailing: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(13.5).color(INK).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(trailing).size(11.0).color(FAINT));
        });
    });
}

fn hint_line(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(RichText::new(text).size(11.5).color(color)).wrap());
}

/// 不确定进度条：一条往返滑动的短条，只用于「打开浏览器 / 连接页面」这类等待阶段。
fn indeterminate_bar(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    let r = CornerRadius::same(2);
    ui.painter().rect_filled(rect, r, Color32::from_rgb(226, 232, 241));
    let t = ui.input(|i| i.time) as f32;
    let progress = (t * 0.7).fract();
    let w = (rect.width() * 0.32).max(24.0);
    let x = rect.left() + (rect.width() - w) * progress;
    let bar = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(w, rect.height()));
    ui.painter().rect_filled(bar, r, ACCENT.linear_multiply(0.85));
    ui.ctx().request_repaint_after(Duration::from_millis(33));
}

fn phase_for(state: RunState) -> (&'static str, &'static str) {
    match state {
        RunState::Stopped => ("空闲", "点击「开始采集」启动只读采集"),
        RunState::Starting => ("正在启动", "初始化本地服务…"),
        RunState::LaunchingBrowser => ("等待浏览器", "请在浏览器内登录/进入直播间"),
        RunState::Reconnecting => ("连接页面", "正在查找直播间窗口"),
        RunState::SwitchingRoom => ("切换直播间", "正在切换到新房间"),
        RunState::Connected => ("采集中", "已连接，等待新事件"),
        RunState::Stopping => ("停止中", "正在保存缓存并断开"),
    }
}

// ============================================================
// 界面：右侧事件区
// ============================================================

impl App {
    fn event_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().frame(Frame::NONE.fill(PAGE).inner_margin(Margin { left: 18, right: 22, top: 14, bottom: 12 })).show(ctx, |ui| {
            if self.cache_dirty { self.rebuild_cache(); }
            self.stats_row(ui);
            ui.add_space(10.0);
            self.toolbar(ui);
            ui.add_space(8.0);
            // 先把底部诊断区的高度留出来，事件卡片才能精确撑满剩余空间。
            let log_h = if self.logs_open { 150.0 } else { 46.0 };
            let events_h = (ui.available_height() - log_h - 8.0).max(180.0);
            self.events_card(ui, events_h);
            ui.add_space(8.0);
            self.footer_bar(ui);
        });
        if self.catalog_open {
            self.catalog_window(ctx);
        }
    }

    /// 顶部计数条：6 张等宽统计卡 + 在线人数/连接信息。
    fn stats_row(&mut self, ui: &mut egui::Ui) {
        let items: [(&str, u64, Color32); 6] = [
            ("弹幕", self.counts.comment, EventFilter::Comment.dot()),
            ("礼物", self.counts.gift, EventFilter::Gift.dot()),
            ("点赞 · 直读", self.counts.like, EventFilter::Like.dot()),
            ("进场", self.counts.join, EventFilter::Join.dot()),
            ("关注", self.counts.follow, EventFilter::Follow.dot()),
            ("点赞 · 规则分配", self.counts.allocated_like, WARN),
        ];
        // 等宽栅格：6 张卡片 + 5 个间隔精确铺满内容宽度，避免最后一张被挤到边缘。
        let spacing = 10.0;
        let width = ui.available_width();
        let card_w = ((width - spacing * 5.0) / 6.0).floor();
        let total_w = card_w * 6.0 + spacing * 5.0;
        let (row_rect, _) = ui.allocate_exact_size(Vec2::new(width, 66.0), Sense::hover());
        let x0 = row_rect.left() + ((width - total_w) * 0.5).max(0.0);
        let painter = ui.painter().clone();
        for (i, (label, value, accent)) in items.into_iter().enumerate() {
            let left = x0 + i as f32 * (card_w + spacing);
            let rect = Rect::from_min_size(Pos2::new(left, row_rect.top()), Vec2::new(card_w, row_rect.height()));
            painter.rect_filled(rect, CornerRadius::same(RADIUS_CARD), PAPER);
            painter.rect_stroke(rect, CornerRadius::same(RADIUS_CARD), Stroke::new(1.0_f32, LINE), egui::StrokeKind::Inside);
            let bar = Rect::from_min_size(Pos2::new(rect.left() + 12.0, rect.top() + 17.0), Vec2::new(3.0, rect.height() - 34.0));
            painter.rect_filled(bar, CornerRadius::same(2), accent);
            painter.text(Pos2::new(rect.left() + 22.0, rect.top() + 13.0), Align2::LEFT_TOP, label, FontId::proportional(11.5), MUTED);
            painter.text(Pos2::new(rect.left() + 22.0, rect.bottom() - 13.0), Align2::LEFT_BOTTOM, value.to_string(), FontId::proportional(21.0), INK);
        }
        ui.add_space(6.0);
        // 细信息行：在线人数 + 本机连接 + DOM 快照/协议帧 + 解码异常。
        ui.horizontal(|ui| {
            ui.set_max_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = 6.0;
            status_dot(ui, if self.state == RunState::Connected { SUCCESS } else { FAINT }, 3.5);
            ui.label(RichText::new(format!("在线人数（判读值） {}", self.people)).size(12.0).color(MUTED));
            info_sep(ui);
            ui.label(RichText::new(format!("游戏连接 {}", self.clients_count)).size(12.0).color(MUTED));
            info_sep(ui);
            ui.label(RichText::new(format!("DOM 快照 {}", self.counts.stats)).size(12.0).color(MUTED));
            info_sep(ui);
            ui.label(RichText::new(format!("协议帧 {}", self.counts.protocol_frames)).size(12.0).color(MUTED));
            if self.counts.decode_errors > 0 {
                info_sep(ui);
                pill(ui, RichText::new(format!("解码异常 {}", self.counts.decode_errors)).size(11.5).color(DANGER).strong(), DANGER_SOFT, None);
            }
        });
    }

    /// 分类 Tab + 礼物目录入口 + 搜索。
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        Frame::NONE.fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(RADIUS_CARD)).inner_margin(Margin::symmetric(10, 7)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let counts = self.cache.tab_counts;
                let tabs = [
                    (EventFilter::All, counts[0]),
                    (EventFilter::Comment, counts[1]),
                    (EventFilter::Gift, counts[2]),
                    (EventFilter::Like, counts[3]),
                    (EventFilter::Join, counts[4]),
                    (EventFilter::Follow, counts[5]),
                ];
                for (filter, count) in tabs {
                    let active = self.filter == filter;
                    let text = RichText::new(format!("{} {}", filter.label(), count)).size(12.5);
                    if chip_button(ui, text, active, 28.0).clicked() { self.filter = filter; }
                }
                ui.add_space(4.0);
                // 右侧：搜索 + 礼物目录按钮
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let catalog_label = format!("礼物目录 · {}", GiftCatalog::global().len());
                    let open = self.catalog_open;
                    if chip_button(ui, RichText::new(catalog_label).size(12.5).color(if open { Color32::WHITE } else { ACCENT }).strong(), open, 28.0).clicked() {
                        self.catalog_open = !self.catalog_open;
                    }
                    ui.add_space(6.0);
                    let clear = !self.search.trim().is_empty();
                    let mut search = self.search.clone();
                    let resp = ui.add(egui::TextEdit::singleline(&mut search).hint_text("搜索昵称 / 内容 / 礼物").desired_width(176.0).margin(Margin::symmetric(9, 5)).font(FontId::proportional(12.5)));
                    if resp.changed() { self.search = search; }
                    if clear {
                        // 清除按钮紧贴搜索框右侧，视觉上嵌在框内。
                        if ui.add(egui::Button::new(RichText::new("✕").size(11.0).color(MUTED)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).min_size(Vec2::new(22.0, 22.0))).on_hover_text("清除搜索").clicked() {
                            self.search.clear();
                        }
                    }
                });
            });
        });
    }

    /// 事件列表卡片：表头 + 滚动行 + 空态。
    fn events_card(&mut self, ui: &mut egui::Ui, total_h: f32) {
        let visible: Vec<usize> = {
            let query = self.search.trim().to_lowercase();
            self.cache.items.iter().enumerate().filter(|(_, row)| {
                let kind_ok = match self.filter {
                    EventFilter::All => true,
                    EventFilter::Comment => matches!(row.body, RowBody::Comment { .. }),
                    EventFilter::Gift => matches!(row.body, RowBody::Gift { .. }),
                    EventFilter::Like => matches!(row.body, RowBody::Like { .. }),
                    EventFilter::Join => matches!(row.body, RowBody::Join),
                    EventFilter::Follow => matches!(row.body, RowBody::Follow),
                };
                kind_ok && (query.is_empty() || row.search.contains(&query))
            }).map(|(index, _)| index).collect()
        };
        let show_totals = self.filter == EventFilter::Gift && !self.cache.gift_totals.items.is_empty();
        let totals_h = if show_totals { if self.gift_totals_open { 112.0 } else { 42.0 } } else { 0.0 };
        let header_h = 34.0;
        let list_max_h = (total_h - header_h - totals_h - 28.0).max(140.0);
        let outer = Frame::NONE
            .fill(PAPER)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(CornerRadius::same(RADIUS_CARD))
            .inner_margin(Margin::same(14))
            .shadow(soft_shadow())
            .show(ui, |ui| {
            ui.set_min_size(Vec2::new(ui.available_width(), total_h - 28.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            // 表头
            let (head_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), header_h), Sense::hover());
            let inner = head_rect.shrink2(Vec2::new(12.0, 0.0));
            let mut grid = RowGrid::new(inner);
            let col_avatar = grid.take(W_AVATAR + 10.0);
            let col_kind = grid.take(W_KIND);
            let col_name = grid.take(W_NAME);
            let col_body = grid.rest(W_SOURCE);
            let col_source = grid.take(W_SOURCE);
            let head_painter = ui.painter().clone();
            let _ = head_painter;
            for (rect, title) in [(&col_avatar, "观众"), (&col_kind, "类型"), (&col_name, "昵称"), (&col_body, "内容"), (&col_source, "来源")] {
                text_at(ui, *rect, title, 11.5, FAINT, false, false);
            }
            let line_y = head_rect.bottom() - 0.5;
            ui.painter().hline(inner.left()..=inner.right(), line_y, Stroke::new(1.0_f32, LINE));
            let _ = col_avatar;

            if self.events.is_empty() {
                self.empty_state(ui, list_max_h);
                return;
            }
            if show_totals {
                self.gift_totals_strip(ui);
                ui.add_space(6.0);
            }
            if visible.is_empty() {
                empty_filter_state(ui, list_max_h, &mut self.filter, &mut self.search);
                return;
            }
            let row_width = ui.available_width();
            let rows: Vec<RowItem> = visible.iter().map(|i| self.cache.items[*i].clone()).collect();
            let avatars = &mut self.avatars;
            let gift_textures = &mut self.gift_textures;
            egui::ScrollArea::vertical()
                .id_salt(("event-scroll", self.filter))
                .auto_shrink([false, false])
                .max_height(list_max_h)
                .show_rows(ui, ROW_H, rows.len(), |ui, range| {
                    let ctx = ui.ctx().clone();
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row_idx in range {
                        let row = &rows[row_idx];
                        let (row_rect, row_resp) = ui.allocate_exact_size(Vec2::new(row_width, ROW_H), Sense::hover());
                        let inner = row_rect.shrink2(Vec2::new(10.0, 0.0));
                        if row_resp.hovered() {
                            ui.painter().rect_filled(inner.expand2(Vec2::new(2.0, 0.0)), CornerRadius::same(6), Color32::from_rgb(247, 249, 252));
                        }
                        let y = row_rect.top();
                        let mut grid = RowGrid::new(Rect::from_min_size(Pos2::new(inner.left(), y), Vec2::new(inner.width(), ROW_H)));
                        // 1) 头像
                        let avatar_col = grid.col(W_AVATAR + 10.0);
                        let avatar_rect = Rect::from_center_size(Pos2::new(avatar_col.left() + AVATAR_PX / 2.0, avatar_col.center().y), Vec2::splat(AVATAR_PX));
                        let url = row.avatar.as_deref();
                        draw_avatar(ui, avatars, avatar_rect, &row.name, url);
                        // 2) 类型标记（文字 + 时间作为第二行小字）
                        let kind_col = grid.col(W_KIND);
                        let tag = row.body.kind();
                        let tag_rect = Rect::from_min_size(Pos2::new(kind_col.left(), kind_col.top() + 9.0), Vec2::new(40.0, 18.0));
                        ui.painter().rect_filled(tag_rect, CornerRadius::same(5), tag.soft());
                        ui.painter().text(tag_rect.center(), Align2::CENTER_CENTER, tag.label(), FontId::proportional(11.0), tag.color());
                        text_at(ui, Rect::from_min_size(Pos2::new(kind_col.left(), kind_col.top() + 27.0), Vec2::new(W_KIND, 14.0)), &clock_time(row.ts), 10.5, FAINT, false, false);
                        // 3) 昵称
                        let name_col = grid.col(W_NAME);
                        text_at(ui, Rect::from_min_size(Pos2::new(name_col.left(), y), Vec2::new(W_NAME - 8.0, ROW_H)), &row.name, 13.5, INK, true, false);
                        // 4) 正文（礼物行含 图标 + 文案 + 价格对齐右侧）
                        let body_col = grid.rest(W_SOURCE);
                        match &row.body {
                            RowBody::Gift { gift, count, unit, total, emoji, info, .. } => {
                                draw_gift_icon(ui, gift_textures, &ctx, *info, gift, emoji, Rect::from_center_size(Pos2::new(body_col.left() + GIFT_ICON / 2.0, body_col.center().y), Vec2::splat(GIFT_ICON)));
                                let text_left = body_col.left() + GIFT_ICON + 8.0;
                                // 价格块：总价列固定 84 宽（右对齐到「内容」列右缘），单价列在其左侧 62 宽。
                                let block_right = body_col.right() - 6.0;
                                let total_rect = Rect::from_min_size(Pos2::new(block_right - 84.0, y), Vec2::new(84.0, ROW_H));
                                let unit_rect = Rect::from_min_size(Pos2::new(total_rect.left() - 62.0, y), Vec2::new(58.0, ROW_H));
                                let name_rect = Rect::from_min_max(Pos2::new(text_left, y), Pos2::new(unit_rect.left() - 6.0, y + ROW_H));
                                text_at(ui, name_rect, &format!("{gift} ×{count}"), 13.5, INK, true, false);
                                match (unit, total) {
                                    (Some(unit), Some(total)) => {
                                        text_at(ui, unit_rect, &format!("{unit}钻/个"), 11.5, MUTED, false, true);
                                        text_at(ui, total_rect, &format!("共 {total} 钻"), 12.5, WARN, true, true);
                                    }
                                    _ => {
                                        text_at(ui, total_rect, "价格未知", 12.0, FAINT, false, true);
                                    }
                                }
                            }
                            RowBody::Comment { text } => {
                                text_at(ui, Rect::from_min_size(Pos2::new(body_col.left(), y), Vec2::new(body_col.width(), ROW_H)), text, 13.5, INK, false, false);
                            }
                            RowBody::Like { count } => {
                                text_at(ui, Rect::from_min_size(Pos2::new(body_col.left(), y), Vec2::new(body_col.width(), ROW_H)), &format!("为直播间点赞  +{count}"), 13.0, MUTED, false, false);
                            }
                            RowBody::Join => {
                                text_at(ui, Rect::from_min_size(Pos2::new(body_col.left(), y), Vec2::new(body_col.width(), ROW_H)), "进入直播间", 13.0, MUTED, false, false);
                            }
                            RowBody::Follow => {
                                text_at(ui, Rect::from_min_size(Pos2::new(body_col.left(), y), Vec2::new(body_col.width(), ROW_H)), "关注了主播", 13.0, MUTED, false, false);
                            }
                        }
                        // 5) 来源徽章（右对齐）
                        let source_col = grid.take(W_SOURCE);
                        let (label, col, bg) = match row.provenance {
                            Provenance::Mock => ("模拟", ACCENT, ACCENT_SOFT),
                            Provenance::DomInferred => ("DOM", WARN, WARN_SOFT),
                            Provenance::ProtocolObserved => ("协议", SUCCESS, SUCCESS_SOFT),
                            Provenance::AllocatedLike => ("规则", DANGER, DANGER_SOFT),
                        };
                        let badge_rect = Rect::from_min_size(Pos2::new(source_col.right() - 44.0, row_rect.center().y - 10.0), Vec2::new(42.0, 20.0));
                        ui.painter().rect_filled(badge_rect, CornerRadius::same(5), bg);
                        ui.painter().text(badge_rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), col);
                        // 行分隔线（细分隔）
                        ui.painter().hline(row_rect.left() + 10.0..=row_rect.right() - 10.0, row_rect.bottom() - 0.5, Stroke::new(1.0_f32, Color32::from_rgb(238, 241, 246)));
                    }
                });
        });
        let outer_h = outer.response.rect.height();
        let _ = outer_h;
    }

    fn empty_state(&mut self, ui: &mut egui::Ui, height: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height.max(180.0)), Sense::hover());
        let center = rect.center();
        // 简单插图：圆角方框 + 三条“弹幕”短线
        let icon_rect = Rect::from_center_size(Pos2::new(center.x, center.y - 26.0), Vec2::new(58.0, 44.0));
        ui.painter().rect_filled(icon_rect, CornerRadius::same(12), SUBTLE);
        ui.painter().rect_stroke(icon_rect, CornerRadius::same(12), Stroke::new(1.0_f32, LINE), egui::StrokeKind::Inside);
        for (i, w) in [26.0_f32, 18.0, 22.0].iter().enumerate() {
            let r = Rect::from_min_size(Pos2::new(icon_rect.left() + 11.0, icon_rect.top() + 9.0 + i as f32 * 10.0), Vec2::new(*w, 4.0));
            ui.painter().rect_filled(r, CornerRadius::same(2), Color32::from_rgb(214, 222, 235));
        }
        let running = self.active.is_some();
        let (title, desc) = if running {
            ("采集已启动，等待新事件", "确认浏览器已登录、直播间有新弹幕 / 礼物 / 点赞。来源会标注 DOM 推断、协议直读或规则分配。")
        } else {
            ("还没有事件", "在左侧填写直播间链接或房间号，点击「开始采集」。")
        };
        ui.painter().text(Pos2::new(center.x, center.y + 22.0), Align2::CENTER_CENTER, title, FontId::proportional(15.0), INK);
        // 描述可能较长，用居中的 Label 排版。
        let desc_rect = Rect::from_center_size(Pos2::new(center.x, center.y + 52.0), Vec2::new((rect.width() - 60.0).min(460.0), 44.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(desc_rect), |ui| {
            ui.vertical_centered(|ui| {
                ui.add(egui::Label::new(RichText::new(desc).size(12.5).color(MUTED)).wrap());
            });
        });
    }

    /// 「礼物」分类顶部：已捕获礼物概览（总件数 / 总价值） + 横向滚动的礼物卡。
    fn gift_totals_strip(&mut self, ui: &mut egui::Ui) {
        let totals = &self.cache.gift_totals;
        let summary = format!("{} 种礼物 · {} 件{}", totals.items.len(), totals.count, if totals.price_known { format!(" · 已知价格小计 {} 钻", totals.total_price) } else { " · 价格未知".to_string() });
        let items = totals.items.clone();
        Frame::NONE.fill(SUBTLE).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(9)).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("已捕获礼物").size(12.5).color(INK).strong());
                if ui.small_button(if self.gift_totals_open { "收起 ▴" } else { "展开 ▾" }).clicked() { self.gift_totals_open = !self.gift_totals_open; }
                ui.label(RichText::new(summary).size(11.5).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new("按总价排序 · 单价来自礼物目录").size(11.0).color(FAINT));
                });
            });
            if !self.gift_totals_open { return; }
            ui.add_space(5.0);
            egui::ScrollArea::horizontal().id_salt("gift-totals").auto_shrink([false, true]).show(ui, |ui| {
                let ctx = ui.ctx().clone();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for item in &items {
                        let (card_rect, card_response) = ui.allocate_exact_size(Vec2::new(204.0, 54.0), Sense::hover());
                        ui.painter().rect_filled(card_rect, CornerRadius::same(8), PAPER);
                        ui.painter().rect_stroke(card_rect, CornerRadius::same(8), Stroke::new(1.0_f32, LINE), egui::StrokeKind::Inside);
                        let icon_rect = Rect::from_center_size(Pos2::new(card_rect.left() + 24.0, card_rect.center().y), Vec2::splat(30.0));
                        draw_gift_icon(ui, &mut self.gift_textures, &ctx, item.best, &item.name, &item.emoji, icon_rect);
                        let name_rect = Rect::from_min_size(Pos2::new(card_rect.left() + 47.0, card_rect.top() + 5.0), Vec2::new(149.0, 23.0));
                        text_at(ui, name_rect, &format!("{} ×{}", item.name, item.count), 12.0, INK, true, false);
                        let line = match (item.unit, item.total) {
                            (Some(unit), Some(total)) => format!("{unit}钻/个 · 共 {total}钻"),
                            _ => "价格未知".to_string(),
                        };
                        text_at(ui, name_rect.translate(Vec2::new(0.0, 21.0)), &line, 10.5, if item.total.is_some() { WARN } else { FAINT }, false, false);
                        card_response.on_hover_text(format!("{} ×{} · {line}", item.name, item.count));
                    }
                });
            });
        });
    }

    /// 底部：诊断日志折叠条。
    fn footer_bar(&mut self, ui: &mut egui::Ui) {
        card_frame().inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (dot_color, last_error) = (if self.logs.back().is_some_and(|l| l.error) { DANGER } else { FAINT }, self.logs.back().is_some_and(|l| l.error));
                let toggle_label = if self.logs_open { "▾ 诊断日志" } else { "▸ 诊断日志" };
                if ui.add(egui::Button::new(RichText::new(format!("{toggle_label} ({})", self.logs.len())).size(12.5).color(INK)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).corner_radius(CornerRadius::same(6))).clicked() {
                    self.logs_open = !self.logs_open;
                }
                if !self.logs_open {
                    status_dot(ui, dot_color, 3.0);
                    let preview = self.logs.back().map_or_else(|| "暂无日志".to_string(), |l| format!("[{}] {}", l.time, l.text));
                    ui.add(egui::Label::new(RichText::new(preview.chars().take(120).collect::<String>()).size(12.0).color(if last_error { DANGER } else { MUTED })).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("状态更新于 {}", ago(self.stats_updated))).size(11.0).color(FAINT));
                    });
                }
            });
            if self.logs_open {
                ui.add_space(4.0);
                Frame::NONE.fill(SUBTLE).corner_radius(CornerRadius::same(7)).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt("log-scroll").max_height(96.0).auto_shrink([false, true]).stick_to_bottom(true).show(ui, |ui| {
                        if self.logs.is_empty() {
                            ui.label(RichText::new("暂无日志").size(12.0).color(FAINT));
                        }
                        for entry in &self.logs {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&entry.time).font(FontId::monospace(11.0)).color(FAINT));
                                ui.add(egui::Label::new(RichText::new(&entry.text).size(12.0).color(if entry.error { DANGER } else { MUTED })).wrap());
                            });
                        }
                    });
                });
            }
        });
    }
}

fn info_sep(ui: &mut egui::Ui) { ui.label(RichText::new("·").size(12.0).color(Color32::from_rgb(190, 196, 208))); }

fn ago(instant: Instant) -> String {
    let secs = instant.elapsed().as_secs();
    if secs < 5 { "刚刚".into() } else { format!("{secs} 秒前") }
}

fn empty_filter_state(ui: &mut egui::Ui, height: f32, filter: &mut EventFilter, search: &mut String) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height.max(180.0)), Sense::hover());
    let center = rect.center();
    ui.painter().text(Pos2::new(center.x, center.y - 14.0), Align2::CENTER_CENTER, "当前分类或搜索条件下没有事件", FontId::proportional(14.0), INK);
    let btn_rect = Rect::from_center_size(Pos2::new(center.x, center.y + 22.0), Vec2::new(120.0, 30.0));
    let response = ui.interact(btn_rect, ui.id().with("clear-filter"), Sense::click());
    ui.painter().rect_filled(btn_rect, CornerRadius::same(7), if response.hovered() { SUBTLE } else { PAPER });
    ui.painter().rect_stroke(btn_rect, CornerRadius::same(7), Stroke::new(1.0_f32, LINE), egui::StrokeKind::Inside);
    ui.painter().text(btn_rect.center(), Align2::CENTER_CENTER, "查看全部事件", FontId::proportional(12.5), INK);
    if response.hovered() { ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand); }
    if response.clicked() { *filter = EventFilter::All; search.clear(); }
}

// ============================================================
// 界面：礼物目录浮层
// ============================================================

impl App {
    fn catalog_window(&mut self, ctx: &egui::Context) {
        let catalog = GiftCatalog::global();
        let screen = ctx.screen_rect();
        let width = (screen.width() * 0.52).clamp(520.0, 720.0);
        let height = (screen.height() * 0.72).clamp(420.0, 620.0);
        let mut open = self.catalog_open;
        let mut close_requested = false;
        egui::Window::new("礼物目录")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(Vec2::new(width, height))
            .min_size(Vec2::new(460.0, 360.0))
            .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, 10.0))
            .frame(Frame::NONE.fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).shadow(Shadow { offset: [0, 14], blur: 36, spread: 0, color: Color32::from_black_alpha(46) }))
            .show(ctx, |ui| {
                // 头部
                ui.horizontal(|ui| {
                    ui.label(RichText::new("礼物目录").size(16.0).color(INK).strong());
                    ui.add_space(2.0);
                    ui.label(RichText::new(format!("共 {} 个礼物 · 价格为单次赠送（钻），来自本地素材清单", catalog.len())).size(11.5).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("关闭").size(12.0)).fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(6))).clicked() { close_requested = true; }
                    });
                });
                ui.add_space(8.0);
                // Tab（与本地素材清单的 tabs 字段对应）
                const ORDER: [&str; 7] = ["全部", "推荐", "发现", "嘉年华", "粉丝团", "等级", "展馆"];
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for tab in ORDER {
                        let exists = tab == "全部" || catalog.all().iter().any(|g| g.tabs.iter().any(|t| t == tab));
                        if !exists { continue; }
                        let active = self.catalog_tab == tab;
                        let label = if tab == "全部" { format!("全部 {}", catalog.len()) } else { format!("{tab}") };
                        if chip_button(ui, RichText::new(label).size(12.0), active, 26.0).clicked() { self.catalog_tab = tab.to_string(); }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.catalog_query).hint_text("搜索礼物名称或分类…").desired_width(200.0).margin(Margin::symmetric(9, 5)).font(FontId::proportional(12.5)));
                    if !self.catalog_query.trim().is_empty() && ui.add(egui::Button::new(RichText::new("清除").size(12.0)).fill(PAPER).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(CornerRadius::same(6))).clicked() { self.catalog_query.clear(); }
                });
                ui.add_space(8.0);
                let query = self.catalog_query.trim().to_lowercase();
                let selected: Vec<(usize, &'static GiftInfo)> = catalog.all().iter().enumerate().filter(|(_, gift)| {
                    let tab_ok = self.catalog_tab == "全部" || gift.tabs.iter().any(|t| t == &self.catalog_tab);
                    let query_ok = query.is_empty() || gift.name.to_lowercase().contains(&query) || gift.tabs.iter().any(|t| t.to_lowercase().contains(&query));
                    tab_ok && query_ok
                }).collect();
                let avail_h = (ui.available_height() - 4.0).max(160.0);
                if selected.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| { ui.label(RichText::new("当前分类或搜索条件下没有礼物").size(13.0).color(MUTED)); });
                    return;
                }
                egui::ScrollArea::vertical().id_salt("catalog-scroll").auto_shrink([false, false]).max_height(avail_h).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                        for (index, gift) in selected {
                            let texture = catalog_thumbnail_texture(&mut self.gift_textures, ui.ctx(), index, catalog);
                            let (card_rect, resp) = ui.allocate_exact_size(Vec2::new(92.0, 104.0), Sense::hover());
                            ui.painter().rect_filled(card_rect, CornerRadius::same(9), if resp.hovered() { Color32::from_rgb(246, 248, 252) } else { Color32::from_rgb(250, 251, 253) });
                            ui.painter().rect_stroke(card_rect, CornerRadius::same(9), Stroke::new(1.0_f32, if resp.hovered() { Color32::from_rgb(180, 196, 222) } else { LINE }), egui::StrokeKind::Inside);
                            let thumb = Rect::from_center_size(Pos2::new(card_rect.center().x, card_rect.top() + 36.0), Vec2::splat(46.0));
                            if let Some(texture) = texture {
                                egui::Image::from_texture(&texture).fit_to_exact_size(Vec2::splat(46.0)).corner_radius(8).paint_at(ui, thumb);
                            } else {
                                ui.painter().text(thumb.center(), Align2::CENTER_CENTER, &gift.emoji, FontId::proportional(30.0), INK);
                            }
                            text_at(ui, Rect::from_min_size(Pos2::new(card_rect.left() + 6.0, card_rect.top() + 62.0), Vec2::new(80.0, 18.0)), &truncate_chars(&gift.name, 7), 12.0, INK, true, false);
                            let price = if gift.price > 0 { format!("{} 钻", gift.price) } else { "价格未知".into() };
                            let price_rect = Rect::from_min_size(Pos2::new(card_rect.left() + 6.0, card_rect.top() + 80.0), Vec2::new(80.0, 16.0));
                            text_at(ui, price_rect, &price, 11.0, if gift.price > 0 { WARN } else { FAINT }, gift.price > 0, false);
                            if resp.hovered() {
                                let tip = format!("{}\n单价：{}\n分类：{}", gift.name, price, if gift.tabs.is_empty() { "未分类".to_string() } else { gift.tabs.join(" / ") });
                                resp.on_hover_text(tip);
                            }
                        }
                    });
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) { close_requested = true; }
        self.catalog_open = open && !close_requested;
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max { text.to_string() } else { text.chars().take(max).collect::<String>() + "…" }
}

// ============================================================
// 其余工具
// ============================================================

static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

/// 仅调试构建 + `RUST_LIVE_PREVIEW=1` 使用：一组带明确来源标注的合成事件，
/// 用于离线检查事件行/礼物行/头像/价格的排版（来源全部标为 Mock，不冒充真实采集）。
#[cfg(debug_assertions)]
fn preview_events() -> Vec<AudienceEvent> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let room = "preview".to_string();
    let mut out = Vec::new();
    let mut push = |seq: u64, kind: EventKind, name: &str, provenance: Provenance, avatar: Option<&str>| {
        let _ = provenance; // 离线预览永远标为合成数据，不冒充协议直读或页面采集。
        out.push(AudienceEvent { seq, source_seq: seq, kind, name: name.into(), avatar: avatar.map(str::to_string), ts: now.saturating_sub((12 - seq) * 900), provenance: Provenance::Mock, room: room.clone() });
    };
    push(1, EventKind::Comment { text: "主播今天状态太好了！".into() }, "奶茶三分糖", Provenance::DomInferred, None);
    push(2, EventKind::Like { count: 3 }, "夜猫子_Lee", Provenance::ProtocolObserved, None);
    push(3, EventKind::gift("小心心", 5), "小明同学", Provenance::ProtocolObserved, None);
    push(4, EventKind::gift("嘉年华", 1), "星辰大海", Provenance::DomInferred, None);
    push(5, EventKind::Like { count: 1 }, "路人甲", Provenance::AllocatedLike, None);
    push(6, EventKind::Join, "风一样的男子", Provenance::DomInferred, None);
    push(7, EventKind::Follow, "阿强", Provenance::ProtocolObserved, None);
    push(8, EventKind::gift("玫瑰", 10), "小红薯", Provenance::ProtocolObserved, None);
    push(9, EventKind::gift("跑车", 2), "一个名字特别特别长的观众昵称", Provenance::DomInferred, None);
    push(10, EventKind::Comment { text: "这是一条比较长的弹幕文本内容，用来检查列宽截断是否正常显示而不遮挡来源徽章".into() }, "测试观众", Provenance::DomInferred, None);
    push(11, EventKind::Gift { gift: "未收录的神秘礼物".into(), count: 1, gift_price: None, gift_price_known: Some(false), gift_icon: None }, "新观众", Provenance::DomInferred, None);
    out
}

/// 仅调试预览：一个只占位、不发事件的句柄 + 一个「永不关闭」的更新通道。
/// 注意：发送端必须随句柄一起保留（放进 CollectorHandle 的 updates 广播里），
/// 否则发送端被丢弃会让接收端立即 Closed，界面下一帧就会误判为「采集已停止」。
#[cfg(debug_assertions)]
fn preview_placeholders() -> (CollectorHandle, broadcast::Receiver<Update>) {
    let runtime = RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("Tokio runtime"));
    let (events_tx, _events_rx) = broadcast::channel(8);
    let mut handle = runtime.block_on(async {
        CollectorHandle::create(StartMode::Mock { interval_ms: 3_600_000 }, events_tx).await.expect("preview handle")
    });
    // 句柄内部持有自己的 updates 发送端，这里只取一个订阅，不另建会立刻失效的通道。
    let updates = handle.updates();
    (handle, updates)
}

fn parse_cdp_ports(text: &str) -> Option<Vec<u16>> {
    let mut ports = Vec::new();
    for part in text.split(|c: char| c == ',' || c == '，' || c == ' ' || c == ';') {
        let part = part.trim();
        if part.is_empty() { continue; }
        let port: u16 = part.parse().ok()?;
        if port < 1024 || ports.contains(&port) { return None; }
        ports.push(port);
    }
    (!ports.is_empty()).then_some(ports)
}

fn describe_detected_browser(override_path: &str) -> String {
    let candidate = (!override_path.trim().is_empty()).then(|| PathBuf::from(override_path.trim()));
    match collector::detect_browser_label(candidate.as_deref()) {
        Some((path, label)) => format!("已检测到 {label}：{}", path.display()),
        None => "未检测到 Chrome/Edge，请填写浏览器路径".into(),
    }
}

fn clock_time(ts: u64) -> String {
    let seconds = (ts / 1000) % 86_400;
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

fn chrono_time_now() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{:02}:{:02}:{:02}", now % 86_400 / 3600, now % 3600 / 60, now % 60)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_updates(ctx);
        if self.avatars.poll() { ctx.request_repaint(); }
        self.header(ctx);
        self.controls(ctx);
        self.event_panel(ctx);
        if let Some(mut rx) = self.client_probe.take() {
            if let Ok(count) = rx.try_recv() { self.clients_count = count; }
            else { self.client_probe = Some(rx); }
        }
        if self.client_probe.is_none() && self.active.is_some() && self.next_clients_check <= Instant::now() {
            self.next_clients_check = Instant::now() + Duration::from_millis(800);
            if let Some(port) = self.active.as_ref().map(|a| a.port) {
                let url = format!("http://127.0.0.1:{port}/health");
                let (tx, rx) = tokio::sync::oneshot::channel();
                RUNTIME.get().expect("runtime").spawn(async move {
                    let value = tokio::task::spawn_blocking(move || -> Option<serde_json::Value> {
                        let response = reqwest::blocking::Client::builder().no_proxy().connect_timeout(Duration::from_millis(150))
                            .timeout(Duration::from_millis(500)).build().ok()?.get(url).send().ok()?;
                        if response.status().is_success() && response.content_length().unwrap_or(1) <= 1024 {
                            response.json::<serde_json::Value>().ok()
                        } else { None }
                    }).await;
                    let count = value.ok().flatten().and_then(|v| v["clients"].as_u64()).unwrap_or(0) as usize;
                    let _ = tx.send(count);
                });
                self.client_probe = Some(rx);
            }
        }
        let animating = matches!(self.state, RunState::Starting | RunState::LaunchingBrowser | RunState::Reconnecting | RunState::SwitchingRoom | RunState::Stopping);
        if animating || self.state == RunState::Connected {
            ctx.request_repaint_after(Duration::from_millis(if animating { 33 } else { 100 }));
        } else {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // 不透明页面底色清屏，避免 GL 默认的近黑半透明缓冲在边角/首次绘制时透出来。
        PAGE.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop();
        self.active.take();
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        centered: true,
        viewport: egui::ViewportBuilder::default().with_title("直播采集测试台 · Rust").with_inner_size([1180.0, 780.0]).with_min_inner_size([980.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native("直播采集测试台 · Rust", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
