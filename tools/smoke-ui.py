"""Visible smoke-test helper.

Only starts the desktop app for a short while, checks whether its window
becomes visible, optionally captures a screenshot of the window rectangle,
and then closes the process it started itself.
"""
import ctypes
import os
import subprocess
import sys
import time
from ctypes import wintypes

TITLE = "直播采集测试台 · Rust"


def find_window(pid):
    user32 = ctypes.windll.user32
    matches = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def cb(hwnd, lparam):
        if not user32.IsWindowVisible(hwnd):
            return True
        buf = ctypes.create_unicode_buffer(512)
        user32.GetWindowTextW(hwnd, buf, 512)
        if TITLE in buf.value:
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
            matches.append((hwnd, owner.value, buf.value))
        return True

    user32.EnumWindows(cb, 0)
    return matches


def rect_of(hwnd):
    user32 = ctypes.windll.user32
    rect = wintypes.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rect))
    return (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)


def capture(hwnd, out_path):
    """PrintWindow-based capture: works even when the window is partly hidden via ShowWindow(SW_HIDE)."""
    from PIL import Image
    user32 = ctypes.windll.user32
    user32.SetProcessDPIAware()
    if len(sys.argv) > 4 and sys.argv[4] == "offscreen":
        # The title bar counts; keep it optional because PrintWindow still renders hidden windows.
        pass
    left, top, w, h = rect_of(hwnd)
    gdi32 = ctypes.windll.gdi32
    hdc_win = user32.GetWindowDC(hwnd)
    hdc_mem = gdi32.CreateCompatibleDC(hdc_win)
    bmp = gdi32.CreateCompatibleBitmap(hdc_win, w, h)
    gdi32.SelectObject(hdc_mem, bmp)
    ok = user32.PrintWindow(hwnd, hdc_mem, 2)  # PW_RENDERFULLCONTENT
    class BITMAPINFOHEADER(ctypes.Structure):
        _fields_ = [("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
                    ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
                    ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
                    ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD)]
    bi = BITMAPINFOHEADER()
    bi.biSize = ctypes.sizeof(BITMAPINFOHEADER)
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


def main():
    exe = sys.argv[1]
    shot = sys.argv[2] if len(sys.argv) > 2 else None
    wait = float(sys.argv[3]) if len(sys.argv) > 3 else 4.0
    proc = subprocess.Popen([exe], cwd=os.path.dirname(exe))
    try:
        deadline = time.time() + 20
        found = []
        while time.time() < deadline:
            found = find_window(proc.pid)
            if found:
                break
            time.sleep(0.25)
        print("visible windows:", found)
        if found:
            time.sleep(wait)
            if shot:
                capture(found[0][0], shot)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


if __name__ == "__main__":
    main()
