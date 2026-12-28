//! Decode wl_keyboard keymaps and repeat settings.

use kbvm::lookup::LookupTable;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::time::Duration;

const MAX_KEYMAP_BYTES: u32 = 4 * 1024 * 1024;

/// Compile a compositor's XKB v1 keymap with the shared kbvm fork.
///
/// Read exactly `size` bytes without moving the shared file offset. The
/// first NUL ends the string. An unterminated string uses all the bytes.
///
/// # Errors
///
/// Returns the read error on a short or failed read, or
/// [`io::ErrorKind::InvalidData`] for a size over 4 MiB or a parse failure.
pub fn read_keymap(file: &File, size: u32) -> io::Result<LookupTable> {
    if size > MAX_KEYMAP_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the keymap is too large"));
    }
    let mut text = vec![0; size as usize];
    file.read_exact_at(&mut text, 0)?;
    let end = text.iter().position(|byte| *byte == 0).unwrap_or(text.len());
    let context = kbvm::xkb::Context::builder().build();
    let keymap = context
        .keymap_from_bytes(kbvm::xkb::diagnostic::WriteToLog, None, &text[..end])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("parse the keymap: {error}")))?;
    Ok(keymap.to_builder().build_lookup_table())
}

/// Return the initial delay and interval for a Wayland `repeat_info` event.
///
/// A nonpositive rate disables repeat. Negative delays mean immediate repeat.
#[must_use]
pub fn repeat_pace(rate: i32, delay: i32) -> Option<(Duration, Duration)> {
    (rate > 0).then(|| (Duration::from_millis(delay.max(0) as u64), Duration::from_secs(1) / rate as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_info_uses_milliseconds_and_keys_per_second() {
        assert_eq!(repeat_pace(0, 600), None);
        assert_eq!(repeat_pace(-1, 600), None);
        assert_eq!(repeat_pace(25, -1), Some((Duration::ZERO, Duration::from_millis(40))));
        assert_eq!(repeat_pace(30, 500), Some((Duration::from_millis(500), Duration::from_nanos(33_333_333))));
    }
}
