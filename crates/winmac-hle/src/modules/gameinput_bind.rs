//! `controls.ini`: the keyboard and mouse bindings and options. The actions, their names and their defaults are
//! the "Classic PC" profile of earlier GPL-3.0-or-later projects (see NOTICE), for
//! the title's Default controller scheme: A jumps, L3 sprints, B crouches, X is melee, Y enters and interacts.
//!
//! The file is `WINMAC_CONTROLS_FILE`, else `%LOCALAPPDATA%\winmac\data\controls.ini`; it is written with every
//! line commented out on the first run. A line in it replaces that action's keys; `none` unbinds.

use std::collections::HashMap;

const DEFAULTS: &str = include_str!("controls-defaults.txt");

// GameInput bits from MENU through RIGHT_STICK, in order.
const PAD: [&str; 14] = [
    "menu", "view", "a", "b", "x", "y", "up", "down", "left", "right", "lb", "rb", "l3", "r3",
];

fn button(name: &str) -> Option<usize> {
    PAD.iter().position(|b| b.eq_ignore_ascii_case(name))
}

/// (option, default).
pub(super) const OPTIONS: &[(&str, f32)] = &[
    ("sensitivity", 1.0),
    ("ads_sensitivity", 1.0),
    ("map_drag_speed", 1.0),
    ("invert_y", 0.0),
    ("wheel_invert", 0.0),
    ("keyboard_driving", 1.0),
    ("vehicle_auto_center", 1.0),
    ("walk_scale", 0.4),
    ("soft_trigger_scale", 0.45),
    ("lmb_melee", 1.0),
    ("wheel_radial_panels", 0.0),
    ("stick_drag_range", 400.0),
    ("flight_mouse", 1.0),
    ("scroll_zoom", 1.0),
    // `spin`: 0 turns the sticks up, left, down (anticlockwise), 1 the other way.
    ("spin_flip", 0.0),
];

/// The virtual key of a binding's name; the mouse's buttons are the Windows codes 1, 2, 4, 5, 6.
pub(super) fn key_code(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_uppercase();
    if let [c] = name.as_bytes()
        && (c.is_ascii_alphanumeric())
    {
        return Some(*c);
    }
    if let Some(n) = name
        .strip_prefix("NUM")
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| *n <= 9)
    {
        return Some(0x60 + n);
    }
    if let Some(n) = name
        .strip_prefix('F')
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=12).contains(n))
    {
        return Some(0x6F + n);
    }
    Some(match name.as_str() {
        "MOUSE1" => 0x01,
        "MOUSE2" => 0x02,
        "MOUSE3" => 0x04,
        "MOUSE4" => 0x05,
        "MOUSE5" => 0x06,
        "BACKSPACE" => 0x08,
        "TAB" => 0x09,
        "ENTER" => 0x0D,
        "SHIFT" => 0x10,
        "CTRL" => 0x11,
        "ALT" => 0x12,
        "CAPSLOCK" => 0x14,
        "ESC" => 0x1B,
        "SPACE" => 0x20,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "LSHIFT" => 0xA0,
        "RSHIFT" => 0xA1,
        "LCTRL" => 0xA2,
        "RCTRL" => 0xA3,
        "LALT" => 0xA4,
        "RALT" => 0xA5,
        "NUMMULTIPLY" => 0x6A,
        "NUMADD" => 0x6B,
        "NUMSUBTRACT" => 0x6D,
        "NUMDECIMAL" => 0x6E,
        "NUMDIVIDE" => 0x6F,
        _ => return None,
    })
}

/// Shift, Ctrl and Alt stand for either side's key.
fn codes(list: &str) -> Vec<u8> {
    list.split(',')
        .filter_map(key_code)
        .flat_map(|vk| match vk {
            0x10 => vec![0xA0, 0xA1],
            0x11 => vec![0xA2, 0xA3],
            0x12 => vec![0xA4, 0xA5],
            vk => vec![vk],
        })
        .collect()
}

#[derive(Clone, Debug)]
pub(super) struct Bindings {
    keys: HashMap<&'static str, Vec<u8>>,
    buttons: [u32; PAD.len()],
    options: HashMap<&'static str, f32>,
}

impl Default for Bindings {
    fn default() -> Self {
        Self::parse("")
    }
}

impl Bindings {
    /// The defaults with `text`'s lines over them.
    pub(super) fn parse(text: &str) -> Self {
        let mut keys: HashMap<_, _> = DEFAULTS.lines()
            .filter_map(|line| line.split_once(" = "))
            .filter(|(name, _)| !name.starts_with("pad_"))
            .map(|(name, list)| (name, codes(list)))
            .collect();
        let mut buttons = std::array::from_fn(|i| 1 << i);
        let mut options: HashMap<&'static str, f32> = OPTIONS.iter().copied().collect();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split(';').next().unwrap_or_default().trim();
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
            if let Some(index) = name.strip_prefix("pad_").and_then(button) {
                if value.eq_ignore_ascii_case("none") {
                    buttons[index] = 0;
                } else if let Some(to) = button(value) {
                    buttons[index] = 1 << to;
                }
            } else if let Some(action) = keys.get_mut(name.as_str()) {
                let found = codes(value);
                if !found.is_empty() || value.eq_ignore_ascii_case("none") {
                    *action = found;
                }
            } else if let Some(&(option, _)) = OPTIONS.iter().find(|o| o.0 == name)
                && let Ok(v) = value.parse::<f32>()
                && v.is_finite()
            {
                options.insert(option, v);
            }
        }
        Self { keys, options, buttons }
    }

    pub(super) fn remap(&self, mut bits: u32) -> u32 {
        let mut mapped = 0;
        while bits != 0 {
            mapped |= self.buttons[bits.trailing_zeros() as usize];
            bits &= bits - 1;
        }
        mapped
    }

    pub(super) fn keys(&self, action: &str) -> &[u8] {
        self.keys.get(action).map_or(&[], Vec::as_slice)
    }

    pub(super) fn held(&self, action: &str, down: &[u8]) -> bool {
        self.keys(action).iter().any(|vk| down.contains(vk))
    }

    pub(super) fn option(&self, name: &str) -> f32 {
        self.options.get(name).copied().unwrap_or(0.0)
    }

    pub(super) fn set_option(&mut self, name: &str, value: f32) {
        if let Some(&(option, _)) = OPTIONS.iter().find(|o| o.0 == name) {
            self.options.insert(option, value);
        }
    }

    /// The file's first text: every action and option, commented out.
    pub(super) fn template() -> String {
        let mut text = String::from(
            "; WinMac controls. Remove the ';' in front of a line to change it, then restart the game.\n\
             ; Keys: letters, digits, NUM0-NUM9, NUMADD, NUMSUBTRACT, F1-F12, SPACE, SHIFT, CTRL, ALT, TAB, ENTER,\n\
             ; ESC, BACKSPACE, CAPSLOCK, UP, DOWN, LEFT, RIGHT, MOUSE1-MOUSE5. Several: F, E. Unbind: none.\n\
             ; The action names are the pad button they press (sprint = A, crouch = L3, reload = B, jump = X).\n\n",
        );
        for (name, value) in OPTIONS {
            text.push_str(&format!("; {name} = {value}\n"));
        }
        text.push('\n');
        for line in DEFAULTS.lines() {
            text.push_str(&format!("; {line}\n"));
        }
        text
    }
}

/// Set when the settings menu rewrote the file: the input poll reloads it at its next gameplay poll, without
/// waiting for the watcher.
pub(super) static REWRITTEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The keyboard and mouse actions (not the pad mapping), in the defaults' order, with their default keys.
pub(super) fn actions() -> impl Iterator<Item = (&'static str, &'static str)> {
    DEFAULTS
        .lines()
        .filter_map(|line| line.split_once(" = "))
        .filter(|(name, _)| !name.starts_with("pad_"))
}

/// A virtual key's name in the file; either side's Shift, Ctrl and Alt are the plain name.
pub(super) fn key_name(vk: u8) -> Option<&'static str> {
    const LETTERS: [&str; 36] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L",
        "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    const NUMS: [&str; 10] = ["NUM0", "NUM1", "NUM2", "NUM3", "NUM4", "NUM5", "NUM6", "NUM7", "NUM8", "NUM9"];
    const FS: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    Some(match vk {
        b'0'..=b'9' => LETTERS[usize::from(vk - b'0')],
        b'A'..=b'Z' => LETTERS[usize::from(vk - b'A') + 10],
        0x60..=0x69 => NUMS[usize::from(vk - 0x60)],
        0x70..=0x7B => FS[usize::from(vk - 0x70)],
        0x01 => "MOUSE1",
        0x02 => "MOUSE2",
        0x04 => "MOUSE3",
        0x05 => "MOUSE4",
        0x06 => "MOUSE5",
        0x08 => "BACKSPACE",
        0x09 => "TAB",
        0x0D => "ENTER",
        0x10 | 0xA0 | 0xA1 => "SHIFT",
        0x11 | 0xA2 | 0xA3 => "CTRL",
        0x12 | 0xA4 | 0xA5 => "ALT",
        0x14 => "CAPSLOCK",
        0x1B => "ESC",
        0x20 => "SPACE",
        0x21 => "PAGEUP",
        0x22 => "PAGEDOWN",
        0x23 => "END",
        0x24 => "HOME",
        0x25 => "LEFT",
        0x26 => "UP",
        0x27 => "RIGHT",
        0x28 => "DOWN",
        0x2D => "INSERT",
        0x2E => "DELETE",
        0x6A => "NUMMULTIPLY",
        0x6B => "NUMADD",
        0x6D => "NUMSUBTRACT",
        0x6E => "NUMDECIMAL",
        0x6F => "NUMDIVIDE",
        _ => return None,
    })
}

/// The name of the action an uncommented line binds, lower case.
fn line_action(line: &str) -> Option<String> {
    let line = line.split(';').next().unwrap_or_default();
    let (name, _) = line.split_once('=')?;
    Some(name.trim().to_ascii_lowercase())
}

/// Each action's keys as the file has them over the defaults (as written, upper case), and whether the file's
/// own line sets them.
pub(super) fn key_texts(text: &str) -> Vec<(&'static str, String, bool)> {
    actions()
        .map(|(action, default)| {
            let own = text
                .trim_start_matches('\u{feff}')
                .lines()
                .filter(|line| line_action(line).as_deref() == Some(action))
                .filter_map(|line| line.split(';').next()?.split_once('=').map(|(_, v)| v.trim().to_ascii_uppercase()))
                .filter(|v| !codes(v).is_empty() || v.eq_ignore_ascii_case("none"))
                .last();
            match own {
                Some(keys) if !same(&keys, default) => (action, keys, true),
                _ => (action, default.to_ascii_uppercase(), false),
            }
        })
        .collect()
}

/// Two key lists that bind the same keys, in the same order.
fn same(a: &str, b: &str) -> bool {
    let list = |s: &str| s.split(',').map(|k| k.trim().to_ascii_uppercase()).collect::<Vec<_>>();
    list(a) == list(b)
}

/// `text` with `action` bound to `keys`: its last line replaced (earlier ones commented out), or a line added. With
/// `None` or the default's keys, every line of it is commented out, so the default (now and in later releases) holds.
pub(super) fn rewrite(text: &str, action: &str, keys: Option<&str>) -> String {
    let default = actions().find(|(name, _)| *name == action).map(|(_, keys)| keys);
    let keys = keys.filter(|k| default.is_none_or(|d| !same(k, d)));
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split(newline).map(str::to_owned).collect();
    let own: Vec<usize> = (0..lines.len()).filter(|&i| line_action(&lines[i]).as_deref() == Some(action)).collect();
    for &i in &own {
        lines[i] = format!("; {}", lines[i]);
    }
    if let Some(keys) = keys {
        let line = format!("{action} = {}", keys.trim().to_ascii_uppercase());
        match own.last() {
            Some(&i) => lines[i] = line,
            None => {
                let at = if lines.last().is_some_and(String::is_empty) { lines.len() - 1 } else { lines.len() };
                lines.insert(at, line);
            }
        }
    }
    lines.join(newline)
}

/// Binds `action` to `keys` in the file (`None`: back to the default) and has the input poll reload it.
pub(super) fn set_keys(action: &str, keys: Option<&str>) -> std::io::Result<()> {
    let path = path().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Bindings::template(),
        Err(e) => return Err(e),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, rewrite(&text, action, keys))?;
    REWRITTEN.store(true, std::sync::atomic::Ordering::Release);
    tracing::info!(action, ?keys, path = %path.display(), "controls: set from the settings menu");
    Ok(())
}

/// Resolves the `controls.ini` path, if available.
pub(super) fn path() -> Option<std::path::PathBuf> {
    std::env::var_os("WINMAC_CONTROLS_FILE")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|d| {
                std::path::PathBuf::from(d)
                    .join("winmac")
                    .join("data")
                    .join("controls.ini")
            })
        })
}

/// Debounced hot-reload watcher for `controls.ini` (polls mtime at most every 500 ms).
pub(super) struct Watcher {
    path: Option<std::path::PathBuf>,
    last_check: std::time::Instant,
    last_modified: Option<std::time::SystemTime>,
}

impl Default for Watcher {
    fn default() -> Self {
        let path = path();
        let last_modified = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        Self { path, last_check: std::time::Instant::now(), last_modified }
    }
}

impl Watcher {
    /// Checks for an updated `controls.ini` at most every 500 ms; returns
    /// freshly parsed `Bindings` when the file's modification time changes.
    pub(super) fn poll(&mut self) -> Option<Bindings> {
        let path = self.path.as_ref()?;
        let now = std::time::Instant::now();
        if now.duration_since(self.last_check) < std::time::Duration::from_millis(500) {
            return None;
        }
        self.last_check = now;
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        if self.last_modified == Some(modified) {
            return None;
        }
        self.last_modified = Some(modified);
        let text = std::fs::read_to_string(path).ok()?;
        tracing::info!(path = %path.display(), "controls: reloaded after edit");
        Some(Bindings::parse(&text))
    }
}

/// Reads the file, writing the template when there is none.
pub(super) fn load() -> Bindings {
    let Some(path) = path() else {
        return Bindings::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            tracing::info!(path = %path.display(), "controls: read");
            Bindings::parse(&text)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::write(&path, Bindings::template()) {
                tracing::warn!(path = %path.display(), error = %e, "controls: the template was not written");
            }
            Bindings::default()
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "controls: not read");
            Bindings::default()
        }
    }
}

#[test]
fn controller_mapping_is_simultaneous_and_independent_of_keys() {
    use super::{A, B, LEFT_SHOULDER, MENU, RIGHT_STICK};
    let map = Bindings::parse("pad_a = B\npad_b = a\npad_lb = none\npad_menu = typo\nmove_up = I");
    assert_eq!(map.remap(A | LEFT_SHOULDER | MENU), B | MENU);
    assert_eq!(map.remap(B | RIGHT_STICK), A | RIGHT_STICK);
    assert!(map.held("move_up", b"I"));
    assert_eq!(Bindings::default().remap(0x3fff), 0x3fff);
}

#[test]
fn the_menu_rewrites_one_action_and_keeps_the_rest() {
    let file = "; WinMac controls\r\nsensitivity = 2\r\njump = X ; mine\r\n; cover = Q, MOUSE5\r\n";
    let set = rewrite(file, "cover", Some("mouse5"));
    assert_eq!(set, "; WinMac controls\r\nsensitivity = 2\r\njump = X ; mine\r\n; cover = Q, MOUSE5\r\ncover = MOUSE5\r\n");
    let reset = rewrite(&set, "jump", None);
    assert!(reset.contains("; jump = X ; mine") && reset.contains("sensitivity = 2"));
    // The default's own keys are a default, not a binding of the player's.
    assert_eq!(rewrite(&reset, "cover", Some("Q, MOUSE5")), reset.replace("\r\ncover = MOUSE5", "\r\n; cover = MOUSE5"));
    let texts = key_texts(&set);
    assert!(texts.contains(&("jump", "X".into(), true)) && texts.contains(&("cover", "MOUSE5".into(), true)));
    assert!(key_texts("").iter().all(|(_, _, own)| !own));
    let parsed = Bindings::parse(&set);
    assert_eq!(parsed.keys("cover"), [0x06]);
    for vk in [b'A', b'7', 0x20, 0x06, 0xA0, 0x61, 0x70] {
        let name = key_name(vk).unwrap();
        assert!(codes(name).contains(&vk) || (vk == 0xA0 && codes(name).contains(&0xA1)), "{name}");
    }
}
