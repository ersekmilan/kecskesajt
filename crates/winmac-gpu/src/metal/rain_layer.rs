//! mac: `WINMAC_RAIN_LAYER=1` (off unless set): falling rain goes over the finished picture, not through the upscaler.
//!
//! The title draws a raindrop or a splash in three steps into the scene at render size: its depth, then its refraction
//! (a shifted copy of what is behind it), then its own colour. A drop is somewhere else in every frame and has no motion
//! of its own, so MetalFX's temporal scaler takes it for noise and averages it away. Told not to by a reactive mask, it
//! forgets the frames before wherever a drop was, and edges behind the rain turn ragged.
//!
//! With this switch the title's draws of the refraction and the colour are not recorded into the scene. They are kept
//! until their render pass ends and drawn there, with the title's two programs and all their arguments, into a layer of
//! the render size ([`FORMAT`]) that starts clear: colour 0, alpha 1. Both programs give a colour to add and, for the
//! blending, how much of what is behind they let through. So with `one, source 1 colour` for the colour and `zero,
//! source 1 alpha` for the alpha the layer ends as what all drops of a pixel add and what they let through. Their
//! programs write 1 as the second output's alpha; the translation puts the part let through there instead
//! (`crate::shader_cache`). The drops' depth is drawn into the scene's as before, and the layer is drawn with it and the same test.
//!
//! Right after the upscale, in the same list, a compute pass (`K_RAIN_RESOLVE`, tools/metal/bridge/wire-overlay.h) puts
//! the layer over the output: `output * alpha + colour`, read between the layer's pixels and with the upscaler's jitter
//! taken out. A frame without drops has no such pass. The title makes splashes only in a rectangle before the camera, whose
//! far side is a straight line across the road; once rain is seen, so is that line, so splashes grow faint toward it
//! (`WINMAC_RAIN_LAYER_EDGE`).
//!
//! The scene must be upscaled at the size the drops are drawn at: where the last frames had no upscale (a menu, another
//! view) the title's draws stay as they are.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::stream::{Attachment, RainResolve, Stream};
use super::wire_overlay::Capture;
use super::{Handle, Object, RenderTargets, TextureArgs, blend_word};

/// The pixel program that writes the drops' depth, before the refraction and the colour are drawn where the depth is equal.
const DEPTH_FIRST: &str = "64974027a11daa59";

/// The layer's format: the light the drops add is the scene's, before any tone mapping.
pub(crate) const FORMAT: u64 = super::format::mtl::RGBA16_FLOAT;

pub(crate) fn on() -> bool {
    crate::mac_switches::rain_layer()
}

/// Whether the pixel program `hash` draws the refraction or the colour of drops. The hash is of the whole program, so in a
/// build of the title with other ones none matches, and its draws stay in the scene.
pub(crate) fn drops(hash: &str) -> bool {
    crate::shader_cache::RAIN_LAYER.iter().any(|(h, ..)| *h == hash)
}

/// The targets of a drops' pipeline into the layer, from the title's; `None` when it does not blend as said above.
pub(crate) fn targets(titles: &RenderTargets) -> Option<RenderTargets> {
    // The colour's half of the blend word and that it is on: one, MTLBlendFactorSource1Color, add.
    const COLOUR: u64 = (1 << 14) - 1;
    if titles.colors[1..].iter().any(|&c| c != 0) || (titles.blend[0] ^ blend_word(true, [1, 15, 0], [0, 0, 0], 0)) & COLOUR != 0 {
        return None;
    }
    let mut t = RenderTargets { colors: [0; 8], blend: [0; 8], ..*titles };
    t.colors[0] = FORMAT;
    t.blend[0] = blend_word(true, [1, 15, 0], [0, 17, 0], 15); // the alpha: zero, MTLBlendFactorSource1Alpha, add
    Some(t)
}

/// The render pass the drops were drawn in: its size, and its depth and stencil as they stand after it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Shape {
    pub(crate) size: [u32; 2],
    pub(crate) depth: Option<Attachment>,
    pub(crate) stencil: Option<Attachment>,
}

/// `WINMAC_RAIN_SPREAD`: how often a drop is drawn, 1 to 4 ([`repeats`]).
fn spread() -> u32 {
    static V: OnceLock<u32> = OnceLock::new();
    *V.get_or_init(|| std::env::var("WINMAC_RAIN_SPREAD").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

/// Where the title's draw of the drops is repeated, in render pixels from its place (without the draw itself): a streak
/// thinner than a pixel hits no pixel centre in places and breaks into dashes, the more the smaller the render size.
pub(crate) fn repeats() -> &'static [(f32, f32)] {
    match spread() {
        2 => &[(0.5, 0.0)],
        4 => &[(0.5, 0.0), (0.0, 0.5), (0.5, 0.5)],
        3 => &[(0.33, 0.0), (0.67, 0.0)],
        _ => &[],
    }
}

/// Whether a pipeline of these programs is repeated at [`repeats`] in the scene: the drops' depth. Their refraction and
/// colour, repeated alike in the layer, pass where the depth is equal, so a pixel gets them from the one draw that put its
/// depth there.
pub(crate) fn repeated<'a>(mut hashes: impl Iterator<Item = &'a str>) -> bool {
    on() && hashes.any(|h| h == DEPTH_FIRST)
}

/// These viewports, moved.
pub(crate) fn moved(v: &[[f32; 6]], x: f32, y: f32) -> Vec<[f32; 6]> {
    v.iter().map(|v| [v[0] + x, v[1] + y, v[2], v[3], v[4], v[5]]).collect()
}

/// The size of the last upscale's input, `width | height << 32`, and the presents since.
static INPUT: AtomicU64 = AtomicU64::new(0);
static AGE: AtomicU32 = AtomicU32::new(u32::MAX);
/// Drops were drawn into the layer since the last upscale was recorded.
static DRAWN: AtomicBool = AtomicBool::new(false);
static PASSES: AtomicU64 = AtomicU64::new(0);

fn packed(size: [u32; 2]) -> u64 {
    u64::from(size[0]) | u64::from(size[1]) << 32
}

/// At a present.
pub(crate) fn presented() {
    AGE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |a| Some(a.saturating_add(1))).ok();
}

/// Whether drops drawn in a render pass of `size` go into the layer: an upscale of that size will put it over the picture.
pub(crate) fn takes(size: [u32; 2]) -> bool {
    on() && AGE.load(Ordering::Relaxed) <= 3 && INPUT.load(Ordering::Relaxed) == packed(size)
}

/// The layer of the render size.
fn layer(size: [u32; 2]) -> Option<Object> {
    static TEX: Mutex<Option<([u32; 2], Object)>> = Mutex::new(None);
    let mut t = TEX.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, o)) = *t
        && s == size
    {
        return Some(o);
    }
    let o = super::metal()?.texture(TextureArgs {
        kind: 2, // MTLTextureType2D
        format: FORMAT,
        width: u64::from(size[0]),
        height: u64::from(size[1]),
        depth: 1,
        layers: 1,
        levels: 1,
        samples: 1,
        usage: 1 | 4, // shader read, render target
        storage: 2,   // private
        ..Default::default()
    })?;
    // An older one may still be in use by a command buffer in flight: it stays (sizes rarely change).
    *t = Some((size, o));
    Some(o)
}

/// Draws the drops of the render pass `of` that just ended into the layer, on the same stream.
pub(crate) fn draw(s: &mut Stream, caps: &[Capture], of: Shape) {
    let items: Vec<(Handle, &Capture)> = caps.iter().filter_map(|c| Some((c.pipeline.drops()?, c))).collect();
    if items.is_empty() {
        return;
    }
    let Some(t) = layer(of.size) else { return };
    let first = !DRAWN.swap(true, Ordering::Relaxed);
    let [w, h] = of.size;
    let on = Attachment { texture: t.handle, level: 0, slice: 0, load: u8::from(first), store: 0 };
    s.barrier();
    s.pass(&[(on, [0.0, 0.0, 0.0, 1.0])], of.depth.map(|d| (d, 0.0)), of.stencil.map(|d| (d, 0)), (w, h), 1, 1);
    for (pipeline, c) in items {
        s.render_pipeline(pipeline, c.pipeline.depth);
        s.scissors(&[[0, 0, w, h]]);
        let r = c.pipeline.raster;
        s.raster(r.cull, r.winding, r.fill, r.bias, r.clip);
        s.viewports(&c.viewports);
        s.append(&c.stream);
        for &(x, y) in repeats() {
            s.viewports(&moved(&c.viewports, x, y));
            s.append(&c.stream);
        }
    }
    s.end_pass();
    if PASSES.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(size = ?of.size, "WINMAC_RAIN_LAYER: the first drops are in the layer");
    }
}

/// `WINMAC_RAIN_LAYER_EDGE=<metres>`: how far from the camera the title makes splashes (20, measured in its picture); they
/// grow faint toward it. 0: not.
fn edge() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| std::env::var("WINMAC_RAIN_LAYER_EDGE").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(20.0))
}

/// `WINMAC_RAIN_LAYER_LOOK="<shine> <dark>"`: how much of what drops and splashes make brighter, and of what they make
/// darker, counts (0 to 1; `1 1`: as the title draws them). The title lights them with the probes a few metres before the
/// camera; a camera high in the air has none there, and the splashes turn black.
fn look() -> [f32; 2] {
    static V: OnceLock<[f32; 2]> = OnceLock::new();
    *V.get_or_init(|| {
        let text = std::env::var("WINMAC_RAIN_LAYER_LOOK").unwrap_or_default();
        let mut w = text.split_whitespace().map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0)));
        [1.0; 2].map(|all| w.next().flatten().unwrap_or(all))
    })
}

/// What an upscale made its output from: the sizes, its jitter (input pixels), and the scene depth as its resource id and
/// near plane (id 0: none, or not reversed).
#[derive(Clone, Copy)]
pub(crate) struct Upscale {
    pub(crate) input: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) depth_resource_id: u64,
    pub(crate) near: f32,
}

/// Behind an upscale just recorded on `s` into `dst`: this frame's drops over it.
pub(crate) fn over(s: &mut Stream, dst: Handle, u: &Upscale) {
    if !on() {
        return;
    }
    INPUT.store(packed(u.input), Ordering::Relaxed);
    AGE.store(0, Ordering::Relaxed);
    if !DRAWN.swap(false, Ordering::Relaxed) {
        return;
    }
    let Some(t) = layer(u.input) else { return };
    resolve(s, t.handle, dst, u, edge(), look());
}

/// The layer over `dst`.
pub(crate) fn resolve(s: &mut Stream, layer: Handle, dst: Handle, u: &Upscale, edge: f32, look: [f32; 2]) {
    let scale: [f32; 2] = std::array::from_fn(|k| u.input[k] as f32 / u.output[k].max(1) as f32);
    let edge = if u.depth_resource_id != 0 && u.near > 0.0 { edge } else { 0.0 };
    s.barrier();
    s.rain_resolve(&RainResolve { layer, dst, size: u.output, jitter: u.jitter, scale, near: u.near, edge, depth_resource_id: u.depth_resource_id, look });
    s.barrier();
}
