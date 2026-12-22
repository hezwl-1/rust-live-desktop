// 页面内 DOM 采集脚本（字符串，通过 CDP Runtime.evaluate 注入直播间页面执行）。
// 纯只读采集：弹幕/礼物/进场/关注行文本、本场点赞总数、页面上的观众头像。
// 在页面主文档与同源 iframe 中按文本特征定位弹幕区，不依赖混淆类名；不点击、不输入、不滚动、不发送任何东西。
export const collectScript = `(() => {
  const out = { lines: [], likeText: null, avatars: [], anchor: null, anchorAvatar: null, title: document.title || '' };
  try {
    // 主播名：标题形如「主播名正在直播」/「主播名的抖音直播间」
    const t = out.title.replace(/\\s+/g, ' ').trim();
    const am = t.match(/^(.+?)(?:正在直播|的抖音直播间|的直播间)/);
    if (am) out.anchor = am[1].trim();
    // 仅使用与已识别主播名称明确匹配的图片，不能拿第一张观众头像冒充主播。
    if (out.anchor) {
      const candidates = [];
      for (const img of document.querySelectorAll('img')) {
        const alt = (img.alt || '').trim();
        const src = img.currentSrc || img.src || '';
        if ((alt === out.anchor || alt === out.anchor + '的头像') &&
            src.startsWith('https://') && /douyinpic|byteimg|pstatp/.test(src) &&
            /avatar|aweme-avatar|tos-cn-avt|user-avatar/i.test(src)) candidates.push(src);
      }
      const unique = [...new Set(candidates)];
      if (unique.length === 1) out.anchorAvatar = unique[0];
    }

    // 收集主文档和同源 iframe 的文档（弹幕区有时在播放器 iframe 内）
    const docs = [document];
    for (const frame of document.querySelectorAll('iframe')) {
      try {
        const doc = frame.contentDocument;
        if (doc && doc.body && docs.length < 8) docs.push(doc);
      } catch (e) { /* 跨域 iframe 无法读取，跳过 */ }
    }
    // 本场点赞总数
    for (const doc of docs) {
      const text = doc.body ? (doc.body.innerText || '') : '';
      const lm = text.match(/本场点赞\\s*[:：]?\\s*([\\d.,]+\\s*[万亿]?)/);
      if (lm) { out.likeText = lm[1].replace(/\\s+/g, ''); break; }
    }

    // 事件行：扫所有元素，取「叶子感」节点的文本行并按特征过滤。
    // 排序优先弹幕列表的最后一个直接子元素（通常就是最新一条），保证高频时间窗内新行不会被 300 条上限截掉。
    const seen = new Set();
    const lineRe = /^.{1,30}[:：]\\s*.+$/;
    const eventRe = /(来了|关注了主播|关注了直播间|送出了|送出|送给主播|赠送)/;
    const collect = (doc, ordered) => {
      const list = ordered ? ordered : doc.querySelectorAll('div, span, p, li');
      for (const el of list) {
        if (out.lines.length >= 300) return;
        // 只看子元素很少的节点，避免把整块容器文本当一行
        if (el.children && el.children.length > 6) continue;
        const text = (el.innerText || el.textContent || '').replace(/\\s+/g, ' ').trim();
        if (!text || text.length > 160 || seen.has(text)) continue;
        if (!lineRe.test(text) && !eventRe.test(text)) continue;
        // 容器节点文本会包含多行弹幕拼在一起，用冒号个数粗筛
        const colons = (text.match(/[:：]/g) || []).length;
        if (colons > 2) continue;
        // 避免把外层大块拼接文本收成一行：冒号多于一列且过长则跳过
        if (text.length > 120 && colons !== 1) continue;
        seen.add(text);
        out.lines.push(text);
      }
    };
    // 先尝试按「最新在前」的列表顺序采集：找子元素最多的列表容器
    for (const doc of docs) {
      if (out.lines.length >= 300) break;
      let best = null, bestCount = 0;
      for (const el of doc.querySelectorAll('div, ul, ol')) {
        const n = el.children.length;
        if (n > bestCount && n <= 200) { best = el; bestCount = n; }
      }
      if (best && bestCount >= 3) {
        // 列表尾部通常是新消息，倒序优先
        const kids = Array.from(best.children).reverse();
        const ordered = [];
        for (const kid of kids) {
          const leaves = kid.querySelectorAll ? kid.querySelectorAll('div, span, p, li') : [];
          if (leaves.length === 0) ordered.push(kid);
          else for (const node of leaves) ordered.push(node);
        }
        collect(doc, ordered);
      }
    }
    for (const doc of docs) {
      if (out.lines.length >= 300) break;
      collect(doc, null);
    }

    // 观众头像：页面 img 里按 CDN + 头像特征过滤，尽量带上相邻昵称
    const imgSeen = new Set();
    for (const doc of docs) {
      if (out.avatars.length >= 200) break;
      for (const img of doc.querySelectorAll('img')) {
        if (out.avatars.length >= 200) break;
        const src = img.currentSrc || img.src || '';
        if (!src || imgSeen.has(src)) continue;
        if (!/douyinpic|byteimg|pstatp/.test(src)) continue;
        if (!/avatar|aweme-avatar|tos-cn-avt|user-avatar/i.test(src)) continue;
        imgSeen.add(src);
        let name = (img.alt || '').trim();
        if (!name) {
          const holder = img.closest('div, li');
          const ht = holder ? (holder.innerText || '').replace(/\\s+/g, ' ').trim() : '';
          const nm = ht.match(/^([^:：\\s]{1,30})/);
          if (nm) name = nm[1];
        }
        out.avatars.push({ src, name: name || null });
      }
    }
  } catch (e) {
    out.error = String(e && e.message || e);
  }
  return JSON.stringify(out);
})()`;
