//! mac: `WINMAC_WIRE_OVERLAY=1` (set by the launcher; `0` turns it off): overhead wires drawn again at output resolution after the
//! temporal upscale.
//!
//! The title draws power lines and similar thin geometry with conservative rasterization, which lights
//! every pixel a triangle touches. Apple GPUs have none, so at render resolution a wire thinner than a
//! pixel loses most of its pixels, and the upscaler (MetalFX or FSR 4) is left with a thin, broken line.
//!
//! Such draws (opaque scene geometry with conservative rasterization: [`scene_wire`]) stay in the
//! G-buffer as they are, and are kept ([`Capture`]): the title's vertex or mesh program and its arguments,
//! with the bridge's coverage fragment program in place of the title's. Right after the upscale, in
//! submission order (`metal::queue`), they are drawn again into an `R16Float` coverage target of the
//! output's size, at a grid of sub-pixel offsets, each adding its share of coverage where the wire is not
//! behind the scene depth. A compute pass (`K_WIRE_RESOLVE`, tools/metal/bridge/wire-overlay.h) then
//! darkens the upscaled colour toward the wire colour by that coverage, in a tone-mapped space, so a
//! sub-pixel wire against bright sky stays a smooth, anti-aliased line once the title tone-maps.
//!
//! Adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//!
//! Switches (read once):
//! - `WINMAC_WIRE_OVERLAY=1`: on (the launcher sets it; unset or `0`: off).
//! - `WINMAC_WIRE_OVERLAY_COLOR=r,g,b` (or one value): linear colour wires darken toward (0.05).
//! - `WINMAC_WIRE_OVERLAY_SAMPLES=1|4|9`: draws per wire at sub-pixel offsets (9, a 3x3 grid).
//! - `WINMAC_WIRE_OVERLAY_GAIN`: coverage multiplier (0.85).
//! - `WINMAC_WIRE_OVERLAY_BIAS`: relative depth tolerance (0.01).
//! - `WINMAC_WIRE_OVERLAY_FADE=<metres>`: fades wires out toward this distance (140; 0: none; reversed
//!   depth only).
//! - `WINMAC_WIRE_OVERLAY_JITTER=1|-1|0`: takes the upscaler's jitter out of the replay (1), adds it
//!   (-1) or leaves it (0).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::stream::{Attachment, RenderStage, Stream};
use super::{Handle, Metal, Object, TextureArgs};
use crate::pipeline::metal::{MetalPipeline, Raster};

struct Config {
    on: bool,
    color: [f32; 3],
    gain: f32,
    bias: f32,
    fade: f32,
    jitter: f32,
    samples: Vec<(f32, f32)>,
}

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|f| f.is_finite())
}

fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let color = std::env::var("WINMAC_WIRE_OVERLAY_COLOR")
            .ok()
            .and_then(|v| {
                let parts: Vec<f32> = v.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).collect();
                match parts.as_slice() {
                    [g] => Some([*g; 3]),
                    [r, g, b] => Some([*r, *g, *b]),
                    _ => None,
                }
            })
            .map_or([0.05; 3], |c| c.map(|x| x.max(0.0)));
        let n = std::env::var("WINMAC_WIRE_OVERLAY_SAMPLES").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(9);
        let c = Config {
            on: crate::switch::on("WINMAC_WIRE_OVERLAY"),
            color,
            gain: env_f32("WINMAC_WIRE_OVERLAY_GAIN").map_or(0.85, |g| g.max(0.0)),
            bias: env_f32("WINMAC_WIRE_OVERLAY_BIAS").map_or(0.01, |b| b.clamp(0.0, 1.0)),
            fade: env_f32("WINMAC_WIRE_OVERLAY_FADE").map_or(140.0, |f| f.max(0.0)),
            jitter: env_f32("WINMAC_WIRE_OVERLAY_JITTER").map_or(1.0, |j| j.clamp(-1.0, 1.0)),
            samples: sample_offsets(n),
        };
        if c.on {
            tracing::info!(
                color = ?c.color,
                samples = c.samples.len() as u64,
                gain = c.gain,
                bias = c.bias,
                fade = c.fade,
                jitter = c.jitter,
                "WINMAC_WIRE_OVERLAY: wires drawn again at output resolution after the upscale"
            );
        }
        c
    })
}

/// Sub-pixel offsets (output pixels) of the `n` draws per wire: 1, a 2x2 grid or a 3x3 grid, centred on
/// the pixel.
fn sample_offsets(n: u32) -> Vec<(f32, f32)> {
    let grid = match n {
        0 | 1 => 1,
        2..=4 => 2,
        _ => 3,
    };
    let step = 1.0 / grid as f32;
    let first = -0.5 + step / 2.0;
    (0..grid * grid).map(|i| (first + (i % grid) as f32 * step, first + (i / grid) as f32 * step)).collect()
}

/// Whether `WINMAC_WIRE_OVERLAY` is on for this run.
pub(crate) fn on() -> bool {
    config().on
}

/// A wire draw kept from a recorded segment.
pub(crate) struct Capture {
    pub(crate) pipeline: &'static MetalPipeline,
    pub(crate) viewports: Vec<[f32; 6]>,
    /// The title's non-fragment arguments and the draw.
    pub(crate) stream: Stream,
}

/// The most draws kept between two upscales or presents.
const MOST: usize = 8192;

/// Whether captures wait (so a present need not take the lock).
static HAS_PENDING: AtomicBool = AtomicBool::new(false);
/// Captures in submission order, until the upscale that replays them.
static PENDING: Mutex<Vec<Arc<Capture>>> = Mutex::new(Vec::new());

/// Draws kept, upscales that replayed, draws replayed, draws dropped (too many, or no overlay pipeline),
/// draws discarded at a present with no upscale.
static KEPT: AtomicU64 = AtomicU64::new(0);
static REPLAYS: AtomicU64 = AtomicU64::new(0);
static REPLAYED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static DISCARDED: AtomicU64 = AtomicU64::new(0);

fn pending() -> std::sync::MutexGuard<'static, Vec<Arc<Capture>>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A segment's captures, as it goes to the GPU in submission order.
pub(crate) fn submitted(captures: &[Arc<Capture>]) {
    if captures.is_empty() {
        return;
    }
    KEPT.fetch_add(captures.len() as u64, Ordering::Relaxed);
    let mut p = pending();
    for c in captures {
        if p.len() >= MOST {
            let n = p.len() / 2;
            p.drain(..n);
            DROPPED.fetch_add(n as u64, Ordering::Relaxed);
        }
        p.push(c.clone());
    }
    HAS_PENDING.store(true, Ordering::Release);
}

/// Everything kept up to the upscale that runs now.
pub(crate) fn take() -> Vec<Arc<Capture>> {
    HAS_PENDING.store(false, Ordering::Release);
    std::mem::take(&mut *pending())
}

/// At a present: what no upscale replayed this frame goes, so it is not drawn over the next frame.
pub(crate) fn presented() {
    if !HAS_PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut p = pending();
    DISCARDED.fetch_add(p.len() as u64, Ordering::Relaxed);
    p.clear();
}

/// What the overlay draws over: the upscaler's output and the scene depth.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Target {
    pub(crate) dst: Handle,
    pub(crate) depth_resource_id: u64,
    pub(crate) input: [u32; 2],
    pub(crate) output: [u32; 2],
    /// The upscaler's jitter (input pixels).
    pub(crate) jitter: [f32; 2],
    pub(crate) reversed: bool,
    pub(crate) near: f32,
}

/// The coverage target for an output size.
fn coverage(m: &Metal, w: u32, h: u32) -> Option<Object> {
    static TEX: Mutex<Option<(u32, u32, Object)>> = Mutex::new(None);
    let mut t = TEX.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((tw, th, o)) = *t
        && (tw, th) == (w, h)
    {
        return Some(o);
    }
    let made = m.texture(TextureArgs {
        kind: 2, // MTLTextureType2D
        format: super::format::mtl::R16_FLOAT,
        width: u64::from(w),
        height: u64::from(h),
        depth: 1,
        layers: 1,
        levels: 1,
        samples: 1,
        usage: 1 | 4, // shader read, render target
        storage: 2,   // private
        ..Default::default()
    })?;
    // An older one may still be in use by a command buffer in flight: it stays (sizes rarely change).
    *t = Some((w, h, made));
    Some(made)
}

fn put_f32(b: &mut [u8], at: usize, v: f32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A stream that draws `caps` over `t`, right after its upscale; `None` when nothing is drawn.
pub(crate) fn replay(caps: &[Arc<Capture>], t: &Target) -> Option<Stream> {
    if caps.is_empty() {
        return None;
    }
    let m = super::metal()?;
    let items: Vec<Item> = caps
        .iter()
        .filter_map(|c| {
            Some(Item { pipeline: c.pipeline.wire_overlay()?, raster: c.pipeline.raster, viewports: &c.viewports, draw: &c.stream })
        })
        .collect();
    DROPPED.fetch_add((caps.len() - items.len()) as u64, Ordering::Relaxed);
    let mut s = Stream::default();
    let draws = record(&mut s, m, t, &items)?;
    let n = REPLAYS.fetch_add(1, Ordering::Relaxed) + 1;
    let replayed = REPLAYED.fetch_add(items.len() as u64, Ordering::Relaxed) + items.len() as u64;
    if n == 1 || n.is_multiple_of(600) {
        tracing::info!(
            upscales = n,
            wires = items.len() as u64,
            draws,
            kept = KEPT.load(Ordering::Relaxed),
            replayed,
            dropped = DROPPED.load(Ordering::Relaxed),
            discarded = DISCARDED.load(Ordering::Relaxed),
            "WINMAC_WIRE_OVERLAY: wires drawn again"
        );
    }
    Some(s)
}

/// One wire draw to replay: its overlay pipeline, raster state, the title's viewports (render size) and
/// its arguments and draw.
pub(crate) struct Item<'a> {
    pub(crate) pipeline: Handle,
    pub(crate) raster: Raster,
    pub(crate) viewports: &'a [[f32; 6]],
    pub(crate) draw: &'a Stream,
}

/// Records the coverage pass of `items` and the resolve into the target: the draws recorded, `None` when
/// there is nothing to draw or no target.
pub(crate) fn record(s: &mut Stream, m: &Metal, t: &Target, items: &[Item]) -> Option<u64> {
    if items.is_empty() || t.input.contains(&0) || t.output.contains(&0) || t.depth_resource_id == 0 || t.dst == 0 {
        return None;
    }
    let cfg = config();
    let (ow, oh) = (t.output[0], t.output[1]);
    let cov = coverage(m, ow, oh)?;
    let sx = ow as f32 / t.input[0] as f32;
    let sy = oh as f32 / t.input[1] as f32;
    // The upscaler's output has no jitter.
    let shift = [-cfg.jitter * t.jitter[0] * sx, -cfg.jitter * t.jitter[1] * sy];
    let weight = 1.0 / cfg.samples.len() as f32;
    // struct WireArgs (wire-overlay.h): depth, scale, offset, k, near, fade, weight, flags.
    let mut frag = [0u8; 48];
    frag[..8].copy_from_slice(&t.depth_resource_id.to_le_bytes());
    put_f32(&mut frag, 8, 1.0 / sx);
    put_f32(&mut frag, 12, 1.0 / sy);
    put_f32(&mut frag, 16, shift[0]);
    put_f32(&mut frag, 20, shift[1]);
    put_f32(&mut frag, 24, if t.reversed { 1.0 + cfg.bias } else { cfg.bias * 0.02 });
    put_f32(&mut frag, 28, t.near);
    put_f32(&mut frag, 32, if t.reversed && t.near > 0.0 { cfg.fade } else { 0.0 });
    put_f32(&mut frag, 36, weight);
    frag[40..44].copy_from_slice(&u32::from(t.reversed).to_le_bytes());
    let clear = Attachment { texture: cov.handle, level: 0, slice: 0, load: 1, store: 0 };
    s.pass(&[(clear, [0.0; 4])], None, None, (ow, oh), 1, 1);
    let mut current = None;
    let mut draws = 0u64;
    let mut vps: Vec<[f32; 6]> = Vec::new();
    let fallback = [[0.0, 0.0, t.input[0] as f32, t.input[1] as f32, 0.0, 1.0]];
    for it in items {
        if current != Some(it.pipeline) {
            s.render_pipeline(it.pipeline, 0);
            s.args(RenderStage::Fragment, (0, 0), &frag);
            s.scissors(&[[0, 0, ow, oh]]);
            current = Some(it.pipeline);
        }
        let r = it.raster;
        s.raster(r.cull, r.winding, r.fill, [0.0; 3], r.clip);
        let src = if it.viewports.is_empty() { &fallback[..] } else { it.viewports };
        for &(ox, oy) in &cfg.samples {
            vps.clear();
            vps.extend(src.iter().map(|v| [v[0] * sx + shift[0] + ox, v[1] * sy + shift[1] + oy, v[2] * sx, v[3] * sy, v[4], v[5]]));
            s.viewports(&vps);
            s.append(it.draw);
            draws += 1;
        }
    }
    s.end_pass();
    s.barrier();
    s.wire_resolve(cov.handle, t.dst, [ow, oh], cfg.gain, cfg.color);
    s.barrier();
    Some(draws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_grids_are_centred_in_the_pixel() {
        assert_eq!(sample_offsets(1), vec![(0.0, 0.0)]);
        assert_eq!(sample_offsets(4), vec![(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)]);
        let nine = sample_offsets(9);
        assert_eq!(nine.len(), 9);
        assert!(nine.iter().all(|&(x, y)| x.abs() < 0.5 && y.abs() < 0.5));
        assert!((nine.iter().map(|p| p.0).sum::<f32>()).abs() < 1e-5);
    }
}
