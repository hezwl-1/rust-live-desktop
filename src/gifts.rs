//! 礼物目录：名称、价格（钻）、分类与内嵌缩略图。
//!
//! 目录与缩略图由 `tools/prepare_gifts.py` 从本地礼物素材生成，编译期内嵌到可执行文件，
//! 运行时不联网、不读取素材目录。识别到的礼物事件按「归一化名称」查表，给界面和游戏端
//! 补充单次钻石价格；查不到时价格标记为未知，不做推测。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::OnceLock;

const CATALOG_JSON: &[u8] = include_bytes!("../assets/gifts/gifts.json");
/// 所有礼物 56x56 缩略图按偏移顺序拼接成的 JPEG 字节流。
const THUMBS_JPEG: &[u8] = include_bytes!("../assets/gifts/gift-thumbs.jpg");

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GiftInfo {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// 归一化名称键（去空白/标点、小写），与 `parse::norm_key` 同规则。
    pub key: String,
    /// 单次赠送价格，单位「钻」。
    pub price: u64,
    /// 原始价格文本，如 `30000钻`、`1钻`。
    #[serde(rename = "priceText", default)]
    pub price_text: String,
    #[serde(default)]
    pub tabs: Vec<String>,
    #[serde(default = "default_emoji")]
    pub emoji: String,
    /// 缩略图在 `THUMBS_JPEG` 中的字节偏移与长度；0 表示无图。
    #[serde(default)]
    pub off: usize,
    #[serde(default)]
    pub len: usize,
}

fn default_emoji() -> String { "🎁".into() }

#[derive(Deserialize)]
struct RawCatalog {
    size: u32,
    gifts: Vec<GiftInfo>,
}

pub struct GiftCatalog {
    size: u32,
    gifts: Vec<GiftInfo>,
    by_key: HashMap<String, usize>,
}

fn catalog() -> &'static GiftCatalog {
    static CATALOG: OnceLock<GiftCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let raw: RawCatalog = serde_json::from_slice(CATALOG_JSON).expect("embedded gifts.json is valid");
        let mut by_key = HashMap::with_capacity(raw.gifts.len() * 2);
        for (index, gift) in raw.gifts.iter().enumerate() {
            by_key.entry(gift.key.clone()).or_insert(index);
        }
        GiftCatalog { size: raw.size, gifts: raw.gifts, by_key }
    })
}

impl GiftCatalog {
    pub fn global() -> &'static Self { catalog() }
    pub fn len(&self) -> usize { self.gifts.len() }
    pub fn is_empty(&self) -> bool { self.gifts.is_empty() }
    pub fn size(&self) -> u32 { self.size }
    pub fn all(&self) -> &'static [GiftInfo] { &catalog().gifts }

    /// 按归一化名称精确查找。
    pub fn find(&self, name: &str) -> Option<&'static GiftInfo> {
        let key = normalize(name);
        if key.is_empty() {
            return None;
        }
        let index = *self.by_key.get(&key)?;
        catalog().gifts.get(index)
    }

    /// 容错查找：名称可能带有「送出了」前缀、数量后缀（`嘉年华×2`）或装饰符号。
    /// 先精确匹配，再尝试去掉尾部数字、再尝试包含匹配（取名字最长的那个）。
    pub fn resolve(&self, raw: &str) -> Option<&'static GiftInfo> {
        let key = normalize(raw);
        if key.is_empty() {
            return None;
        }
        if let Some(info) = self.find(&key) {
            return Some(info);
        }
        // 去掉尾部数量：如 嘉年华2 / 玫瑰x3
        let trimmed: String = key.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('x').to_string();
        if !trimmed.is_empty() && trimmed != key {
            if let Some(info) = self.find(&trimmed) {
                return Some(info);
            }
        }
        // 包含匹配：输入里出现礼物名（如「嘉年华-全屏」），取最长的礼物名。
        let catalog = catalog();
        let mut best: Option<&GiftInfo> = None;
        for gift in &catalog.gifts {
            if gift.key.chars().count() >= 2 && key.contains(&gift.key) {
                if best.is_none_or(|b| gift.key.chars().count() > b.key.chars().count()) {
                    best = Some(gift);
                }
            }
        }
        best
    }

    /// 缩略图 JPEG 字节；无图时返回空切片。
    pub fn thumbnail(&self, info: &GiftInfo) -> &'static [u8] {
        if info.len == 0 || info.off + info.len > THUMBS_JPEG.len() {
            return &[];
        }
        &THUMBS_JPEG[info.off..info.off + info.len]
    }
}

/// 与 `parse::norm_key` 保持一致：只保留字母数字（含中文），其它字符去掉并转小写。
pub fn normalize(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// 把识别到的礼物名解析为目录信息（价格、图标、分类）。未知礼物返回 None。
pub fn lookup(gift: &str) -> Option<&'static GiftInfo> {
    GiftCatalog::global().resolve(gift)
}

/// 事件里出现的礼物名是否需要从「× 数量」里拆掉数量（用于展示）。
pub fn clean_gift_name(raw: &str) -> String {
    raw.split(['×', 'x', 'X', '*']).next().unwrap_or(raw).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_gifts_prices_and_thumbs() {
        let catalog = GiftCatalog::global();
        assert!(catalog.len() >= 200, "catalog size {}", catalog.len());
        let carnival = catalog.find("嘉年华").expect("嘉年华");
        assert_eq!(carnival.price, 30000);
        assert!(!catalog.thumbnail(carnival).is_empty(), "thumbnail bytes");
        let rocket = catalog.resolve("跑车").expect("跑车");
        assert_eq!(rocket.price, 1200);
        // 未知礼物不猜测价格。
        assert!(catalog.resolve("不存在的礼物").is_none());
    }

    #[test]
    fn resolve_tolerates_suffixes_and_decorations() {
        let catalog = GiftCatalog::global();
        assert_eq!(catalog.resolve("嘉年华×2").map(|g| g.name.as_str()), Some("嘉年华"));
        assert_eq!(catalog.resolve(" 小心心✨ ").map(|g| g.name.as_str()), Some("小心心"));
        assert_eq!(catalog.resolve("玫瑰x10").map(|g| g.name.as_str()), Some("玫瑰"));
        assert_eq!(clean_gift_name("嘉年华×2"), "嘉年华");
    }
}
