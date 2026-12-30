##! Drive two terminals of a disposable Tinyland desktop through the upstream daemon's pointer and keyboard.
use launcher.tests.cua
use tinyland.xsh.tlr

## Starts actions of the driver, given in JSON. They change the picture, which must be taken meanwhile.
proc act(cli: NonEmpty[Str], socket: Str, steps: List[Str]) -> Result[ProcessHandle, Error] {
  let request = f"{{\"delay_ms\": 100, \"steps\": [{steps.join(", ")}]}}"
  Ok(process.spawn_duplex(process.command_argv("env", [@cli, "call", "run_steps", request, "--socket", socket]), 20s)?)
}

## Clicks where the driver says that the middle of the window is.
pure click(window: cua.Window) -> Str {
  let at = window.bounds
  f"{{\"tool\": \"click\", \"args\": {{\"scope\": \"desktop\", \"x\": {at.x + at.width / 2}, \"y\": {at.y + at.height / 2}}}}}"
}

## Drags from the first quarter of the window to the third, on one height.
pure drag(window: cua.Window) -> Str {
  let at = window.bounds
  let y = at.y + at.height / 2
  f"{{\"tool\": \"drag\", \"args\": {{\"scope\": \"desktop\", \"from_x\": {at.x + at.width / 4}, \"from_y\": {y}, \"to_x\": {at.x + at.width * 3 / 4}, \"to_y\": {y}}}}}"
}

pure text(value: Str) -> Str {
  f"{{\"tool\": \"type_text\", \"args\": {{\"scope\": \"desktop\", \"text\": \"{value}\"}}}}"
}

pure press(value: Str) -> Str {
  f"{{\"tool\": \"press_key\", \"args\": {{\"scope\": \"desktop\", \"key\": \"{value}\"}}}}"
}

let binary = args.get(0)?
let driver = args.get(1)?
let terminal = args.get(2)?
let library = args.get(3)?

# Each terminal is blue, notes what it reads, and shows the colour of a line that is wanted.
# After "drag" it notes what the mouse does: button, column and row, then M, or m for a release.
let reads = """
printf '\\033]11;#000080\\007'
while read -r line; do
  printf '%s\\n' "$line" >>"$NOTES"
  case $line in
    'héllo 😀') printf '\\033]11;#008000\\007' ;;
    right) printf '\\033]11;#800000\\007' ;;
    after) printf '\\033]11;#808000\\007' ;;
    drag)
      stty raw -echo
      printf '\\033[?1002h\\033[?1006h\\033]11;#800080\\007'
      exec cat >"$NOTES.mouse" ;;
  esac
done
"""

let blue = bytes.from_ints([128, 0, 0])?
let green = bytes.from_ints([0, 128, 0])?
let red = bytes.from_ints([0, 0, 128])?
let olive = bytes.from_ints([0, 128, 128])?
let purple = bytes.from_ints([128, 0, 128])?

tempdir dir {
  let socket = f"{dir}/cu.sock"
  let config = dir / "desktop.conf"
  let private = dir / "observe"
  let notes = dir / "notes"
  private.mkdir()
  private.chmod(0o700)
  config.write("bind super+l lock\nunlock-check /bin/false\n")
  let clean = ["env", "-i", "PATH=/usr/bin:/bin", "LANG=C.UTF-8", f"HOME={dir}", f"NOTES={notes}", f"XDG_RUNTIME_DIR={dir}", "XDG_SESSION_TYPE=wayland", "XDG_CURRENT_DESKTOP=Tinyland"]
  let both = f"{terminal} sh -c \"$READS\" & exec {terminal} sh -c \"$READS\""
  let command = process.command_argv("env", [@clean, f"READS={reads}", binary, "--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--observer-socket", f"{private}/wayland-test", "--observer-input", "--desktop", f"{config}", "--", "sh", "-c", both])
  let child = tlr.start(command, 60s)?
  var screen = tlr.ready(child)?
  loop {
    screen = tlr.next_frame(child, screen)?
    let row = screen.rows.get(400)?
    break when row.slice(800, 3) == blue and row.slice(2400, 3) == blue
  }
  let cli = [@clean, f"CUA_DRIVER_RS_HOME={dir}", f"CUA_HOME={dir}", "DO_NOT_TRACK=1", "CUA_TELEMETRY=0", "CUA_DRIVER_RS_TELEMETRY_ENABLED=false", "CUA_DRIVER_RS_ENABLE_WAYLAND=1", f"LD_LIBRARY_PATH={library}", f"WAYLAND_DISPLAY={private}/wayland-test", driver].require(NonEmpty[Str])?
  assert (run.text --timeout=5s @cli --version).trim() == "cua-driver 0.87.0"
  let events = fs.watch([], [fp"{socket}"], 5s)?
  let server = process.spawn_duplex(process.command_argv("env", [@cli, "serve", "--socket", socket]), 50s)?
  for changed in events {
    assert changed
    break
  }
  # Two tiles side by side, whichever terminal came first.
  let tiles = cua.windows(cli, socket)? |> sort-by .bounds.x
  assert [tile.bounds for tile in tiles] == [cua.Bounds(x: 10, y: 10, width: 422, height: 580), cua.Bounds(x: 444, y: 10, width: 346, height: 580)]
  let left = tiles.get(0)?
  let right = tiles.get(1)?
  let first = act(cli, socket, [click(left), text("héllo 😀"), press("enter")])?
  screen = tlr.wait_pixel(child, screen, 200, 400, green)?
  assert (wait first?).exited_with(0)
  # The shortcut clears the line.
  let second = act(cli, socket, [click(right), text("wrong"), press("ctrl+u"), text("right"), press("enter")])?
  screen = tlr.wait_pixel(child, screen, 600, 400, red)?
  assert (wait second?).exited_with(0)
  # The user types an a: with it goes nothing of the agent, and later the rest of the word.
  tlr.key(child, 30, true)
  tlr.key(child, 30, false)
  let refused = act(cli, socket, [text("no")])?
  let _ = wait refused?
  time.sleep(1200ms)
  let third = act(cli, socket, [text("fter"), press("enter")])?
  screen = tlr.wait_pixel(child, screen, 600, 400, olive)?
  assert (wait third?).exited_with(0)
  let fourth = act(cli, socket, [click(left), text("drag"), press("enter")])?
  screen = tlr.wait_pixel(child, screen, 200, 400, purple)?
  assert (wait fourth?).exited_with(0)
  let dragged = act(cli, socket, [drag(left)])?
  assert (wait dragged?).exited_with(0)
  let mouse = fp"{notes}.mouse"
  var waited = 0
  while !mouse.read_text()?.ends_with("m") and waited < 100 {
    time.sleep(50ms)
    waited += 1
  }
  # Pressed once, moved right with the button held, and released once at the end, on one row.
  let reports = [report for report in mouse.read_text()?.split("\x1b[<") if report != ""]
  let last = reports.len() - 1
  assert last > 2
  let row = reports.get(0)?.split(";").get(2)?
  let start = reports.get(0)?.split(";").get(1)?.parse_int()?
  var column = start
  for index in range(last + 1) {
    let report = reports.get(index)?.split(";")
    let next = report.get(1)?.parse_int()?
    assert report.get(0)? == (if index == 0 or index == last { "0" } else { "32" })
    assert report.get(2)? == (if index == last { row.replace("M", with: "m") } else { row })
    assert next >= column
    column = next
  }
  assert column > start + 20
  tlr.key(child, 125, true)
  tlr.key(child, 38, true)
  tlr.key(child, 38, false)
  tlr.key(child, 125, false)
  screen = tlr.wait_pixel(child, screen, 400, 279, bytes.from_ints([193, 161, 129])?)?
  time.sleep(1200ms)
  let locked = act(cli, socket, [click(right), text("locked"), press("enter")])?
  let _ = wait locked?
  let typed = notes.read_text()?.trim().lines()
  assert typed == ["héllo 😀", "right", "after", "drag"]
  run --timeout=5s @cli stop --socket $socket
  assert (wait server?).exited_with(0)
  process.kill(child.pid, "TERM")
  let _ = wait child?
  print (json.encode({driver: hash.sha256(fp"{driver}")?.hex(), compositor: hash.sha256(fp"{binary}")?.hex(), typed})?)
}
