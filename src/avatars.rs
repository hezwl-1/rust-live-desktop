//! 观众头像的异步加载与纹理缓存。
//!
//! 头像来自 `AudienceEvent.avatar` 指向的抖音 CDN 地址（DOM 推断或协议直读）。
//! 界面线程只负责“查缓存 / 投递请求”，下载与解码在线程池里完成，完成后通过通道
//! 回传 `TextureHandle`（egui 纹理上传是线程安全的）。下载失败、尺寸过大、
//! 非图片内容或超时都会静默记为失败，界面退回首字圆形徽章，不阻塞、不报错。

use eframe::egui;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};

/// 只缓存最近 N 个头像地址；更早的地址会被重新请求（仍受单地址失败/在途限制）。
const MAX_ENTRIES: usize = 512;
const MAX_BYTES: usize = 1_500_000;

#[derive(Default)]
pub struct AvatarStore {
    textures: HashMap<String, Option<egui::TextureHandle>>,
    order: Vec<String>,
    pending: HashMap<String, bool>,
    failed: HashMap<String, bool>,
    next_attempt: HashMap<String, std::time::Instant>,
    tx: Option<Sender<(String, Option<egui::TextureHandle>)>>,
    rx: Option<Receiver<(String, Option<egui::TextureHandle>)>>,
}

impl AvatarStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_channel(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx);
        self.rx = Some(rx);
    }

    /// 收下后台线程已完成的头像。返回 true 表示有状态变化（可以立即重绘）。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut received = Vec::new();
        if let Some(rx) = self.rx.as_ref() {
            while let Ok(item) = rx.try_recv() { received.push(item); }
        }
        for (url, texture) in received {
            self.pending.remove(&url);
            let ok = texture.is_some();
            self.insert(url.clone(), texture);
            if ok {
                self.failed.remove(&url);
                self.next_attempt.remove(&url);
            } else {
                if self.failed.len() >= MAX_ENTRIES && !self.failed.contains_key(&url) {
                    if let Some(old) = self.failed.keys().next().cloned() {
                        self.failed.remove(&old);
                        self.next_attempt.remove(&old);
                    }
                }
                self.failed.insert(url.clone(), true);
                // 失败后冷却一段时间再允许重试（例如 CDN 临时抖动）。
                self.next_attempt.insert(url, std::time::Instant::now() + std::time::Duration::from_secs(120));
            }
            changed = true;
        }
        changed
    }

    fn insert(&mut self, url: String, texture: Option<egui::TextureHandle>) {
        // 已成功缓存的纹理不会被后来的失败结果覆盖。
        let already_ok = self.textures.get(&url).is_some_and(Option::is_some);
        if already_ok && texture.is_none() {
            return;
        }
        // 失败的地址不常驻缓存，只记失败与冷却时间，下次需要时再重试。
        if texture.is_none() {
            self.textures.remove(&url);
            return;
        }
        if !self.textures.contains_key(&url) {
            self.order.push(url.clone());
        }
        self.textures.insert(url, texture);
        while self.order.len() > MAX_ENTRIES {
            let old = self.order.remove(0);
            self.textures.remove(&old);
            self.failed.remove(&old);
            self.next_attempt.remove(&old);
        }
    }

    /// 查询头像纹理会按需发起下载。返回 None 时界面应画首字徽章。
    pub fn get(&mut self, ctx: &egui::Context, url: &str) -> Option<egui::TextureHandle> {
        let url = url.trim();
        if url.is_empty() || !url.starts_with("https://") {
            return None;
        }
        if let Some(Some(texture)) = self.textures.get(url) {
            return Some(texture.clone());
        }
        if self.failed.contains_key(url) && self.next_attempt.get(url).is_none() {
            return None;
        }
        if self.pending.contains_key(url) {
            return None;
        }
        let now = std::time::Instant::now();
        if let Some(until) = self.next_attempt.get(url) {
            if *until > now {
                return None;
            }
        }
        if self.pending.len() >= 6 {
            // 同时下载数上限，避免滚动列表时一次性发太多请求。
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
            return None;
        }
        self.ensure_channel();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.pending.insert(url.to_string(), true);
        let owned = url.to_string();
        let spawned = std::thread::Builder::new().name("avatar-fetch".into()).spawn(move || {
            let texture = fetch_avatar(&ctx, &owned);
            if let Some(tx) = tx {
                let _ = tx.send((owned, texture));
            }
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.pending.remove(url);
            self.next_attempt.insert(url.to_string(), std::time::Instant::now() + std::time::Duration::from_secs(5));
        }
        None
    }

    /// 仅查询在途状态，不额外发起请求。
    pub fn is_loading(&self, url: &str) -> bool {
        self.pending.contains_key(url.trim())
    }

    /// 丢弃某个地址的缓存，允许重新加载（目前用于列表清空后重新开始采集）。
    pub fn invalidate_failures(&mut self) {
        self.failed.clear();
        self.next_attempt.clear();
    }
}

/// 下载并解码头像；站点要求头像请求带 Referer（直播间页面），否则可能返回 403。
fn fetch_avatar(ctx: &egui::Context, url: &str) -> Option<egui::TextureHandle> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .connect_timeout(std::time::Duration::from_secs(4))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36")
        .build().ok()).as_ref()?;
    let response = client
        .get(url)
        .header(reqwest::header::REFERER, "https://live.douyin.com/")
        .header(reqwest::header::ACCEPT, "image/webp,image/png,image/jpeg")
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response.content_length().is_some_and(|len| len as usize > MAX_BYTES) {
        return None;
    }
    let mut bytes = Vec::new();
    // content_length 可能缺失或不可信：读取过程中同样执行大小上限。
    let mut limited = std::io::Read::take(response, MAX_BYTES as u64 + 1);
    std::io::Read::read_to_end(&mut limited, &mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return None;
    }
    let decoded = image::load_from_memory(&bytes).ok()?;
    // 头像尺寸统一缩到 64px 以内，避免把整张 400×400 原图传进显存。
    let rgba = if decoded.width() > 64 || decoded.height() > 64 {
        image::imageops::resize(&decoded.to_rgba8(), 64, 64, image::imageops::FilterType::Triangle)
    } else {
        decoded.to_rgba8()
    };
    let (width, height) = (rgba.width() as usize, rgba.height() as usize);
    let color = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    Some(ctx.load_texture(format!("avatar-{}", short_hash(url)), color, egui::TextureOptions::LINEAR))
}

fn short_hash(text: &str) -> u64 {
    // FNV-1a，仅用于纹理名去重。
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
