//! Commits whose picture can't be read yet: a fence of its buffer is not done, or there is no room for it.
//!
//! Only the one commit waits. Its surface goes on with what it shows, its buffer stays with us, and every other request
//! of its client is served, so that a program can always give memory back.

use super::budget::{Room, OVERDUE};
use super::{display_error, Damage, State, SurfaceUpdate};
use crate::dmabuf::{DmabufBufferData, ReadError};
use crate::shm::{self, ShmBufferData, SurfacePixels};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::{wl_buffer, wl_callback, wl_shm};
use wayland_server::Resource;

/// What a buffer holds, wherever that lies.
#[derive(Clone)]
pub(super) enum Picture {
    Shared(ShmBufferData),
    Dmabuf(DmabufBufferData),
}

impl Picture {
    /// The bytes of its pixels, unless they are too many to count.
    pub(super) fn bytes(&self) -> Option<usize> {
        let (width, height) = match self {
            Self::Shared(data) => (data.width, data.height),
            Self::Dmabuf(data) => (data.width, data.height),
        };
        (width as usize).checked_mul(height as usize)?.checked_mul(4)
    }

    pub(super) fn file(&self) -> &Arc<std::fs::File> {
        match self {
            Self::Shared(data) => &data.file,
            Self::Dmabuf(data) => &data.file,
        }
    }

    /// Asks for whatever has to happen before it can be read, and returns whether it can be read now.
    fn start(&self) -> Result<bool, ReadError> {
        let Self::Dmabuf(data) = self else { return Ok(true) };
        data.start_read().and_then(|()| data.fence_ready()).map_err(|error| ReadError::Failed(format!("fence error: {error}")))
    }

    fn ready(&self) -> Result<bool, ReadError> {
        let Self::Dmabuf(data) = self else { return Ok(true) };
        data.fence_ready().map_err(|error| ReadError::Failed(format!("fence poll error: {error}")))
    }

    fn same_shape(&self, pixels: &SurfacePixels) -> bool {
        let (width, height, format) = match self {
            Self::Shared(data) => (data.width, data.height, data.format),
            Self::Dmabuf(data) => (data.width, data.height, data.format),
        };
        (pixels.width, pixels.height, pixels.format) == (width as u32, height as u32, format)
    }

    fn read_rows(&self, require_sync: bool) -> Result<SurfacePixels, ReadError> {
        match self {
            Self::Shared(data) => shm::read_rows(data).map_err(ReadError::Failed),
            Self::Dmabuf(data) => data.read_rows(require_sync),
        }
    }

    fn read_rects(&self, pixels: &mut SurfacePixels, damage: &Damage, require_sync: bool) -> Result<(), ReadError> {
        match self {
            Self::Shared(data) => shm::read_rects(data, pixels, damage.rects()).map_err(ReadError::Failed),
            Self::Dmabuf(data) => data.read_rects(pixels, damage.rects(), require_sync),
        }
    }
}

/// Where a commit counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// On the surface itself.
    Shown,
    /// With the next commit of its parent.
    Cached,
    /// With a commit of its parent that is held.
    Aside,
}

pub(super) struct HeldCommit {
    pub buffer: wl_buffer::WlBuffer,
    pub picture: Picture,
    pub damage: Damage,
    pub callbacks: Vec<wl_callback::WlCallback>,
    pub input_region: Option<Option<crate::surface::Region>>,
    pub pending_stacking: Option<Vec<ObjectId>>,
    /// It counts as soon as its picture is there: its surface has no parent to wait for, or the parent's state came after it.
    pub released: bool,
    /// A commit of the parent came after it, and is held itself.
    pub aside: bool,
    /// A fence of the buffer is still to come.
    pub fenced: bool,
    pub waits: Option<Wait>,
}

/// There has been no room for a commit, or for one that it replaced.
#[derive(Clone, Copy, Debug)]
pub(super) struct Wait {
    pub since: Instant,
    /// Other programs have the room, and not its own.
    pub shared: bool,
}

impl HeldCommit {
    /// Gives the buffer back for the client to draw in.
    pub(super) fn give_back(&self) {
        if self.buffer.is_alive() { self.buffer.release(); }
    }
}

/// What came of a commit with a picture.
enum Taken {
    /// The surface has the new picture, and where it differs from the last.
    Picture(SurfacePixels, Damage),
    /// The picture can't be read, and the rest of the commit counts.
    Nothing,
    /// To be tried again later.
    Held { fenced: bool, waits: Option<Wait> },
    /// The client was told of an error that ends its connection.
    Refused,
}

impl State {
    /// Takes the picture of a new commit, or holds the commit.
    pub(super) fn commit_picture(&mut self, surface: &ObjectId, commit: HeldCommit) {
        let ready = commit.picture.start();
        self.take_commit(surface, commit, ready);
    }

    /// Takes the commits whose fences are done and for which there is room now, those that have waited longest first.
    pub(crate) fn service_held_commits(&mut self) {
        if !self.held_commits.is_empty() {
            let mut held: Vec<_> = self.held_commits.iter().map(|(surface, commit)| (commit.waits.map(|wait| wait.since), surface.clone())).collect();
            held.sort_by_key(|(since, _)| (since.is_none(), *since));
            for (_, surface) in held {
                let Some(ready) = self.held_commits.get(&surface).map(|commit| commit.picture.ready()) else { continue };
                if matches!(ready, Ok(false)) { continue; }
                // Left from a time when the surface waited for its parent, and older than this commit.
                if !self.synchronized(&surface) { self.apply_waiting(&surface); }
                let Some(commit) = self.held_commits.remove(&surface) else { continue };
                if !self.surfaces.contains_key(&surface) {
                    commit.give_back();
                    continue;
                }
                self.take_commit(&surface, commit, ready);
            }
        }
        self.note_waiting();
    }

    fn take_commit(&mut self, surface: &ObjectId, mut commit: HeldCommit, ready: Result<bool, ReadError>) {
        let place = if commit.released { Place::Shown } else if commit.aside { Place::Aside } else { Place::Cached };
        let (pixels, damage) = match self.take_picture(surface, &mut commit, place, ready) {
            Taken::Refused => return,
            Taken::Held { fenced, waits } => {
                self.held_commits.insert(surface.clone(), HeldCommit { fenced, waits, ..commit });
                return;
            }
            Taken::Picture(pixels, damage) => (Some(Some(pixels)), damage),
            Taken::Nothing => (None, commit.damage.clone()),
        };
        commit.give_back();
        let update = SurfaceUpdate { pixels, damage, callbacks: commit.callbacks, input_region: commit.input_region };
        self.finish_surface_commit(surface, update, commit.pending_stacking, place);
    }

    fn take_picture(&mut self, surface: &ObjectId, commit: &mut HeldCommit, place: Place, ready: Result<bool, ReadError>) -> Taken {
        let old_bytes = self.bytes_at(surface, place);
        let since = commit.waits.map(|wait| wait.since);
        let room = match (&ready, commit.picture.bytes()) {
            (Err(_), _) => Room::Enough,
            (_, Some(bytes)) => self.room(surface, bytes, old_bytes, since),
            (_, None) => Room::None,
        };
        let wait = |shared| Some(Wait { since: since.unwrap_or_else(Instant::now), shared });
        let read = match (room, ready) {
            (Room::None, _) => {
                display_error::post(&self.surfaces[surface].resource, display_error::DisplayError::NoMemory, "program exceeds memory budget");
                return Taken::Refused;
            }
            (_, Err(error)) => Err((error, std::mem::take(&mut commit.damage))),
            (_, Ok(false)) => return Taken::Held { fenced: true, waits: commit.waits },
            (Room::Shrunk, _) => return Taken::Held { fenced: false, waits: wait(false) },
            (Room::Full, _) => return Taken::Held { fenced: false, waits: wait(true) },
            (Room::Enough, Ok(true)) => self.read_picture(surface, &commit.picture, std::mem::take(&mut commit.damage), place),
        };
        match read {
            Ok((pixels, damage)) => {
                self.account(self.surface_client_id(surface), pixels.bytes.len(), old_bytes);
                Taken::Picture(pixels, damage)
            }
            Err((ReadError::Pending, damage)) => {
                commit.damage = damage;
                Taken::Held { fenced: true, waits: commit.waits }
            }
            Err((ReadError::Failed(error), damage)) => {
                commit.damage = damage;
                if matches!(commit.picture, Picture::Shared(_)) && commit.buffer.is_alive() {
                    commit.buffer.post_error(wl_shm::Error::InvalidFd as u32, error);
                    return Taken::Refused;
                }
                eprintln!("TINYLAND_DMABUF_IMPORT_FAILED {error}");
                self.surfaces.get_mut(surface).unwrap().missed_buffer = true;
                Taken::Nothing
            }
        }
    }

    /// Reads the picture where it is damaged, if the last one can take that in, and otherwise all of it.
    fn read_picture(&mut self, id: &ObjectId, picture: &Picture, damage: Damage, place: Place) -> Result<(SurfacePixels, Damage), (ReadError, Damage)> {
        let surface = self.surfaces.get_mut(id).unwrap();
        let base = if damage.is_full() || damage.rects().is_empty() || surface.unscaled_damage_unknown || surface.missed_buffer {
            None
        } else if place != Place::Shown {
            // The picture that this one replaces, or else the newest one below it.
            let (slot, below) = match place {
                Place::Aside => (surface.aside.picture_mut(), None),
                _ => (surface.cached.picture_mut(), surface.aside.picture()),
            };
            match (slot, below) {
                (Some(slot), _) => slot.take_if(|pixels| picture.same_shape(pixels)).map(|pixels| (pixels, true)),
                (None, Some(below)) => below.as_ref().filter(|pixels| picture.same_shape(pixels)).cloned().map(|pixels| (pixels, false)),
                (None, None) => surface.pixels.as_ref().filter(|pixels| picture.same_shape(pixels)).cloned().map(|pixels| (pixels, false)),
            }
        } else {
            surface.pixels.take_if(|pixels| picture.same_shape(pixels)).map(|pixels| (pixels, true))
        };
        let Some((mut pixels, taken)) = base else {
            return match picture.read_rows(self.dmabuf_require_sync) {
                Ok(pixels) => {
                    surface.missed_buffer = false;
                    Ok((pixels, Damage::full()))
                }
                Err(error) => Err((error, damage)),
            };
        };
        match picture.read_rects(&mut pixels, &damage, self.dmabuf_require_sync) {
            Ok(()) => Ok((pixels, damage)),
            Err(error) => {
                if taken {
                    let slot = match place {
                        Place::Shown => None,
                        Place::Cached => surface.cached.picture_mut(),
                        Place::Aside => surface.aside.picture_mut(),
                    };
                    *slot.unwrap_or(&mut surface.pixels) = Some(pixels);
                }
                Err((error, damage))
            }
        }
    }

    /// When the room that programs give back is next kept for a commit that has waited long enough.
    pub(super) fn held_commit_wake(&self, now: Instant) -> Option<Duration> {
        self.held_commits.values().filter_map(|commit| (commit.waits?.since + OVERDUE).checked_duration_since(now)).filter(|left| !left.is_zero()).min()
    }

    /// The fences that commits wait for. One that waits for room is tried when something has happened.
    pub(crate) fn held_commit_poll_fds(&self) -> Vec<rustix::event::PollFd<'_>> {
        self.held_commits.values().filter(|commit| commit.fenced).filter_map(|commit| match &commit.picture {
            Picture::Dmabuf(data) => Some(rustix::event::PollFd::new(data.fence_file(), rustix::event::PollFlags::IN)),
            Picture::Shared(_) => None,
        }).collect()
    }
}
