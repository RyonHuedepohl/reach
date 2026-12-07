//! USB HID keyboard usages, and the platform virtual-key codes they become.

use egui::Key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostKey {
    pub vk: u16,
    pub extended: bool,
    pub mac: Option<u16>,
}

pub fn host_key(hid: u16) -> Option<HostKey> {
    let (vk, extended, mac) = match hid {
        0x04 => (0x41, false, Some(0x00)), // A
        0x05 => (0x42, false, Some(0x0b)), // B
        0x06 => (0x43, false, Some(0x08)), // C
        0x07 => (0x44, false, Some(0x02)), // D
        0x08 => (0x45, false, Some(0x0e)), // E
        0x09 => (0x46, false, Some(0x03)), // F
        0x0a => (0x47, false, Some(0x05)), // G
        0x0b => (0x48, false, Some(0x04)), // H
        0x0c => (0x49, false, Some(0x22)), // I
        0x0d => (0x4a, false, Some(0x26)), // J
        0x0e => (0x4b, false, Some(0x28)), // K
        0x0f => (0x4c, false, Some(0x25)), // L
        0x10 => (0x4d, false, Some(0x2e)), // M
        0x11 => (0x4e, false, Some(0x2d)), // N
        0x12 => (0x4f, false, Some(0x1f)), // O
        0x13 => (0x50, false, Some(0x23)), // P
        0x14 => (0x51, false, Some(0x0c)), // Q
        0x15 => (0x52, false, Some(0x0f)), // R
        0x16 => (0x53, false, Some(0x01)), // S
        0x17 => (0x54, false, Some(0x11)), // T
        0x18 => (0x55, false, Some(0x20)), // U
        0x19 => (0x56, false, Some(0x09)), // V
        0x1a => (0x57, false, Some(0x0d)), // W
        0x1b => (0x58, false, Some(0x07)), // X
        0x1c => (0x59, false, Some(0x10)), // Y
        0x1d => (0x5a, false, Some(0x06)), // Z
        0x1e => (0x31, false, Some(0x12)), // 1
        0x1f => (0x32, false, Some(0x13)), // 2
        0x20 => (0x33, false, Some(0x14)), // 3
        0x21 => (0x34, false, Some(0x15)), // 4
        0x22 => (0x35, false, Some(0x17)), // 5
        0x23 => (0x36, false, Some(0x16)), // 6
        0x24 => (0x37, false, Some(0x1a)), // 7
        0x25 => (0x38, false, Some(0x1c)), // 8
        0x26 => (0x39, false, Some(0x19)), // 9
        0x27 => (0x30, false, Some(0x1d)), // 0
        0x28 => (0x0d, false, Some(0x24)), // Enter
        0x29 => (0x1b, false, Some(0x35)), // Escape
        0x2a => (0x08, false, Some(0x33)), // Backspace
        0x2b => (0x09, false, Some(0x30)), // Tab
        0x2c => (0x20, false, Some(0x31)), // Space
        0x2d => (0xbd, false, Some(0x1b)), // Minus
        0x2e => (0xbb, false, Some(0x18)), // Equals
        0x2f => (0xdb, false, Some(0x21)), // [
        0x30 => (0xdd, false, Some(0x1e)), // ]
        0x31 => (0xdc, false, Some(0x2a)), // Backslash
        0x33 => (0xba, false, Some(0x29)), // Semicolon
        0x34 => (0xde, false, Some(0x27)), // Quote
        0x35 => (0xc0, false, Some(0x32)), // Grave
        0x36 => (0xbc, false, Some(0x2b)), // Comma
        0x37 => (0xbe, false, Some(0x2f)), // Period
        0x38 => (0xbf, false, Some(0x2c)), // Slash
        0x39 => (0x14, false, Some(0x39)), // Caps Lock
        0x3a => (0x70, false, Some(0x7a)), // F1
        0x3b => (0x71, false, Some(0x78)),
        0x3c => (0x72, false, Some(0x63)),
        0x3d => (0x73, false, Some(0x76)),
        0x3e => (0x74, false, Some(0x60)),
        0x3f => (0x75, false, Some(0x61)),
        0x40 => (0x76, false, Some(0x62)),
        0x41 => (0x77, false, Some(0x64)),
        0x42 => (0x78, false, Some(0x65)),
        0x43 => (0x79, false, Some(0x6d)),
        0x44 => (0x7a, false, Some(0x67)),
        0x45 => (0x7b, false, Some(0x6f)), // F12
        0x49 => (0x2d, true, Some(0x72)),  // Insert
        0x4a => (0x24, true, Some(0x73)),  // Home
        0x4b => (0x21, true, Some(0x74)),  // Page Up
        0x4c => (0x2e, true, Some(0x75)),  // Delete
        0x4d => (0x23, true, Some(0x77)),  // End
        0x4e => (0x22, true, Some(0x79)),  // Page Down
        0x4f => (0x27, true, Some(0x7c)),  // Right
        0x50 => (0x25, true, Some(0x7b)),  // Left
        0x51 => (0x28, true, Some(0x7d)),  // Down
        0x52 => (0x26, true, Some(0x7e)),  // Up
        0xe0 => (0xa2, false, Some(0x3b)), // Left Ctrl
        0xe1 => (0xa0, false, Some(0x38)), // Left Shift
        0xe2 => (0xa4, false, Some(0x3a)), // Left Alt
        0xe3 => (0x5b, true, Some(0x37)),  // Left Meta
        0xe4 => (0xa3, true, Some(0x3e)),  // Right Ctrl
        0xe5 => (0xa1, false, Some(0x3c)), // Right Shift
        0xe6 => (0xa5, true, Some(0x3d)),  // Right Alt
        0xe7 => (0x5c, true, Some(0x36)),  // Right Meta
        _ => return None,
    };
    Some(HostKey { vk, extended, mac })
}

pub fn hid_from_egui(key: Key) -> Option<u16> {
    Some(match key {
        Key::A => 0x04,
        Key::B => 0x05,
        Key::C => 0x06,
        Key::D => 0x07,
        Key::E => 0x08,
        Key::F => 0x09,
        Key::G => 0x0a,
        Key::H => 0x0b,
        Key::I => 0x0c,
        Key::J => 0x0d,
        Key::K => 0x0e,
        Key::L => 0x0f,
        Key::M => 0x10,
        Key::N => 0x11,
        Key::O => 0x12,
        Key::P => 0x13,
        Key::Q => 0x14,
        Key::R => 0x15,
        Key::S => 0x16,
        Key::T => 0x17,
        Key::U => 0x18,
        Key::V => 0x19,
        Key::W => 0x1a,
        Key::X => 0x1b,
        Key::Y => 0x1c,
        Key::Z => 0x1d,
        Key::Num1 => 0x1e,
        Key::Num2 => 0x1f,
        Key::Num3 => 0x20,
        Key::Num4 => 0x21,
        Key::Num5 => 0x22,
        Key::Num6 => 0x23,
        Key::Num7 => 0x24,
        Key::Num8 => 0x25,
        Key::Num9 => 0x26,
        Key::Num0 => 0x27,
        Key::Enter => 0x28,
        Key::Escape => 0x29,
        Key::Backspace => 0x2a,
        Key::Tab => 0x2b,
        Key::Space => 0x2c,
        Key::Minus => 0x2d,
        Key::Plus | Key::Equals => 0x2e,
        Key::OpenBracket => 0x2f,
        Key::CloseBracket => 0x30,
        Key::Backslash | Key::Pipe => 0x31,
        Key::Semicolon | Key::Colon => 0x33,
        Key::Quote => 0x34,
        Key::Backtick => 0x35,
        Key::Comma => 0x36,
        Key::Period => 0x37,
        Key::Slash | Key::Questionmark => 0x38,
        Key::F1 => 0x3a,
        Key::F2 => 0x3b,
        Key::F3 => 0x3c,
        Key::F4 => 0x3d,
        Key::F5 => 0x3e,
        Key::F6 => 0x3f,
        Key::F7 => 0x40,
        Key::F8 => 0x41,
        Key::F9 => 0x42,
        Key::F10 => 0x43,
        Key::F11 => 0x44,
        Key::F12 => 0x45,
        Key::Insert => 0x49,
        Key::Home => 0x4a,
        Key::PageUp => 0x4b,
        Key::Delete => 0x4c,
        Key::End => 0x4d,
        Key::PageDown => 0x4e,
        Key::ArrowRight => 0x4f,
        Key::ArrowLeft => 0x50,
        Key::ArrowDown => 0x51,
        Key::ArrowUp => 0x52,
        _ => return None,
    })
}

pub fn modifier_bits(modifiers: egui::Modifiers) -> u8 {
    let mut bits = 0;
    if modifiers.shift {
        bits |= 1;
    }
    if modifiers.ctrl {
        bits |= 2;
    }
    if modifiers.alt {
        bits |= 4;
    }
    if modifiers.command || modifiers.mac_cmd {
        bits |= 8;
    }
    bits
}

/// HID usages for Shift, Ctrl, Alt, and Meta, matching `modifier_bits`.
pub fn modifier_hid(bit: u8) -> Option<u16> {
    Some(match bit {
        1 => 0xe1,
        2 => 0xe0,
        4 => 0xe2,
        8 => 0xe3,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letter_a_is_hid_and_virtual_key() {
        assert_eq!(hid_from_egui(Key::A), Some(0x04));
        let key = host_key(0x04).unwrap();
        assert_eq!(key.vk, 0x41);
        assert_eq!(key.mac, Some(0x00));
        assert!(!key.extended);
    }

    #[test]
    fn arrows_are_extended_windows_keys() {
        let right = host_key(hid_from_egui(Key::ArrowRight).unwrap()).unwrap();
        assert_eq!(right.vk, 0x27);
        assert!(right.extended);
    }

    #[test]
    fn enter_round_trips() {
        assert_eq!(hid_from_egui(Key::Enter), Some(0x28));
        assert_eq!(host_key(0x28).unwrap().vk, 0x0d);
    }
}
