//! An input device made from a regular file, for tests where no evdev device can be had.

use super::{InputEvent, Motion, PointerFrame, Touchpads};
use std::fs::File;
use std::io::{Error, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::time::SystemTime;

pub(crate) struct FakeDevice {
    pub(super) file: File,
    pub(super) keyboard: bool,
    pub(super) pointer: bool,
    /// What the lights were told to show, in order.
    pub(crate) lights: Vec<super::Lights>,
    pub(crate) restored: usize,
}

impl FakeDevice {
    /// The file's first line says what it is. Lines added later are events: a key code to press, or `move`.
    pub(crate) fn open(fd: OwnedFd, origin: &str, _: Touchpads) -> Result<Option<super::InputDevice>, String> {
        let mut file = File::from(fd);
        let mut kind = String::new();
        file.read_to_string(&mut kind).map_err(|error| format!("{origin}: {error}"))?;
        let (keyboard, pointer) = match kind.trim() {
            "keyboard" => (true, false),
            "mouse" => (false, true),
            "lid switch" => return Ok(None),
            other => return Err(format!("input {origin} is a {other:?}")),
        };
        Ok(Some(super::InputDevice::Fake(Self { file, keyboard, pointer, lights: Vec::new(), restored: 0 })))
    }

    /// Fails like an unplugged device once the file is deleted.
    pub(super) fn read(&mut self) -> Result<Vec<(SystemTime, InputEvent)>, Error> {
        if self.file.metadata()?.nlink() == 0 {
            return Err(Error::from_raw_os_error(rustix::io::Errno::NODEV.raw_os_error()));
        }
        let mut lines = String::new();
        self.file.read_to_string(&mut lines)?;
        let event = |line: &str| match line.parse() {
            Ok(code) => InputEvent::Key { code, down: true },
            Err(_) => InputEvent::Pointer(PointerFrame { motion: Some(Motion::Relative { dx: 1.0, dy: 0.0 }), ..Default::default() }),
        };
        Ok(lines.lines().map(|line| (SystemTime::UNIX_EPOCH, event(line))).collect())
    }
}
