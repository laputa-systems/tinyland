# Desktop mode

`tinyland --desktop FILE` manages many windows instead of showing one
application. Without the option Tinyland stays the
[single-application session](session.md) it always was. The option works on
devices (`--seat --desktop FILE`) and with `--remote`.

The option can be repeated, such as for the defaults of a system and then the
changes of its user. A setting or binding in a later file replaces the one from
an earlier file. Use `unbind ctrl+enter` in a later file to pass that chord
through to applications. A bar cannot be removed. Within one file, setting
or binding something twice is a mistake.

If the first file cannot be read or has a mistake, Tinyland ends with exit code 2
and a message naming the file and line, before any device is opened. A later
file is one that a person changes, perhaps where this session is the only way to
correct it, so it never keeps the session from starting:

- A wrong line is skipped, and every other line counts. What an earlier file set
  or bound stays.
- Each skipped line goes to standard error with its file and number. The first
  one also shows in the [bar](#notifications) for 20 seconds, with the number of
  others, and the [state](#control-socket) has them as `config_errors`.
- If a skipped line looks as if it was about [locking](#lock), such as
  `lock-atstart yes`, or if the file cannot be read, the session starts locked.
  That needs an `unlock-check` that can work. Without one the session starts
  unlocked, since nobody could open it, and says so on standard error.
- An `unlock-check` is a mistake there if its program cannot be run, or if one of
  its arguments is an absolute path that does not exist. The earlier one stays.
  Nothing else can be seen without a password: not a path that is relative or
  only part of an argument, as in `--file=/path`, not a file that exists but is
  the wrong one, and not a program such as `doas` that refuses to start the
  check. Before relying on a changed line, lock and unlock the session once while
  there is another way in.
- A later file that does not exist changes nothing.

The session outlives its programs. A command after `--` is only the first
program; closing every window leaves an empty desktop. It also stays open when
the last keyboard or the display is unplugged, and takes the next one that is
plugged in. On a display of another size, windows and the bar are arranged anew.
With several displays the session is shown on one of them. It stays there when
another one is plugged in, moves to another one when its own is unplugged or
turned off, and comes back with it. The other displays are turned off.
The session ends on the `exit` action or a signal, and Tinyland then stops the
programs it started:
it asks them to terminate and kills those still running after a second.
Programs that detach from their starter are not tracked.

Without a keyboard, a session can be ended from another login, by the signals
SIGTERM, SIGINT, SIGHUP or SIGQUIT to Tinyland, such as with
`pkill -TERM -x tinyland`, or by its user through the
[control socket](#control-socket) with `{"request":"run","action":["exit"]}`.

## Windows

The [example configuration](../data/desktop.conf) uses five tags. Super+1
through Super+5 select a tag. Super+0 shows all five together. Super+Tab
switches back to the previous view. Super+Left and Super+Right wrap around,
counting from the first tag when all are selected. Add Shift to a number or
arrow to assign the focused window and its dialogs without changing the view.
Super+Shift+0 puts them on every tag. A window opened in the combined view
also belongs to every tag. Each window appears once in the combined view.

The tags share a layout, master area, window order and focus history. Each
view focuses its most recently focused window. Super+J cycles focus.
Super+E toggles between the last two layouts, initially tile and floating.
Super+M toggles fullscreen and Super+F toggles floating for one window.
Super+I and Super+D add or remove a master, down to zero for a single stack.
Super+H and Super+L adjust the master width by five percentage points.

Without `tags`, each of nine workspaces has its own layout and master area. In the
`tile` layout the first windows are masters on the left and the rest share the
column on the right; a new window becomes the first master. `monocle` gives
every tile the whole output, or what a [bar](#bar) leaves of it, focused window on top. `floating` lets every
window choose its size. When tiles would become unusably small, the workspace
shows them as `monocle` does.

Dialogs (windows with a parent) and windows of a fixed size always float.
A dialog opens in the middle of its parent, or as near to that as it is whole
on the output.
Dialogs stay above their parent and move between workspaces with it. A
fullscreen window covers its workspace, the bar included, while it or one of its dialogs has the
focus.

Floating windows are always above tiles. A tile that starts to float stays where
it is with its size, unless it takes nine tenths or more of the output's width
and height without the bar. It would hide every other tile, so it gets three
quarters of both, in the middle or around the pointer that drags it. The same
happens to a floating window on a new display that it would cover. A tile that
floated before returns to where it was. A window whose minimum size is too large
for this, or that you enlarge or maximize while it floats, does hide the tiles,
new ones too; tile it again to see them.

Tiled clients are told their size and the tiled states of xdg-shell version 2;
clients of version 1 are told they are maximized. A client's minimum and
maximum size shape what it is asked for, and whatever it draws beyond its tile
is cut off. A window that asks to be minimized stays where it is. When tiles change size, the previous picture stays for up to
100 ms until every resized client has answered, so that no half-resized frame
is shown. A client that misses that deadline does not delay later changes
until it answers again.

Clicking a window focuses it. With `focus-follows-pointer yes`, moving
the pointer over a window also focuses it. With the pointer modifier held,
middle-click toggles floating and scrolling up or down steps through focus
backward or forward. With `pointer-modifier` held, the left button drags
a window and the right button resizes it from the corner nearest the pointer; a
tile floats first, and keeps its size when it is resized. Clients can start the same drags from their own title bar
or edges while their window floats. The button of a drag reaches no client.

Clients that ask through xdg-decoration are told to leave out their title bar,
and nothing takes its place, so such a window has no close button and no strip
to drag. In the [example settings](../data/desktop.conf) Super+K closes
the focused window, and holding Super with the left button moves one. The bar
names the focused window. A client that asks to draw its own title bar may do so,
and one that never asks decides for itself.

Where no client sets a pointer image, Tinyland
draws an arrow.

## Launcher

A window whose app ID is the one `launcher` names floats in the middle of the
output and is asked to close as soon as another window has the focus, another
workspace is shown or the session locks. One that opens while the session is
locked is asked to close at once.

`tinyland-launcher`, in [launcher/](../../launcher/), is such a program. A binding
starts it with the font to draw with and the directory to read:

```
launcher tinyland-launcher
bind shift+enter spawn tinyland-launcher --font /usr/share/fonts/dejavu/DejaVuSans.ttf --entries /usr/share/applications -- foot
```

Typing filters the names, and Up, Down, Page Up, Page Down, Home, End, the mouse
and its wheel choose. Enter or a click starts, and Escape closes. Tinyland starts the program, as a `spawn` binding would, so it
ends with the session. If that fails, the window says so and the reason goes to
standard error.

- **It reads the `.desktop` files of that one directory** each time it starts,
  without subdirectories. It uses `Name`, `Exec`, `Terminal`, `NoDisplay` and
  `Hidden` of the `[Desktop Entry]` group and ignores the rest, translated
  names and icons included.
- **`Exec` is split without a shell.** Its field codes, such as `%U`, are left out.
- **An entry with `Terminal=true` starts with the words after `--` in front.**
- **What it cannot use is skipped** with a line on standard error: a file over 64 KiB
  or not in UTF-8, a syntax error, a control character, a name over 256 bytes,
  an `Exec` over 4096 bytes or 64 words, and all after the first 1024 files.
- **Text is drawn one character after another, from left to right.** There is no
  shaping, so Arabic letters do not join and Indic scripts are not composed, and
  no right-to-left order. A character the font lacks is drawn as a box.

## Files and images

Build the clients together with `cargo build --locked -p tinyland-launcher --bins`.
Run `view ~/Downloads` or `see ~/Pictures/photo.jpg` in a desktop session.
Both use `--font FILE` if supplied. Otherwise they look for DejaVuSans.ttf in
`/usr/share/fonts/TTF`, then `/usr/share/fonts/dejavu`. Use `--` before a name beginning with a dash.
Neither client starts at login.

In **view**, use the arrows, Page Up/Down, Home/End and the wheel to move.
Enter or double-click opens a folder, an image in **see**, or local media
in **Player**. Backspace goes up. Press g to change between grid and list,
t to open the current folder in a new tab, Tab to switch, w to close a
spare tab and r to refresh. Press m to browse existing mounts in
`/run/media`. Set `TINYLAND_MEDIA_ROOT=/media` for mounts under `/media`. Laputa's `drives` owns mounting, automount policy and ejection.
The active folder updates on directory and mount changes. Use r to refresh
manually if the kernel cannot supply a watch. Backspace leaves a removed folder.

In browse mode, select a regular file and press **n** to type a new name,
then Enter to rename. Press **c** to copy or **x** to cut, navigate to
another folder (including another tab) and press **v**. Escape cancels the
pending action. A cut leaves the original in place until paste succeeds.
No action replaces an existing name.

Copying creates a private file with the original bytes and needs access to
`/proc/self/fd`. The file gets its name only when it is complete, so an
interrupted copy never leaves partial contents under that name. FAT and exFAT
cannot hold a file without a name, so there the copy is called
`.view-partial-N` until it is complete. It is removed if the copy fails or is
cancelled. It stays if the device is unplugged or the power fails; delete it by hand.

A move to another filesystem copies the file, waits until the device confirms
it, and only then removes the original. It keeps the modification time and,
where the destination has them, the permissions; owner and extended attributes are not kept. If the
original cannot be removed, both files stay and the footer says so. An original
that could not be removed may be called `.view-moved-INODE`.
Press **u** to undo the last successful action in this session. Undo
restores a moved file to its original path, or moves a copy aside in its
destination as `.view-undo-INODE` so it remains recoverable. Changed files
and replaced folders require a fresh selection. Pickers cannot edit files.

Press Space for an inline image. Left and Right visit adjacent images, r
rotates, + and - zoom, h/j/k/l pan, 0 resets and Escape returns to the
folder. **see** uses the same controls and accepts either a single image
or a directory. It exits on Escape. Both read still PNG, JPEG, WebP and
AVIF through img's display API. It handles EXIF orientation, color conversion
to sRGB and thumbnail resizing. The input limit is 128 MiB, with at most
16,384 pixels on either axis and 16,777,216 pixels overall. One worker
decodes one item at a time.
The grid selects only visible entries and retains at most 128 thumbnails
of at most 144 × 88 RGBA pixels each. Refreshing or leaving a folder
invalidates outstanding work. There is no persistent thumbnail store.

**Choosing a path** uses the same browser in a separate process.
Integrations should put `--chooser-v1` before the picker mode, for example
`view --chooser-v1 --pick -- /home/user`. An unsupported version or
missing mode is an argument error. Interactive callers may omit the version.

| Command | Confirm |
| --- | --- |
| `view --pick DIR` | Enter on a regular file |
| `view --multiple DIR` | Space marks files in one directory, Enter confirms the set or the single current file |
| `view --directory DIR` | Space selects the current directory |
| `view --save DIR` | Enter folders with the name empty, then type a new filename and press Enter |

Success returns absolute path bytes on stdout, each terminated by NUL.
Cancellation returns success with empty stdout. Discard the entire reply
on nonzero exit or a partial record. The picker never opens an output for
writing. A path is a choice, not an open file handle. Callers must recheck
it when opening and use exclusive creation for new files. The Tinyland
launch socket requires UTF-8 arguments. The picker also handles non-UTF-8
names. External opens use the session's existing spawn action with a
sibling `see` or `/usr/bin/player` and a separate literal path argument.

**Optional movie previews.** Set `TINYLAND_PLAYER_PREVIEWS=/usr/bin/player`
only with a Play build that provides both `thumbnail` and `preview`.
Browse mode requests a bounded P6 thumbnail for visible movie files.
Space shows a silent preview up to 15 seconds, 225 frames and 512 × 512
pixels per frame. Escape returns to the grid. Enter from the grid still
opens standalone Player. Pickers and see never start a preview process.

To test an installed Player against the Wayland session, set
`TINYLAND_TEST_PLAYER` to its absolute executable path and
`TINYLAND_TEST_MOVIE` to Play's `crates/player-media/tests/fixtures/picture-mpeg4.mp4`.
Use a Linux environment with Player's runtime libraries, the pinned test
font and XKB data. Build the compositor with `cargo build --locked -p tinyland`
and run `cargo test --locked -p tinyland-launcher --features test-player --test session -- --ignored --exact installed_player_draws_a_thumbnail_and_a_silent_movie_preview`.
The test checks the rendered color bars in the grid and preview, then
returns to the grid and exits.

## Bar

`bar APP-ID EDGE HEIGHT PROGRAM [ARGUMENT...]` keeps a strip along the `top` or
`bottom` of the output for one window: the first one whose app ID is `APP-ID`.
Tinyland starts the program with the session, before the command after `--`.
Tiles, maximized windows and new floating windows keep out of the strip. The
bar never has the focus, is not in the [state](#control-socket) and no
[action](#actions) applies to it. It lies below the windows, so a floating
window that is moved there covers it. A fullscreen window and the
[lock](#lock) hide it. A second window with the app ID is asked to close.

When the program ends, its strip goes back to the windows. Tinyland does not
start it again; one started by hand gets the strip back.

`tinyland-bar`, in [launcher/](../../launcher/), is such a program:

```
bar tinyland-bar top 28 tinyland-bar --font /usr/share/fonts/dejavu/DejaVuSans.ttf --volume /dev/snd/controlC0
```

From the left it shows the workspaces that have windows, with the visible one
marked, and the title of the focused window. On the right are:

- **The volume**, or `Muted`: the `Master` control of the card whose control
  device `--volume` names. Without the option or such a control there is none.
- **The network:** `Wired`, `Wi-Fi` or another interface's name, for the best
  default route whose link carries a signal, otherwise `Offline`. It says
  nothing about whether the internet can be reached.
- **The charge of the batteries**, if the machine has any.
- **The local time**, in the zone of the file or link `/etc/localtime`. If that
  is missing or is no time zone file, it is the time in UTC, and says so. The
  file is read with each new minute, so another zone shows within one. `TZ` is
  not looked at.

The kernel and the control socket report changes, so between them the bar wakes
up once a minute, for the time and the battery. While it is hidden it draws
nothing. Control characters in a title are drawn as spaces, and a title too long
for its place is cut off. The limits of [text in the launcher](#launcher) apply.

## Notifications

A program can say something in the bar with the `notify` request on the
[control socket](#control-socket). The text is shown for five seconds, and
Tinyland then forgets it. There is no list of past ones, no action and no
markup. Tinyland itself notifies when a [screenshot](#screenshots) is saved or
could not be, and once for 20 seconds when something in the
[configuration](#desktop-mode) was skipped.

A text has 1 to 256 bytes and no control characters. The request fails if the
session is locked, if no bar is on the output, because none runs or a fullscreen
window hides it, or if the last notification is less than a second old. A later
one replaces the one that is shown. Hiding the bar or locking ends it.

The text is in the [state](#control-socket) as `notification`, and drawing it is
up to the bar; `tinyland-bar` shows it in place of the window title, on a colour
that no title has. Any program of the user can notify, so a text proves nothing
about who sent it.

## Clipboard

Copy and paste use Wayland data devices. The example leaves Ctrl+C and Ctrl+V
for applications such as Chromium, and Ctrl+Shift+C and Ctrl+Shift+V for foot.
Only the focused client can set the selection. There is no data-control protocol.

Tinyland copies the text of every selection as soon as it is set, or without
text its picture as `image/png`, up to 16 MiB. When the program it came from
hangs or exits, that can still be pasted until something else is copied. Other
kinds of data, and anything longer, end with their program. A paste that has begun goes on when something else is
copied. A program that pastes and then takes nothing for five seconds gets no
more. There is no primary selection.

## Touchpad

On a seat, a touchpad moves the pointer, taps and clicks with one, two or three
fingers for the left, right and middle button, and scrolls with two. Pinches,
holds and vertical swipes go to the client under the pointer.

A horizontal swipe moves between workspaces: they follow the fingers, turn back
with them, and settle on the next one or return when the fingers lift. Swiping
to the left brings in the next workspace. The first and the last are the ends.
Swiping is disabled in the combined view.
The keyboard focus changes when the fingers lift. No client has the pointer
until the workspaces have settled. A click, a scroll, a client gesture or any
[action](#actions) puts the visible workspace in place at once, and so does
switching the virtual terminal; the swipe then ends without a change. A client
that exits does not disturb it.

`three-fingers` chooses who swipes. With `swipe`, three fingers swipe. With
`drag`, three fingers drag as if they held the left button and four fingers
swipe. What counts as each movement is described in the
[touchpad engine](touchpad.md#behaviour). No physical touchpad has been tested.

## Configuration

The file has one setting or binding per line. `#` at the start of a word begins
a comment, and double quotes keep spaces in a word; a quoted word cannot
contain a quote. [data/desktop.conf](../data/desktop.conf) is a complete
example.

| Setting | Value | Default |
| --- | --- | --- |
| `gap` | Pixels between tiles and around them, 0 to 256 | 8 |
| `border` | Border width in pixels, 0 to 64 | 2 |
| `layout` | `tile`, `monocle` or `floating` for every workspace | `tile` |
| `master-percent` | Width of the master column, 5 to 95 | 55 |
| `tags` | Number of tags sharing one layout, 1 to 9 | independent workspaces |
| `focus-follows-pointer` | Focus a window on pointer motion, `yes` or `no` | `no` |
| `master-count` | Windows in the master column, 0 to 16 | 1 |
| `focused-border` | Color as `RRGGBB` | `81a1c1` |
| `normal-border` | Color as `RRGGBB` | `3b4252` |
| `pointer-modifier` | `super`, `alt`, `ctrl` or `shift` | none |
| `three-fingers` | What three fingers on a touchpad do: `swipe` or `drag` | `swipe` |
| `launcher` | App ID of the window that is the [launcher](#launcher) | none |
| `bar` | App ID, edge, height from 1 to 256, and program of the [bar](#bar) | none |
| `unlock-check` | Program and arguments that [decide on a password](#lock) | none |
| `lock-after` | Seconds without input until the session locks, 1 to 86400 | never |
| `lock-at-start` | Whether the session [starts locked](#lock): `yes` or `no` | `no` |

`bind CHORD ACTION` runs an action when a key is pressed. A chord joins
modifiers (`super`, `alt`, `ctrl`, `shift`) and one key with `+`, as in
`super+shift+q`. The modifiers must match exactly; Caps Lock and Num Lock do
not matter. Keys are the Linux names from `input-event-codes.h` without
`KEY_`, such as `q`, `enter`, `comma`, `f1`, `volumeup` or `sysrq` (Print
Screen). They name positions on the keyboard, not the characters a keymap puts
there. A bound key press and its release reach no client. Holding a bound key
runs its action once. Only `volumeup`, `volumedown`, `brightnessup` and
`brightnessdown` repeat, as other keys do in programs: after 600 ms, 25 times a
second. A program that such a binding started has to end before it is started
again. The repeating stops when the key is released, another key is pressed, the
session locks or another virtual terminal is shown.
Ctrl+Alt+Fn always switches the virtual terminal as well.

## Actions

| Action | Effect |
| --- | --- |
| `spawn PROGRAM [ARGUMENT...]` | Starts a program with `WAYLAND_DISPLAY` set, no input and its output discarded; its errors go to Tinyland's |
| `close` | Asks the focused window to close |
| `focus next`, `focus prev` | Focuses the next or previous window of the workspace |
| `focus window ID` | Focuses a window by its number and shows its workspace |
| `swap next`, `swap prev`, `swap master` | Exchanges the focused tile with another |
| `resize-master CHANGE` | Widens the master column by a percentage, or narrows it when negative |
| `master-count CHANGE` | Adds to or takes from the number of masters |
| `layout tile`, `layout monocle`, `layout floating` | Sets the workspace's layout |
| `toggle-floating` | Floats the focused tile, or tiles it again |
| `toggle-fullscreen` | Makes the focused window fullscreen, or ends that |
| `layout toggle` | Switches to the previous layout |
| `workspace N` | Shows a numbered workspace or tag |
| `workspace previous` | Restores the previous view |
| `workspace all`, `move-to-workspace all` | Shows all tags or assigns the window to all tags. Requires `tags` |
| `workspace next`, `workspace prev` | Steps forward or backward with wraparound |
| `move-to-workspace next`, `move-to-workspace prev` | Assigns the window relative to the current view |
| `move-to-workspace N` | Sends the focused window and its dialogs to a workspace |
| `screenshot output`, `screenshot window` | Saves a [picture](#screenshots) of the output or the focused window |
| `lock` | [Locks](#lock) the session |
| `exit` | Ends the session |

An action that cannot run, such as `close` without a window, does nothing but
print `TINYLAND_ACTION_FAILED` to standard error.

## Screenshots

A screenshot is a PNG file `screenshot-YYYY-MM-DD-HHMMSS-mmm.png` in the home
directory, named after the time in UTC and readable only by the user. It holds
the pixels the output last showed. For `window` that is the visible part of the
focused window without its border, along with whatever covers it. The pointer is
in the picture where Tinyland draws it. The file appears under its name once it
is complete, and `TINYLAND_SCREENSHOT` with its path goes to standard error. The
action fails while the last picture is still being written. A
[notification](#notifications) says when the file is there.

## Lock

The `lock` action, or `lock-after` seconds without input, locks the session.
Time the machine spends asleep counts. With `lock-at-start yes` it starts locked.
The output then shows only a box that gains a mark for each character typed, up
to 16. No client is drawn, gets a frame callback, or receives keys, pointer or
touchpad input; what was held when the session locked is released first. Windows
that open meanwhile stay hidden and wait for the unlock. Bindings do nothing, and
the control socket refuses every action but `lock`, while `state` and
`subscribe` go on, window titles included. The clipboard keeps its contents.

Enter runs the `unlock-check` program with the password as its whole standard
input, without a newline. The session unlocks if it exits with status 0. Any
other end, a crash, or 10 seconds without an answer turns the box red, and the
next answer is taken after a second. Backspace removes a character and Escape
all of them. Passwords have at most 256 bytes. Tinyland itself never reads an
account database and needs no privilege; a check that does has to gain it by
itself. Without an `unlock-check` the `lock` action fails, since nothing could
unlock the session.

As soon as the output shows the lock, the check is run once with an empty
password. If it accepts, anyone could unlock, so the session opens again and
`TINYLAND_ACTION_FAILED` says to set a password. Otherwise, or without an
answer in 10 seconds, the session stays locked.

Ctrl+Alt+Fn still switches the virtual terminal, and switching back shows the
locked session. While locked, `$XDG_RUNTIME_DIR/tinyland-<wayland socket>.locked`
exists, and a Tinyland that starts with the same socket name finds it and
starts locked. If the file cannot be written, the session is locked all the
same, `lock_error` in the [state](#control-socket) says why, and Tinyland tries
again every second. The lock keeps out a person at the keyboard. It does not hold
against programs of the same user, which could remove that file or stop
Tinyland. A client cannot keep an idle session from locking.

## Control socket

Programs can watch and control the desktop through a Unix stream socket at
`$XDG_RUNTIME_DIR/tinyland-<wayland socket>.sock`, such as
`tinyland-wayland-0.sock`. Spawned programs find its path in
`TINYLAND_CONTROL`. Only the session's user can connect. The socket is removed
when the session ends.

Every message is one line of JSON in UTF-8. Requests are answered in order,
one answer each:

| Request | Answer |
| --- | --- |
| `{"request":"state"}` | `{"ok":true,"state":STATE}` |
| `{"request":"subscribe"}` | `{"ok":true,"state":STATE}`, then events |
| `{"request":"run","action":["workspace","2"]}` | `{"ok":true}` |
| `{"request":"notify","text":"sdb can be unplugged"}` | `{"ok":true}`, or an error if no bar [shows it](#notifications) |

`action` holds the words of any [action](#actions), one string each. `ok` means
the action ran; a client may still take its time to close or resize. `lock` is
answered once the output shows the lock and it is known whether an empty
password opens it; if it does, the answer is an error. A request
that cannot be read or run is answered with
`{"ok":false,"error":"TEXT"}` and changes nothing; the text is for people and
may change. Unknown members of a request are ignored.

After `subscribe`, each change sends `{"event":"state","state":STATE}` with the
complete new state. Changes that happen together may arrive as one event, and
a subscriber that reads slowly skips to the latest state. Answers and events
share the connection; a program that wants them apart opens two.

`STATE` is an object:

| Member | Value |
| --- | --- |
| `workspace` | Number of the visible workspace or tag, 0 for all tags |
| `focused` | Number of the focused window, or null |
| `output` | `width` and `height` of the output in pixels |
| `workspaces` | One object per workspace or tag with `number`, `layout`, `master_percent`, `master_count`, `focused` (the window that has the focus when the workspace is shown, or null) and `windows` (window numbers in layout order) |
| `windows` | One object for each window, as below |
| `lock_error` | Why a Tinyland that is killed now would not come back locked, or null |
| `locked` | Whether the session is [locked](#lock) and the output shows only that |
| `notification` | The text of the [notification](#notifications) that is shown, or null |
| `config_errors` | What was skipped in later [configuration files](#desktop-mode), at most 16 texts |
| `waiting_for_memory` | An object for each program with a picture that waits until other programs give memory back, with `program` (its name) and `pid`, both null if unknown. A window that never showed anything is not among `windows` |

| Window member | Value |
| --- | --- |
| `id` | The window's number, never reused in a session |
| `app_id`, `title` | What the client calls itself, at most 256 bytes each, empty if unset |
| `workspace`, `parent` | Its workspace or tag (0 for all tags), and its parent window or null |
| `focused`, `visible` | Whether it has the focus, and whether it is shown |
| `floating`, `maximized`, `fullscreen` | How it is placed |
| `x`, `y`, `width`, `height` | Its place on the output, without the border |

Later versions may add members, so ignore the ones you do not know.

A request may have 16384 bytes before its newline; a longer one is answered
with an error and ends the connection. At most 16 programs can be connected,
and a further one is told so and disconnected. A connection whose sending side
is closed ends once its requests are answered, subscriptions included.

## Limits

The session is on one display at a time, at scale 1. Every keyboard has the US layout. There are no panels but the one bar, and Tinyland draws no title bars.
