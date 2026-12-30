use super::lock::Lock;
use super::notification::checked_text;
#[cfg(feature = "cua-qualification")]
use super::agent_grants::Grants;
use super::{State, ACCEPT_RETRY};
use crate::config::Action;
use crate::json::{self, Value};
use crate::layout::{Kind, ALL};
use rustix::event::{PollFd, PollFlags};
use rustix::fs::Mode;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use std::fmt::Write as _;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) const MAX_CLIENTS: usize = 16;
/// The longest request, without its newline.
pub(super) const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_REQUESTS_PER_TURN: usize = 32;
const READ_CHUNK: usize = 4096;

enum Request {
    State,
    Subscribe,
    Run(Action),
    Notify(String),
    #[cfg(feature = "cua-qualification")]
    AllowAgents(Grants),
}

impl Request {
    fn parse(line: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(line).map_err(|_| "request is not UTF-8")?;
        let value = json::parse(text)?;
        let name = value.get("request").and_then(Value::as_str).ok_or("missing request name")?;
        match name {
            "state" => Ok(Request::State),
            "subscribe" => Ok(Request::Subscribe),
            "run" => {
                let words = value.get("action").and_then(Value::as_array).ok_or("run needs an action array")?;
                let words: Option<Vec<String>> = words.iter().map(|word| word.as_str().map(String::from)).collect();
                let words = words.ok_or("action words must be strings")?;
                if words.iter().any(|word| word.contains('\0')) {
                    return Err("action words must not contain NUL".into());
                }
                Action::parse(&words).map(Request::Run)
            }
            "notify" => checked_text(value.get("text").and_then(Value::as_str).ok_or("notify needs a text")?).map(Request::Notify),
            #[cfg(feature = "cua-qualification")]
            "agents" => Grants::parse(value.get("allow").and_then(Value::as_array).ok_or("agents needs an allow array")?).map(Request::AllowAgents),
            _ => Err(format!("unknown request '{name}'")),
        }
    }
}

struct Peer {
    stream: UnixStream,
    incoming: Vec<u8>,
    outgoing: Vec<u8>,
    subscribed: bool,
    /// The state last sent to a subscriber.
    seen: String,
    /// Asked for a lock that has not settled. Its further requests wait for that answer.
    awaits_lock: bool,
    finished: bool,
}

impl Peer {
    fn reply(&mut self, line: &str) {
        self.outgoing.extend_from_slice(line.as_bytes());
        self.outgoing.push(b'\n');
    }

    fn fail(&mut self, error: &str) {
        self.reply(&format!("{{\"ok\":false,\"error\":{}}}", json::quote(error)));
    }

    fn read(&mut self) -> std::io::Result<()> {
        let mut chunk = [0; READ_CHUNK];
        while !self.finished && self.incoming.len() <= MAX_REQUEST_BYTES {
            match self.stream.read(&mut chunk) {
                Ok(0) => self.finished = true,
                Ok(count) => self.incoming.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn write(&mut self) -> std::io::Result<()> {
        let mut written = 0;
        let result = loop {
            if written == self.outgoing.len() {
                break Ok(());
            }
            match self.stream.write(&self.outgoing[written..]) {
                Ok(0) => break Err(ErrorKind::WriteZero.into()),
                Ok(count) => written += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        self.outgoing.drain(..written);
        result
    }

    fn next_line(&mut self) -> Option<Vec<u8>> {
        let end = self.incoming.iter().position(|byte| *byte == b'\n')?;
        let mut line: Vec<u8> = self.incoming.drain(..=end).collect();
        line.pop();
        Some(line)
    }

    fn has_line(&self) -> bool {
        self.incoming.contains(&b'\n')
    }
}

fn listen(path: &Path) -> rustix::io::Result<UnixListener> {
    let address = SocketAddrUnix::new(path)?;
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    // Linux creates the socket file with the mode of the unbound socket, so it is never open to other users.
    rustix::fs::fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
    rustix::net::bind(&socket, &address)?;
    rustix::net::listen(&socket, MAX_CLIENTS as i32)?;
    Ok(UnixListener::from(socket))
}

/// The desktop's control socket: newline-delimited JSON for programs of the same user.
pub(super) struct Control {
    listener: UnixListener,
    path: PathBuf,
    peers: Vec<Peer>,
    /// Set after a failed accept, to leave the listener out of one poll instead of spinning on it.
    pub(super) resting: bool,
}

impl Control {
    /// Binds the socket with access for this user only. The caller must own the session name, so that a socket left at
    /// `path` can only be a dead session's.
    pub(super) fn bind(path: &Path) -> Result<Self, String> {
        let describe = |error: std::io::Error| format!("control socket {}: {error}", path.display());
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket()) {
            std::fs::remove_file(path).map_err(describe)?;
        }
        let listener = listen(path).map_err(|error| describe(error.into()))?;
        Ok(Control { listener, path: path.to_path_buf(), peers: Vec::new(), resting: false })
    }

    fn accept(&mut self) {
        self.resting = false;
        loop {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    if let Err(error) = stream.set_nonblocking(true) {
                        eprintln!("control client: {error}");
                        continue;
                    }
                    if self.peers.len() >= MAX_CLIENTS {
                        let refused = stream.write(b"{\"ok\":false,\"error\":\"too many control clients\"}\n");
                        eprintln!("TINYLAND_CONTROL_REFUSED told={}", refused.is_ok());
                        continue;
                    }
                    self.peers.push(Peer {
                        stream,
                        incoming: Vec::new(),
                        outgoing: Vec::new(),
                        subscribed: false,
                        seen: String::new(),
                        awaits_lock: false,
                        finished: false,
                    });
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    eprintln!("control accept: {error}");
                    self.resting = true;
                    return;
                }
            }
        }
    }

    pub(super) fn poll_fds(&self) -> Vec<PollFd<'_>> {
        let listener = (!self.resting).then(|| PollFd::new(&self.listener, PollFlags::IN));
        let peers = self.peers.iter().filter(|peer| !peer.awaits_lock || !peer.outgoing.is_empty()).map(|peer| {
            let interest = if peer.outgoing.is_empty() { PollFlags::IN } else { PollFlags::OUT };
            PollFd::new(&peer.stream, interest)
        });
        listener.into_iter().chain(peers).collect()
    }

    /// Whether a request is already buffered and can be answered without waiting for the socket.
    pub(super) fn busy(&self) -> bool {
        self.peers.iter().any(|peer| !peer.awaits_lock && peer.outgoing.is_empty() && peer.has_line())
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            eprintln!("control socket {}: {error}", self.path.display());
        }
    }
}

impl State {
    pub(super) fn control_poll_fds(&self) -> Vec<PollFd<'_>> {
        self.desktop.as_ref().and_then(|desktop| desktop.control.as_ref()).map_or_else(Vec::new, Control::poll_fds)
    }

    pub(super) fn control_wake(&self) -> Option<Duration> {
        let control = self.desktop.as_ref()?.control.as_ref()?;
        if control.busy() { return Some(Duration::ZERO); }
        control.resting.then_some(ACCEPT_RETRY)
    }

    /// Answers control requests. A client that does not read what it is sent
    /// holds up only itself: its next request and its next event wait until the last ones are gone.
    pub(super) fn service_control(&mut self) {
        let Some(mut control) = self.desktop.as_mut().and_then(|desktop| desktop.control.take()) else { return };
        control.accept();
        control.peers.retain_mut(|peer| match self.serve(peer) {
            Ok(keep) => keep,
            Err(error) => {
                eprintln!("control client: {error}");
                false
            }
        });
        if let Some(desktop) = &mut self.desktop {
            desktop.control = Some(control);
        }
    }

    /// Tells subscribers the state if it changed since they last heard. A slow reader skips what it missed.
    pub(super) fn publish_state(&mut self) {
        let waiting = |peer: &Peer| peer.subscribed && peer.outgoing.is_empty();
        let Some(control) = self.desktop.as_ref().and_then(|desktop| desktop.control.as_ref()) else { return };
        if !control.peers.iter().any(waiting) {
            return;
        }
        let state = self.describe_state();
        let Some(control) = self.desktop.as_mut().and_then(|desktop| desktop.control.as_mut()) else { return };
        control.peers.retain_mut(|peer| {
            if !waiting(peer) || peer.seen == state {
                return true;
            }
            peer.reply(&format!("{{\"event\":\"state\",\"state\":{state}}}"));
            peer.seen.clone_from(&state);
            peer.write().map_err(|error| eprintln!("control client: {error}")).is_ok()
        });
    }

    /// Answers the programs that wait for the session to be locked.
    pub(super) fn answer_lock(&mut self, result: Result<(), &str>) {
        let Some(control) = self.desktop.as_mut().and_then(|desktop| desktop.control.as_mut()) else { return };
        for peer in control.peers.iter_mut().filter(|peer| peer.awaits_lock) {
            peer.awaits_lock = false;
            match result {
                Ok(()) => peer.reply("{\"ok\":true}"),
                Err(error) => peer.fail(error),
            }
        }
    }

    fn serve(&mut self, peer: &mut Peer) -> std::io::Result<bool> {
        peer.write()?;
        if !peer.outgoing.is_empty() || peer.awaits_lock {
            return Ok(true);
        }
        peer.read()?;
        for _ in 0..MAX_REQUESTS_PER_TURN {
            let Some(line) = peer.next_line() else { break };
            if line.len() > MAX_REQUEST_BYTES {
                peer.fail("request too long");
                peer.finished = true;
                peer.incoming.clear();
                break;
            }
            match Request::parse(&line) {
                Ok(request) => self.answer(peer, request),
                Err(error) => peer.fail(&error),
            }
            peer.write()?;
            if !peer.outgoing.is_empty() || peer.awaits_lock {
                return Ok(true);
            }
        }
        if !peer.has_line() && peer.incoming.len() > MAX_REQUEST_BYTES {
            peer.fail("request too long");
            peer.finished = true;
            peer.incoming.clear();
        }
        peer.write()?;
        Ok(!peer.finished || !peer.outgoing.is_empty() || peer.has_line())
    }

    fn answer(&mut self, peer: &mut Peer, request: Request) {
        match request {
            Request::Run(action) => match self.run_action(&action) {
                Ok(()) if action == Action::Lock && !self.lock_settled() => peer.awaits_lock = true,
                Ok(()) => peer.reply("{\"ok\":true}"),
                Err(error) => peer.fail(&error),
            },
            Request::Notify(text) => match self.notify(text, Instant::now()) {
                Ok(()) => peer.reply("{\"ok\":true}"),
                Err(error) => peer.fail(&error),
            },
            #[cfg(feature = "cua-qualification")]
            Request::AllowAgents(grants) => match self.allow_agents(grants) {
                Ok(()) => peer.reply("{\"ok\":true}"),
                Err(error) => peer.fail(&error),
            },
            Request::State | Request::Subscribe => {
                let state = self.describe_state();
                peer.reply(&format!("{{\"ok\":true,\"state\":{state}}}"));
                if matches!(request, Request::Subscribe) {
                    peer.subscribed = true;
                    peer.seen = state;
                }
            }
        }
    }

    pub(super) fn describe_state(&self) -> String {
        let Some(desktop) = &self.desktop else { return "null".into() };
        let layout = &desktop.layout;
        let shown: Vec<_> = layout.visible().iter().map(|placement| placement.window).collect();
        let number = |window: Option<u64>| window.map_or("null".to_string(), |window| window.to_string());
        let mut workspaces = Vec::new();
        let mut windows = Vec::new();
        let tag = |index| if index == ALL { 0 } else { index + 1 };
        for index in 0..layout.count() {
            let view = layout.workspace(index);
            let ids: Vec<String> = view.windows.iter().map(u64::to_string).collect();
            workspaces.push(format!(
                "{{\"number\":{},\"layout\":\"{}\",\"master_percent\":{},\"master_count\":{},\"focused\":{},\"windows\":[{}]}}",
                index + 1, view.arrangement.name(), view.master_percent, view.master_count, number(view.focused), ids.join(","),
            ));
        }
        for placement in layout.placements() {
            let id = placement.window;
            let Some(top) = self.toplevel_of(id).and_then(|top| self.toplevels.get(&top)) else { continue };
            let at = self.shown(&placement, &top.surface);
            let mut window = String::new();
            let _ = write!(
                window,
                "{{\"id\":{id},\"app_id\":{},\"title\":{},\"workspace\":{},\"parent\":{}",
                json::quote(&top.managed.app_id), json::quote(&top.managed.title), tag(layout.workspace_of(id).unwrap()), number(layout.parent_of(id)),
            );
            let _ = write!(
                window,
                ",\"focused\":{},\"visible\":{},\"floating\":{},\"maximized\":{},\"fullscreen\":{}",
                layout.focus() == Some(id), shown.contains(&id), layout.is_floating(id), placement.kind == Kind::Maximized, placement.kind == Kind::Fullscreen,
            );
            let _ = write!(window, ",\"x\":{},\"y\":{},\"width\":{},\"height\":{}}}", at.x, at.y, at.width, at.height);
            windows.push(window);
        }
        #[cfg(feature = "cua-qualification")]
        let agents = format!(",\"agents\":{}", self.agents_json());
        #[cfg(not(feature = "cua-qualification"))]
        let agents = "";
        format!(
            "{{\"workspace\":{},\"focused\":{},\"output\":{{\"width\":{},\"height\":{}}},\"workspaces\":[{}],\"windows\":[{}],\"waiting_for_memory\":{},\"config_errors\":[{}],\"notification\":{},\"lock_error\":{}{agents},\"locked\":{}}}",
            tag(layout.visible_workspace()), number(layout.focus()), self.out_size.0, self.out_size.1, workspaces.join(","), windows.join(","), self.waiting_json(),
            desktop.config.problems.iter().map(|problem| json::quote(problem)).collect::<Vec<_>>().join(","),
            desktop.notification.as_ref().filter(|_| self.bar_shows()).map_or("null".to_string(), |shown| json::quote(&shown.text)),
            desktop.lock.as_ref().and_then(Lock::error).map_or("null".to_string(), json::quote), desktop.lock.as_ref().is_some_and(Lock::covers),
        )
    }
}
