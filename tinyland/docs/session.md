# Compositor session contract

This describes the default session, which runs one application, and what every
session shares. [Desktop mode](desktop.md) is opt-in and documented separately.

Run Tinyland as an unprivileged user with `--seat` and an explicit
`-- COMMAND...`. Set `LIBSEAT_BACKEND=seatd` and start the seatd daemon
before the session. Device discovery, rendering, and input belong to the
compositor. Device authority belongs to the separately privileged daemon.
Installation, supervision, restart, and login policy belong to the caller.

## Broker connection

The native client in `src/seat.rs` uses the shared `seatd-protocol` crate.
`LIBSEAT_BACKEND=seatd` is required before connecting. `SEATD_SOCK` selects
the socket, defaulting to `/run/seatd.sock`. Connection or dispatch failure
terminates the brokered session. Broker loss never falls back to direct open.

Device descriptors arrive through SCM_RIGHTS and are owned by their callers.
The session tracks device IDs and retains the broker connection. On disable,
release scanout and input descriptors. On reactivation, reopen devices and
reset keyboard modifiers before delivering input.

## Client and runtime directory

`XDG_RUNTIME_DIR` must name an existing absolute directory owned by the
current real user ID. Non-0700 permissions produce the
`TINYLAND_RUNTIME_DIR_PERMS` diagnostic. Use mode 0700 for a normal session.

The compositor starts the explicit command after creating its display socket
and opening the keyboard and output. It reports `TINYLAND_COMPOSITOR_READY`
after startup. Primary-client exit ends the session with
`TINYLAND_SESSION_END`. Restart policy remains external. With `--desktop` there is
no primary client: the session starts without a command, survives the exit of
every program and ends on its `exit` action.

## Clients

The Wayland library serves a client until its socket is empty. So that one
client cannot hold up the others, `src/server/relay.rs` keeps the client's
socket and gives the library one end of a socket pair. Each turn of the main
loop takes at most 4096 bytes from each client, with the descriptors that came
with them, and then passes on everything the library has sent. Requests differ
in cost, so the library gets those bytes 128 at a time, and after 2 ms the rest
waits for the next turn. A client with more to say is readable at once, so a
lone busy client is served without a wait. A client that the library disconnects
has one second to read what was sent to it. One that does not read is
disconnected once 1 MiB waits for it in the library, so an app may be busy for a
while under a moving pointer.
Each client takes three descriptors, and one that would lack any of them stays
in the queue of the socket.

Limits for memory and descriptors hold for a program, which is the process that
the kernel names for a connection, with all its connections together. A program
may have 32 connections, and more are closed at once. A process that the kernel
can't name, outside of this pid namespace, has each connection counted alone.
A process that connects for others shares one program's limits among them, and so
may a new process that got the number of one whose connection a child still holds.
Tinyland raises its own soft limit for descriptors to the hard limit at the
start, and gives the programs it starts the one it had.

Programs may fill a quarter of the machine's memory with pixels, but no more than
32 outputs full, and one program half of that, but no more than 8 outputs full.
At least 256 MiB and 64 MiB are always allowed, and nothing more if
`/proc/meminfo` can't be read, except that one program may always fill the output
once. A picture beyond a program's own limit ends the connection with `no_memory`.

No program loses its connection because others have the memory. A picture without
room waits: its commit is held, its surface goes on with what it shows, or stays
hidden if that is nothing, and all other requests of the program are served. A
later commit takes its place, so each surface holds back at most one buffer. The
same happens to programs that have too much once the output got smaller.

A program that fills the output no more than once waits only until its picture
fits. A larger one also has to leave as much free as it then has. Pictures that
waited longer go first, and one that doesn't fit is passed over. After ten
seconds it is not passed over any more by programs that have more than one output
full, and only has to fit. So its wait ends when programs give enough back, or
when its program takes it back or ends. The bar has room in any case, and the lock
needs none.

Standard error says `TINYLAND_WAITS_FOR_MEMORY` with the program's name when it
begins to wait and `TINYLAND_WAIT_OVER` when nothing of it waits any more, and the
[control socket](desktop.md#control-socket) lists the programs that wait.

## Presentation

`queue_present` writes an owned back buffer, requests a flip event, and arms
a two-second deadline. The main loop polls display, socket, DRM, and input
together. A matching CRTC event completes presentation. Queue errors and
wrong-CRTC events return failure without completing callbacks.

The loop also waits for the end of the programs it started and for the signals
that end the session, and otherwise it sleeps. Half a second after the last
event it takes one more turn, for what a turn leaves to the next. Then only an
event or something that is due wakes it, so whatever depends on the time has to
say when it is due (`State::wake_within`). The time after which an idle session
locks also goes on while the machine sleeps. A remote session does the same.

Submission takes the scene's dirty state and the frame callbacks of the
surfaces it shows; completion fires only that batch, so a commit that lands
while a flip is in flight stays dirty for the next frame. Suspend abandons an
in-flight frame and returns its callbacks to the scene. The device is made
nonblocking, whoever opened it, so that reading its events never holds up a turn.

Pointer hit-testing walks the committed surface tree, subsurfaces included,
in the order it is drawn, and honours each surface's input region as of its
applied commit. Scale and transform limits are listed in the
[compositor usage guide](../README.md).

Each broker transaction has one deadline, five seconds by default, and is
cancelled when the compositor shuts down; a broker that stops answering ends
the session instead of blocking it.

## Keyboard data

The keyboard engine is KBVM. `src/input.rs` selects installed XKB rules or
the embedded US keymap in `data/us.xkb` and logs the choice. Its search uses
`/usr/share/X11/xkb` and `/etc/xkb`, with `XKB_CONFIG_ROOT` and
`XKB_CONFIG_EXTRA_PATH` overrides. `TINYLAND_XKB_ROOT` selects an explicit
rules directory; a nonexistent explicit directory is an error. If the installed
rules can't be used, or fewer than 26 keys of their keymap type a letter or a
digit, `TINYLAND_KEYMAP_FAILED` says so and the embedded map is used, so that a
wrong file in `/etc/xkb` does not end the session or make it impossible to unlock.

Regenerate the embedded map with `harness/regenerate-keymap.sh`, using
xkeyboard-config 2.43-r0. The installed binary must run without a source
checkout. It requires no libseat or libxkbcommon runtime library.

## Input and device ownership

Tinyland uses keyboards, pointers and nodes with only a part of a keyboard. The
keys for volume, brightness and playing are often on a node of their own, beside
that of the letters, and so are those of a separate keypad. It leaves alone
joysticks and gamepads, and a node whose only keys turn the machine off or put it
to sleep, such as the power button's.

Grabbed keyboards hide Ctrl+Alt+Fn from the console, so the compositor forwards
it to the broker. Delivered keys and buttons are owned per input device:
losing a device releases what it held, and suspend releases everything and
resets the lock state, so clients never keep a stuck key or pointer grab.
The kernel leaves the lights of a grabbed keyboard alone, so Tinyland turns the
ones for Caps Lock and Num Lock on and off, on every keyboard. It puts them back
as it found them when it ends and when Ctrl+Alt+Fn switches away. If no switch
follows, as on the terminal that the session is already on, they come back within
a second. A switch that
something else asks for, such as `chvt`, revokes the devices first, so the lights
then stay as they were in the session.
Revoked evdev descriptors must be reopened; removal must also close the
broker's cached device ID. A disable that arrives while recovering from
ENODEV suspends the seat instead of treating the device as unplugged.

A device plugged in during a session is used too. An inotify watch on
`/dev/input` says when nodes are added or change; 50 ms later the folder is
listed once, however many notices came, and the new nodes are opened one per
turn of the loop. A node that can't be opened, for example because its
permissions are not set yet, is tried again after the next change in the
folder. While the seat is disabled nothing is opened: the resume lists the
folder anyway. A start or a resume leaves out a device that can't be opened
too. A start needs a keyboard, but a session goes on without any input device
and takes the next one that comes. The kernel removes `/dev/input` with its last
node, so its parent is watched until it is back. A node that was removed and made again under the same name is
another device, and the old one is closed first, because the broker hands out
the device it still has open under a path. The keymap and the modifiers belong
to the session and not to a device. The first pointer is announced to the
clients as a new seat capability, and is not withdrawn when it is unplugged.

The session also outlives its display. The kernel's device messages say when a
display was plugged in, unplugged or got another mode, and the connectors are
then read anew. The one to use is connected and has a mode, and is used in its
first mode. Of several it is the one that the session was shown on first, or the
first in the kernel's order if it was shown on none of them. If that is another one than before, or a frame fails, the display
is closed and opened again. A session whose display never showed a frame ends
with the error instead. Without a display nothing is drawn, frame callbacks
wait, inputs still reach the focused window, and Tinyland tries again every two
seconds or when the kernel says that something changed. `TINYLAND_DISPLAY_MISSING`
and `TINYLAND_DISPLAY_BACK` say so on standard error. The size that `--width` and
`--height` ask for counts only at the start.

A display of another size changes the size of the output. Clients hear it from
`wl_output`, windows and the bar are configured anew, floating windows are moved
into the output as far as they fit, and popups and drags end.

A signal such as SIGTERM ends a session that nobody can type into, and so does
the `exit` action over the [control socket](desktop.md#control-socket).

Suspend and resume write best-effort markers named `laputa-seat-disabled`
and `laputa-seat-enabled` inside the runtime directory for guest observers.
Marker failure does not fail the session.

Diagnostics are lines on standard error, one for each frame shown among them.
A line that can't be written at once, because the disk is full, the reader is
gone or stuck, or the terminal is stopped, is dropped or cut, and so is the
part of a line over 4095 bytes. A terminal or a pipe is opened a second time
through `/proc/self/fd` for this, so that the programs that share it are not
affected. Where that is refused, for example because it belongs to another
user, a terminal that nobody reads can still hold up the session.

## Remote session

`tinyland --remote --width W --height H --socket NAME -- COMMAND...` runs a
software output without opening a seat, DRM, or input device. Width and height
must each be between 1 and 4096. The caller connects stdin and stdout to the
trusted host transport; diagnostics use stderr. Remote mode cannot be combined
with seat or DRM options. Input source identifiers own held keys and buttons;
resetting a source releases its ownership. Pointer coordinates are output
pixels and wheel values are signed whole steps, bounded to 120 per message.
Transport closure, malformed input, an unexpected acknowledgment, or a stalled
viewer terminates the session. A viewer is stalled when it takes or sends
nothing for five seconds in the middle of a message, or does not acknowledge a
frame for that long, not when it is slow. The child is terminated and reaped on shutdown. With `--desktop FILE` the command is optional.

XSH consumers can import `tinyland.xsh.tlr` from this checkout by including its
root in `XSH_MODULE_PATH`. The module starts a duplex child, reconstructs and
acknowledges frames, and sends key, click and wheel input. The caller owns the session
deadline, desktop configuration and child lifecycle.

A host that never uses its own display and input devices can build with
`--no-default-features`. That leaves out the `physical` feature, which is the
seat client, DRM output, evdev input and their crates. Such a build refuses the seat and
DRM options, and exits 2 without `--remote`. Its remote sessions are the same.

The `tinyland-remote` workspace crate defines the wire codec. Each message has
`TLR1`, a one-byte type, and a little-endian u32 body length. Bodies use
little-endian integers. Types 1 through 4 are Ready (u32 width, u32 height),
Frame (u64 serial, pixels), Damage (u64 serial, u32 count, then count
rectangles of u32 x, y, width, height, then each rectangle's pixel rows in
order), TiledDamage, and Cursor (type 5: u32 hotspot x, hotspot y, width, height, followed by premultiplied BGRA pixel rows). Cursor edges are at most 256 pixels; a zero width and height with zero hotspot and no pixels hides it. The host draws the cursor locally and it is absent from remote frame pixels. Cursor messages need no acknowledgment. A cursor that changes while earlier output is still being written is sent once that is done, and only in its latest state. Types 16 through 22 are Presented (u64 serial),
Key (u32 source, u16 evdev code, u8 pressed), Pointer (u32 source, u32 x,
u32 y), Button (u32 source, u8 button, u8 pressed), Wheel (u32 source, i32
horizontal, i32 vertical), ResetInput (u32 source), and Clipboard (u32 source,
UTF-8 bytes). Button values 1 through 5 mean left, right, middle, back, forward.
Boolean values are 0 or 1. Clipboard is UTF-8 bounded to 1 MiB and replaces the
current selection with a host-owned text offer. The latest clipboard survives
a viewer input reset until superseded or the session ends. Replacement cancels
old host offers and transfers. At most 16 nonblocking transfers run at once;
each expires after five seconds and receiver closure cancels it. Host transfers
accept writable pipe descriptors and set the transferred write description to
nonblocking. A client retaining a duplicate of that write description observes
the changed flag; the read endpoint keeps its own flags. Other descriptors cancel
the transfer. This path requires no proc filesystem.

Output writes are bounded to 64 KiB: transports such as Hydrogen vsock allocate
a packet buffer for each write and cannot accept a whole framebuffer at once.
Short writes and backpressure preserve the remaining encoded bytes.

Frames contain exactly width times height times four bytes in XRGB8888
little-endian order, B,G,R,X with a width times four stride. Damage replaces
only its rectangles of the previous output, in the same pixel order with each
rectangle's width times four stride. Rectangles are nonempty, lie inside the
output, and number at most 64, and their areas add up to no more than the
output's. Readers refuse any other message before holding its pixels, so none
takes more memory than two frames. A Damage message with no rectangles changes
no pixels but still completes a presentation.

TiledDamage carries the same rectangles more compactly. After the rectangle
table, each rectangle is cut into 64 by 64 tiles from its own origin, the last
row and column clipped to the rectangle. Its tiles follow in row order, each a
kind byte: 0 for a tile sent raw, or 1 followed by the one B,G,R,X pixel that
every pixel of the tile equals. Then come the rectangle's raw pixels in row
order, leaving out the pixels inside solid tiles. The body length must account
for every byte. Readers return a TiledDamage message as Damage. The compositor
sends TiledDamage for every frame; its first frame covers the whole output. The host sends
Presented only after publishing the validated framebuffer, independent of
viewer presence.

The compositor keeps the presented output and the scene it showed. Commits
retain each surface's Damage and DamageBuffer requests; a commit replaces only
the damaged rows of the surface's retained pixels. A new buffer with no posted
damage, a changed size or format, or a buffer scale or transform the renderer
ignores counts as damage to the whole surface. At presentation, a surface that
kept its place contributes its accumulated damage; a surface that moved,
appeared, disappeared or changed size contributes its old and new extents; a
changed drawing order redraws the whole output. Desktop borders, backdrops and
the built-in pointer are parts of the scene like surfaces, and a clipped window
contributes only the part inside its tile. Each damaged output rectangle
is cleared and recomposed from every surface that intersects it, so alpha
blending stays exact. More than 16 rectangles are sent as their bounding box.

At most one frame is in flight. The remote output behaves like a 60 Hz
display that the host samples at up to 30 Hz. A dirty scene is presented at
most once every 1/60 s: its damage is composed into the retained output and
added to the unsent damage. When no frame was sent in the last 1/30 s, the
unsent damage is sent and the presented callbacks complete on its
acknowledgment. Otherwise they complete at once, and the unsent damage is sent
when the interval ends, without callbacks. The first change after a quiet
interval is therefore sent immediately, and continuous animation reaches the
host at 30 frames a second while clients keep 60. Presentations that change no
pixels send nothing. Commits made while a frame is in flight remain dirty until
the next presentation.
`read_compositor` and `write_compositor` take `Option<Size>`: pass the
negotiated size for frames and `None` for Ready. Clean EOF is returned as
`None` only at a message boundary.
For nonblocking receivers, `host_message_size` validates a complete nine-byte
host header and returns the total encoded length before buffering the body.
