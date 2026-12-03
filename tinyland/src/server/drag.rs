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
                if let Some(offer) = target.offer { self.selection.expire_offer(&offer.id()); }
            }
            drag.focus = focus.clone();
            if let Some(surface_id) = focus {
                if let Some(surface) = self.surfaces.get(&surface_id).map(|surface| surface.resource.clone()) {
                    if let Some(client) = surface.client() {
                        if drag.source.is_none() && !self.dh.get_client(drag.origin.clone()).is_ok_and(|owner| owner.id() == client.id()) {
                            self.selection.drag = Some(drag);
                            return;
                        }
                        let devices: Vec<_> = self.selection.devices.values().filter(|device| device.client().as_ref() == Some(&client)).cloned().collect();
                        let serial = self.next_serial();
                        let (x, y) = self.local_position(&surface_id);
                        let Some(source) = drag.source.as_ref() else {
                            for device in devices {
                                device.enter(serial, &surface, x, y, None);
                                drag.targets.push(DragTarget { device, offer: None, serial, accepted: true, action: wl_data_device_manager::DndAction::empty() });
                            }
                            self.selection.drag = Some(drag);
                            return;
                        };
                        let Some(mime_types) = self.selection.sources.get(&source.id()).map(|source| source.mime_types.clone()) else {
                            if source.is_alive() && source.version() >= 3 { source.cancelled(); }
                            return;
                        };
                        let actions = if source.version() < 3 { wl_data_device_manager::DndAction::Copy }
                            else if let Some(actions) = self.selection.actions.get(&source.id()) { *actions }
                            else { if source.is_alive() { source.cancelled(); } return; };
                        for device in devices {
                            let offer_count = self.selection.offers.keys().filter(|id| self.dh.get_client((*id).clone()).is_ok_and(|owner| owner.id() == client.id())).count();
                            if offer_count >= super::MAX_DRAG_OFFERS_PER_CLIENT {
                                for target in drag.targets.drain(..) {
                                    if target.device.is_alive() { target.device.leave(); }
                                    if let Some(offer) = target.offer { self.selection.expire_offer(&offer.id()); }
                                }
                                super::display_error::post(&device, super::display_error::DisplayError::NoMemory, "too many drag offers");
                                if source.is_alive() && source.version() >= 3 { source.cancelled(); }
                                return;
                            }
                            let offer = match client.create_resource::<wl_data_offer::WlDataOffer, (), State>(&self.dh, device.version(), ()) {
                                Ok(offer) => offer,
                                Err(_) => {
                                    for target in drag.targets.drain(..) {
                                        if target.device.is_alive() { target.device.leave(); }
                                        if let Some(offer) = target.offer { self.selection.expire_offer(&offer.id()); }
                                    }
                                    super::display_error::post(&device, super::display_error::DisplayError::NoMemory, "cannot allocate drag offer");
                                    if source.is_alive() && source.version() >= 3 { source.cancelled(); }
                                    return;
                                }
                            };
                            device.data_offer(&offer);
                            for mime in &mime_types { offer.offer(mime.clone()); }
                            if offer.version() >= 3 { offer.source_actions(actions); }
                            self.selection.offers.insert(offer.id(), Offer::Client(source.clone()));
                            device.enter(serial, &surface, x, y, Some(&offer));
                            let action = if offer.version() < 3 { wl_data_device_manager::DndAction::Copy } else { wl_data_device_manager::DndAction::empty() };
                            drag.targets.push(DragTarget { device, offer: Some(offer), serial, accepted: false, action });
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
        if drag.source.is_none() {
            for target in drag.targets {
                if target.device.is_alive() { target.device.drop(); target.device.leave(); }
            }
            return;
        }
        let Some(source) = drag.source.as_ref() else { return };
        let chosen = drag.targets.iter().position(|target| target.offer.as_ref().is_some_and(|offer| offer.version() < 3 || (target.accepted && !target.action.is_empty())));
        if let Some(index) = chosen {
            drag.targets[index].device.drop();
            if source.version() >= 3 { source.dnd_drop_performed(); }
            for (i, target) in drag.targets.iter().enumerate() {
                if i != index { if let Some(offer) = &target.offer { self.selection.expire_offer(&offer.id()); } }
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
                if let Some(offer) = target.offer { self.selection.expire_offer(&offer.id()); }
            }
            if source.is_alive() && source.version() >= 3 { source.cancelled(); }
        }
    }

    pub(super) fn drag_cancel(&mut self) {
        if let Some(drag) = self.selection.drag.take() {
            if drag.icon.is_some() { self.pending_present = true; }
            for target in drag.targets {
                if !drag.dropped && target.device.is_alive() { target.device.leave(); }
                if let Some(offer) = target.offer { self.selection.expire_offer(&offer.id()); }
            }
            if let Some(source) = drag.source { if source.is_alive() && source.version() >= 3 { source.cancelled(); } }
        }
    }
}
