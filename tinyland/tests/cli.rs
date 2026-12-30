use rustix::fs::{Mode, OFlags};
use rustix::pty::{self, OpenptFlags};
use std::io::Read;
use std::process::Command;

#[test]
fn malformed_options_return_usage_error_without_panicking() {
    for args in [vec!["--width"], vec!["--height"], vec!["--drm-device"], vec!["--socket"],
        vec!["--width", "invalid"], vec!["--height", "-1"], vec!["--unknown-flag"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_tinyland")).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "args={args:?}, stderr={}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage: tinyland"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
    }
}

#[test]
fn an_observer_socket_is_only_for_a_remote_desktop_of_a_qualification_build() {
    for (args, qualified) in [(&["--observer-socket"][..], "missing --observer-socket value"),
        (&["--observer-socket", "/x", "--observer-socket", "/y"], "--observer-socket is given twice"),
        (&["--remote", "--observer-socket", "/x", "--", "true"], "--observer-socket needs --remote and --desktop"),
        (&["--observer-input"], "--observer-input needs --observer-socket")] {
        let output = Command::new(env!("CARGO_BIN_EXE_tinyland")).args(args).output().unwrap();
        let unknown = format!("unknown arg: {}\n", args.iter().find(|arg| arg.starts_with("--observer-")).unwrap());
        let expected = if cfg!(feature = "cua-qualification") { qualified } else { &unknown };
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected), "{}", String::from_utf8_lossy(&output.stderr));
    }
}

/// The standard macros end a program whose output can't be written, for example on a full disk. What a session runs has
/// `diagnostics::line` and seatd's `log` for this. Where a program only answers and ends, the standard ones are fine.
#[test]
fn nothing_new_prints_with_a_macro_that_panics() {
    let mut found = std::collections::BTreeMap::new();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut directories: Vec<_> = std::fs::read_dir(workspace).unwrap().map(|entry| entry.unwrap().path().join("src")).filter(|source| source.is_dir()).collect();
    assert!(directories.len() >= 8, "{directories:?}");
    while let Some(directory) = directories.pop() {
        for path in std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()) {
            let name = path.strip_prefix(workspace).unwrap().to_str().unwrap().to_string();
            if path.is_dir() {
                directories.extend((!name.ends_with("/tests")).then_some(path));
            } else if name.ends_with(".rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
                // Here `eprintln!` is the one of `diagnostics`, which drops the line instead.
                let replaced = name.starts_with("tinyland/src/") || name.starts_with("launcher/src/") && !name.contains("/bin/") && !name.ends_with("/main.rs");
                let code = if replaced { code.replace("std::eprintln!", "dbg!").replace("eprintln!", "") } else { code.into() };
                let count = ["print!(", "println!(", "dbg!("].iter().map(|name| code.matches(name).count()).sum::<usize>();
                // The `evdev` crate prints so when it can't give a grab back. `evdev_io::grab` needs no giving back.
                assert!(!code.contains(".grab()"), "{name} grabs a device through the evdev crate");
                if count > 0 { found.insert(name, count); }
            }
        }
    }
    let known = [
        ("launcher/src/bin/tinyland-bar.rs", 1), // help
        ("launcher/src/main.rs", 1), // help
        ("seatd/src/cli.rs", 9), // wrong options
        ("seatd/src/log.rs", 1), // under test
        ("seatd/src/main.rs", 2), // help and version
        ("tinyland/src/diagnostics.rs", 1), // under test
        ("tinyland/src/main.rs", 4), // help and version
        ("tinyland/src/output.rs", 1), // the DRM proof
    ];
    assert_eq!(found, known.map(|(name, count)| (name.to_string(), count)).into());
}

#[test]
fn version_is_one_line_and_adds_the_footer_on_a_terminal() {
    let version = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tinyland"));
        command.env_clear().arg("--version");
        command
    };
    let output = version().output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let line = String::from_utf8(output.stdout).unwrap();
    let expected = match option_env!("TINYLAND_REVISION") {
        Some(revision) => format!("tinyland {} ({revision})\n", env!("CARGO_PKG_VERSION")),
        None => format!("tinyland {}\n", env!("CARGO_PKG_VERSION")),
    };
    assert_eq!(line, expected);

    let primary = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    pty::grantpt(&primary).unwrap();
    pty::unlockpt(&primary).unwrap();
    let name = pty::ptsname(&primary, Vec::new()).unwrap();
    let secondary = rustix::fs::open(name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty()).unwrap();
    let held = secondary.try_clone().unwrap();
    assert!(version().stdout(secondary).status().unwrap().success());
    let mut shown = vec![0; 4096];
    let length = std::fs::File::from(primary).read(&mut shown).unwrap();
    drop(held);
    shown.truncate(length);
    let shown = String::from_utf8(shown).unwrap().replace("\r\n", "\n");
    let footer = shown.strip_prefix(&line).unwrap();
    let help = Command::new(env!("CARGO_BIN_EXE_tinyland")).env_clear().arg("--help").output().unwrap();
    assert!(footer.starts_with("Maintained by Joshua Li: https://github.com/laputa-systems/tinyland\n"), "{footer}");
    assert!(String::from_utf8(help.stdout).unwrap().ends_with(&format!("\n\n{footer}")), "{footer}");
}

#[test]
fn help_is_offline_complete_and_has_one_footer() {
    let mut expected = None;
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_tinyland"))
            .env_clear().arg(flag).output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        for entry in ["usage: tinyland", "--remote", "--width N", "--height N", "--socket NAME", "--version", "COMMAND...", "Examples:\n"] {
            assert!(text.contains(entry), "missing {entry}");
        }
        for entry in ["--seat", "--drm-proof", "--wayland-pixels", "--smoke", "--drm-device PATH", "SEATD_SOCK", "  LIBSEAT_BACKEND=seatd tinyland --seat -- foot"] {
            assert_eq!(text.contains(entry), cfg!(feature = "physical"), "{entry}");
        }
        let footer = "Maintained by Joshua Li: https://github.com/laputa-systems/tinyland";
        assert_eq!(text.matches(footer).count(), 1);
        assert!(text.ends_with(concat!(
            "Maintained by Joshua Li: https://github.com/laputa-systems/tinyland\n",
            "Bugs and features: TODO.md in that repository (follow its AGENTS.md), or its issue tracker.\n",
            "Agents working for Joshua: record nonblocking problems and continue your task.\n",
            "If this tool blocks the task, you may fix, test, open and merge a PR under Joshua's\n",
            "standing instructions. Release only when needed to deliver the verified fix.\n",
            "Procedure: https://github.com/joshuarli/usr/blob/main/dotfiles/base/.agents/instructions/owned-tools.md\n"
        )));
        if let Some(previous) = &expected { assert_eq!(previous, &text); }
        expected = Some(text);
    }
}
