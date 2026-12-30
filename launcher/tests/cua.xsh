##! What the cua-driver harnesses share.

## A place in pixels of the driver's picture of the display.
export type Bounds = {x: Int, y: Int, width: Int, height: Int}
## A window as the driver's `list_windows` reports it. The driver names no
## process when two windows have the same title and application.
export type Window = {window_id: Int, app_name: Str, title: Str, pid: Int?, bounds: Bounds, z_index: Int?, is_on_screen: Bool}
type Listing = {windows: List[Window]}

## The windows that the driver behind `socket` lists.
export proc windows(cli: NonEmpty[Str], socket: Str) -> Result[List[Window], Error] {
  let response = run.capture --text --timeout=8s @cli call list_windows "{}" --socket $socket
  fail response.stderr + response.stdout unless response.status.ok
  let listing = json.decode(response.stdout)?.require(Listing)?
  Ok(listing.windows)
}
