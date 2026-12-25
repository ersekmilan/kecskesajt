//! How much of the world the title fills and draws, turned down to lighten a
//! dense scene: its crowd and traffic densities
//! (`winmac_game::hooks::Population`) and its world detail distance scale
//! (`winmac_game::hooks::ScaleStore`).
//!
//! **Densities** (`WINMAC_CROWD_DENSITY`, `WINMAC_TRAFFIC_DENSITY`, 0 to
//! 1.5). The title's density getters each return a `f32` multiplier in
//! `xmm0`; a detour multiplies the answer (`apps/winmac` `hooks.rs`). A
//! group is detoured only in a run started with its switch set, and whole
//! or not at all: with neither set no title code is touched.
//!
//! **Draw distance** (`WINMAC_DRAW_SCALE`, 0.2 to 1.5). The title keeps one
//! scale for the distance its world's detail is drawn to, and stores its
//! own value over it as it starts and again later in a run. The value
//! found there is taken as the title's own, and the title's own times the
//! switch is put in its place whenever the title stored again
//! ([`DetailHold`], looked at sixty times a second by [`hold_detail`]). No
//! title code is changed for it.
//!
//! Each switch is a part of 1 (`0.5`) or a percentage (`50%`); unset, empty
//! or out of range leaves the title's own.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const MAX_DENSITY_SCALE: f32 = 1.5;
const DRAW_SCALE_RANGE: (f32, f32) = (0.2, 1.5);

struct HookTargets {
    crowd_active: &'static AtomicU32,
    crowd: &'static AtomicU32,
    traffic: &'static AtomicU32,
}

struct PopulationState {
    crowd_scale_bits: AtomicU32,
    crowd_active_scale_bits: AtomicU32,
    traffic_scale_bits: AtomicU32,
    crowd_hooked: AtomicBool,
    traffic_hooked: AtomicBool,
    /// The switch had a value when the title started.
    crowd_asked: AtomicBool,
    traffic_asked: AtomicBool,
    targets: OnceLock<HookTargets>,
}

static STATE: PopulationState = PopulationState::new();

fn clamp_scale(scale: Option<f32>) -> f32 {
    match scale {
        Some(v) if v.is_finite() => v.clamp(0.0, MAX_DENSITY_SCALE),
        _ => 1.0,
    }
}

/// A switch's text as a scale within `min..=max`: a part of 1 or a percentage.
fn parse_scale(text: &str, min: f32, max: f32) -> Option<f32> {
    let t = text.trim();
    let v = match t.strip_suffix('%') {
        Some(pct) => pct.trim().parse::<f32>().ok()? / 100.0,
        None => t.parse::<f32>().ok()?,
    };
    (v.is_finite() && (min..=max).contains(&v)).then_some(v)
}

fn switch(name: &str, min: f32, max: f32) -> Option<f32> {
    let text = std::env::var(name).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let v = parse_scale(&text, min, max);
    if v.is_none() {
        tracing::warn!("{name}={text} is not a scale from {min} to {max} (a part of 1 or a percentage): the title's own is left");
    }
    v
}

impl PopulationState {
    const fn new() -> Self {
        Self {
            crowd_scale_bits: AtomicU32::new(1.0_f32.to_bits()),
            crowd_active_scale_bits: AtomicU32::new(1.0_f32.to_bits()),
            traffic_scale_bits: AtomicU32::new(1.0_f32.to_bits()),
            crowd_hooked: AtomicBool::new(false),
            traffic_hooked: AtomicBool::new(false),
            crowd_asked: AtomicBool::new(false),
            traffic_asked: AtomicBool::new(false),
            targets: OnceLock::new(),
        }
    }

    fn set_hook_targets(&self, crowd_active: &'static AtomicU32, crowd: &'static AtomicU32, traffic: &'static AtomicU32) {
        let _ = self.targets.set(HookTargets { crowd_active, crowd, traffic });
        self.sync_targets();
    }

    fn mark_hooked(&self, crowd: bool, traffic: bool) {
        self.crowd_hooked.store(crowd, Ordering::Release);
        self.traffic_hooked.store(traffic, Ordering::Release);
        self.sync_targets();
    }

    fn sync_targets(&self) {
        if let Some(t) = self.targets.get() {
            let crowd = self.crowd_hooked.load(Ordering::Acquire);
            let traffic = self.traffic_hooked.load(Ordering::Acquire);
            let or_one = |on: bool, v: f32| if on { v } else { 1.0 };
            t.crowd_active.store(or_one(crowd, self.crowd_active()).to_bits(), Ordering::Release);
            t.crowd.store(or_one(crowd, self.crowd()).to_bits(), Ordering::Release);
            t.traffic.store(or_one(traffic, self.traffic()).to_bits(), Ordering::Release);
        }
    }

    fn set_crowd(&self, scale: Option<f32>) {
        if scale.is_some() {
            self.crowd_asked.store(true, Ordering::Release);
        }
        let s = clamp_scale(scale);
        // The active share is never scaled above 1, so the title's pool is not overrun.
        self.crowd_active_scale_bits.store(s.min(1.0).to_bits(), Ordering::Release);
        self.crowd_scale_bits.store(s.to_bits(), Ordering::Release);
        self.sync_targets();
    }

    fn set_traffic(&self, scale: Option<f32>) {
        if scale.is_some() {
            self.traffic_asked.store(true, Ordering::Release);
        }
        self.traffic_scale_bits.store(clamp_scale(scale).to_bits(), Ordering::Release);
        self.sync_targets();
    }

    fn crowd(&self) -> f32 {
        f32::from_bits(self.crowd_scale_bits.load(Ordering::Acquire))
    }

    fn crowd_active(&self) -> f32 {
        f32::from_bits(self.crowd_active_scale_bits.load(Ordering::Acquire))
    }

    fn traffic(&self) -> f32 {
        f32::from_bits(self.traffic_scale_bits.load(Ordering::Acquire))
    }
}

/// Reads `WINMAC_CROWD_DENSITY` and `WINMAC_TRAFFIC_DENSITY`. Call before the hooks are placed.
pub fn read_switches() {
    STATE.set_crowd(switch("WINMAC_CROWD_DENSITY", 0.0, MAX_DENSITY_SCALE));
    STATE.set_traffic(switch("WINMAC_TRAFFIC_DENSITY", 0.0, MAX_DENSITY_SCALE));
}

/// The scales the detours multiply by: statics of the program's own, so each detour loads
/// its scale with one RIP-relative `vmulss`.
pub fn set_hook_targets(crowd_active: &'static AtomicU32, crowd: &'static AtomicU32, traffic: &'static AtomicU32) {
    STATE.set_hook_targets(crowd_active, crowd, traffic);
}

/// Whether the crowd's three getters and the traffic's two were all detoured. A group that
/// was not stays at 1.
pub fn mark_hooked(crowd: bool, traffic: bool) {
    STATE.mark_hooked(crowd, traffic);
}

/// The crowd density asked for.
pub fn crowd() -> f32 {
    STATE.crowd()
}

/// The scale of the crowd's active share (the density, never above 1).
pub fn crowd_active() -> f32 {
    STATE.crowd_active()
}

/// The traffic density asked for.
pub fn traffic() -> f32 {
    STATE.traffic()
}

/// Whether `WINMAC_CROWD_DENSITY` had a value when [`read_switches`] ran.
pub fn crowd_asked() -> bool {
    STATE.crowd_asked.load(Ordering::Acquire)
}

/// The same for `WINMAC_TRAFFIC_DENSITY`.
pub fn traffic_asked() -> bool {
    STATE.traffic_asked.load(Ordering::Acquire)
}

/// What `WINMAC_DRAW_SCALE` asks for; `None` unset or out of range.
pub fn draw_scale() -> Option<f32> {
    switch("WINMAC_DRAW_SCALE", DRAW_SCALE_RANGE.0, DRAW_SCALE_RANGE.1)
}

/// The scale the settings menu asks for (its bits; 0: what `WINMAC_DRAW_SCALE` says).
static DETAIL_ASKED: AtomicU32 = AtomicU32::new(0);

/// Asks for a world detail distance of `scale` times the title's own, at once where the hold runs
/// ([`hold_detail`]); `None` goes back to `WINMAC_DRAW_SCALE`.
pub fn ask_detail(scale: Option<f32>) {
    let scale = scale.filter(|s| (DRAW_SCALE_RANGE.0..=DRAW_SCALE_RANGE.1).contains(s));
    DETAIL_ASKED.store(scale.map_or(0, f32::to_bits), Ordering::Release);
}

/// The scale held now, given what `WINMAC_DRAW_SCALE` says.
fn detail_scale(launched: f32) -> f32 {
    match DETAIL_ASKED.load(Ordering::Acquire) {
        0 => launched,
        bits => f32::from_bits(bits),
    }
}

/// The hold of the title's world detail distance scale at the title's own value times a scale
/// that may change.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DetailHold {
    /// The title's own value, once it stored one.
    own: Option<f32>,
    /// What the hold wrote last, if it wrote.
    wrote: Option<f32>,
}

impl DetailHold {
    /// One look: `found` is the global's value, the answer what to write over it, if anything.
    /// A value that is not what the hold wrote is the title's: a usable one (finite, above 0)
    /// becomes the title's own; any other (the 0 a later start-up step stores) is replaced
    /// from the last own value, and left while there is none. At a scale of 1 nothing of the
    /// title's is written over, only an earlier value of the hold's.
    pub fn look(&mut self, found: f32, scale: f32) -> Option<f32> {
        let ours = self.wrote.is_some_and(|w| w.to_bits() == found.to_bits());
        if !ours && found.is_finite() && found > 0.0 {
            self.own = Some(found);
        }
        if scale == 1.0 && !ours {
            return None;
        }
        let want = self.own? * scale;
        self.wrote = Some(want);
        (want.to_bits() != found.to_bits()).then_some(want)
    }
}

/// Holds the `f32` at `at` (the title's world detail distance scale, in the mapped image) at
/// the title's own value times `launched`, or what the settings menu asks for in its place
/// ([`ask_detail`]), for the rest of the run, from a thread that looks sixty times a second.
///
/// # Safety
/// `at` is a readable and writable, aligned `f32` of the title's that lives as long as the
/// process.
pub unsafe fn hold_detail(at: usize, launched: f32) {
    let spawned = std::thread::Builder::new().name("winmac-detail".into()).spawn(move || {
        let mut hold = DetailHold::default();
        let mut said = 0u32;
        loop {
            // SAFETY: the caller's global; read and written as the 32 bits the title stores.
            let found = f32::from_bits(unsafe { (at as *const u32).read_volatile() });
            if let Some(want) = hold.look(found, detail_scale(launched)) {
                // SAFETY: as above.
                unsafe { (at as *mut u32).write_volatile(want.to_bits()) };
                if said < 16 {
                    said += 1;
                    tracing::info!("draw distance: the world detail scale set to {want} (the title had stored {found})");
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("draw distance: the hold's thread did not start ({e}): WINMAC_DRAW_SCALE and the menu's distance do nothing");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crowd_and_traffic_scales_clamp_safely() {
        let s = PopulationState::new();
        s.set_crowd(None);
        assert_eq!((s.crowd(), s.crowd_active()), (1.0, 1.0));
        s.set_crowd(Some(-0.5));
        assert_eq!((s.crowd(), s.crowd_active()), (0.0, 0.0));
        s.set_crowd(Some(2.5));
        assert_eq!((s.crowd(), s.crowd_active()), (1.5, 1.0));
        s.set_crowd(Some(f32::NAN));
        assert_eq!(s.crowd(), 1.0);
        s.set_traffic(Some(-1.0));
        assert_eq!(s.traffic(), 0.0);
        s.set_traffic(Some(3.0));
        assert_eq!(s.traffic(), 1.5);
        s.set_traffic(Some(f32::INFINITY));
        assert_eq!(s.traffic(), 1.0);
    }

    #[test]
    fn a_group_not_detoured_whole_stays_at_one() {
        static CROWD_ACTIVE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
        static CROWD: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
        static TRAFFIC: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
        let state = PopulationState::new();
        let bits = |a: &AtomicU32| f32::from_bits(a.load(Ordering::Acquire));
        state.set_crowd(Some(0.4));
        state.set_traffic(Some(0.6));
        state.set_hook_targets(&CROWD_ACTIVE, &CROWD, &TRAFFIC);
        assert_eq!((bits(&CROWD_ACTIVE), bits(&CROWD), bits(&TRAFFIC)), (1.0, 1.0, 1.0));
        state.mark_hooked(false, true);
        assert_eq!((bits(&CROWD_ACTIVE), bits(&CROWD), bits(&TRAFFIC)), (1.0, 1.0, 0.6));
        state.mark_hooked(true, true);
        assert_eq!((bits(&CROWD_ACTIVE), bits(&CROWD), bits(&TRAFFIC)), (0.4, 0.4, 0.6));
    }

    #[test]
    fn only_a_set_switch_asks_for_its_hooks() {
        let state = PopulationState::new();
        let asked = |s: &PopulationState| (s.crowd_asked.load(Ordering::Acquire), s.traffic_asked.load(Ordering::Acquire));
        state.set_crowd(None);
        state.set_traffic(None);
        assert_eq!(asked(&state), (false, false));
        state.set_traffic(Some(0.5));
        assert_eq!(asked(&state), (false, true));
    }

    #[test]
    fn a_scale_is_a_part_or_a_percentage() {
        assert_eq!(parse_scale("0.5", 0.0, 1.5), Some(0.5));
        assert_eq!(parse_scale(" 70% ", 0.2, 1.5), Some(0.7));
        assert_eq!(parse_scale("0.1", 0.2, 1.5), None);
        assert_eq!(parse_scale("2", 0.0, 1.5), None);
        assert_eq!(parse_scale("half", 0.0, 1.5), None);
    }

    #[test]
    fn the_hold_follows_the_titles_own_value() {
        let mut h = DetailHold::default();
        // Nothing of the title's yet: a 0 is left.
        assert_eq!(h.look(0.0, 0.5), None);
        // The title stores 1: held at half of it, and not written again.
        assert_eq!(h.look(1.0, 0.5), Some(0.5));
        assert_eq!(h.look(0.5, 0.5), None);
        // The title stores 1 again, then a 0: both replaced.
        assert_eq!(h.look(1.0, 0.5), Some(0.5));
        assert_eq!(h.look(0.0, 0.5), Some(0.5));
        // Another value of the title's own is followed.
        assert_eq!(h.look(2.0, 0.5), Some(1.0));
        assert_eq!(h.look(1.0, 0.5), None);
    }

    #[test]
    fn the_hold_follows_a_scale_changed_in_the_menu() {
        let mut h = DetailHold::default();
        // At 1 the title's values are left alone, a 0 too.
        assert_eq!((h.look(1.0, 1.0), h.look(0.0, 1.0)), (None, None));
        assert_eq!(h.look(1.0, 0.7), Some(0.7));
        assert_eq!(h.look(0.7, 0.7), None);
        // Another scale is of the title's own value, not of what the hold wrote.
        assert_eq!(h.look(0.7, 1.5), Some(1.5));
        assert_eq!(h.look(1.5, 1.0), Some(1.0));
        assert_eq!(h.look(1.0, 1.0), None);
    }
}
