//! Follow real input before merging devices into the single player slot.
//! The UI callback reads one atomic. It never polls a controller or takes a hub lock.
use super::{KeyState, PADS, PadState};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use winmac_game::prompts::{self, Style};

static AUTO: AtomicBool = AtomicBool::new(false);
static LAST: AtomicU8 = AtomicU8::new(0);
const XBOX: u8 = 0;
const NATIVE: u8 = 1;
const KEYS: u8 = 2;

pub fn enable() {
    if let Some((keys, menu)) = super::bound_keys() {
        prompts::use_bound_keys(keys, menu);
        if let Some(spin) = super::spin_key() {
            prompts::use_spin_key(spin);
        }
    }
    AUTO.store(true, Ordering::Relaxed);
}

pub fn current() -> Option<Style> {
    style(LAST.load(Ordering::Relaxed), super::menu_prompts())
}

fn style(last: u8, menu: bool) -> Option<Style> {
    match last {
        NATIVE => Some(Style::PlayStation),
        KEYS if menu => Some(Style::MenuKeys),
        KEYS => Some(Style::KeyCaps),
        _ => None,
    }
}

fn moved(before: PadState, after: PadState) -> bool {
    let axes = |s: PadState| {
        [
            s.left_x,
            s.left_y,
            s.right_x,
            s.right_y,
            s.left_trigger,
            s.right_trigger,
        ]
    };
    after.buttons & !before.buttons != 0
        || axes(after)
            .into_iter()
            .zip(axes(before))
            .any(|(a, b)| a.abs() > 0.3 && (b.abs() <= 0.3 || (a - b).abs() > 0.15))
}

#[derive(Default)]
pub(super) struct Tracker {
    pads: [Option<PadState>; PADS],
    mouse: PadState,
    keys: Vec<u8>,
    connection: u64,
    last: u8,
}

impl Tracker {
    pub(super) fn poll(
        &mut self,
        pads: [Option<PadState>; PADS],
        keys: &[KeyState],
        mouse: PadState,
        connection: u64,
        scripted: &[u8],
    ) {
        if AUTO.load(Ordering::Relaxed) {
            self.update(pads, keys, mouse, connection, scripted);
            LAST.store(self.last, Ordering::Relaxed);
        }
    }

    fn update(
        &mut self,
        pads: [Option<PadState>; PADS],
        keys: &[KeyState],
        mouse: PadState,
        connection: u64,
        scripted: &[u8],
    ) {
        let family = if connection == 0 { XBOX } else { NATIVE };
        if connection != self.connection {
            self.connection = connection;
            self.pads = [None; PADS];
            if self.last != KEYS {
                self.last = family;
            }
        }
        let physical_keys = keys
            .iter()
            .map(|k| k.virtual_key)
            .filter(|vk| !scripted.contains(vk));
        if physical_keys.clone().any(|vk| !self.keys.contains(&vk)) || moved(self.mouse, mouse) {
            self.last = KEYS;
        } else if pads
            .iter()
            .zip(self.pads)
            .any(|(now, old)| now.is_some_and(|p| moved(old.unwrap_or_default(), p)))
        {
            self.last = family;
        }
        self.mouse = mouse;
        self.pads = pads;
        self.keys.clear();
        self.keys.extend(physical_keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_keyboard_prompts_change_with_menu_state() {
        assert_eq!(style(KEYS, true), Some(Style::MenuKeys));
        assert_eq!(style(KEYS, false), Some(Style::KeyCaps));
        for menu in [true, false] {
            assert_eq!(style(NATIVE, menu), Some(Style::PlayStation));
            assert_eq!(style(XBOX, menu), None);
        }
    }

    #[test]
    fn prompts_follow_deliberate_input_across_hotplug() {
        let mut t = Tracker::default();
        let rest = PadState::default();
        let mut pads = [None; PADS];
        pads[0] = Some(rest);
        t.update(pads, &[], rest, 7, &[]);
        assert_eq!(t.last, NATIVE);
        let keys = [KeyState {
            virtual_key: b'F',
            ..KeyState::default()
        }];
        t.update(pads, &keys, rest, 7, b"F");
        assert_eq!(t.last, NATIVE);
        t.update(pads, &keys, rest, 7, &[]);
        pads[0] = Some(PadState {
            left_x: 0.12,
            ..rest
        });
        t.update(pads, &keys, rest, 7, &[]);
        assert_eq!(t.last, KEYS);
        pads[0].as_mut().unwrap().buttons = super::super::A;
        t.update(pads, &keys, rest, 7, &[]);
        assert_eq!(t.last, NATIVE);
        t.update([None; PADS], &[], rest, 0, &[]);
        assert_eq!(t.last, XBOX);
        t.update(
            pads,
            &[],
            PadState {
                right_x: 0.8,
                ..rest
            },
            0,
            &[],
        );
        assert_eq!(t.last, KEYS);
        t.update(pads, &[], rest, 0, &[]);
        assert_eq!(t.last, KEYS);
        pads[0].as_mut().unwrap().right_trigger = 0.7;
        t.update(pads, &[], rest, 0, &[]);
        assert_eq!(t.last, XBOX);
    }

    #[test]
    fn prompts_follow_the_enabled_keyboard_and_mouse_bindings() {
        use winmac_core::pad::PadControl::*;
        let bindings = super::super::bind::Bindings::parse(include_str!("controls-defaults.txt"));
        let pc_keys = |control, mouse| {
            super::super::prompt_keys(&bindings, false, mouse).into_iter().find(|p| p.0 == control).unwrap().1
        };
        assert_eq!(pc_keys(Y, false), [b'F']);
        assert_eq!(pc_keys(Right, false), [0x27, b'E']);
        assert_eq!(pc_keys(RightStick, false)[0], b'C');
        assert_eq!(pc_keys(RightStick, true)[..2], [b'C', 4]);
        assert!(pc_keys(LeftTrigger, false).is_empty());
        assert_eq!(pc_keys(LeftTrigger, true), [2]);
        // B (melee / climb) comes before the left button, which presses X only unarmed.
        assert_eq!(pc_keys(X, true), [b'B', 1]);
        assert!(pc_keys(RightTrigger, false).is_empty());
        assert_eq!(pc_keys(RightTrigger, true), [1]);
        for (control, key) in [
            (RightStickUp, b'I'), (RightStickDown, b'K'), (RightStickLeft, b'J'), (RightStickRight, b'L'),
        ] {
            assert_eq!(pc_keys(control, false), [key]);
            assert!(pc_keys(control, true).is_empty());
        }
        let custom = super::super::bind::Bindings::parse("enter_vehicle = J\nright_stick_up = O\n");
        let remapped = super::super::prompt_keys(&custom, false, false);
        assert!(remapped.contains(&(Y, vec![b'J'])));
        assert!(remapped.contains(&(RightStickUp, vec![b'O'])));
    }
}
