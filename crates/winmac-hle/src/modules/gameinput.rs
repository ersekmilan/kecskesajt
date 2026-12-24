//! `gameinput.dll`: input devices from the host. Gamepads come from XInput
//! (host slots 0-3); while none is connected, the keyboard drives one
//! stand-in gamepad (`FALLBACK_BUTTONS`). The keyboard is a device of its own
//! too. A poll thread turns host state into readings (a new one per change)
//! and runs device callbacks on connect and disconnect.
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::lock;
use super::xasync::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

#[path = "gameinput_bind.rs"]
mod bind;
#[path = "gameinput_play.rs"]
mod play;
// macOS port: input switches of our own (`WINMAC_INPUT_*`), off by default.
#[path = "gameinput_mac.rs"]
mod mac;
#[cfg(any(windows, test))]
#[path = "gameinput_dualsense.rs"]
mod dualsense;
#[path = "gameinput_prompts.rs"]
pub mod prompts;
#[path = "gameinput_sticks.rs"]
pub(crate) mod sticks;

#[cfg(windows)]
pub fn stop_dualsense() {
    if dualsense::enabled() {
        winmac_gpu::dualsense::stop();
    }
}

// macOS port: the keyboard, mouse and trackpad controls now (the settings menu's Controls page over the launcher's).
#[path = "gameinput_controls.rs"]
pub(crate) mod controls;
// macOS port: `WINMAC_KEYS=menu:<key>`, presses at the start screens by state.
#[cfg(any(windows, test))]
#[path = "gameinput_menu.rs"]
mod menu;

type PromptKeys = Vec<(winmac_core::pad::PadControl, Vec<u8>)>;

/// Gameplay and menu bindings, respectively.
/// What the on-screen prompts show for each pad control: the keys `controls.ini` binds to it, first choice
/// first; `None` outside the PC layout. A right stick direction with no key is drawn as a mouse movement.
pub fn bound_keys() -> Option<(PromptKeys, PromptKeys)> {
    pc_keymap_enabled().then(|| {
        let bindings = bind::load();
        let mouse = mouse_pad_enabled();
        (prompt_keys(&bindings, false, mouse), prompt_keys(&bindings, true, mouse))
    })
}

fn prompt_keys(bindings: &bind::Bindings, menu: bool, mouse: bool) -> PromptKeys {
    use winmac_core::pad::PadControl as C;
    let of = |actions: &[&str]| actions.iter().flat_map(|a| bindings.keys(a)).copied().collect::<Vec<u8>>();
    let actions: [(C, &[&str]); 20] = [
        (C::Menu, &["menu", "pause"]),
        (C::View, &["view", "map"]),
        (C::A, if menu { &["confirm", "sprint"] } else { &["sprint", "confirm"] }),
        (C::B, &["cancel", "reload"]),
        (C::X, &["jump", "melee"]),
        (C::Y, &["enter_vehicle"]),
        (C::Up, &["dpad_up"]),
        (C::Down, &["dpad_down"]),
        (C::Left, &["dpad_left"]),
        (C::Right, &["dpad_right", "interact"]),
        (C::LeftShoulder, &["weapon_wheel"]),
        (C::RightShoulder, &["cover"]),
        (C::LeftStick, &["crouch", "focus"]),
        (C::RightStick, &["look_behind", "focus"]),
        (C::LeftTrigger, &["aim_key"]),
        (C::RightTrigger, &["shoot_key"]),
        (C::LeftStickUp, &["move_up"]),
        (C::LeftStickDown, &["move_down"]),
        (C::LeftStickLeft, &["move_left"]),
        (C::LeftStickRight, &["move_right"]),
    ];
    let mut keys: Vec<(C, Vec<u8>)> = actions.into_iter().map(|(control, names)| (control, of(names))).collect();
    // The left button presses X only unarmed (`lmb_melee`), so X's prompts (climb, smash) show its key; the mouse
    // is shown only when no key is bound to X.
    if mouse && bindings.option("lmb_melee") != 0.0
        && let Some((_, x)) = keys.iter_mut().find(|(control, _)| *control == C::X)
    {
        x.push(0x01);
    }
    if !mouse {
        for (_, bound) in &mut keys {
            bound.retain(|k| !matches!(*k, 1 | 2 | 4 | 5 | 6));
        }
    }
    for (control, action) in [(C::RightStickUp, "right_stick_up"), (C::RightStickDown, "right_stick_down"),
                              (C::RightStickLeft, "right_stick_left"), (C::RightStickRight, "right_stick_right")] {
        keys.push((control, if mouse { Vec::new() } else { bindings.keys(action).to_vec() }));
    }
    keys
}

#[test]
fn menu_prompts_prefer_confirm_and_fall_back_to_gameplay() {
    use winmac_core::pad::PadControl;
    let first = |text, menu| {
        prompt_keys(&bind::Bindings::parse(text), menu, true)
            .into_iter().find(|(button, _)| *button == PadControl::A).unwrap().1[0]
    };
    assert_eq!(first("", false), 0x20);
    assert_eq!(first("", true), 0x0D);
    assert_eq!(first("confirm = K", true), b'K');
    assert_eq!(first("confirm = none\nsprint = J", true), b'J');
}

/// Start on the front end. The icon callback only reads the latest input poll.
static MENU_PROMPTS: AtomicBool = AtomicBool::new(true);

pub fn menu_prompts() -> bool {
    MENU_PROMPTS.load(Ordering::Relaxed)
}

/// One keyboard and mouse action for the settings menu's Keys page: its keys now and its default's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KeyBinding {
    pub action: &'static str,
    pub keys: String,
    pub default: &'static str,
    /// The player's own keys (a line in `controls.ini`), not the default's.
    pub own: bool,
}

/// The PC layout's actions with their keys from `controls.ini`; `None` in the Xbox and Legacy layouts, which the
/// file does not change.
pub(crate) fn key_bindings() -> Option<Vec<KeyBinding>> {
    pc_keymap_enabled().then(|| {
        let text = bind::path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let defaults: std::collections::HashMap<_, _> = bind::actions().collect();
        bind::key_texts(&text)
            .into_iter()
            .map(|(action, keys, own)| KeyBinding { action, keys, default: defaults[action], own })
            .collect()
    })
}

/// Binds `action` to `keys` in `controls.ini` (`None`: its default). The game uses it from the menu's closing poll.
pub(crate) fn set_key_binding(action: &str, keys: Option<&str>) -> std::io::Result<()> {
    bind::set_keys(action, keys)
}

/// The file's name of a virtual key or mouse button (1, 2, 4, 5, 6); `None` for one a binding cannot name.
pub(crate) fn key_name(vk: u8) -> Option<&'static str> {
    bind::key_name(vk)
}

/// `controls.ini`'s value of option `name` (its default when the file leaves it out), for the settings menu.
pub(crate) fn controls_option(name: &str) -> Option<f32> {
    Some(bind::load().option(name))
}

/// The first key bound to `spin` (the hotwire's both sticks, V by default) with the keyboard keymap; `None` otherwise.
pub fn spin_key() -> Option<u8> {
    if !pc_keymap_enabled() {
        return None;
    }
    bind::load().keys("spin").first().copied()
}

/// A `WINMAC_KEYS` key: a letter, a digit, or `Enter`, `Esc`, `Tab`, `Back`,
/// `Up`, `Down`, `Left`, `Right` (the stand-in pad's table maps them to
/// buttons).
#[cfg(any(windows, test))]
fn virtual_key(name: &str) -> Option<u8> {
    Some(match name.trim() {
        "Enter" => 0x0D,
        "Esc" => 0x1B,
        "Tab" => 0x09,
        "Back" => 0x08,
        "Up" => 0x26,
        "Down" => 0x28,
        "Left" => 0x25,
        "Right" => 0x27,
        // The settings menu's key (`crate::settings`), for a scripted run.
        "F10" => 0x79,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.as_bytes()[0].to_ascii_uppercase(),
        _ => return None,
    })
}

// Match the existing F10 release threshold for sticks and triggers.
const MENU_REST: f32 = 0.25;

fn off_rest(pad: &PadState) -> bool {
    pad.buttons != 0 || [pad.left_trigger, pad.right_trigger, pad.left_x,
        pad.left_y, pad.right_x, pad.right_y].iter().any(|v| v.abs() > MENU_REST)
}

/// The panel always consumes its closing poll. On a native connection, mask only
/// controls held through the close, per device. A missing release can
/// never stall other keys, axes, or players. Never resume held throttle.
#[derive(Default)]
struct MenuRelease {
    taken: bool,
    connection: u64,
    pads: [HeldControls; PADS],
    mouse: HeldControls,
    keys: Vec<u8>,
}

#[derive(Default)]
struct HeldControls {
    buttons: u32,
    triggers: [bool; 2],
    sticks: [bool; 2],
}

impl HeldControls {
    fn filter(&mut self, taken: bool, pad: &mut PadState) {
        if taken {
            self.buttons = pad.buttons;
            self.triggers = [pad.left_trigger > MENU_REST, pad.right_trigger > MENU_REST];
            self.sticks = [
                pad.left_x.abs() > MENU_REST || pad.left_y.abs() > MENU_REST,
                pad.right_x.abs() > MENU_REST || pad.right_y.abs() > MENU_REST,
            ];
            *pad = PadState::default();
            return;
        }
        for (held, (x, y)) in self.sticks.iter_mut().zip([
            (&mut pad.left_x, &mut pad.left_y), (&mut pad.right_x, &mut pad.right_y),
        ]) {
            if *held {
                *held = x.abs() > MENU_REST || y.abs() > MENU_REST;
                (*x, *y) = (0., 0.);
            }
        }
        self.buttons &= pad.buttons;
        pad.buttons &= !self.buttons;
        for (held, value) in self.triggers.iter_mut().zip([&mut pad.left_trigger, &mut pad.right_trigger]) {
            if *held {
                *held = *value > MENU_REST;
                *value = 0.0;
            }
        }
    }
}

impl MenuRelease {
    fn filter(&mut self, taken: bool, connection: u64, pads: &mut [Option<PadState>; PADS],
              keys: &mut Vec<KeyState>, mouse: &mut PadState) {
        self.taken = taken;
        // A native pad can replace Wine in slot zero without an empty poll.
        // Keyboard and mouse holds belong to neither controller.
        if self.connection != connection {
            self.connection = connection;
            self.pads = Default::default();
        }
        if taken {
            self.keys.clear();
            self.keys.extend(keys.iter().map(|k| k.virtual_key));
            keys.clear();
        } else if !self.keys.is_empty() {
            self.keys.retain(|vk| keys.iter().any(|k| k.virtual_key == *vk));
            keys.retain(|k| !self.keys.contains(&k.virtual_key));
        }
        self.mouse.filter(taken, mouse);
        for (held, slot) in self.pads.iter_mut().zip(pads) {
            if let Some(pad) = slot {
                held.filter(taken, pad);
            } else {
                *held = HeldControls::default();
            }
        }
    }
}

/// The host actions held before filtering, including the View + Menu chord.
fn menu_actions(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> u32 {
    use crate::settings as menu;
    // Virtual keys: F10, the arrows, Enter, Escape, Tab, Page Up, Page Down.
    const KEYS: [(u8, u32); 10] = [
        (0x79, menu::TOGGLE),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x09, menu::NEXT_PAGE),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
    ];
    const BUTTONS: [(u32, u32); 8] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (B, menu::BACK),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
    ];
    let mut held = KEYS
        .iter()
        .filter(|(vk, _)| keys.iter().any(|k| k.virtual_key == *vk))
        .fold(0, |all, (_, action)| all | action);
    for pad in pads.iter().flatten() {
        held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
        // mac: View and Menu together.
        if pad.buttons & (VIEW | MENU) == VIEW | MENU {
            held |= menu::TOGGLE;
        }
        // The left stick as a d-pad.
        for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
            if on {
                held |= action;
            }
        }
    }
    held
}

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 256;
const POLL: Duration = Duration::from_millis(8);

/// The keyboard's stand-in gamepad (virtual key, button); `docs/macos.md`
/// lists it under Controls.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// The pre-PR #21 launcher's fixed keyboard-to-Xbox mapping.
const XBOX_BUTTONS: [(u8, u32); 20] = [
    (0x1B, MENU),           // Esc -> Pause
    (b'P', MENU),           // P -> Pause
    (b'V', VIEW),           // V -> Camera view
    (0xA0, A),              // Left Shift -> Sprint / Confirm
    (0xA1, A),              // Right Shift -> Sprint / Confirm
    (0x0D, A),              // Enter -> Confirm
    (b'R', B),              // R -> Reload / Cancel
    (0x08, B),              // Backspace -> Cancel
    (0x20, X),              // Space -> Jump / Handbrake
    (b'F', Y),              // F -> Enter / Exit vehicle
    (0x09, LEFT_SHOULDER),  // Tab -> Weapon wheel / LB
    (b'Q', RIGHT_SHOULDER), // Q -> Cover / RB
    (b'E', RIGHT_SHOULDER), // E -> Interact / RB
    (0xA2, LEFT_STICK),     // Left Ctrl -> Crouch / Horn (L3)
    (b'C', LEFT_STICK),     // C -> Crouch (L3)
    (b'Z', RIGHT_STICK),    // Z -> Look behind (R3)
    (0x26, UP),             // Arrows -> D-Pad
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
];

fn mouse_pad_enabled() -> bool {
    !std::env::var("WINMAC_MOUSE_PAD").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Pc,
    Xbox,
    Legacy,
}

fn layout() -> Layout {
    static LAYOUT: LazyLock<Layout> = LazyLock::new(|| {
        let name = std::env::var("WINMAC_KEYMAP").unwrap_or_default();
        let layout = match name.trim().to_ascii_lowercase().as_str() {
            "pc" => Layout::Pc,
            "xbox" => Layout::Xbox,
            _ => Layout::Legacy,
        };
        tracing::info!(?layout, "keyboard layout");
        layout
    });
    *LAYOUT
}

pub fn xbox_layout() -> bool {
    layout() == Layout::Xbox
}

fn pc_keymap_enabled() -> bool {
    layout() == Layout::Pc
}

fn steer_ramp_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("WINMAC_STEER_RAMP")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "0" | "off" | "false"))
    })
}

/// Smoothly ramps digital keyboard steering `left_x` toward `target` so tapping
/// A/D in vehicles gives controllable lane corrections instead of instant 100%
/// full-lock snaps (~110 ms to full lock, ~60 ms to recenter).
fn ramp_steer(cur: f32, target: f32, dt_s: f32) -> f32 {
    if !dt_s.is_finite() || dt_s <= 0.0 {
        return target;
    }
    let rate = if target.abs() > cur.abs() && (cur == 0.0 || target.signum() == cur.signum()) {
        1.0 / 0.11 // ramp up in ~110 ms
    } else {
        1.0 / 0.06 // snap back / counter-steer in ~60 ms
    };
    let step = rate * dt_s;
    let delta = target - cur;
    if delta.abs() <= step {
        target
    } else {
        (cur + delta.signum() * step).clamp(-1.0, 1.0)
    }
}

/// Default radial deadzone compensation for mouse-to-right-stick (`WINMAC_MOUSE_DEADZONE`).
#[cfg(any(windows, test))]
const DEFAULT_MOUSE_DEADZONE: f64 = 0.16;

/// Reference mouse velocity (px/s) that maps to full `1.0` stick deflection at `sens = 1.0`.
#[cfg(any(windows, test))]
const MOUSE_FULL_SPEED_PX_PER_SEC: f64 = 700.0;

/// Converts smoothed mouse velocity `(vx, vy)` in px/sec into radial
/// deadzone-compensated right-stick axes `[-1, 1]` with a responsive curve
/// (`gamma = 0.80`) so small micro-aim adjustments immediately clear console
/// stick deadzones while remaining FPS-independent.
#[cfg(any(windows, test))]
fn mouse_velocity_stick(vx: f64, vy: f64, sens_mul: f64, deadzone: f64) -> (f32, f32) {
    let speed = vx.hypot(vy);
    if !speed.is_finite() || speed < 2.0 {
        return (0.0, 0.0);
    }
    let norm = (speed * sens_mul / MOUSE_FULL_SPEED_PX_PER_SEC).clamp(0.0, 1.0);
    let dz = deadzone.clamp(0.0, 0.45);
    let mag = (dz + (1.0 - dz) * norm.powf(0.80)).min(1.0);
    let ux = vx / speed;
    let uy = -vy / speed; // mouse up (-dy) -> stick up (+right_y)
    ((ux * mag).clamp(-1.0, 1.0) as f32, (uy * mag).clamp(-1.0, 1.0) as f32)
}

/// The original Xbox layout scrolls with LB/RB. Other layouts use D-pad
/// left/right. Leave one released poll between repeated notches.
#[cfg(any(windows, test))]
fn scroll_pulse(scroll_y: f64, pending: &mut u32, last: &mut u32, xbox: bool) -> u32 {
    if scroll_y > 0.0 {
        *pending |= if xbox { LEFT_SHOULDER } else { LEFT };
    } else if scroll_y < 0.0 {
        *pending |= if xbox { RIGHT_SHOULDER } else { RIGHT };
    }
    let out = *pending & !*last;
    *pending &= !out;
    *last = out;
    out
}

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The mouse's travel not yet given to the weapon wheel, in the host's counts.
static MOTION_DX: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOTION_DY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The mouse's buttons while it is captured: bits 0 left, 1 right, 2 middle, 3 back, 4 forward.
static MOUSE_HELD: AtomicU32 = AtomicU32::new(0);

fn take_motion() -> (f32, f32) {
    (
        MOTION_DX.swap(0, Ordering::Relaxed) as f32,
        MOTION_DY.swap(0, Ordering::Relaxed) as f32,
    )
}

/// Host input, or a fake in tests.
trait Source: Send {
    fn native_connection(&self) -> u64 { 0 }
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// Scripted diagnostic keys (`WINMAC_KEYS`), independent of focus.
    #[cfg(any(test, feature = "diagnostics"))]
    fn scripted_keys(&mut self) -> Vec<KeyState> {
        Vec::new()
    }
    /// The scripted keys (`WINMAC_KEYS`) among the last `keys`: the PC layout leaves them on the old table.
    fn script_keys(&mut self) -> Vec<u8> {
        Vec::new()
    }
    /// Virtual-gamepad input from the host mouse (right stick look + triggers).
    fn mouse_pad(&mut self) -> PadState {
        PadState::default()
    }
    /// Whether this source can send separate trigger levels on its first pad.
    fn trigger_motors(&self) -> bool {
        false
    }
    /// Low, high, left trigger and right trigger, in GameInput order.
    fn rumble(&mut self, slot: usize, levels: [u16; 4]);
}

/// The two fixed layouts. The editable PC layout runs through Play::apply.
fn fallback_with(keys: &[KeyState], xbox: bool) -> PadState {
    let on = |vk: u8| {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    if xbox {
        let walk_scale = if on(0xA4) != 0.0 { 0.42 } else { 1.0 }; // Left Alt -> walk
        PadState {
            buttons: XBOX_BUTTONS
                .iter()
                .filter(|(vk, _)| on(*vk) != 0.0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: 0.0,
            right_trigger: 0.0,
            left_x: (on(b'D') - on(b'A')) * walk_scale,
            left_y: (on(b'W') - on(b'S')) * walk_scale,
            right_x: on(b'L') - on(b'J'),
            right_y: on(b'I') - on(b'K'),
        }
    } else {
        PadState {
            buttons: FALLBACK_BUTTONS
                .iter()
                .filter(|(vk, _)| on(*vk) != 0.0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: on(b'Z'),
            right_trigger: on(b'C'),
            left_x: on(b'D') - on(b'A'),
            left_y: on(b'W') - on(b'S'),
            right_x: on(b'L') - on(b'J'),
            right_y: on(b'I') - on(b'K'),
        }
    }
}

/// The stand-in pad of the old table (scripted keys, the diagnostics build's merges, tests).
fn fallback(keys: &[KeyState]) -> PadState {
    fallback_with(keys, false)
}

/// Combines `extra` (from mouse look or `WINMAC_KEYS`) onto `base`.
fn merge_pad(base: PadState, extra: PadState) -> PadState {
    PadState {
        buttons: base.buttons | extra.buttons,
        left_trigger: base.left_trigger.max(extra.left_trigger),
        right_trigger: base.right_trigger.max(extra.right_trigger),
        left_x: (base.left_x + extra.left_x).clamp(-1.0, 1.0),
        left_y: (base.left_y + extra.left_y).clamp(-1.0, 1.0),
        right_x: (base.right_x + extra.right_x).clamp(-1.0, 1.0),
        right_y: (base.right_y + extra.right_y).clamp(-1.0, 1.0),
    }
}

/// Applies `scripted` keys to the first connected host pad, so `WINMAC_KEYS`
/// works even when an XInput or virtual controller disables `FALLBACK`.
#[cfg(any(test, feature = "diagnostics"))]
fn merge_scripted(pads: &mut [Option<PadState>; PADS], scripted: &[KeyState]) {
    if scripted.is_empty() {
        return;
    }
    let extra = fallback(scripted);
    if let Some(pad) = pads.iter_mut().flatten().next() {
        *pad = merge_pad(*pad, extra);
    }
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize, one_pad: bool, trigger_motors: bool) -> Device {
        let mut id = [0; 32];
        id[..6].copy_from_slice(b"winmac");
        id[31] = index as u8 + 1;
        // GameInput exposes a fixed capability mask for the lifetime of
        // the virtual pad. XInput still consumes only the first two levels.
        let stand_in = one_pad && index == FALLBACK;
        let motors = if trigger_motors && (index == 0 || stand_in) {
            0xf
        } else if index < PADS || stand_in {
            0x3
        } else {
            0
        };
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            rumble_motors: motors,
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    menu_release: MenuRelease,
    prompts: prompts::Tracker,
    slots: [Slot; DEVICES],
    /// Host slots that have reported non-rest input on their current connection.
    seen_input: [bool; PADS],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
    /// macOS port: our input switches.
    mac: mac::Mac,
    /// Smoothed keyboard steering axis (`left_x`) and previous poll timestamp (`WINMAC_STEER_RAMP`).
    steer_x: f32,
    last_steer_us: u64,
    /// The PC layout's bindings and state.
    play: play::Play,
    /// Debounced `controls.ini` hot-reload watcher.
    controls_watcher: bind::Watcher,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// macOS port: the title sees one pad (`WINMAC_ONE_PAD`, gameinput_mac.rs).
    one_pad: bool,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>, one_pad: bool) -> &'static Hub {
        let trigger_motors = source.trigger_motors();
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(|index| Device::new(index, one_pad, trigger_motors)),
            source: Mutex::new(source),
            one_pad,
            state: Mutex::new(State {
                menu_release: MenuRelease::default(),
                prompts: prompts::Tracker::default(),
                slots: Default::default(),
                seen_input: [false; PADS],
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
                mac: mac::Mac::default(),
                steer_x: 0.0,
                last_steer_us: 0,
                play: play::Play::default(),
                controls_watcher: bind::Watcher::default(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source, mac::one_pad_from_env());
        hub.state().mac = mac::Mac::from_env();
        hub.state().play.bindings = bind::load();
        hub.poll();
        std::thread::spawn(move || {
            // mac: a panic in one poll (the settings menu's, on 9 Dec 2026) ended this thread, and with it every
            // input the title got; a poll that panics is logged and the next one runs.
            let mut panics = 0u32;
            loop {
                std::thread::sleep(POLL);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hub.poll())).is_err() {
                    panics += 1;
                    if panics <= 5 {
                        tracing::error!(panics, "input: a poll panicked; input goes on with the next poll");
                    }
                }
            }
        });
        hub
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        self.poll_with_menu(crate::settings::input);
    }

    fn poll_with_menu(&self, panel: impl FnOnce(u32) -> bool) {
        let (mut pads, mut keys, script_keys, mut mouse, scripted, connection) = {
            let mut source = lock(&self.source);
            let pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let keys = source.keys();
            let script_keys = source.script_keys();
            let mouse = source.mouse_pad();
            #[cfg(any(test, feature = "diagnostics"))]
            let scripted = source.scripted_keys();
            #[cfg(not(any(test, feature = "diagnostics")))]
            let scripted: [KeyState; 0] = [];
            (pads, keys, script_keys, mouse, scripted, source.native_connection())
        };
        // The settings menu's key editor reads the keys and mouse buttons themselves.
        let buttons = MOUSE_HELD.load(Ordering::Relaxed);
        let raw: Vec<u8> = keys
            .iter()
            .map(|k| k.virtual_key)
            .chain([(1, 0x01), (2, 0x02), (4, 0x04), (8, 0x05), (16, 0x06)].into_iter().filter(|b| buttons & b.0 != 0).map(|b| b.1))
            .collect();
        crate::settings::raw_keys(&raw);
        // While the panel takes the input the title gets pads at rest and no keys.
        let taken = panel(menu_actions(&pads, &keys));
        if !taken {
            // F11 (VK_F11 = 0x7A) toggles the Metal Performance Advisor panel.
            static F11_HELD: AtomicBool = AtomicBool::new(false);
            let f11 = keys.iter().any(|k| k.virtual_key == 0x7A);
            if f11 && !F11_HELD.swap(true, Ordering::AcqRel) {
                winmac_gpu::advisor::toggle();
            } else if !f11 {
                F11_HELD.store(false, Ordering::Release);
            }
            if f11 {
                keys.retain(|k| k.virtual_key != 0x7A);
            }
            // F7 (VK_F7 = 0x76) toggles first-person camera view on press.
            static F7_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            let f7 = keys.iter().any(|k| k.virtual_key == 0x76);
            if f7 && !F7_HELD.swap(true, std::sync::atomic::Ordering::AcqRel) {
                crate::settings::toggle_first_person();
            } else if !f7 {
                F7_HELD.store(false, std::sync::atomic::Ordering::Release);
            }
            if f7 {
                keys.retain(|k| k.virtual_key != 0x76);
            }
        }
        #[cfg(windows)]
        {
            if dualsense::enabled() {
                winmac_gpu::dualsense::menu_active(taken);
            }
            winmac_loader::ps5_rumble::set_active(connection != 0);
        }
        let events = {
            let mut state = self.state();
            // Keep Wine's original all-controls-at-rest barrier. A device
            // switch must never transfer that barrier to a replacement pad.
            let release = &state.menu_release;
            let waiting = connection == 0 && release.connection == 0 && release.taken
                && (!keys.is_empty() || pads.iter().flatten().any(off_rest));
            let taken = taken || waiting;
            let scripted: &[KeyState] = if taken { &[] } else { &scripted };
            // Samples queued before F10 must not leak through a neutral poll.
            // Also discard the menu's last neutral hold on the first gameplay
            // poll, and never replay a previous controller's latched input.
            if taken || state.menu_release.taken || state.menu_release.connection != connection {
                state.mac.clear_latches();
            }
            if taken {
                state.steer_x = 0.;
                state.last_steer_us = 0;
            }
            state.menu_release.filter(taken, connection, &mut pads, &mut keys, &mut mouse);
            if !taken {
                if let Some(reloaded) = state.controls_watcher.poll() {
                    state.play.bindings = reloaded;
                }
                // Changed in the settings menu: in use from its closing poll.
                if bind::REWRITTEN.swap(false, Ordering::AcqRel) {
                    state.play.bindings = bind::load();
                }
                for pad in pads.iter_mut().flatten() {
                    *pad = sticks::shape_pad(*pad, || true);
                }
                state.prompts.poll(pads, &keys, mouse, connection, &script_keys);
            }
            state.poll(&self.devices, self.one_pad, pads, keys, &script_keys, mouse, scripted)
        };
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        script_keys: &[u8],
        mouse: PadState,
        scripted: &[KeyState],
    ) -> Vec<Event> {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        // A wireless receiver answers for a switched-off pad with an all-zero
        // report; ignore a slot until its current connection reports input.
        let mut pads: [Option<PadState>; PADS] = std::array::from_fn(|slot| {
            let Some(pad) = pads[slot] else {
                self.seen_input[slot] = false;
                return None;
            };
            if pad != PadState::default() {
                self.seen_input[slot] = true;
            }
            self.seen_input[slot].then_some(pad)
        });
        self.mac.dead_zones(&mut pads);
        if one_pad {
            return self.poll_one_pad(devices, pads, keys, script_keys, mouse, scripted, now, events);
        }
        #[cfg(any(test, feature = "diagnostics"))]
        merge_scripted(&mut pads, scripted);
        #[cfg(not(any(test, feature = "diagnostics")))]
        let _ = (&mut pads, scripted);
        let any_pad = pads.iter().any(Option::is_some);
        for (slot, pad) in pads.into_iter().enumerate() {
            let pad = self.mac.latch(slot, pad, now);
            self.update(devices, slot, pad.map(Value::Pad), now, &mut events);
        }
        let fallback = (!any_pad).then(|| {
            let base = self.keyboard_and_mouse(&keys, script_keys, mouse, now);
            #[cfg(any(test, feature = "diagnostics"))]
            if !scripted.is_empty() {
                return merge_pad(base, fallback(scripted));
            }
            base
        });
        let fallback = self.mac.latch(FALLBACK, fallback, now);
        self.update(
            devices,
            FALLBACK,
            fallback.map(Value::Pad),
            now,
            &mut events,
        );
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        events
    }

    /// macOS port: [`State::poll`] with `WINMAC_ONE_PAD` (gameinput_mac.rs):
    /// the host slots stay empty and the keyboard's stand-in, always there,
    /// takes the keys, scripted keys and every host pad.
    fn poll_one_pad(
        &mut self,
        devices: &[Device; DEVICES],
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        script_keys: &[u8],
        mouse: PadState,
        scripted: &[KeyState],
        now: u64,
        mut events: Vec<Event>,
    ) -> Vec<Event> {
        for slot in 0..PADS {
            let _ = self.mac.latch(slot, None, now);
            self.update(devices, slot, None, now, &mut events);
        }
        let base = self.keyboard_and_mouse(&keys, script_keys, mouse, now);
        #[cfg(any(test, feature = "diagnostics"))]
        let base = if scripted.is_empty() {
            base
        } else {
            merge_pad(base, fallback(scripted))
        };
        #[cfg(not(any(test, feature = "diagnostics")))]
        let _ = scripted;
        let pad = self
            .mac
            .latch(FALLBACK, Some(mac::one_pad(base, &pads)), now);
        self.update(devices, FALLBACK, pad.map(Value::Pad), now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(keys)), now, &mut events);
        events
    }

    /// The keyboard's stand-in pad with the mouse's share. In the PC layout the keys and mouse buttons go through
    /// the bindings ([`play`]). Xbox and Legacy use fixed tables.
    fn keyboard_and_mouse(
        &mut self,
        keys: &[KeyState],
        script_keys: &[u8],
        mouse: PadState,
        now: u64,
    ) -> PadState {
        if !pc_keymap_enabled() {
            return merge_pad(self.keyboard_pad_as(keys, script_keys, now, xbox_layout()), mouse);
        }
        let (scripted, host): (Vec<KeyState>, Vec<KeyState>) = keys
            .iter()
            .partition(|k| script_keys.contains(&k.virtual_key));
        let mut down: Vec<u8> = host.iter().map(|k| k.virtual_key).collect();
        let buttons = MOUSE_HELD.load(Ordering::Relaxed);
        down.extend(
            [(1, 0x01), (2, 0x02), (4, 0x04), (8, 0x05), (16, 0x06)]
                .into_iter()
                .filter(|b| buttons & b.0 != 0)
                .map(|b| b.1),
        );
        let title = crate::modules::title_controls::look();
        MENU_PROMPTS.store(title.map || !title.playing, Ordering::Relaxed);
        let (mut pad, look) = self.play.apply(mouse, &down, title, take_motion(), now);
        #[cfg(windows)]
        {
            use crate::settings::options::Control;
            let option = |control, name| controls::value(control, self.play.bindings.option(name)) != 0.0;
            crate::modules::title_controls::set_zoom(look.zoom);
            crate::modules::title_controls::set_look(look.paused, look.speed, option(Control::InvertY, "invert_y"));
            crate::modules::title_controls::set_auto_center(option(Control::AutoCenter, "vehicle_auto_center"));
        }
        #[cfg(not(windows))]
        let _ = look;
        if steer_ramp_enabled() && title.driving {
            let dt_s = if self.last_steer_us != 0 {
                (now.saturating_sub(self.last_steer_us) as f32 * 1e-6).clamp(0.001, 0.1)
            } else {
                0.008
            };
            self.steer_x = ramp_steer(self.steer_x, pad.left_x, dt_s);
            pad.left_x = self.steer_x;
        } else {
            self.steer_x = pad.left_x;
        }
        self.last_steer_us = now;
        if scripted.is_empty() {
            pad
        } else {
            merge_pad(pad, fallback(&scripted))
        }
    }

    fn keyboard_pad_as(&mut self, keys: &[KeyState], script_keys: &[u8], now: u64, xbox: bool) -> PadState {
        let (scripted, host): (Vec<KeyState>, Vec<KeyState>) =
            keys.iter().partition(|k| script_keys.contains(&k.virtual_key));
        let mut kb = fallback_with(&host, xbox);
        if !xbox {
            return if scripted.is_empty() { kb } else { merge_pad(kb, fallback(&scripted)) };
        }
        if steer_ramp_enabled() {
            let dt_s = if self.last_steer_us != 0 {
                (now.saturating_sub(self.last_steer_us) as f32 * 1e-6).clamp(0.001, 0.1)
            } else {
                0.008
            };
            self.steer_x = ramp_steer(self.steer_x, kb.left_x, dt_s);
            kb.left_x = self.steer_x;
        } else {
            self.steer_x = kb.left_x;
        }
        self.last_steer_us = now;
        if scripted.is_empty() {
            kb
        } else {
            merge_pad(kb, fallback(&scripted))
        }
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::info!(device = index, connected = !was, "input device");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

#[cfg(windows)]
fn host() -> Box<dyn Source> {
    Box::new(host::Host::default())
}

#[cfg(not(windows))]
fn host() -> Box<dyn Source> {
    struct Nothing;
    impl Source for Nothing {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumble(&mut self, _: usize, _: [u16; 4]) {}
    }
    Box::new(Nothing)
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(host()));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::info!("GameInputCreate");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    now()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "current reading"
    );
    let handed = found.and_then(|r| hub.index(r.device));
    let hr = hand(out, found);
    if hr == S_OK
        && let Some(index) = handed
    {
        state.mac.handed(index, now());
    }
    hr
}

/// The reading after (`forward`) or before `reference`: on `device`, or with
/// none given on any device, in time order (ties by device, then sequence).
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    if state.slots[index]
        .history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        return fail(out, REFERENCE_TOO_OLD);
    }
    // On one device this order is its sequence order.
    let at = (reference.timestamp, index, reference.sequence);
    let devices = if device.is_null() {
        0..DEVICES
    } else {
        index..index + 1
    };
    let candidates = devices
        .flat_map(|i| {
            let history = &state.slots[i].history;
            history
                .iter()
                .map(move |r| ((r.timestamp, i, r.sequence), r))
        })
        .filter(|(_, r)| r.kind() & kind != 0);
    let found = if forward {
        candidates
            .filter(|(key, _)| *key > at)
            .min_by_key(|(key, _)| *key)
    } else {
        candidates
            .filter(|(key, _)| *key < at)
            .max_by_key(|(key, _)| *key)
    };
    hand(out, found.map(|(_, r)| r))
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let mut state = hub.state();
    let history = &state.slots[index].history;
    let reads_latest = history.back().is_some_and(|r| r.timestamp <= time);
    let hr = hand(out, history.iter().rev().find(|r| r.timestamp <= time));
    // Reading an older snapshot does not acknowledge the pending latch.
    if hr == S_OK && reads_latest {
        state.mac.handed(index, now());
    }
    hr
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::info!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input device callback"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub
                .returned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("aggregate input device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// Preserve the two trigger channels to the host. Only XInput drops them.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    // macOS port: the one pad is every host pad (`WINMAC_ONE_PAD`).
    let one_pad = device.hub().one_pad && device.index == FALLBACK;
    if device.index >= PADS && !one_pad {
        return;
    }
    let motors = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let levels = motors.map(speed);
    // The host pads the one pad takes in (asking the host again here would
    // move the pad watchdog's and watch's counts).
    let hosts = if one_pad {
        device.hub().state().seen_input
    } else {
        [false; PADS]
    };
    let mut source = lock(&device.hub().source);
    if one_pad {
        for slot in (0..PADS).filter(|&slot| hosts[slot]) {
            source.rumble(slot, levels);
        }
    } else {
        source.rumble(device.index, levels);
    }
}
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            unsafe { out.write(*state) };
            true
        }
        _ => false,
    }
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: GameInputCreate as *const () as usize,
        }],
    }
}

/// Asking XInput about an empty slot is slow; look again this often.
#[cfg(any(windows, test))]
const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);

#[cfg(any(windows, test))]
type PolledSlot = Option<Option<(PadState, u32)>>;
#[cfg(any(windows, test))]
type RumblePending = [Option<(u16, u16)>; PADS];

#[cfg(any(windows, test))]
struct RumbleQueue {
    pending: RumblePending,
    may_ask: bool,
    #[cfg(test)]
    shutdown: bool,
}

/// Shared state between the title thread and background XInput poller/rumble
/// workers so `XInputGetState` and `XInputSetState` never block the title thread.
#[cfg(any(windows, test))]
struct XInputShared {
    /// `None`: not polled yet; `Some(None)`: empty slot; `Some(Some(_))`: connected.
    slots: Mutex<[PolledSlot; PADS]>,
    may_ask: AtomicBool,
    // A poll already inside Wine can finish after the native pad takes over.
    generation: AtomicU64,
    rumble: (Mutex<RumbleQueue>, std::sync::Condvar),
    #[cfg(test)]
    shutdown: AtomicBool,
}

#[cfg(any(windows, test))]
impl XInputShared {
    fn new() -> Self {
        Self {
            slots: Mutex::new([None; PADS]),
            may_ask: AtomicBool::new(true),
            generation: AtomicU64::new(0),
            rumble: (
                Mutex::new(RumbleQueue {
                    pending: [None; PADS],
                    may_ask: true,
                    #[cfg(test)]
                    shutdown: false,
                }),
                std::sync::Condvar::new(),
            ),
            #[cfg(test)]
            shutdown: AtomicBool::new(false),
        }
    }

    fn set_may_ask(&self, allowed: bool) {
        let was = self.may_ask.swap(allowed, Ordering::AcqRel);
        if was == allowed {
            return;
        }
        let (lock, cv) = &self.rumble;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Re-read authoritative atomic value under the mutex so concurrent flips
        // cannot leave `q.may_ask` stale or lose a wakeup before `cv.wait`.
        let current = self.may_ask.load(Ordering::Acquire);
        q.may_ask = current;
        if current && q.pending.iter().any(Option::is_some) {
            cv.notify_one();
        }
    }

    fn may_ask(&self) -> bool {
        self.may_ask.load(Ordering::Acquire)
    }

    // Only called for a change of input owner. Ordinary rearming keeps
    // pending rumble, but a different controller must never inherit it.
    fn suspend_for_native(&self) {
        self.set_may_ask(false);
        self.generation.fetch_add(1, Ordering::AcqRel);
        *self.slots.lock().unwrap_or_else(|e| e.into_inner()) = [None; PADS];
        self.rumble.0.lock().unwrap_or_else(|e| e.into_inner()).pending = [None; PADS];
    }

    fn update_slots(&self, generation: u64, snap: &[PolledSlot; PADS], updated: &[bool; PADS]) {
        let mut guard = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        for slot in 0..PADS {
            if updated[slot] {
                guard[slot] = snap[slot];
            }
        }
    }

    fn slot(&self, slot: usize) -> PolledSlot {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(slot)
            .copied()
            .flatten()
    }

    fn set_rumble(&self, slot: usize, low: u16, high: u16) {
        if slot >= PADS {
            return;
        }
        let (lock, cv) = &self.rumble;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.pending[slot] = Some((low, high));
        if q.may_ask {
            cv.notify_one();
        }
    }

    #[cfg(test)]
    fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        let (lock, cv) = &self.rumble;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.shutdown = true;
        cv.notify_all();
    }

    #[cfg(test)]
    fn take_pending_rumble(&self) -> Option<(usize, u16, u16)> {
        let mut q = self.rumble.0.lock().unwrap_or_else(|e| e.into_inner());
        if !q.may_ask {
            return None;
        }
        for (slot, entry) in q.pending.iter_mut().enumerate() {
            if let Some((low, high)) = entry.take() {
                return Some((slot, low, high));
            }
        }
        None
    }
}

#[cfg(any(windows, test))]
enum PollResult {
    Ready(Option<(PadState, u32)>),
    Pending,
    SyncFallback,
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
enum SlotAction {
    Pending,
    RearmPaused,
    XInput(Option<(PadState, u32)>),
}

#[cfg(any(windows, test))]
struct AsyncXInput {
    shared: std::sync::Arc<XInputShared>,
    poller_running: bool,
    rumble_running: bool,
    #[cfg(test)]
    workers: Vec<std::thread::JoinHandle<()>>,
}

#[cfg(any(windows, test))]
impl AsyncXInput {
    fn start_with<SP, SR, P, R>(
        spawn_poller: SP,
        spawn_rumble: SR,
        poll_interval: Duration,
        empty_recheck: Duration,
        mut poll_slot: P,
        mut send_rumble: R,
    ) -> Self
    where
        SP: FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<std::thread::JoinHandle<()>>,
        SR: FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<std::thread::JoinHandle<()>>,
        P: FnMut(usize) -> Option<(PadState, u32)> + Send + 'static,
        R: FnMut(usize, u16, u16) + Send + 'static,
    {
        let shared = std::sync::Arc::new(XInputShared::new());
        #[cfg(test)]
        let mut workers = Vec::new();

        let poll_shared = std::sync::Arc::clone(&shared);
        let poller_running = match spawn_poller(Box::new(move || {
            let mut empty_until: [Option<Instant>; PADS] = [None; PADS];
            let mut generation = 0;
            loop {
                #[cfg(test)]
                if poll_shared.is_shutdown() {
                    return;
                }
                let current = poll_shared.generation.load(Ordering::Acquire);
                if current != generation {
                    empty_until.fill(None);
                    generation = current;
                }
                if !poll_shared.may_ask() {
                    std::thread::sleep(poll_interval);
                    continue;
                }
                let now = Instant::now();
                let mut snap: [PolledSlot; PADS] = [None; PADS];
                let mut updated = [false; PADS];
                for slot in 0..PADS {
                    #[cfg(test)]
                    if poll_shared.is_shutdown() {
                        return;
                    }
                    if !poll_shared.may_ask() {
                        break;
                    }
                    if empty_until[slot].is_some_and(|u| now < u) {
                        continue;
                    }
                    match poll_slot(slot) {
                        Some(reading) => {
                            empty_until[slot] = None;
                            snap[slot] = Some(Some(reading));
                        }
                        None => {
                            empty_until[slot] = Some(Instant::now() + empty_recheck);
                            snap[slot] = Some(None);
                        }
                    }
                    updated[slot] = true;
                }
                if updated.iter().any(|&u| u) {
                    poll_shared.update_slots(generation, &snap, &updated);
                }
                std::thread::sleep(poll_interval);
            }
        })) {
            Ok(_handle) => {
                #[cfg(test)]
                workers.push(_handle);
                true
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "xinput poller thread failed to start; falling back to synchronous XInputGetState"
                );
                false
            }
        };

        let rumble_shared = std::sync::Arc::clone(&shared);
        let rumble_running = match spawn_rumble(Box::new(move || {
            let (lock, cv) = &rumble_shared.rumble;
            let mut cursor = 0usize;
            loop {
                let next = {
                    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        #[cfg(test)]
                        if q.shutdown {
                            return;
                        }
                        let generation = rumble_shared.generation.load(Ordering::Acquire);
                        if q.may_ask {
                            let mut found = None;
                            for offset in 0..PADS {
                                let slot = (cursor + offset) % PADS;
                                if let Some((low, high)) = q.pending[slot].take() {
                                    cursor = (slot + 1) % PADS;
                                    found = Some((slot, low, high));
                                    break;
                                }
                            }
                            if let Some(work) = found {
                                break (generation, work);
                            }
                        }
                        q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let (generation, (slot, low, high)) = next;
                if rumble_shared.generation.load(Ordering::Acquire) != generation {
                    continue;
                }
                send_rumble(slot, low, high);
            }
        })) {
            Ok(_handle) => {
                #[cfg(test)]
                workers.push(_handle);
                true
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "xinput rumble thread failed to start; falling back to synchronous XInputSetState"
                );
                false
            }
        };

        Self {
            shared,
            poller_running,
            rumble_running,
            #[cfg(test)]
            workers,
        }
    }

    fn set_may_ask(&self, allowed: bool) {
        self.shared.set_may_ask(allowed);
    }

    fn poll_cached(&self, slot: usize) -> PollResult {
        if !self.poller_running {
            return PollResult::SyncFallback;
        }
        match self.shared.slot(slot) {
            Some(reading) => PollResult::Ready(reading),
            None => PollResult::Pending,
        }
    }

    fn try_queue_rumble(&self, slot: usize, low: u16, high: u16, allowed: bool) -> bool {
        if !self.rumble_running {
            return false;
        }
        // While `!allowed`, still enqueue `(0, 0)` stop vibration so it overwrites
        // any pending non-zero burst and stops the motor once `may_ask` resumes.
        if allowed || (low == 0 && high == 0) {
            self.shared.set_rumble(slot, low, high);
        }
        true
    }
}

#[cfg(test)]
impl Drop for AsyncXInput {
    fn drop(&mut self) {
        self.shared.shutdown();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(any(windows, test))]
fn poll_xinput_slot(
    xinput: &AsyncXInput,
    slot: usize,
    allowed: bool,
    now: Instant,
    empty_until: &mut [Option<Instant>; PADS],
    sync_xinput: impl FnOnce(usize) -> Option<(PadState, u32)>,
) -> SlotAction {
    xinput.set_may_ask(allowed);
    match xinput.poll_cached(slot) {
        PollResult::Ready(polled) => {
            if !allowed {
                return SlotAction::RearmPaused;
            }
            SlotAction::XInput(polled)
        }
        PollResult::Pending => {
            if !allowed {
                return SlotAction::RearmPaused;
            }
            SlotAction::Pending
        }
        PollResult::SyncFallback => {
            if empty_until[slot].is_some_and(|until| now < until) {
                return SlotAction::XInput(None);
            }
            if !allowed {
                return SlotAction::RearmPaused;
            }
            match sync_xinput(slot) {
                Some(reading) => {
                    empty_until[slot] = None;
                    SlotAction::XInput(Some(reading))
                }
                None => {
                    empty_until[slot] = Some(now + EMPTY_SLOT_RECHECK);
                    SlotAction::XInput(None)
                }
            }
        }
    }
}

#[cfg(any(windows, test))]
fn send_xinput_rumble(
    xinput: &AsyncXInput,
    slot: usize,
    low: u16,
    high: u16,
    allowed: bool,
    sync_set: impl FnOnce(usize, u16, u16),
) {
    xinput.set_may_ask(allowed);
    if xinput.try_queue_rumble(slot, low, high, allowed) {
        return;
    }
    if allowed {
        sync_set(slot, low, high);
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
#[cfg(windows)]
mod host {
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, SetCursorPos,
    };

    use super::*;

    const POLL_INTERVAL: Duration = Duration::from_millis(4);

    /// `WINMAC_XINPUT_ASYNC=1` (off by default): poll XInput controllers and
    /// dispatch rumble on background threads so Wine HID stalls do not block
    /// the title thread.
    fn async_xinput_on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var_os("WINMAC_XINPUT_ASYNC").is_some_and(|v| v == "1");
            if on {
                tracing::info!(
                    "WINMAC_XINPUT_ASYNC=1: XInput polling and rumble run on background threads"
                );
            }
            on
        })
    }

    /// Whether host XInput pads are enabled (`WINMAC_HOST_PADS!=0`).
    fn host_pads_enabled() -> bool {
        // macOS port: `WINMAC_HOST_PADS=0` leaves every XInput slot empty, so
        // only the keyboard's stand-in pad exists (bench runs: a controller
        // waking over Bluetooth took over from the scripted keys and paused
        // The title, queue89 29 Nov).
        static HOST_PADS: OnceLock<bool> = OnceLock::new();
        *HOST_PADS.get_or_init(|| std::env::var("WINMAC_HOST_PADS").as_deref() != Ok("0"))
    }

    fn poll_xinput_hw(slot: usize) -> Option<(PadState, u32)> {
        let mut state = XINPUT_STATE::default();
        // SAFETY: room for the state.
        if unsafe { XInputGetState(slot as u32, &mut state) } != 0 {
            None
        } else {
            Some((convert(&state.Gamepad), state.dwPacketNumber))
        }
    }

    fn send_rumble_hw(slot: usize, low: u16, high: u16) {
        let speeds = XINPUT_VIBRATION {
            wLeftMotorSpeed: low,
            wRightMotorSpeed: high,
        };
        // SAFETY: a valid vibration; an empty slot just fails.
        unsafe { XInputSetState(slot as u32, &speeds) };
    }

    static XINPUT: OnceLock<AsyncXInput> = OnceLock::new();

    impl AsyncXInput {
        fn get() -> &'static Self {
            XINPUT.get_or_init(Self::start)
        }

        fn start() -> Self {
            Self::start_with(
                |f| std::thread::Builder::new().name("xinput poller".into()).spawn(f),
                |f| std::thread::Builder::new().name("xinput rumble".into()).spawn(f),
                POLL_INTERVAL,
                EMPTY_SLOT_RECHECK,
                poll_xinput_hw,
                send_rumble_hw,
            )
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// The triggers `(right, left)` of a poll's buttons: the left button (bit 0) is RT, the right button (bit 1)
    /// LT, each a full press.
    fn mouse_triggers(m: &winmac_gpu::MetalMouse) -> (f32, f32) {
        (f32::from(u8::from(m.buttons & 1 != 0)), f32::from(u8::from(m.buttons & 2 != 0)))
    }

    #[derive(Default)]
    struct MousePad {
        locked: bool,
        toggle_held: bool,
        last_pos: Option<(i32, i32)>,
        wheel: u32,
        last_wheel: u32,
        /// Smoothed mouse velocity in px/sec (25 ms EMA) so 8 ms polls never
        /// discard mouse motion between lower-FPS game frames.
        vx: f64,
        vy: f64,
        last_poll: Option<Instant>,
        was_captured: bool,
    }

    impl MousePad {
        /// `WINMAC_MOUSE_PAD` (on unless 0): mouse look and buttons on the
        /// keyboard's stand-in pad.
        fn enabled() -> bool {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| {
                let on = super::mouse_pad_enabled();
                if on {
                    tracing::info!(
                        sens = Self::sensitivity(),
                        deadzone = Self::deadzone(),
                        keymap = ?layout(),
                        "mouse-to-gamepad look enabled (WINMAC_MOUSE_PAD): click game window to capture cursor, Option+Esc releases"
                    );
                }
                on
            })
        }

        fn sensitivity() -> f64 {
            static SENS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
            *SENS.get_or_init(|| {
                std::env::var("WINMAC_MOUSE_SENS")
                    .ok()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| {
                        // Support legacy tiny values (e.g. 0.025) as relative multiplier around 0.025.
                        if v < 0.1 {
                            (v / 0.025).clamp(0.1, 8.0)
                        } else {
                            v.clamp(0.1, 8.0)
                        }
                    })
                    .unwrap_or(1.0)
            })
        }

        fn deadzone() -> f64 {
            static DZ: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
            *DZ.get_or_init(|| {
                std::env::var("WINMAC_MOUSE_DEADZONE")
                    .ok()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v.clamp(0.0, 0.45))
                    .unwrap_or(DEFAULT_MOUSE_DEADZONE)
            })
        }

        /// The mouse's travel to the camera (direct when it can be) and to the bindings.
        fn look(&mut self, dx: f64, dy: f64) -> (f32, f32) {
            if xbox_layout() {
                return self.step_velocity(dx, dy);
            }
            MOTION_DX.fetch_add(dx.round() as i32, Ordering::Relaxed);
            MOTION_DY.fetch_add(dy.round() as i32, Ordering::Relaxed);
            crate::modules::title_controls::add_motion(dx.round() as i32, dy.round() as i32);
            if crate::modules::title_controls::camera_live() {
                self.reset_velocity();
                return (0.0, 0.0);
            }
            self.step_velocity(dx, dy)
        }

        fn step_velocity(&mut self, dx: f64, dy: f64) -> (f32, f32) {
            let now = Instant::now();
            let dt = self
                .last_poll
                .map_or(0.008, |prev| now.duration_since(prev).as_secs_f64().clamp(0.001, 0.1));
            self.last_poll = Some(now);
            let inst_vx = dx / dt;
            let inst_vy = dy / dt;
            // 25 ms exponential smoothing time constant: keeps mouse motion
            // continuous across 8 ms host polls and 20-60 FPS game frames.
            let alpha = 1.0 - (-dt / 0.025).exp();
            self.vx = self.vx * (1.0 - alpha) + inst_vx * alpha;
            self.vy = self.vy * (1.0 - alpha) + inst_vy * alpha;
            if self.vx.hypot(self.vy) < 2.0 {
                self.vx = 0.0;
                self.vy = 0.0;
            }
            mouse_velocity_stick(self.vx, self.vy, super::controls::mouse_speed(Self::sensitivity()), Self::deadzone())
        }

        fn reset_velocity(&mut self) {
            self.vx = 0.0;
            self.vy = 0.0;
            self.last_poll = None;
        }

        fn poll(&mut self) -> PadState {
            if !Self::enabled() {
                return PadState::default();
            }
            // Prefer native macOS AppKit relative mouse deltas + click-to-capture
            // + scroll wheel via the Metal bridge when active.
            if let Some(m) = winmac_gpu::metal_poll_mouse() {
                if m.captured != self.was_captured {
                    self.was_captured = m.captured;
                    tracing::info!(captured = m.captured, "mouse look: cursor capture");
                }
                if !m.captured {
                    self.wheel = 0;
                    self.last_wheel = 0;
                    MOUSE_HELD.store(0, Ordering::Relaxed);
                    self.reset_velocity();
                    crate::modules::title_controls::drop_motion();
                    return PadState::default();
                }
                let (right_x, right_y) = self.look(m.dx, m.dy);
                let mut btns = scroll_pulse(m.scroll_y, &mut self.wheel, &mut self.last_wheel, xbox_layout());
                MOUSE_HELD.store(m.buttons, Ordering::Relaxed);
                let pc = pc_keymap_enabled();
                // The PC layout's bindings take the buttons; the legacy one has them as they were.
                if !pc && m.buttons & 4 != 0 {
                    btns |= RIGHT_STICK;
                }
                let (right_trigger, left_trigger) =
                    if pc { (0.0, 0.0) } else { mouse_triggers(&m) };
                return PadState {
                    buttons: btns,
                    right_trigger, // LMB -> RT
                    left_trigger,  // RMB -> LT
                    right_x,
                    right_y,
                    ..Default::default()
                };
            }
            // mac: under the Metal backend the bridge is the mouse's only source (before its window's monitor
            // is in, nothing); the Win32 cursor below is for the D3D12 host.
            if std::env::var("WINMAC_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("metal")) {
                return PadState::default();
            }
            let Some(hwnd) = focused_window() else {
                self.locked = false;
                self.toggle_held = false;
                self.last_pos = None;
                self.reset_velocity();
                return PadState::default();
            };
            let mut rect = RECT::default();
            let mut tl = POINT { x: 0, y: 0 };
            let mut br = POINT { x: 0, y: 0 };
            let mut pt = POINT { x: 0, y: 0 };
            // SAFETY: plain Win32 window/cursor queries on valid pointers.
            let ok = unsafe {
                if GetClientRect(hwnd, &mut rect) == 0 {
                    false
                } else {
                    br.x = rect.right;
                    br.y = rect.bottom;
                    ClientToScreen(hwnd, &mut tl) != 0
                        && ClientToScreen(hwnd, &mut br) != 0
                        && GetCursorPos(&mut pt) != 0
                }
            };
            if !ok || br.x <= tl.x || br.y <= tl.y {
                self.last_pos = None;
                return PadState::default();
            }
            let in_client = pt.x >= tl.x && pt.x < br.x && pt.y >= tl.y && pt.y < br.y;
            let cx = tl.x + (br.x - tl.x) / 2;
            let cy = tl.y + (br.y - tl.y) / 2;

            // SAFETY: plain key-state queries.
            let key_down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
            let toggle_now = key_down(if xbox_layout() { 0x77 } else { 0x75 }); // F8 or F6
            let esc = key_down(0x1B); // VK_ESCAPE

            if toggle_now && !self.toggle_held {
                self.locked = !self.locked;
                if self.locked {
                    // SAFETY: centers cursor inside our focused client area.
                    unsafe { SetCursorPos(cx, cy) };
                    self.last_pos = Some((cx, cy));
                } else {
                    self.last_pos = None;
                }
            }
            self.toggle_held = toggle_now;
            if esc && self.locked {
                self.locked = false;
                self.last_pos = None;
            }

            let (dx, dy) = if self.locked {
                let d = (pt.x - cx, pt.y - cy);
                if d != (0, 0) {
                    // SAFETY: re-centers cursor for continuous 360-degree look.
                    unsafe { SetCursorPos(cx, cy) };
                }
                self.last_pos = Some((cx, cy));
                d
            } else if in_client {
                let d = self
                    .last_pos
                    .map_or((0, 0), |(lx, ly)| (pt.x - lx, pt.y - ly));
                self.last_pos = Some((pt.x, pt.y));
                d
            } else {
                self.last_pos = None;
                self.reset_velocity();
                return PadState::default();
            };

            let (right_x, right_y) = self.look(f64::from(dx), f64::from(dy));
            let held = [(0x01, 1), (0x02, 2), (0x04, 4), (0x05, 8), (0x06, 16)]
                .into_iter()
                .filter(|&(vk, _)| key_down(vk))
                .fold(0, |all, (_, bit)| all | bit);
            MOUSE_HELD.store(held, Ordering::Relaxed);
            let pc = pc_keymap_enabled();
            let right_trigger = if !pc && key_down(0x01) { 1.0 } else { 0.0 }; // VK_LBUTTON -> RT
            let left_trigger = if !pc && key_down(0x02) { 1.0 } else { 0.0 }; // VK_RBUTTON -> LT
            PadState {
                left_trigger,
                right_trigger,
                right_x,
                right_y,
                ..Default::default()
            }
        }
    }

    #[derive(Default)]
    pub(super) struct Host {
        empty_until: [Option<Instant>; PADS],
        native: dualsense::NativePad,
        /// macOS port: `WINMAC_INPUT_REFOCUS`.
        refocus: super::mac::Refocus,
        /// macOS port: `WINMAC_INPUT_WATCH`.
        watch: super::mac::Watch,
        /// macOS port: `WINMAC_PAD_REARM`.
        rearm: super::mac::PadRearm,
        /// Virtual-gamepad right stick and triggers from host mouse.
        mouse: MousePad,
        /// The scripted keys in the last `keys`.
        script: Vec<u8>,
    }

    fn key_state(vk: u8) -> KeyState {
        KeyState {
            // SAFETY: plain query.
            scan_code: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },
            virtual_key: vk,
            // shortcut: no characters (code point 0); the
            // title reads scan codes and virtual keys only.
            ..Default::default()
        }
    }

    impl Source for Host {
        fn native_connection(&self) -> u64 { self.native.connection }

        fn trigger_motors(&self) -> bool {
            dualsense::enabled() && dualsense::feedback_enabled()
        }

        fn pad(&mut self, slot: usize) -> Option<PadState> {
            let t = now();
            if !host_pads_enabled() {
                return self.rearm.pad(slot, Some(None), t);
            }
            if dualsense::enabled() {
                let before = self.native.connection;
                let route = self.native.pad(slot, winmac_gpu::dualsense::poll);
                if before != self.native.connection {
                    self.empty_until.fill(None);
                    if self.native.connection != 0 && let Some(xinput) = XINPUT.get() {
                        xinput.shared.suspend_for_native();
                    }
                    tracing::info!(connection = self.native.connection, "DualSense route (0 = Wine)");
                }
                match route {
                    dualsense::Route::Wine => {}
                    dualsense::Route::Empty => return None,
                    dualsense::Route::Native(mut pad, packet) => {
                        if !xbox_layout() {
                            pad.buttons = MAPPING.remap(pad.buttons);
                        }
                        self.watch.pad(slot, Some((pad, packet)), now());
                        return Some(pad);
                    }
                }
            }
            if async_xinput_on() {
                let allowed = self.rearm.may_ask(t);
                let xinput = AsyncXInput::get();
                let mut polled = match poll_xinput_slot(
                    xinput,
                    slot,
                    allowed,
                    Instant::now(),
                    &mut self.empty_until,
                    poll_xinput_hw,
                ) {
                    SlotAction::Pending => return None,
                    SlotAction::RearmPaused => return self.rearm.pad(slot, None, t),
                    SlotAction::XInput(polled) => polled,
                };
                if let Some((ref mut pad, _)) = polled
                    && !xbox_layout()
                {
                    pad.buttons = MAPPING.remap(pad.buttons);
                }
                self.watch.pad(slot, polled, t);
                let out = self.rearm.pad(slot, Some(polled), t);
                xinput.set_may_ask(self.rearm.may_ask(t));
                return out;
            }
            if self.empty_until[slot].is_some_and(|until| Instant::now() < until) {
                self.watch.pad(slot, None, t);
                return self.rearm.pad(slot, Some(None), t);
            }
            // macOS port: XInput is not asked while `WINMAC_PAD_REARM`
            // re-arms its reads; the slot reports what the watchdog says.
            if !self.rearm.may_ask(t) {
                return self.rearm.pad(slot, None, t);
            }
            let mut state = XINPUT_STATE::default();
            // SAFETY: room for the state.
            if unsafe { XInputGetState(slot as u32, &mut state) } != 0 {
                self.empty_until[slot] = Some(Instant::now() + EMPTY_SLOT_RECHECK);
                self.watch.pad(slot, None, t);
                return self.rearm.pad(slot, Some(None), t);
            }
            self.empty_until[slot] = None;
            static MAPPING: LazyLock<bind::Bindings> = LazyLock::new(bind::load);
            let mut pad = convert(&state.Gamepad);
            if !xbox_layout() {
                pad.buttons = MAPPING.remap(pad.buttons);
            }
            let packet = state.dwPacketNumber;
            self.watch.pad(slot, Some((pad, packet)), t);
            self.rearm.pad(slot, Some(Some((pad, packet))), t)
        }

        fn keys(&mut self) -> Vec<KeyState> {
            // macOS port: scripted keys also in the normal build, so a test
            // run needs nobody at the keyboard (empty unless WINMAC_KEYS is set).
            let mut down = scripted();
            self.script.clone_from(&down);
            let focused = focused();
            let mut held = Vec::new();
            // macOS port: `WINMAC_HOST_KEYS=0` reads no key of the host's
            // keyboard, so only the scripted keys reach the title (bench runs:
            // keys pressed at the Mac while a scripted run had the focus walked
            // the man and swung the camera, 7 Dec). As `WINMAC_HOST_PADS=0`.
            static HOST_KEYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if focused && *HOST_KEYS.get_or_init(|| std::env::var("WINMAC_HOST_KEYS").as_deref() != Ok("0")) {
                // Left/right modifier keys only, as devices report them; no
                // mouse buttons (below 0x08).
                held = (0x08..=0xFE_u8)
                    .filter(|vk| !(0x10..=0x12).contains(vk) && !down.contains(vk))
                    // SAFETY: plain queries.
                    .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                    .collect();
            }
            self.refocus.filter(focused, &mut held);
            down.extend(held);
            self.watch.keys(&down, now());
            down.into_iter().map(key_state).collect()
        }

        #[cfg(any(test, feature = "diagnostics"))]
        fn scripted_keys(&mut self) -> Vec<KeyState> {
            #[cfg(feature = "diagnostics")]
            {
                scripted().into_iter().map(key_state).collect()
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                Vec::new()
            }
        }

        fn script_keys(&mut self) -> Vec<u8> {
            self.script.clone()
        }

        fn mouse_pad(&mut self) -> PadState {
            self.mouse.poll()
        }

        fn rumble(&mut self, slot: usize, levels: [u16; 4]) {
            let [low, high, ..] = levels;
            let t = now();
            self.watch.rumble(slot, low, high, t);
            if self.native.connection != 0 {
                // Never write to Wine's duplicate of the native pad.
                if slot == 0 && dualsense::feedback_enabled() {
                    winmac_gpu::dualsense::feedback(self.native.connection, levels);
                }
                return;
            }
            if !host_pads_enabled() {
                return;
            }
            // macOS port: `WINMAC_PAD_RUMBLE=0` drops it; not while
            // `WINMAC_PAD_REARM` re-arms XInput.
            let allowed = self.rearm.rumble(slot, low, high, t);
            if super::mac::rumble_dropped() {
                if async_xinput_on() {
                    AsyncXInput::get().set_may_ask(allowed);
                }
                return;
            }
            if async_xinput_on() {
                send_xinput_rumble(AsyncXInput::get(), slot, low, high, allowed, send_rumble_hw);
                return;
            }
            if !allowed {
                return;
            }
            send_rumble_hw(slot, low, high);
        }
    }

    /// Debugging aid: `WINMAC_KEYS=<seconds>:<key>,...` holds each key for
    /// 0.2 s that long after input starts, with or without focus. A key is a
    /// letter, a digit, or `Enter`, `Esc`, `Tab`, `Back`, `Up`, `Down`,
    /// `Left`, `Right` (the stand-in pad's table maps them to buttons).
    /// In every build, so that unattended runs can get past the title's
    /// prompts; unset, it holds nothing.
    fn scripted() -> Vec<u8> {
        // macOS port: `<seconds>:<key>[:<seconds held>]`; a key is held
        // 0.2 s unless the entry says how long (a stick direction needs
        // seconds at a frame or two per second). `menu:<key>[:<every>
        // [:<draws>]]` presses at the start screens by what the frames show
        // (`menu`), alone or with timed entries.
        type Script = (Instant, Vec<(Duration, u8, Duration)>, Mutex<Vec<super::menu::State>>);
        static SCRIPT: LazyLock<Script> = LazyLock::new(|| {
            let list = std::env::var("WINMAC_KEYS").unwrap_or_default();
            let mut menus = Vec::new();
            for entry in list.split(',').filter(|e| e.trim().starts_with("menu:")) {
                match super::menu::parse(entry, super::virtual_key) {
                    Some(menu) => menus.push(super::menu::State::new(menu)),
                    None => tracing::warn!(entry, "WINMAC_KEYS: a menu entry that does not parse; left out"),
                }
            }
            let keys = list.split(',').filter_map(|entry| {
                let (at, key) = entry.split_once(':')?;
                let (key, held) = match key.split_once(':') {
                    Some((key, held)) => (
                        key,
                        Duration::try_from_secs_f64(held.trim().parse().ok()?).ok()?,
                    ),
                    None => (key, Duration::from_millis(200)),
                };
                let vk = super::virtual_key(key)?;
                Some((
                    Duration::try_from_secs_f64(at.trim().parse().ok()?).ok()?,
                    vk,
                    held,
                ))
            });
            (Instant::now(), keys.collect(), Mutex::new(menus))
        });
        let (start, keys, menus) = &*SCRIPT;
        let now = start.elapsed();
        let mut down: Vec<u8> = keys
            .iter()
            .filter(|&&(at, _, held)| (at..at + held).contains(&now))
            .map(|&(_, vk, _)| vk)
            .collect();
        let mut menus = lock(menus);
        if !menus.is_empty() {
            let (frames, draws) = winmac_gpu::queue::last_presented();
            let waiting = winmac_gpu::pipeline::waiting();
            let sample = super::menu::Sample {
                frames,
                draws,
                waiting,
            };
            for menu in menus.iter_mut() {
                let (held, event) = menu.step(now.as_secs_f64(), sample);
                if let Some(event) = event {
                    tracing::info!("{}", menu.line(&event));
                }
                if held && !down.contains(&menu.menu.key) {
                    down.push(menu.menu.key);
                }
            }
        }
        down
    }

    /// Returns the foreground window if it belongs to our process.
    fn focused_window() -> Option<HWND> {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            GetWindowThreadProcessId(hwnd, &mut process);
            (process == GetCurrentProcessId()).then_some(hwnd)
        }
    }

    /// The foreground window is one of ours (the title's or our fallback).
    fn focused() -> bool {
        focused_window().is_some()
    }

    #[test]
    fn host_pads_convert_to_console_pads() {
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_START | XINPUT_GAMEPAD_DPAD_LEFT,
            bLeftTrigger: 255,
            sThumbLX: -32768,
            sThumbLY: 32767,
            ..Default::default()
        };
        let state = convert(&pad);
        assert_eq!(state.buttons, A | MENU | LEFT);
        assert_eq!(
            (
                state.left_trigger,
                state.left_x,
                state.left_y,
                state.right_x
            ),
            (1.0, -1.0, 1.0, 0.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::HleResolver;
    use crate::HostPolicy;
    use winmac_loader::Provenance;
    use winmac_pe::ImportSymbol;

    #[derive(Default)]
    struct FakeHost {
        trigger_motors: bool,
        connection: u64,
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        scripted: Vec<KeyState>,
        rumble: Vec<(usize, [u16; 4])>,
    }

    struct Fake(Arc<Mutex<FakeHost>>);

    impl Source for Fake {
        fn native_connection(&self) -> u64 {
            self.0.lock().unwrap().connection
        }
        fn trigger_motors(&self) -> bool {
            self.0.lock().unwrap().trigger_motors
        }
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            self.0.lock().unwrap().pads[slot]
        }
        fn keys(&mut self) -> Vec<KeyState> {
            self.0.lock().unwrap().keys.clone()
        }
        fn scripted_keys(&mut self) -> Vec<KeyState> {
            self.0.lock().unwrap().scripted.clone()
        }
        fn rumble(&mut self, slot: usize, levels: [u16; 4]) {
            self.0.lock().unwrap().rumble.push((slot, levels));
        }
    }

    #[test]
    fn f10_tolerates_drift_and_waits_for_held_sticks() {
        for value in [0.06, 0.2, 0.25] {
            let rest = PadState { left_trigger: value, right_x: -value, ..PadState::default() };
            assert!(!off_rest(&rest));
            let active = PadState { left_trigger: 0.75, right_y: -0.8, ..rest };
            assert!(off_rest(&active));
            let mut held = HeldControls::default();
            let mut sample = active;
            held.filter(true, &mut sample);
            sample = active;
            held.filter(false, &mut sample);
            assert_eq!(sample, PadState::default());
            sample = rest;
            held.filter(false, &mut sample);
            sample = active;
            held.filter(false, &mut sample);
            assert_eq!(sample, active);
        }
    }

    #[test]
    fn f10_wine_waits_for_neutral_before_resuming() {
        let (hub, host) = fake_with(false);
        let poll = |right_x, left_trigger, buttons, taken| {
            host.lock().unwrap().pads[0] = Some(PadState {
                right_x, left_trigger, buttons, ..PadState::default()
            });
            hub.poll_with_menu(|_| taken);
            let r = current(hub, GAMEPAD_KIND, 0).unwrap();
            let sample = pad(r);
            release(r);
            sample
        };
        poll(0.7, 0.9, B, false); // establish a connected device before opening F10
        assert_eq!(poll(0.7, 0.9, B, true), PadState::default());
        assert_eq!(poll(0.7, 0.1, 0, false), PadState::default());
        assert_eq!(poll(0.1, 0.6, 0, false), PadState::default());
        poll(0.1, 0.2, 0, false);
        assert_eq!(poll(0.7, 0.8, A, false).buttons, A);
    }

    #[test]
    fn f10_release_is_per_button_trigger_key_and_slot() {
        let key = |virtual_key| KeyState { virtual_key, ..KeyState::default() };
        for close in [B, VIEW | MENU, 0] {
            let mut recovery = MenuRelease::default();
            let mut mouse = PadState::default();
            let mut keys = vec![key(0x79)];
            let mut pads = [None; PADS];
            let pad = PadState { buttons: close, right_trigger: 0.35, left_x: 0.35, ..PadState::default() };
            pads[0] = Some(pad);
            assert_ne!(menu_actions(&pads, &keys) & crate::settings::TOGGLE, 0);
            recovery.filter(true, 0, &mut pads, &mut keys, &mut mouse);
            assert!(keys.is_empty());
            assert_eq!(pads[0], Some(PadState::default()));
            for _ in 0..500 {
                keys = vec![key(0x79), key(b'W')];
                pads[0] = Some(PadState { buttons: (close & !MENU) | A, left_trigger: 0.8, ..pad });
                pads[1] = Some(pad);
                recovery.filter(false, 0, &mut pads, &mut keys, &mut mouse);
                assert_eq!(keys, [key(b'W')]);
                assert_eq!(pads[1], Some(pad));
                let p = pads[0].unwrap();
                assert_eq!((p.left_x, p.left_trigger, p.right_trigger, p.buttons), (0., 0.8, 0., A));
            }
            pads[0] = Some(PadState::default());
            recovery.filter(false, 0, &mut pads, &mut keys, &mut mouse);
            pads[0] = Some(pad);
            keys = vec![key(0x79)];
            recovery.filter(false, 0, &mut pads, &mut keys, &mut mouse);
            assert_eq!(pads[0], Some(pad));
            assert_eq!(keys, [key(0x79)]);
            recovery.filter(true, 0, &mut pads, &mut keys, &mut mouse);
            pads[0] = None;
            recovery.filter(false, 0, &mut pads, &mut keys, &mut mouse);
            pads[0] = Some(pad);
            recovery.filter(false, 0, &mut pads, &mut keys, &mut mouse);
            assert_eq!(pads[0], Some(pad));
        }
    }

    #[test]
    fn f10_replacement_pad_does_not_inherit_held_controls() {
        let held = PadState { buttons: B, right_trigger: 0.8, ..PadState::default() };
        for (first, next) in [(0, 5), (5, 0), (5, 6)] {
            let mut recovery = MenuRelease::default();
            let mut pads = [None; PADS];
            let mut keys = vec![key(0x79)];
            let mut mouse = held;
            pads[0] = Some(held);
            recovery.filter(true, first, &mut pads, &mut keys, &mut mouse);
            assert_eq!(mouse, PadState::default());
            pads[0] = Some(held);
            keys = vec![key(0x79), key(b'W')];
            mouse = PadState { right_x: 0.6, ..held };
            recovery.filter(false, next, &mut pads, &mut keys, &mut mouse);
            assert_eq!(pads[0], Some(held));
            assert_eq!(keys, [key(b'W')]);
            assert_eq!(mouse, PadState { right_x: 0.6, ..PadState::default() });
            recovery.filter(false, next, &mut pads, &mut keys, &mut mouse);
            mouse = held;
            recovery.filter(false, next, &mut pads, &mut keys, &mut mouse);
            assert_eq!(mouse, held);
        }
    }

    fn fake() -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        fake_with(false)
    }

    fn fake_with(one_pad: bool) -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        let host = Arc::new(Mutex::new(FakeHost::default()));
        let hub = Hub::new(Box::new(Fake(Arc::clone(&host))), one_pad);
        hub.poll();
        (hub, host)
    }

    fn key(virtual_key: u8) -> KeyState {
        KeyState {
            scan_code: u32::from(virtual_key) + 0x100,
            virtual_key,
            ..Default::default()
        }
    }

    fn slot<F: Copy, T>(object: *const T, offset: usize) -> F {
        // SAFETY: our objects start with their table, which has the slot.
        let f = unsafe { *(*(object as *const *const *const ())).add(offset / 8) };
        // SAFETY: the caller names the slot's signature.
        unsafe { std::mem::transmute_copy(&f) }
    }

    /// Device callbacks seen: device index, current and previous status.
    type Log = Mutex<Vec<(usize, u32, u32)>>;

    extern "system" fn record(
        _token: u64,
        context: *mut c_void,
        device: *const Device,
        _timestamp: u64,
        current: u32,
        previous: u32,
    ) {
        // SAFETY: the test passes its log and one of the hub's devices.
        let (log, index) = unsafe { (&*(context as *const Log), (*device).index) };
        log.lock().unwrap().push((index, current, previous));
    }

    fn register(hub: &Hub, kind: u32, enumeration: u32, log: &Log) -> u64 {
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let mut token = 0;
        let context = log as *const Log as *mut c_void;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let hr = register(
            &hub.object,
            std::ptr::null(),
            kind,
            1,
            enumeration,
            context,
            Some(record),
            &mut token,
        );
        assert_eq!(hr, S_OK);
        assert_ne!(token, 0);
        token
    }

    fn result(hr: HRESULT, out: *const c_void) -> Result<*const Reading, HRESULT> {
        if hr == S_OK {
            Ok(out.cast())
        } else {
            assert!(out.is_null());
            Err(hr)
        }
    }

    fn current(hub: &Hub, kind: u32, device: usize) -> Result<*const Reading, HRESULT> {
        type Current = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let hr = slot::<Current, _>(&hub.object, 0x20)(
            &hub.object,
            kind,
            &hub.devices[device],
            &mut out,
        );
        result(hr, out)
    }

    fn walk(hub: &Hub, offset: usize, from: *const Reading) -> Result<*const Reading, HRESULT> {
        type Walk = extern "system" fn(This, *const Reading, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let device = reading(from).device;
        let hr =
            slot::<Walk, _>(&hub.object, offset)(&hub.object, from, GAMEPAD_KIND, device, &mut out);
        result(hr, out)
    }

    fn pad(reading: *const Reading) -> PadState {
        let mut state = PadState::default();
        let get =
            slot::<extern "system" fn(*const Reading, *mut PadState) -> bool, _>(reading, 0xb0);
        assert!(get(reading, &mut state));
        state
    }

    fn stamp(reading: *const Reading) -> (u64, u64) {
        let time = slot::<extern "system" fn(*const Reading) -> u64, _>(reading, 0x28);
        let sequence = slot::<extern "system" fn(*const Reading, u32) -> u64, _>(reading, 0x20);
        (time(reading), sequence(reading, GAMEPAD_KIND))
    }

    fn release(reading: *const Reading) {
        slot::<extern "system" fn(*const Reading) -> u32, _>(reading, 0x10)(reading);
    }

    #[test]
    fn ordinal_one_resolves_to_create() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("GameInput.dll", &ImportSymbol::Ordinal(1)),
            Some(Provenance::Hle)
        );
        assert_eq!(r.classify("GameInput.dll", &ImportSymbol::Ordinal(2)), None);
    }

    /// `WINMAC_ONE_PAD`: a host pad switched on
    /// feeds the stand-in beside the keyboard and the scripted keys, takes
    /// its rumble, and no device comes or goes.
    #[test]
    fn a_host_pad_feeds_the_one_pad_which_never_goes() {
        let (hub, host) = fake_with(true);
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);
        let one = |hub: &Hub| match &hub.state().slots[FALLBACK].history.back().unwrap().value {
            Value::Pad(p) => *p,
            Value::Keys(_) => unreachable!(),
        };
        // W is immediate on both layouts. D intentionally ramps in the
        // PC layout, so its exact value depends on the poll interval.
        host.lock().unwrap().keys = vec![key(b'W')];
        hub.poll();
        assert_eq!(one(hub).left_y, 1.0);
        host.lock().unwrap().pads[2] = Some(PadState {
            buttons: A,
            left_x: -0.5,
            ..Default::default()
        });
        host.lock().unwrap().scripted = vec![key(b'X')];
        hub.poll();
        let p = one(hub);
        assert_eq!((p.buttons, p.left_x, p.left_y), (A | X, -0.5, 1.0));
        assert!(!hub.state().slots[2].connected);
        assert_eq!(hub.devices[FALLBACK].info.rumble_motors, 0x3);
        let device: *const Device = &hub.devices[FALLBACK];
        set_rumble(device, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(host.lock().unwrap().rumble, [(2, [u16::MAX, 0, 0, 0])]);
        // And off again.
        {
            let mut h = host.lock().unwrap();
            h.pads[2] = None;
            h.keys.clear();
            h.scripted.clear();
        }
        hub.poll();
        assert_eq!(one(hub), PadState::default());
        assert_eq!(log.lock().unwrap().len(), 1);
        set_rumble(device, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(host.lock().unwrap().rumble.len(), 1);
    }

    #[test]
    fn trigger_motors_follow_the_source_and_its_one_pad() {
        for trigger_motors in [false, true] {
            for one_pad in [false, true] {
                let host = FakeHost { trigger_motors, ..Default::default() };
                let hub = Hub::new(Box::new(Fake(Arc::new(Mutex::new(host)))), one_pad);
                let first = if trigger_motors { 0xf } else { 0x3 };
                assert_eq!(hub.devices[0].info.rumble_motors, first);
                for device in &hub.devices[1..PADS] {
                    assert_eq!(device.info.rumble_motors, 0x3);
                }
                assert_eq!(hub.devices[FALLBACK].info.rumble_motors, if one_pad { first } else { 0 });
            }
        }
    }

    /// Off (the default), the stand-in has no motors and its rumble goes
    /// nowhere.
    #[test]
    fn without_one_pad_the_stand_in_has_no_rumble() {
        let (hub, host) = fake();
        assert_eq!(hub.devices[FALLBACK].info.rumble_motors, 0);
        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            ..Default::default()
        });
        hub.poll();
        set_rumble(&hub.devices[FALLBACK], &[1.0, 0.0, 0.0, 0.0]);
        assert!(host.lock().unwrap().rumble.is_empty());
    }

    #[test]
    fn pads_connect_report_and_disconnect() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        // Blocking enumeration ran before registration returned: with no
        // host pad the keyboard's stand-in is the only one.
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            left_x: 0.5,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[1..],
            [(1, STATUS_CONNECTED, 0), (FALLBACK, 0, STATUS_CONNECTED)]
        );

        let first = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(first).buttons, A);
        assert_eq!(pad(first).left_x, 0.5);
        // No change, no new reading.
        hub.poll();
        let again = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(again, first);
        release(again);

        std::thread::sleep(Duration::from_millis(2));
        host.lock().unwrap().pads[1].as_mut().unwrap().buttons = B;
        hub.poll();
        let second = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(second).buttons, B);
        let (t1, s1) = stamp(first);
        let (t2, s2) = stamp(second);
        assert!(t2 > t1 && s2 == s1 + 1);
        assert!(t2 <= now());

        // The title's edge check: previous of current, and back again.
        assert_eq!(walk(hub, 0x30, second), Ok(first));
        assert_eq!(walk(hub, 0x28, first), Ok(second));
        assert_eq!(walk(hub, 0x28, second), Err(READING_NOT_FOUND));
        assert_eq!(walk(hub, 0x30, first), Err(READING_NOT_FOUND));
        for r in [first, first, second, second] {
            release(r);
        }

        host.lock().unwrap().pads[1] = None;
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[3..],
            [(1, 0, STATUS_CONNECTED), (FALLBACK, STATUS_CONNECTED, 0)]
        );
        assert_eq!(current(hub, GAMEPAD_KIND, 1), Err(DEVICE_DISCONNECTED));
        // The stand-in is back, at rest.
        let rest = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(rest), PadState::default());
        release(rest);
    }

    #[test]
    fn a_gamepad_reading_survives_255_changes_and_expires_on_the_next() {
        let (hub, host) = fake();
        host.lock().unwrap().pads[1] = Some(PadState { left_x: -1.0, ..Default::default() });
        hub.poll();
        let first = current(hub, GAMEPAD_KIND, 1).unwrap();

        // One device changes between frames while the title keeps its last reading.
        for i in 0..255 {
            let x = if i % 2 == 0 { 1.0 } else { -1.0 };
            host.lock().unwrap().pads[1].as_mut().unwrap().left_x = x;
            hub.poll();
        }
        let second = walk(hub, 0x28, first).unwrap();
        assert_eq!(stamp(second).1, stamp(first).1 + 1);
        assert_eq!(pad(second).left_x, 1.0);

        host.lock().unwrap().pads[1].as_mut().unwrap().left_x = -1.0;
        hub.poll();
        assert_eq!(walk(hub, 0x28, first), Err(REFERENCE_TOO_OLD));
        let third = walk(hub, 0x28, second).unwrap();
        assert_eq!(stamp(third).1, stamp(second).1 + 1);
        assert_eq!(pad(third).left_x, -1.0);
        for r in [first, second, third] {
            release(r);
        }
    }

    #[test]
    fn with_no_device_readings_are_walked_across_devices_in_time_order() {
        type Walk = extern "system" fn(This, *const Reading, u32, *const Device, Out) -> HRESULT;
        let any = |hub: &Hub, offset, from, kind| {
            let mut out = std::ptr::null();
            let walk = slot::<Walk, _>(&hub.object, offset);
            result(
                walk(&hub.object, from, kind, std::ptr::null(), &mut out),
                out,
            )
        };
        let both = GAMEPAD_KIND | KEYBOARD_KIND;
        let tick = || std::thread::sleep(Duration::from_millis(2));
        let (hub, host) = fake();
        // The first poll: the stand-in pad and the keyboard, at one time.
        let stand_in = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        let no_keys = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        tick();
        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            ..Default::default()
        });
        hub.poll();
        let pad_a = current(hub, GAMEPAD_KIND, 1).unwrap();
        tick();
        host.lock().unwrap().keys = vec![key(b'W')];
        hub.poll();
        let w = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        tick();
        host.lock().unwrap().pads[1].as_mut().unwrap().buttons = B;
        hub.poll();
        let pad_b = current(hub, GAMEPAD_KIND, 1).unwrap();

        let order = [stand_in, no_keys, pad_a, w, pad_b];
        for pair in order.windows(2) {
            assert_eq!(any(hub, 0x28, pair[0], both), Ok(pair[1]));
            assert_eq!(any(hub, 0x30, pair[1], both), Ok(pair[0]));
        }
        assert_eq!(any(hub, 0x30, stand_in, both), Err(READING_NOT_FOUND));
        assert_eq!(any(hub, 0x28, pad_b, both), Err(READING_NOT_FOUND));
        // Only gamepads: the keyboard's readings are skipped.
        assert_eq!(any(hub, 0x28, stand_in, GAMEPAD_KIND), Ok(pad_a));
        assert_eq!(any(hub, 0x28, pad_a, GAMEPAD_KIND), Ok(pad_b));
        assert_eq!(any(hub, 0x30, pad_a, GAMEPAD_KIND), Ok(stand_in));
        // Naming the device keeps the walk on it.
        assert_eq!(walk(hub, 0x30, pad_a), Err(READING_NOT_FOUND));
        for r in order {
            release(r);
        }
    }

    #[test]
    fn keys_feed_the_keyboard_and_the_stand_in_pad() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, KEYBOARD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(KEYBOARD, STATUS_CONNECTED, 0)]);

        let keys = vec![key(b'W'), key(0x0D), key(b'L'), key(b'C')];
        host.lock().unwrap().keys = keys.clone();
        hub.poll();
        let r = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        let count = slot::<extern "system" fn(*const Reading) -> u32, _>(r, 0x70);
        let state =
            slot::<extern "system" fn(*const Reading, u32, *mut KeyState) -> u32, _>(r, 0x78);
        assert_eq!(count(r), 4);
        let mut got = [KeyState::default(); 8];
        assert_eq!(state(r, 8, got.as_mut_ptr()), 4);
        assert_eq!(got[..4], keys[..]);
        release(r);

        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(
            pad(r),
            PadState {
                buttons: A,
                left_y: 1.0,
                right_x: 1.0,
                right_trigger: 1.0,
                ..Default::default()
            }
        );
        release(r);
        // A keyboard reading is no gamepad reading.
        assert_eq!(current(hub, GAMEPAD_KIND, KEYBOARD), Err(READING_NOT_FOUND));
    }

    #[test]
    fn async_enumeration_waits_for_the_poll_and_unregistering_stops_callbacks() {
        let (hub, host) = fake();
        let log = Log::default();
        let token = register(hub, GAMEPAD_KIND, ASYNC_ENUMERATION, &log);
        assert!(log.lock().unwrap().is_empty());
        hub.poll();
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(unregister(&hub.object, token, 5000));
        host.lock().unwrap().pads[0] = Some(PadState {
            buttons: A,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn unregistering_waits_for_a_running_callback() {
        use std::sync::atomic::AtomicBool;
        static INSIDE: AtomicBool = AtomicBool::new(false);
        static LEAVE: AtomicBool = AtomicBool::new(false);
        static FROM_INSIDE: AtomicU32 = AtomicU32::new(0);
        extern "system" fn slow(
            token: u64,
            context: *mut c_void,
            _: *const Device,
            _: u64,
            _: u32,
            _: u32,
        ) {
            // From inside its own callback, unregistering fails at once.
            let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(context, 0x68);
            if !unregister(context.cast(), token, 0) {
                FROM_INSIDE.fetch_add(1, Ordering::SeqCst);
            }
            INSIDE.store(true, Ordering::SeqCst);
            while !LEAVE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (hub, host) = fake();
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let mut token = 0;
        let context = (&raw const hub.object).cast_mut().cast();
        assert_eq!(
            register(
                &hub.object,
                std::ptr::null(),
                GAMEPAD_KIND,
                1,
                0,
                context,
                Some(slow),
                &mut token
            ),
            S_OK
        );
        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            ..Default::default()
        });
        let poller = std::thread::spawn(|| hub.poll());
        while !INSIDE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(
            !unregister(&hub.object, token, 5000),
            "times out while it runs"
        );
        let leave = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            LEAVE.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(unregister(&hub.object, token, u64::MAX), "waits for it");
        assert!(start.elapsed() >= Duration::from_millis(40));
        assert_eq!(FROM_INSIDE.load(Ordering::SeqCst), 1);
        poller.join().unwrap();
        leave.join().unwrap();
    }

    #[test]
    fn devices_are_found_by_id_and_rumble_reaches_the_host() {
        let (hub, host) = fake();
        host.lock().unwrap().pads[2] = Some(PadState::default());
        hub.poll();
        let device = &hub.devices[2] as *const Device;
        let info = slot::<extern "system" fn(*const Device) -> *const u8, _>(device, 0x18);
        // SAFETY: the info has the id at +0x20.
        let id = unsafe { *(info(device).add(0x20) as *const [u8; 32]) };
        assert_ne!(id, [0; 32]);

        type Find = extern "system" fn(This, *const [u8; 32], Out) -> HRESULT;
        let find = slot::<Find, _>(&hub.object, 0x80);
        let mut out = std::ptr::null();
        assert_eq!(find(&hub.object, &id, &mut out), S_OK);
        assert_eq!(out, device.cast());
        assert_eq!(find(&hub.object, &[1; 32], &mut out), DEVICE_NOT_FOUND);
        assert!(out.is_null());

        type Rumble = extern "system" fn(*const Device, *const [f32; 4]);
        let rumble = slot::<Rumble, _>(device, 0x50);
        rumble(device, &[0.5, 1.0, 0.25, 1.25]);
        rumble(&hub.devices[FALLBACK], &[1.0; 4]);
        rumble(device, std::ptr::null());
        assert_eq!(host.lock().unwrap().rumble, [(2, [32767, 65535, 16383, 65535]), (2, [0; 4])]);
    }

    #[test]
    fn scripted_keys_merge_into_connected_host_pad() {
        let (hub, host) = fake();
        let physical = PadState {
            buttons: B,
            left_x: -0.5,
            ..Default::default()
        };
        {
            let mut h = host.lock().unwrap();
            h.pads[1] = Some(physical);
            h.scripted = vec![key(0x0D), key(b'W'), key(b'C')];
        }
        hub.poll();

        assert_eq!(
            current(hub, GAMEPAD_KIND, FALLBACK),
            Err(DEVICE_DISCONNECTED)
        );
        let r = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(
            pad(r),
            PadState {
                buttons: B | A,
                left_x: -0.5,
                left_y: 1.0,
                right_trigger: 1.0,
                ..Default::default()
            }
        );
        release(r);

        host.lock().unwrap().scripted.clear();
        hub.poll();
        let r = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(r), physical);
        release(r);
    }

    #[test]
    fn f10_clears_keyboard_steering_until_a_fresh_press() {
        let (hub, host) = fake_with(true);
        host.lock().unwrap().connection = 1;
        let read = || {
            let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
            let sample = pad(r);
            release(r);
            sample
        };
        let press = |keys: &[u8], taken| {
            host.lock().unwrap().keys = keys.iter().copied().map(key).collect();
            hub.poll_with_menu(|_| taken);
            read()
        };
        let right = press(b"D", false).left_x;
        if pc_keymap_enabled() && steer_ramp_enabled() {
            assert!(right > 0.0 && right < 1.0);
        } else {
            assert_eq!(right, 1.0);
        }
        assert_eq!(press(&[b'D', 0x79], true), PadState::default());
        assert_eq!(press(b"D", true), PadState::default());
        assert_eq!(press(&[b'D', 0x79], true), PadState::default());
        // Even with D and F10 still down, a different key works immediately.
        let moved = press(&[b'D', 0x79, b'W'], false);
        assert_eq!((moved.left_x, moved.left_y), (0.0, 1.0));
        assert_eq!(press(b"", false), PadState::default());
        assert!(press(b"D", false).left_x > 0.0);
    }

    #[test]
    fn f10_clears_unread_input_and_releases_a_latched_neutral_reading() {
        for one in [true, false] {
            let (hub, host) = fake_with(one);
            host.lock().unwrap().connection = 1;
            let device = if one { FALLBACK } else { 0 };
            // A hand-out will be held across the next poll regardless of machine speed.
            hub.state().mac = mac::latch_for_tests(u64::MAX);
            let set = |buttons, right_trigger| {
                host.lock().unwrap().pads[0] = Some(PadState {
                    buttons, right_trigger, ..PadState::default()
                });
            };
            let read = || {
                let r = current(hub, GAMEPAD_KIND, device).unwrap();
                let sample = pad(r);
                release(r);
                sample
            };
            // A short press and an accelerator peak arrive before the panel opens.
            // The title has not read them yet.
            set(X, 0.9);
            hub.poll_with_menu(|_| false);
            hub.state().steer_x = 0.85;
            set(VIEW | MENU, 0.7);
            hub.poll_with_menu(|actions| {
                assert_eq!(actions, crate::settings::TOGGLE);
                true
            });
            assert_eq!(read(), PadState::default());
            assert_eq!(hub.state().steer_x, 0.);
            set(B, 0.7);
            hub.poll_with_menu(|actions| {
                assert_eq!(actions, crate::settings::BACK);
                true
            });
            assert_eq!(read(), PadState::default());
            set(B | A, 0.7);
            hub.poll_with_menu(|_| false);
            assert_eq!(read(), PadState { buttons: A, ..PadState::default() });
        }
    }

    #[test]
    fn latch_shows_a_tap_between_readings_once_and_held_buttons_while_held() {
        let (hub, host) = fake();
        let set = |buttons| {
            host.lock().unwrap().pads[1] = Some(PadState {
                buttons,
                left_x: 0.1,
                ..Default::default()
            })
        };
        let read = || {
            let r = current(hub, GAMEPAD_KIND, 1).unwrap();
            let buttons = pad(r).buttons;
            release(r);
            buttons
        };
        let tap = || {
            set(A);
            hub.poll();
            set(0);
            hub.poll();
        };
        set(0);
        hub.poll();
        // Off (the default): the title never sees a tap between two readings.
        tap();
        assert_eq!(read(), 0);

        hub.state().mac = mac::latch_for_tests(0);
        hub.poll();
        assert_eq!(read(), 0);
        tap();
        assert_eq!(read(), A, "the tap");
        hub.poll();
        assert_eq!(read(), 0, "once");
        hub.poll();
        assert_eq!(read(), 0);

        // Held across readings: down in each, up in the first after release.
        set(B);
        for _ in 0..3 {
            hub.poll();
            assert_eq!(read(), B);
        }
        set(0);
        hub.poll();
        assert_eq!(read(), 0);
    }

    #[test]
    fn historical_temporal_reading_keeps_an_unread_tap_latched() {
        let (hub, _) = fake();
        hub.state().mac = mac::latch_for_tests(0);
        let index = 1;
        let sample = |timestamp, buttons| {
            let mut state = hub.state();
            let host = PadState {
                buttons,
                ..Default::default()
            };
            let latched = state.mac.latch(index, Some(host), timestamp);
            state.update(
                &hub.devices,
                index,
                latched.map(Value::Pad),
                timestamp,
                &mut Vec::new(),
            );
        };
        let read_at = |timestamp| {
            type Temporal = extern "system" fn(This, u64, *const Device, Out) -> HRESULT;
            let mut out = std::ptr::null();
            let hr = slot::<Temporal, _>(&hub.object, 0x38)(
                &hub.object,
                timestamp,
                &hub.devices[index],
                &mut out,
            );
            let reading = result(hr, out).unwrap();
            let buttons = pad(reading).buttons;
            release(reading);
            buttons
        };

        sample(10, 0);
        sample(20, A);
        sample(30, 0);
        assert_eq!(read_at(10), 0);

        sample(40, 0);
        assert_eq!(
            read_at(40),
            A,
            "the historical read did not observe the tap"
        );

        sample(50, 0);
        assert_eq!(read_at(50), 0, "reading the latest state consumed the tap");
    }

    #[test]
    fn switched_off_receiver_does_not_hide_the_keyboard_stand_in() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        // A receiver answering with an all-zero state while its pad is off
        // stays disconnected and leaves the keyboard stand-in active.
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        assert_eq!(log.lock().unwrap().len(), 1);
        assert_eq!(current(hub, GAMEPAD_KIND, 0), Err(DEVICE_DISCONNECTED));

        host.lock().unwrap().keys = vec![key(0x0D), key(b'W')];
        hub.poll();
        let stand_in = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(
            pad(stand_in),
            PadState {
                buttons: A,
                left_y: 1.0,
                ..Default::default()
            }
        );
        release(stand_in);

        // Scripted diagnostic keys drive the stand-in without latching the
        // idle receiver slot as an active physical controller.
        {
            let mut h = host.lock().unwrap();
            h.keys.clear();
            h.scripted = vec![key(b'X')];
        }
        hub.poll();
        assert_eq!(current(hub, GAMEPAD_KIND, 0), Err(DEVICE_DISCONNECTED));
        let scripted_r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(scripted_r).buttons, X);
        release(scripted_r);

        host.lock().unwrap().scripted.clear();
        hub.poll();
        let rest = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(rest), PadState::default());
        release(rest);

        // Turning the pad on and pressing a button connects slot 0, drops the
        // stand-in, and preserves that first press as the current reading.
        host.lock().unwrap().pads[0] = Some(PadState {
            buttons: B,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[1..],
            [(0, STATUS_CONNECTED, 0), (FALLBACK, 0, STATUS_CONNECTED)]
        );
        assert_eq!(
            current(hub, GAMEPAD_KIND, FALLBACK),
            Err(DEVICE_DISCONNECTED)
        );
        let first = current(hub, GAMEPAD_KIND, 0).unwrap();
        assert_eq!(pad(first).buttons, B);
        release(first);

        // Releasing the button back to rest keeps slot 0 connected.
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        let idle = current(hub, GAMEPAD_KIND, 0).unwrap();
        assert_eq!(pad(idle), PadState::default());
        release(idle);

        // Unplugging clears `seen_input` so a later neutral receiver on the
        // same slot does not take the stand-in away again.
        host.lock().unwrap().pads[0] = None;
        hub.poll();
        assert_eq!(current(hub, GAMEPAD_KIND, 0), Err(DEVICE_DISCONNECTED));

        {
            let mut h = host.lock().unwrap();
            h.pads[0] = Some(PadState::default());
            h.keys = vec![key(0x0D)];
        }
        hub.poll();
        assert_eq!(current(hub, GAMEPAD_KIND, 0), Err(DEVICE_DISCONNECTED));
        let back = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(back).buttons, A);
        release(back);
    }

    #[test]
    fn xbox_layout_keeps_the_original_face_buttons() {
        for (vk, button) in [(0xA0, A), (0x20, X), (b'F', Y), (b'R', B), (0x08, B), (0x26, UP)] {
            assert_eq!(fallback_with(&[key(vk)], true).buttons, button);
        }
    }

    #[test]
    fn xbox_layout_mouse_deadzone_and_steer_ramp() {
        // PC keymap: LShift=A (sprint), Space=X (jump/handbrake), F=Y (vehicle),
        // R=B (reload), Tab=LB (wheel), Q=RB (cover), LCtrl=L3 (crouch), Esc=Menu, LAlt=walk.
        let pc = fallback_with(
            &[key(b'W'), key(0xA4), key(0xA0), key(0x20), key(b'F'), key(b'R'), key(0x09), key(b'Q'), key(0xA2), key(0x1B)],
            true,
        );
        assert_eq!(pc.buttons, A | X | Y | B | LEFT_SHOULDER | RIGHT_SHOULDER | LEFT_STICK | MENU);
        assert!((pc.left_y - 0.42).abs() < 1e-5, "LAlt scales movement to walk speed");

        // Mouse velocity deadzone compensation: tiny movement immediately clears default deadzone.
        let (rx, ry) = mouse_velocity_stick(50.0, 0.0, 1.0, DEFAULT_MOUSE_DEADZONE);
        assert!(rx > DEFAULT_MOUSE_DEADZONE as f32 && rx < 0.5, "small velocity clears deadzone smoothly: {rx}");
        assert_eq!(ry, 0.0);
        assert_eq!(mouse_velocity_stick(0.5, 0.5, 1.0, DEFAULT_MOUSE_DEADZONE), (0.0, 0.0));

        // Steering ramp: 16 ms step ramps smoothly instead of jumping straight to 1.0.
        let s1 = ramp_steer(0.0, 1.0, 0.016);
        assert!(s1 > 0.1 && s1 < 0.3, "gradual ramp: {s1}");
        let s2 = ramp_steer(s1, 1.0, 0.20);
        assert_eq!(s2, 1.0, "reaches full lock");
        let s3 = ramp_steer(1.0, 0.0, 0.03);
        assert!(s3 < 0.6 && s3 > 0.3, "fast recenter: {s3}");

        // Scroll wheel pulses LB/RB with a release poll between repeats (63ec651).
        let (mut pending, mut last) = (0, 0);
        assert_eq!(scroll_pulse(1.0, &mut pending, &mut last, true), LEFT_SHOULDER);
        assert_eq!(scroll_pulse(1.0, &mut pending, &mut last, true), 0);
        assert_eq!(scroll_pulse(0.0, &mut pending, &mut last, true), LEFT_SHOULDER);
        assert_eq!(scroll_pulse(-1.0, &mut pending, &mut last, true), RIGHT_SHOULDER);

        assert_eq!(scroll_pulse(1.0, &mut pending, &mut last, false), LEFT);
        assert_eq!(scroll_pulse(-1.0, &mut pending, &mut last, false), RIGHT);

        // Mouse look and buttons merge onto the keyboard's pad (4025563).
        let merged = merge_pad(pc, PadState { right_trigger: 1.0, right_x: 0.4, ..Default::default() });
        assert_eq!(merged.right_trigger, 1.0);
        assert!((merged.right_x - 0.4).abs() < 1e-6);
    }

    #[test]
    fn xbox_layout_leaves_scripted_keys_on_the_old_table() {
        let (hub, _host) = fake();
        let mut state = hub.state();
        // Tab and C held by the host: LB and crouch (L3) in the PC layout; scripted Tab is View, scripted C the
        // right trigger, as run scripts have them.
        let host_only = state.keyboard_pad_as(&[key(0x09), key(b'C')], &[], 1, true);
        assert_eq!(host_only.buttons, LEFT_SHOULDER | LEFT_STICK);
        assert_eq!(host_only.right_trigger, 0.0);
        let scripted = state.keyboard_pad_as(&[key(0x09), key(b'C')], &[0x09, b'C'], 2, true);
        assert_eq!(scripted.buttons, VIEW);
        assert_eq!(scripted.right_trigger, 1.0);
        // Without the PC layout every key is on the old table.
        assert_eq!(state.keyboard_pad_as(&[key(0x09)], &[], 3, false).buttons, VIEW);
    }

    #[test]
    fn native_takeover_discards_pending_rumble_and_late_wine_polls() {
        let shared = XInputShared::new();
        let mut snap = [None; PADS];
        snap[0] = Some(Some((PadState { buttons: A, ..Default::default() }, 7)));
        shared.update_slots(0, &snap, &[true; PADS]);
        shared.set_rumble(0, 100, 200);
        shared.suspend_for_native();
        assert!(!shared.may_ask());
        assert_eq!(shared.slot(0), None);
        shared.set_may_ask(true);
        shared.update_slots(0, &snap, &[true; PADS]);
        assert_eq!(shared.slot(0), None);
        assert_eq!(shared.take_pending_rumble(), None);
        shared.update_slots(1, &snap, &[true; PADS]);
        assert_eq!(shared.slot(0), snap[0]);
        shared.set_rumble(0, 300, 400);
        assert_eq!(shared.take_pending_rumble(), Some((0, 300, 400)));
    }

    #[test]
    fn xinput_shared_coalesces_rumble_and_updates_slots() {
        let shared = XInputShared::new();
        assert_eq!(shared.slot(0), None);
        let pad = PadState {
            buttons: A,
            ..Default::default()
        };
        let mut snap = [None; PADS];
        let mut updated = [false; PADS];
        snap[0] = Some(Some((pad, 7)));
        updated[0] = true;
        shared.update_slots(0, &snap, &updated);
        assert_eq!(shared.slot(0), Some(Some((pad, 7))));
        assert_eq!(shared.slot(1), None);

        // Disconnection overwrites only the updated slot.
        snap[0] = Some(None);
        shared.update_slots(0, &snap, &updated);
        assert_eq!(shared.slot(0), Some(None));

        // Coalesced rumble keeps only the latest speeds per slot and respects `may_ask`.
        shared.set_rumble(0, 1000, 2000);
        shared.set_rumble(0, 3000, 4000);
        shared.set_rumble(2, 500, 600);
        shared.set_may_ask(false);
        assert_eq!(shared.take_pending_rumble(), None);
        shared.set_may_ask(true);
        assert_eq!(shared.take_pending_rumble(), Some((0, 3000, 4000)));
        assert_eq!(shared.take_pending_rumble(), Some((2, 500, 600)));
        assert_eq!(shared.take_pending_rumble(), None);
    }

    #[test]
    fn async_xinput_poller_start_failure_falls_back_independently() {
        let (rumble_tx, rumble_rx) = std::sync::mpsc::channel();
        let xinput = AsyncXInput::start_with(
            |_| Err(std::io::Error::other("synthetic poller spawn failure")),
            |f| std::thread::Builder::new().name("test xinput rumble".into()).spawn(f),
            Duration::from_millis(1),
            EMPTY_SLOT_RECHECK,
            |_| None,
            move |slot, low, high| {
                let _ = rumble_tx.send((slot, low, high));
            },
        );
        assert!(!xinput.poller_running);
        assert!(xinput.rumble_running);

        let mut empty_until = [None; PADS];
        let t0 = Instant::now();
        let pad_a = PadState { buttons: A, ..Default::default() };

        let mut sync_calls = 0usize;
        let out0 = poll_xinput_slot(&xinput, 0, true, t0, &mut empty_until, |_| {
            sync_calls += 1;
            None
        });
        assert_eq!(out0, SlotAction::XInput(None));
        assert_eq!(sync_calls, 1);
        assert!(empty_until[0].is_some());

        // Within empty backoff, sync XInput is skipped.
        let out0_cached = poll_xinput_slot(
            &xinput,
            0,
            true,
            t0 + Duration::from_millis(10),
            &mut empty_until,
            |_| {
                sync_calls += 1;
                None
            },
        );
        assert_eq!(out0_cached, SlotAction::XInput(None));
        assert_eq!(sync_calls, 1);

        let out1 = poll_xinput_slot(&xinput, 1, true, t0, &mut empty_until, |_| {
            Some((pad_a, 7))
        });
        assert_eq!(out1, SlotAction::XInput(Some((pad_a, 7))));

        // Rumble still runs asynchronously without invoking the sync fallback.
        let mut sync_rumble_called = false;
        send_xinput_rumble(&xinput, 1, 1234, 5678, true, |_, _, _| {
            sync_rumble_called = true;
        });
        assert!(!sync_rumble_called);
        assert_eq!(
            rumble_rx.recv_timeout(Duration::from_secs(1)),
            Ok((1, 1234, 5678))
        );
    }

    #[test]
    fn async_xinput_rumble_start_failure_falls_back_independently() {
        let pad_b = PadState { buttons: B, ..Default::default() };
        let xinput = AsyncXInput::start_with(
            |f| std::thread::Builder::new().name("test xinput poller".into()).spawn(f),
            |_| Err(std::io::Error::other("synthetic rumble spawn failure")),
            Duration::from_millis(1),
            EMPTY_SLOT_RECHECK,
            move |slot| if slot == 0 { Some((pad_b, 42)) } else { None },
            |_, _, _| unreachable!("rumble worker never started"),
        );
        assert!(xinput.poller_running);
        assert!(!xinput.rumble_running);

        let mut empty_until = [None; PADS];
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut got = SlotAction::Pending;
        while Instant::now() < deadline {
            got = poll_xinput_slot(&xinput, 0, true, Instant::now(), &mut empty_until, |_| {
                unreachable!("live async poller must not fall back to sync XInputGetState")
            });
            if got != SlotAction::Pending {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(got, SlotAction::XInput(Some((pad_b, 42))));

        let mut sent = Vec::new();
        send_xinput_rumble(&xinput, 0, 9000, 4500, false, |s, l, h| sent.push((s, l, h)));
        assert!(sent.is_empty());
        send_xinput_rumble(&xinput, 0, 9000, 4500, true, |s, l, h| sent.push((s, l, h)));
        assert_eq!(sent, vec![(0, 9000, 4500)]);
    }

    #[test]
    fn async_xinput_both_workers_failed_fall_back_synchronously() {
        let xinput = AsyncXInput::start_with(
            |_| Err(std::io::Error::other("poller failed")),
            |_| Err(std::io::Error::other("rumble failed")),
            Duration::from_millis(1),
            EMPTY_SLOT_RECHECK,
            |_| unreachable!(),
            |_, _, _| unreachable!(),
        );
        assert!(!xinput.poller_running);
        assert!(!xinput.rumble_running);

        let mut empty_until = [None; PADS];
        let pad = PadState { buttons: MENU | A, ..Default::default() };
        let out = poll_xinput_slot(&xinput, 0, true, Instant::now(), &mut empty_until, |_| {
            Some((pad, 3))
        });
        assert_eq!(out, SlotAction::XInput(Some((pad, 3))));

        let mut sent = Vec::new();
        send_xinput_rumble(&xinput, 0, 100, 200, true, |s, l, h| sent.push((s, l, h)));
        assert_eq!(sent, vec![(0, 100, 200)]);
    }

    #[test]
    fn async_xinput_queued_stop_vibration_survives_may_ask_false() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let first_gate = std::sync::atomic::AtomicBool::new(true);

        let xinput = AsyncXInput::start_with(
            |_| Err(std::io::Error::other("poller not needed")),
            |f| std::thread::Builder::new().name("test xinput rumble".into()).spawn(f),
            Duration::from_millis(1),
            EMPTY_SLOT_RECHECK,
            |_| None,
            move |slot, low, high| {
                let _ = sent_tx.send((slot, low, high));
                if first_gate.swap(false, Ordering::AcqRel) {
                    let _ = entered_tx.send(());
                    let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                }
            },
        );
        assert!(xinput.rumble_running);

        // Hold worker inside `send_rumble` so queued `(0, 0)` sits in the queue when `may_ask` flips false.
        send_xinput_rumble(&xinput, 0, 50000, 50000, true, |_, _, _| unreachable!());
        assert_eq!(sent_rx.recv_timeout(Duration::from_secs(1)), Ok((0, 50000, 50000)));
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(()));

        send_xinput_rumble(&xinput, 0, 0, 0, true, |_, _, _| unreachable!());
        xinput.set_may_ask(false);
        release_tx.send(()).unwrap();

        assert_eq!(
            sent_rx.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );

        xinput.set_may_ask(true);
        assert_eq!(sent_rx.recv_timeout(Duration::from_secs(1)), Ok((0, 0, 0)));

        // A `(0, 0)` stop arriving while `!may_ask` overwrites a pending non-zero burst and delivers on resume.
        xinput.set_may_ask(false);
        xinput.shared.set_rumble(1, 40000, 40000);
        send_xinput_rumble(&xinput, 1, 0, 0, false, |_, _, _| unreachable!());
        assert_eq!(
            sent_rx.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        xinput.set_may_ask(true);
        assert_eq!(sent_rx.recv_timeout(Duration::from_secs(1)), Ok((1, 0, 0)));
    }
}
