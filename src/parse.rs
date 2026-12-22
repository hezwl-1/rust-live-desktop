//! Read-only event parsing and rule-based like allocation.
//! Like attribution based on DOM increments is deliberately kept separate from direct data.

const SYSTEM_HINTS: &[&str] = &[
    "欢迎来到直播间", "直播间公告", "系统消息", "管理员", "直播已结束", "主播暂时离开",
    "理性消费", "未成年人", "谨防诈骗", "绿色直播",
];

pub fn norm_key(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace())
        .filter(|c| !matches!(c, '\u{1F000}'..='\u{1FAFF}' | '\u{2600}'..='\u{27BF}' | '\u{FE0F}' | '\u{200D}'))
        .filter(|c| !"·•・~～*✿❀♡♥★☆♪♫".contains(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn is_junk_name(name: &str) -> bool {
    let n = name.trim();
    let lower = n.to_lowercase();
    n.is_empty()
        || n.chars().count() > 30
        || n.chars().all(|c| c.is_numeric() || c.is_whitespace() || ".,，。:：x×".contains(c))
        || ["http:", "https:", "www.", ".com", ".cn"].iter().any(|s| lower.contains(s))
        || SYSTEM_HINTS.iter().any(|hint| n.contains(hint))
        || ["系统", "官方", "抖音", "直播间", "主播", "管理员", "小助手"].contains(&n)
        || !n.chars().any(char::is_alphanumeric)
}

pub fn parse_like(text: &str) -> Option<u64> {
    let s = text.replace(',', "");
    let clean = s.trim();
    let digit_end = clean.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(clean.len());
    let number = clean[..digit_end].parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    let suffix = clean[digit_end..].trim();
    let multiplier = if suffix.starts_with('亿') { 100_000_000.0 } else if suffix.starts_with('万') { 10_000.0 } else { 1.0 };
    Some((number * multiplier).round() as u64)
}

/// Returns lines not seen before. The seen set is a small LRU-ish ring: the
/// oldest tracked lines are dropped first so a chat line that repeats after a
/// long pause still produces a fresh event instead of being suppressed forever.
pub fn diff_new(seen: &mut std::collections::HashSet<String>, lines: &[String], cap: usize) -> Vec<String> {
    let mut fresh = Vec::new();
    for line in lines {
        let sig = line.trim().to_string();
        if sig.is_empty() || !seen.insert(sig.clone()) { continue; }
        fresh.push(sig);
    }
    if seen.len() > cap {
        let mut all: Vec<_> = seen.drain().collect();
        all.sort();
        let start = all.len() - cap / 2;
        seen.extend(all.into_iter().skip(start));
    }
    fresh
}

pub fn gift_signature(name: &str, gift: &str, count: u64) -> String {
    format!("{}|{}|{}", norm_key(name), norm_key(gift), count)
}

pub fn allocate_likes(delta: u64, roster: &[String], cursor: &mut usize, cap: usize) -> Vec<(String, u64)> {
    let names: Vec<String> = roster.iter().filter(|n| !is_junk_name(n)).cloned().collect();
    if delta == 0 || names.is_empty() { return Vec::new(); }
    let mut result: Vec<(String, u64)> = Vec::new();
    let mut remaining = delta;
    let limit = (names.len() as u64).saturating_mul(cap as u64);
    remaining = remaining.min(limit);
    while remaining > 0 {
        let name = &names[*cursor % names.len()];
        *cursor = (*cursor + 1) % names.len();
        let entry = if let Some(v) = result.iter_mut().find(|(n, _)| n == name) { v } else {
            result.push((name.clone(), 0));
            result.last_mut().expect("just pushed")
        };
        let give = (cap as u64).saturating_sub(entry.1).min(remaining);
        entry.1 += give;
        remaining -= give;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_and_filters() {
        assert_eq!(norm_key(" 小 明 ✨"), "小明");
        assert!(is_junk_name("123456"));
        assert!(is_junk_name("系统消息"));
        assert!(!is_junk_name("热心市民"));
        assert_eq!(parse_like("1.2万"), Some(12000));
        assert_eq!(parse_like("1,234"), Some(1234));
        assert_eq!(parse_like("35人"), Some(35));
        assert_eq!(parse_like("无名"), None);
    }
    #[test]
    fn dedup_and_allocate() {
        let mut seen = Default::default();
        assert_eq!(diff_new(&mut seen, &["a".into(), "b".into(), "a".into()], 4000).len(), 2);
        assert_eq!(diff_new(&mut seen, &["a".into(), "c".into()], 4000), vec!["c"]);
        let mut cursor = 0;
        assert_eq!(allocate_likes(10, &["甲".into(), "乙".into(), "丙".into()], &mut cursor, 3),
                   vec![("甲".to_string(), 3), ("乙".to_string(), 3), ("丙".to_string(), 3)]);
    }
}
