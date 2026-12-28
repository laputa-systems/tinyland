##! Launch a real application through a filtered Tinyland menu.
use tlr

proc chord(child: ProcessHandle, key: Int) {
  tlr.key(child, 125, true)
  tlr.key(child, key, true)
  tlr.key(child, key, false)
  tlr.key(child, 125, false)
}

proc wait_menu(child: ProcessHandle, initial: tlr.Screen, filtered: Bool) -> Result[tlr.Screen] {
  var screen = initial
  let selected = bytes.from_ints([82, 66, 59])?
  let background = bytes.from_ints([32, 28, 26])?
  loop {
    screen = tlr.next_frame(child, screen)?
    continue when screen.rows.get(201)?.slice(640 * 4, 3) != selected
    var empty = true
    for y in range(34) {
      let row = screen.rows.get(218 + y)?
      for x in range(132) {
        guard row.slice((158 + x) * 4, 3) == background else {
          empty = false
          break
        }
      }
      break unless empty
    }
    return Ok(screen) when empty == filtered
  }
}

let binary = args.get(0)?
let dir = args.get(1)?
let command = process.command_argv(binary, [binary, "--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--desktop", f"{dir}/desktop.conf"])
let child = tlr.start(command, 30s)?
let screen = tlr.ready(child)?
assert screen.width == 800 and screen.height == 600
chord(child, 32)
let menu = wait_menu(child, screen, false)?
for key in [17, 35, 18, 18, 38] {
  tlr.key(child, key, true)
  tlr.key(child, key, false)
}
let filtered = wait_menu(child, menu, true)?
let receipt = fp"{dir}/started"
let events = fs.watch([], [receipt], 5s)?
assert !receipt.exists()?
tlr.click(child, 200, 194)
for changed in events {
  assert changed
  break
}
assert receipt.exists()?
chord(child, 16)
let status = wait child?
assert status.exited_with(0)
