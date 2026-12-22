"""UI preview driver v2: launches the app, injects synthetic preview events through
the app's own Hub (provenance is explicitly Mock/DomInferred/etc.), and captures
screenshots via PrintWindow. UI preview only; not a data test."""
import base64, ctypes, json, os, socket, struct, subprocess, sys, time
from ctypes import wintypes
from PIL import Image

TITLE = "直播采集测试台 · Rust"

def find_window(title=TITLE):
    user32 = ctypes.windll.user32
    out = []
    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def cb(hwnd, lparam):
        if user32.IsWindowVisible(hwnd):
            buf = ctypes.create_unicode_buffer(512)
            user32.GetWindowTextW(hwnd, buf, 512)
            if title in buf.value:
                out.append((hwnd, buf.value))
        return True
    user32.EnumWindows(cb, 0)
    return out

def rect_of(hwnd):
    user32 = ctypes.windll.user32
    r = wintypes.RECT(); user32.GetWindowRect(hwnd, ctypes.byref(r))
    return (r.left, r.top, r.right - r.left, r.bottom - r.top)

def capture(hwnd, path):
    user32 = ctypes.windll.user32; gdi32 = ctypes.windll.gdi32
    left, top, w, h = rect_of(hwnd)
    user32.SetProcessDPIAware()
    hdc = user32.GetWindowDC(hwnd); mem = gdi32.CreateCompatibleDC(hdc)
    bmp = gdi32.CreateCompatibleBitmap(hdc, w, h); gdi32.SelectObject(mem, bmp)
    ok = user32.PrintWindow(hwnd, mem, 2)
    class BIH(ctypes.Structure):
        _fields_ = [("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
                    ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
                    ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
                    ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD)]
    bi = BIH(); bi.biSize = ctypes.sizeof(BIH); bi.biWidth = w; bi.biHeight = -h; bi.biPlanes = 1; bi.biBitCount = 32
    buf = ctypes.create_string_buffer(w * h * 4)
    gdi32.GetDIBits(mem, bmp, 0, h, buf, ctypes.byref(bi), 0)
    Image.frombuffer("RGBA", (w, h), buf, "raw", "BGRA", 0, 1).convert("RGB").save(path)
    gdi32.DeleteObject(bmp); gdi32.DeleteDC(mem); user32.ReleaseDC(hwnd, hdc)
    print(f"captured ok={ok} {w}x{h} -> {path}")

def ws_send(sock, text):
    data = text.encode("utf-8")
    header = bytearray([0x81])
    if len(data) < 126:
        header.append(0x80 | len(data))
    elif len(data) < 65536:
        header.append(0x80 | 126); header += struct.pack(">H", len(data))
    else:
        header.append(0x80 | 127); header += struct.pack(">Q", len(data))
    header += b"\x12\x34\x56\x78"
    sock.sendall(bytes(header) + bytes(b ^ b"\x12\x34\x56\x78"[i % 4] for i, b in enumerate(data)))

def inject(port):
    sock = socket.create_connection(("127.0.0.1", port), timeout=3)
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall((f"GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                  f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
    sock.settimeout(1.0)
    try: sock.recv(4096)
    except Exception: pass
    now = int(time.time() * 1000)
    avatar = "https://p3.douyinpic.com/aweme-avatar/tos-cn-avt-0015_a1b2c3d4e5f6_200x200.jpeg"
    events = [
        {"seq": 1, "source_seq": 11, "kind": "comment", "text": "主播今天状态太好了！", "name": "奶茶三分糖", "avatar": None, "ts": now - 9000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 2, "source_seq": 12, "kind": "like", "count": 3, "name": "夜猫子_Lee", "avatar": None, "ts": now - 8200, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 3, "source_seq": 13, "kind": "gift", "gift": "小心心", "count": 5, "gift_price": 1, "gift_price_known": True, "gift_icon": "💗", "name": "小明同学", "avatar": avatar, "ts": now - 7000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 4, "source_seq": 14, "kind": "gift", "gift": "嘉年华", "count": 1, "gift_price": 30000, "gift_price_known": True, "gift_icon": "🎉", "name": "星辰大海", "avatar": None, "ts": now - 5000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 5, "source_seq": 15, "kind": "like", "count": 1, "name": "路人甲", "avatar": None, "ts": now - 4000, "provenance": "AllocatedLike", "room": "731918444565"},
        {"seq": 6, "source_seq": 16, "kind": "join", "name": "风一样的男子", "avatar": None, "ts": now - 3000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 7, "source_seq": 17, "kind": "follow", "name": "阿强", "avatar": None, "ts": now - 2000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 8, "source_seq": 18, "kind": "gift", "gift": "玫瑰", "count": 10, "gift_price": 1, "gift_price_known": True, "gift_icon": "🌹", "name": "小红薯", "avatar": avatar, "ts": now - 1000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 9, "source_seq": 19, "kind": "gift", "gift": "跑车", "count": 2, "gift_price": 1200, "gift_price_known": True, "gift_icon": "🏎", "name": "一个名字特别特别长的观众昵称", "avatar": None, "ts": now - 500, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 10, "source_seq": 20, "kind": "comment", "text": "这是一条比较长的弹幕文本内容，用来检查列宽截断是否正常显示而不遮挡来源徽章", "name": "测试观众", "avatar": None, "ts": now - 100, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 11, "source_seq": 21, "kind": "gift", "gift": "未收录的神秘礼物", "count": 1, "name": "新观众", "avatar": None, "ts": now - 50, "provenance": "DomInferred", "room": "731918444565"},
    ]
    for ev in events:
        ws_send(sock, json.dumps({"type": "event", "event": ev}, ensure_ascii=False))
        time.sleep(0.03)
    sock.close()
    print("injected", len(events))

def main():
    exe, prefix = sys.argv[1], sys.argv[2]
    port = int(sys.argv[3]) if len(sys.argv) > 3 else 8765
    proc = subprocess.Popen([exe], cwd=os.path.dirname(exe))
    try:
        deadline = time.time() + 20
        wins = []
        while time.time() < deadline:
            wins = find_window()
            if wins: break
            time.sleep(0.25)
        if not wins: print("no window"); return
        hwnd = wins[0][0]
        time.sleep(1.6)
        user32 = ctypes.windll.user32
        user32.SetProcessDPIAware()
        left, top, w, h = rect_of(hwnd)
        scale = w / 1180.0
        print("window rect", left, top, w, h)
        user32.SetForegroundWindow(hwnd); time.sleep(0.3)
        capture(hwnd, prefix + "-0-idle.png")
        def click(x, y, settle=0.5):
            user32.SetCursorPos(left + 14 + int(x * scale), top + 62 + int(y * scale))
            time.sleep(0.12)
            user32.mouse_event(2, 0, 0, 0, 0); time.sleep(0.06); user32.mouse_event(4, 0, 0, 0, 0)
            time.sleep(settle)
        click(180, 230, 0.4)          # 开始采集
        capture(hwnd, prefix + "-1-starting.png")
        time.sleep(2.0)
        try: inject(port)
        except Exception as e: print("inject failed:", e)
        time.sleep(1.5)
        capture(hwnd, prefix + "-2-events.png")
        click(554, 246, 0.6)          # 礼物 tab
        capture(hwnd, prefix + "-2b-gifts.png")
        click(1076, 246, 1.0)         # 礼物目录
        dialog = find_window("礼物目录")
        print("catalog:", dialog)
        capture(hwnd, prefix + "-3-catalog.png")
        if dialog:
            capture(dialog[0][0], prefix + "-3b-dialog.png")
    finally:
        proc.terminate()
        try: proc.wait(timeout=5)
        except subprocess.TimeoutExpired: proc.kill()

if __name__ == "__main__":
    main()
