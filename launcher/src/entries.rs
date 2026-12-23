use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_FILES: usize = 1024;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_NAME_BYTES: usize = 256;
const MAX_EXEC_BYTES: usize = 4096;
const MAX_WORDS: usize = 64;

/// A program to offer: its name and the words that start it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub command: Vec<String>,
}

/// Reads the `.desktop` files of a directory, sorted by name, and what is wrong with those that are left out.
/// Programs for a terminal start with the words of `terminal`.
pub fn load(directory: &Path, terminal: &[String]) -> Result<(Vec<Entry>, Vec<String>), String> {
    let describe = |error: std::io::Error| format!("{}: {error}", directory.display());
    let mut paths = Vec::new();
    for item in std::fs::read_dir(directory).map_err(describe)? {
        let path = item.map_err(describe)?.path();
        if path.extension().is_some_and(|extension| extension == "desktop") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut problems = Vec::new();
    if paths.len() > MAX_FILES {
        problems.push(format!("{}: only the first {MAX_FILES} of {} entries are read", directory.display(), paths.len()));
        paths.truncate(MAX_FILES);
    }
    let mut entries = Vec::new();
    for path in paths {
        match read(&path).and_then(|text| parse(&text, terminal)) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => {}
            Err(problem) => problems.push(format!("{path:?}: {problem}")),
        }
    }
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    Ok((entries, problems))
}

fn read(path: &Path) -> Result<String, String> {
    if !std::fs::metadata(path).map_err(|error| error.to_string())?.is_file() {
        return Err("not a regular file".into());
    }
    let mut bytes = Vec::new();
    File::open(path).and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("larger than {MAX_FILE_BYTES} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8".into())
}

#[derive(Default)]
struct Keys<'a> {
    name: Option<&'a str>,
    exec: Option<&'a str>,
    terminal: Option<&'a str>,
    no_display: Option<&'a str>,
    hidden: Option<&'a str>,
}

/// Returns nothing for an entry that asks not to be shown.
fn parse(text: &str, terminal: &[String]) -> Result<Option<Entry>, String> {
    let keys = keys(text)?;
    if truth("NoDisplay", keys.no_display)? || truth("Hidden", keys.hidden)? {
        return Ok(None);
    }
    let name = printable("Name", keys.name, MAX_NAME_BYTES)?;
    let mut command = words(&printable("Exec", keys.exec, MAX_EXEC_BYTES)?)?;
    if truth("Terminal", keys.terminal)? {
        if terminal.is_empty() {
            return Err("needs a terminal, and no command for one was given".into());
        }
        command.splice(0..0, terminal.iter().cloned());
    }
    Ok(Some(Entry { name, command }))
}

fn keys(text: &str) -> Result<Keys<'_>, String> {
    let mut keys = Keys::default();
    let mut group = None;
    for (number, line) in text.lines().enumerate().map(|(index, line)| (index + 1, line.trim())) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let header = header.strip_suffix(']').ok_or(format!("line {number}: unterminated group"))?;
            if group.is_none() && header != "Desktop Entry" {
                return Err("does not start with [Desktop Entry]".into());
            }
            if group.is_some() && header == "Desktop Entry" {
                return Err(format!("line {number}: a second [Desktop Entry]"));
            }
            group = Some(header);
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(format!("line {number}: neither a group nor a key"))?;
        let slot = match (group, key.trim_end()) {
            (None, _) => return Err("does not start with [Desktop Entry]".into()),
            (Some("Desktop Entry"), "Name") => &mut keys.name,
            (Some("Desktop Entry"), "Exec") => &mut keys.exec,
            (Some("Desktop Entry"), "Terminal") => &mut keys.terminal,
            (Some("Desktop Entry"), "NoDisplay") => &mut keys.no_display,
            (Some("Desktop Entry"), "Hidden") => &mut keys.hidden,
            _ => continue,
        };
        if slot.replace(value.trim_start()).is_some() {
            return Err(format!("line {number}: a second {}", key.trim_end()));
        }
    }
    if group.is_none() {
        return Err("does not start with [Desktop Entry]".into());
    }
    Ok(keys)
}

fn truth(key: &str, value: Option<&str>) -> Result<bool, String> {
    match value {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(format!("{key} is neither true nor false")),
    }
}

fn printable(key: &str, value: Option<&str>, limit: usize) -> Result<String, String> {
    let value = value.ok_or(format!("no {key}"))?;
    if value.len() > limit {
        return Err(format!("{key} is longer than {limit} bytes"));
    }
    let mut text = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        text.push(match character {
            '\\' => match characters.next() {
                Some('s') => ' ',
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('\\') => '\\',
                _ => return Err(format!("{key} has an unknown escape")),
            },
            other => other,
        });
    }
    if text.trim().is_empty() {
        return Err(format!("{key} is empty"));
    }
    if text.contains(char::is_control) {
        return Err(format!("{key} has a control character"));
    }
    Ok(text)
}

/// Splits an Exec value as the Desktop Entry Specification does, without a shell, and leaves its field codes out.
fn words(exec: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut characters = exec.chars().peekable();
    loop {
        while characters.next_if_eq(&' ').is_some() {}
        if characters.peek().is_none() {
            break;
        }
        let mut word = String::new();
        let mut kept = false;
        let mut quoted = false;
        while let Some(character) = characters.next_if(|character| quoted || *character != ' ') {
            match character {
                '"' => {
                    quoted = !quoted;
                    kept = true;
                }
                '\\' if quoted => match characters.next() {
                    Some(escaped @ ('"' | '`' | '$' | '\\')) => word.push(escaped),
                    _ => return Err("Exec has an unknown escape".into()),
                },
                '%' => match characters.next() {
                    Some('%') => word.push('%'),
                    Some('f' | 'F' | 'u' | 'U' | 'i' | 'c' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                    _ => return Err("Exec has an unknown field code".into()),
                },
                other => word.push(other),
            }
        }
        if quoted {
            return Err("Exec has an unterminated quote".into());
        }
        if kept || !word.is_empty() {
            words.push(word);
        }
    }
    if words.first().is_none_or(String::is_empty) {
        return Err("Exec names no program".into());
    }
    if words.len() > MAX_WORDS {
        return Err(format!("Exec has more than {MAX_WORDS} words"));
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec(value: &str) -> Result<Vec<String>, String> {
        parse(&format!("[Desktop Entry]\nName=x\nExec={value}\n"), &[]).map(|entry| entry.unwrap().command)
    }

    #[test]
    fn exec_is_split_without_a_shell() {
        for (value, expected) in [
            ("foot", &["foot"][..]),
            ("  foot   -e  sh ", &["foot", "-e", "sh"]),
            ("web %U", &["web"]),
            ("web --url=%u --x=100%%", &["web", "--url=", "--x=100%"]),
            ("web %i %c %k last", &["web", "last"]),
            (r#""/opt/a b/run" "" "say \\"hi\\" \\$HOME \\\\""#, &["/opt/a b/run", "", r#"say "hi" $HOME \"#]),
            ("sh -c $(reboot);`id`&|>x", &["sh", "-c", "$(reboot);`id`&|>x"]),
            (r"a\sb", &["a", "b"]),
        ] {
            assert_eq!(exec(value).unwrap(), expected, "{value}");
        }
    }

    #[test]
    fn what_is_malformed_is_named() {
        let long = "x".repeat(MAX_EXEC_BYTES + 1);
        let many = "x ".repeat(MAX_WORDS + 1);
        for (value, problem) in [
            ("", "empty"), ("%U", "names no program"), ("\"\" x", "names no program"), ("\"foot", "unterminated quote"), ("foot %z", "unknown field code"),
            ("foot %", "unknown field code"), (r"foot \q", "unknown escape"), ("foot \u{1b}[2J", "control character"), (r"foot\n", "control character"),
            (&long, "longer than"), (&many, "more than 64 words"),
        ] {
            let error = exec(value).unwrap_err();
            assert!(error.contains(problem), "{value:?} gave {error:?}");
        }
        for (text, problem) in [
            ("", "[Desktop Entry]"), ("Name=x", "[Desktop Entry]"), ("[Other]\nName=x", "[Desktop Entry]"), ("[Desktop Entry", "line 1: unterminated"),
            ("[Desktop Entry]\nExec=x", "no Name"), ("[Desktop Entry]\nName=x", "no Exec"), ("[Desktop Entry]\nName=x\nwhat", "line 3: neither"),
            ("[Desktop Entry]\nName=x\nName=y", "a second Name"), ("[Desktop Entry]\nName=a\u{7}b\nExec=x", "control character"),
            ("[Desktop Entry]\nName=x\nExec=x\nTerminal=1", "neither true nor false"), ("[Desktop Entry]\nName=x\nExec=x\nTerminal=true", "needs a terminal"),
        ] {
            let error = parse(text, &[]).unwrap_err();
            assert!(error.contains(problem), "{text:?} gave {error:?}");
        }
        assert!(parse(&format!("[Desktop Entry]\nExec=x\nName={}", "x".repeat(MAX_NAME_BYTES + 1)), &[]).unwrap_err().contains("longer than"));
    }

    #[test]
    fn only_the_first_group_and_the_plain_keys_count() {
        let text = "# c\n\n[Desktop Entry]\nType=Application\nName = Web\nName[de]=Netz\nExec=web\nIcon=w\n[Desktop Action new]\nName=New\nExec=rm\n";
        assert_eq!(parse(text, &[]).unwrap(), Some(Entry { name: "Web".into(), command: vec!["web".into()] }));
        let terminal = ["term".to_string(), "-e".to_string()];
        assert_eq!(parse("[Desktop Entry]\nName=t\nExec=top -d 1\nTerminal=true", &terminal).unwrap().unwrap().command, ["term", "-e", "top", "-d", "1"]);
        for key in ["NoDisplay", "Hidden"] {
            assert_eq!(parse(&format!("[Desktop Entry]\n{key}=true"), &[]).unwrap(), None);
        }
    }

    #[test]
    fn a_directory_gives_its_good_entries_and_one_problem_for_each_bad_one() {
        let dir = tempfile::tempdir().unwrap();
        let add = |name: &str, bytes: &[u8]| std::fs::write(dir.path().join(name), bytes).unwrap();
        add("b.desktop", b"[Desktop Entry]\nName=beta\nExec=b");
        add("z.desktop", b"[Desktop Entry]\nName=Alpha\nExec=a");
        add("notes.txt", b"not an entry");
        add("binary.desktop", b"\xff\xfe\x00");
        add("huge.desktop", &vec![b'#'; MAX_FILE_BYTES as usize + 1]);
        add("broken\x1b.desktop", b"what");
        std::fs::create_dir(dir.path().join("directory.desktop")).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.path().join("dangling.desktop")).unwrap();
        let (entries, problems) = load(dir.path(), &[]).unwrap();
        assert_eq!(entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["Alpha", "beta"]);
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert!(problems.iter().all(|problem| !problem.contains(char::is_control)), "{problems:?}");
        assert!(load(&dir.path().join("missing"), &[]).is_err());
    }
}
