// 弹幕行文本解析与小工具。纯函数，无副作用（diffNew / allocateLikes 会更新传入的状态对象）。

const SYSTEM_HINTS = [
  '欢迎来到直播间',
  '直播间公告',
  '系统消息',
  '管理员',
  '直播已结束',
  '主播暂时离开',
  '理性消费',
  '未成年人',
  '谨防诈骗',
  '绿色直播',
];

/** 昵称归一化：去空格、去装饰性 emoji / 符号、转小写，用于模糊匹配头像缓存。 */
export function normKey(name) {
  if (!name) return '';
  return String(name)
    .replace(/\s+/g, '')
    .replace(/[\u{1F000}-\u{1FAFF}\u{2600}-\u{27BF}\u{FE0F}\u{200D}]/gu, '')
    .replace(/[·•・~～*✿❀♡♥★☆♪♫]/g, '')
    .toLowerCase();
}

/** 判断一个字符串是否不像真实观众昵称（系统文案、纯数字、过长、带链接等）。 */
export function isJunkName(name) {
  if (!name) return true;
  const n = String(name).trim();
  if (n.length === 0 || n.length > 30) return true;
  if (/^[\d\s.,，。:：x×]+$/i.test(n)) return true; // 纯数字/符号
  if (/https?:|www\.|\.com|\.cn/i.test(n)) return true; // 带链接
  if (SYSTEM_HINTS.some((h) => n.includes(h))) return true;
  if (/^(系统|官方|抖音|直播间|主播|管理员|小助手)$/.test(n)) return true;
  if (/^[^\p{L}\p{N}]+$/u.test(n)) return true; // 没有任何文字/数字
  return false;
}

const GIFT_RE = /^(.+?)\s*[:：]?\s*送出(?:了)?\s*(.+?)(?:\s*[x×*]\s*(\d+))?\s*$/;
const FOLLOW_RE = /^(.+?)\s*关注了(?:主播|直播间)\s*$/;
const JOIN_RE = /^(.+?)\s*(?:来了|进入了?直播间|加入了?直播间)\s*$/;
const COMMENT_RE = /^(.+?)\s*[:：]\s*(.+)$/;

/**
 * 解析一行弹幕区文本。
 * 返回 { type:'comment'|'gift'|'join'|'follow', name, text?, gift?, count? }
 * 无法识别或系统消息返回 null。
 */
export function parseChatLine(line) {
  if (!line) return null;
  const s = String(line).replace(/\s+/g, ' ').trim();
  if (!s) return null;
  if (SYSTEM_HINTS.some((h) => s.includes(h))) return null;

  let m = s.match(GIFT_RE);
  if (m && !isJunkName(m[1])) {
    const gift = m[2].trim();
    if (gift && gift.length <= 20) {
      return { type: 'gift', name: m[1].trim(), gift, count: Math.max(1, parseInt(m[3] || '1', 10) || 1) };
    }
  }

  m = s.match(FOLLOW_RE);
  if (m && !isJunkName(m[1])) return { type: 'follow', name: m[1].trim() };

  m = s.match(JOIN_RE);
  if (m && !isJunkName(m[1])) return { type: 'join', name: m[1].trim() };

  m = s.match(COMMENT_RE);
  if (m && !isJunkName(m[1])) {
    const text = m[2].trim();
    if (text) return { type: 'comment', name: m[1].trim(), text };
  }
  return null;
}

/** 解析点赞数文本：'1234' / '1,234' / '1.2万' / '3.5亿' → 数字，失败返回 null。 */
export function parseLike(text) {
  if (text == null) return null;
  const s = String(text).replace(/,/g, '').trim();
  const m = s.match(/([\d.]+)\s*(万|亿)?/);
  if (!m) return null;
  let v = parseFloat(m[1]);
  if (!Number.isFinite(v)) return null;
  if (m[2] === '万') v *= 1e4;
  if (m[2] === '亿') v *= 1e8;
  return Math.round(v);
}

/**
 * 行级去重：lines 里没在 seen 集合中出现过的行作为新行返回，并把它们加入 seen。
 * seen 超过上限时清空重建（避免无限增长；代价是可能重复发少量历史行，调用方另有事件级去重兜底）。
 */
export function diffNew(seen, lines, cap = 4000) {
  const fresh = [];
  for (const line of lines) {
    const sig = String(line).trim();
    if (!sig || seen.has(sig)) continue;
    seen.add(sig);
    fresh.push(sig);
  }
  if (seen.size > cap) {
    const keep = [...seen].slice(-Math.floor(cap / 2));
    seen.clear();
    for (const k of keep) seen.add(k);
  }
  return fresh;
}

/**
 * 点赞增量归属：页面只有「本场点赞」总数、没有点赞人时，
 * 把增量 delta 在观众花名册 roster 上公平轮换分配，同一人每轮上限 capPerRound。
 * state = { cursor } 会被更新。返回 [{ name, count }]。
 */
export function allocateLikes(delta, roster, state = { cursor: 0 }, capPerRound = 3) {
  const out = [];
  const names = [...new Set((roster || []).filter((n) => n && !isJunkName(n)))];
  if (!delta || delta <= 0 || names.length === 0) return out;
  let remaining = Math.floor(delta);
  const perPerson = new Map();
  let guard = 0;
  while (remaining > 0 && guard++ < 100000) {
    const name = names[state.cursor % names.length];
    state.cursor = (state.cursor + 1) % names.length;
    const cur = perPerson.get(name) || 0;
    if (cur >= capPerRound) {
      // 全员都到上限就结束本轮，剩余增量丢弃（防刷屏）
      if ([...perPerson.values()].every((v) => v >= capPerRound) && perPerson.size >= names.length) break;
      continue;
    }
    const give = Math.min(capPerRound - cur, remaining);
    perPerson.set(name, cur + give);
    remaining -= give;
  }
  for (const [name, count] of perPerson) out.push({ name, count });
  return out;
}
