use super::State;
use crate::selection::{DragTarget, Offer};
use wayland_server::protocol::{wl_data_device_manager, wl_data_offer};
use wayland_server::Resource;

impl State {
    pub(super) fn drag_motion(&mut self, time: u32) {
        let Some(mut drag) = self.selection.drag.take() else { return };
        if drag.dropped { self.selection.drag = Some(drag); return; }
        if drag.icon.is_some() { self.pending_present = true; }
        let focus = self.surface_at(self.pointer.position.0, self.pointer.position.1);
        if drag.focus != focus {
            for target in drag.targets.drain(..) {
                if target.device.is_alive() { target.device.leave(); }
                self.selection.expire_offer(&target.offer.id());
            }
            drag.focus = focus.clone();
            if let Some(surface_id) = focus {
                if let Some(surface) = self.surfaces.get(&surface_id).map(|surface| surface.resource.clone()) {
                    if let Some(client) = surface.client() {
                        let devices: Vec<_> = self.selection.devices.values().filter(|device| device.client().as_ref() == Some(&client)).cloned().collect();
                        let serial = self.next_serial();
                        let (x, y) = self.local_position(&surface_id);
                        let Some(mime_types) = self.selection.sources.get(&drag.source.id()).map(|source| source.mime_types.clone()) else {
                            if drag.source.is_alive() && drag.source.version() >= 3 { drag.source.cancelled(); }
                            return;
                        };
                        let actions = if drag.source.version() < 3 { wl_data_device_manager::DndAction::Copy }
                            else if let Some(actions) = self.selection.actions.get(&drag.source.id()) { *actions }
                            else { if drag.source.is_alive() { drag.source.cancelled(); } return; };
                        for device in devices {
                            let offer_count = self.selection.offers.keys().filter(|id| self.dh.get_client((*id).clone()).is_ok_and(|owner| owner.id() == client.id())).count();
                            if offer_count >= super::MAX_DRAG_OFFERS_PER_CLIENT {
                                for target in drag.targets.drain(..) {
                                    if target.device.is_alive() { target.device.leave(); }
                                    self.selection.expire_offer(&target.offer.id());
                                }
                                super::display_error::post(&device, super::display_error::DisplayError::NoMemory, "too many drag offers");
                                if drag.source.is_alive() && drag.source.version() >= 3 { drag.source.cancelled(); }
                                return;
                            }
                            let offer = match client.create_resource::<wl_data_offer::WlDataOffer, (), State>(&self.dh, device.version(), ()) {
                                Ok(offer) => offer,
                                Err(_) => {
                                    for target in drag.targets.drain(..) {
                                        if target.device.is_alive() { target.device.leave(); }
                                        self.selection.expire_offer(&target.offer.id());
                                    }
                                    super::display_error::post(&device, super::display_error::DisplayError::NoMemory, "cannot allocate drag offer");
                                    if drag.source.is_alive() && drag.source.version() >= 3 { drag.source.cancelled(); }
                                    return;
                                }
                            };
                            device.data_offer(&offer);
                            for mime in &mime_types { offer.offer(mime.clone()); }
                            if offer.version() >= 3 { offer.source_actions(actions); }
                            self.selection.offers.insert(offer.id(), Offer::Client(drag.source.clone()));
                            device.enter(serial, &surface, x, y, Some(&offer));
                            let action = if offer.version() < 3 { wl_data_device_manager::DndAction::Copy } else { wl_data_device_manager::DndAction::empty() };
                            drag.targets.push(DragTarget { device, offer, serial, accepted: false, action });
                        }
                    }
                }
            }
        } else if let Some(surface_id) = focus {
            let (x, y) = self.local_position(&surface_id);
            for target in &drag.targets {
                if target.device.is_alive() { target.device.motion(time, x, y); }
            }
        }
        self.selection.drag = Some(drag);
    }

    pub(super) fn drag_drop(&mut self) {
        let Some(mut drag) = self.selection.drag.take() else { return };
        if drag.dropped { self.selection.drag = Some(drag); return; }
        if drag.icon.is_some() { self.pending_present = true; }
        let chosen = drag.targets.iter().position(|target| target.offer.version() < 3 || (target.accepted && !target.action.is_empty()));
        if let Some(index) = chosen {
            drag.targets[index].device.drop();
            if drag.source.version() >= 3 { drag.source.dnd_drop_performed(); }
            for (i, target) in drag.targets.iter().enumerate() {
                if i != index { self.selection.expire_offer(&target.offer.id()); }
                if target.device.is_alive() { target.device.leave(); }
            }
            let target = drag.targets.swap_remove(index);
            drag.targets.clear();
            drag.targets.push(target);
            drag.dropped = true;
            self.selection.drag = Some(drag);
        } else {
            for target in drag.targets {
                if target.device.is_alive() { target.device.leave(); }
                self.selection.expire_offer(&target.offer.id());
            }
            if drag.source.is_alive() && drag.source.version() >= 3 { drag.source.cancelled(); }
        }
    }

    pub(super) fn drag_cancel(&mut self) {
        if let Some(drag) = self.selection.drag.take() {
            if drag.icon.is_some() { self.pending_present = true; }
            for target in drag.targets {
                if !drag.dropped && target.device.is_alive() { target.device.leave(); }
                self.selection.expire_offer(&target.offer.id());
            }
            if drag.source.is_alive() && drag.source.version() >= 3 { drag.source.cancelled(); }
        }
    }
}
