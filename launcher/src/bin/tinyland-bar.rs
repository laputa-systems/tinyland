use std::path::PathBuf;
use std::process::ExitCode;
use tinyland_launcher::{bar, canvas, diagnostics};

const USAGE: &str = "\
Usage: tinyland-bar --font FILE [--volume DEVICE]

Shows the workspaces, the title of the focused window, the volume, the network,
the battery and the time (UTC) in the place a Tinyland desktop session keeps for it.

  --font FILE        TrueType or OpenType font to draw with
  --volume DEVICE    control device of the sound card whose Master volume to show
  -h, --help         show this text

Example, as a setting in a desktop configuration:
  bar tinyland-bar top 28 tinyland-bar --font /usr/share/fonts/dejavu/DejaVuSans.ttf --volume /dev/snd/controlC0
";

struct Options {
    font: PathBuf,
    volume: Option<PathBuf>,
}

fn options(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<Option<Options>, String> {
    let (mut font, mut volume) = (None, None);
    while let Some(argument) = arguments.next() {
        let slot = match argument.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--font") => &mut font,
            Some("--volume") => &mut volume,
            _ => return Err(format!("unknown argument {argument:?}")),
        };
        let value = arguments.next().ok_or(format!("{argument:?} needs a value"))?;
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{argument:?} is given twice"));
        }
    }
    Ok(Some(Options { font: font.ok_or("--font is missing")?, volume }))
}

fn show(options: Options) -> Result<(), String> {
    let control = std::env::var_os("TINYLAND_CONTROL").ok_or("TINYLAND_CONTROL is not set: start this from a Tinyland desktop session")?;
    bar::run(&canvas::Font::load(&options.font)?, control.as_ref(), options.volume)
}

fn main() -> ExitCode {
    let options = match options(std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            diagnostics::line(format_args!("tinyland-bar: {error}\n\n{USAGE}"));
            return ExitCode::from(2);
        }
    };
    match show(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            diagnostics::line(format_args!("tinyland-bar: {error}"));
            ExitCode::FAILURE
        }
    }
}
