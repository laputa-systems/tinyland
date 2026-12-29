##! Exercise the upstream native daemon against a disposable Tinyland desktop.
use tinyland.xsh.tlr

type Window = {window_id: Int, app_name: Str, title: Str, pid: Int}
type Listing = {windows: List[Window]}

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
tempdir dir {
  let socket = f"{dir}/cu.sock"
  let config = dir / "desktop.conf"
  let folder = dir / "empty"
  folder.mkdir()
  config.write("bind super+l lock\nunlock-check /bin/false\n")
  let clean = ["env", "-i", "PATH=/usr/bin:/bin", f"HOME={dir}", f"XDG_RUNTIME_DIR={dir}", "XDG_SESSION_TYPE=wayland", "WAYLAND_DISPLAY=wayland-test", "XDG_CURRENT_DESKTOP=Tinyland"]
  let command = process.command_argv("env", [@clean, binary, "--remote", "--width", "800", "--height", "600", "--socket", "wayland-test", "--desktop", f"{config}", "--", view, "--font", font, f"{folder}"])
  let child = tlr.start(command, 60s)?
  let screen = tlr.ready(child)?
  let shown = tlr.wait_pixel(child, screen, 400, 350, bytes.from_ints([32, 28, 26])?)?
  let cli = [@clean, f"CUA_DRIVER_RS_HOME={dir}", f"CUA_HOME={dir}", "DO_NOT_TRACK=1", "CUA_TELEMETRY=0", "CUA_DRIVER_RS_TELEMETRY_ENABLED=false", "CUA_DRIVER_RS_ENABLE_WAYLAND=1", f"LD_LIBRARY_PATH={library}", driver].require(NonEmpty[Str])?
  assert (run.text --timeout=5s @cli --version).trim() == "cua-driver 0.87.0"
  let events = fs.watch([], [fp"{socket}"], 5s)?
  let server = process.spawn_duplex(process.command_argv("env", [@cli, "serve", "--socket", socket]), 30s)?
  for changed in events {
    assert changed
    break
  }
  let opened = windows(cli, socket)?
  assert opened.len() == 1
  let window = opened.get(0)?
  assert window.title == "view" and window.app_name == "view"
  assert window.pid > 0 and window.window_id > 0
  assert windows(cli, socket)? == opened
  let metadata = run.capture --text --timeout=8s @cli call get_desktop_state "{\"metadata_only\":\"display\"}" --socket $socket
  let capture = run.capture --text --timeout=8s @cli call get_desktop_state "{}" --socket $socket
  tlr.key(child, 125, true)
  tlr.key(child, 38, true)
  tlr.key(child, 38, false)
  tlr.key(child, 125, false)
  let _ = tlr.wait_pixel(child, shown, 400, 279, bytes.from_ints([193, 161, 129])?)?
  let locked = windows(cli, socket)?
  assert locked.is_empty()
  run --timeout=5s @cli stop --socket $socket
  let status = wait server?
  assert status.exited_with(0)
  process.kill(child.pid, "TERM")
  let _ = wait child?
  print (json.encode({driver: hash.sha256(fp"{driver}")?.hex(), compositor: hash.sha256(fp"{binary}")?.hex(), window, locked, display_query_ok: metadata.status.ok, capture_query_ok: capture.status.ok})?)
}
