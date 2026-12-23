use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);
const MAX_ANSWER_BYTES: u64 = 16 * 1024;

fn quote(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' | '\\' => quoted.extend(['\\', character]),
            '\0'..='\x1f' => {
                let _ = write!(quoted, "\\u{:04x}", character as u32);
            }
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// Has Tinyland start a program, so that it belongs to the session and is refused while that is locked.
pub fn spawn(socket: &Path, command: &[String]) -> Result<(), String> {
    let words: Vec<String> = std::iter::once("spawn").chain(command.iter().map(String::as_str)).map(quote).collect();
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
    fn a_refusal_or_no_answer_is_an_error() {
        assert!(exchange("{\"ok\":false,\"error\":\"the session is locked\"}\n").0.unwrap_err().contains("the session is locked"));
        assert!(exchange("").0.is_err());
    }
}
