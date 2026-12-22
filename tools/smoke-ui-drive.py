"""Drive the desktop UI smoke test: inject synthetic events into the live process.

This is a *UI preview* driver, not a data test: it talks to the app's own
localhost Hub with synthetic payloads that carry explicit provenance
(Mock / DomInferred / ProtocolObserved / AllocatedLike) so the screenshot
shows how each visual element lays out. Real collection still uses StartMode::Real.
"""
import base64
import ctypes
import json
import os
import subprocess
import sys
import time
import urllib.request
from ctypes import wintypes

TITLE = "直播采集测试台 · Rust"


def find_window(title=None):
    user32 = ctypes.windll.user32
    needle = title or TITLE
    matches = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def cb(hwnd, lparam):
        if not user32.IsWindowVisible(hwnd):
            return True
        buf = ctypes.create_unicode_buffer(512)
        user32.GetWindowTextW(hwnd, buf, 512)
        if needle in buf.value:
            matches.append((hwnd, buf.value))
        return True

    user32.EnumWindows(cb, 0)
    return matches


def rect_of(hwnd):
    user32 = ctypes.windll.user32
    r = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    return (r.left, r.top, r.right - r.left, r.bottom - r.top)


def click(hwnd, x, y):
    user32 = ctypes.windll.user32
    user32.SetProcessDPIAware()
    left, top, w, h = rect_of(hwnd)
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.2)
    sx, sy = left + int(x), top + int(y)
    user32.SetCursorPos(sx, sy)
    time.sleep(0.05)
    user32.mouse_event(2, 0, 0, 0, 0)  # left down
    time.sleep(0.04)
    user32.mouse_event(4, 0, 0, 0, 0)  # left up
    time.sleep(0.25)


def capture(hwnd, out_path):
    from PIL import Image
    user32 = ctypes.windll.user32
    gdi32 = ctypes.windll.gdi32
    user32.SetProcessDPIAware()
    left, top, w, h = rect_of(hwnd)
    hdc_win = user32.GetWindowDC(hwnd)
    hdc_mem = gdi32.CreateCompatibleDC(hdc_win)
    bmp = gdi32.CreateCompatibleBitmap(hdc_win, w, h)
    gdi32.SelectObject(hdc_mem, bmp)
    ok = user32.PrintWindow(hwnd, hdc_mem, 2)
    class BIH(ctypes.Structure):
        _fields_ = [("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
                    ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
                    ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
                    ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD)]
    bi = BIH()
    bi.biSize = ctypes.sizeof(BIH)
    bi.biWidth = w
    bi.biHeight = -h
    bi.biPlanes = 1
    bi.biBitCount = 32
    buf = ctypes.create_string_buffer(w * h * 4)
    gdi32.GetDIBits(hdc_mem, bmp, 0, h, buf, ctypes.byref(bi), 0)
    img = Image.frombuffer("RGBA", (w, h), buf, "raw", "BGRA", 0, 1).convert("RGB")
    img.save(out_path)
    gdi32.DeleteObject(bmp)
    gdi32.DeleteDC(hdc_mem)
    user32.ReleaseDC(hwnd, hdc_win)
    print(f"captured ok={ok} {w}x{h} -> {out_path}")


def write_element(hwnd, x, y, text):
    """Click an input field and type into it (used for the room id box)."""
    user32 = ctypes.windll.user32
    user32.SetForegroundWindow(hwnd)
    click(hwnd, x, y)
    # Ctrl+A, then type
    user32.keybd_event(0x11, 0, 0, 0)
    user32.keybd_event(0x41, 0, 0, 0)
    user32.keybd_event(0x41, 0, 2, 0)
    user32.keybd_event(0x11, 0, 2, 0)
    time.sleep(0.05)
    data = text.encode("utf-16-le")
    class KEYBDINPUT(ctypes.Structure):
        _fields_ = [("wVk", wintypes.WORD), ("wScan", wintypes.WORD), ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD), ("dwExtraInfo", ctypes.c_size_t)]
    class MOUSEINPUT(ctypes.Structure):
        _fields_ = [("dx", wintypes.LONG), ("dy", wintypes.LONG), ("mouseData", wintypes.DWORD), ("dwFlags", wintypes.DWORD), ("time", wintypes.DWORD), ("dwExtraInfo", ctypes.c_size_t)]
    class INPUTUNION(ctypes.Union):
        _fields_ = [("ki", KEYBDINPUT), ("mi", MOUSEINPUT)]
    class INPUT(ctypes.Structure):
        _fields_ = [("type", wintypes.DWORD), ("u", INPUTUNION)]
    for i in range(0, len(data), 2):
        code = int.from_bytes(data[i:i + 2], "little")
        for flags in (0x0004, 0x0004 | 0x0002):
            inp = INPUT(type=1)
            inp.u.ki = KEYBDINPUT(wVk=0, wScan=code, dwFlags=flags, time=0, dwExtraInfo=0)
            user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))
    time.sleep(0.3)


def inject_events(port):
    """Push synthetic preview events to the app's local Hub (UI preview only)."""
    import socket, struct, hashlib
    HUB = port

    def ws_send(sock, text):
        data = text.encode("utf-8")
        header = bytearray([0x81])
        if len(data) < 126:
            header.append(0x80 | len(data))
        elif len(data) < 65536:
            header.append(0x80 | 126); header += struct.pack(">H", len(data))
        else:
            header.append(0x80 | 127); header += struct.pack(">Q", len(data))
        mask = b"\x12\x34\x56\x78"
        header += mask
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
        sock.sendall(bytes(header) + masked)

    sock = socket.create_connection(("127.0.0.1", HUB), timeout=3)
    key = base64.b64encode(os.urandom(16)).decode()
    req = (f"GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{HUB}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
           f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")
    sock.sendall(req.encode())
    sock.settimeout(1.5)
    try:
        sock.recv(4096)
    except Exception:
        pass
    now = int(time.time() * 1000)
    events = [
        {"seq": 1, "source_seq": 11, "kind": "comment", "text": "主播今天状态太好了！", "name": "奶茶三分糖", "ts": now - 9000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 2, "source_seq": 12, "kind": "like", "count": 3, "name": "夜猫子_Lee", "ts": now - 8200, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 3, "source_seq": 13, "kind": "gift", "gift": "小心心", "count": 5, "name": "小明同学", "ts": now - 7000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 4, "source_seq": 14, "kind": "gift", "gift": "嘉年华", "count": 1, "name": "星辰大海", "ts": now - 5000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 5, "source_seq": 15, "kind": "like", "count": 1, "name": "路人甲", "ts": now - 4000, "provenance": "AllocatedLike", "room": "731918444565"},
        {"seq": 6, "source_seq": 16, "kind": "join", "name": "风一样的男子", "ts": now - 3000, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 7, "source_seq": 17, "kind": "follow", "name": "阿强", "ts": now - 2000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 8, "source_seq": 18, "kind": "gift", "gift": "玫瑰", "count": 10, "name": "小红薯🍠", "ts": now - 1000, "provenance": "ProtocolObserved", "room": "731918444565"},
        {"seq": 9, "source_seq": 19, "kind": "gift", "gift": "跑车", "count": 2, "name": "一个名字特别特别长的观众昵称", "ts": now - 500, "provenance": "DomInferred", "room": "731918444565"},
        {"seq": 10, "source_seq": 20, "kind": "comment", "text": "这是弹幕，含有比较长的文本内容用来检查列宽截断是否正常显示不遮挡来源徽章", "name": "测试观众", "ts": now - 100, "provenance": "DomInferred", "room": "731918444565"},
    ]
    for ev in events:
        ws_send(sock, json.dumps({"type": "event", "event": ev}, ensure_ascii=False))
        time.sleep(0.05)
    sock.close()
    print("injected", len(events), "preview events")


def main():
    exe = sys.argv[1]
    out_prefix = sys.argv[2]
    port = int(sys.argv[4]) if len(sys.argv) > 4 else 8765
    proc = subprocess.Popen([exe], cwd=os.path.dirname(exe))
    try:
        deadline = time.time() + 20
        hwnds = []
        while time.time() < deadline:
            hwnds = find_window()
            if hwnds:
                break
            time.sleep(0.25)
        if not hwnds:
            print("window not found")
            return
        hwnd = hwnds[0][0]
        time.sleep(1.5)
        left, top, w, h = rect_of(hwnd)
        print("window rect", left, top, w, h)
        user32 = ctypes.windll.user32
        user32.SetForegroundWindow(hwnd)
        time.sleep(0.4)
        scale = w / 1180.0
        capture(hwnd, out_prefix + "-0-idle.png")

        def click_logical(x, y, settle=0.45):
            sx = left + 14 + int(x * scale)
            sy = top + 62 + int(y * scale)
            user32.SetCursorPos(sx, sy)
            time.sleep(0.12)
            user32.mouse_event(2, 0, 0, 0, 0)
            time.sleep(0.06)
            user32.mouse_event(4, 0, 0, 0, 0)
            time.sleep(settle)

        click_logical(180, 230, 0.35)
        capture(hwnd, out_prefix + "-1-starting.png")
        time.sleep(2.0)
        try:
            inject_events(port)
        except Exception as e:
            print("inject failed:", e)
        time.sleep(1.4)
        capture(hwnd, out_prefix + "-2-events.png")
        click_logical(554, 246, 0.6)
        capture(hwnd, out_prefix + "-2b-gifts.png")
        click_logical(1076, 246, 1.0)
        wins = find_window("礼物目录")
        print("catalog windows:", wins)
        capture(hwnd, out_prefix + "-3-catalog.png")
        if wins:
            capture(wins[0][0], out_prefix + "-3b-catalog-dialog.png")

    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


if __name__ == "__main__":
    main()
