//! What the clients of the observer socket may do. The command line offers it; the control socket takes it back and
//! gives it again while the session runs.

use super::State;
use crate::json::Value;

#[derive(Clone, Copy, Default)]
pub(super) struct Grants {
    pub observe: bool,
    pub input: bool,
}

impl Grants {
    pub(super) fn parse(names: &[Value]) -> Result<Self, String> {
        let mut grants = Grants::default();
        for name in names {
            match name.as_str() {
                Some("observe") => grants.observe = true,
                Some("input") => grants.input = true,
                _ => return Err("agents can be allowed only \"observe\" and \"input\"".into()),
            }
        }
        Ok(grants)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Agents {
    pub offered: Grants,
    pub allowed: Grants,
}

impl State {
    /// Called as the session starts, before the globals for agents exist.
    pub(super) fn offer_agents(&mut self, input: bool) {
        let offered = Grants { observe: true, input };
        self.agents = Agents { offered, allowed: offered };
    }

    /// Takes every grant back that `grants` leaves out. What was going on under one has ended when this returns.
    pub(super) fn allow_agents(&mut self, grants: Grants) -> Result<(), String> {
        let offered = self.agents.offered;
        if grants.observe && !offered.observe { return Err("the session has no observer socket".into()); }
        if grants.input && !offered.input { return Err("the session was started without input for agents".into()); }
        self.agents.allowed = grants;
        if !grants.input { self.cancel_agent_input(); }
        self.sync_discovery();
        self.service_captures();
        Ok(())
    }

    pub(super) fn observable(&self) -> bool {
        self.agents.allowed.observe && !self.locked()
    }

    /// The grants for the state on the control socket, or null in a session without an observer socket.
    pub(super) fn agents_json(&self) -> String {
        let Agents { offered, allowed } = self.agents;
        if !offered.observe { return "null".into(); }
        let names: Vec<&str> = [(allowed.observe, "\"observe\""), (allowed.input, "\"input\"")].into_iter().filter(|(allowed, _)| *allowed).map(|(_, name)| name).collect();
        format!("[{}]", names.join(","))
    }
}
