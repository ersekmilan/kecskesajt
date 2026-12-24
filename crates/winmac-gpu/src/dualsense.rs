//! The Apple GameController side of the native Metal bridge, entry 25.
//! No controller framework object or pointer crosses Wine's ABI.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Live output controls, numbered as in wm_dualsense (op 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Control {
    Grip = 0,
    Boost = 1,
    Pulses = 2,
    Split = 3,
    Trigger = 4,
    Resistance = 5,
    Adaptive = 6,
    Light = 7,
    Audio = 8,
    Gain = 9,
    Touchpad = 10,
    Scanner = 11,
    SpeakerLevel = 12,
    Speaker = 13,
    // Read on the driving thread. Never send this through the pad ABI.
    Limiter,
}

impl Control {
    pub fn launch_value(self) -> u32 {
        self.launch_with(|key| std::env::var(key).ok())
    }

    // F10 resolves Default through these values. Only return a row's
    // advertised choices, even when started from an arbitrary shell.
    fn launch_with(self, get: impl Fn(&str) -> Option<String>) -> u32 {
        let flag = |key| u32::from(get(key).as_deref() == Some("1"));
        let number = |key, max, fallback| {
            get(key)
                .and_then(|v| v.parse::<u32>().ok().filter(|&n| n <= max && n.to_string() == v))
                .unwrap_or(fallback)
        };
        match self {
            Self::Grip => number("WINMAC_DUALSENSE_GRIP", 10, 10),
            Self::Trigger => number("WINMAC_DUALSENSE_TRIGGER", 10, 10),
            Self::Boost => number("WINMAC_DUALSENSE_BOOST", 3, 0),
            Self::Pulses => flag("WINMAC_DUALSENSE_PULSES"),
            Self::Split => flag("WINMAC_DUALSENSE_SPLIT"),
            Self::Resistance => match number("WINMAC_DUALSENSE_RESISTANCE", 40, 20) {
                n @ (0 | 10 | 15 | 20 | 25 | 30 | 35 | 40) => n,
                _ => 20,
            },
            Self::Limiter => flag("WINMAC_DUALSENSE_SPEED_LIMITER"),
            Self::Adaptive => number("WINMAC_DUALSENSE_ADAPTIVE", 10, 5 * flag("WINMAC_DUALSENSE_EFFECTS")),
            Self::Audio if flag("WINMAC_DUALSENSE_AUDIO") == 1 => {
                match get("WINMAC_DUALSENSE_AUDIO_MODE").as_deref() {
                    None | Some("2") => 2,
                    Some("0") => 0,
                    // Explicit trace or a malformed override must never open output.
                    Some(_) => 1,
                }
            }
            Self::Audio => 0,
            Self::Gain => number("WINMAC_DUALSENSE_GAIN", 10, 10),
            Self::Scanner => number("WINMAC_DUALSENSE_SCANNER", 3, flag("WINMAC_DUALSENSE_SPEAKER")),
            Self::Speaker => number("WINMAC_DUALSENSE_CONTROLLER_SPEAKER", 1, flag("WINMAC_DUALSENSE_SPEAKER")),
            Self::SpeakerLevel => number("WINMAC_DUALSENSE_SPEAKER_LEVEL", 10, 3),
            Self::Touchpad => number(
                "WINMAC_DUALSENSE_TOUCHPAD",
                3,
                flag("WINMAC_DUALSENSE_MAP") | (flag("WINMAC_DUALSENSE_SWIPES") << 1),
            ),
            Self::Light => {
                let fallback = if get("WINMAC_DUALSENSE_LIGHT").is_some() {
                    2
                } else {
                    flag("WINMAC_DUALSENSE_EFFECTS")
                };
                number("WINMAC_DUALSENSE_LIGHT_MODE", 7, fallback)
            }
        }
    }
}

// Settings load before Metal exists. Only the native pad poll delivers
// changes, without touching the Xbox path or opening Metal from input.
const COUNT: usize = Control::Speaker as usize + 1;
static VALUES: [AtomicU32; COUNT] = [const { AtomicU32::new(0) }; COUNT];
static CHANGED: AtomicU32 = AtomicU32::new(0);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static USB_STATUS: AtomicU32 = AtomicU32::new(0);

/// Status from the last native poll, independent of the user's saved mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsbStatus {
    #[default]
    Off,
    Trace,
    Muted,
    Multiple,
    Unavailable,
    Open,
    Sending,
    SilentOutput,
}

static SPEAKER_STATUS: AtomicU32 = AtomicU32::new(0);

pub fn speaker_status() -> u32 {
    SPEAKER_STATUS.load(Ordering::Relaxed)
}

pub fn usb_status() -> UsbStatus {
    match USB_STATUS.load(Ordering::Relaxed) {
        1 => UsbStatus::Trace,
        2 => UsbStatus::Muted,
        3 => UsbStatus::Multiple,
        4 => UsbStatus::Unavailable,
        5 => UsbStatus::Open,
        6 => UsbStatus::Sending,
        7 => UsbStatus::SilentOutput,
        _ => UsbStatus::Off,
    }
}

/// A requested observer may fail a build or entry check. Report only
/// installed observers to the panel and gate saved USB playback on this.
#[derive(Clone, Copy)]
pub enum Observer {
    Vehicle,
    Effects,
    Audio,
    Map,
    Limiter,
    Speaker,
}

static INSTALLED: AtomicU32 = AtomicU32::new(0);

impl Observer {
    pub fn ready(self) -> bool {
        INSTALLED.load(Ordering::Acquire) & (1 << self as u32) != 0
    }

    #[cfg(windows)]
    pub fn installed(self) {
        INSTALLED.fetch_or(1 << self as u32, Ordering::Release);
        if matches!(self, Self::Speaker) {
            CHANGED.fetch_or((1 << Control::Scanner as usize) | (1 << Control::SpeakerLevel as usize) | (1 << Control::Speaker as usize), Ordering::Release);
        }
        if matches!(self, Self::Audio) {
            CHANGED.fetch_or(1 << Control::Audio as usize, Ordering::Release);
        }
    }
}

#[cfg(any(windows, test))]
static CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// A load-only check or a launch without F10 skips settings::load. Honor
// the same explicit launch switch in that case. A saved choice can only
// take effect after the verified driving routine has been installed.
static LIMITER: std::sync::LazyLock<AtomicBool> =
    std::sync::LazyLock::new(|| AtomicBool::new(Control::Limiter.launch_value() == 1));

pub fn limiter_enabled() -> bool {
    Observer::Limiter.ready() && LIMITER.load(Ordering::Acquire)
}

pub fn ask(control: Control, value: Option<u32>) {
    if control == Control::Limiter {
        LIMITER.store(value.unwrap_or_else(|| control.launch_value()) == 1, Ordering::Release);
        return;
    }
    VALUES[control as usize].store(value.unwrap_or_else(|| control.launch_value()), Ordering::Relaxed);
    CHANGED.fetch_or(1 << control as usize, Ordering::Release);
}

/// True only for a connected native pad on a bridge that accepts tuning.
pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

/// Matches wm_dualsense in tools/metal/bridge/dualsense.h. The bridge assigns
/// a new nonzero connection on each attach, so stale feedback is harmless.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub(crate) op: u64,
    pub connection: u64,
    pub packet: u64,
    pub buttons: u64,
    pub sticks: [f64; 4],
    pub triggers: [f64; 2],
    motors: [u64; 4],
}

const _: () = assert!(size_of::<Sample>() == 112);

impl Sample {
    /// Only valid on a foreground vehicle query. Token zero means expired.
    pub fn vehicle_id(&self) -> Option<u32> {
        self.motors[0].checked_sub(1)?.try_into().ok()
    }
}

#[cfg(any(windows, test))]
pub(crate) fn setting(slot: usize, value: u32) -> Sample {
    Sample {
        op: 6,
        buttons: slot as u64,
        motors: [u64::from(value), 0, 0, 0],
        ..Sample::default()
    }
}

#[cfg(windows)]
fn call(mut sample: Sample) -> Option<Sample> {
    crate::metal::made()?
        .dualsense(&mut sample)
        .then_some(sample)
}

/// Never initialize the GPU from an input thread.
#[cfg(windows)]
pub fn poll() -> Option<Sample> {
    let bridge = crate::metal::made()?;
    poll_with(|sample| bridge.dualsense(sample))
}

#[cfg(any(windows, test))]
fn poll_with(mut send: impl FnMut(&mut Sample) -> bool) -> Option<Sample> {
    static SUPPORTED: AtomicBool = AtomicBool::new(false);
    if CHANGED.load(Ordering::Acquire) != 0 {
        let changes = CHANGED.swap(0, Ordering::Acquire);
        let mut accepted = true;
        for (slot, value) in VALUES.iter().enumerate() {
            if changes & (1 << slot) != 0 {
                if slot >= Control::Scanner as usize && !Observer::Speaker.ready() {
                    continue;
                }
                let mut v = value.load(Ordering::Relaxed);
                if slot == Control::Audio as usize && !Observer::Audio.ready() {
                    v = 0;
                }
                let mut request = setting(slot, v);
                // Earlier bridges leave unknown operations untouched.
                let acknowledged = send(&mut request) && request.op == 0;
                if slot < Control::Scanner as usize {
                    accepted &= acknowledged;
                }
            }
        }
        SUPPORTED.store(accepted, Ordering::Relaxed);
    }
    let mut pad = Sample::default();
    let connected = send(&mut pad) && pad.connection != 0;
    let status = if connected { u32::try_from(pad.motors[1]).unwrap_or(0) } else { 0 };
    USB_STATUS.store(status, Ordering::Relaxed);
    SPEAKER_STATUS.store(if connected { pad.motors[2] as u32 } else { 0 }, Ordering::Relaxed);
    AVAILABLE.store(connected && SUPPORTED.load(Ordering::Relaxed), Ordering::Relaxed);
    CONNECTION.store(if connected { pad.connection } else { 0 }, Ordering::Release);
    connected.then_some(pad)
}

/// Only poll from the verified map update. Deltas can never leak into
/// ordinary gameplay, even when the map closes with fingers still down.
#[cfg(windows)]
pub fn map_motion() -> [f32; 3] {
    let connection = CONNECTION.load(Ordering::Acquire);
    if connection != 0 && available() {
        let q = Sample { op: 9, connection, ..Sample::default() };
        if let Some(s) = call(q).filter(|s| s.op == 0) {
            return std::array::from_fn(|i| s.sticks[i] as f32);
        }
    }
    [0.; 3]
}

#[cfg(windows)]
pub fn menu_active(active: bool) {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(active, Ordering::Relaxed) != active {
        let _ = call(Sample { op: 10, buttons: active.into(), ..Sample::default() });
    }
}

#[cfg(windows)]
pub fn feedback(connection: u64, levels: [u16; 4]) {
    let _ = call(Sample {
        op: 1,
        connection,
        motors: levels.map(u64::from),
        ..Sample::default()
    });
}

#[cfg(windows)]
pub(crate) fn foreground_query() -> Sample {
    Sample {
        op: 3,
        ..Sample::default()
    }
}

/// A foreground pad only. Older bridges leave this query unanswered.
#[cfg(windows)]
pub fn vehicle_pad() -> Option<Sample> {
    call(foreground_query()).filter(|s| s.connection != 0)
}

/// Independent of the rumble channels. Never renew a rumble request here.
#[cfg(windows)]
pub fn vehicle_notch(pad: &Sample, strength: u16, brake_vehicle: Option<u32>) {
    let _ = call(Sample {
        op: 4,
        connection: pad.connection,
        packet: pad.packet,
        buttons: brake_vehicle.map_or(0, |id| u64::from(id) + 1),
        motors: [0, 0, 0, u64::from(strength)],
        ..Sample::default()
    });
}

/// Op 5, motors[0]. Older bridges ignore the alternate hints with zero strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum BrakeHint {
    None = 0,
    Prepare = 1,
    AlternatePrepare = 2,
    AlternateConfirm = 3,
}

/// The title only reports changed effects. This cannot renew vehicle presence.
#[cfg(windows)]
pub fn vehicle_brake(pad: &Sample, strength: u16, hint: BrakeHint) {
    let _ = call(Sample {
        op: 5,
        connection: pad.connection,
        packet: pad.packet,
        buttons: pad.motors[0], // vehicle token returned by the foreground query
        // Older bridges see zero strength for a preparation request.
        motors: [hint as u64, 0, u64::from(strength), 0],
        ..Sample::default()
    });
}

/// A separate mailbox per changed title target. Echo the current vehicle
/// token so a delayed response cannot be applied to the next vehicle.
#[cfg(windows)]
pub fn title_effect(pad: &Sample, target: u8, kind: u8, data: [u8; 16]) {
    let _ = call(Sample {
        op: 7,
        connection: pad.connection,
        packet: pad.packet,
        buttons: u64::from(target),
        motors: [
            u64::from(kind),
            u64::from_le_bytes(data[..8].try_into().unwrap()),
            u64::from_le_bytes(data[8..].try_into().unwrap()),
            pad.motors[0],
        ],
        ..Sample::default()
    });
}

/// A value-only extension of the existing ABI. Nothing is retained from
/// the game mixer buffers and the native side never waits for Core Audio.
#[cfg(windows)]
#[repr(C)]
pub(crate) struct PadAudio {
    sample: Sample,
    left: [f32; 256],
    right: [f32; 256],
}

#[cfg(windows)]
pub fn audio_connection() -> Option<u64> {
    let connection = CONNECTION.load(Ordering::Acquire);
    (connection != 0 && available() && VALUES[Control::Audio as usize].load(Ordering::Relaxed) != 0)
        .then_some(connection)
}

#[cfg(windows)]
pub fn speaker_enabled() -> bool {
    Observer::Speaker.ready() && audio_connection().is_some()
        && VALUES[Control::Speaker as usize].load(Ordering::Relaxed) == 1
        && VALUES[Control::SpeakerLevel as usize].load(Ordering::Relaxed) != 0
        && VALUES[Control::Audio as usize].load(Ordering::Relaxed) == 2
        && VALUES[Control::Gain as usize].load(Ordering::Relaxed) != 0
        && speaker_status() == 4
}

#[cfg(windows)]
pub fn scanner_mode() -> u32 {
    if speaker_enabled() {
        VALUES[Control::Scanner as usize].load(Ordering::Relaxed)
    } else {
        0
    }
}

/// One immediate request, never saved or replayed on a replacement pad.
pub fn test_speaker() -> bool {
    #[cfg(windows)]
    if let Some(connection) = audio_connection().filter(|_| speaker_enabled()) {
        return call(Sample { op: 12, connection, ..Sample::default() })
            .is_some_and(|reply| reply.op == 0);
    }
    false
}

#[cfg(windows)]
pub fn scanner_audio(connection: u64, mono: &[f32; 256]) {
    if scanner_mode() != 0 {
        speaker_block(connection, 0, mono);
    }
}

#[cfg(windows)]
pub fn speaker_audio(connection: u64, mono: &[f32; 256]) {
    if speaker_enabled() {
        speaker_block(connection, 1, mono);
    }
}

// Packet 0 keeps the scanner ABI. Packet 1 is the independent title mix.
#[cfg(windows)]
fn speaker_block(connection: u64, packet: u64, mono: &[f32; 256]) {
    if audio_connection() != Some(connection) {
        return;
    }
    if let Some(metal) = crate::metal::made() {
        let sample = Sample {
            op: 11, packet, connection, buttons: size_of::<PadAudio>() as u64, ..Sample::default()
        };
        metal.pad_audio(&mut PadAudio { sample, left: *mono, right: [0.; 256] });
    }
}

#[cfg(windows)]
pub fn pad_audio(connection: u64, left: &[f32; 256], right: &[f32; 256]) {
    const _: () = assert!(size_of::<PadAudio>() == 2160);
    if let Some(metal) = crate::metal::made() {
        let sample = Sample {
            op: 8, connection, buttons: size_of::<PadAudio>() as u64, ..Sample::default()
        };
        metal.pad_audio(&mut PadAudio { sample, left: *left, right: *right });
    }
}

#[cfg(windows)]
pub fn stop() {
    CONNECTION.store(0, Ordering::Release);
    AVAILABLE.store(false, Ordering::Relaxed);
    USB_STATUS.store(0, Ordering::Relaxed);
    SPEAKER_STATUS.store(0, Ordering::Relaxed);
    let _ = call(Sample {
        op: 2,
        ..Sample::default()
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn launcher_defaults_are_valid_and_usb_requires_opt_in() {
        use super::Control::*;
        for (control, key, default, high) in [
            (Grip, "WINMAC_DUALSENSE_GRIP", 10, 10),
            (Trigger, "WINMAC_DUALSENSE_TRIGGER", 10, 10),
            (Boost, "WINMAC_DUALSENSE_BOOST", 0, 3),
            (Resistance, "WINMAC_DUALSENSE_RESISTANCE", 20, 40),
            (Adaptive, "WINMAC_DUALSENSE_ADAPTIVE", 0, 10),
            (Light, "WINMAC_DUALSENSE_LIGHT_MODE", 0, 7),
            (Gain, "WINMAC_DUALSENSE_GAIN", 10, 10),
            (Scanner, "WINMAC_DUALSENSE_SCANNER", 0, 3),
            (Speaker, "WINMAC_DUALSENSE_CONTROLLER_SPEAKER", 0, 1),
            (SpeakerLevel, "WINMAC_DUALSENSE_SPEAKER_LEVEL", 3, 10),
            (Touchpad, "WINMAC_DUALSENSE_TOUCHPAD", 0, 3),
        ] {
            let read = |v: &str| control.launch_with(|k| (k == key).then(|| v.to_owned()));
            assert_eq!(control.launch_with(|_| None), default);
            assert_eq!(read("0"), 0);
            assert_eq!(read(&high.to_string()), high);
            assert_eq!(read(&(high + 1).to_string()), default);
            for bad in ["", "-1", "1.5", "max", "02", "99999999999"] {
                assert_eq!(read(bad), default);
            }
        }
        for level in 0..=10 {
            assert_eq!(Gain.launch_with(|k| (k == "WINMAC_DUALSENSE_GAIN").then(|| level.to_string())), level);
        }
        let trial = |k: &str| (k == "WINMAC_DUALSENSE_SPEAKER").then(|| "1".to_owned());
        assert_eq!(Speaker.launch_with(trial), 1);
        assert_eq!(Scanner.launch_with(trial), 1);
        assert_eq!(Resistance.launch_with(|_| Some("19".into())), 20);
        assert_eq!(Audio.launch_with(|_| Some("2".into())), 0);
        assert_eq!(Audio.launch_with(|_| None), 0);
        assert_eq!(Audio.launch_with(|k| (k == "WINMAC_DUALSENSE_AUDIO").then(|| "1".into())), 2);
        for (v, expected) in [("2", 2), ("1", 1), ("0", 0), ("invalid", 1), ("", 1), ("02", 1)] {
            assert_eq!(Audio.launch_with(|k| Some(if k.ends_with("_MODE") { v } else { "1" }.into())), expected);
        }
        let legacy = |k: &str| !k.ends_with("_MODE") && !k.ends_with("_TOUCHPAD");
        assert_eq!(Touchpad.launch_with(|k| legacy(k).then(|| "1".into())), 3);
        assert_eq!(Light.launch_with(|k| legacy(k).then(|| "ffeebb".into())), 2);
    }

    use super::*;

    // Run alone, using a dedicated Metal bridge that never opens a device.
    #[cfg(windows)]
    #[test]
    #[ignore = "run tools/metal/bridge/test-dualsense.sh --wine"]
    fn scripted_pad_over_wine() {
        let metal = crate::metal::metal().expect("test Metal bridge");
        let step = |buttons, connection, packet| {
            // Commands to the fixture only. Packet is elapsed milliseconds.
            let mut s = Sample {
                op: u64::MAX,
                buttons,
                connection,
                packet,
                ..Sample::default()
            };
            assert!(metal.dualsense(&mut s));
            assert_eq!(s.op, 0x574d54455354, "requires the scripted pad bridge");
            s
        };
        let tick = |id, ms| step(0, id, ms);
        let gesture = || step(1, 0, 0);
        let drain = || step(2, 0, 0);
        tick(7, 0);
        Observer::Audio.installed();
        for (control, value) in [
            (Control::Grip, 10),
            (Control::Trigger, 10),
            (Control::Resistance, 20),
            (Control::Adaptive, 5),
            (Control::Light, 1),
            (Control::Touchpad, 1),
            (Control::Audio, 1),
            (Control::Gain, 5),
        ] {
            ask(control, Some(value));
        }
        let pad = poll().unwrap();
        assert!(available());
        assert_eq!((pad.buttons, pad.triggers), (4, [0.25, 0.75]));
        tick(7, 8);
        feedback(7, [11, 22, 33, 44]);
        assert_eq!(tick(7, 8).motors, [11, 22, 33, 44]);

        // Vehicle zero is valid. A late brake cannot follow a car change.
        let stop_level = u16::MAX / 5;
        vehicle_notch(&vehicle_pad().unwrap(), stop_level, Some(0));
        let car = vehicle_pad().unwrap();
        vehicle_brake(&car, 0, BrakeHint::Prepare);
        assert_eq!(tick(7, 8).triggers, [0., 13107.]); // L2 already held
        assert_eq!(step(3, 7, 8).triggers, [13107., 13107.]); // L2 released, R2 down
        assert_eq!(tick(7, 8).triggers, [13107., 13107.]); // first pull
        vehicle_brake(&car, stop_level, BrakeHint::None);
        assert_eq!(tick(7, 8).triggers, [13107., 13107.]);
        // Change F10 controls during a held stop. Neither feature should
        // change the raw pedal reading or depend on the other being enabled.
        ask(Control::Limiter, Some(1));
        assert!(!limiter_enabled());
        Observer::Limiter.installed();
        for i in 0..64 {
            let enabled = i % 2 == 0;
            ask(Control::Limiter, Some(u32::from(enabled)));
            let force = if i % 4 < 2 { 0 } else { 20 };
            ask(Control::Resistance, Some(force));
            let current = poll().unwrap();
            assert_eq!(current.triggers, [0.25, 0.75]);
            assert_eq!(limiter_enabled(), enabled);
            vehicle_notch(&current, stop_level, Some(0));
            let level = if force == 0 { 0. } else { 13107. };
            assert_eq!(tick(7, 8).triggers, [level; 2]);
        }
        // An old packet cannot change the car or release the current brake.
        vehicle_notch(&car, 0, None);
        assert_eq!(tick(7, 8).triggers, [13107.; 2]);
        let car = vehicle_pad().unwrap();
        vehicle_brake(&car, 0, BrakeHint::None);
        let mut data = [0; 16];
        data[..3].copy_from_slice(&[12, 34, 56]);
        title_effect(&car, 4, 1, data);
        data[0] = 24;
        data[10] = 7;
        title_effect(&car, 3, 9, data);
        let out = tick(7, 8);
        assert_eq!(out.triggers, [0., 13107.]);
        assert_eq!(out.buttons, 0x0c2238);
        assert_eq!(out.sticks, [0., 9., 24., 7.]);
        vehicle_notch(&car, stop_level, Some(1));
        vehicle_brake(&car, stop_level, BrakeHint::None);
        title_effect(&car, 3, 9, data);
        let out = tick(7, 8);
        assert_eq!(out.triggers, [0., 13107.]);
        assert_eq!(out.sticks, [0.; 4]);
        assert_eq!(tick(7, 251).triggers, [0.; 2]);

        // Each gesture is delivered once. Entering F10 or leaving the map
        // must discard both accumulated motion and further menu touches.
        assert_eq!(map_motion(), [0.; 3]);
        gesture();
        assert_eq!(map_motion(), [0.125, 0.0625, 0.125]);
        assert_eq!(map_motion(), [0.; 3]);
        gesture();
        menu_active(true);
        gesture();
        assert_eq!(map_motion(), [0.; 3]);
        menu_active(false);
        assert_eq!(map_motion(), [0.; 3]);
        gesture();
        tick(7, 251);
        assert_eq!(map_motion(), [0.; 3]);
        gesture();
        assert_eq!(map_motion(), [0.125, 0.0625, 0.125]);

        // Verify both ends of the extended buffer through the real Wine
        // entry. Trace never queues output and USB keeps channels 1/2 quiet.
        let mut left = [0.; 256];
        let mut right = [0.; 256];
        left[0] = 0.5;
        right[0] = -0.25;
        left[255] = 1.;
        right[255] = -1.;
        poll().unwrap();
        assert_eq!(usb_status(), UsbStatus::Trace);
        pad_audio(7, &left, &right);
        assert_eq!(drain().buttons, 0);
        ask(Control::Audio, Some(2));
        poll().unwrap();
        tick(7, 8);
        assert_eq!(audio_connection(), Some(7));
        pad_audio(7, &left, &right);
        let output = drain();
        assert_eq!(output.buttons, 256);
        assert_eq!(output.sticks, [0., 0., 0.25, -0.125]);
        assert_eq!(output.triggers, [0.5, -0.5]);
        tick(7, 8);
        poll().unwrap();
        assert_eq!(usb_status(), UsbStatus::Sending);
        tick(7, 101);
        poll().unwrap();
        assert_eq!(usb_status(), UsbStatus::Open);

        // A stalled callback and an F10 mute must both discard old impacts.
        pad_audio(7, &left, &right);
        tick(7, 46);
        let late = drain();
        assert_eq!(late.buttons, 256);
        assert_eq!(late.sticks, [0.; 4]);
        assert_eq!(late.triggers, [0.; 2]);
        pad_audio(7, &left, &right);
        ask(Control::Gain, Some(0));
        poll().unwrap();
        tick(7, 8);
        pad_audio(7, &left, &right);
        tick(7, 8);
        poll().unwrap();
        assert_eq!(usb_status(), UsbStatus::Muted);
        assert_eq!(drain().buttons, 0);
        ask(Control::Gain, Some(2));
        poll().unwrap();
        tick(7, 8);
        assert_eq!(drain().buttons, 0);

        // Separate copy to the speaker. The same callback must retain
        // both actuator channels and flush the speaker on live mute.
        Observer::Speaker.installed();
        ask(Control::Speaker, Some(1));
        ask(Control::Scanner, Some(1));
        ask(Control::SpeakerLevel, Some(10));
        poll().unwrap();
        tick(7, 8);
        tick(7, 8);
        poll().unwrap();
        assert_eq!(scanner_mode(), 1);
        scanner_audio(7, &left);
        pad_audio(7, &left, &right);
        let out = drain();
        // A half-scale voice sample gets 1.6 / 1.3 makeup, then level 10.
        let expected = 0.5 * (1.6 / 1.3) * 0.6;
        assert!((out.sticks[0] - expected).abs() < 1e-6);
        assert_eq!(out.sticks[0], out.sticks[1]);
        assert_eq!(out.sticks[2..], [0.5 * 0.2f32 as f64, -0.25 * 0.2f32 as f64]);
        scanner_audio(7, &left);
        ask(Control::SpeakerLevel, Some(0));
        poll().unwrap();
        tick(7, 8);
        assert_eq!(scanner_mode(), 0);
        assert!(!test_speaker());
        assert_eq!(drain().sticks, [0.; 4]);
        ask(Control::SpeakerLevel, Some(5));
        poll().unwrap();
        tick(7, 8);
        scanner_audio(6, &left);
        assert_eq!(drain().sticks, [0.; 4]);
        scanner_audio(7, &left);
        tick(7, 46);
        assert_eq!(drain().sticks, [0.; 4]);

        for mode in [2, 3] {
            ask(Control::Scanner, Some(mode));
            poll().unwrap();
            tick(7, 8);
            poll().unwrap();
            assert_eq!(scanner_mode(), mode);
            assert!(test_speaker());
            assert!(!test_speaker()); // no stacking
            drain();
            let cue = drain();
            assert_ne!(cue.sticks[0], 0.);
            assert_eq!(cue.sticks[0], cue.sticks[1]);
            assert_eq!(cue.sticks[2..], [0.; 2]);
        }

        // Scanner off must leave the title mix and manual test available.
        ask(Control::Scanner, Some(0));
        poll().unwrap();
        tick(7, 8);
        poll().unwrap();
        assert!(speaker_enabled());
        assert_eq!(scanner_mode(), 0);
        scanner_audio(7, &left);
        speaker_audio(6, &left);
        assert_eq!(drain().sticks, [0.; 4]);
        speaker_audio(7, &left);
        assert!(drain().sticks[0] > 0.);
        assert!(test_speaker());
        speaker_audio(7, &left);
        ask(Control::Speaker, Some(0));
        poll().unwrap();
        tick(7, 8);
        poll().unwrap();
        assert!(!speaker_enabled());
        assert!(!test_speaker());
        speaker_audio(7, &left);
        assert_eq!(drain().sticks, [0.; 4]);
        ask(Control::Speaker, Some(1));
        ask(Control::Scanner, Some(1));
        poll().unwrap();
        tick(7, 8);
        poll().unwrap();

        for id in 8..72 {
            let old = vehicle_pad().unwrap();
            pad_audio(old.connection, &left, &right);
            scanner_audio(old.connection, &left);
            speaker_audio(old.connection, &left);
            tick(0, 8);
            assert!(poll().is_none());
            assert!(!available());
            assert_eq!(audio_connection(), None);
            tick(id, 8);
            assert_eq!(poll().unwrap().connection, id);
            assert!(available());
            feedback(old.connection, [100; 4]);
            title_effect(&old, 4, 1, data);
            vehicle_notch(&old, stop_level, Some(0));
            pad_audio(old.connection, &left, &right);
            let out = tick(id, 8);
            assert_eq!(out.motors, [0; 4]);
            assert_eq!(out.buttons, 0);
            assert_eq!(out.triggers, [0.; 2]);
            assert_eq!(drain().buttons, 0);
        }
        stop();
        assert!(!available());
        assert!(poll().is_none());
    }

    #[test]
    fn dualsense_settings_follow_the_native_route_and_require_an_acknowledgement() {
        ask(Control::Grip, Some(4));
        // An old bridge accepts polls but ignores op 6.
        let old = |s: &mut Sample| {
            s.connection = 7;
            true
        };
        assert!(poll_with(old).is_some());
        assert!(!available());
        ask(Control::Grip, Some(5));
        ask(Control::Grip, Some(8));
        // Exercise Default against a fixed launch environment, independent of the shell.
        ask(Control::Trigger, Some(Control::Trigger.launch_with(|_| None)));
        // A saved playback choice must stay silent on failed installation.
        ask(Control::Audio, Some(2));
        let mut changes = Vec::new();
        poll_with(|s| {
            assert_eq!(s.connection, 0);
            if s.op == 6 {
                changes.push((s.buttons, s.motors[0]));
                s.op = 0;
            } else {
                assert_eq!(s.op, 0);
                s.connection = 8;
                s.motors[1] = 6;
            }
            true
        });
        assert_eq!(changes, [(0, 8), (4, 10), (8, 0)]);
        assert!(available());
        assert_eq!(usb_status(), UsbStatus::Sending);
        assert!(poll_with(|s| s.op == 0).is_none());
        assert_eq!(usb_status(), UsbStatus::Off);
        assert!(!available());
        assert!(poll_with(old).is_some());
        assert!(available());
        poll_with(|_| false);
        assert!(!available());
    }
}
