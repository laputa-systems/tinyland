//! The memory that clients may fill with pixels.

use super::State;
use wayland_server::backend::{ClientId, ObjectId};

const MIB: usize = 1024 * 1024;

/// How many bytes of pixels one program and all of them may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelLimits {
    pub program: usize,
    pub total: usize,
}

impl PixelLimits {
    /// Used where nothing says that there is room for more.
    pub(super) const LEAST: Self = Self { program: 64 * MIB, total: 256 * MIB };

    /// 32 outputs full of pixels for all programs, and 8 for one, as far as a quarter of the machine's memory allows.
    pub(super) fn new((width, height): (u32, u32), memory: Option<usize>) -> Self {
        let Some(memory) = memory else { return Self::LEAST };
        let output = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        let total = output.saturating_mul(32).min(memory / 4).max(Self::LEAST.total);
        Self { program: output.saturating_mul(8).min(total / 2).max(Self::LEAST.program), total }
    }
}

pub(super) fn physical_memory() -> Option<usize> {
    mem_total(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

pub(super) fn mem_total(meminfo: &str) -> Option<usize> {
    let line = meminfo.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
    line.trim().strip_suffix("kB")?.trim_end().parse::<usize>().ok()?.checked_mul(1024)
}

/// Whether a picture fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Room {
    Enough,
    /// There was too much before, since the limits went down with the output. The client did nothing wrong.
    Shrunk,
    None,
}

impl State {
    /// Whether `client` may replace a picture of `old` bytes with one of `new`.
    pub(super) fn room(&self, client: Option<&ClientId>, new: usize, old: usize) -> Room {
        let more = new.saturating_sub(old);
        let Some(client) = client.filter(|_| more > 0) else { return Room::Enough };
        let limits = PixelLimits::new(self.out_size, self.memory);
        let same = self.same_program(client);
        let held: usize = self.client_bytes.iter().filter(|(other, _)| same(other)).map(|(_, bytes)| bytes).sum();
        if held > limits.program || self.total_bytes > limits.total {
            Room::Shrunk
        } else if held.saturating_add(more) > limits.program || self.total_bytes.saturating_add(more) > limits.total {
            Room::None
        } else {
            Room::Enough
        }
    }

    /// Goes on with what the surface shows, since its next picture was refused.
    pub(super) fn keep_old_picture(&mut self, surface: &ObjectId) {
        let Some(surface) = self.surfaces.get_mut(surface) else { return };
        // Once is enough: a client may try again with each frame.
        if !std::mem::replace(&mut surface.missed_buffer, true) {
            eprintln!("TINYLAND_PICTURE_REFUSED the limits for pixels went down and leave no room");
        }
    }

    /// Counts a picture of `new` bytes in place of one of `old`.
    pub(super) fn account(&mut self, client: Option<ClientId>, new: usize, old: usize) {
        let Some(client) = client else { return };
        if new > old {
            *self.client_bytes.entry(client).or_default() += new - old;
            self.total_bytes += new - old;
        } else if old > new {
            self.release_bytes(client, old - new);
        }
    }

    pub(super) fn release_bytes(&mut self, client: ClientId, bytes: usize) {
        if let Some(current) = self.client_bytes.get_mut(&client) {
            *current = current.saturating_sub(bytes);
            if *current == 0 {
                self.client_bytes.remove(&client);
            }
        }
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
    }
}
