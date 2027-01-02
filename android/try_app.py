"""Uses the phone app in a running emulator the way people do: updates it from the published version,
signs in, connects to a PC, looks, taps, types and leaves. The PC is the test `a_pc_for_the_app`, which
plays what the encoder of a real one recorded.

    python3 android/try_app.py published.apk new.apk
"""
import os
import re
import secrets
import struct
import subprocess
import sys
import threading
import time

APP = "com.rustsec.client"
PASSWORD = "a" + secrets.token_hex(8)
PC = ["cargo", "test", "-p", "rustsec-android-ffi", "a_pc_for_the_app", "--", "--ignored", "--nocapture"]
RED, GREEN, BLUE, WHITE = (255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)


def adb(*words):
    return subprocess.run(["adb", *words], check=True, stdout=subprocess.PIPE).stdout


def until(what, look, seconds=60):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if found := look():
            print("ok:", what, flush=True)
            return found
        time.sleep(0.5)
    sys.exit(f"waited {seconds} seconds for {what}")


def snap(name):
    with open(f"shown/{name}.png", "wb") as file:
        file.write(adb("exec-out", "screencap", "-p"))


def views():
    """Text, kind and middle of everything on the screen. Empty while it moves."""
    xml = adb("exec-out", "uiautomator", "dump", "/dev/tty").decode()
    nodes = re.findall(r'<node[^>]* text="([^"]*)"[^>]* class="([^"]*)"[^>]* bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', xml)
    return [(text, kind, (int(l) + int(r)) // 2, (int(t) + int(b)) // 2) for text, kind, l, t, r, b in nodes]


def tap(x, y):
    adb("shell", "input", "tap", str(x), str(y))


def press(label):
    tap(*until(f'"{label}"', lambda: next((view for view in views() if view[0] == label), None))[2:])


def shows(*corners):
    """Whether these colours are in the corners of the PC's picture."""
    raw = adb("exec-out", "screencap")
    w, h = struct.unpack_from("<II", raw)
    wide, pixels = h * 16 // 9, len(raw) - w * h * 4
    if wide > w:
        return False
    for i, colour in enumerate(corners):
        x, y = (w - wide) // 2 + wide * (1 + i % 2 * 2) // 4, h * (1 + i // 2 * 2) // 4
        at = pixels + (y * w + x) * 4
        if any(abs(a - b) > 60 for a, b in zip(raw[at:at + 3], colour)):
            return False
    return True


def try_app(published, new):
    pc = subprocess.Popen(PC, env={**os.environ, "TRY_PASSWORD": PASSWORD}, stdout=subprocess.PIPE, text=True)
    heard = []

    def listen():
        for line in pc.stdout:
            print("PC:", line, end="", flush=True)
            heard.append(line)

    def said(text):
        until(text, lambda: any(text in line for line in heard) or pc.poll() and sys.exit("the PC gave up"), 90)

    wifi_is_awake = lambda: b"WifiLock{rustsec " in adb("shell", "dumpsys", "wifi")
    threading.Thread(target=listen, daemon=True).start()
    started = ["adb", "shell", "getprop", "sys.boot_completed"]
    until("the phone has started", lambda: subprocess.run(started, capture_output=True).stdout.strip() == b"1", 300)
    adb("install", published)
    # Android refuses an update that is signed with another key or is not newer.
    adb("install", "-r", new)

    # Android puts these on top of the app: how full screen works, and that the emulator is slow.
    adb("shell", "settings", "put", "secure", "immersive_mode_confirmations", "confirmed")
    adb("shell", "settings", "put", "global", "hide_error_dialogs", "1")
    adb("shell", "am", "start", "-W", "-n", f"{APP}/.MainActivity")
    for i, text in enumerate(["try", PASSWORD]):
        fields = until("the sign-in page", lambda: [view for view in views() if view[1].endswith("EditText")])
        tap(*fields[i][2:])
        time.sleep(1)
        adb("shell", "input", "text", text)
    if b"mInputShown=true" in adb("shell", "dumpsys", "input_method"):
        adb("shell", "input", "keyevent", "BACK")
    snap("1-sign-in")
    press("Sign in")

    listed = lambda: {"Online", "On this network"} & {view[0] for view in views()}
    until("the PC is on the list", lambda: listed() or press("Reload"), 120)
    snap("2-computers")
    press("Settings")
    until("the settings", lambda: "Constant FPS (fast games)" in {view[0] for view in views()})
    snap("2-settings")
    press("Computers")
    press("Connect")
    said("H264 is on the screen")
    until("it looks right", lambda: shows(RED, GREEN, BLUE, WHITE), 20)
    snap("3-h264")
    until("the Wi-Fi stays awake", wifi_is_awake, 10)
    adb("shell", "input", "tap", "1000", "500")
    said("Hevc is on the screen")
    until("it looks right", lambda: shows(GREEN, RED, BLUE, WHITE), 20)
    snap("4-hevc")
    adb("shell", "input", "text", r"it\'s")
    said("the text is here")
    # It stays as long as the window does. In the middle it would hide the picture and the menu.
    until("why clicks do nothing", lambda: any("administrator" in view[0] and view[3] < 270 for view in views()))
    snap("5-ignored")
    adb("shell", "input", "keyevent", "BACK")
    press("Quick keys")
    until("the quick keys", lambda: "Alt + Tab" in {view[0] for view in views()})
    snap("5-menu")
    press("Disconnect")
    until("the list again", lambda: "Computers" in {view[0] for view in views()})
    until("the Wi-Fi may sleep again", lambda: not wifi_is_awake(), 10)
    if pc.wait(100):
        sys.exit("the PC is not happy")
    crashes = adb("logcat", "-d", "-b", "crash").decode(errors="replace")
    if APP in crashes:
        sys.exit(crashes)


os.makedirs("shown", exist_ok=True)
try:
    try_app(*sys.argv[1:])
finally:
    snap("6-end")
    with open("shown/log.txt", "wb") as file:
        file.write(adb("logcat", "-d"))
