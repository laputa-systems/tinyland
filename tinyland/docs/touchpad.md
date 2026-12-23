# Touchpad engine

`tinyland/src/touchpad/` turns raw multitouch events into pointer motion, scrolling, clicks and gestures.
It reads no clock, file or device and does not allocate while handling events. In
[desktop mode](desktop.md) on a seat, every touchpad runs through it.

**No physical touchpad has been tested.** The thresholds and the pointer acceleration have only met synthetic
traces and a virtual touchpad in a guest, so expect to tune them on real hardware.

## In the session

- `src/input/touchpad.rs` reads the device: an indirect pad with `BTN_TOOL_FINGER` and multitouch slots.
  Everything else, and every device in the kiosk, is read as a plain pointer or keyboard. The session puts
  its input devices on `CLOCK_MONOTONIC`. After `SYN_DROPPED` it empties the queue, reads the slots until
  no event arrives meanwhile, and prints `TINYLAND_TOUCHPAD_RESYNC`.
- `src/server/touchpad.rs` drives the engine and turns its output into pointer motion, buttons and
  `wl_pointer` axis events with the source `finger`. When the fingers lift, clients get `axis_stop` and
  nothing more.
- `src/server/gestures.rs` sends pinches, holds and vertical swipes through `pointer-gestures-unstable-v1`
  version 3 to the client under the pointer. A swipe whose fingers lift has ended, however short it was;
  one that something interrupts, or whose surface loses the pointer, is cancelled. Rotation is always 0.
- `src/server/swipe.rs` keeps horizontal swipes for the workspaces.

Tinyland has no relative-pointer protocol, so the unaccelerated delta goes nowhere yet.

## Drive the engine

1. Build a `DeviceInfo` from the device's axis ranges, slot count and `INPUT_PROP_BUTTONPAD`, and a
   `Touchpad` from it and a `Config`. If a finger may already be down, pass the device state to `resync`.
2. Pass every event to `event` with its kernel timestamp. Use one monotonic clock for all calls
   (`EVIOCSCLOCKID` with `CLOCK_MONOTONIC`).
3. When `event` returns `NeedsSnapshot`, events were lost. Read the slots, button and tool state and call
   `resync` before the next event. Skipping this is safe but lifts every contact and releases the button.
4. Report keyboard presses with `key_press`. Leave out modifiers and releases, so that Ctrl+click and
   Shift+scroll keep working.
5. Wake at `next_deadline` and call `advance`. Handle queued events first, or a late wakeup ends a
   tap-and-drag that the user continued in time.
6. Call `reset` when the device is lost or suspended. It ends every gesture and releases every button.

A new `Config` needs a new `Touchpad`; call `reset` on the old one first.

## Behaviour

Distances are millimetres. When only one position axis reports a resolution, the other uses the same one.
When neither does, the pad is taken to be 100 mm by 60 mm. The user-facing settings and their defaults are in
`config.rs`; the remaining thresholds are the constants at the top of `engine.rs`, `device.rs`, `contact.rs`
and `history.rs`.

- **Pointer.** Gain rises smoothly with finger speed. Each motion also carries an unaccelerated delta. A
  finger that has just landed does not move the pointer until it travels 1 mm or outlasts a tap. A press or
  release holds the pointer for 1.5 mm. A frame that moves a contact more than 25 mm is a sensor jump and
  is not motion.
- **Scroll.** Two fingers moving together scroll, locked to one axis until they clearly turn. The end is an
  explicit stop naming the axes that moved, for `wl_pointer.axis_stop`. Kinetic scrolling is the client's.
- **Tap.** One, two and three fingers click left, right and middle. A one-finger tap holds its button until
  the drag timeout, so a finger that lands in that time drags or makes a double click. Two- and
  three-finger taps release at once and cannot drag. There is no drag lock.
- **Click.** The fingers on a clickpad when it is pressed choose the button, which stays the same until
  release. Four or more fingers click left. While a button is down, the finger that moves most drives the
  pointer. Only `BTN_LEFT` is read; separate right and middle buttons are not.
- **Pinch.** Two fingers changing their distance. The scale is relative to the start of the pinch.
- **Hold.** Two or more fingers that rest longer than `tap_timeout` without moving. Clients stop kinetic
  scrolling on it. It ends when the fingers lift and is cancelled when they do something else.
- **Swipe.** Three fingers, locked to one axis. Progress 1.0 is `swipe_distance`. On lift, a swipe faster
  than 100 mm/s completes if it moves away from its start and has passed 0.05; otherwise it completes
  from 0.4. Anything that interrupts it, such as a fourth finger or a click, cancels it.
- **Three-finger drag.** With `three_fingers` set to `Drag`, three moving fingers hold the left button and
  four fingers swipe instead. One finger may lift. When fewer than two are left, the button stays down for
  300 ms, in which three fingers may land again and carry on. The drag ends early when the remaining or
  returning fingers move on their own, when a fourth finger lands, or when the pad is pressed. A
  three-finger tap still clicks the middle button.
- **Lifting.** The first finger lifted ends the gesture. The fingers left do nothing for 150 ms.
- **Palms.** A contact that is too large, or has too much pressure on a pad that reports no size, is a palm
  until it lifts. One that lands at the left, right or top edge is ignored, and becomes a palm unless it
  crosses into the pad within 200 ms. It can never tap. Pads narrower than 70 mm have no edge zones.
- **Typing.** The pad is quiet for at most 200 ms after a single key and for `typing_timeout` after more.
  A contact that lands between two keys is a palm. Other contacts resume when typing stops. Physical
  clicks always work, and typing does not interrupt a drag.
- **Thumb.** A still contact low on the pad, landing at least 100 ms before or after a finger at least 15 mm
  above it, is a resting thumb and does not count for motion, taps or clicks. When both land together, the
  one that stays still while the other moves 3 mm is the thumb. A thumb that moves alone points again.
  Pads shorter than 50 mm have no thumb zone.

The behaviour follows the
[libinput documentation](https://wayland.freedesktop.org/libinput/doc/latest/) where it says what should
happen. The code and the constants are Tinyland's own.

The [guest proof](verification.md#touchpad) plays the same movements to libinput and to a session and compares
what each reports, in order and direction but not in distance. The table in
`tests/touchpad/scenarios.rs` states every difference with its reason:

- libinput also holds with one finger, and sooner, so its holds precede taps and clicks.
- libinput stops both scroll axes at once; the engine stops only an axis that scrolled.
- libinput never judges how far a swipe went; the engine cancels one that fell short.

## Trace format

A trace is UTF-8 text with one item per line. Blank lines and lines starting with `#` are ignored.

```text
tinyland-touchpad-trace 1
axis x 0 4400 40
axis y 0 2800 40
axis pressure 0 255 0
axis major 0 2000 40
slots 5
clickpad yes
events
0 EV_ABS ABS_MT_TRACKING_ID 7
0 EV_ABS ABS_MT_POSITION_X 1600
0 EV_ABS ABS_MT_POSITION_Y 1200
0 EV_SYN SYN_REPORT 0
250000 key
300000 EV_SYN SYN_DROPPED 0
300000 EV_SYN SYN_REPORT 0
300000 resync slot 0 button 0 fingers 1
contact 0 id 7 x 1610 y 1200 pressure 0 major 320
```

- The first line is the format and its version.
- `axis NAME MIN MAX RESOLUTION` describes an axis; resolution is units per millimetre, or 0 if unknown.
  `x` and `y` are required. Leave out `pressure` and `major` if the device lacks them.
- `slots` is the number of multitouch slots, and `clickpad` is `yes` for `INPUT_PROP_BUTTONPAD`.
- `events` ends the header. Every line after it, except `contact`, starts with a time in microseconds that
  never decreases.
- `TIME TYPE CODE VALUE` is one evdev event. Type and code are kernel names or decimal numbers. Codes the
  engine does not use have no name here, so write them as numbers.
- `TIME key` is a key press on the keyboard. A trace never says which key.
- `TIME resync slot N button 0|1 fingers N` is the device state read after `SYN_DROPPED`, followed by one
  `contact` line for each slot in use. `fingers` is the count of the `BTN_TOOL_*` key that is down.

`Trace` parses and prints the format, and `replay` runs a trace through a new engine, firing timers at their
deadlines. The tests in `tinyland/tests/touchpad/` build their traces in code, send each one through the text
form, and check the outputs.

## Record a real trace

There is no recorder in Tinyland yet. On the machine with the touchpad, record its device with
[evtest](https://gitlab.freedesktop.org/libevdev/evtest), make the gesture, and stop with Ctrl+C. Record only
the touchpad's event node: a keyboard recording contains what was typed.

```sh
evtest /dev/input/eventN > touchpad.evtest
awk '
/^ *Event code / { code = $3 }
/^ *Min / { low[code] = $2 }
/^ *Max / { high[code] = $2 }
/^ *Resolution / { res[code] = $2 }
/INPUT_PROP_BUTTONPAD/ { pad = 1 }
function axis(name, code) { if (code in high) print "axis", name, low[code], high[code], res[code] + 0 }
/^Testing / {
  print "tinyland-touchpad-trace 1"
  axis("x", 53); axis("y", 54); axis("pressure", 58); axis("major", 48)
  print "slots", high[47] + 1
  print "clickpad", pad ? "yes" : "no"
  print "events"
}
/^Event: time / {
  split($3, at, /[.,]/)
  if (!started) { started = 1; seconds = at[1]; micros = at[2] }
  time = sprintf("%.0f", (at[1] - seconds) * 1000000 + at[2] - micros)
  if (/SYN_REPORT/) print time, "EV_SYN SYN_REPORT 0"
  else if (/SYN_DROPPED/) print time, "EV_SYN SYN_DROPPED 0"
  else if ($4 == "type") print time, $5, $8, $NF
}' touchpad.evtest > touchpad.trace
```

evtest does not read the device state after `SYN_DROPPED`, so a trace with one replays as if every finger
lifted there. Add `key` lines by hand to study typing. To keep a trace as a test, put it in
`tinyland/tests/touchpad/`, name the device and the gesture in a comment, and assert what the user meant to do.
