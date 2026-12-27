#!/usr/bin/env python3
"""Runs real Wayland programs in remote sessions of a Tinyland binary and checks what they show.

Not one of the ordinary tests: docs/verification.md names the programs.
Every step leaves its pictures, the log of the session and each program's protocol log in the output directory.
"""
import argparse
import concurrent.futures
import contextlib
import enum
import json
import os
import pathlib
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

KEYS = {"esc": 1, "enter": 28, "ctrl": 29, "a": 30, "f": 33, "shift": 42, "c": 46, "v": 47, "alt": 56}
FOOT = ("foot", "-o", "cursor.blink=no", "sh", "-c")
# They draw without moving, so that the same window has the same picture again.
STILL = [(*FOOT, "seq 500; exec sleep 1000"), ("weston-cliptest",), ("gtk4-demo",)]
START = [*STILL, ("featherpad",), ("weston-simple-shm",), ("weston-subsurfaces",), ("weston-stacking",), ("weston-simple-egl",),
         ("gtk3-widget-factory",), ("gtk4-widget-factory",), ("epiphany-browser", "--private-instance", "about:blank")]


class Missing(Exception):
    pass


class ToolFailed(Exception):
    pass


class Result(enum.Enum):
    OK = "ok"
    SKIPPED = "skipped"
    FAILED = "FAILED"


class Session:
    """The viewer of a remote session: it takes the frames, and sends input as a person would."""

    def __init__(self, tinyland, out, size=(1000, 700), config="gap 6\nborder 2\n"):
        self.size, self.out, self.apps, self.frames, self.shots, self.held, self.hold = size, out, [], 0, 0, None, False
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        self.dir = tempfile.mkdtemp(prefix="tl-")
        pathlib.Path(self.dir, "desktop.conf").write_text(config)
        self.env = {key: value for key, value in os.environ.items() if key not in ("DISPLAY", "WAYLAND_DISPLAY")} | {
            "HOME": self.dir, "XDG_RUNTIME_DIR": self.dir, "XDG_CACHE_HOME": self.dir, "XDG_CONFIG_HOME": self.dir, "XDG_DATA_HOME": self.dir,
            "GDK_BACKEND": "wayland", "QT_QPA_PLATFORM": "wayland", "GSETTINGS_BACKEND": "memory", "LIBGL_ALWAYS_SOFTWARE": "1", "GSK_RENDERER": "cairo"}
        self.log = open(out / "tinyland.log", "wb")
        self.process = subprocess.Popen(
            [tinyland, "--remote", "--width", str(size[0]), "--height", str(size[1]), "--socket", "wayland-t", "--desktop", self.dir + "/desktop.conf"],
            env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log)
        self.pixels = bytearray(size[0] * size[1] * 4)
        assert self.message()[0] == 1, "the session doesn't start"

    def read(self, count):
        data = bytearray()
        while len(data) < count:
            part = os.read(self.process.stdout.fileno(), count - len(data)) if select.select([self.process.stdout], [], [], 15)[0] else b""
            assert part, f"the session ended or hangs, see {self.log.name}"
            data += part
        return bytes(data)

    def message(self):
        head = self.read(9)
        assert head[:4] == b"TLR1"
        return head[4], self.read(struct.unpack("<I", head[5:])[0])

    def send(self, tag, body):
        self.process.stdin.write(b"TLR1" + bytes([tag]) + struct.pack("<I", len(body)) + body)
        self.process.stdin.flush()

    def take(self, tag, body):
        if tag == 5:
            return
        if tag == 2:
            self.pixels = bytearray(body[8:])
        else:
            assert tag == 4, tag
            self.take_rects(body)
        self.frames += 1
        self.held = body[:8]
        if not self.hold:
            self.present()

    def take_rects(self, body):
        count, = struct.unpack_from("<I", body, 8)
        at, stride = 12 + count * 16, self.size[0] * 4
        for index in range(count):
            x, y, width, height = struct.unpack_from("<IIII", body, 12 + index * 16)
            columns, rows, solid = -(-width // 64), -(-height // 64), []
            for _ in range(columns * rows):
                solid.append(body[at + 1:at + 5] if body[at] == 1 else None)
                at += 5 if body[at] == 1 else 1
            for row in range(height):
                for column in range(columns):
                    size = min(64, width - column * 64) * 4
                    to = (y + row) * stride + (x + column * 64) * 4
                    color = solid[row // 64 * columns + column]
                    if color:
                        self.pixels[to:to + size] = color * (size // 4)
                    else:
                        self.pixels[to:to + size] = body[at:at + size]
                        at += size
        assert at == len(body)

    def present(self):
        """Says that the viewer shows the last frame."""
        self.send(16, self.held)
        self.held = None

    def run(self, seconds, until=lambda: False):
        end = time.monotonic() + seconds
        while time.monotonic() < end and not until():
            if select.select([self.process.stdout], [], [], 0.02)[0]:
                self.take(*self.message())
        return until()

    def quiet(self):
        """Until no frame has come for a while."""
        for _ in range(20):
            before = self.frames
            self.run(0.5)
            if self.frames == before:
                return

    def shot(self, name):
        width, height = self.size
        rgb = bytearray(width * height * 3)
        rgb[0::3], rgb[1::3], rgb[2::3] = self.pixels[2::4], self.pixels[1::4], self.pixels[0::4]
        lines = b"".join(b"\0" + rgb[row * width * 3:(row + 1) * width * 3] for row in range(height))
        chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
        self.shots += 1
        (self.out / f"{self.shots:02}-{name}.png").write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(lines, 1)) + chunk(b"IEND", b""))
        return bytes(self.pixels)

    def part(self, x, y, width, height):
        stride = self.size[0] * 4
        return b"".join(self.pixels[row * stride + x * 4:row * stride + (x + width) * 4] for row in range(y, y + height))

    def app(self, *command, debug=True):
        if not shutil.which(command[0]):
            raise Missing(command[0])
        log = open(self.out / f"{len(self.apps):02}-{command[0]}.log", "wb")
        own_bus = ["dbus-run-session", "--"] if shutil.which("dbus-run-session") and command[0].startswith(("gtk", "feather", "epiphany")) else []
        env = self.env | {"WAYLAND_DISPLAY": "wayland-t"} | ({"WAYLAND_DEBUG": "1"} if debug else {})
        app = subprocess.Popen([*own_bus, *command], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        app.log = pathlib.Path(log.name)
        self.apps.append(app)
        return app

    def tool(self, *command, data=b""):
        """The output of a program that ends by itself, which the session has to serve meanwhile."""
        if not shutil.which(command[0]):
            raise Missing(command[0])
        with tempfile.TemporaryFile() as given, tempfile.TemporaryFile() as out:
            given.write(data)
            given.seek(0)
            tool = subprocess.Popen(command, env=self.env | {"WAYLAND_DISPLAY": "wayland-t"}, stdin=given, stdout=out, stderr=out)
            if not self.run(10, lambda: tool.poll() is not None):
                tool.kill()
                tool.wait()
                raise AssertionError(f"{command[0]} hangs")
            out.seek(0)
            output = out.read()
            if tool.returncode != 0:
                raise ToolFailed(f"{command[0]} exited {tool.returncode}: {output!r}")
            return output

    def ask(self, request):
        """Asks the control socket, while the session goes on."""
        with socket.socket(socket.AF_UNIX) as control:
            control.connect(self.dir + "/tinyland-wayland-t.sock")
            control.sendall(json.dumps(request).encode() + b"\n")
            answer = bytearray()
            while not answer.endswith(b"\n"):
                self.run(1, lambda: select.select([control], [], [], 0)[0])
                answer += control.recv(1 << 16)
        return json.loads(answer)

    def act(self, *action):
        self.ask({"request": "run", "action": list(action)})

    def windows(self):
        return len(self.ask({"request": "state"})["state"]["windows"])

    def waiting(self):
        return len(self.ask({"request": "state"})["state"]["waiting_for_memory"])

    def expect_windows(self, count):
        for _ in range(100):
            if self.windows() == count:
                return
            self.run(0.2)
        raise AssertionError(f"{self.windows()} windows instead of {count}")

    def click(self, x, y):
        self.send(18, struct.pack("<III", 1, x, y))
        for down in (1, 0):
            self.send(19, struct.pack("<IBB", 1, 1, down))
        self.run(0.1)

    def keys(self, *names):
        for down, order in ((1, names), (0, names[::-1])):
            for name in order:
                self.send(17, struct.pack("<IHB", 1, KEYS[name], down))
        self.run(0.1)

    def kill(self, app):
        with contextlib.suppress(ProcessLookupError):
            os.killpg(app.pid, signal.SIGKILL)
        app.wait()

    def check_logs(self):
        for app in self.apps:
            for line in app.log.read_text(errors="replace").splitlines():
                assert not ("wl_display" in line and ".error(" in line), f"{app.log.name}: {line}"

    def end(self):
        for app in self.apps:
            self.kill(app)
        self.process.stdin.close()
        with contextlib.suppress(subprocess.TimeoutExpired):
            self.process.wait(10)
        self.process.kill()
        self.log.close()
        shutil.rmtree(self.dir, ignore_errors=True)


def start(command):
    def step(session):
        session.app(*command)
        # A browser may ask something in a second window.
        assert session.run(20, lambda: session.windows() > 0), "no window comes"
        session.quiet()
        session.shot("start")
        colors = {bytes(session.pixels[at:at + 4]) for at in range(0, len(session.pixels), 4 * 97)}
        assert len(colors) > 3, "nothing is drawn"
    step.__name__ = "start " + command[0]
    return step


def resize(command):
    def step(session):
        session.app(*command)
        session.expect_windows(1)
        session.quiet()
        before = session.shot("before")
        session.app("weston-simple-shm")
        session.expect_windows(2)
        session.run(1)
        assert session.shot("beside-another") != before
        session.kill(session.apps[1])
        session.expect_windows(1)
        session.quiet()
        assert session.shot("alone-again") == before, "the picture differs after two changes of size"
        session.act("toggle-fullscreen")
        session.quiet()
        assert session.shot("fullscreen") != before
        session.act("toggle-fullscreen")
        session.quiet()
        assert session.shot("back") == before, "the picture differs after fullscreen"
    step.__name__ = "resize " + command[0]
    return step


def menu(session):
    """Qt's File menu, opened by key, also under a floating window."""
    session.app("featherpad")
    session.expect_windows(1)
    session.quiet()
    closed = session.shot("closed")
    session.keys("alt", "f")
    session.run(1)
    assert session.shot("open") != closed, "the menu doesn't show"
    # Below its upper edge, where the window beside it changes the frame.
    place = (20, 60, 100, 200)
    entries = session.part(*place)
    session.keys("esc")
    session.keys("esc")
    session.run(1)
    assert session.part(*place) != entries, "the menu stays"
    session.app("weston-simple-damage")
    session.expect_windows(2)
    session.act("toggle-floating")
    session.run(1)
    session.click(700, 500)
    session.shot("under-a-floating-window")
    session.keys("alt", "f")
    session.run(1)
    session.shot("open-over-it")
    assert session.part(*place) == entries, "the floating window hides the menu"


def clipboard(session):
    data = os.urandom(3 << 20)
    session.tool("wl-copy", "-t", "application/octet-stream", data=data)
    assert session.tool("wl-paste", "-t", "application/octet-stream") == data, "3 MiB arrive changed"
    session.app(*FOOT[:4], "-c", "cat > $XDG_RUNTIME_DIR/typed")
    session.expect_windows(1)
    session.tool("wl-copy", data="from a program é".encode())
    session.keys("ctrl", "shift", "v")
    session.run(0.5)
    session.keys("enter")
    session.run(0.5)
    assert pathlib.Path(session.dir, "typed").read_text() == "from a program é\n"
    session.send(22, struct.pack("<I", 1) + "from the viewer ü".encode())
    session.run(0.3)
    assert session.tool("wl-paste", "-n").decode() == "from the viewer ü"


def ending_while_drawing(session):
    """Programs die at any moment, half of the time while the viewer has not shown the last frame."""
    for turn in range(10):
        session.hold = turn % 2 == 0
        apps = [session.app(name) for name in ("weston-simple-shm", "weston-simple-damage", "weston-flower", "weston-subsurfaces")]
        session.run(0.2 + turn * 0.07)
        for app in apps:
            session.kill(app)
        session.run(0.2)
        session.hold = False
        if session.held:
            session.present()
    session.expect_windows(0)
    session.quiet()
    session.shot("empty")
    assert not any(session.part(0, 0, 400, 300)[at] for at in range(0, 400 * 300 * 4, 4)), "something is left"
    start(("weston-simple-shm",))(session)


def full_memory(session):
    """Terminals of 4K fill what all programs share. The next ones wait, and show when others end."""
    session.act("layout", "monocle")
    # 32 windows, or a quarter of the machine's memory.
    memory = os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES")
    fit = min(32, max(memory // 4, 256 << 20) // (3840 * 2160 * 4))
    for number in range(fit + 4):
        session.app(*FOOT, f"echo window {number}; exec sleep 1000", debug=False)
        session.run(0.15)
    session.run(3)
    waiting, windows = session.waiting(), session.windows()
    print(f"  {windows} windows, {waiting} programs wait")
    assert waiting >= 4 and all(app.poll() is None for app in session.apps), "no program waits, or one was closed"
    session.kill(session.apps[0])
    session.run(2)
    assert session.waiting() < waiting, "a program that ends lets none show"
    for app in session.apps[1:1 + waiting + 2]:
        session.kill(app)
    session.run(3)
    assert session.waiting() == 0
    session.expect_windows(fit + 4 - 1 - waiting - 2)
    session.shot("the rest")


def attempt(step, tinyland, out):
    """Runs a step in a session of its own, and returns what came of it."""
    options = {"size": (3840, 2160), "config": "gap 0\nborder 0\n"} if step is full_memory else {}
    session = Session(tinyland, out / step.__name__.replace(" ", "-").replace("_", "-"), **options)
    try:
        step(session)
        session.check_logs()
        return Result.OK, ""
    except Missing as missing:
        return Result.SKIPPED, f"({missing} is not installed)"
    except (AssertionError, ToolFailed) as error:
        with contextlib.suppress(Exception):
            session.shot("failed")
        return Result.FAILED, str(error)
    finally:
        session.end()


def main():
    parser = argparse.ArgumentParser(description=__doc__, epilog="Example: python3 -B tinyland/harness/real-apps.py --release target/release/tinyland")
    parser.add_argument("--release", action="store_true", help="fail if any program is missing")
    parser.add_argument("tinyland")
    parser.add_argument("output_directory", nargs="?", default=".work/real-apps")
    args = parser.parse_args()
    tinyland, out = os.path.abspath(args.tinyland), pathlib.Path(args.output_directory).resolve()
    steps = [full_memory, *map(start, START), *map(resize, STILL), menu, clipboard, ending_while_drawing]
    failed = False
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        for step, (result, detail) in zip(steps, pool.map(lambda step: attempt(step, tinyland, out), steps)):
            failed |= result != Result.OK if args.release else result == Result.FAILED
            print(f"{result.value:8}{step.__name__} {detail}", flush=True)
    print(f"pictures and logs: {out}")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
