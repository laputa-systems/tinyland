use std::path::PathBuf;
use std::process::ExitCode;
use tinyland_launcher::{canvas, diagnostics, entries, menu, window};

const USAGE: &str = "\
Usage: tinyland-launcher --font FILE --entries DIRECTORY [-- TERMINAL [ARGUMENT...]]

Shows the programs of a directory of .desktop files in a window of a Tinyland
desktop session, and starts the one that is chosen.

  --font FILE            TrueType or OpenType font to draw with
  --entries DIRECTORY    where the .desktop files are
  -- TERMINAL...         what to put before the command of an entry that needs a
                         terminal, such as: foot -e
  -h, --help             show this text

Type to filter, choose with Up, Down, Page Up, Page Down, Home, End or the
mouse and its wheel, start with Enter or a click, and close with Escape.

Example, as a binding in a desktop configuration:
  bind super+d spawn tinyland-launcher --font /usr/share/fonts/dejavu/DejaVuSans.ttf --entries /usr/share/applications -- foot
";

struct Options {
    font: PathBuf,
    entries: PathBuf,
    terminal: Vec<String>,
}

fn options(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<Option<Options>, String> {
    let (mut font, mut entries, mut terminal) = (None, None, Vec::new());
    while let Some(argument) = arguments.next() {
        let slot = match argument.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--font") => &mut font,
            Some("--entries") => &mut entries,
            Some("--") => {
                terminal = arguments.by_ref().map(|word| word.into_string().map_err(|word| format!("{word:?} is not UTF-8"))).collect::<Result<_, _>>()?;
                break;
            }
            _ => return Err(format!("unknown argument {argument:?}")),
        };
        let value = arguments.next().ok_or(format!("{argument:?} needs a value"))?;
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{argument:?} is given twice"));
        }
    }
    Ok(Some(Options { font: font.ok_or("--font is missing")?, entries: entries.ok_or("--entries is missing")?, terminal }))
}

fn launch(options: Options) -> Result<(), String> {
    let control = std::env::var_os("TINYLAND_CONTROL").ok_or("TINYLAND_CONTROL is not set: start this from a Tinyland desktop session")?;
    let font = canvas::Font::load(&options.font)?;
    let (entries, problems) = entries::load(&options.entries, &options.terminal)?;
    for problem in problems {
        diagnostics::line(format_args!("tinyland-launcher: {problem}"));
    }
    window::run(menu::Menu::new(entries), font, control.into())
}

fn main() -> ExitCode {
    let options = match options(std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            diagnostics::line(format_args!("tinyland-launcher: {error}\n\n{USAGE}"));
            return ExitCode::from(2);
        }
    };
    match launch(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            diagnostics::line(format_args!("tinyland-launcher: {error}"));
            ExitCode::FAILURE
        }
    }
}
