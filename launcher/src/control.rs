use crate::json::{self, Value};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);
const MAX_ANSWER_BYTES: u64 = 16 * 1024;
const MAX_STATE_BYTES: usize = 4 * 1024 * 1024;

/// Has Tinyland start a program, so that it belongs to the session and is refused while that is locked.
pub fn spawn(socket: &Path, command: &[String]) -> Result<(), String> {
    let words: Vec<String> = std::iter::once("spawn").chain(command.iter().map(String::as_str)).map(json::quote).collect();
    let describe = |error: std::io::Error| format!("{}: {error}", socket.display());
    let mut stream = UnixStream::connect(socket).map_err(describe)?;
    stream.set_read_timeout(Some(PATIENCE)).map_err(describe)?;
    stream.set_write_timeout(Some(PATIENCE)).map_err(describe)?;
    stream.write_all(format!("{{\"request\":\"run\",\"action\":[{}]}}\n", words.join(",")).as_bytes()).map_err(describe)?;
    let mut answer = String::new();
    BufReader::new(stream.take(MAX_ANSWER_BYTES)).read_line(&mut answer).map_err(describe)?;
    if answer.starts_with("{\"ok\":true") {
        return Ok(());
    }
    Err(format!("Tinyland answered {:?}", answer.trim_end()))
}

/// The state of the desktop, each time it changes.
pub struct Subscription {
    stream: UnixStream,
    incoming: Vec<u8>,
}

impl Subscription {
    pub fn new(socket: &Path) -> Result<Self, String> {
        let describe = |error: std::io::Error| format!("{}: {error}", socket.display());
        let mut stream = UnixStream::connect(socket).map_err(describe)?;
        stream.set_write_timeout(Some(PATIENCE)).map_err(describe)?;
        stream.write_all(b"{\"request\":\"subscribe\"}\n").map_err(describe)?;
        stream.set_nonblocking(true).map_err(describe)?;
        Ok(Subscription { stream, incoming: Vec::new() })
    }

    /// Takes what has arrived and returns the latest complete state in it.
    pub fn latest(&mut self) -> Result<Option<Value>, String> {
        let mut chunk = [0; 16 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err("Tinyland closed the control socket".into()),
                Ok(count) => self.incoming.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(format!("read the control socket: {error}")),
            }
            if self.incoming.len() > MAX_STATE_BYTES {
                return Err("Tinyland sent too long a state".into());
            }
        }
        let Some(end) = self.incoming.iter().rposition(|byte| *byte == b'\n') else { return Ok(None) };
        let start = self.incoming[..end].iter().rposition(|byte| *byte == b'\n').map_or(0, |before| before + 1);
        let line = String::from_utf8_lossy(&self.incoming[start..end]).into_owned();
        self.incoming.drain(..=end);
        let answer = json::parse(&line).map_err(|error| format!("Tinyland sent a state that is not JSON: {error}"))?;
        answer.get("state").cloned().map(Some).ok_or(format!("Tinyland answered {line:?}"))
    }
}

impl AsFd for Subscription {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn exchange(answer: &'static str) -> (Result<(), String>, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut request).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            request
        });
        let result = spawn(&path, &["/opt/a b".into(), "say \"\\\"\t".into()]);
        (result, server.join().unwrap())
    }

    #[test]
    fn a_program_is_started_through_the_control_socket() {
        let (result, request) = exchange("{\"ok\":true}\n");
        assert_eq!(result, Ok(()));
        assert_eq!(request, "{\"request\":\"run\",\"action\":[\"spawn\",\"/opt/a b\",\"say \\\"\\\\\\\"\\u0009\"]}\n");
    }

    #[test]
    fn a_subscriber_gets_the_latest_whole_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control");
        let listener = UnixListener::bind(&path).unwrap();
        let mut desk = Subscription::new(&path).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut request).unwrap();
        assert_eq!(request, "{\"request\":\"subscribe\"}\n");
        assert_eq!(desk.latest(), Ok(None));
        stream.write_all(b"{\"ok\":true,\"state\":1}\n{\"event\":\"state\",\"state\":2}\n{\"event\":\"state\",\"sta").unwrap();
        assert_eq!(desk.latest(), Ok(Some(Value::Number(2.0))));
        assert_eq!(desk.latest(), Ok(None));
        stream.write_all(b"te\":3}\n").unwrap();
        assert_eq!(desk.latest(), Ok(Some(Value::Number(3.0))));
        stream.write_all(b"{\"ok\":false,\"error\":\"too many control clients\"}\n").unwrap();
        assert!(desk.latest().unwrap_err().contains("too many control clients"));
        drop(stream);
        assert!(desk.latest().is_err());
    }

    #[test]
    fn a_refusal_or_no_answer_is_an_error() {
        assert!(exchange("{\"ok\":false,\"error\":\"the session is locked\"}\n").0.unwrap_err().contains("the session is locked"));
        assert!(exchange("").0.is_err());
    }
}
