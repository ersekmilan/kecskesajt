//! Optional two-tier control for the supported build's 1080p balanced path.
//! Measured on M5 Pro only. A resize rebuilds targets, so ignore brief spikes.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Observe,
    Adaptive,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("WINMAC_FRAME_BUDGET").as_deref() {
        Ok("observe") => Mode::Observe,
        Ok("adaptive") => Mode::Adaptive,
        _ => Mode::Off,
    })
}

pub fn adaptive() -> bool {
    mode() == Mode::Adaptive
}
pub(crate) fn enabled() -> bool {
    mode() != Mode::Off
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Tier {
    #[default]
    Balanced,
    Half,
}

impl Tier {
    fn percent(self) -> i32 {
        match self {
            Self::Balanced => 58,
            Self::Half => 50,
        }
    }
}

#[derive(Default)]
struct Control {
    allocated: Option<Tier>,
    target: Tier,
    sent: bool,
    streak: u8,
}

impl Control {
    // Only the title's target allocator can commit a change. Ordinary size
    // queries feed shader constants and must agree with the live textures.
    fn size(&mut self, allocating: bool) -> (i32, bool) {
        if allocating {
            self.allocated = Some(self.target);
            self.sent = false;
            self.streak = 0;
        }
        let active = self.allocated.unwrap_or_default();
        let request = active != self.target && !self.sent;
        self.sent |= request;
        (active.percent(), request)
    }

    // Each report covers five seconds. Require actual temporal dispatches at
    // the allocated size. Loading screens and mixed windows break a streak.
    fn update(&mut self, frames: u32, balanced: u32, half: u32, gpu_ms: f64, fps: f64) {
        let (matched, other, pressure, needed, next) = match self.target {
            Tier::Balanced => (
                balanced,
                half,
                gpu_ms > 1000.0 / 30.0 && fps < 29.9,
                2,
                Tier::Half,
            ),
            Tier::Half => (
                half,
                balanced,
                gpu_ms > 0. && gpu_ms < 23. && fps >= 29.9,
                6,
                Tier::Balanced,
            ),
        };
        if self.allocated != Some(self.target)
            || !pressure
            || frames < 30
            || other != 0
            || matched.abs_diff(frames) > 3
        {
            self.streak = 0;
            return;
        }
        self.streak += 1;
        if self.streak == needed {
            self.target = next;
            self.streak = 0;
            tracing::info!(
                percent = next.percent(),
                gpu_ms,
                fps,
                "requesting render target resize"
            );
        }
    }
}

static CONTROL: Mutex<Control> = Mutex::new(Control {
    allocated: None,
    target: Tier::Balanced,
    sent: false,
    streak: 0,
});

/// Diagnostic: `WINMAC_FRAME_BUDGET_TOGGLE=<n>` flips the tier every `n`
/// temporal dispatches, for timing a size change in a fixed scene.
fn toggle() -> u32 {
    static EVERY: OnceLock<u32> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("WINMAC_FRAME_BUDGET_TOGGLE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// When the last resize was requested, and when the allocator took it.
static RESIZE: Mutex<Option<(std::time::Instant, Option<std::time::Instant>)>> = Mutex::new(None);

/// Called from the title's size hook on the verified balanced path.
pub fn balanced_size(allocating: bool, request: impl FnOnce()) -> i32 {
    let (percent, ask) = CONTROL.lock().unwrap().size(allocating);
    if ask {
        *RESIZE.lock().unwrap() = Some((std::time::Instant::now(), None));
        request();
    }
    if allocating {
        if let Some(r) = RESIZE.lock().unwrap().as_mut() {
            r.1 = Some(std::time::Instant::now());
        }
        tracing::info!(percent, "allocating render targets");
    }
    percent
}

static BALANCED: AtomicU32 = AtomicU32::new(0);
static HALF: AtomicU32 = AtomicU32::new(0);
static SEEN: AtomicU32 = AtomicU32::new(0);

pub(crate) fn temporal(input: [u32; 2], output: [u32; 2]) {
    if !enabled() || output != [1920, 1080] {
        return;
    }
    let counter = match input {
        [1120, 624] => &BALANCED,
        [960, 544] => &HALF,
        _ => return,
    };
    counter.fetch_add(1, Ordering::Relaxed);
    let every = toggle();
    if every != 0 && adaptive() {
        let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        if n % every == 0 {
            let mut c = CONTROL.lock().unwrap();
            if c.allocated == Some(c.target) {
                c.target = if c.target == Tier::Balanced { Tier::Half } else { Tier::Balanced };
                c.streak = 0;
                tracing::info!(percent = c.target.percent(), n, "forced render target resize");
            }
        }
    }
    let mut resize = RESIZE.lock().unwrap();
    if let Some((asked, Some(allocated))) = *resize {
        *resize = None;
        tracing::info!(
            since_request_ms = asked.elapsed().as_millis() as u64,
            since_allocation_ms = allocated.elapsed().as_millis() as u64,
            ?input,
            "first temporal dispatch after a resize"
        );
    }
}

#[derive(Default)]
pub(crate) struct Budget {
    pub(crate) intervals: Vec<u64>,
}
impl Budget {
    pub(crate) fn report(&mut self, frames: u32, gpu_ms: f64, fps: f64) {
        let balanced = BALANCED.swap(0, Ordering::Relaxed);
        let half = HALF.swap(0, Ordering::Relaxed);
        if adaptive() {
            CONTROL
                .lock()
                .unwrap()
                .update(frames, balanced, half, gpu_ms, fps);
        }
        self.intervals.sort_unstable();
        let percentile = |p: usize| {
            let rank = (self.intervals.len() * p).div_ceil(100);
            self.intervals
                .get(rank.saturating_sub(1))
                .copied()
                .unwrap_or(0)
                / 1000
        };
        tracing::info!(
            p50_us = percentile(50),
            p95_us = percentile(95),
            p99_us = percentile(99),
            over_40ms = self.intervals.iter().filter(|&&t| t > 40_000_000).count(),
            balanced,
            half,
            "metal frame budget"
        );
        self.intervals.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_startup_cpu_limits_and_mixed_sizes() {
        let mut c = Control::default();
        for _ in 0..4 {
            c.update(120, 120, 0, 40., 24.);
        }
        assert_eq!(c.size(true), (58, false));
        for _ in 0..4 {
            c.update(120, 120, 0, 30., 24.);
        }
        for _ in 0..4 {
            c.update(120, 119, 1, 40., 24.);
        }
        for _ in 0..4 {
            c.update(150, 150, 0, 34., 30.);
        }
        assert_eq!(c.size(false), (58, false));
    }

    #[test]
    fn waits_for_matching_passes_and_allocator() {
        let mut c = Control::default();
        c.size(true);
        for _ in 0..3 {
            c.update(125, 125, 0, 39., 25.);
            c.update(125, 0, 0, 39., 25.);
            c.update(125, 125, 0, 28., 25.);
            assert_eq!(c.size(false), (58, false));
        }
        c.update(125, 125, 0, 39., 25.);
        c.update(125, 125, 0, 39., 25.);
        assert_eq!(c.size(false), (58, true));
        assert_eq!(c.size(false), (58, false));
        assert_eq!(c.size(true), (50, false));
        for _ in 0..6 {
            c.update(150, 150, 0, 20., 30.);
        }
        for _ in 0..5 {
            c.update(150, 0, 150, 20., 30.);
        }
        assert_eq!(c.size(false), (50, false));
        c.update(150, 0, 150, 20., 30.);
        assert_eq!(c.size(false), (50, true));
        assert_eq!(c.size(true), (58, false));
    }
}
