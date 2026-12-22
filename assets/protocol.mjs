// 协议级直读：抖音直播 WebSocket 二进制帧里是 gzip 压缩的 protobuf 信封。
// 这里不依赖任何 .proto 定义，用通用 protobuf 遍历找信封和 User 结构。
import zlib from 'node:zlib';

/** 读取 varint，返回 [value(BigInt), nextOffset]。 */
function readVarint(buf, offset) {
  let result = 0n;
  let shift = 0n;
  let i = offset;
  while (i < buf.length) {
    const byte = buf[i++];
    result |= BigInt(byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) return [result, i];
    shift += 7n;
    if (shift > 70n) break;
  }
  throw new Error('varint overflow');
}

/**
 * 通用 protobuf 解码：返回 Map<fieldNumber, Array<{wire, value}>>。
 * wire 0 → value 为 Number（超大整数会有精度损失，够用）；wire 2 → value 为 Buffer；
 * wire 1 / 5 → value 为 Buffer（定长）。解析失败抛错，调用方捕获。
 */
export function pbDecode(buf) {
  const fields = new Map();
  let i = 0;
  while (i < buf.length) {
    const [tag, afterTag] = readVarint(buf, i);
    i = afterTag;
    const field = Number(tag >> 3n);
    const wire = Number(tag & 7n);
    if (field <= 0) throw new Error('invalid field number');
    let value;
    if (wire === 0) {
      const [v, next] = readVarint(buf, i);
      i = next;
      value = Number(v);
    } else if (wire === 2) {
      const [len, next] = readVarint(buf, i);
      i = next;
      const n = Number(len);
      if (n < 0 || i + n > buf.length) throw new Error('length out of range');
      value = buf.subarray(i, i + n);
      i += n;
    } else if (wire === 1) {
      if (i + 8 > buf.length) throw new Error('truncated 64-bit');
      value = buf.subarray(i, i + 8);
      i += 8;
    } else if (wire === 5) {
      if (i + 4 > buf.length) throw new Error('truncated 32-bit');
      value = buf.subarray(i, i + 4);
      i += 4;
    } else {
      throw new Error(`unsupported wire type ${wire}`);
    }
    if (!fields.has(field)) fields.set(field, []);
    fields.get(field).push({ wire, value });
  }
  return fields;
}

function tryDecode(buf) {
  try {
    return pbDecode(buf);
  } catch {
    return null;
  }
}

function asString(entry) {
  if (!entry || entry.wire !== 2) return null;
  const s = entry.value.toString('utf8');
  // 含替换字符或控制字符大概率不是文本
  if (s.includes('\uFFFD') || /[\x00-\x08\x0e-\x1f]/.test(s)) return null;
  return s;
}

const METHOD_RE = /^Webcast[A-Za-z]+Message$/;

/**
 * 递归遍历 protobuf，找信封结构：#1 是 "WebcastXxxMessage" 方法名、#2 是消息体。
 * 每找到一个调用 cb(method, bodyBuffer)。depth 防止病态嵌套。
 */
export function eachEnvelope(buf, cb, depth = 0) {
  if (!buf || buf.length === 0 || depth > 6) return;
  const fields = tryDecode(buf);
  if (!fields) return;
  const method = asString(fields.get(1)?.[0]);
  const body = fields.get(2)?.[0];
  if (method && METHOD_RE.test(method) && body && body.wire === 2) {
    cb(method, body.value);
    return; // 信封内部不再找信封
  }
  for (const entries of fields.values()) {
    for (const e of entries) {
      if (e.wire === 2 && e.value.length > 2) eachEnvelope(e.value, cb, depth + 1);
    }
  }
}

/** 头像 URL 宽松判断：抖音图片 CDN + 头像特征。 */
export function isAvatarUrl(url) {
  if (!url || typeof url !== 'string') return false;
  if (!/^https?:\/\//.test(url)) return false;
  if (!/douyinpic|byteimg|pstatp/.test(url)) return false;
  return /avatar|aweme-avatar|tos-cn-avt|user-avatar/i.test(url) || /\/\d+x\d+\//.test(url);
}

/** 头像 URL 严格判断：明确是头像路径（排除礼物图、封面图等）。 */
export function isExplicitAvatarUrl(url) {
  if (!url || typeof url !== 'string') return false;
  return /aweme-avatar|tos-cn-avt|user-avatar|\/avatar\//i.test(url) && /douyinpic|byteimg|pstatp/.test(url);
}

/** 从一个 Image 结构（#1 是重复的 URL 列表）里挑第一个像头像的 URL。 */
function avatarFromImage(buf) {
  const fields = tryDecode(buf);
  if (!fields) return null;
  let fallback = null;
  for (const entries of fields.values()) {
    for (const e of entries) {
      const s = asString(e);
      if (!s) continue;
      if (isExplicitAvatarUrl(s)) return s;
      if (!fallback && isAvatarUrl(s)) fallback = s;
    }
  }
  return fallback;
}

function looksLikeNickname(s) {
  return s && s.length >= 1 && s.length <= 30 && !/https?:/.test(s) && !/^\d+$/.test(s);
}

/**
 * 从消息体里递归收集 User 结构：#3 昵称，头像在 #9/#10/#11/#6 等内嵌 Image 里。
 * 返回 [{ name, avatar }]（avatar 可能为 null）。
 */
export function collectUsers(buf, depth = 0, out = []) {
  if (!buf || buf.length === 0 || depth > 8) return out;
  const fields = tryDecode(buf);
  if (!fields) return out;

  const nick = asString(fields.get(3)?.[0]);
  if (looksLikeNickname(nick)) {
    let avatar = null;
    for (const f of [9, 10, 11, 6, 5, 4]) {
      for (const e of fields.get(f) || []) {
        if (e.wire !== 2) continue;
        avatar = avatarFromImage(e.value);
        if (avatar) break;
      }
      if (avatar) break;
    }
    // 只有带头像、或结构里还有别的字段时才认定是 User，避免把普通文本结构误认
    if (avatar || fields.size >= 4) out.push({ name: nick, avatar });
  }

  for (const entries of fields.values()) {
    for (const e of entries) {
      if (e.wire === 2 && e.value.length > 2) collectUsers(e.value, depth + 1, out);
    }
  }
  return out;
}

function firstVarint(fields, num) {
  const e = fields?.get(num)?.find((x) => x.wire === 0);
  return e ? e.value : null;
}

/**
 * 解一帧直播 WebSocket 二进制数据：找 gzip 段解压（也尝试裸 protobuf），
 * 对每个信封调用 onEvent({ method, users, count, people })。
 * count：Like/Gift 等消息里能读到的数量（读不到为 null）；
 * people：RoomUserSeq 的在线人数（读不到为 null）。
 */
export function decodeLiveFrame(buf, onEvent) {
  if (!Buffer.isBuffer(buf) || buf.length === 0) return;
  const chunks = [];
  // 找所有 gzip 头
  for (let i = 0; i + 2 < buf.length; i++) {
    if (buf[i] === 0x1f && buf[i + 1] === 0x8b) {
      try {
        chunks.push(zlib.gunzipSync(buf.subarray(i)));
      } catch {
        /* 不是完整 gzip 段，跳过 */
      }
    }
  }
  if (chunks.length === 0) chunks.push(buf);

  for (const chunk of chunks) {
    eachEnvelope(chunk, (method, body) => {
      const users = collectUsers(body);
      const fields = tryDecode(body);
      let count = null;
      let people = null;
      if (method === 'WebcastLikeMessage') {
        count = firstVarint(fields, 2) ?? firstVarint(fields, 3) ?? 1;
      } else if (method === 'WebcastGiftMessage') {
        count = firstVarint(fields, 5) ?? firstVarint(fields, 6) ?? null;
      } else if (method === 'WebcastRoomUserSeqMessage') {
        people = firstVarint(fields, 2) ?? firstVarint(fields, 3) ?? null;
      }
      onEvent({ method, users, count, people });
    });
  }
}
