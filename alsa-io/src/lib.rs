//! Reads the simple controls of an ALSA card and waits for their changes, through the kernel's control device.
//!
//! Keeps the `unsafe` ioctls out of the programs that show a volume.

use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[cfg(not(target_pointer_width = "64"))]
compile_error!("the layouts below are those of 64-bit kernels");

// <sound/asound.h>: struct snd_ctl_elem_id, _info and _value, and struct snd_ctl_event.
const ID_INTERFACE: usize = 4;
const ID_NAME: usize = 16;
const ID_NAME_BYTES: usize = 44;
const INTERFACE_MIXER: i32 = 2;
const INFO_TYPE: usize = 64;
const INFO_MIN: usize = 80;
const INFO_MAX: usize = 88;
const VALUE_FIRST: usize = 72;
const EVENT_BYTES: usize = 72;
const TYPE_BOOLEAN: i32 = 1;
const TYPE_INTEGER: i32 = 2;

type Info = Block<272>;
type Value = Block<1224>;

const SUBSCRIBE_EVENTS: Opcode = opcode::read_write::<i32>(b'U', 0x16);
const ELEM_INFO: Opcode = opcode::read_write::<Info>(b'U', 0x11);
const ELEM_READ: Opcode = opcode::read_write::<Value>(b'U', 0x12);

/// A kernel structure of N bytes. Every bit pattern is valid, and N is a multiple of its alignment.
#[repr(C, align(8))]
struct Block<const N: usize>([u8; N]);

impl<const N: usize> Block<N> {
    fn naming(control: &str) -> io::Result<Self> {
        if control.is_empty() || control.len() >= ID_NAME_BYTES {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut block = Block([0; N]);
        block.0[ID_INTERFACE..][..4].copy_from_slice(&INTERFACE_MIXER.to_ne_bytes());
        block.0[ID_NAME..][..control.len()].copy_from_slice(control.as_bytes());
        Ok(block)
    }

    fn int(&self, at: usize) -> i32 {
        i32::from_ne_bytes(std::array::from_fn(|index| self.0[at + index]))
    }

    fn long(&self, at: usize) -> i64 {
        i64::from_ne_bytes(std::array::from_fn(|index| self.0[at + index]))
    }
}

/// The value of a control's first channel, and its range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub value: i64,
    pub min: i64,
    pub max: i64,
}

/// A card's control device, such as `/dev/snd/controlC0`, that reports changes.
pub struct Mixer(File);

impl Mixer {
    pub fn open(path: &Path) -> io::Result<Self> {
        let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOCTTY;
        let device = OpenOptions::new().read(true).custom_flags(flags.bits() as i32).open(path)?;
        let mut subscribe = 1i32;
        // SAFETY: SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS reads and writes one int.
        unsafe { ioctl(&device, Updater::<SUBSCRIBE_EVENTS, i32>::new(&mut subscribe)) }?;
        Ok(Mixer(device))
    }

    /// Reads an integer or boolean mixer control by its full name, such as `Master Playback Volume`.
    pub fn read(&self, control: &str) -> io::Result<Level> {
        let mut info = Info::naming(control)?;
        // SAFETY: SNDRV_CTL_IOCTL_ELEM_INFO reads and writes one struct snd_ctl_elem_info, which has the size of `Info`.
        unsafe { ioctl(&self.0, Updater::<ELEM_INFO, Info>::new(&mut info)) }?;
        if ![TYPE_BOOLEAN, TYPE_INTEGER].contains(&info.int(INFO_TYPE)) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut value = Value::naming(control)?;
        // SAFETY: SNDRV_CTL_IOCTL_ELEM_READ reads and writes one struct snd_ctl_elem_value, which has the size of `Value`.
        // Its values lie in the structure itself, since the `indirect` bit is zero.
        unsafe { ioctl(&self.0, Updater::<ELEM_READ, Value>::new(&mut value)) }?;
        Ok(Level { value: value.long(VALUE_FIRST), min: info.long(INFO_MIN), max: info.long(INFO_MAX) })
    }

    /// Takes all reported changes, so that the device is readable again only after the next one.
    pub fn take_changes(&mut self) -> io::Result<()> {
        let mut events = [0; EVENT_BYTES * 16];
        loop {
            match self.0.read(&mut events) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

impl AsFd for Mixer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_requests_are_those_of_the_kernel_header() {
        assert_eq!((SUBSCRIBE_EVENTS, ELEM_INFO, ELEM_READ), (0xc004_5516, 0xc110_5511, 0xc4c8_5512));
    }

    #[test]
    fn a_control_is_named_as_the_kernel_reads_it() {
        let block = Value::naming("Master").unwrap();
        assert_eq!((block.int(4), &block.0[16..23]), (2, &b"Master\0"[..]));
        assert!(Value::naming("").is_err() && Value::naming(&"x".repeat(44)).is_err());
    }

    #[test]
    fn a_device_that_is_not_a_card_is_an_error() {
        assert!(Mixer::open(Path::new("/dev/null")).is_err());
        assert!(Mixer::open(Path::new("/nonexistent")).is_err());
    }
}
