##! Drive a real Chromium through navigation, typing, scrolling and a popup.
use tinyland.xsh.tlr

proc tap(child: ProcessHandle, code: Int) {
  tlr.key(child, code, true)
  tlr.key(child, code, false)
}

let binary = args.get(0)?
let browser = args.get(1)?
let dir = args.get(2)?
let fixture = args.get(3)?
fp"{dir}/desktop.conf".write("bind super+q exit\n")
let command = process.command_argv(binary, [binary, "--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--desktop", f"{dir}/desktop.conf", "--", browser, "--ozone-platform=wayland", "--disable-gpu", "--no-first-run", "--no-default-browser-check", f"--user-data-dir={dir}/profile", f"file://{fixture}/first.html"])
let child = tlr.start(command, 60s)?
let screen = tlr.ready(child)?
let first = tlr.wait_pixel(child, screen, 400, 350, bytes.from_ints([30, 20, 10])?)?
tlr.click(child, 100, 140)
let second = tlr.wait_pixel(child, first, 400, 350, bytes.from_ints([60, 50, 40])?)?
for code in [45, 31, 35] { tap(child, code) }
let typed = tlr.wait_pixel(child, second, 400, 350, bytes.from_ints([90, 80, 70])?)?
assert tlr.wheel(child, 0, 121) is Err(_)
tlr.wheel(child, 0, -4)
let scrolled = tlr.wait_pixel(child, typed, 400, 350, bytes.from_ints([120, 110, 100])?)?
tlr.click(child, 100, 200)
let popup = tlr.wait_pixel(child, scrolled, 400, 350, bytes.from_ints([150, 140, 130])?)?
tlr.click(child, 400, 350)
let _ = tlr.wait_pixel(child, popup, 400, 350, bytes.from_ints([180, 170, 160])?)?
tlr.key(child, 125, true)
tap(child, 16)
tlr.key(child, 125, false)
tlr.finish(child)
assert !fp"{dir}/wayland-test".exists()?
assert !fp"{dir}/tinyland-wayland-test.sock".exists()?
