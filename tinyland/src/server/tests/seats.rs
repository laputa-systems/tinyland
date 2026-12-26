use super::*;

const SEAT_GET_POINTER: u16 = 0;
const SEAT_GET_KEYBOARD: u16 = 1;
const SEAT_RELEASE: u16 = 3;
const POINTER_RELEASE: u16 = 1;
const KEYBOARD_RELEASE: u16 = 0;
const KEYBOARD_ENTER: u16 = 1;
const KEYBOARD_KEY: u16 = 3;

/// A client that binds the seat global through its registry, as real ones do.
struct Binder {
    f: Fixture,
    registry: u32,
    global: u32,
    last: u32,
}

impl Binder {
    fn new() -> Self {
        let mut f = Fixture::with_output((2, 1));
        f.state.has_pointer = true;
        f.display.handle().create_global::<State, wl_seat::WlSeat, ()>(5, ());
        let registry = 2;
        let globals = messages(&f.request_id(1, 1, &[registry]));
        assert_eq!(globals.len(), 1);
        Self { f, registry, global: globals[0].2[0], last: registry }
    }

    fn id(&mut self) -> u32 {
        self.last += 1;
        self.last
    }

    /// Binds the seat and returns its id, or what the server said when it refused.
    fn try_bind(&mut self) -> Result<u32, String> {
        let seat = self.id();
        let name = [8, u32::from_ne_bytes(*b"wl_s"), u32::from_ne_bytes(*b"eat\0")];
        let response = self.f.request_id(self.registry, 0, &[&[self.global], &name[..], &[5, seat]].concat());
        if display_errors(&messages(&response)).is_empty() { Ok(seat) } else { Err(String::from_utf8_lossy(&response).into_owned()) }
    }

    fn bind(&mut self) -> u32 {
        self.try_bind().unwrap()
    }

    fn child(&mut self, seat: u32, opcode: u16) -> u32 {
        let child = self.id();
        assert!(display_errors(&messages(&self.f.request_id(seat, opcode, &[child]))).is_empty());
        child
    }
}

#[test]
fn a_client_may_bind_and_release_the_seat_any_number_of_times() {
    let mut client = Binder::new();
    for _ in 0..3 * MAX_SEATS_PER_CLIENT {
        let seat = client.bind();
        let (pointer, keyboard) = (client.child(seat, SEAT_GET_POINTER), client.child(seat, SEAT_GET_KEYBOARD));
        client.f.request_id(pointer, POINTER_RELEASE, &[]);
        client.f.request_id(seat, SEAT_RELEASE, &[]);
        client.f.request_id(keyboard, KEYBOARD_RELEASE, &[]);
    }
    client.bind();
    assert_eq!(client.f.state.seats.len(), 1);
}

#[test]
fn seats_in_use_stay_limited() {
    let mut client = Binder::new();
    for _ in 0..MAX_SEATS_PER_CLIENT { client.bind(); }
    assert!(client.try_bind().unwrap_err().contains("too many seats for client"));
}

#[test]
fn a_released_seat_counts_while_its_keyboard_or_pointer_lives() {
    let mut client = Binder::new();
    let mut keyboards = Vec::new();
    for _ in 0..MAX_SEATS_PER_CLIENT {
        let seat = client.bind();
        keyboards.push(client.child(seat, SEAT_GET_KEYBOARD));
        client.f.request_id(seat, SEAT_RELEASE, &[]);
    }
    client.f.request_id(keyboards[0], KEYBOARD_RELEASE, &[]);
    let seat = client.bind();
    client.child(seat, SEAT_GET_POINTER);
    client.f.request_id(seat, SEAT_RELEASE, &[]);
    assert_eq!(client.f.state.seats.len(), MAX_SEATS_PER_CLIENT);
    assert!(client.try_bind().unwrap_err().contains("too many seats for client"));
}

#[test]
fn a_keyboard_and_pointer_outlive_their_released_seat() {
    let mut client = Binder::new();
    let seat = client.bind();
    let (pointer, keyboard) = (client.child(seat, SEAT_GET_POINTER), client.child(seat, SEAT_GET_KEYBOARD));
    client.f.request_id(seat, SEAT_RELEASE, &[]);
    let (_, _, mut events) = mapped_toplevel(&mut client.f, 1);
    client.f.move_pointer(1.0, 0.0);
    client.f.state.key(30, true);
    events.extend(client.f.events());
    let received = |object: u32, opcode: u16| events.iter().filter(|(id, code, _)| (*id, *code) == (object, opcode)).count();
    assert_eq!(received(keyboard, KEYBOARD_ENTER), 1);
    assert_eq!(received(keyboard, KEYBOARD_KEY), 1);
    assert_eq!(received(pointer, POINTER_ENTER), 1);
    client.f.request_id(keyboard, KEYBOARD_RELEASE, &[]);
    assert_eq!(client.f.state.seats.len(), 1);
    client.f.request_id(pointer, POINTER_RELEASE, &[]);
    assert!(client.f.state.seats.is_empty());
}

#[test]
fn a_disconnect_forgets_seats_in_every_state() {
    let mut client = Binder::new();
    client.bind();
    let used = client.bind();
    client.child(used, SEAT_GET_POINTER);
    let released = client.bind();
    client.child(released, SEAT_GET_KEYBOARD);
    client.f.request_id(released, SEAT_RELEASE, &[]);
    assert_eq!(client.f.state.seats.len(), 3);
    client.f.socket.shutdown(std::net::Shutdown::Both).unwrap();
    client.f.display.dispatch_clients(&mut client.f.state).unwrap();
    assert!(client.f.state.seats.is_empty());
}
