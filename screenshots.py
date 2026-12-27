#!/usr/bin/env python3
"""Retakes the screenshots of the app for the site, then the one of the site for the readme.

    ./screenshots.py                 all windows
    ./screenshots.py start           only some: start, settings, timer

Runs the real app on a private, invisible X display. Your own settings are neither used nor
changed. Needs Xephyr, ffmpeg and Chromium.
"""

import ctypes
import os
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SITE = ROOT / "site"
SCREEN = (2640, 1800)  # pixels, fits the biggest window
SMALL = (480, 960)  # widths of the smaller copies, as in the srcset of the site
BROWSERS = ("chromium", "chromium-browser", "google-chrome")
FLATPAK = "org.chromium.Chromium"
FFMPEG = ("ffmpeg", "-hide_banner", "-loglevel", "error", "-y")


class Display:
    """A private, invisible X server. Positions are in points, from the top left of the window."""

    def __init__(self, scale):
        self.scale = scale  # pixels per point
        self.x = ctypes.CDLL("libX11.so.6")
        self.xtst = ctypes.CDLL("libXtst.so.6")
        self.x.XOpenDisplay.restype = ctypes.c_void_p
        self.x.XDefaultRootWindow.restype = ctypes.c_ulong
        self.x.XCreateSimpleWindow.restype = ctypes.c_ulong
        self.x.XStringToKeysym.restype = ctypes.c_ulong

        # Xephyr draws into a window that is never shown, so nothing pops up on the desktop
        # and the real mouse cannot get in the way
        self.host = self.connect(None)
        root = ctypes.c_ulong(self.x.XDefaultRootWindow(self.host))
        black = ctypes.c_ulong(0)
        parent = self.x.XCreateSimpleWindow(self.host, root, 0, 0, *SCREEN, 0, black, black)
        self.x.XSync(self.host, 0)

        read, write = os.pipe()
        self.server = subprocess.Popen(
            ["Xephyr", "-parent", str(parent), "-displayfd", str(write), "-noreset"],
            pass_fds=[write],
            stderr=subprocess.DEVNULL,
        )
        os.close(write)
        with os.fdopen(read) as pipe:
            number = pipe.readline().strip()
        if not number:
            sys.exit("Xephyr did not start")
        self.name = f":{number}"
        self.d = self.connect(self.name.encode())

    def connect(self, name):
        display = self.x.XOpenDisplay(name)
        if not display:
            sys.exit(f"Cannot connect to the X display {name or ''}")
        return ctypes.c_void_p(display)

    def close(self):
        self.x.XCloseDisplay(self.d)
        self.server.terminate()
        self.server.wait()
        self.x.XCloseDisplay(self.host)

    def pixels(self):
        size = "{}x{}".format(*SCREEN)
        return subprocess.run(
            [*FFMPEG, "-f", "x11grab", "-draw_mouse", "0", "-video_size", size, "-i", self.name]
            + ["-frames:v", "1", "-vf", "format=gbrp,format=gray", "-f", "rawvideo", "-"],
            check=True,
            capture_output=True,
        ).stdout

    def settle(self, still=0.3):
        """Waits until something is drawn and has not changed for some seconds."""
        self.x.XSync(self.d, 0)
        end = time.monotonic() + 15
        last, since = None, 0
        while time.monotonic() < end:
            now = self.pixels()
            if now != last:
                last, since = now, time.monotonic()
            elif any(now) and time.monotonic() - since >= still:
                return now
            time.sleep(0.05)
        sys.exit("The app keeps changing or draws nothing")

    def react(self, action):
        """Does something until the app shows a result, as a busy app can miss a click."""
        before = self.settle()
        for _ in range(4):
            action()
            self.x.XSync(self.d, 0)
            end = time.monotonic() + 2
            while time.monotonic() < end:
                if self.pixels() != before:
                    return
                time.sleep(0.05)
        sys.exit("The app did not react")

    def find_window(self):
        for _ in range(100):
            out = subprocess.run(
                ["xwininfo", "-display", self.name, "-name", "timergo"],
                capture_output=True,
                text=True,
            ).stdout
            if "IsViewable" in out:
                return ctypes.c_ulong(int(out.split("Window id: ")[1].split()[0], 16))
            time.sleep(0.1)
        sys.exit("The app did not open a window")

    def resize(self, window, w, h):
        self.x.XMoveResizeWindow(self.d, window, 0, 0, w * self.scale, h * self.scale)
        # there is no window manager to give the keyboard to the app
        self.x.XSetInputFocus(self.d, window, 1, 0)
        self.settle()

    def move(self, x, y, inside=True):
        """Moves the mouse until the app notices, which shows or hides its title bar.

        Returns the picture. The app takes the private display for a full screen, where it hides
        the title bar again after 2 seconds, so a later picture may lack it.
        """
        x, y = int(x * self.scale), int(y * self.scale)
        bar = slice(SCREEN[0] * 5 * self.scale, SCREEN[0] * 25 * self.scale)
        for _ in range(10):
            for nudge in (1, 0):  # staying in place would not count as a move
                self.xtst.XTestFakeMotionEvent(self.d, -1, x + nudge, y, ctypes.c_ulong(0))
                self.x.XSync(self.d, 0)
                time.sleep(0.05)
            pixels = self.settle(0.2)
            if any(pixels[bar]) == inside:
                return pixels
        sys.exit("The app does not follow the mouse")

    def click(self, x, y):
        def press():
            for down in (1, 0):
                self.xtst.XTestFakeButtonEvent(self.d, 1, down, ctypes.c_ulong(0))
                self.x.XSync(self.d, 0)
                time.sleep(0.05)

        self.move(x, y)
        self.react(press)

    def type(self, *keys):
        for key in keys:
            symbol = ctypes.c_ulong(self.x.XStringToKeysym(key.encode()))
            code = self.x.XKeysymToKeycode(self.d, symbol)
            for down in (1, 0):
                self.xtst.XTestFakeKeyEvent(self.d, code, down, ctypes.c_ulong(0))
            self.x.XSync(self.d, 0)
            time.sleep(0.2)

    def save(self, pixels, name, w, h):
        """Saves the window from a picture of the screen, in full size and as smaller copies."""
        full = SITE / f"{name}.png"
        size = "{}x{}".format(*SCREEN)
        crop = f"crop={w * self.scale}:{h * self.scale}:0:0"
        raw = ["-f", "rawvideo", "-pix_fmt", "gray", "-video_size", size, "-i", "-"]
        run_ffmpeg(*raw, "-vf", crop, full, input=pixels)
        for width in SMALL:
            small = SITE / f"{name}-{width}.png"
            run_ffmpeg("-i", full, "-vf", f"scale={width}:-2:flags=lanczos", small)


def run_ffmpeg(*args, input=None):
    subprocess.run([*FFMPEG, *args], check=True, input=input)


def shoot_start(display, window):
    w, h = 660, 450
    display.resize(window, w, h)
    display.click(w / 2, 165)
    display.type("2", "1")
    display.click(w / 2, 270)  # an empty spot, hides the text cursor
    display.settle(1.2)  # longer than a blink, so the text cursor is really gone
    display.save(display.move(w / 2, 270), "start", w, h)


def shoot_settings(display, window):
    w, h = 456, 450
    display.resize(window, w, h)
    display.click(w - 45, h - 25)  # Settings
    display.click(294, 90)  # Pausing: Off
    display.move(w + 50, h / 2, inside=False)
    display.save(display.settle(1), "settings", w, h)


def shoot_timer(display, window):
    w, h = 300, 138  # small enough for the biggest digits
    display.resize(window, 440, 300)
    display.click(220, 165)
    display.type("5", "9")
    started = time.monotonic()
    display.type("Return")
    display.resize(window, w, h)
    display.move(w + 50, h / 2, inside=False)
    time.sleep(max(0, started + 6.5 - time.monotonic()))  # until 58:54
    display.save(display.pixels(), "timer", w, h)


# with the pixels per point, for sharp pictures
SHOTS = {"start": (shoot_start, 4), "settings": (shoot_settings, 4), "timer": (shoot_timer, 6)}


def shoot(name):
    """Runs a fresh copy of the app, with the default settings."""
    take, scale = SHOTS[name]
    display = Display(scale)
    app = None
    with tempfile.TemporaryDirectory() as data:
        # the scale, as the zoom of egui: the private display has no monitor to set it on
        saved = Path(data) / "timergo/app.ron"
        saved.parent.mkdir()
        saved.write_text(f'{{"egui": "(options:(zoom_factor:{scale}.0))"}}')
        env = {k: v for k, v in os.environ.items() if not k.startswith("WAYLAND_")}
        env |= {
            "DISPLAY": display.name,
            "XDG_DATA_HOME": data,
            "HTTPS_PROXY": "http://127.0.0.1:9",  # no update check, its popup would be in the way
        }
        try:
            app = subprocess.Popen([ROOT / "target/release/timergo"], env=env)
            take(display, display.find_window())
        finally:
            if app:
                app.kill()
                app.wait()
            display.close()


def shoot_site():
    browser = next(filter(None, map(shutil.which, BROWSERS)), None)
    command = [browser] if browser else ["flatpak", "run", FLATPAK]
    # in the project, as a sandboxed browser does not see /tmp
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as profile:
        shot = Path(profile) / "site.png"
        subprocess.run(
            [
                *command,
                "--headless",
                f"--user-data-dir={profile}/profile",
                "--force-prefers-reduced-motion",  # skips the opening animation
                "--hide-scrollbars",
                "--window-size=1440,810",
                "--force-device-scale-factor=2",
                "--virtual-time-budget=5000",
                f"--screenshot={shot}",
                (SITE / "index.html").as_uri(),
            ],
            check=True,
            stderr=subprocess.DEVNULL,
        )
        run_ffmpeg("-i", shot, "-pix_fmt", "rgb24", ROOT / "assets/screenshot.png")


def main():
    names = sys.argv[1:] or list(SHOTS)
    if unknown := set(names) - set(SHOTS):
        sys.exit(f"Unknown: {', '.join(sorted(unknown))}. Choose from {', '.join(SHOTS)}.")
    subprocess.run(["cargo", "build", "--release"], cwd=ROOT, check=True)
    with ThreadPoolExecutor() as pool:
        list(pool.map(shoot, names))
    shoot_site()


if __name__ == "__main__":
    main()
