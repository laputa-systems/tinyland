# Desktop mode

`tinyland --desktop FILE` manages many windows instead of showing one
application. Without the option Tinyland stays the
[single-application session](session.md) it always was. The option works on
devices (`--seat --desktop FILE`) and with `--remote`.

A file that cannot be read or has a mistake ends Tinyland with exit code 2 and
a message naming the file and line, before any device is opened.

The session outlives its programs. A command after `--` is only the first
program; closing every window leaves an empty desktop. The session ends on the
`exit` action or a signal, and Tinyland then stops the programs it started:
it asks them to terminate and kills those still running after a second.
Programs that detach from their starter are not tracked.

## Windows

Each of the nine workspaces has its own windows, layout and focus. In the
`tile` layout the first windows are masters on the left and the rest share the
column on the right; a new window becomes the first master. `monocle` gives
every tile the whole output, focused window on top. `floating` lets every
window choose its size. When tiles would become unusably small, the workspace
shows them as `monocle` does.

Dialogs (windows with a parent) and windows of a fixed size always float.
Dialogs stay above their parent and move between workspaces with it. A
fullscreen window covers its workspace while it or one of its dialogs has the
focus.

Tiled clients are told their size and the tiled states of xdg-shell version 2;
clients of version 1 are told they are maximized. A client's minimum and
maximum size shape what it is asked for, and whatever it draws beyond its tile
is cut off. When tiles change size, the previous picture stays for up to
100 ms until every resized client has answered, so that no half-resized frame
is shown. A client that misses that deadline does not delay later changes
until it answers again.

Clicking a window focuses it. With `pointer-modifier` held, the left button drags
a window and the right button resizes it from the corner nearest the pointer; a
tile floats first. Clients can start the same drags from their own title bar
or edges while their window floats. The button of a drag reaches no client.

Where no client sets a pointer image, Tinyland
draws an arrow.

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
| `master-count` | Windows in the master column, 1 to 16 | 1 |
| `focused-border` | Color as `RRGGBB` | `81a1c1` |
| `normal-border` | Color as `RRGGBB` | `3b4252` |
| `pointer-modifier` | `super`, `alt`, `ctrl` or `shift` | none |

`bind CHORD ACTION` runs an action when a key is pressed. A chord joins
modifiers (`super`, `alt`, `ctrl`, `shift`) and one key with `+`, as in
`super+shift+q`. The modifiers must match exactly; Caps Lock and Num Lock do
not matter. Keys are the Linux names from `input-event-codes.h` without
`KEY_`, such as `q`, `enter`, `comma`, `f1` or `volumeup`. They name positions
on the keyboard, not the characters a keymap puts there. A bound key press and
its release reach no client. Holding a bound key runs its action once.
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
| `workspace N` | Shows workspace 1 to 9 |
| `move-to-workspace N` | Sends the focused window and its dialogs to a workspace |
| `exit` | Ends the session |

An action that cannot run, such as `close` without a window, does nothing but
print `TINYLAND_ACTION_FAILED` to standard error.

## Limits

One output at scale 1. There are no panels, lock screen or server-side title
bars; a client that finds no decoration protocol may draw its own title bar.
