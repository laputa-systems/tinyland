##! What the cua-driver harnesses share.

const DISPLAY = "wayland-test"

## A place in pixels of the driver's picture of the display.
export type Bounds = {x: Int, y: Int, width: Int, height: Int}
## A window as the driver's `list_windows` reports it. The driver names no
## process when two windows have the same title and application.
export type Window = {window_id: Int, app_name: Str, title: Str, pid: Int?, bounds: Bounds, z_index: Int?, is_on_screen: Bool}
type Listing = {windows: List[Window]}

## The windows that the driver behind `socket` lists.
export proc windows(cli: NonEmpty[Str], socket: Path) -> Result[List[Window], Error] {
  let response = run.capture --text --timeout=8s @cli call list_windows "{}" --socket $socket
  fail response.stderr + response.stdout unless response.status.ok
  let listing = json.decode(response.stdout)?.require(Listing)?
  Ok(listing.windows)
}

## The environment of a session that keeps its state in `dir`.
export pure environment(dir: Path) -> List[Str] {
  ["env", "-i", "PATH=/usr/bin:/bin", "SHELL=/bin/sh", "LANG=C.UTF-8", f"HOME={dir}", f"XDG_RUNTIME_DIR={dir}", "XDG_SESSION_TYPE=wayland", "XDG_CURRENT_DESKTOP=Tinyland"]
}

## Prepares `dir` and gives the command of a desktop of 800x600 that runs `program` in `session`.
export proc desktop(dir: Path, session: List[Str], binary: Str, grants: List[Str], program: List[Str]) -> Result[Command, Error] {
  let config = dir / "desktop.conf"
  let private = dir / "observe"
  private.mkdir()
  private.chmod(0o700)
  config.write("bind super+l lock\nunlock-check /bin/false\n")
  Ok(process.command_argv("env", [@session, binary, "--remote", "--width", "800", "--height", "600", "--socket", DISPLAY, "--observer-socket", f"{private}/{DISPLAY}", @grants, "--desktop", f"{config}", "--", @program]))
}

## The driver as a client of the observer socket, or of the applications' one.
export proc client(dir: Path, driver: Str, library: Str, observer: Bool) -> Result[NonEmpty[Str], Error] {
  let display = if observer { f"{dir}/observe/{DISPLAY}" } else { DISPLAY }
  [@environment(dir), f"CUA_DRIVER_RS_HOME={dir}", f"CUA_HOME={dir}", "DO_NOT_TRACK=1", "CUA_TELEMETRY=0", "CUA_DRIVER_RS_TELEMETRY_ENABLED=false", "CUA_DRIVER_RS_ENABLE_WAYLAND=1", f"LD_LIBRARY_PATH={library}", f"WAYLAND_DISPLAY={display}", driver].require(NonEmpty[Str])
}

## Starts the driver's daemon and waits until it answers on `socket`.
export proc serve(cli: NonEmpty[Str], socket: Path) -> Result[ProcessHandle, Error] {
  assert (run.text --timeout=5s @cli --version).trim() == "cua-driver 0.87.0"
  let events = fs.watch([], [socket], 5s)?
  let server = process.spawn_duplex(process.command_argv("env", [@cli, "serve", "--socket", f"{socket}"]), 50s)?
  for changed in events {
    assert changed
    break
  }
  Ok(server)
}

## Starts actions of the driver, given in JSON. They change the picture, which must be taken meanwhile.
export proc act(cli: NonEmpty[Str], socket: Path, steps: List[Str]) -> Result[ProcessHandle, Error] {
  let request = f"{{\"delay_ms\": 100, \"steps\": [{steps.join(", ")}]}}"
  Ok(process.spawn_duplex(process.command_argv("env", [@cli, "call", "run_steps", request, "--socket", f"{socket}"]), 20s)?)
}

## A button of the pointer.
export enum Button {Left, Right}

## A click at a point of the display.
export pure click(x: Int, y: Int, button: Button = .Left) -> Str {
  let name = match button {
    Left => "left"
    Right => "right"
  }
  f"{{\"tool\": \"click\", \"args\": {{\"scope\": \"desktop\", \"x\": {x}, \"y\": {y}, \"button\": \"{name}\"}}}}"
}
