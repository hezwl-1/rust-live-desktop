"""Two-step UI preview helper.
Step A (launch): start the app, wait until the window appears. Prints only.
Step B (events,port,prefix): connect to the app's Hub and inject synthetic preview
events with explicit provenance, let the UI settle, then screenshot all states.

Usage:
  python tools/ui-live.py launch          (background)
  python tools/ui-live.py drive <prefix> <port>
  python tools/ui-live.py close
"""
import base64, ctypes, json, os, socket, struct, subprocess, sys, time
from ctypes import wintypes
from PIL import Image

TITLE = "直播采集测试台 · Rust"
HERE = os.path.dirname(os.path.abspath(__file__))
EXE = os.path.join(HERE, "target", "debug", "rust-live-desktop.exe")
PIDFILE = os.path.join(HERE, ".ui-preview.pid")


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
    user32.SetProcessDPIAware()
    left, top, w, h = rect_of(hwnd)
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
    print(f"captured ok={ok} {w}x{h} -> {os.path.basename(path)}")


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


def inject(port, retries=8):
    last = None
    sock = None
    for i in range(retries):
        try:
            sock = socket.create_connection(("127.0.0.1", port), timeout=3)
            break
        except Exception as e:
            last = e
            time.sleep(0.6)
    if sock is None:
        raise last
    key = base64.b64encode(os.urandom(16)).decode()
    sock.sendall((f"GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                  f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
    sock.settimeout(1.0)
    try: sock.recv(4096)
    except Exception: pass
    now = int(time.time() * 1000)
    events = [
        {"seq": 1, "source_seq": 11, "kind": "comment", "text": "主播今天状态太好了！", "name": "奶茶三分糖", "ts": now - 9000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 2, "source_seq": 12, "kind": "like", "count": 3, "name": "夜猫子_Lee", "ts": now - 8200, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 3, "source_seq": 13, "kind": "gift", "gift": "小心心", "count": 5, "gift_price": 1, "gift_price_known": True, "gift_icon": "💗", "name": "小明同学", "ts": now - 7000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 4, "source_seq": 14, "kind": "gift", "gift": "嘉年华", "count": 1, "gift_price": 30000, "gift_price_known": True, "gift_icon": "🎉", "name": "星辰大海", "ts": now - 5000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 5, "source_seq": 15, "kind": "like", "count": 1, "name": "路人甲", "ts": now - 4000, "provenance": "AllocatedLike", "room": "731918444565"},
        {"seq": 6, "source_seq": 16, "kind": "join", "name": "风一样的男子", "ts": now - 3000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 7, "source_seq": 17, "kind": "follow", "name": "阿强", "ts": now - 2000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 8, "source_seq": 18, "kind": "gift", "gift": "玫瑰", "count": 10, "gift_price": 1, "gift_price_known": True, "gift_icon": "🌹", "name": "小红薯", "ts": now - 1000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 9, "source_seq": 19, "kind": "gift", "gift": "跑车", "count": 2, "gift_price": 1200, "gift_price_known": True, "gift_icon": "🏎", "name": "一个名字特别特别长的观众昵称", "ts": now - 500, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 10, "source_seq": 20, "kind": "comment", "text": "这是一条比较长的弹幕文本内容，用来检查列宽截断是否正常显示而不遮挡来源徽章", "name": "测试观众", "ts": now - 100, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 11, "source_seq": 21, "kind": "gift", "gift": "未收录的神秘礼物", "count": 1, "name": "新观众", "ts": now - 50, "provenance": "DomInferred", "room": "731918444565"},
    ]
    for ev in events:
        ws_send(sock, json.dumps({"type": "event", "event": ev}, ensure_ascii=False))
        time.sleep(0.03)
    sock.close()
    print("injected", len(events))


def click(hwnd, x, y, settle=0.5):
    """Click at client-relative physical coordinates (origin = window top-left incl. frame)."""
    user32 = ctypes.windll.user32
    user32.SetProcessDPIAware()
    left, top, w, h = rect_of(hwnd)
    user32.SetForegroundWindow(hwnd); time.sleep(0.15)
    user32.SetCursorPos(left + int(x), top + int(y)); time.sleep(0.12)
    user32.mouse_event(2, 0, 0, 0, 0); time.sleep(0.06); user32.mouse_event(4, 0, 0, 0, 0)
    time.sleep(settle)


def cmd_launch():
    env = dict(os.environ, RUST_LIVE_PREVIEW="1")
    proc = subprocess.Popen([EXE], cwd=os.path.dirname(EXE), env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                            creationflags=subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP)
    open(PIDFILE, "w").write(str(proc.pid))
    deadline = time.time() + 25
    while time.time() < deadline:
        if find_window():
            print("launched pid", proc.pid); return
        time.sleep(0.25)
    print("launch timeout")


def cmd_close():
    try:
        pid = int(open(PIDFILE).read().strip())
        subprocess.run(["taskkill", "/PID", str(pid), "/F"], capture_output=True)
    except Exception as e:
        print("close:", e)
    try: os.remove(PIDFILE)
    except Exception: pass


def cmd_drive(prefix, port=8765):
    wins = find_window()
    if not wins:
        print("no window"); return
    hwnd = wins[0][0]
    user32 = ctypes.windll.user32
    user32.SetProcessDPIAware()
    left, top, w, h = rect_of(hwnd)
    print("window rect", left, top, w, h)
    # Coordinates are client-relative physical pixels (same space as the screenshot).
    # 开始采集按钮中心：按 1493x1022 截图里的物理像素 (208, 350)。
    click(hwnd, 208, 350, 0.3)
    click(hwnd, 208, 350, 0.6)
    capture(hwnd, prefix + "-1-run.png")
    time.sleep(1.8)
    try: inject(port)
    except Exception as e: print("inject failed:", e)
    time.sleep(1.6)
    capture(hwnd, prefix + "-2-events.png")
    # 礼物 tab: client (346, 206)
    click(hwnd, 346, 206, 0.3)
    click(hwnd, 346, 206, 0.7)
    capture(hwnd, prefix + "-2b-gifts.png")
    # 礼物目录: client (978, 206)
    click(hwnd, 978, 206, 1.0)
    dialog = find_window("礼物目录")
    print("catalog:", dialog)
    capture(hwnd, prefix + "-3-catalog.png")
    if dialog:
        capture(dialog[0][0], prefix + "-3b-dialog.png")


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "launch": cmd_launch()
    elif cmd == "close": cmd_close()
    elif cmd == "drive": cmd_drive(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 8765)
