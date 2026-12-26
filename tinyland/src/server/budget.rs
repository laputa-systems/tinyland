//! The memory that clients may fill with pixels.

use super::held::HeldCommit;
use super::program::Program;
use super::State;
use crate::json;
use std::time::{Duration, Instant};
use wayland_server::backend::{ClientId, ObjectId};

const MIB: usize = 1024 * 1024;

/// How many bytes of pixels one program and all of them may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelLimits {
    pub program: usize,
    pub total: usize,
}

fn bytes(width: u32, height: u32) -> usize {
    (width as usize).saturating_mul(height as usize).saturating_mul(4)
}

impl PixelLimits {
    /// Used where nothing says that there is room for more.
    pub(super) const LEAST: Self = Self { program: 64 * MIB, total: 256 * MIB };

    /// 32 outputs full of pixels for all programs, and 8 for one, as far as a quarter of the machine's memory allows.
    pub(super) fn new((width, height): (u32, u32), memory: Option<usize>) -> Self {
        let output = bytes(width, height);
        // One full window of the largest output has room even so.
        let Some(memory) = memory else { return Self { program: output.min(Self::LEAST.total / 2).max(Self::LEAST.program), ..Self::LEAST } };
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

/// How long a picture waits before the room that programs give back is kept for it.
pub(super) const OVERDUE: Duration = Duration::from_secs(10);

/// Whether a picture fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Room {
    Enough,
    /// The program has more than the limits allow since they went down with the output.
    Shrunk,
    /// Too little is left of what all programs share.
    Full,
    /// The program alone asks for too much.
    None,
}

impl State {
    fn program_bytes(&self, client: &ClientId) -> usize {
        let same = self.same_program(client);
        self.client_bytes.iter().filter(|(other, _)| same(other)).map(|(_, bytes)| bytes).sum()
    }

    /// Whether a surface may replace a picture of `old` bytes with one of `new`, which has waited since `since`.
    pub(super) fn room(&self, surface: &ObjectId, new: usize, old: usize, since: Option<Instant>) -> Room {
        let more = new.saturating_sub(old);
        let Some(client) = self.surface_client_id(surface).filter(|_| more > 0) else { return Room::Enough };
        let limits = PixelLimits::new(self.out_size, self.memory);
        let before = self.program_bytes(&client);
        let held = before.saturating_add(more);
        if before > limits.program || held > limits.program && since.is_some() { return Room::Shrunk; }
        if held > limits.program { return Room::None; }
        // The desktop needs its bar, which is small.
        if self.bar_area().is_some_and(|area| new <= 2 * bytes(area.width as u32, area.height as u32)) && self.is_bar_surface(surface) { return Room::Enough; }
        let free = limits.total.saturating_sub(self.total_bytes);
        if more > free { return Room::Full; }
        // Everyone may fill the output once.
        if held <= bytes(self.out_size.0, self.out_size.1) { return Room::Enough; }
        let now = Instant::now();
        let overdue = |since: Instant| now.saturating_duration_since(since) >= OVERDUE;
        let same = self.same_program(&client);
        let is_ahead = |(surface, commit): (&ObjectId, &HeldCommit)| {
            commit.waits.is_some_and(|wait| wait.shared && overdue(wait.since) && since.is_none_or(|since| wait.since < since))
                && !self.surface_client_id(surface).is_some_and(|client| same(&client))
        };
        if self.held_commits.iter().any(is_ahead) { return Room::Full; }
        // A large program leaves as much free as it has, so that it can't take what others still need.
        if held <= free - more || since.is_some_and(overdue) { Room::Enough } else { Room::Full }
    }

    /// The programs with a commit that waits for room.
    fn programs_that_wait(&self) -> Vec<(ClientId, Option<Program>)> {
        let mut programs: Vec<(ClientId, Option<Program>)> = Vec::new();
        for (surface, commit) in &self.held_commits {
            let Some(client) = commit.waits.and_then(|_| self.surface_client_id(surface)) else { continue };
            if !programs.iter().any(|(other, _)| self.same_program(&client)(other)) {
                let program = self.program(&client);
                programs.push((client, program));
            }
        }
        programs.sort_by_key(|(_, program)| program.as_ref().map(|program| program.pid));
        programs
    }

    /// Says in the log which programs began to wait for room and which no longer do.
    pub(super) fn note_waiting(&mut self) {
        if self.held_commits.is_empty() && self.waiting.is_empty() { return; }
        let waiting = self.programs_that_wait();
        let same = |a: &(ClientId, Option<Program>), b: &(ClientId, Option<Program>)| match (&a.1, &b.1) {
            (Some(a), Some(b)) => a.pid == b.pid,
            (None, None) => a.0 == b.0,
            _ => false,
        };
        let name = |program: &Option<Program>| program.as_ref().map_or("program unknown".to_string(), Program::to_string);
        for program in waiting.iter().filter(|program| !self.waiting.iter().any(|other| same(program, other))) {
            eprintln!("TINYLAND_WAITS_FOR_MEMORY {} used={} for all", name(&program.1), self.total_bytes);
        }
        for program in self.waiting.iter().filter(|program| !waiting.iter().any(|other| same(program, other))) {
            eprintln!("TINYLAND_WAIT_OVER {}", name(&program.1));
        }
        self.waiting = waiting;
    }

    pub(super) fn waiting_json(&self) -> String {
        let programs: Vec<_> = self.waiting.iter().map(|(_, program)| match program {
            Some(program) => format!("{{\"program\":{},\"pid\":{}}}", json::quote(&program.name), program.pid),
            None => "{\"program\":null,\"pid\":null}".to_string(),
        }).collect();
        format!("[{}]", programs.join(","))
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
