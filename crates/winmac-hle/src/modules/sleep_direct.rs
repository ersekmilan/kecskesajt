//! macOS port (`WINMAC_SLEEP_DIRECT`; off in the code, the Mac launcher sets `1`): the title's `Sleep`
//! without Wine's yield.
//!
//! Wine's `NtDelayExecution` calls `sched_yield` before every sleep, and for
//! `Sleep(0)` does nothing else. On macOS a yield with every core busy
//! depresses the thread's priority for up to a scheduler quantum (10 ms),
//! real-time threads included. The title's mixer paces its 5.33 ms blocks
//! with `Sleep(2)` and its output thread calls `Sleep(0)` between the 10 ms
//! periods it writes: under CPU load those calls were measured
//! (`WINMAC_FRAME_WAITS=1`) at exactly 10.0 ms again and again, the mixer
//! fell from 187.5 to 155-176 blocks a second and the sound stuttered.
//!
//! With the switch a timed sleep is a wait with a time limit on an event
//! nobody sets (no yield on the way), and `Sleep(0)` on an audio thread
//! returns at once. `audio`: the title's audio threads only. `1`: timed
//! sleeps of every thread; `Sleep(0)` still only on audio threads, since
//! other threads spin on it and would hold a core.
#![allow(non_snake_case)]

use std::cell::Cell;
use std::sync::OnceLock;

use crate::{HleModule, hle_export};

/// The switch.
pub(crate) const SWITCH: &str = "WINMAC_SLEEP_DIRECT";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    Audio,
    All,
}

pub(crate) fn parse(value: Option<&str>) -> Mode {
    match value {
        Some("audio") => Mode::Audio,
        Some("1") | Some("all") => Mode::All,
        _ => Mode::Off,
    }
}

pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var(SWITCH).ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(?mode, "{SWITCH}: the title's Sleep waits without Wine's yield");
        }
        mode
    })
}

pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

thread_local! {
    static AUDIO: Cell<bool> = const { Cell::new(false) };
}

/// The calling thread mixes, decodes or writes the title's sound.
pub(crate) fn mark_audio_thread() {
    AUDIO.with(|a| a.set(true));
}

/// What a `Sleep(ms)` on this thread does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    Host,
    Return,
    Wait,
}

pub(crate) fn action(mode: Mode, audio: bool, ms: u32) -> Action {
    match (mode, audio, ms) {
        (Mode::Off, ..) | (Mode::Audio, false, _) | (Mode::All, false, 0) => Action::Host,
        // INFINITE: a thread parking itself for good.
        (_, _, u32::MAX) => Action::Host,
        (_, true, 0) => Action::Return,
        _ => Action::Wait,
    }
}

/// `Sleep(ms)` for the title: the host's, or the one without the yield.
#[cfg(windows)]
pub(crate) fn sleep(ms: u32) {
    use windows_sys::Win32::System::Threading::{CreateEventW, Sleep, WaitForSingleObject};
    match action(mode(), AUDIO.with(Cell::get), ms) {
        // SAFETY: the title's call, passed on.
        Action::Host => unsafe { Sleep(ms) },
        Action::Return => std::hint::spin_loop(),
        Action::Wait => {
            static NEVER: OnceLock<usize> = OnceLock::new();
            // SAFETY: an unnamed manual-reset event that nothing sets, kept for the life of the process.
            let event = *NEVER.get_or_init(|| unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize);
            if event == 0 {
                // SAFETY: as above.
                unsafe { Sleep(ms) }
            } else {
                // SAFETY: a wait on our own live handle; it ends at the time limit.
                unsafe { WaitForSingleObject(event as _, ms) };
            }
        }
    }
}

#[cfg(windows)]
extern "system" fn Sleep(ms: u32) {
    sleep(ms);
}

#[cfg(windows)]
pub(crate) fn module() -> HleModule {
    HleModule {
        name: "sleep_direct",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: vec![hle_export!(Sleep)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_values() {
        assert_eq!(parse(None), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("audio")), Mode::Audio);
        assert_eq!(parse(Some("1")), Mode::All);
    }

    #[test]
    fn only_asked_for_sleeps_change() {
        for ms in [0, 1, 2, 10, u32::MAX] {
            assert_eq!(action(Mode::Off, true, ms), Action::Host);
            assert_eq!(action(Mode::Audio, false, ms), Action::Host);
        }
        assert_eq!(action(Mode::Audio, true, 0), Action::Return);
        assert_eq!(action(Mode::Audio, true, 2), Action::Wait);
        assert_eq!(action(Mode::All, false, 2), Action::Wait);
        // Other threads spin on Sleep(0): it stays the host's yield.
        assert_eq!(action(Mode::All, false, 0), Action::Host);
        assert_eq!(action(Mode::All, true, 0), Action::Return);
        assert_eq!(action(Mode::All, true, u32::MAX), Action::Host);
        assert_eq!(action(Mode::All, false, u32::MAX), Action::Host);
    }
}
