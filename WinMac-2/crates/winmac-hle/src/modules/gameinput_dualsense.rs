//! One native DualSense takes over all host slots while present. Wine's SDL
//! pad can occupy any slot, so merging XInput here can count the pad twice.
use super::PadState;
use winmac_gpu::dualsense::Sample;

#[cfg(windows)]
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("WINMAC_DUALSENSE").as_deref() == Ok("1")
            && std::env::var("WINMAC_HOST_PADS").as_deref() != Ok("0")
    })
}

#[cfg(windows)]
pub(super) fn feedback_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WINMAC_DUALSENSE_FEEDBACK").as_deref() != Ok("0"))
}

// Allow for a physical stop just
// short of full travel. Keep every value below the threshold analog.
fn trigger(value: f64) -> f32 {
    match value {
        x if !x.is_finite() => 0.0,
        x if x >= 0.95 => 1.0,
        x => x.max(0.0) as f32,
    }
}

fn stick(value: f64) -> f32 {
    if value.is_finite() {
        value.clamp(-1.0, 1.0) as f32
    } else {
        0.0
    }
}

#[derive(Default)]
pub(super) struct NativePad {
    pub(super) connection: u64,
}

pub(super) enum Route {
    Wine,
    Empty,
    Native(PadState, u32),
}

impl NativePad {
    // Hub::poll visits all slots in order. Sample exactly once for the whole poll.
    pub(super) fn pad(&mut self, slot: usize, read: impl FnOnce() -> Option<Sample>) -> Route {
        if slot == 0 {
            let Some(s) = read().filter(|s| s.connection != 0) else {
                *self = Self::default();
                return Route::Wine;
            };
            let [left_x, left_y, right_x, right_y] = s.sticks.map(stick);
            let [left_trigger, right_trigger] = s.triggers.map(trigger);
            let state = PadState {
                buttons: s.buttons as u32 & 0x3fff,
                left_trigger,
                right_trigger,
                left_x,
                left_y,
                right_x,
                right_y,
            };
            self.connection = s.connection;
            Route::Native(state, s.packet as u32)
        } else if self.connection != 0 {
            Route::Empty
        } else {
            Route::Wine
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::{A, MENU, RIGHT_STICK, VIEW};

    #[test]
    fn one_native_sample_owns_the_poll_until_disconnect() {
        let mut pad = NativePad::default();
        let mut sample = Sample::default();
        sample.connection = 41;
        sample.packet = 22;
        sample.buttons = 0x8000_2007;
        sample.sticks = [-1.5, 0.7, f64::NAN, 1.0];
        sample.triggers = [0.57, 0.95];
        let Route::Native(s, packet) = pad.pad(0, || Some(sample)) else {
            panic!()
        };
        assert_eq!(packet, 22);
        assert_eq!(s.buttons, A | VIEW | MENU | RIGHT_STICK);
        assert_eq!(
            [s.left_x, s.left_y, s.right_x, s.right_y],
            [-1.0, 0.7, 0.0, 1.0]
        );
        assert_eq!([s.left_trigger, s.right_trigger], [0.57, 1.0]);
        for slot in 1..4 {
            assert!(matches!(pad.pad(slot, || panic!()), Route::Empty));
        }
        assert!(matches!(pad.pad(0, || None), Route::Wine));
        assert!(matches!(pad.pad(1, || panic!()), Route::Wine));
        assert_eq!(pad.connection, 0);
        sample.connection += 1;
        assert!(matches!(pad.pad(0, || Some(sample)), Route::Native(..)));
        assert_eq!(pad.connection, 42);
    }

    #[test]
    fn dualsense_route_survives_alternating_native_and_wine_polls() {
        let mut pad = NativePad::default();
        for cycle in 1..=1024 {
            for id in [cycle * 2, cycle * 2 + 1, 0] {
                let mut sample = Sample::default();
                sample.connection = id;
                sample.triggers = [0., if id % 2 == 0 { 0.7 } else { 0. }];
                sample.buttons = if id % 2 == 0 { 4 } else { 0 };
                let mut calls = 0;
                for slot in 0..4 {
                    let route = pad.pad(slot, || {
                        calls += 1;
                        (id != 0).then_some(sample)
                    });
                    match route {
                        Route::Native(state, _) => {
                            assert_eq!(slot, 0);
                            assert_ne!(id, 0);
                            assert_eq!(state.right_trigger, sample.triggers[1] as f32);
                            assert_eq!(state.buttons, sample.buttons as u32);
                        }
                        Route::Empty => assert!(slot > 0 && id != 0),
                        Route::Wine => assert_eq!(id, 0),
                    }
                    assert_eq!(pad.connection, id);
                }
                assert_eq!(calls, 1);
            }
        }
    }

    // Run in a separate release test process, once per launch switch.
    // No Wine or GameController calls. Stop at the XInput handoff.
    #[cfg(windows)]
    #[test]
    #[ignore = "measurement: run alone with WINMAC_DUALSENSE=0 and 1"]
    fn dualsense_route_cost() {
        use std::hint::black_box;
        let mut pad = NativePad::default();
        let mut active = Sample::default();
        active.connection = 1;
        active.triggers = [0.1, 0.7];
        for sample in [None, Some(active)] {
            for _ in 0..5 {
                let start = std::time::Instant::now();
                for i in 0..1_000_000 {
                    if enabled() {
                        black_box(pad.pad(i % 4, || black_box(sample)));
                    }
                }
                eprintln!(
                    "route enabled={} present={} ns/slot={:.3}",
                    enabled(), sample.is_some(), start.elapsed().as_secs_f64() * 1000.
                );
            }
        }
    }

    #[test]
    fn trigger_travel_is_analog_until_the_last_five_percent() {
        assert_eq!(
            [-1.0, f64::NAN, 0.0, 0.94, 0.95, 1.0].map(trigger),
            [0., 0., 0., 0.94, 1., 1.]
        );
    }
}
