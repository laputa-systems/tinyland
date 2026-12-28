##! Drive the Laputa Wayland terminal in an isolated remote session.
use tinyland.xsh.tlr

let binary = args.get(0)?
let terminal = args.get(1)?
let dir = args.get(2)?
const script = r"""printf '\033[48;2;211;47;35m\033[2J'; IFS= read -r line && printf '%s\n' "$line" > "$XDG_RUNTIME_DIR/typed" """
let command = process.command_argv(binary, [binary, "--remote", "--width", "640", "--height", "400", "--socket", "wayland-test", "--", terminal, "-e", "/bin/sh", "-c", script])
let child = tlr.start(command, 15s)?
let screen = tlr.ready(child)?
let shown = tlr.wait_pixel(child, screen, 320, 200, bytes.from_ints([35, 47, 211])?)?
for code in [45, 31, 35, 28] {
  tlr.key(child, code, true)
  tlr.key(child, code, false)
}
tlr.finish(child)
assert fp"{dir}/typed".read_text()? == "xsh\n"
assert !fp"{dir}/wayland-test".exists()?
