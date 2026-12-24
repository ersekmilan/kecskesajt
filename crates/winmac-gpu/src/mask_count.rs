//! mac: `WINMAC_MASK_COUNT=1` (off by default), log only.
//!
//! Newer lists' method 0x470 `(u64)` is the title's per-draw sample mask:
//! 16 bits for each pixel of a 2x2 quad (pixel i = bits 16i..16i+15), full =
//! all ones; the title uses 25/50/75 % masks in complementary pairs for its
//! dithered level-of-detail crossfades (`notes/borrow-sweep.md`, "Method
//! 0x470 mask count"). The host ignores it today. With the switch on, each
//! list's current mask is tracked (full again at its creation and each
//! reset; the title's state flush sets it, and nothing says it carries over
//! from one list to the next), and each draw recorded is counted under it.
//! At each backend's frame line (every 5 s) one line says, per frame: the
//! 0x470 calls and their values, the draws under each value, the draws under
//! non-full masks and the pipelines (pixel and vertex or mesh shader hashes)
//! with the most of those. Draws a list records before its first 0x470 are
//! counted as full and also on their own, in case the title's mask does carry
//! over. Nothing else changes; off, each hook is one cached load.
//!
//! Draws are what the title records: direct, indexed and mesh draws, and an
//! indirect execution of a draw or mesh signature as one.

// Graphics draw hooks are compiled into the Windows runtime.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::object::This;

const NAME: &str = "WINMAC_MASK_COUNT";

/// The mask that keeps every sample.
pub(crate) const FULL: u64 = u64::MAX;

/// Pipelines named in a line.
const TOP: usize = 10;

/// Whether the switch is on, read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on(NAME);
        if on {
            tracing::info!(
                "{NAME}=1: list method 0x470 (the sample mask) and the draws under each mask are counted \
                 and logged at each frame line; nothing else changes"
            );
        }
        on
    })
}

type ShaderHashes = (u64, u64);

/// A list as the counter sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Track {
    /// The last 0x470 value since the list's start; `None` before its first.
    mask: Option<u64>,
    /// The bound pipeline's shader hashes, copied while the PSO is live.
    shaders: ShaderHashes,
}

/// The counts since the last line.
#[derive(Default, Debug)]
struct Window {
    /// Per mask value: the 0x470 calls with it and the draws recorded under
    /// it (a list's draws before its first 0x470 under [`FULL`]).
    masks: HashMap<u64, [u64; 2]>,
    /// All draws recorded.
    draws: u64,
    /// Draws before their list's first 0x470.
    unset: u64,
    /// Draws under a non-full mask.
    masked: u64,
    /// Per (pixel, vertex or mesh) shader hash, 0 for none: draws under a
    /// non-full mask.
    pipelines: HashMap<(u64, u64), u64>,
}

impl Window {
    fn call(&mut self, mask: u64) {
        self.masks.entry(mask).or_default()[0] += 1;
    }

    /// A draw under `mask`; only non-full draws are grouped by shader hashes.
    fn draw(&mut self, mask: Option<u64>, shaders: ShaderHashes) {
        self.draws += 1;
        if mask.is_none() {
            self.unset += 1;
        }
        let mask = mask.unwrap_or(FULL);
        self.masks.entry(mask).or_default()[1] += 1;
        if mask != FULL {
            self.masked += 1;
            *self.pipelines.entry(shaders).or_default() += 1;
        }
    }

    /// The line's text, with every count per frame over `frames` frames.
    fn line(&self, frames: f64) -> String {
        let frames = frames.max(1.0);
        let per = |n: u64| n as f64 / frames;
        let calls: u64 = self.masks.values().map(|[c, _]| c).sum();
        let called = self.masks.values().filter(|[c, _]| *c > 0).count();
        // Most calls first, then most draws, then by value: a stable order.
        let mut masks: Vec<(&u64, &[u64; 2])> = self.masks.iter().collect();
        masks.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let masks = masks
            .iter()
            .map(|(m, [c, d])| format!("{m:#018x} {:.1} calls {:.1} draws", per(*c), per(*d)))
            .collect::<Vec<_>>()
            .join("; ");
        let mut pipelines: Vec<(&(u64, u64), &u64)> = self.pipelines.iter().collect();
        pipelines.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let hash = |h: u64| {
            if h == 0 {
                "-".to_owned()
            } else {
                format!("{h:016x}")
            }
        };
        let top = pipelines
            .iter()
            .take(TOP)
            .map(|((ps, vs), n)| format!("{}/{} {:.1}", hash(*ps), hash(*vs), per(**n)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{NAME}: 0x470 {:.1} calls/frame, {called} values ({masks}); {:.1} of {:.1} draws/frame \
             under non-full masks, {:.1} before their list's first 0x470; {} pipelines, top PS/VS by \
             draws/frame under non-full masks: {top}",
            per(calls),
            per(self.masked),
            per(self.draws),
            per(self.unset),
            self.pipelines.len(),
        )
    }
}

#[derive(Default)]
struct Counter {
    lists: HashMap<usize, Track>,
    window: Window,
}

fn with(f: impl FnOnce(&mut Counter)) {
    static COUNTER: Mutex<Option<Counter>> = Mutex::new(None);
    let mut counter = COUNTER.lock().unwrap_or_else(|e| e.into_inner());
    f(counter.get_or_insert_with(Counter::default));
}

impl Counter {
    fn reset(&mut self, list: usize, shaders: ShaderHashes) {
        self.lists.insert(
            list,
            Track {
                mask: None,
                shaders,
            },
        );
    }

    fn pipeline(&mut self, list: usize, shaders: ShaderHashes) {
        self.lists.entry(list).or_default().shaders = shaders;
    }

    fn mask(&mut self, list: usize, mask: u64) {
        self.lists.entry(list).or_default().mask = Some(mask);
        self.window.call(mask);
    }

    fn draw(&mut self, list: usize) {
        let track = self.lists.get(&list).copied().unwrap_or_default();
        self.window.draw(track.mask, track.shaders);
    }
}

/// A list created or reset with `pipeline`: its mask is full again.
pub(crate) fn reset(list: This, pipeline: This) {
    let shaders = shaders(pipeline);
    with(|c| c.reset(list as usize, shaders));
}

/// `SetPipelineState`.
pub(crate) fn pipeline(list: This, pipeline: This) {
    let shaders = shaders(pipeline);
    with(|c| c.pipeline(list as usize, shaders));
}

/// Method 0x470.
pub(crate) fn mask(list: This, mask: u64) {
    with(|c| c.mask(list as usize, mask));
}

/// A draw recorded into `list`.
pub(crate) fn draw(list: This) {
    with(|c| c.draw(list as usize));
}

/// A pipeline's (pixel, vertex or mesh) shader hashes, 0 for none.
fn shaders(pipeline: This) -> ShaderHashes {
    let hash = |stages: &[&str]| {
        stages
            .iter()
            .find_map(|stage| crate::pipeline::stage_hash(pipeline, stage))
            .unwrap_or(0)
    };
    (hash(&["pixel"]), hash(&["vertex", "mesh"]))
}

/// Logs the counters over `frames` from the backend's frame report and starts
/// a new window; nothing while the switch is off.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let mut window = Window::default();
    with(|c| std::mem::swap(&mut c.window, &mut window));
    tracing::info!("{}", window.line(frames));
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: u64 = 0xffff_0000_0000_ffff;
    const QUARTER: u64 = 0xffff;

    #[test]
    fn draws_count_under_the_mask_set() {
        let mut w = Window::default();
        w.draw(None, (1, 2));
        w.call(HALF);
        w.draw(Some(HALF), (0xa, 0xb));
        w.draw(Some(HALF), (0xa, 0xb));
        w.draw(Some(QUARTER), (0xc, 0));
        w.call(FULL);
        w.draw(Some(FULL), (1, 2));
        assert_eq!(w.draws, 5);
        assert_eq!(w.unset, 1);
        assert_eq!(w.masked, 3);
        assert_eq!(w.masks[&FULL], [1, 2]);
        assert_eq!(w.masks[&HALF], [1, 2]);
        assert_eq!(w.masks[&QUARTER], [0, 1]);
        assert_eq!(w.pipelines[&(0xa, 0xb)], 2);
        assert_eq!(w.pipelines[&(0xc, 0)], 1);
        assert!(!w.pipelines.contains_key(&(1, 2)), "full draws do not count by pipeline");
    }

    #[test]
    fn the_line_is_per_frame_and_ordered() {
        let mut w = Window::default();
        for _ in 0..4 {
            w.call(FULL);
        }
        w.call(HALF);
        w.call(HALF);
        for _ in 0..6 {
            w.draw(Some(HALF), (0x0123456789abcdef, 0x0fedcba987654321));
        }
        w.draw(Some(HALF), (0x12, 0));
        w.draw(Some(FULL), (0, 0));
        assert_eq!(
            w.line(2.0),
            "WINMAC_MASK_COUNT: 0x470 3.0 calls/frame, 2 values (0xffffffffffffffff 2.0 calls 0.5 draws; \
             0xffff00000000ffff 1.0 calls 3.5 draws); 3.5 of 4.0 draws/frame under non-full masks, 0.0 \
             before their list's first 0x470; 2 pipelines, top PS/VS by draws/frame under non-full masks: \
             0123456789abcdef/0fedcba987654321 3.0, 0000000000000012/- 0.5"
        );
    }

    #[test]
    fn at_most_ten_pipelines_and_ties_by_hash() {
        let mut w = Window::default();
        for ps in 1..=12u64 {
            w.draw(Some(HALF), (ps, 0));
        }
        w.draw(Some(HALF), (7, 0));
        let line = w.line(1.0);
        let top = line.split("masks: ").nth(1).unwrap();
        let named: Vec<&str> = top.split(", ").collect();
        assert_eq!(named.len(), TOP);
        assert_eq!(named[0], "0000000000000007/- 2.0");
        assert_eq!(named[1], "0000000000000001/- 1.0");
        assert!(line.contains("12 pipelines"));
    }

    #[test]
    fn an_empty_window_still_says_so() {
        assert_eq!(
            Window::default().line(0.0),
            "WINMAC_MASK_COUNT: 0x470 0.0 calls/frame, 0 values (); 0.0 of 0.0 draws/frame under \
             non-full masks, 0.0 before their list's first 0x470; 0 pipelines, top PS/VS by draws/frame \
             under non-full masks: "
        );
    }

    #[test]
    fn masks_are_per_list_and_full_again_after_a_reset() {
        let mut c = Counter::default();
        let (a, b) = (0x1000, 0x2000);
        c.reset(a, (5, 0));
        c.reset(b, (6, 0));
        c.mask(a, HALF);
        c.draw(a);
        c.draw(b);
        c.pipeline(a, (7, 0));
        c.draw(a);
        assert_eq!(c.window.masked, 2, "only list a's draws are masked");
        assert_eq!(c.window.unset, 1, "list b has no 0x470 yet");
        assert_eq!(c.window.pipelines[&(5, 0)], 1);
        assert_eq!(c.window.pipelines[&(7, 0)], 1);
        c.reset(a, (8, 0));
        c.draw(a);
        assert_eq!(c.window.masked, 2, "a reset list is full again");
        assert_eq!(c.window.unset, 2);
        // A list never seen (made before the counter): full, its pipeline unknown.
        c.mask(0x3000, QUARTER);
        c.draw(0x3000);
        assert_eq!(c.window.pipelines[&(0, 0)], 1);
    }
}
