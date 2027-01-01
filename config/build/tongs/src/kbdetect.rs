//! Physical-keyboard detection for OSK auto-show
//! suppression (Steam-OSK replication spec 3.7): if a real
//! keyboard is attached, summoning the on-screen keyboard on
//! every text focus is a nuisance — SteamOS users have asked
//! Valve for exactly this suppression for years. The check
//! runs at auto-show decision time (imbridge events are rare,
//! a sysfs scan is cheap): any evdev device that (a) is not
//! one of the handheld's built-in or virtual interfaces and
//! (b) exposes a real keyboard's key set counts.

/// Built-in and virtual devices that must never count as an
/// attached keyboard. The Ally's own keyboard controller
/// ("ROG Ally Keyboard", the N-KEY interface) is permanently
/// present and is part of the device, not an attachment.
const BUILTIN_NAMES: &[&str] = &[
    "Power Button",
    "Sleep Button",
    "Video Bus",
    "PC Speaker",
    "Asus WMI hotkeys",
    "AT Translated Set 2 keyboard",
    "ROG Ally Keyboard",
    "ROG Ally Mouse",
];

fn is_builtin_or_virtual(name: &str) -> bool {
    if BUILTIN_NAMES.contains(&name) {
        return true;
    }
    let lower = name.to_lowercase();
    lower.contains("inputplumber")
        || lower.contains("ydotool")
        || lower.contains("virtual")
        || lower.contains("hd-audio")
        || lower.contains("x-box 360 pad")
        || lower.contains("touchscreen")
}

/// Letter/digit key codes whose presence marks a real
/// keyboard: KEY_1..KEY_0 (2..=11), KEY_Q..KEY_P (16..=25),
/// KEY_A..KEY_L (30..=38), KEY_Z..KEY_M (44..=50).
fn letter_key_bits() -> Vec<u32> {
    let mut v = Vec::new();
    v.extend(2..=11);
    v.extend(16..=25);
    v.extend(30..=38);
    v.extend(44..=50);
    v
}

/// Does a sysfs `capabilities/key` bitmap (hex words, most
/// significant word first, space-separated) have bit `bit`
/// set?
fn bitmap_has(bitmap: &str, bit: u32) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().collect();
    let word_idx = (bit / 64) as usize;
    if word_idx >= words.len() {
        return false;
    }
    // Words are printed most-significant first.
    let word = words[words.len() - 1 - word_idx];
    let Ok(v) = u64::from_str_radix(word, 16) else {
        return false;
    };
    v & (1u64 << (bit % 64)) != 0
}

/// The classification core, split out for tests: a device is
/// an attached physical keyboard when its name is not a
/// built-in/virtual interface and its key bitmap carries at
/// least 10 of the letter/digit keys (a real keyboard carries
/// all of them; a gamepad or mouse carries none of them).
pub fn classifies_as_keyboard(name: &str, key_bitmap: &str) -> bool {
    if is_builtin_or_virtual(name) {
        return false;
    }
    let hits = letter_key_bits()
        .iter()
        .filter(|&&b| bitmap_has(key_bitmap, b))
        .count();
    hits >= 10
}

/// Scan the seat's evdev devices for an attached physical
/// keyboard.
pub fn physical_keyboard_present() -> bool {
    let Ok(dir) = std::fs::read_dir("/sys/class/input") else {
        return false;
    };
    for entry in dir.flatten() {
        let fname = entry.file_name();
        let fname = fname.to_string_lossy();
        if !fname.starts_with("event") {
            continue;
        }
        let dev = entry.path().join("device");
        let (Ok(name), Ok(bitmap)) = (
            std::fs::read_to_string(dev.join("name")),
            std::fs::read_to_string(dev.join("capabilities/key")),
        ) else {
            continue;
        };
        if classifies_as_keyboard(name.trim(), bitmap.trim()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a capabilities/key bitmap string with the given
    /// bits set (6 words cover the letter range and the
    /// button range above it).
    fn bitmap_with(bits: &[u32]) -> String {
        let mut words = [0u64; 6];
        for &b in bits {
            words[(b / 64) as usize] |= 1u64 << (b % 64);
        }
        // Most significant word first.
        words
            .iter()
            .rev()
            .map(|w| format!("{w:x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn a_full_keyboard_bitmap_classifies() {
        let bm = bitmap_with(&letter_key_bits());
        assert!(classifies_as_keyboard("Logitech USB Keyboard", &bm));
        assert!(classifies_as_keyboard("HHKB-Studio1", &bm));
    }

    #[test]
    fn builtin_and_virtual_names_never_classify() {
        let bm = bitmap_with(&letter_key_bits());
        for name in [
            "ROG Ally Keyboard",
            "AT Translated Set 2 keyboard",
            "InputPlumber Keyboard",
            "ydotoold virtual device",
        ] {
            assert!(!classifies_as_keyboard(name, &bm), "{name}");
        }
    }

    #[test]
    fn a_pad_or_mouse_does_not_classify() {
        // Buttons live above the letter range; a mouse's
        // bitmap has no letter keys at all.
        let bm = bitmap_with(&[0x110, 0x111, 0x130]);
        assert!(!classifies_as_keyboard("USB Optical Mouse", &bm));
        assert!(!classifies_as_keyboard("Wireless Controller", &bm));
    }

    #[test]
    fn bitmap_words_are_most_significant_first() {
        // Bit 30 (KEY_A) is in word 0, printed last.
        let bm = bitmap_with(&[30]);
        assert!(bitmap_has(&bm, 30));
        assert!(!bitmap_has(&bm, 31));
        // Bit 100 is in word 1, printed second-to-last.
        let bm = bitmap_with(&[100]);
        assert!(bitmap_has(&bm, 100));
        assert!(!bitmap_has(&bm, 30));
    }
}
