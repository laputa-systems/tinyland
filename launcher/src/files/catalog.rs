use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt::Write;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Directory,
    Image,
    Media,
    Other,
}

pub(super) fn read(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = fs::read_dir(dir)?.map(|item| {
        let item = item?;
        let file_type = item.file_type()?;
        let path = dir.join(item.file_name());
        let kind = if file_type.is_dir() {
            Kind::Directory
        } else if file_type.is_file() {
            match path.extension().and_then(OsStr::to_str).map(str::to_ascii_lowercase).as_deref() {
                Some("jpg" | "jpeg" | "png" | "webp" | "avif") => Kind::Image,
                Some("mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "mpeg" | "mpg" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "opus" | "wav") => Kind::Media,
                _ => Kind::Other,
            }
        } else {
            Kind::Other
        };
        Ok(Entry { path, kind })
    }).collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_unstable_by(compare);
    Ok(entries)
}

fn compare(a: &Entry, b: &Entry) -> Ordering {
    (a.kind != Kind::Directory).cmp(&(b.kind != Kind::Directory)).then_with(|| {
        let a = a.path.file_name().expect("directory entry has a name");
        let b = b.path.file_name().expect("directory entry has a name");
        natural_cmp(a, b)
    })
}

fn natural_cmp(a: &OsStr, b: &OsStr) -> Ordering {
    let mut a_chars = sort_chars(a).peekable();
    let mut b_chars = sort_chars(b).peekable();
    loop {
        match (a_chars.peek(), b_chars.peek()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let order = compare_numbers(&mut a_chars, &mut b_chars);
                if order != Ordering::Equal { return order; }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().next().cmp(&y.to_lowercase().next());
                if order != Ordering::Equal { return order; }
                a_chars.next();
                b_chars.next();
            }
            (None, None) => return a.as_bytes().cmp(b.as_bytes()),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

fn sort_chars(name: &OsStr) -> impl Iterator<Item = char> + Clone + '_ {
    name.as_bytes().utf8_chunks().flat_map(|chunk| {
        chunk.valid().chars().chain(std::iter::repeat_n('\u{fffd}', chunk.invalid().len()))
    })
}

fn compare_numbers<I: Iterator<Item = char> + Clone>(
    a: &mut std::iter::Peekable<I>,
    b: &mut std::iter::Peekable<I>,
) -> Ordering {
    let a_num = a.clone().skip_while(|c| *c == '0').take_while(char::is_ascii_digit);
    let b_num = b.clone().skip_while(|c| *c == '0').take_while(char::is_ascii_digit);
    let order = a_num.clone().count().cmp(&b_num.clone().count()).then_with(|| a_num.cmp(b_num));
    while a.peek().is_some_and(char::is_ascii_digit) { a.next(); }
    while b.peek().is_some_and(char::is_ascii_digit) { b.next(); }
    order
}

pub(super) fn label(name: &OsStr) -> String {
    let mut out = String::new();
    let mut bytes = name.as_bytes();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => { append_text(&mut out, valid); break; }
            Err(error) => {
                let valid = error.valid_up_to();
                append_text(&mut out, std::str::from_utf8(&bytes[..valid]).expect("valid prefix"));
                let invalid = error.error_len().unwrap_or(bytes.len() - valid);
                for byte in &bytes[valid..valid + invalid] { write!(out, "\\x{byte:02x}").unwrap(); }
                bytes = &bytes[valid + invalid..];
            }
        }
    }
    out
}

fn append_text(out: &mut String, text: &str) {
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else if c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            write!(out, "\\u{{{:x}}}", c as u32).unwrap();
        } else {
            out.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    #[test]
    fn directory_entries_are_classified_without_following_links() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir(dir.join("z2")).unwrap();
        fs::create_dir(dir.join("z10")).unwrap();
        for name in ["img10.PNG", "img2.jpg", "song.FLAC", "list.m3u", "target.png", "new.AVIF", "web.webp"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        symlink("target.png", dir.join("link.jpg")).unwrap();
        symlink("z2", dir.join("linkdir")).unwrap();
        let weird = OsString::from_vec(b"bad\xff\n.png".to_vec());
        fs::write(dir.join(&weird), b"").unwrap();
        let entries = read(dir).unwrap();
        let found = |name: &OsStr| entries.iter().find(|e| e.path == dir.join(name)).unwrap().kind;
        assert_eq!(entries[0].path, dir.join("z2"));
        assert_eq!(entries[1].path, dir.join("z10"));
        assert_eq!(found(OsStr::new("img2.jpg")), Kind::Image);
        assert_eq!(found(OsStr::new("new.AVIF")), Kind::Image);
        assert_eq!(found(OsStr::new("web.webp")), Kind::Image);
        assert_eq!(found(OsStr::new("song.FLAC")), Kind::Media);
        assert_eq!(found(OsStr::new("list.m3u")), Kind::Other);
        assert_eq!(found(OsStr::new("link.jpg")), Kind::Other);
        assert_eq!(found(OsStr::new("linkdir")), Kind::Other);
        assert_eq!(found(&weird), Kind::Image);
        assert!(entries.iter().position(|e| e.path == dir.join("img2.jpg")) < entries.iter().position(|e| e.path == dir.join("img10.PNG")));
        assert!(read(&dir.join("missing")).is_err());
    }

    #[test]
    fn names_are_unambiguous_and_do_not_change_text_direction() {
        let name = OsString::from_vec(b"a\\xFF\xff\n\xe2\x80\xae".to_vec());
        assert_eq!(label(&name), "a\\\\xFF\\xff\\u{a}\\u{202e}");
        assert_eq!(label(OsStr::new("普通 name")), "普通 name");
        assert_ne!(label(OsStr::new("\\xff")), label(&OsString::from_vec(vec![0xff])));
    }

    #[test]
    fn natural_order_handles_long_numbers_and_raw_ties() {
        let cmp = |a: &str, b: &str| natural_cmp(OsStr::new(a), OsStr::new(b));
        assert_eq!(cmp("img2", "IMG10"), Ordering::Less);
        assert_eq!(cmp("a99999999999999999999", "a100000000000000000000"), Ordering::Less);
        assert_eq!(cmp("a02", "a2"), Ordering::Less);
        assert_eq!(cmp("A", "a"), Ordering::Less);
        let a = OsString::from_vec(vec![0xfe]);
        let b = OsString::from_vec(vec![0xff]);
        assert_eq!(natural_cmp(&a, &b), Ordering::Less);
    }

    #[test]
    fn sort_large_fixture() {
        let mut entries: Vec<_> = (0..100_000).rev().map(|n| Entry {
            path: PathBuf::from(format!("/fixture/item{n}")), kind: Kind::Other,
        }).collect();
        entries.sort_unstable_by(compare);
        for (n, entry) in entries.iter().enumerate() {
            assert_eq!(entry.path, PathBuf::from(format!("/fixture/item{n}")));
        }
    }
}
