//! Global shortcuts: which ones make sense, what they're called, and claiming them from Windows.
use serde::{Deserialize, Serialize};
use windows::Win32::{Foundation::HWND, UI::Input::KeyboardAndMouse::*};

/// The two things a shortcut can do. Doubles as the index into lists of both.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Which {
    Share,
    Watch,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Hotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Windows' number for the main key.
    pub key: u16,
}

const fn ctrl(key: VIRTUAL_KEY) -> Hotkey {
    Hotkey { ctrl: true, shift: false, alt: false, key: key.0 }
}
pub const DEFAULTS: [Hotkey; 2] = [ctrl(VK_F9), ctrl(VK_F10)];

pub fn defaults() -> [Hotkey; 2] {
    DEFAULTS
}

impl Hotkey {
    /// `key` together with whatever Ctrl, Shift and Alt are doing right now.
    pub fn pressed(key: u16) -> Self {
        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        Self { ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt: down(VK_MENU), key }
    }

    /// Why this would be a bad shortcut, if it is one. It works in every app, so it must not
    /// swallow anything people normally type or press.
    pub fn problem(&self) -> Option<&'static str> {
        let f_key = (VK_F1.0..=VK_F24.0).contains(&self.key);
        if self.alt && self.key == VK_F4.0 {
            return Some("Alt+F4 closes windows. Try a different one.");
        }
        let held = [self.ctrl, self.shift, self.alt].iter().filter(|x| **x).count();
        if !f_key && held < 2 {
            return Some("Use an F key, or hold two of Ctrl, Shift and Alt with another key.");
        }
        None
    }

    pub fn name(&self) -> String {
        let mut s = String::new();
        for (on, n) in [(self.ctrl, "Ctrl+"), (self.shift, "Shift+"), (self.alt, "Alt+")] {
            if on {
                s += n;
            }
        }
        s + &key_name(self.key)
    }

    pub fn register(&self, main: HWND, id: i32) -> bool {
        let mut m = MOD_NOREPEAT;
        for (on, f) in [(self.ctrl, MOD_CONTROL), (self.shift, MOD_SHIFT), (self.alt, MOD_ALT)] {
            if on {
                m |= f;
            }
        }
        unsafe { RegisterHotKey(Some(main), id, m, self.key as u32) }.is_ok()
    }
}

pub fn is_modifier(key: u16) -> bool {
    [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
        .iter()
        .any(|k| k.0 == key)
}

fn key_name(key: u16) -> String {
    match key {
        k if (VK_F1.0..=VK_F24.0).contains(&k) => format!("F{}", k - VK_F1.0 + 1),
        0x30..=0x39 | 0x41..=0x5A => (key as u8 as char).to_string(),
        _ => unsafe {
            let scan = MapVirtualKeyW(key as u32, MAPVK_VK_TO_VSC_EX);
            // Keys such as Insert share a number with the number pad and are told apart by a prefix.
            let extended = scan >> 8 == 0xE0;
            let mut b = [0u16; 40];
            let n = GetKeyNameTextW(((scan & 0xff) << 16 | (extended as u32) << 24) as i32, &mut b);
            if n > 0 { String::from_utf16_lossy(&b[..n as usize]) } else { format!("key {key}") }
        },
    }
}

/// Claims both shortcuts, releasing earlier ones. If another app has one, tries it with Shift or Alt added.
/// Returns what we really got.
pub fn claim(main: HWND, ids: [i32; 2], wanted: [Hotkey; 2]) -> [Option<Hotkey>; 2] {
    release(main, ids);
    // Exact ones first, so a stand-in for one never takes the other's place.
    let mut got = [0, 1].map(|i| wanted[i].register(main, ids[i]).then_some(wanted[i]));
    for i in 0..2 {
        if got[i].is_none() {
            let w = wanted[i];
            got[i] = [Hotkey { shift: true, ..w }, Hotkey { alt: true, ..w }]
                .into_iter()
                .find(|k| *k != w && k.problem().is_none() && k.register(main, ids[i]));
        }
    }
    got
}

pub fn release(main: HWND, ids: [i32; 2]) {
    for id in ids {
        let _ = unsafe { UnregisterHotKey(Some(main), id) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_read_naturally() {
        assert_eq!(DEFAULTS.map(|k| k.name()), ["Ctrl+F9", "Ctrl+F10"]);
        let k = Hotkey { ctrl: true, shift: true, alt: false, key: 0x4B };
        assert_eq!(k.name(), "Ctrl+Shift+K");
    }

    #[test]
    fn shortcuts_that_would_break_typing_are_refused() {
        let k = |ctrl, shift, alt, key| Hotkey { ctrl, shift, alt, key }.problem().is_none();
        assert!(k(true, false, false, VK_F9.0) && k(false, false, false, VK_F8.0) && k(true, true, false, 0x4B));
        assert!(!k(false, false, false, 0x4B), "plain K");
        assert!(!k(false, true, false, 0x4B), "capital K");
        assert!(!k(true, false, false, 0x43), "copy");
        assert!(!k(false, false, true, VK_F4.0), "close window");
    }
}
