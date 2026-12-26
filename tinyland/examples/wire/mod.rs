//! A raw Wayland client for the proofs that run inside a guest.

use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
use std::error::Error;
use std::io::{IoSlice, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

type Outcome<T> = Result<T, Box<dyn Error>>;

/// A Wayland connection of numbers: requests go out by object id, and events come back undecoded.
pub struct Wire {
    pub socket: UnixStream,
    next: u32,
}

pub fn text(value: &str) -> Vec<u32> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    let length = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    std::iter::once(length).chain(bytes.chunks_exact(4).map(|word| u32::from_ne_bytes([word[0], word[1], word[2], word[3]]))).collect()
}

impl Wire {
    pub fn connect(socket: &Path) -> Outcome<Self> {
        Ok(Self { socket: UnixStream::connect(socket)?, next: 2 })
    }

    pub fn id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    fn message(object: u32, opcode: u32, arguments: &[u32]) -> Vec<u8> {
        let header = [object, (8 + 4 * arguments.len() as u32) << 16 | opcode];
        header.iter().chain(arguments).flat_map(|word| word.to_ne_bytes()).collect()
    }

    pub fn send(&mut self, object: u32, opcode: u32, arguments: &[u32]) -> Outcome<()> {
        Ok(self.socket.write_all(&Self::message(object, opcode, arguments))?)
    }

    pub fn send_file(&mut self, object: u32, opcode: u32, arguments: &[u32], file: &impl AsFd) -> Outcome<()> {
        let bytes = Self::message(object, opcode, arguments);
        let files = [file.as_fd()];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        ancillary.push(SendAncillaryMessage::ScmRights(&files));
        let sent = sendmsg(&self.socket, &[IoSlice::new(&bytes)], &mut ancillary, SendFlags::empty())?;
        if sent == bytes.len() { Ok(()) } else { Err("a request was cut short".into()) }
    }

    pub fn receive(&mut self) -> Outcome<(u32, u32, Vec<u32>)> {
        let mut header = [0; 8];
        self.socket.read_exact(&mut header)?;
        let word = |bytes: &[u8]| u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let (object, second) = (word(&header), word(&header[4..]));
        let mut body = vec![0; (second >> 16) as usize - 8];
        self.socket.read_exact(&mut body)?;
        Ok((object, second & 0xffff, body.chunks_exact(4).map(word).collect()))
    }
}
