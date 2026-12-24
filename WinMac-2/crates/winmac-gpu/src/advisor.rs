//! Metal-adapted performance advisor (`F11`) and long-frame hitch logger (`WINMAC_HITCH_MS`).
//!
//! Uses Apple Silicon unified memory telemetry (`metal::governor::figures()`)
//! and per-frame timing samples to identify the active limiter and surface
//! actionable recommendations in the top overlay slot (`overlay::show_at_top`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::overlay::{self, Band, Panel, Row, Span, Tone};

const WINDOW: usize = 60;
const REFRESH_EVERY: Duration = Duration::from_millis(500);

/// Active performance limiter classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limiter {
    Balanced,
    Memory,
    FrameTime,
    Hitching,
}

impl Limiter {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::Memory => "Metal memory pressure",
            Self::FrameTime => "High frame time (GPU/CPU)",
            Self::Hitching => "Frame pacing / hitching",
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::Balanced => "Headroom looks healthy.",
            Self::Memory => "Near working set limit; try WINMAC_SET=16gb or lower WINMAC_OUTPUT.",
            Self::FrameTime => "Sustained >33 ms frames; try WINMAC_OUTPUT=1280x720 or balanced upscale.",
            Self::Hitching => "P95 frame spikes detected; check WINMAC_HITCH_MS logs or shader cache.",
        }
    }
}

/// Snapshot of unified memory figures (in bytes) for advisory classification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySnapshot {
    pub used: u64,
    pub target: u64,
    pub budget: u64,
}

/// Summary computed over the rolling frame window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub mem: MemorySnapshot,
    pub limiter: Limiter,
}

/// Classifies the current limiter from rolling frame timings and Metal memory headroom.
pub fn classify(avg_ms: f64, p95_ms: f64, mem: MemorySnapshot) -> Limiter {
    if mem.target > 0 && mem.used >= mem.target {
        return Limiter::Memory;
    }
    if p95_ms >= 50.0 && p95_ms > avg_ms * 1.6 {
        return Limiter::Hitching;
    }
    if avg_ms >= 33.3 {
        return Limiter::FrameTime;
    }
    Limiter::Balanced
}

struct State {
    last_present: Option<Instant>,
    last_panel: Option<Instant>,
    samples_ms: VecDeque<f64>,
    hitch_count: u64,
}

impl State {
    const fn new() -> Self {
        Self {
            last_present: None,
            last_panel: None,
            samples_ms: VecDeque::new(),
            hitch_count: 0,
        }
    }

    fn summary(&self, mem: MemorySnapshot) -> Summary {
        if self.samples_ms.is_empty() {
            return Summary {
                avg_ms: 0.0,
                p95_ms: 0.0,
                max_ms: 0.0,
                mem,
                limiter: classify(0.0, 0.0, mem),
            };
        }
        let mut sorted: Vec<f64> = self.samples_ms.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let avg_ms = sorted.iter().sum::<f64>() / sorted.len() as f64;
        let p95_idx = ((sorted.len() as f64 * 0.95).ceil() as usize).saturating_sub(1).min(sorted.len() - 1);
        let p95_ms = sorted[p95_idx];
        let max_ms = *sorted.last().unwrap_or(&0.0);
        let limiter = classify(avg_ms, p95_ms, mem);
        Summary { avg_ms, p95_ms, max_ms, mem, limiter }
    }
}

static VISIBLE: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::new());

fn hitch_threshold_ms() -> Option<f64> {
    static MS: OnceLock<Option<f64>> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("WINMAC_HITCH_MS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|&v| v.is_finite() && v > 0.0)
    })
}

fn auto_alerts_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("WINMAC_PERF_ALERTS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

#[cfg(windows)]
fn metal_memory() -> MemorySnapshot {
    crate::metal::governor::figures().map_or_default(|f| MemorySnapshot {
        used: f.used,
        target: f.target(),
        budget: f.budget,
    })
}

#[cfg(not(windows))]
fn metal_memory() -> MemorySnapshot {
    MemorySnapshot::default()
}

/// Toggles the `F11` Metal performance advisor panel.
pub fn toggle() -> bool {
    let now = !VISIBLE.fetch_xor(true, Ordering::AcqRel);
    if !now {
        overlay::hide_top();
    } else {
        let mem = metal_memory();
        let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let summary = state.summary(mem);
        let hitches = state.hitch_count;
        drop(state);
        overlay::show_at_top(build_panel(summary, hitches));
    }
    now
}

/// Records one presented frame, logging hitches above `WINMAC_HITCH_MS` and
/// refreshing the `F11` advisor panel when visible (or on auto-alert).
pub(crate) fn record_frame(frame: u64, present_ms: f64) {
    let now = Instant::now();
    let mem = metal_memory();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let frame_ms = state.last_present.replace(now).map(|prev| now.duration_since(prev).as_secs_f64() * 1000.0);
    if let Some(ms) = frame_ms {
        if state.samples_ms.len() == WINDOW {
            state.samples_ms.pop_front();
        }
        state.samples_ms.push_back(ms);
        if let Some(limit) = hitch_threshold_ms()
            && ms >= limit
        {
            state.hitch_count += 1;
            let summary = state.summary(mem);
            tracing::warn!(
                frame,
                frame_ms = format_args!("{ms:.1}"),
                present_ms = format_args!("{present_ms:.1}"),
                metal_used_mb = mem.used >> 20,
                metal_target_mb = mem.target >> 20,
                metal_budget_mb = mem.budget >> 20,
                limiter = summary.limiter.label(),
                "hitch: frame exceeded WINMAC_HITCH_MS"
            );
        }
    }
    let due = state.last_panel.is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY);
    if !due {
        return;
    }
    let summary = state.summary(mem);
    let show = VISIBLE.load(Ordering::Acquire)
        || (auto_alerts_enabled() && summary.limiter != Limiter::Balanced);
    if show {
        state.last_panel = Some(now);
        let hitches = state.hitch_count;
        drop(state);
        overlay::show_at_top(build_panel(summary, hitches));
    }
}

fn build_panel(summary: Summary, hitches: u64) -> Panel {
    let fps = if summary.avg_ms > 0.0 { 1000.0 / summary.avg_ms } else { 0.0 };
    let limiter_tone = match summary.limiter {
        Limiter::Balanced => Tone::Now,
        Limiter::Memory => Tone::Fixed,
        Limiter::FrameTime | Limiter::Hitching => Tone::Later,
    };
    let mem_text = if summary.mem.budget > 0 {
        format!(
            "Metal mem: {:.1} / {:.1} GiB (target {:.1} GiB)",
            summary.mem.used as f64 / (1024.0 * 1024.0 * 1024.0),
            summary.mem.budget as f64 / (1024.0 * 1024.0 * 1024.0),
            summary.mem.target as f64 / (1024.0 * 1024.0 * 1024.0),
        )
    } else {
        "Metal mem: governor inactive (set WINMAC_METAL_GOVERNOR=1)".to_owned()
    };
    let rows = vec![
        Row {
            band: Band::Title,
            spans: vec![
                Span { column: 1, text: "Metal Performance Advisor (F11 to close)".to_owned(), tone: Tone::Heading },
            ],
        },
        Row {
            band: Band::Plain,
            spans: vec![
                Span { column: 1, text: "Limiter: ".to_owned(), tone: Tone::Dim },
                Span { column: 10, text: summary.limiter.label().to_owned(), tone: limiter_tone },
            ],
        },
        Row {
            band: Band::Plain,
            spans: vec![Span {
                column: 1,
                text: format!(
                    "Frame: {:.1} fps  avg {:.1} ms  p95 {:.1} ms  max {:.1} ms  hitches {}",
                    fps, summary.avg_ms, summary.p95_ms, summary.max_ms, hitches
                ),
                tone: Tone::Text,
            }],
        },
        Row {
            band: Band::Plain,
            spans: vec![Span { column: 1, text: mem_text, tone: Tone::Value }],
        },
        Row {
            band: Band::Plain,
            spans: vec![Span { column: 1, text: summary.limiter.hint().to_owned(), tone: Tone::Dim }],
        },
    ];
    Panel { columns: 74, rows }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_memory_hitching_frametime_and_balanced() {
        let ok_mem = MemorySnapshot { used: 8 << 30, target: 16 << 30, budget: 17 << 30 };
        let over_mem = MemorySnapshot { used: 16 << 30, target: 16 << 30, budget: 17 << 30 };
        assert_eq!(classify(16.6, 18.0, ok_mem), Limiter::Balanced);
        assert_eq!(classify(16.6, 18.0, over_mem), Limiter::Memory);
        assert_eq!(classify(20.0, 65.0, ok_mem), Limiter::Hitching);
        assert_eq!(classify(40.0, 45.0, ok_mem), Limiter::FrameTime);
    }

    #[test]
    fn builds_compact_top_panel() {
        let mem = MemorySnapshot { used: 12 << 30, target: 16 << 30, budget: 17 << 30 };
        let summary = Summary { avg_ms: 25.0, p95_ms: 30.0, max_ms: 35.0, mem, limiter: Limiter::Balanced };
        let panel = build_panel(summary, 0);
        assert_eq!(panel.columns, 74);
        assert_eq!(panel.rows.len(), 5);
    }
}
