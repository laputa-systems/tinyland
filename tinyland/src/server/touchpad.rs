use super::gestures::GestureKind;
use super::State;
use crate::input::{self, InputId, Motion, PointerFrame, TouchpadInput};
use crate::touchpad::{ButtonState, GestureOutcome, Output, SwipeAxis, Timestamp, Touchpad, Vec2};
use std::time::{Duration, SystemTime};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_pointer;
use wayland_server::Resource;

fn milliseconds(time: Timestamp) -> u32 {
    (time.as_micros() / 1000) as u32
}

/// The surface that received the current finger scroll, and the axes it must be told have stopped.
#[derive(Debug)]
pub(super) struct FingerScroll {
    surface: ObjectId,
    horizontal: bool,
    vertical: bool,
}

impl State {
    pub(super) fn touchpad_input(&mut self, source: InputId, time: Timestamp, input: TouchpadInput) {
        match input {
            TouchpadInput::Attached(info) => {
                let Some(desktop) = &self.desktop else { return };
                self.touchpads.push((source, Touchpad::new(info, desktop.config.touchpad)));
            }
            // The device follows lost events with a snapshot by itself, so the answer needs no action here.
            TouchpadInput::Event(event) => self.drive(source, time, |touchpad, out| {
                let _ = touchpad.event(time, event, out);
            }),
            TouchpadInput::Resync(snapshot) => self.drive(source, time, |touchpad, out| touchpad.resync(time, &snapshot, out)),
        }
    }

    /// Runs one engine and passes on what it says, in order.
    fn drive(&mut self, source: InputId, time: Timestamp, run: impl FnOnce(&mut Touchpad, &mut dyn FnMut(Output))) {
        let Some((_, touchpad)) = self.touchpads.iter_mut().find(|(id, _)| *id == source) else { return };
        let mut outputs = Vec::new();
        run(touchpad, &mut |output| outputs.push(output));
        for output in outputs {
            self.touchpad_output(source, milliseconds(time), output);
        }
    }

    fn drive_all(&mut self, time: Timestamp, run: impl Fn(&mut Touchpad, &mut dyn FnMut(Output))) {
        let sources: Vec<InputId> = self.touchpads.iter().map(|(id, _)| *id).collect();
        for source in sources {
            self.drive(source, time, &run);
        }
    }

    /// Lets the touchpads ignore the hand of someone typing.
    pub(super) fn key_typed(&mut self, time: SystemTime, code: u16) {
        if !input::is_modifier(code) {
            let time = input::engine_time(time);
            self.drive_all(time, |touchpad, out| touchpad.key_press(time, out));
        }
    }

    /// Runs the touchpads' timers. Every event from before `now` must have been handled.
    pub(super) fn advance_touchpads(&mut self, now: SystemTime) {
        let now = input::engine_time(now);
        self.drive_all(now, |touchpad, out| touchpad.advance(now, out));
    }

    pub(super) fn touchpad_timeout(&self) -> Option<Duration> {
        let deadline = self.touchpads.iter().filter_map(|(_, touchpad)| touchpad.next_deadline()).min()?;
        Some(deadline.since(input::engine_time(input::monotonic_now())))
    }

    /// Ends whatever the touchpad was doing and forgets it.
    pub(super) fn detach_touchpad(&mut self, source: InputId) {
        let now = input::engine_time(input::monotonic_now());
        self.drive(source, now, |touchpad, out| touchpad.reset(now, out));
        self.touchpads.retain(|(id, _)| *id != source);
    }

    pub(super) fn detach_touchpads(&mut self) {
        while let Some((source, _)) = self.touchpads.first() {
            self.detach_touchpad(*source);
        }
    }

    fn touchpad_output(&mut self, source: InputId, time: u32, output: Output) {
        match output {
            Output::Motion { accelerated: Vec2 { x: dx, y: dy }, .. } => {
                self.pointer_frame_at(time, PointerFrame { motion: Some(Motion::Relative { dx, dy }), ..Default::default() });
            }
            Output::Button { button, state } => {
                let (code, down) = (button.code(), state == ButtonState::Pressed);
                if self.held.button(source, code, down) {
                    self.pointer_frame_at(time, PointerFrame { buttons: vec![(code, down)], ..Default::default() });
                }
            }
            Output::Scroll { delta } => {
                self.finish_swipe();
                self.finger_scroll(time, delta);
            }
            Output::ScrollStop { horizontal, vertical } => self.finger_scroll_stop(time, horizontal, vertical),
            Output::PinchBegin => self.begin_gesture(source, time, GestureKind::Pinch, 2),
            Output::PinchUpdate { scale, delta } => self.update_pinch(source, time, delta, scale),
            Output::PinchEnd { outcome, .. } | Output::HoldEnd { outcome } => self.end_gesture(source, time, outcome),
            Output::HoldBegin { fingers } => self.begin_gesture(source, time, GestureKind::Hold, fingers),
            Output::SwipeBegin { axis: SwipeAxis::Horizontal, .. } => self.begin_swipe(source),
            Output::SwipeBegin { axis: SwipeAxis::Vertical, fingers } => self.begin_gesture(source, time, GestureKind::Swipe, fingers),
            Output::SwipeUpdate { progress, delta, .. } => {
                if !self.follow_swipe(source, progress) {
                    self.update_swipe(source, time, delta);
                }
            }
            Output::SwipeEnd { outcome, progress, velocity, interrupted } => {
                if !self.release_swipe(source, outcome, progress, velocity) {
                    self.end_gesture(source, time, if interrupted { GestureOutcome::Cancelled } else { GestureOutcome::Completed });
                }
            }
        }
    }

    fn finger_scroll(&mut self, time: u32, delta: Vec2) {
        if delta.y != 0.0 && self.focus_scroll(delta.y > 0.0) { return; }
        let Some(focus) = self.pointer.focus.clone() else { return };
        for pointer in self.pointers_of(&focus) {
            if pointer.version() >= 5 {
                pointer.axis_source(wl_pointer::AxisSource::Finger);
            }
            for (axis, distance) in [(wl_pointer::Axis::VerticalScroll, delta.y), (wl_pointer::Axis::HorizontalScroll, delta.x)] {
                if distance != 0.0 {
                    pointer.axis(time, axis, distance);
                }
            }
        }
        self.pointer_frame_focus();
        let before = self.finger_scroll.take().filter(|scroll| scroll.surface == focus);
        self.finger_scroll = Some(FingerScroll {
            horizontal: delta.x != 0.0 || before.as_ref().is_some_and(|scroll| scroll.horizontal),
            vertical: delta.y != 0.0 || before.is_some_and(|scroll| scroll.vertical),
            surface: focus,
        });
    }

    fn finger_scroll_stop(&mut self, time: u32, horizontal: bool, vertical: bool) {
        let Some(scroll) = self.finger_scroll.take().filter(|scroll| self.pointer.focus.as_ref() == Some(&scroll.surface)) else { return };
        let stopped = [
            (wl_pointer::Axis::VerticalScroll, vertical && scroll.vertical),
            (wl_pointer::Axis::HorizontalScroll, horizontal && scroll.horizontal),
        ];
        for pointer in self.pointers_of(&scroll.surface).iter().filter(|pointer| pointer.version() >= 5) {
            pointer.axis_source(wl_pointer::AxisSource::Finger);
            for (axis, _) in stopped.iter().filter(|(_, stopped)| *stopped) {
                pointer.axis_stop(time, *axis);
            }
        }
        self.pointer_frame_focus();
    }
}
