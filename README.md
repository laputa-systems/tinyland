# Tinyland

Tinyland is a Rust Wayland compositor with DRM scanout, software composition,
keyboard and pointer input, stacked maximized toplevels, and positioned popups.
The privileged seatd daemon runs as a separate process and brokers device file
descriptors to the unprivileged compositor through the shared seatd protocol.
`tinyland-launcher` and `tinyland-bar` are clients for a desktop session: a
[launcher](tinyland/docs/desktop.md#launcher) and a [status bar](tinyland/docs/desktop.md#bar).
The same package builds [view and see](tinyland/docs/desktop.md#files-and-images)
for browsing files, picking paths and looking at images.

See [running the compositor](tinyland/README.md) and
[running the daemon](seatd/README.md). Build and verification commands are in
[AGENTS.md](AGENTS.md), with separate component and device checks.

Downstream projects consume pinned commits from this repository. Submit shared
fixes, adjustments, and features here before updating downstream pins.

The [roadmap](docs/roadmap.md) tracks incremental damage and double-buffered scanout qualification for downstream bctl.

The daemon retains its [MIT license](seatd/LICENSE). Original compositor
code, the launcher and the status bar included, is licensed under [Apache-2.0](tinyland/LICENSE); other components and
third-party material retain their existing terms. See [licensing scope](LICENSING.md). Open defects are tracked in [work/tickets](work/tickets).
