##! Drive the menu of a terminal in a disposable Tinyland desktop through the upstream daemon's pointer.
use launcher.tests.cua
use tinyland.xsh.tlr

let binary = args.get(0)?
let driver = args.get(1)?
let terminal = args.get(2)?
let library = args.get(3)?

let black = bytes.from_ints([0, 0, 0])?
let grey = bytes.from_ints([204, 204, 204])?

tempdir dir {
  let socket = dir / "cu.sock"
  let child = tlr.start(cua.desktop(dir, cua.environment(dir), binary, ["--observer-input"], [terminal])?, 60s)?
  var screen = tlr.ready(child)?
  let cli = cua.client(dir, driver, library, true)?
  let server = cua.serve(cli, socket)?
  loop {
    screen = tlr.next_frame(child, screen)?
    break when cua.windows(cli, socket)?.len() == 1
  }
  let place = cua.windows(cli, socket)?.get(0)?.bounds
  let x = place.x + place.width / 2
  let y = place.y + place.height / 2
  # The menu lies below and right of the pointer, and stays although the device that opened it is gone.
  let opened = cua.act(cli, socket, [cua.click(x, y, button: "right")])?
  screen = tlr.wait_pixel(child, screen, x + 150, y + 40, grey)?
  assert (wait opened?).exited_with(0)
  # A click beside the menu only closes it.
  let closed = cua.act(cli, socket, [cua.click(x - 100, y - 100)])?
  screen = tlr.wait_pixel(child, screen, x + 150, y + 40, black)?
  assert (wait closed?).exited_with(0)
  assert cua.windows(cli, socket)?.len() == 1
  # The first entry opens another terminal.
  let chosen = cua.act(cli, socket, [cua.click(x, y, button: "right"), cua.click(x + 50, y)])?
  var count = 1
  while count < 2 {
    screen = tlr.next_frame(child, screen)?
    count = cua.windows(cli, socket)?.len()
  }
  assert (wait chosen?).exited_with(0)
  run --timeout=5s @cli stop --socket $socket
  assert (wait server?).exited_with(0)
  process.kill(child.pid, "TERM")
  let _ = wait child?
  print (json.encode({driver: hash.sha256(fp"{driver}")?.hex(), compositor: hash.sha256(fp"{binary}")?.hex(), count})?)
}
