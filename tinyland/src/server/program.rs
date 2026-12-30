//! Which program a connection belongs to, and how many connections and descriptors programs may have.

use super::State;
use rustix::process::{getrlimit, prlimit, Pid, Resource, Rlimit};
use std::os::fd::AsFd;
use std::sync::OnceLock;
use wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};

/// Most programs have one connection. A media player may have one for each of its videos.
pub(super) const MAX_CONNECTIONS_PER_PROGRAM: usize = 32;

/// A process that connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Program {
    pub pid: i32,
    pub name: String,
}

impl Program {
    /// The process on the other end of a connection, if the kernel names one. It doesn't for a process outside this
    /// pid namespace, and such a process can't hide in one: those that are started in here are visible.
    pub(super) fn of(connection: impl AsFd) -> Option<Self> {
        let pid = Pid::as_raw(rustix::net::sockopt::socket_peercred(connection).ok().map(|peer| peer.pid));
        if pid <= 0 { return None; }
        // The name is for people: a program can choose it.
        let name = std::fs::read(format!("/proc/{pid}/comm")).unwrap_or_default();
        Some(Self { pid, name: String::from_utf8_lossy(&name).trim_end().to_string() })
    }
}

impl std::fmt::Display for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "program={:?} pid={}", self.name, self.pid)
    }
}

/// What the library keeps with a connection.
#[derive(Default)]
pub(super) struct Connection {
    /// Without one, a connection is counted alone.
    pub program: Option<Program>,
    /// Whether the client came through the observer socket, and so may list and copy windows.
    #[cfg(feature = "cua-qualification")]
    pub observer: bool,
    /// Whether it may also act in the session.
    #[cfg(feature = "cua-qualification")]
    pub input: bool,
}

impl ClientData for Connection {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, reason: DisconnectReason) {
        eprintln!("TINYLAND_CLIENT_DISCONNECTED {reason:?}");
    }
}

impl State {
    pub(super) fn program(&self, client: &ClientId) -> Option<Program> {
        let data = self.dh.backend_handle().get_client_data(client.clone()).ok()?;
        data.downcast_ref::<Connection>()?.program.clone()
    }

    fn pid(&self, client: &ClientId) -> Option<i32> {
        let data = self.dh.backend_handle().get_client_data(client.clone()).ok()?;
        data.downcast_ref::<Connection>()?.program.as_ref().map(|program| program.pid)
    }

    /// Tells whether a connection belongs to the program that has `client`.
    pub(super) fn same_program(&self, client: &ClientId) -> impl Fn(&ClientId) -> bool + '_ {
        let (client, pid) = (client.clone(), self.pid(client));
        move |other| *other == client || pid.is_some() && self.pid(other) == pid
    }

    /// Tells whether an object belongs to the program that has `object`.
    pub(super) fn program_objects(&self, object: &ObjectId) -> impl Fn(&ObjectId) -> bool + '_ {
        let object = object.clone();
        let handle = self.dh.backend_handle();
        let same = handle.get_client(object.clone()).ok().map(|client| self.same_program(&client));
        move |other| other.same_client_as(&object) || same.as_ref().is_some_and(|same| handle.get_client(other.clone()).is_ok_and(|other| same(&other)))
    }
}

/// The soft limit for descriptors that this process had, once it was raised.
static DESCRIPTORS: OnceLock<Rlimit> = OnceLock::new();

/// Allows as many descriptors as the system lets us have. The usual 1024 are for programs that use `select`.
pub(super) fn raise_descriptor_limit() {
    let limit = getrlimit(Resource::Nofile);
    match prlimit(None, Resource::Nofile, Rlimit { current: limit.maximum, maximum: limit.maximum }) {
        Ok(old) => { let _ = DESCRIPTORS.set(old); }
        Err(error) => eprintln!("TINYLAND_DESCRIPTOR_LIMIT_KEPT {error}"),
    }
}

/// Gives a program that was just started the limit that this process had, since it may use `select`.
pub(super) fn restore_descriptor_limit(child: &std::process::Child) {
    let Some((limit, pid)) = DESCRIPTORS.get().zip(Pid::from_raw(child.id() as i32)) else { return };
    // It may have ended, or run as another user, and then it keeps the raised limit.
    let _ = prlimit(Some(pid), Resource::Nofile, *limit);
}
