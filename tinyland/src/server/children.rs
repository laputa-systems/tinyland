use std::ffi::OsString;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TERMINATION_GRACE: Duration = Duration::from_secs(1);

/// The programs a desktop started. They may exit at any time, and end with the session.
pub(super) struct Children {
    environment: Vec<(&'static str, OsString)>,
    running: Vec<Child>,
}

impl Children {
    pub(super) fn new(environment: Vec<(&'static str, OsString)>) -> Self {
        Children { environment, running: Vec::new() }
    }

    pub(super) fn spawn<Word: AsRef<std::ffi::OsStr>>(&mut self, command: &[Word]) -> Result<(), String> {
        let (program, arguments) = command.split_first().ok_or("missing command")?;
        let child = Command::new(program)
            .args(arguments)
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("spawn {}: {error}", program.as_ref().to_string_lossy()))?;
        super::program::restore_descriptor_limit(&child);
        eprintln!("TINYLAND_SPAWNED pid={} program={:?}", child.id(), program.as_ref());
        self.running.push(child);
        Ok(())
    }

    /// Takes over a program that did not finish in time. It may run as another user and refuse to be killed.
    pub(super) fn abandon(&mut self, mut child: Child) {
        if let Err(error) = child.kill() {
            eprintln!("kill {}: {error}", child.id());
        }
        self.running.push(child);
    }

    pub(super) fn reap(&mut self) {
        self.running.retain_mut(|child| match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                eprintln!("TINYLAND_CHILD_EXIT pid={} status={status}", child.id());
                false
            }
            Err(error) => {
                eprintln!("wait for {}: {error}", child.id());
                false
            }
        });
    }

    #[cfg(test)]
    pub(super) fn running(&self) -> usize {
        self.running.len()
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        for child in &self.running {
            if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                if let Err(error) = rustix::process::kill_process(pid, rustix::process::Signal::TERM) {
                    eprintln!("terminate {}: {error}", child.id());
                }
            }
        }
        let deadline = Instant::now() + TERMINATION_GRACE;
        loop {
            self.reap();
            if self.running.is_empty() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for child in &mut self.running {
            if let Err(error) = child.kill() {
                eprintln!("kill {}: {error}", child.id());
                continue;
            }
            if let Err(error) = child.wait() {
                eprintln!("wait for {}: {error}", child.id());
            }
        }
    }
}
