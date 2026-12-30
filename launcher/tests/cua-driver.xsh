##! Exercise the upstream native daemon against a disposable Tinyland desktop.
use tinyland.xsh.tlr

type Window = {window_id: Int, app_name: Str, title: Str, pid: Int}
type Listing = {windows: List[Window]}
type Size = {width: Int, height: Int}

pure png_size(data: Bytes) -> Result[Size, Error] {
  fail "not a PNG file" if !data.starts_with(bytes.from_ints([137, 80, 78, 71, 13, 10, 26, 10])?)
  Ok(Size(width: bytes.unpack_be(data.slice(16, 4), 4)?, height: bytes.unpack_be(data.slice(20, 4), 4)?))
}

proc windows(cli: NonEmpty[Str], socket: Str) -> Result[List[Window]] {
  let response = run.capture --text --timeout=8s @cli call list_windows "{}" --socket $socket
  fail response.stderr + response.stdout unless response.status.ok
  let listing = json.decode(response.stdout)?.require(Listing)?
  Ok(listing.windows)
}

let binary = args.get(0)?
let view = args.get(1)?
let driver = args.get(2)?
let font = args.get(3)?
let library = args.get(4)?
# Where the pictures are left to be looked at.
let kept = args.get(5)?
tempdir dir {
  let socket = f"{dir}/cu.sock"
  let config = dir / "desktop.conf"
  let folder = dir / "empty"
  folder.mkdir()
  let private = dir / "observe"
  private.mkdir()
  private.chmod(0o700)
  config.write("bind super+l lock\nunlock-check /bin/false\n")
  let clean = ["env", "-i", "PATH=/usr/bin:/bin", f"HOME={dir}", f"XDG_RUNTIME_DIR={dir}", "XDG_SESSION_TYPE=wayland", "XDG_CURRENT_DESKTOP=Tinyland"]
  let command = process.command_argv("env", [@clean, binary, "--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--observer-socket", f"{private}/wayland-test", "--desktop", f"{config}", "--", view, "--font", font, f"{folder}"])
  let child = tlr.start(command, 60s)?
  let screen = tlr.ready(child)?
  let shown = tlr.wait_pixel(child, screen, 400, 350, bytes.from_ints([32, 28, 26])?)?
  let settings = [@clean, f"CUA_DRIVER_RS_HOME={dir}", f"CUA_HOME={dir}", "DO_NOT_TRACK=1", "CUA_TELEMETRY=0", "CUA_DRIVER_RS_TELEMETRY_ENABLED=false", "CUA_DRIVER_RS_ENABLE_WAYLAND=1", f"LD_LIBRARY_PATH={library}"]
  let cli = [@settings, f"WAYLAND_DISPLAY={private}/wayland-test", driver].require(NonEmpty[Str])?
  assert (run.text --timeout=5s @cli --version).trim() == "cua-driver 0.87.0"
  let events = fs.watch([], [fp"{socket}"], 5s)?
  let server = process.spawn_duplex(process.command_argv("env", [@cli, "serve", "--socket", socket]), 30s)?
  for changed in events {
    assert changed
    break
  }
  # The socket of the applications offers neither the list nor the pictures.
  let outside = dir / "outside.sock"
  let begun = fs.watch([], [outside], 5s)?
  let uninvited = process.spawn_duplex(process.command_argv("env", [@settings, "WAYLAND_DISPLAY=wayland-test", driver, "serve", "--socket", f"{outside}"]), 30s)?
  for changed in begun {
    assert changed
    break
  }
  for tool in ["list_windows", "get_desktop_state"] {
    let refused = run.capture --text --timeout=12s @cli call $tool "{}" --socket $outside
    assert !refused.status.ok
  }
  run --timeout=5s @cli stop --socket $outside
  let _ = wait uninvited?
  let opened = windows(cli, socket)?
  assert opened.len() == 1
  let window = opened.get(0)?
  assert window.title == "view" and window.app_name == "view"
  assert window.pid > 0 and window.window_id > 0
  assert windows(cli, socket)? == opened
  let whole = fp"{kept}/desktop.png"
  let desktop_request = json.encode({screenshot_out_file: f"{whole}"})?
  let _ = run.text --timeout=12s @cli call get_desktop_state $desktop_request --socket $socket
  assert png_size(whole.read_bytes()?)? == Size(width: 800, height: 600)
  let single = fp"{kept}/window.png"
  let window_request = json.encode({pid: window.pid, window_id: window.window_id, include_accessibility_tree: false, screenshot_out_file: f"{single}"})?
  let _ = run.text --timeout=12s @cli call get_window_state $window_request --socket $socket
  let window_size = png_size(single.read_bytes()?)?
  assert window_size == Size(width: 780, height: 580)
  tlr.key(child, 125, true)
  tlr.key(child, 38, true)
  tlr.key(child, 38, false)
  tlr.key(child, 125, false)
  let _ = tlr.wait_pixel(child, shown, 400, 279, bytes.from_ints([193, 161, 129])?)?
  let locked = windows(cli, socket)?
  assert locked.is_empty()
  let hidden = run.capture --text --timeout=12s @cli call get_desktop_state "{}" --socket $socket
  assert !hidden.status.ok
  run --timeout=5s @cli stop --socket $socket
  let status = wait server?
  assert status.exited_with(0)
  process.kill(child.pid, "TERM")
  let _ = wait child?
  print (json.encode({driver: hash.sha256(fp"{driver}")?.hex(), compositor: hash.sha256(fp"{binary}")?.hex(), window, window_size, locked, refused: hidden.stderr + hidden.stdout})?)
}
