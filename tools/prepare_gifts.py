"""把抖音礼物素材目录整理成桌面端可内嵌的 gifts.json + 缩略 JPEG 数据。

用法:
    python tools/prepare_gifts.py <素材目录> [输出目录]

素材目录需要包含 gifts.json（列表或 {"gifts": [...]}，每项含 name / price / id / tabs / image_url）
以及 images/<分类>/<文件>.png。输出默认写到 assets/gifts/：
    gifts.json   紧凑的礼物目录（名称、名称键、价格钻、emoji 图标、缩略图字节偏移/长度）
    gift-thumbs.jpg  所有礼物 56x56 缩略图顺序拼接（JPEG data），由 Rust 端按偏移切片加载
"""
from __future__ import annotations

import hashlib
import io
import json
import re
import sys
from pathlib import Path

try:
    from PIL import Image
except Exception as exc:  # pragma: no cover
    sys.exit(f"需要 Pillow 来缩放礼物图片: {exc}")

SIZE = 56
QUALITY = 72

EMOJI_RULES = [
    (("嘉年华",), "🎡"),
    (("跑车", "火箭", "飞机", "游艇", "城堡", "马"), "🚗"),
    (("玫瑰", "花"), "🌹"),
    (("棒棒糖", "糖"), "🍭"),
    (("小心心", "心"), "💗"),
    (("红包",), "🧧"),
    (("灯牌", "粉丝团"), "🏮"),
    (("啤酒", "酒", "干杯", "杯"), "🍺"),
    (("鲜花", "花束"), "💐"),
    (("气球",), "🎈"),
    (("星星", "星"), "⭐"),
    (("月",), "🌙"),
    (("戒指",), "💍"),
    (("钻石", "水晶", "宝石"), "💎"),
    (("吻", "飞吻", "嘴"), "💋"),
    (("烟花",), "🎆"),
    (("咖啡", "奶茶"), "☕"),
    (("蛋糕", "甜品"), "🍰"),
    (("猫",), "🐱"),
    (("狗",), "🐶"),
    (("熊",), "🐻"),
    (("兔",), "🐰"),
    (("鸡",), "🐔"),
    (("鱼",), "🐟"),
    (("鸭", "鹅"), "🦆"),
    (("皇冠", "王冠"), "👑"),
    (("爱心", "爱"), "❤️"),
    (("礼花", "礼炮", "烟火"), "🎉"),
    (("音符", "歌", "音乐"), "🎵"),
    (("吉他",), "🎸"),
    (("钢琴",), "🎹"),
    (("感谢", "谢"), "🙏"),
    (("赞", "棒"), "👍"),
    (("六", "66", "666"), "😎"),
    (("高跟", "鞋"), "👠"),
    (("口红", "唇"), "💄"),
    (("香水",), "🧴"),
    (("包",), "👜"),
    (("眼镜",), "🕶️"),
    (("相机", "拍照"), "📷"),
    (("手机", "iphone"), "📱"),
    (("车",), "🚗"),
    (("船", "帆"), "⛵"),
    (("太阳",), "☀️"),
    (("彩虹",), "🌈"),
    (("雪", "冰"), "❄️"),
    (("火",), "🔥"),
    (("天使", "翅膀"), "😇"),
    (("恶魔",), "😈"),
    (("南瓜", "万圣"), "🎃"),
    (("圣诞",), "🎄"),
    (("新年", "拜年", "春节"), "🧨"),
    (("麦麦", "汉堡", "玉米", "烧鸡", "鸡腿", "烤"), "🍗"),
    (("人气票", "票"), "🎫"),
    (("抖音",), "🎵"),
    (("热气球", "气球"), "🎈"),
    (("许愿", "愿"), "⛲"),
    (("镜",), "🪞"),
    (("王", "帝", "神", "仙"), "👑"),
    (("龙",), "🐉"),
    (("凤", "凰"), "🦚"),
    (("狮",), "🦁"),
    (("虎",), "🐯"),
    (("象",), "🐘"),
    (("天鹅", "鹅"), "🦢"),
    (("蝶",), "🦋"),
    (("恐龙",), "🦖"),
    (("鲸",), "🐳"),
    (("海豚",), "🐬"),
    (("章鱼",), "🐙"),
    (("蟹",), "🦀"),
    (("虾",), "🦐"),
    (("爪",), "🐾"),
    (("草莓",), "🍓"),
    (("苹果",), "🍎"),
    (("橘子", "橙"), "🍊"),
    (("葡萄",), "🍇"),
    (("西瓜",), "🍉"),
    (("香蕉",), "🍌"),
    (("桃",), "🍑"),
    (("菠萝",), "🍍"),
    (("椰子",), "🥥"),
    (("柠檬",), "🍋"),
]

PRICE_RE = re.compile(r"(\d+)")


def norm_key(name: str) -> str:
    return re.sub(r"[\s\W_]+", "", name, flags=re.UNICODE).lower()


def price_from(raw) -> int:
    if not raw:
        return 0
    m = PRICE_RE.search(str(raw))
    return int(m.group(1)) if m else 0


def emoji_for(name: str) -> str:
    lower = name.lower()
    for keys, emoji in EMOJI_RULES:
        if any(k.lower() in lower for k in keys):
            return emoji
    return "🎁"


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    source = Path(sys.argv[1])
    out = Path(sys.argv[2]) if len(sys.argv) > 2 else Path(__file__).resolve().parents[1] / "assets" / "gifts"
    out.mkdir(parents=True, exist_ok=True)
    raw = json.loads((source / "gifts.json").read_text(encoding="utf-8"))
    items = raw["gifts"] if isinstance(raw, dict) else raw
    files = sorted((source / "images").rglob("*"))
    files = [f for f in files if f.suffix.lower() in (".png", ".jpg", ".jpeg", ".webp", ".gif")]
    by_id: dict[str, Path] = {}
    for f in files:
        stem = f.stem
        if "_" in stem:
            gift_id = stem.rsplit("_", 1)[-1]
            by_id[gift_id] = f

    thumbs = bytearray()
    gifts = []
    missing = []
    for item in items:
        name = (item.get("name") or "").strip()
        if not name:
            continue
        gift_id = item.get("id") or ""
        path = by_id.get(gift_id)
        if path is None:
            for f in files:
                if name in f.stem:
                    path = f
                    break
        offset, length = 0, 0
        if path is None:
            missing.append(name)
        else:
            try:
                with Image.open(path) as img:
                    img = img.convert("RGBA")
                    bg = Image.new("RGBA", img.size, (255, 255, 255, 0))
                    bg.alpha_composite(img)
                    img = bg.convert("RGB").resize((SIZE, SIZE), Image.LANCZOS)
                    buf = io.BytesIO()
                    img.save(buf, format="JPEG", quality=QUALITY, optimize=True)
                    data = buf.getvalue()
                offset, length = len(thumbs), len(data)
                thumbs.extend(data)
            except Exception as exc:
                missing.append(f"{name}（{exc}）")
        tabs = [str(t) for t in (item.get("tabs") or [])]
        gifts.append({
            "id": gift_id,
            "name": name,
            "key": norm_key(name),
            "price": price_from(item.get("price")),
            "priceText": item.get("price") or "",
            "tabs": tabs,
            "emoji": emoji_for(name),
            "off": offset,
            "len": length,
            "hash": hashlib.md5(name.encode("utf-8")).hexdigest()[:8],
        })

    # 去重（同名只保留第一项），并按「推荐」优先、价格降序排好，便于展示。
    seen = set()
    unique = []
    for g in gifts:
        if g["key"] in seen:
            continue
        seen.add(g["key"])
        unique.append(g)

    (out / "gift-thumbs.jpg").write_bytes(bytes(thumbs))
    (out / "gifts.json").write_text(
        json.dumps({"size": SIZE, "thumbs": "gift-thumbs.jpg", "gifts": unique}, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )
    print(f"gifts={len(unique)} thumbs={len(thumbs)} bytes missing={len(missing)}")
    if missing:
        print("missing:", ", ".join(missing[:20]))


if __name__ == "__main__":
    main()
