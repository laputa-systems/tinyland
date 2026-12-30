##! Exercise the upstream native daemon against a disposable Tinyland desktop.
use launcher.tests.cua
use tinyland.xsh.tlr

type Size = {width: Int, height: Int}

pure png_size(data: Bytes) -> Result[Size, Error] {
  fail "not a PNG file" if !data.starts_with(bytes.from_ints([137, 80, 78, 71, 13, 10, 26, 10])?)
  Ok(Size(width: bytes.unpack_be(data.slice(16, 4), 4)?, height: bytes.unpack_be(data.slice(20, 4), 4)?))
}

let binary = args.get(0)?
let view = args.get(1)?
let driver = args.get(2)?
let font = args.get(3)?
let library = args.get(4)?
# Where the pictures are left to be looked at.
let kept = args.get(5)?
tempdir dir {
  let socket = dir / "cu.sock"
  let folder = dir / "empty"
  folder.mkdir()
  let child = tlr.start(cua.desktop(dir, cua.environment(dir), binary, [], [view, "--font", font, f"{folder}"])?, 60s)?
  let screen = tlr.ready(child)?
  let shown = tlr.wait_pixel(child, screen, 400, 350, bytes.from_ints([32, 28, 26])?)?
  let cli = cua.client(dir, driver, library, true)?
  let server = cua.serve(cli, socket)?
  # The socket of the applications offers neither the list nor the pictures.
  let outside = dir / "outside.sock"
  let uninvited = cua.serve(cua.client(dir, driver, library, false)?, outside)?
  for tool in ["list_windows", "get_desktop_state"] {
    let refused = run.capture --text --timeout=12s @cli call $tool "{}" --socket $outside
    assert !refused.status.ok
  }
  run --timeout=5s @cli stop --socket $outside
  let _ = wait uninvited?
  let opened = cua.windows(cli, socket)?
  assert opened.len() == 1
  let window = opened.get(0)?
  assert window.title == "view" and window.app_name == "view"
  let pid = window.pid.require(Int)?
  assert pid > 0 and window.window_id > 0
  assert window.is_on_screen and window.z_index == 0
  assert window.bounds == cua.Bounds(x: 10, y: 10, width: 780, height: 580)
  assert cua.windows(cli, socket)? == opened
  let whole = fp"{kept}/desktop.png"
  let desktop_request = json.encode({screenshot_out_file: f"{whole}"})?
  let _ = run.text --timeout=12s @cli call get_desktop_state $desktop_request --socket $socket
  assert png_size(whole.read_bytes()?)? == Size(width: 800, height: 600)
  let single = fp"{kept}/window.png"
  let window_request = json.encode({pid, window_id: window.window_id, include_accessibility_tree: false, screenshot_out_file: f"{single}"})?
  let _ = run.text --timeout=12s @cli call get_window_state $window_request --socket $socket
  let window_size = png_size(single.read_bytes()?)?
  assert window_size == Size(width: window.bounds.width, height: window.bounds.height)
  tlr.key(child, 125, true)
  tlr.key(child, 38, true)
  tlr.key(child, 38, false)
  tlr.key(child, 125, false)
  let _ = tlr.wait_pixel(child, shown, 400, 279, bytes.from_ints([193, 161, 129])?)?
  let locked = cua.windows(cli, socket)?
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
