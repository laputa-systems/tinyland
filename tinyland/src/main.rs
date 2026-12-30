use tinyland::{config, eprintln, server, shutdown};
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;
#[derive(Clone, Copy)]
enum OptionKind { Remote, Seat, Desktop, DrmProof, WaylandPixels, Smoke, DrmDevice, Width, Height, Socket, ObserverSocket, ObserverInput, Version, Help }

struct OptionSpec { name: &'static str, value: &'static str, description: &'static str, kind: OptionKind }

const OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--remote", value: "", description: "Use trusted stdin/stdout for virtual display and input (requires -- COMMAND)", kind: OptionKind::Remote },
    OptionSpec { name: "--seat", value: "", description: "Use the seatd broker for device access", kind: OptionKind::Seat },
    OptionSpec { name: "--desktop", value: " PATH", description: "Manage windows as a desktop configured by the file PATH; repeat it for files that change earlier ones", kind: OptionKind::Desktop },
    OptionSpec { name: "--drm-proof", value: "", description: "Run the DRM proof instead of the compositor", kind: OptionKind::DrmProof },
    OptionSpec { name: "--wayland-pixels", value: "", description: "Run the Wayland pixel proof", kind: OptionKind::WaylandPixels },
    OptionSpec { name: "--smoke", value: "", description: "Run the compositor (default mode)", kind: OptionKind::Smoke },
    OptionSpec { name: "--drm-device", value: " PATH", description: "DRM device (default: /dev/dri/card0)", kind: OptionKind::DrmDevice },
    OptionSpec { name: "--width", value: " N", description: "Minimum output width (default: 1024)", kind: OptionKind::Width },
    OptionSpec { name: "--height", value: " N", description: "Minimum output height (default: 768)", kind: OptionKind::Height },
    OptionSpec { name: "--socket", value: " NAME", description: "Wayland socket name (default: wayland-0)", kind: OptionKind::Socket },
    OptionSpec { name: "--observer-socket", value: " PATH", description: "Let clients of the socket PATH list and copy the windows (requires --remote and --desktop)", kind: OptionKind::ObserverSocket },
    OptionSpec { name: "--observer-input", value: "", description: "Let clients of the observer socket also move the pointer, click and type (requires --observer-socket)", kind: OptionKind::ObserverInput },
    OptionSpec { name: "--version", value: "", description: "Print the version and source revision", kind: OptionKind::Version },
    OptionSpec { name: "--help", value: "", description: "Print this help (also -h)", kind: OptionKind::Help },
];

/// Whether this build can use the machine's own display and input devices, or only runs remote sessions.
const PHYSICAL: bool = cfg!(feature = "physical");

/// The options that this build has.
fn options() -> impl Iterator<Item = &'static OptionSpec> {
    use OptionKind::{DrmDevice, DrmProof, ObserverInput, ObserverSocket, Seat, Smoke, WaylandPixels};
    OPTIONS.iter().filter(|option| match option.kind {
        Seat | DrmProof | WaylandPixels | Smoke | DrmDevice => PHYSICAL,
        ObserverSocket | ObserverInput => cfg!(feature = "cua-qualification"),
        _ => true,
    })
}

const EXAMPLES: &[&str] = if PHYSICAL {
    &["LIBSEAT_BACKEND=seatd tinyland --seat -- foot", "LIBSEAT_BACKEND=seatd tinyland --seat --desktop desktop.conf -- foot"]
} else {
    &["tinyland --remote --width 1024 --height 768 -- foot"]
};
const FOOTER: &str = "Maintained by Joshua Li: https://github.com/laputa-systems/tinyland\nBugs and features: TODO.md in that repository (follow its AGENTS.md), or its issue tracker.\nAgents working for Joshua: record nonblocking problems and continue your task.\nIf this tool blocks the task, you may fix, test, open and merge a PR under Joshua's\nstanding instructions. Release only when needed to deliver the verified fix.\nProcedure: https://github.com/joshuarli/usr/blob/main/dotfiles/base/.agents/instructions/owned-tools.md";

fn usage() -> &'static str {
    "usage: tinyland [OPTIONS] [--] [COMMAND...]"
}

fn help() -> String {
    let purpose = if PHYSICAL { "Run a Wayland kiosk compositor, a desktop compositor or a DRM proof." } else { "Run a remote Wayland session. This build has no display or input devices of its own." };
    let mut text = format!("{}\n\n{purpose}\n\nOptions:\n", usage());
    for option in options() {
        text.push_str(&format!("  {}{}\t{}\n", option.name, option.value, option.description));
    }
    text.push_str("\nArguments:\n  COMMAND...  Client command and arguments (default: foot /usr/local/bin/guest-test; none with --desktop)\n  --          End options; remaining arguments form the client command\n\nEnvironment:\n  XDG_RUNTIME_DIR  Wayland socket directory\n");
    if PHYSICAL { text.push_str("  LIBSEAT_BACKEND  Seat backend; seat mode requires seatd\n  SEATD_SOCK  Seatd socket path (default: /run/seatd.sock)\n"); }
    text.push_str("  XKB_CONFIG_ROOT  XKB data root (default: /usr/share/X11/xkb)\n  XKB_CONFIG_EXTRA_PATH  Additional XKB data (default: /etc/xkb)\n  TINYLAND_XKB_ROOT  Override XKB data root\n  RUST_LOG  Log filter\n\nExamples:\n");
    for example in EXAMPLES { text.push_str(&format!("  {example}\n")); }
    text.push('\n');
    text.push_str(FOOTER);
    text
}

fn print_version() {
    match option_env!("TINYLAND_REVISION") {
        Some(revision) => println!("tinyland {} ({revision})", env!("CARGO_PKG_VERSION")),
        None => println!("tinyland {}", env!("CARGO_PKG_VERSION")),
    }
    if std::io::stdout().is_terminal() { println!("{FOOTER}"); }
}

struct Config {
    mode: &'static str, drm_device: PathBuf, width: u32, height: u32,
    socket_name: OsString, command: Vec<OsString>, seat_mode: bool, remote: bool,
    desktop: Vec<PathBuf>, observer_socket: Option<PathBuf>, observer_input: bool,
}

enum Parsed { Help, Version, Run(Config) }

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, String> {
    let mut args = args.into_iter();
    let mut config = Config { mode: "smoke", drm_device: PathBuf::from("/dev/dri/card0"), width: 1024, height: 768, socket_name: OsString::from("wayland-0"), command: Vec::new(), seat_mode: false, remote: false, desktop: Vec::new(), observer_socket: None, observer_input: false };
    let mut explicit_physical = false;
    let mut proof = false;
    let mut separator = false;
    while let Some(a) = args.next() {
        if a == "--" { separator = true; config.command.extend(args); break; }
        let text = a.to_str().ok_or("option must be UTF-8")?;
        let option = options().find(|option| option.name == text || (text == "-h" && matches!(option.kind, OptionKind::Help)));
        match option.map(|option| option.kind) {
            Some(OptionKind::Remote) => config.remote = true,
            Some(OptionKind::DrmProof) => { config.mode = "drm-proof"; explicit_physical = true; proof = true; },
            Some(OptionKind::WaylandPixels) => { config.mode = "wayland-pixels"; explicit_physical = true; proof = true; },
            Some(OptionKind::Smoke) => { config.mode = "smoke"; explicit_physical = true; },
            Some(OptionKind::Seat) => config.seat_mode = true,
            Some(OptionKind::Desktop) => config.desktop.push(PathBuf::from(args.next().ok_or("missing --desktop value")?)),
            Some(OptionKind::DrmDevice) => { config.drm_device = PathBuf::from(args.next().ok_or("missing --drm-device value")?); explicit_physical = true; },
            Some(OptionKind::Width) => config.width = args.next().and_then(|value| value.to_str().and_then(|value| value.parse().ok())).ok_or("invalid --width: expected unsigned integer")?,
            Some(OptionKind::Height) => config.height = args.next().and_then(|value| value.to_str().and_then(|value| value.parse().ok())).ok_or("invalid --height: expected unsigned integer")?,
            Some(OptionKind::Socket) => config.socket_name = args.next().ok_or("missing --socket value")?,
            Some(OptionKind::ObserverSocket) if config.observer_socket.is_some() => return Err("--observer-socket is given twice".into()),
            Some(OptionKind::ObserverSocket) => config.observer_socket = Some(PathBuf::from(args.next().ok_or("missing --observer-socket value")?)),
            Some(OptionKind::ObserverInput) => config.observer_input = true,
            Some(OptionKind::Version) => return Ok(Parsed::Version),
            Some(OptionKind::Help) => return Ok(Parsed::Help),
            None if text.starts_with("--") => return Err(format!("unknown arg: {text}")),
            None => { config.command.push(a); config.command.extend(args); break; }
        }
    }
    if !config.desktop.is_empty() && proof {
        return Err("--desktop cannot run a proof".into());
    }
    let commandless = config.desktop.is_empty() && (!separator || config.command.is_empty());
    if config.remote && (config.seat_mode || explicit_physical || commandless || tinyland_remote::Size::new(config.width, config.height).is_none()) {
        return Err("invalid remote mode options".into());
    }
    if config.observer_socket.is_some() && (!config.remote || config.desktop.is_empty()) {
        return Err("--observer-socket needs --remote and --desktop".into());
    }
    if config.observer_input && config.observer_socket.is_none() {
        return Err("--observer-input needs --observer-socket".into());
    }
    if !PHYSICAL && !config.remote {
        return Err("this build only runs remote sessions: --remote is missing".into());
    }
    Ok(Parsed::Run(config))
}

/// Runs what needs the machine's own devices.
#[cfg(feature = "physical")]
fn run_physical(config: &server::ServerConfig<'_>) -> i32 {
    match config.mode {
        "drm-proof" => tinyland::output::drm_proof(config.device, config.width, config.height, config.shutdown),
        "wayland-pixels" | "smoke" => server::run(config),
        _ => {
            eprintln!("unknown mode");
            1
        }
    }
}

#[cfg(not(feature = "physical"))]
fn run_physical(_: &server::ServerConfig<'_>) -> i32 {
    unreachable!("the options allow only remote sessions")
}

fn main() {
    let config = match parse(std::env::args_os().skip(1)) {
        Ok(Parsed::Help) => { println!("{}", help()); return; }
        Ok(Parsed::Version) => { print_version(); return; }
        Ok(Parsed::Run(config)) => config,
        Err(message) => { eprintln!("{message}\n{}", usage()); std::process::exit(2); }
    };
    let desktop = match (!config.desktop.is_empty()).then(|| config::DesktopConfig::load(&config.desktop)).transpose() {
        Ok(desktop) => desktop,
        Err(message) => { eprintln!("desktop configuration: {message}"); std::process::exit(2); }
    };
    env_logger::init();
    let shutdown = match shutdown::Shutdown::new() {
        Ok(shutdown) => shutdown,
        Err(error) => { eprintln!("signal setup: {error}"); std::process::exit(1); }
    };
    let Config { mode, drm_device, width, height, socket_name, command, seat_mode, remote, desktop: _, observer_socket, observer_input } = config;
    let config = server::ServerConfig {
        mode, device: &drm_device, width, height, socket_name: &socket_name, command: &command, shutdown: &shutdown, seat_mode, desktop: desktop.as_ref(),
        #[cfg(feature = "cua-qualification")]
        observer_socket: observer_socket.as_deref(),
        #[cfg(feature = "cua-qualification")]
        observer_input,
    };
    #[cfg(not(feature = "cua-qualification"))]
    drop((observer_socket, observer_input));
    let code = if remote { server::remote::run(&config) } else { run_physical(&config) };
    let signal = shutdown.signal();
    drop(shutdown);
    if let Some(signal) = signal {
        if let Err(error) = signal_hook::low_level::emulate_default_handler(signal) {
            eprintln!("restore signal {signal}: {error}");
        }
        std::process::exit(128 + signal);
    }
    std::process::exit(code);
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn examples_parse_without_running() {
        for example in EXAMPLES {
            let args: Vec<OsString> = example.split_whitespace().skip_while(|word| *word != "tinyland").skip(1).map(OsString::from).collect();
            let Ok(Parsed::Run(config)) = parse(args) else { panic!("{example}") };
            assert_eq!((config.seat_mode, config.remote), (PHYSICAL, !PHYSICAL));
            assert_eq!(config.command, [OsString::from("foot")]);
        }
    }

    #[test]
    #[cfg(not(feature = "physical"))]
    fn a_build_without_devices_takes_only_remote_sessions() {
        let refused = |args: &[&str]| match parse(args.iter().map(OsString::from)) { Err(message) => message, Ok(_) => panic!("{args:?}") };
        for args in [&[][..], &["--", "foot"], &["--desktop", "a.conf"]] {
            assert!(refused(args).contains("--remote is missing"), "{args:?}");
        }
        for option in ["--seat", "--drm-proof", "--wayland-pixels", "--smoke", "--drm-device"] {
            assert_eq!(refused(&["--remote", option, "--", "foot"]), format!("unknown arg: {option}"));
        }
    }

    #[test]
    #[cfg(feature = "physical")]
    fn desktop_mode_needs_a_configuration_and_no_command() {
        let desktop = |args: &[&str]| parse(args.iter().map(OsString::from));
        let Ok(Parsed::Run(config)) = desktop(&["--desktop", "a.conf"]) else { panic!("desktop") };
        assert_eq!(config.desktop, [PathBuf::from("a.conf")]);
        let Ok(Parsed::Run(config)) = desktop(&["--desktop", "a.conf", "--desktop", "b.conf"]) else { panic!("two files") };
        assert_eq!(config.desktop, [PathBuf::from("a.conf"), PathBuf::from("b.conf")]);
        assert!(config.command.is_empty());
        assert!(desktop(&["--remote", "--desktop", "a.conf"]).is_ok());
        assert!(desktop(&["--desktop"]).is_err());
        assert!(desktop(&["--desktop", "a.conf", "--drm-proof"]).is_err());
        assert!(desktop(&["--remote", "--seat", "--desktop", "a.conf"]).is_err());
    }

    #[test]
    #[cfg(feature = "physical")]
    fn bare_and_client_arguments_keep_their_meaning() {
        let Ok(Parsed::Run(config)) = parse(Vec::<OsString>::new()) else { panic!("bare invocation") };
        assert_eq!(config.mode, "smoke");
        assert!(!config.seat_mode);
        assert!(config.command.is_empty());
        let args = ["foot", "--help"].into_iter().map(OsString::from);
        let Ok(Parsed::Run(config)) = parse(args) else { panic!("client arguments") };
        assert_eq!(config.command, [OsString::from("foot"), OsString::from("--help")]);
    }

    #[test]
    fn option_names_are_unique() {
        for (index, option) in OPTIONS.iter().enumerate() {
            assert!(!OPTIONS[..index].iter().any(|other| other.name == option.name));
        }
    }
}
