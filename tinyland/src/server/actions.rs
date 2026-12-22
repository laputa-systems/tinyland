use super::State;
use crate::config::Action;
use std::collections::BTreeSet;

/// Input the desktop took for itself, whose releases must not reach a client either.
#[derive(Debug, Default)]
pub(super) struct Taken {
    pub(super) keys: BTreeSet<u16>,
}

impl State {
    pub(super) fn run_action(&mut self, action: &Action) -> Result<(), String> {
        let Some(desktop) = &mut self.desktop else { return Err("not a desktop session".into()) };
        let focus = desktop.layout.focus();
        let focused = || focus.ok_or_else(|| "no focused window".to_string());
        match action {
            Action::Spawn(command) => return desktop.children.spawn(command),
            Action::Exit => {
                desktop.exit = true;
                return Ok(());
            }
            Action::Close => {
                let window = focused()?;
                if let Some(top) = self.toplevel_of(window).and_then(|top| self.toplevels.get(&top)) {
                    top.resource.close();
                }
                return Ok(());
            }
            Action::Focus(step) => desktop.layout.focus_step(*step),
            Action::FocusWindow(window) => {
                if !desktop.layout.focus_window(*window) {
                    return Err(format!("no window {window}"));
                }
            }
            Action::Swap(swap) => {
                focused()?;
                desktop.layout.swap(*swap);
            }
            Action::ResizeMaster(percent) => desktop.layout.resize_master(*percent),
            Action::MasterCount(change) => desktop.layout.change_master_count(*change),
            Action::Arrange(arrangement) => desktop.layout.set_arrangement(*arrangement),
            Action::ToggleFloating => {
                let window = focused()?;
                desktop.layout.toggle_floating(window);
            }
            Action::ToggleFullscreen => {
                let window = focused()?;
                desktop.layout.set_fullscreen(window, !desktop.layout.is_fullscreen(window));
            }
            Action::Workspace(index) => desktop.layout.show_workspace(*index),
            Action::MoveToWorkspace(index) => {
                let window = focused()?;
                desktop.layout.move_to_workspace(window, *index);
            }
        }
        self.sync_desktop();
        Ok(())
    }

    /// Returns whether the desktop took the key, so that no client may see it.
    pub(super) fn take_key(&mut self, code: u16, down: bool) -> bool {
        let depressed = self.keyboard.modifiers()[0];
        let Some(desktop) = &mut self.desktop else { return false };
        if !down {
            return desktop.taken.keys.remove(&code);
        }
        let Some(action) = desktop.config.binding(depressed, code).cloned() else { return false };
        desktop.taken.keys.insert(code);
        if let Err(error) = self.run_action(&action) {
            eprintln!("TINYLAND_ACTION_FAILED {error}");
        }
        true
    }
}
