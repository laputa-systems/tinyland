# Tinyland Charter

**A small Wayland desktop with a hard seat boundary.**

Tinyland makes the Laputa desktop usable by real applications without pulling an entire desktop environment into the trusted path. The compositor owns frames, outputs, and input routing; the seat broker owns device authority; Laputa owns the installation and supervision.

- **Don't smuggle privilege through recovery.** Keep authority in the separately privileged broker. A lost seat or device gets an explicit, recoverable failure; it doesn't license a direct-device fallback.
- **Protect the frame before chasing speed.** Keep a simple full render as an independent reference. Compare pixels, frame callbacks, buffer lifetime and recovery before adopting incremental damage, direct scanout, or an import fast path. Measure completed frames, not submitted work.
- **Stay a compositor.** Prefer shared protocol and device fixes over downstream exceptions. Don't add a second desktop policy layer. Qualify device behavior and a real Laputa or browser session before calling it ready; headless fixtures don't qualify hardware.

Tinyland serves the [Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md). The [roadmap](roadmap.md) owns the active milestones.
