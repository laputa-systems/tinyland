use super::display_error::{self, DisplayError};
use super::State;
use crate::input::InputId;
use crate::touchpad::{GestureOutcome, Vec2};
use wayland_protocols::wp::pointer_gestures::zv1::server::{
    zwp_pointer_gesture_hold_v1, zwp_pointer_gesture_pinch_v1, zwp_pointer_gesture_swipe_v1, zwp_pointer_gestures_v1,
};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::wl_pointer::WlPointer;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use zwp_pointer_gesture_hold_v1::ZwpPointerGestureHoldV1;
use zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1;
use zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1;
use zwp_pointer_gestures_v1::ZwpPointerGesturesV1;

const VERSION: u32 = 3;
/// One swipe, pinch and hold object for each pointer a seat may have.
pub(super) const MAX_GESTURES_PER_CLIENT: usize = 3 * super::MAX_POINTERS_PER_SEAT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Clone, Debug)]
enum GestureObject {
    Swipe(ZwpPointerGestureSwipeV1),
    Pinch(ZwpPointerGesturePinchV1),
    Hold(ZwpPointerGestureHoldV1),
}

impl GestureObject {
    fn id(&self) -> ObjectId {
        match self {
            Self::Swipe(swipe) => swipe.id(),
            Self::Pinch(pinch) => pinch.id(),
            Self::Hold(hold) => hold.id(),
        }
    }

    fn kind(&self) -> GestureKind {
        match self {
            Self::Swipe(_) => GestureKind::Swipe,
            Self::Pinch(_) => GestureKind::Pinch,
            Self::Hold(_) => GestureKind::Hold,
        }
    }
}

/// A gesture on one touchpad, and the objects that were told of it.
#[derive(Debug)]
struct ActiveGesture {
    source: InputId,
    objects: Vec<GestureObject>,
}

/// The gesture objects of all clients, and the current gesture.
#[derive(Debug, Default)]
pub(super) struct Gestures {
    objects: Vec<(GestureObject, WlPointer)>,
    active: Option<ActiveGesture>,
}

impl Gestures {
    fn followed(&self, source: InputId) -> impl Iterator<Item = &GestureObject> {
        self.active.iter().filter(move |active| active.source == source).flat_map(|active| &active.objects)
    }
}

pub(super) fn create_global(dh: &DisplayHandle) {
    dh.create_global::<State, ZwpPointerGesturesV1, ()>(VERSION, ());
}

impl State {
    /// Starts a gesture on the surface under the pointer, for the clients that listen.
    pub(super) fn begin_gesture(&mut self, source: InputId, time: u32, kind: GestureKind, fingers: u8) {
        self.cancel_gesture(time);
        self.finish_swipe();
        let Some(surface) = self.pointer.focus.as_ref().and_then(|focus| self.surfaces.get(focus)) else { return };
        let surface = surface.resource.clone();
        let listens = |(object, pointer): &&(GestureObject, WlPointer)| {
            object.kind() == kind && pointer.is_alive() && pointer.client() == surface.client()
        };
        let objects: Vec<GestureObject> = self.gestures.objects.iter().filter(listens).map(|(object, _)| object.clone()).collect();
        if objects.is_empty() {
            return;
        }
        let serial = self.next_serial();
        for object in &objects {
            match object {
                GestureObject::Swipe(swipe) => swipe.begin(serial, time, &surface, fingers.into()),
                GestureObject::Pinch(pinch) => pinch.begin(serial, time, &surface, fingers.into()),
                GestureObject::Hold(hold) => hold.begin(serial, time, &surface, fingers.into()),
            }
        }
        self.gestures.active = Some(ActiveGesture { source, objects });
    }

    pub(super) fn update_swipe(&self, source: InputId, time: u32, delta: Vec2) {
        for object in self.gestures.followed(source) {
            if let GestureObject::Swipe(swipe) = object {
                swipe.update(time, delta.x, delta.y);
            }
        }
    }

    pub(super) fn update_pinch(&self, source: InputId, time: u32, delta: Vec2, scale: f64) {
        for object in self.gestures.followed(source) {
            if let GestureObject::Pinch(pinch) = object {
                pinch.update(time, delta.x, delta.y, scale, 0.0);
            }
        }
    }

    pub(super) fn end_gesture(&mut self, source: InputId, time: u32, outcome: GestureOutcome) {
        if self.gestures.active.as_ref().is_some_and(|active| active.source == source) {
            self.finish_gesture(time, outcome);
        }
    }

    /// Ends the gesture of any touchpad, because its surface loses the pointer or another gesture begins.
    pub(super) fn cancel_gesture(&mut self, time: u32) {
        self.finish_gesture(time, GestureOutcome::Cancelled);
    }

    fn finish_gesture(&mut self, time: u32, outcome: GestureOutcome) {
        let Some(active) = self.gestures.active.take() else { return };
        let serial = self.next_serial();
        let cancelled = i32::from(outcome == GestureOutcome::Cancelled);
        for object in active.objects {
            match object {
                GestureObject::Swipe(swipe) => swipe.end(serial, time, cancelled),
                GestureObject::Pinch(pinch) => pinch.end(serial, time, cancelled),
                GestureObject::Hold(hold) => hold.end(serial, time, cancelled),
            }
        }
    }

    fn forget_gesture(&mut self, id: &ObjectId) {
        self.gestures.objects.retain(|(object, _)| object.id() != *id);
        if let Some(active) = &mut self.gestures.active {
            active.objects.retain(|object| object.id() != *id);
        }
    }
}

impl GlobalDispatch<ZwpPointerGesturesV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpPointerGesturesV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpPointerGesturesV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpPointerGesturesV1,
        request: zwp_pointer_gestures_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (object, pointer) = match request {
            zwp_pointer_gestures_v1::Request::GetSwipeGesture { id, pointer } => (GestureObject::Swipe(data_init.init(id, ())), pointer),
            zwp_pointer_gestures_v1::Request::GetPinchGesture { id, pointer } => (GestureObject::Pinch(data_init.init(id, ())), pointer),
            zwp_pointer_gestures_v1::Request::GetHoldGesture { id, pointer } => (GestureObject::Hold(data_init.init(id, ())), pointer),
            _ => return,
        };
        let owned = state.gestures.objects.iter().filter(|(_, pointer)| pointer.id().same_client_as(&resource.id())).count();
        if owned >= MAX_GESTURES_PER_CLIENT {
            display_error::post(resource, DisplayError::NoMemory, "too many gesture objects for client");
            return;
        }
        state.gestures.objects.push((object, pointer));
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGestureSwipeV1,
        _request: zwp_pointer_gesture_swipe_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpPointerGestureSwipeV1, _data: &()) {
        state.forget_gesture(&resource.id());
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGesturePinchV1,
        _request: zwp_pointer_gesture_pinch_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpPointerGesturePinchV1, _data: &()) {
        state.forget_gesture(&resource.id());
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpPointerGestureHoldV1,
        _request: zwp_pointer_gesture_hold_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZwpPointerGestureHoldV1, _data: &()) {
        state.forget_gesture(&resource.id());
    }
}
