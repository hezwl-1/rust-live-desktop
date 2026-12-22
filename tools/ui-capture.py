"""Debug-only UI preview driver (uses RUST_LIVE_PREVIEW=1 in debug builds).

Captures a sequence of states by clicking buttons using physical pixel
coordinates measured from the latest PrintWindow screenshot, since the
egui scale factor on this machine (125-150% DPI) does not always match
the logical-to-physical mapping we'd otherwise assume.
"""
import ctypes, importlib.util, os, sys, time
from ctypes import wintypes
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("ui_live", os.path.join(HERE, "ui-live.py"))
u = importlib.util.module_from_spec(spec); spec.loader.exec_module(u)

u32 = ctypes.windll.user32; u32.SetProcessDPIAware()

def wait_window(secs=20):
    end = time.time() + secs
    while time.time() < end:
        w = u.find_window()
        if w: return w[0][0]
        time.sleep(0.4)
    raise RuntimeError("window timeout")

def click(hwnd, px, py, settle=0.7):
    """Click at window-physical pixel (px,py) as seen in a PrintWindow capture."""
    l, t, _, _ = u.rect_of(hwnd)
    # Capture includes window border/title area; window rect starts at (l,t).
    u32.SetForegroundWindow(hwnd); time.sleep(0.25)
    u32.SetCursorPos(l + px, t + py); time.sleep(0.2)
    u32.mouse_event(1, 1, 0, 0, 0); time.sleep(0.04); u32.mouse_event(1, -1, 0, 0, 0); time.sleep(0.12)
    u32.mouse_event(2, 0, 0, 0, 0); time.sleep(0.12); u32.mouse_event(4, 0, 0, 0, 0)
    time.sleep(settle)

def main(prefix):
    hwnd = wait_window()
    time.sleep(1.2)
    u.capture(hwnd, prefix + "-0-idle.png")
    # 开始采集按钮中心（窗口物理像素，取自 idle 截图：x 54..362, y 324..380）
    click(hwnd, (54 + 362) // 2, 206, 1.6)
    u.capture(hwnd, prefix + "-1-run.png")
    time.sleep(1.0)
    u.capture(hwnd, prefix + "-2-events.png")
    # 礼物 tab：按标签行查找；逻辑上在工具栏，物理约 (346+?, 206+?) 先直接截全屏分析太麻烦，用坐标推算
    # 分类 chip 「礼物」在逻辑约 (230, 160) -> 物理需按 egui 实际缩放 1.6~ 实测：全部 chip 中心 (110,160)*1.6+边
    click(hwnd, 619, 309, 1.0)
    u.capture(hwnd, prefix + "-2b-gifts.png")
    # 礼物目录按钮（实测窗口物理约 (1330, 206)）
    click(hwnd, 1380, 309, 1.2)
    u.capture(hwnd, prefix + "-3-catalog.png")

if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "ui"))
