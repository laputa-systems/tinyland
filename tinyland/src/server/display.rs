//! What a session does when its display goes away, comes back or gets another size.

use super::{now_ms, State};
use wayland_server::protocol::wl_output;
use wayland_server::Resource;

impl State {
    /// Nothing is shown from now on. Windows, their clients and the inputs stay.
    pub(super) fn display_lost(&mut self) {
        self.dark = true;
        self.lock_covers();
    }

    /// Shows everything on a display that was just opened.
    pub(super) fn show_on(&mut self, size: (u32, u32)) {
        self.dark = false;
        self.pending_present = true;
        if size == self.out_size { return; }
        // Qt takes a new size only in part while it waits to draw, and nothing let it draw since the last picture.
        let time = now_ms();
        for (_, callback) in self.take_visible_callbacks() {
            if callback.is_alive() { callback.done(time); }
        }
        self.resize_output(size);
    }

    fn resize_output(&mut self, size: (u32, u32)) {
        eprintln!("TINYLAND_OUTPUT_SIZE {}x{}", size.0, size.1);
        self.out_size = size;
        // Without a picture to go on from, the next one is drawn whole.
        self.framebuffer = Vec::new();
        for (_, output) in &self.outputs { tell_mode(output, size); }
        let (x, y) = self.pointer.position;
        self.pointer.position = (x.min(f64::from(size.0.max(1) - 1)), y.min(f64::from(size.1.max(1) - 1)));
        self.finish_swipe();
        // Popups were placed for the old size, and version 2 has no way to place them anew.
        for popup in self.popups.iter().filter(|popup| !popup.dismissed).map(|popup| popup.surface.clone()).collect::<Vec<_>>() {
            if let Some(root) = self.popup_root(&popup) { self.dismiss_popups(&root); }
        }
        let started: Vec<_> = self.toplevels.iter().filter(|(_, top)| top.configures.started()).map(|(id, _)| id.clone()).collect();
        let Some(desktop) = &mut self.desktop else {
            for top in started { self.configure_toplevel(&top, self.toplevels[&top].activated); }
            self.refocus_pointer();
            return;
        };
        desktop.drag = None;
        desktop.layout.resize(size);
        self.sync_desktop();
        // The bar and windows without a picture have no place in the layout, and were told a size too.
        for top in started {
            let Some(top) = self.toplevels.get_mut(&top).filter(|top| top.managed.window.is_none()) else { continue };
            top.managed.owed = true;
            let surface = top.surface.clone();
            self.answer_window(&surface);
        }
    }
}

pub(super) fn tell_mode(output: &wl_output::WlOutput, (width, height): (u32, u32)) {
    output.mode(wl_output::Mode::Current | wl_output::Mode::Preferred, width as i32, height as i32, 60000);
    if output.version() >= 2 { output.done(); }
}
