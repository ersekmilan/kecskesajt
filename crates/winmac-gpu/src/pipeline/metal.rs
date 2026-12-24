//! mac: a title pipeline as a Metal pipeline (`WINMAC_GPU=metal`).
//!
//! The same stages and root signature as the D3D12 path (`super::layout`);
//! each stage's part of the root signature goes into that stage's DXIL
//! container, and Apple's shader converter turns the containers into Metal
//! programs (`crate::metal`). The render state becomes Metal's: target
//! formats and blending in the pipeline, depth and stencil in a state of
//! their own, and the rasterizer state the recorder sets with each draw.
//!
//! Rectangle lists take the geometry shader the D3D12 path gives them
//! (`winmac_shader::emit::rectangle_gs`), run through the converter's
//! geometry emulation: the vertex shader as an object program, the geometry
//! shader as a mesh program. Quads are drawn as triangle lists, as on the
//! D3D12 path.
//!
//! Input layouts are Metal's vertex fetch (`metal-bridge.sh`): each element
//! by its semantic, the title's slot at buffer 6 + slot, strides with each
//! draw's buffers. Not yet: input layouts in rectangle lists; such
//! pipelines are refused and counted ([`refused`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use winmac_shader::emit::root::{Visibility, with_root_signature};
#[cfg(windows)]
use windows::Win32::Graphics::Direct3D12::*;
#[cfg(target_os = "macos")]
use super::d3d12_types::*;

use super::Shader;
use super::host::{GraphicsState, QUADS, RECTANGLES, host_blend};
use super::layout::{Layout, layout};
use crate::metal::format::{self, mtl};
#[cfg(windows)]
use crate::metal::stream::GeometrySizes;
#[cfg(target_os = "macos")]
use crate::metal::GeometrySizes;
use crate::metal::{DepthArgs, Handle, Program, RenderTargets, VertexInput, blend_word};

/// What a draw sets besides the pipeline: `MTLCullMode`, `MTLWinding`,
/// `MTLTriangleFillMode`, depth bias, slope and clamp, `MTLDepthClipMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Raster {
    pub(crate) cull: u64,
    pub(crate) winding: u64,
    pub(crate) fill: u64,
    pub(crate) bias: [f32; 3],
    pub(crate) clip: u64,
    /// Opaque scene geometry the title draws with conservative rasterization (three or more colour targets
    /// and depth, no blending, stencil off or only keep, zero or replace): overhead wires and rails, which
    /// `WINMAC_WIRE_OVERLAY` draws again at output resolution ([`scene_wire`]).
    pub(crate) scene_wire: bool,
}

/// A title pipeline on Metal.
pub(crate) struct MetalPipeline {
    pub(crate) compute: bool,
    pub(crate) mesh: bool,
    /// The compute or render pipeline.
    pub(crate) handle: Handle,
    /// A compute program's or a mesh program's thread-group size.
    pub(crate) threads: [u64; 3],
    /// The depth-stencil state (0: none, for compute).
    pub(crate) depth: Handle,
    pub(crate) raster: Raster,
    /// Where each stage's bindings are (the stages in `stages`' order).
    pub(crate) layout: Layout,
    pub(crate) stages: Vec<(Arc<Shader>, Visibility)>,
    /// A pipeline with a geometry program: its draw sizes. Its vertex
    /// program's arguments go to the object stage.
    pub(crate) geometry: Option<GeometrySizes>,
    /// `WINMAC_CONSERVATIVE_GRID`: the geometry program stands in for conservative rasterization
    /// ([`conservative_grid`]). The same pipeline without it, for draws that are no triangle lists.
    pub(crate) grid_plain: Option<Handle>,
    /// The title's vertex buffer slots its input layout reads (bit per slot).
    pub(crate) vertex_slots: u32,
    /// Per-vertex input elements `(slot, byte_offset, dxgi_format)` when this
    /// is a rectangle-list pipeline with an input layout (expanded to triangles
    /// by `crate::primitive::expand_rects` on `DrawInstanced`).
    pub(crate) rect_inputs: Vec<(u32, u32, u32)>,
    /// Per-stage GPU address of its static samplers' table (in `stages` order,
    /// matching `layout.root.for_stage(v).samplers`), which the converter reads
    /// after that stage's root arguments (0: none).
    pub(crate) static_samplers: Vec<u64>,
    /// What a render pipeline is made of again for other target formats (`None` for compute).
    variant_src: Option<VariantSource>,
    /// Pipelines made for target formats other than the ones the title's pipeline names ([`MetalPipeline::handle_for`]).
    variants: std::sync::Mutex<std::collections::HashMap<[u64; 8], Handle>>,
    /// Emit a compute memory barrier immediately after dispatching this pipeline
    /// (`WINMAC_METAL_BARRIER_AFTER_PIPES=<hash,...>`, default off).
    pub(crate) barrier_after: bool,
    /// Its programs may write title memory or unordered access views.
    pub(crate) writes: bool,
    /// `WINMAC_WIRE_OVERLAY`: a wire pipeline's first program, for its overlay variant
    /// ([`MetalPipeline::wire_overlay`]); taken when that is made.
    #[cfg_attr(not(windows), allow(dead_code))]
    overlay_src: std::sync::Mutex<Option<Box<OverlaySrc>>>,
    overlay: std::sync::OnceLock<Option<Handle>>,
    /// `WINMAC_RAIN_LAYER` ([`MetalPipeline::drops`]).
    #[cfg_attr(not(windows), allow(dead_code))]
    drops: std::sync::OnceLock<Option<Handle>>,
    /// Compute shader reads the resource heap and uses inline ray queries.
    pub(crate) heap_ray_queries: bool,
    /// `heap_ray_queries` with no table-bound structure slots (`t248..t251`).
    pub(crate) heap_only_rtas: bool,
}

/// A wire pipeline's first program (a container with its root signature), made again with the bridge's
/// coverage fragment program (`crate::metal::wire_overlay`).
#[cfg_attr(not(windows), allow(dead_code))]
struct OverlaySrc {
    first: Vec<u8>,
    mesh: bool,
    topology: u64,
}

/// Stencil operations a second draw of the same geometry repeats harmlessly: keep, zero, replace.
fn replay_safe_stencil(f: &D3D12_DEPTH_STENCILOP_DESC) -> bool {
    [f.StencilFailOp, f.StencilDepthFailOp, f.StencilPassOp].iter().all(|op| matches!(op.0, 1..=3))
}

/// Whether a pipeline draws opaque scene geometry with conservative rasterization: at least three colour
/// targets and a depth target, no blending, and stencil off or only replay-safe ([`replay_safe_stencil`]).
fn scene_wire(g: &GraphicsState, blend: &D3D12_BLEND_DESC, stencil_on: bool) -> bool {
    let independent = blend.IndependentBlendEnable.as_bool();
    let d = &g.depth;
    g.rasterizer.ConservativeRaster.0 != 0
        && g.targets.NumRenderTargets >= 3
        && g.depth_format.0 != 0
        && (!stencil_on || [&d.FrontFace, &d.BackFace].iter().all(|f| replay_safe_stencil(f)))
        && (0..(g.targets.NumRenderTargets as usize).min(8))
            .all(|i| !blend.RenderTarget[if independent { i } else { 0 }].BlendEnable.as_bool())
}

/// `WINMAC_CONSERVATIVE_GRID=1`: programs that bin volumes into a grid get every cell a volume touches.
///
/// The title draws a box for each light and fog volume into its view-space grids, one pixel a cell (35x20
/// at 1120x624), with conservative rasterization and no target: the pixel program tests its cell against the
/// volume and sets the volume's bit in the cell's mask. Apple GPUs have no conservative rasterization, so a
/// cell whose centre a box missed never ran, and the volume was gone from all of the cell's 32x32 pixels: a
/// lamp's light cut off at the cell's edge, coming and going as the camera's jitter moved the box.
///
/// Such pipelines (conservative, a triangle vertex program without an input layout, no colour, depth or
/// stencil target, a pixel program whose inputs are all flat) draw through
/// [`winmac_shader::emit::conservative_gs`]. Read once.
fn conservative_grid_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("WINMAC_CONSERVATIVE_GRID"))
}

/// Whether a pipeline with rasterizer state `r` and targets `t` draws volumes into a grid: conservative
/// triangles of a vertex program without an input layout, and no target.
fn volume_draw(r: &D3D12_RASTERIZER_DESC, t: &RenderTargets, vertex: bool, inputs: usize) -> bool {
    r.ConservativeRaster.0 != 0
        && r.FillMode != D3D12_FILL_MODE_WIREFRAME
        && vertex
        && inputs == 0
        && t.topology == 3
        && t.colors.iter().all(|&c| c == 0)
        && t.depth == 0
        && t.stencil == 0
}

/// [`volume_draw`] with a pixel program that runs the same over the grid's rectangles ([`conservative_grid_on`]).
fn conservative_grid(r: &D3D12_RASTERIZER_DESC, t: &RenderTargets, vertex: bool, inputs: usize, pixel: Option<&[u8]>) -> bool {
    volume_draw(r, t, vertex, inputs) && pixel.is_some_and(winmac_shader::emit::only_flat_inputs)
}

/// The parts of a render pipeline that is made again for other target formats.
struct VariantSource {
    containers: Vec<Vec<u8>>,
    /// The pixel program `WINMAC_GLASS_LIMIT` swapped in, tried first, as when the title's pipeline was made.
    glass: Option<Vec<u8>>,
    geometry: Option<Vec<u8>>,
    mesh: bool,
    targets: RenderTargets,
    inputs: Vec<VertexInput>,
}

/// The colour formats a pipeline made for `wanted` is made again with to draw into attachments of `attached`
/// (0: none): `wanted` with each format both name replaced by the attachment's; `None` where they agree.
fn retargeted(wanted: &[u64; 8], attached: &[u64; 8]) -> Option<[u64; 8]> {
    let mut out = *wanted;
    let mut differs = false;
    for (o, &a) in out.iter_mut().zip(attached) {
        if a != 0 && *o != 0 && a != *o {
            *o = a;
            differs = true;
        }
    }
    differs.then_some(out)
}

/// An input layout as the bridge takes it, its slots, and per-vertex
/// `(slot, byte_offset, dxgi_format)` descriptors for rectangle expansion;
/// `None` for one Metal's vertex fetch cannot read (a format, more than 16
/// elements or slots past 15).
fn vertex_inputs(inputs: &[D3D12_INPUT_ELEMENT_DESC]) -> Option<(Vec<VertexInput>, u32, Vec<(u32, u32, u32)>)> {
    if inputs.len() > 16 {
        return None;
    }
    let mut ends = [0u64; 16];
    let mut slots = 0u32;
    let mut out = Vec::new();
    let mut rect_elems = Vec::new();
    for e in inputs {
        let slot = e.InputSlot as usize;
        if slot >= 16 {
            return None;
        }
        let format = format::vertex(e.Format.0 as u32)?;
        let bytes = crate::resource::element(e.Format.0 as u32)?.0;
        // D3D12_APPEND_ALIGNED_ELEMENT: after the slot's last element.
        let offset = if e.AlignedByteOffset == u32::MAX { ends[slot] } else { u64::from(e.AlignedByteOffset) };
        ends[slot] = offset + bytes;
        // SAFETY: the element's name points into the state's own strings.
        let semantic = unsafe { e.SemanticName.to_string() }.ok()?;
        let name = format!("{}{}", semantic.to_ascii_lowercase(), e.SemanticIndex);
        let instanced = e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
        if !instanced {
            rect_elems.push((slot as u32, offset as u32, e.Format.0 as u32));
        }
        let mut input = VertexInput {
            format,
            offset,
            slot: slot as u64,
            instanced: u64::from(instanced),
            step_rate: u64::from(e.InstanceDataStepRate),
            ..Default::default()
        };
        let n = name.len().min(39);
        input.name[..n].copy_from_slice(&name.as_bytes()[..n]);
        out.push(input);
        slots |= 1 << slot;
    }
    Some((out, slots, rect_elems))
}

impl Drop for MetalPipeline {
    // Lists recorded or running may still use it (command buffers keep no
    // references): released frames on (`metal::memory::bury`).
    fn drop(&mut self) {
        let mut made: Vec<Handle> = self.variants.get_mut().map(|v| v.values().copied().collect()).unwrap_or_default();
        made.extend(self.overlay.get().copied().flatten());
        made.extend(self.grid_plain);
        for h in [self.handle, self.depth].into_iter().chain(made) {
            if h != 0 {
                #[cfg(windows)]
                crate::metal::memory::bury(h);
                #[cfg(target_os = "macos")]
                if let Some(m) = crate::metal::made() {
                    m.release(h);
                }
            }
        }
    }
}

/// Pipelines made: compute, vertex, mesh, geometry.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// (compute, vertex, mesh, geometry) pipelines made so far.
pub(crate) fn made() -> [u64; 4] {
    MADE.each_ref().map(|r| r.load(Ordering::Relaxed))
}

fn refuse(_why: usize, text: &str, shaders: &[Arc<Shader>]) -> Option<MetalPipeline> {
    tracing::debug!(?shaders, "metal: pipeline refused: {text}");
    None
}

/// `D3D12_BLEND` as `MTLBlendFactor`.
fn blend_factor(b: D3D12_BLEND) -> u64 {
    match b.0 {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        6 => 5,
        7 => 8,
        8 => 9,
        9 => 6,
        10 => 7,
        11 => 10,
        14 => 11,
        15 => 12,
        16 => 15,
        17 => 16,
        18 => 17,
        19 => 18,
        20 => 13,
        21 => 14,
        _ => 1,
    }
}

/// `D3D12_BLEND_OP` as `MTLBlendOperation`.
fn blend_op(o: D3D12_BLEND_OP) -> u64 {
    (o.0 as u64).saturating_sub(1).min(4)
}

/// `D3D12_COMPARISON_FUNC` as `MTLCompareFunction` (0, none, as always).
pub(crate) fn compare(c: D3D12_COMPARISON_FUNC) -> u64 {
    match c.0 {
        1..=8 => c.0 as u64 - 1,
        _ => 7,
    }
}

/// `D3D12_STENCIL_OP` as `MTLStencilOperation`.
fn stencil_op(o: D3D12_STENCIL_OP) -> u64 {
    (o.0 as u64).saturating_sub(1).min(7)
}

/// The D3D12 write mask (red 1, green 2, blue 4, alpha 8) as Metal's
/// (red 8, green 4, blue 2, alpha 1).
fn write_mask(m: u8) -> u64 {
    u64::from(m & 1) << 3 | u64::from(m & 2) << 1 | u64::from(m & 4) >> 1 | u64::from(m & 8) >> 3
}

/// The targets, blending, depth state and raster state of `g`.
fn graphics(g: &GraphicsState) -> Result<(RenderTargets, DepthArgs, bool, Raster), &'static str> {
    let mut t = RenderTargets { samples: u64::from(g.samples.Count.max(1)), ..Default::default() };
    let blend = host_blend(&g.blend, &g.targets);
    let independent = blend.IndependentBlendEnable.as_bool();
    for i in 0..(g.targets.NumRenderTargets as usize).min(8) {
        // As the target textures are made (`format::target`).
        let format = format::target(g.targets.RTFormats[i].0 as u32);
        if format == mtl::INVALID && g.targets.RTFormats[i].0 != 0 {
            return Err("a target format Metal has not");
        }
        t.colors[i] = format;
        let b = &blend.RenderTarget[if independent { i } else { 0 }];
        t.blend[i] = blend_word(
            b.BlendEnable.as_bool(),
            [blend_factor(b.SrcBlend), blend_factor(b.DestBlend), blend_op(b.BlendOp)],
            [blend_factor(b.SrcBlendAlpha), blend_factor(b.DestBlendAlpha), blend_op(b.BlendOpAlpha)],
            write_mask(b.RenderTargetWriteMask),
        );
    }
    t.alpha_to_coverage = blend.AlphaToCoverageEnable.as_bool();
    let depth_format = format::pixel(g.depth_format.0 as u32);
    if format::has_depth(depth_format) {
        t.depth = depth_format;
    }
    let stencil_target = format::has_stencil(depth_format);
    if stencil_target {
        t.stencil = depth_format;
    }
    t.topology = match g.topology.0 {
        0..=3 => g.topology.0 as u64,
        QUADS | RECTANGLES => 3,
        _ => return Err("a topology Metal has not"),
    };
    let d = &g.depth;
    let depth_on = d.DepthEnable.as_bool() && t.depth != 0;
    let stencil_on = d.StencilEnable.as_bool() && stencil_target;
    let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
        [stencil_op(f.StencilFailOp), stencil_op(f.StencilDepthFailOp), stencil_op(f.StencilPassOp), compare(f.StencilFunc)]
    };
    let depth = DepthArgs {
        compare: if depth_on { compare(d.DepthFunc) } else { 7 },
        write: u64::from(depth_on && d.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL),
        stencil: u64::from(stencil_on),
        front: face(&d.FrontFace),
        back: face(&d.BackFace),
        read_mask: u64::from(d.StencilReadMask),
        write_mask: u64::from(d.StencilWriteMask),
        ..Default::default()
    };
    let r = &g.rasterizer;
    let raster = Raster {
        cull: match r.CullMode.0 {
            2 => 1,
            3 => 2,
            _ => 0,
        },
        winding: u64::from(r.FrontCounterClockwise.as_bool()),
        fill: u64::from(r.FillMode == D3D12_FILL_MODE_WIREFRAME),
        bias: [r.DepthBias as f32, r.SlopeScaledDepthBias, r.DepthBiasClamp],
        clip: u64::from(!r.DepthClipEnable.as_bool()),
        scene_wire: scene_wire(g, &blend, stencil_on),
    };
    Ok((t, depth, depth_on || stencil_on, raster))
}

/// `WINMAC_METAL_DUMP_COMPUTE=<folder>[:<hash>,<hash>...]`: the translated container of each compute program
/// a pipeline is made of (all, or those named by the 16 hex digits the log gives), with its root signature,
/// written as `<folder>/<hash>.compute.dxil`, and what the host binds for it as `<hash>.compute.txt`. For
/// reading a translation: `DXC_LIB=<D3DMetal's libdxcompiler.dylib> target/dxc-d3dmetal -dumpbin <file>`
/// disassembles it.
fn dump_compute(hash: &str, container: &[u8], host: &winmac_shader::emit::HostShader) {
    static WHAT: std::sync::OnceLock<Option<(std::path::PathBuf, Vec<String>)>> = std::sync::OnceLock::new();
    let Some((dir, hashes)) = WHAT.get_or_init(|| {
        let spec = std::env::var("WINMAC_METAL_DUMP_COMPUTE").ok()?;
        // A drive letter's colon is part of the folder.
        let (dir, hashes) = match spec.rfind(':') {
            Some(at) if at > 1 => (&spec[..at], spec[at + 1..].split(',').map(str::to_owned).collect()),
            _ => (spec.as_str(), Vec::new()),
        };
        std::fs::create_dir_all(dir).ok()?;
        Some((std::path::PathBuf::from(dir), hashes))
    }) else {
        return;
    };
    if !hashes.is_empty() && !hashes.iter().any(|h| h == hash) {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{hash}.compute.dxil")), container);
    let text = format!(
        "user_data: {:?}\nsamplers: {:?}\nroot_cbvs: {:?}\nroot_srvs: {:?}\nroot_uavs: {:?}\nmemory: {} memory_writes: {}\n",
        host.user_data, host.samplers, host.root_cbvs, host.root_srvs, host.root_uavs, host.memory, host.memory_writes
    );
    let _ = std::fs::write(dir.join(format!("{hash}.compute.txt")), text);
}

const STATIC_GLASS_PIXEL: &str = "b37565055f2f7d3b";
const STATIC_GLASS_MESH: &str = "ba8d52f4ea1a1bac";

fn parse_glass_limit(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|limit| (0.0001..=64.0).contains(limit))
}

fn glass_limit() -> Option<f32> {
    static LIMIT: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| parse_glass_limit(&std::env::var("WINMAC_GLASS_LIMIT").ok()?))
}

pub(super) fn keep_glass_source(shader: &Shader) -> bool {
    shader.stage == "pixel" && shader.hash == STATIC_GLASS_PIXEL && glass_limit().is_some()
}

fn static_glass(mesh: &str, pixel: &str, color: u64, blend: u64) -> bool {
    mesh == STATIC_GLASS_MESH && pixel == STATIC_GLASS_PIXEL && color == 115 && blend == 0x788843c3
}

/// `WINMAC_WIRE_OVERLAY` (Windows side: the module that draws the overlay).
fn wire_overlay_on() -> bool {
    #[cfg(windows)]
    {
        crate::metal::wire_overlay::on()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

impl MetalPipeline {
    /// `WINMAC_WIRE_OVERLAY`: this wire pipeline's first program with the bridge's coverage fragment program,
    /// drawing into the coverage and wire depth targets; made at its first use.
    #[cfg(windows)]
    pub(crate) fn wire_overlay(&self) -> Option<Handle> {
        if let Some(h) = self.overlay.get() {
            return *h;
        }
        let mut src = self.overlay_src.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = self.overlay.get() {
            return *h;
        }
        let Some(src) = src.take() else {
            let _ = self.overlay.set(None);
            return None;
        };
        let started = std::time::Instant::now();
        let h = match crate::metal::metal().map(|m| m.wire_overlay_pipeline(&src.first, src.mesh, src.topology)) {
            Some(Ok(h)) => {
                tracing::info!(
                    first = %self.stages.first().map_or("", |(s, _)| s.hash.as_str()),
                    mesh = src.mesh,
                    build_ms = started.elapsed().as_millis() as u64,
                    "WINMAC_WIRE_OVERLAY: overlay pipeline made"
                );
                Some(h)
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, mesh = src.mesh, "WINMAC_WIRE_OVERLAY: overlay pipeline refused");
                None
            }
            None => None,
        };
        let _ = self.overlay.set(h);
        h
    }

    /// `WINMAC_RAIN_LAYER`: it draws the refraction or the colour of raindrops, and has a pipeline into the layer.
    #[cfg(windows)]
    pub(crate) fn rain_layer(&self) -> bool {
        !self.compute && self.stages.iter().any(|(s, _)| crate::metal::rain_layer::drops(&s.hash)) && self.drops().is_some()
    }

    /// The pipeline `WINMAC_RAIN_LAYER` draws this one's drops with: its two programs into the layer, with its depth.
    #[cfg(windows)]
    pub(crate) fn drops(&self) -> Option<Handle> {
        *self.drops.get_or_init(|| {
            let src = self.variant_src.as_ref().filter(|s| s.geometry.is_none() && !s.mesh && s.inputs.is_empty() && s.containers.len() > 1)?;
            let started = std::time::Instant::now();
            let Some(targets) = crate::metal::rain_layer::targets(&src.targets) else {
                tracing::warn!(blend = format_args!("{:#x}", src.targets.blend[0]), "WINMAC_RAIN_LAYER: drops that blend another way stay in the scene");
                return None;
            };
            match crate::metal::metal()?.render_pipeline(Program::Vertex(&src.containers[0]), Some(&src.containers[1]), &targets, &[]) {
                Ok(p) => {
                    tracing::info!(ms = started.elapsed().as_millis() as u64, "WINMAC_RAIN_LAYER: the drops' pipeline into the layer made");
                    Some(p.handle)
                }
                Err(error) => {
                    tracing::warn!(%error, "WINMAC_RAIN_LAYER: the drops' pipeline into the layer refused");
                    None
                }
            }
        })
    }

    /// Whether this pipeline's draws are kept for `WINMAC_WIRE_OVERLAY` (it has, or may still get, an overlay
    /// variant).
    #[cfg(windows)]
    pub(crate) fn has_wire_overlay(&self) -> bool {
        match self.overlay.get() {
            Some(h) => h.is_some(),
            None => self.overlay_src.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        }
    }

    /// The Metal pipeline to draw with into colour attachments of Metal formats `attached` (0: none): the title's
    /// own, or, where an attachment's format is not the one the title's pipeline names for it, one made with the
    /// attachment's. A pipeline made for R10G10B10A2 that draws into an R11G11B10 target stores its output in
    /// the wrong encoding for the target, so what the target is read back as is noise. Made once for each set
    /// of formats. `WINMAC_METAL_RT_VARIANTS=0` keeps the title's pipeline.
    #[cfg(windows)]
    pub(crate) fn handle_for(&self, attached: &[u64; 8]) -> Handle {
        let Some(src) = &self.variant_src else { return self.handle };
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("WINMAC_METAL_RT_VARIANTS").map_or(true, |v| v != "0")) {
            return self.handle;
        }
        let Some(want) = retargeted(&src.targets.colors, attached) else { return self.handle };
        let mut made = self.variants.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&h) = made.get(&want) {
            return h;
        }
        let Some(m) = crate::metal::metal() else { return self.handle };
        let first = match &src.geometry {
            Some(gs) => Program::Geometry { vertex: &src.containers[0], geometry: gs },
            None if src.mesh => Program::Mesh(&src.containers[0]),
            None => Program::Vertex(&src.containers[0]),
        };
        let fragment = (src.containers.len() > 1).then(|| src.containers[1].as_slice());
        let targets = RenderTargets { colors: want, ..src.targets };
        let made_again = match src.glass.as_deref() {
            Some(bytes) => m
                .render_pipeline(first, Some(bytes), &targets, &src.inputs)
                .or_else(|_| m.render_pipeline(first, fragment, &targets, &src.inputs)),
            None => m.render_pipeline(first, fragment, &targets, &src.inputs),
        };
        let h = match made_again {
            Ok(p) => {
                tracing::info!(from = ?src.targets.colors, to = ?want, "metal: a pipeline made again for the formats of the targets it draws into");
                p.handle
            }
            Err(e) => {
                tracing::warn!(error = %e, "metal: a pipeline for other target formats refused");
                self.handle
            }
        };
        made.insert(want, h);
        h
    }

    /// A Metal pipeline for one compute shader, or vertex (or mesh) and
    /// pixel shaders with the graphics state `g`; `None` (said once per
    /// reason, counted in [`refused`]) when it cannot be made.
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>) -> Option<MetalPipeline> {
        Self::build(shaders, g, false)
    }

    /// Offline prebuild variant: compiles and archives the pipeline while
    /// skipping runtime-only static sampler tables and `MTLDepthStencilState`
    /// objects that are never bound to a command buffer.
    pub(crate) fn new_for_prebuild(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
    ) -> Option<MetalPipeline> {
        Self::build(shaders, g, true)
    }

    /// Stage-2 Metal IR pre-warming for a standalone vertex, mesh, or pixel
    /// shader: applies `WINMAC_SHADER_REPLACE`, serializes its per-stage root
    /// signature, and invokes the bridge's `WARM_IR_ONLY` entry so the `.ir`
    /// cache is populated ahead of play.
    pub(crate) fn warm_shader_ir(shader: &Arc<Shader>) -> Result<(), String> {
        let m = crate::metal::metal().ok_or_else(|| "no Metal backend".to_owned())?;
        let vis = match shader.stage {
            "vertex" => Visibility::Vertex,
            "mesh" => Visibility::Mesh,
            "pixel" => Visibility::Pixel,
            "compute" => Visibility::All,
            other => return Err(format!("unsupported stage for Metal IR warm: {other}")),
        };
        let stage_shader = super::replaced(shader).unwrap_or_else(|| shader.clone());
        let translated = stage_shader
            .translated()
            .ok_or_else(|| "shader did not translate".to_owned())?;
        if vis == Visibility::Mesh
            && super::link_mesh_outputs()
            && winmac_shader::emit::mesh_outputs(&translated.host.dxil)
                .is_some_and(|o| o.bytes() > super::link_mesh_over())
        {
            return Ok(());
        }
        let l = layout(&[(&translated.host, vis)], vis == Visibility::All, true);
        let container = with_root_signature(&translated.host.dxil, &l.root.for_stage(vis).serialize())
            .map_err(|e| format!("root signature: {e}"))?;
        m.warm_shader_ir(&container)
    }

    fn build(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        prebuild: bool,
    ) -> Option<MetalPipeline> {
        let m = crate::metal::metal()?;
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none() && shaders.iter().any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh")) {
            return refuse(2, "only vertex, mesh, pixel and compute stages are translated", shaders);
        }
        let mesh = find("mesh");
        let mut stages: Vec<(Arc<Shader>, Visibility)> = if let Some(cs) = compute {
            vec![(cs.clone(), Visibility::All)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms.clone(), Visibility::Mesh),
                (None, Some(vs)) => (vs.clone(), Visibility::Vertex),
                (None, None) => return refuse(2, "no vertex or mesh shader", shaders),
            };
            let mut v = vec![first];
            v.extend(find("pixel").map(|ps| (ps.clone(), Visibility::Pixel)));
            v
        };
        if stages.iter().any(|(s, _)| s.translated().is_none()) {
            return refuse(3, "a stage not translated", shaders);
        }
        // Mesh outputs over Metal's 32 KiB: translated again together with
        // the pixel shader, as the D3D12 path does.
        if let Some(ms) = mesh.filter(|_| super::link_mesh_outputs())
            && let Some(bytes) = winmac_shader::emit::mesh_outputs(&ms.translated()?.host.dxil).map(|o| o.bytes())
            && bytes > super::link_mesh_over()
            && let Some((ms, ps)) = super::translate_linked(ms, find("pixel").map(Arc::as_ref))
        {
            stages = vec![(ms, Visibility::Mesh)];
            stages.extend(ps.map(|ps| (ps, Visibility::Pixel)));
        }
        // `WINMAC_SHADER_REPLACE`: a named program's stage takes its replacement's
        // code, and the interface it binds through, in the translation's place: the layout, the
        // container below and the list's binds are all made from the stage as it is here.
        for (s, _) in &mut stages {
            if let Some(with) = super::replaced(s) {
                *s = with;
            }
        }
        let host: Vec<(&winmac_shader::emit::HostShader, Visibility)> =
            stages.iter().map(|(s, v)| Some((&s.translated()?.host, *v))).collect::<Option<_>>()?;
        let layout = layout(&host, compute.is_some(), true);
        let stage_samplers = |v: Visibility| {
            if prebuild {
                return 0;
            }
            #[cfg(windows)]
            {
                let s = layout.root.for_stage(v).samplers;
                if s.is_empty() { 0 } else { crate::descriptor::metal::static_sampler_table(&s).unwrap_or(0) }
            }
            #[cfg(not(windows))]
            {
                let _ = v;
                0
            }
        };
        let container = |shader: &winmac_shader::emit::HostShader, v: Visibility| {
            with_root_signature(&shader.dxil, &layout.root.for_stage(v).serialize())
        };
        if compute.is_some() {
            let c = match container(host[0].0, Visibility::All) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: a translated container would not take its root signature");
                    return refuse(2, "container", shaders);
                }
            };
            let compute_samplers = vec![stage_samplers(Visibility::All)];
            dump_compute(&shaders[0].hash, &c, host[0].0);
            return match m.compute_pipeline(&c) {
                Ok(p) => {
                    // With the bridge's GPU times: which program a pipeline it names is.
                    if names_handles() {
                        tracing::info!(handle = format_args!("{:#x}", p.handle), ?shaders, threads = ?p.threads, "metal: compute pipeline made");
                    }
                    let barrier_after = barrier_after_pipes().contains(&shaders[0].hash.to_ascii_lowercase());
                    let heap_ray_queries = host[0].0.heap && host[0].0.uses_ray_queries();
                    let structure_slots = winmac_shader::emit::queries::SLOT_STRUCTURE
                        ..winmac_shader::emit::queries::SLOT_STRUCTURE + winmac_shader::emit::queries::STRUCTURES;
                    let heap_only_rtas =
                        heap_ray_queries && !host[0].0.root_srvs.iter().any(|s| structure_slots.contains(s));
                    Some(count_made(0, MetalPipeline {
                    compute: true,
                    mesh: false,
                    handle: p.handle,
                    threads: p.threads,
                    depth: 0,
                    raster: Raster::default(),
                    layout,
                    stages,
                    geometry: None,
                    grid_plain: None,
                    vertex_slots: 0,
                    rect_inputs: Vec::new(),
                    static_samplers: compute_samplers,
                    variant_src: None,
                    variants: Default::default(),
                    barrier_after,
                    writes: true,
                    overlay_src: Default::default(),
                    overlay: Default::default(),
                    drops: Default::default(),
                    heap_ray_queries,
                    heap_only_rtas,
                }))
                }
                Err(_) if crate::metal::not_cached() => None,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: compute pipeline refused");
                    refuse(2, "compute pipeline", shaders)
                }
            };
        }
        let Some(g) = g else {
            return refuse(2, "a graphics pipeline without its state", shaders);
        };
        let Some((inputs, vertex_slots, rect_elems)) = vertex_inputs(&g.inputs) else {
            return refuse(0, "an input layout Metal's vertex fetch cannot read", shaders);
        };
        let rect_inputs = if !inputs.is_empty() && g.topology.0 == RECTANGLES { rect_elems } else { Vec::new() };
        // Rectangle lists without input layouts: the geometry shader that adds
        // each rectangle's fourth corner, as on the D3D12 path (which refuses
        // those whose pixel shader reads non-provoking vertex values too).
        // Rectangle lists with input layouts run as plain vertex pipelines and
        // expand rectangles into triangles at submission (`primitive::expand_rects`).
        let geometry = if inputs.is_empty() && g.topology.0 == RECTANGLES {
            if stages[0].1 != Visibility::Vertex {
                return refuse(1, "a rectangle list without a vertex shader", shaders);
            }
            if host.get(1).is_some_and(|(ps, _)| winmac_shader::emit::needs_vertex_deltas(&ps.dxil)) {
                return refuse(1, "non-provoking vertex values in a rectangle list", shaders);
            }
            match winmac_shader::emit::rectangle_gs(&host[0].0.dxil) {
                Ok(gs) => Some(gs),
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "metal: no rectangle geometry shader");
                    return refuse(1, "no rectangle geometry shader", shaders);
                }
            }
        } else {
            None
        };
        let (targets, depth_args, depth_used, raster) = match graphics(g) {
            Ok(t) => t,
            Err(why) => return refuse(2, why, shaders),
        };
        // `WINMAC_CONSERVATIVE_GRID`: the geometry shader that covers every cell a volume touches.
        let grid = geometry.is_none()
            && conservative_grid_on()
            && conservative_grid(&g.rasterizer, &targets, stages[0].1 == Visibility::Vertex, inputs.len(), host.get(1).map(|(ps, _)| ps.dxil.as_slice()));
        let geometry = if grid {
            let culled = match raster.cull {
                1 => winmac_shader::emit::Culled::Front,
                2 => winmac_shader::emit::Culled::Back,
                _ => winmac_shader::emit::Culled::None,
            };
            winmac_shader::emit::conservative_gs(&host[0].0.dxil, culled, raster.winding == 1)
                .inspect_err(|e| tracing::warn!(error = %e, ?shaders, "WINMAC_CONSERVATIVE_GRID: no geometry shader; drawn as before"))
                .ok()
        } else {
            geometry
        };
        let containers: Option<Vec<Vec<u8>>> = host.iter().map(|&(s, v)| container(s, v).ok()).collect();
        let Some(containers) = containers else {
            return refuse(2, "container", shaders);
        };
        let is_mesh = stages[0].1 == Visibility::Mesh;
        let fragment = (containers.len() > 1).then(|| containers[1].as_slice());
        let first = match &geometry {
            Some(gs) => Program::Geometry { vertex: &containers[0], geometry: gs },
            None if is_mesh => Program::Mesh(&containers[0]),
            None => Program::Vertex(&containers[0]),
        };
        let glass = if let Some(limit) = glass_limit()
            && let (Some(ms), Some(ps)) = (mesh, find("pixel"))
            && static_glass(&ms.hash, &ps.hash, targets.colors[0], targets.blend[0])
            && Arc::ptr_eq(&stages[0].0, ms)
            && stages.get(1).is_some_and(|(shader, _)| Arc::ptr_eq(shader, ps))
        {
            let mut options = ps.options.unwrap_or_else(crate::shader_cache::runtime_options);
            options.reflection_limit = Some(limit.to_bits());
            let bytes = ps.container.lock().unwrap_or_else(|error| error.into_inner()).clone();
            let variant = super::translate("pixel", &bytes, Some(options)).0.ok()
                .filter(|changed| changed.host.dxil != host[1].0.dxil)
                .and_then(|changed| container(&changed.host, Visibility::Pixel).ok());
            tracing::info!(limit, ready = variant.is_some(), "WINMAC_GLASS_LIMIT: static glass pixel shader");
            variant
        } else {
            None
        };
        let geometry_bytes = geometry.clone();
        let result = match glass.as_deref() {
            Some(bytes) => m.render_pipeline(first, Some(bytes), &targets, &inputs).or_else(|error| {
                // An early cache-only miss is retried at first use. The caller
                // discards any fallback built during that probe.
                if crate::metal::not_cached() {
                    return Err(error);
                }
                tracing::warn!(%error, "WINMAC_GLASS_LIMIT: retrying the original pipeline");
                m.render_pipeline(first, fragment, &targets, &inputs)
            }),
            None => m.render_pipeline(first, fragment, &targets, &inputs),
        };
        // The same pipeline without the grid's geometry shader: for draws that are no triangle lists, and in its
        // place where Metal refuses it.
        let mut grid_plain = None;
        let mut geometry = geometry;
        let mut geometry_bytes = geometry_bytes;
        let result = if grid && geometry.is_some() {
            match (result, m.render_pipeline(Program::Vertex(&containers[0]), fragment, &targets, &inputs)) {
                (Ok(p), Ok(plain)) => {
                    grid_plain = Some(plain.handle);
                    tracing::info!(?shaders, cull = raster.cull, "WINMAC_CONSERVATIVE_GRID: draws into every cell its volumes touch");
                    Ok(p)
                }
                (Err(e), Ok(plain)) => {
                    if crate::metal::not_cached() {
                        return None;
                    }
                    tracing::warn!(error = %e, ?shaders, "WINMAC_CONSERVATIVE_GRID: refused; drawn as before");
                    geometry = None;
                    geometry_bytes = None;
                    Ok(plain)
                }
                (made, Err(e)) => {
                    if let Ok(p) = made {
                        m.release(p.handle);
                    }
                    Err(e)
                }
            }
        } else {
            result
        };
        let pipeline = match result {
            Ok(p) => p,
            Err(_) if crate::metal::not_cached() => return None,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "metal: render pipeline refused");
                return refuse(2, "render pipeline", shaders);
            }
        };
        // With the bridge's GPU times or frame pipelines: which programs a render pipeline it names holds.
        if names_handles() {
            tracing::info!(handle = format_args!("{:#x}", pipeline.handle), ?shaders, "metal: render pipeline made");
        }
        #[cfg(windows)]
        let depth = if depth_used && !prebuild { m.depth_state(depth_args).unwrap_or(0) } else { 0 };
        #[cfg(not(windows))]
        let depth = {
            let _ = (depth_args, depth_used);
            0
        };
        let static_samplers = stages.iter().map(|&(_, v)| stage_samplers(v)).collect();
        // `WINMAC_WIRE_OVERLAY`: wires with no input layout and no geometry program, that write no UAV or
        // title memory (atomics, counters are not scene geometry), keep their first program for the overlay.
        let writes = stages.iter().any(|(s, _)| {
            s.translated().is_none_or(|t| t.host.memory_writes || t.host.heap_writes || !t.host.root_uavs.is_empty())
        });
        let raster = Raster { scene_wire: raster.scene_wire && !writes, ..raster };
        let overlay_src = (raster.scene_wire && wire_overlay_on() && geometry.is_none() && inputs.is_empty() && !prebuild)
            .then(|| Box::new(OverlaySrc { first: containers[0].clone(), mesh: is_mesh, topology: targets.topology }));
        let made = count_made(if geometry.is_some() { 3 } else if is_mesh { 2 } else { 1 }, MetalPipeline {
            compute: false,
            mesh: is_mesh,
            handle: pipeline.handle,
            threads: pipeline.threads,
            depth,
            raster,
            layout,
            stages,
            geometry: geometry.map(|_| pipeline.threads),
            grid_plain,
            vertex_slots,
            rect_inputs,
            static_samplers,
            variant_src: Some(VariantSource {
                containers: containers.clone(),
                glass: glass.clone(),
                geometry: geometry_bytes,
                mesh: is_mesh,
                targets,
                inputs: inputs.clone(),
            }),
            variants: Default::default(),
            barrier_after: false,
            writes,
            overlay_src: std::sync::Mutex::new(overlay_src),
            overlay: Default::default(),
            drops: Default::default(),
            heap_ray_queries: false,
            heap_only_rtas: false,
        });
        // `WINMAC_RAIN_LAYER`: the drops' pipeline into the layer with the title's own, not at the first rain.
        #[cfg(windows)]
        if crate::metal::rain_layer::on() {
            made.rain_layer();
        }
        Some(made)
    }
}

/// Parses a comma-separated list of compute shader hashes for
/// `WINMAC_METAL_BARRIER_AFTER_PIPES` (case-insensitive, trimmed).
fn parse_barrier_after_pipes(raw: &str) -> std::collections::HashSet<String> {
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Opt-in compute shader hashes (`WINMAC_METAL_BARRIER_AFTER_PIPES=<hash,...>`,
/// default empty/off) after which Metal emits a targeted compute memory barrier.
fn barrier_after_pipes() -> &'static std::collections::HashSet<String> {
    static PIPES: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    PIPES.get_or_init(|| {
        let set = std::env::var("WINMAC_METAL_BARRIER_AFTER_PIPES")
            .ok()
            .map(|v| parse_barrier_after_pipes(&v))
            .unwrap_or_default();
        if !set.is_empty() {
            tracing::info!(
                count = set.len(),
                "WINMAC_METAL_BARRIER_AFTER_PIPES: emitting targeted compute barrier after {} pipeline(s)",
                set.len()
            );
        }
        set
    })
}

/// Whether pipelines are logged with the handle the bridge names them by: with
/// `WINMAC_METAL_GPU_TIMES` (its per-pipeline times) or `WINMAC_METAL_FRAME_LEVELS=2`
/// (its per-frame pipeline counts).
fn names_handles() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("WINMAC_METAL_GPU_TIMES").is_some()
            || std::env::var("WINMAC_METAL_FRAME_LEVELS").as_deref() == Ok("2")
    })
}

/// Counts a pipeline made of kind `kind` (compute, vertex, mesh, geometry).
fn count_made(kind: usize, p: MetalPipeline) -> MetalPipeline {
    MADE[kind].fetch_add(1, Ordering::Relaxed);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_glass_requires_the_exact_pair_and_state() {
        assert!(static_glass(STATIC_GLASS_MESH, STATIC_GLASS_PIXEL, 115, 0x788843c3));
        assert!(!static_glass("other", STATIC_GLASS_PIXEL, 115, 0x788843c3));
        assert!(!static_glass(STATIC_GLASS_MESH, "other", 115, 0x788843c3));
        assert!(!static_glass(STATIC_GLASS_MESH, STATIC_GLASS_PIXEL, 114, 0x788843c3));
        assert!(!static_glass(STATIC_GLASS_MESH, STATIC_GLASS_PIXEL, 115, 0));
        assert_eq!(parse_glass_limit("0.25"), Some(0.25));
        for value in ["", "0", "-1", "NaN", "inf", "65"] {
            assert_eq!(parse_glass_limit(value), None);
        }
    }

    #[test]
    fn d3d12_render_state_values_become_metals() {
        // ZERO, ONE, SRC_ALPHA, INV_SRC_ALPHA, DEST_COLOR, BLEND_FACTOR.
        let got: Vec<u64> = [1, 2, 5, 6, 9, 14].iter().map(|&b| blend_factor(D3D12_BLEND(b))).collect();
        assert_eq!(got, [0, 1, 4, 5, 6, 11]);
        assert_eq!(blend_op(D3D12_BLEND_OP_REV_SUBTRACT), 2);
        assert_eq!(compare(D3D12_COMPARISON_FUNC_LESS_EQUAL), 3);
        assert_eq!(compare(D3D12_COMPARISON_FUNC(0)), 7);
        assert_eq!(stencil_op(D3D12_STENCIL_OP_REPLACE), 2);
        assert_eq!(write_mask(0xf), 0xf);
        assert_eq!(write_mask(1), 8, "red");
        assert_eq!(write_mask(8), 1, "alpha");
    }

    /// A pipeline is made again only where an attachment's format is not the one the pipeline names, and only for
    /// attachments that are there: R10G10B10A2 (90) drawing into R11G11B10 (92).
    #[test]
    fn a_pipeline_follows_the_formats_of_its_attachments() {
        let wanted = [90, 70, 0, 0, 0, 0, 0, 0];
        assert_eq!(retargeted(&wanted, &[90, 70, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(retargeted(&wanted, &[0; 8]), None, "no attachments open");
        assert_eq!(retargeted(&wanted, &[92, 70, 0, 0, 0, 0, 0, 0]), Some([92, 70, 0, 0, 0, 0, 0, 0]));
        // An attachment the pipeline names no target for is left to the pass.
        assert_eq!(retargeted(&wanted, &[90, 70, 53, 0, 0, 0, 0, 0]), None);
        assert_eq!(retargeted(&wanted, &[90, 92, 0, 0, 0, 0, 0, 0]), Some([90, 92, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn graphics_state_becomes_targets_depth_and_raster() {
        let mut g = GraphicsState::default();
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[0].0 = 28;
        g.targets.RTFormats[1].0 = 10;
        g.depth_format.0 = 20;
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        g.rasterizer.FrontCounterClockwise = true.into();
        let (t, d, used, r) = graphics(&g).unwrap();
        assert_eq!(t.colors[..3], [mtl::RGBA8_UNORM, mtl::RGBA16_FLOAT, 0]);
        assert_eq!((t.depth, t.stencil), (mtl::DEPTH32_FLOAT_STENCIL8, mtl::DEPTH32_FLOAT_STENCIL8));
        assert_eq!(t.topology, 3);
        assert!(used);
        assert_eq!((d.compare, d.write, d.stencil), (1, 1, 0), "less, written, no stencil");
        assert_eq!((r.cull, r.winding, r.clip), (0, 1, 0));
        // D3D12's default blend: one, zero, add, every channel.
        assert_eq!(t.blend[0], blend_word(false, [1, 0, 0], [1, 0, 0], 15));
    }

    /// Volumes binned into a grid: conservative, no target, a vertex program without an input layout. Wires (three
    /// colour targets) and anything with a target keep their own path, and so does a program whose inputs can't be read.
    #[test]
    fn only_conservative_draws_without_targets_bin_volumes() {
        let mut g = GraphicsState::default();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        let (t, ..) = graphics(&g).unwrap();
        let mut r = g.rasterizer;
        assert!(!conservative_grid(&r, &t, true, 0, Some(b"")), "not conservative");
        r.ConservativeRaster.0 = 1;
        assert!(!conservative_grid(&r, &t, true, 0, None), "no pixel program");
        assert!(!conservative_grid(&r, &t, true, 0, Some(b"")), "inputs not readable");
        assert!(volume_draw(&r, &t, true, 0));
        assert!(!volume_draw(&r, &t, false, 0), "a mesh program");
        assert!(!volume_draw(&r, &t, true, 1), "an input layout");
        for change in [
            |t: &mut RenderTargets| t.colors[2] = mtl::RGBA8_UNORM,
            |t: &mut RenderTargets| t.depth = mtl::DEPTH32_FLOAT_STENCIL8,
            |t: &mut RenderTargets| t.topology = 1,
        ] {
            let (mut other, ..) = graphics(&g).unwrap();
            change(&mut other);
            assert!(!volume_draw(&r, &other, true, 0));
        }
    }

    #[test]
    fn parse_barrier_after_pipes_trims_and_lowercases() {
        assert!(parse_barrier_after_pipes("").is_empty());
        assert!(parse_barrier_after_pipes(" , , ").is_empty());
        let set = parse_barrier_after_pipes(" D511F57AB09C0A90 , 214cae4f6e1ef745, ");
        assert_eq!(set.len(), 2);
        assert!(set.contains("d511f57ab09c0a90"));
        assert!(set.contains("214cae4f6e1ef745"));
    }
}
