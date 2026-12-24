//! mac: the plain command stream the Metal library encodes
//! (tools/macos/metal-bridge.sh, `submit`): 64-bit words, each command a
//! header word (kind in bits 0-15, its length in words, header included, in
//! bits 16-31) and its operands. One stream becomes one Metal command
//! buffer, with one bridge call.
//!
//! A dispatch's root arguments (the converter's top-level argument buffer)
//! are copied into the stream's own byte area as it is recorded; their
//! addresses are written into the commands when the stream is sealed, so
//! the area may grow while recording.

/// Command kinds; tools/macos/metal-bridge.sh has the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub(crate) enum Kind {
    /// pipeline, resource heap, sampler heap, arguments address, argument
    /// bytes, groups x y z, threads x y z.
    Dispatch = 1,
    /// Earlier writes are visible to later commands.
    Barrier = 2,
    /// source buffer, source offset, destination buffer, destination offset, bytes.
    Copy = 3,
    /// buffer, offset, bytes, byte value.
    Fill = 4,
    /// A render pass ([`Stream::pass`]).
    Pass = 5,
    EndPass = 6,
    /// pipeline, depth-stencil state (0: none).
    RenderPipeline = 7,
    /// cull, winding, fill, depth bias, slope, clamp (float bits), depth clip.
    Raster = 8,
    Viewports = 9,
    Scissors = 10,
    BlendColor = 11,
    StencilRef = 12,
    /// stage (0 vertex, 1 fragment, 2 mesh, 3 object), arguments
    /// address, bytes, resource heap, sampler heap.
    Args = 13,
    /// primitive, vertex start, vertex count, instances, base instance.
    Draw = 14,
    /// primitive, index count, index type (0 16-bit, 1 32-bit), index
    /// buffer, index offset, instances, base vertex, base instance.
    DrawIndexed = 15,
    /// groups x y z, threads per mesh group x y z.
    DrawMesh = 16,
    /// A buffer's rows into a texture region ([`Stream::upload`]).
    Upload = 17,
    /// A texture region into a buffer's rows ([`Stream::download`]).
    Download = 18,
    /// A draw through a geometry pipeline ([`Stream::draw_geometry`]).
    DrawGeometry = 19,
    /// A texture region into another texture ([`Stream::copy_texture`]).
    CopyTexture = 20,
    /// ExecuteIndirect of one argument ([`Stream::indirect`]).
    Indirect = 21,
    /// The title's vertex buffers ([`Stream::vertex_buffers`]).
    VertexBuffers = 22,
    /// Depth-twin sync between a depth/stencil texture and its compute UAV twin.
    SyncDepth = 23,
    /// `WINMAC_AMBIENT=estimate` compute pass (keep/mean/place/gather/raise/air/hold).
    Ambient = 24,
    /// Clear a UAV buffer (u32 pattern) or writable texture (2D/2DArray/3D float/uint/sint).
    ClearUav = 25,
    /// GPU-side rectangle-list vertex expansion for an indirect non-indexed draw.
    ExpandRectsIndirect = 26,
    /// A bilinear upscale of one texture into another.
    SpatialUpscale = 27,
    /// A MetalFX temporal (or spatial) upscale: colour, depth, motion, exposure, reactive mask,
    /// output, the sizes, jitter, motion-vector scale, pre-exposure and sharpness, flags.
    TemporalUpscale = 28,
    /// `WINMAC_METAL_RT`: builds a Metal bottom-level structure ([`Stream::build_bottom`]).
    BuildBottom = 29,
    /// `WINMAC_METAL_RT`: builds a Metal top-level structure of indirect instances ([`Stream::build_top`]).
    BuildTop = 30,
    /// `WINMAC_METAL_RT_VIEW`: traces the map of a top level into the bridge's view texture ([`Stream::rt_view`]).
    RtView = 31,
    /// `WINMAC_METAL_RT_DECODE`: decodes a console input format for the build that follows ([`Stream::rt_decode`]).
    RtDecode = 32,
    /// `WINMAC_METAL_RT_POSITIONS_MB`: copies a geometry's triangles' positions into the pool ([`Stream::rt_positions`]).
    RtPositions = 33,
    /// `WINMAC_METAL_RT_COPY`: copies a Metal structure into another, compacted or not ([`Stream::rt_copy`]).
    RtCopy = 34,
    /// `WINMAC_METAL_RT_COMPACT`: writes a structure's compacted size into a buffer ([`Stream::rt_size`]).
    RtSize = 35,
    /// `WINMAC_DRAIN_BEFORE`: the command buffer is committed here; with 1, the encoding thread
    /// waits until the GPU has run it ([`Stream::drain`]).
    Drain = 42,
    /// `ResolveSubresource`: a multisample texture's slice into a single-sample texture's
    /// level and slice ([`Stream::resolve`]).
    Resolve = 43,
    /// `ClearRenderTargetView` of a rectangle, drawn ([`Stream::clear_rect`]).
    ClearRect = 44,
    /// `WINMAC_WIRE_OVERLAY`: darkens an upscaled output by a wire coverage target ([`Stream::wire_resolve`]).
    WireResolve = 45,
    /// `WINMAC_RAIN_LAYER`: puts the layer of the raindrops over an upscaled output ([`Stream::rain_resolve`]).
    RainResolve = 48,
    /// `WINMAC_CONES_SMOOTH`: smooths the contact darkening right after its pass ([`Stream::smooth_cones`]).
    SmoothCones = 49,
}

/// The pass of [`Stream::rt_decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RtPass {
    /// Index format 53 as 16-bit indices: 12 bytes a pair of triangles.
    Indices = 0,
    /// Vertex format 16 as packed float3: 12 bytes a vertex.
    Positions = 1,
    /// Plain 16-bit indices (format 57) clamped to `most`: 12 bytes a pair of triangles.
    PlainIndices16 = 2,
    /// Plain 32-bit indices (format 42) clamped to `most`: 12 bytes a triangle.
    PlainIndices32 = 3,
    /// Plain Float3 vertices (format 6) sanitized to qNaN when non-finite or out of range: 12 bytes a vertex.
    Float3Positions = 4,
}

/// One geometry of a bottom level as the library reads it ([`Stream::build_bottom`]): vertex
/// buffer, offset, stride, `MTLAttributeFormat`, index buffer, offset, index type (0 none, 1
/// 16-bit, 2 32-bit), triangles, opaque, transform buffer (0: none), its offset (48 bytes,
/// row-major), the bytes the build reads of the vertex buffer from its offset, and of the
/// index buffer (the library builds a geometry whose buffer is shorter with no triangle).
pub(crate) type RtGeometry = [u64; 13];

/// Operands of a bottom level's build ahead of its geometries ([`Stream::build_bottom`]).
pub(crate) const RT_BOTTOM_HEAD: usize = 5;
/// The operands of a positions' copy ahead of its geometry's words.
pub(crate) const RT_POSITIONS_HEAD: usize = 6;
/// [`Stream::build_bottom`]'s usage bit for a refit where the structure stands (the library's `RT_REFIT`).
pub(crate) const RT_REFIT: u64 = 0x100;
/// Words of a geometry.
pub(crate) const RT_GEOMETRY: usize = 13;

/// What an indirect execution runs per record ([`Stream::indirect`]).
#[derive(Clone, Copy)]
pub(crate) enum Indirect<'a> {
    Draw { primitive: u64 },
    Indexed { primitive: u64, wide: bool, index: (Handle, u64) },
    Dispatch { pipeline: Handle, threads: [u64; 3], heaps: (Handle, Handle), arguments: &'a [u8] },
    Mesh { threads: [u64; 3] },
    Geometry { sizes: GeometrySizes, indices: Option<GeometryIndices> },
}

/// A render pass attachment: texture, mip level, array slice, load (0 load,
/// 1 clear, 2 don't care) and store (0 store, 1 don't care).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Attachment {
    pub(crate) texture: Handle,
    pub(crate) level: u16,
    pub(crate) slice: u16,
    pub(crate) load: u8,
    pub(crate) store: u8,
}

impl Attachment {
    fn place(&self) -> u64 {
        u64::from(self.level) | u64::from(self.slice) << 16
    }

    fn actions(&self) -> u64 {
        u64::from(self.load) | u64::from(self.store) << 8
    }
}

/// [`Stream::rain_resolve`]: `dst` (an upscaler's output, float or RGB9E5 packed in R32Uint, of `size`) times the alpha
/// of `layer` (what lets the picture through) plus its colour. An output pixel is at `(p + 0.5) * scale + jitter` in it.
pub(crate) struct RainResolve {
    pub(crate) layer: Handle,
    pub(crate) dst: Handle,
    pub(crate) size: [u32; 2],
    /// The upscaler's jitter (pixels of the layer).
    pub(crate) jitter: [f32; 2],
    /// The layer's size over the output's.
    pub(crate) scale: [f32; 2],
    /// The near plane and where the layer grows faint, in metres (0: nowhere), by the scene depth.
    pub(crate) near: f32,
    pub(crate) edge: f32,
    pub(crate) depth_resource_id: u64,
    /// How much of what the layer makes brighter, and of what it makes darker, counts (1: all).
    pub(crate) look: [f32; 2],
}

/// [`Stream::wire_resolve`]: what darkens `dst` (an upscaler's output, float or RGB9E5 packed in R32Uint, of
/// `size`) toward `color` (linear) by the `R16Float` `coverage` times `gain`, where the wire at `wire_depth`
/// (`R32Float`; 1 - depth unless `reversed`) is not behind the scene depth, `bias` allowed.
pub(crate) struct WireResolve {
    pub(crate) coverage: Handle,
    pub(crate) wire_depth: Handle,
    pub(crate) dst: Handle,
    pub(crate) size: [u32; 2],
    pub(crate) gain: f32,
    pub(crate) bias: f32,
    pub(crate) color: [f32; 3],
    pub(crate) reversed: bool,
    /// Where an output pixel is in the coverage, in output pixels from itself.
    pub(crate) shift: [f32; 2],
    /// Where it is in the scene depth, likewise.
    pub(crate) look: [f32; 2],
    /// Scene depth texels per output pixel.
    pub(crate) scale: [f32; 2],
    pub(crate) depth_resource_id: u64,
}

/// A Metal shader stage of a render pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub(crate) enum RenderStage {
    Vertex = 0,
    Fragment = 1,
    Mesh = 2,
    /// A geometry pipeline's vertex program (the converter's emulation).
    Object = 3,
}

/// A geometry pipeline's draw sizes (`Metal::render_pipeline`): vertices per
/// object thread group, input triangles per mesh thread group, instances of
/// the geometry program.
pub(crate) type GeometrySizes = [u64; 3];

/// A geometry draw's indices: 16-bit or 32-bit (`wide`), at a GPU address.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GeometryIndices {
    pub(crate) wide: bool,
    pub(crate) address: u64,
}

/// Two floats as one word, the first in the low half.
fn pair(a: f32, b: f32) -> u64 {
    u64::from(a.to_bits()) | u64::from(b.to_bits()) << 32
}

/// A handle the library handed out (a retained object), as it sees it.
pub(crate) type Handle = u64;

/// Where a title address resolved when the stream was recorded went in it,
/// to resolve again when it is submitted ([`Stream::resolved`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fix {
    /// `words[handle]` a buffer, `words[offset]` the byte offset in it.
    Place { handle: usize, offset: usize },
    /// `words[word]` a GPU address.
    Gpu { word: usize },
    /// The 8 bytes at byte `byte` of argument unit `unit`: a GPU address.
    Bytes { unit: usize, byte: usize },
    /// The 4 bytes at byte `byte` of argument unit `unit`: a root view's
    /// heap pair index (`pages::pair_index_of(first, id) + uav`).
    PairIndex { unit: usize, byte: usize, first: u32, uav: bool },
    /// The 4 bytes at byte `byte` of argument unit `unit`: a root view's
    /// byte offset in its wrap.
    WrapOffset { unit: usize, byte: usize },
}

/// One argument-buffer fixup collected while building a stage's arguments.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ArgFix {
    Gpu { byte: usize, va: u64, len: u64 },
    PairIndex { byte: usize, va: u64, first: u32, uav: bool },
    WrapOffset { byte: usize, va: u64 },
}

/// A title address (`va`, `len` bytes from it) and where it went.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fixup {
    pub(crate) va: u64,
    pub(crate) len: u64,
    pub(crate) fix: Fix,
}

/// A recorded stream.
#[derive(Default)]
pub(crate) struct Stream {
    words: Vec<u64>,
    /// Root-argument bytes, 16-byte aligned per dispatch.
    bytes: Vec<u128>,
    /// (word index of an argument address, its offset in `bytes` in units of 16 bytes).
    patches: Vec<(usize, usize)>,
    commands: usize,
    /// Title addresses its commands name. A title records a list once and
    /// may execute it frames on, after remapping pages behind those
    /// addresses: as on D3D12, an address means what is mapped there when
    /// the GPU runs it, so each is resolved again at submission (resolved
    /// once, a list kept GPU addresses of pages the title had given to
    /// other data: the GPU wrote into it and the title crashed, and
    /// released ones faulted the GPU).
    fixups: Vec<Fixup>,
    /// The first operand word of the last command recorded.
    last_op: usize,
    /// The argument unit the last command kept.
    last_kept: usize,
    /// Whether the most recently pushed command was a barrier (deduplicates consecutive barriers).
    last_barrier: bool,
    /// The word index of the last command when it is a held barrier ([`Stream::barrier_held`]).
    held: Option<usize>,
    /// Title memory (`[start, end)`) the dispatches recorded since the last point of order may read, and may
    /// write ([`Stream::run_touch`]). A point of order: a barrier between dispatches that stays in the
    /// stream, a render pass's start or end.
    run_reads: Vec<(u64, u64)>,
    run_writes: Vec<(u64, u64)>,
    /// Whether everything recorded since then is in them. Not so at a stream's start (streams are
    /// joined at submission with no order between them), after any other command, after a dispatch whose reach
    /// is not known, with more ranges than are kept.
    run_known: bool,
}

impl Stream {
    /// Encoded header word of a standalone `Kind::Barrier` command.
    pub(crate) const BARRIER_WORD: u64 = Kind::Barrier as u64 | (1u64 << 16);

    fn push(&mut self, kind: Kind, operands: &[u64]) {
        self.last_barrier = matches!(kind, Kind::Barrier) && operands.is_empty();
        // A held barrier with something recorded after it stays where it is.
        if let Some(at) = self.held.take()
            && self.words[at + 1] & 1 != 0
            && self.words[at + 1] & 16 != 0
        {
            self.run_clear();
        }
        match kind {
            Kind::Dispatch => {}
            Kind::Pass | Kind::EndPass => self.run_clear(),
            Kind::Barrier => {
                // One between dispatches (unscoped, or scoped from dispatches to dispatches).
                if operands.first().is_none_or(|f| f & 1 != 0 && f & 16 != 0) {
                    self.run_clear();
                }
            }
            _ => self.run_known = false,
        }
        self.last_op = self.words.len() + 1;
        let len = operands.len() as u64 + 1;
        self.words.push(kind as u64 | len << 16);
        self.words.extend_from_slice(operands);
        self.commands += 1;
    }

    pub(crate) fn spatial_upscale(&mut self, src: Handle, dst: Handle, input: [u32; 2], output: [u32; 2]) {
        self.push(Kind::SpatialUpscale, &[src, dst, input[0].into(), input[1].into(), output[0].into(), output[1].into()]);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn temporal_upscale(
        &mut self,
        color: Handle,
        depth: Handle,
        motion: Handle,
        exposure: Handle,
        reactive: Handle,
        dst: Handle,
        input: [u32; 2],
        output: [u32; 2],
        max_render: [u32; 2],
        jitter: [f32; 2],
        mv_scale: [f32; 2],
        pre_exposure: f32,
        sharpness: f32,
        camera: [f32; 4],
        flags: u64,
    ) {
        let pack_u32 = |lo: u32, hi: u32| u64::from(lo) | (u64::from(hi) << 32);
        let pack_f32 = |lo: f32, hi: f32| pack_u32(lo.to_bits(), hi.to_bits());
        self.push(
            Kind::TemporalUpscale,
            &[
                color,
                depth,
                motion,
                exposure,
                reactive,
                dst,
                pack_u32(input[0], input[1]),
                pack_u32(output[0], output[1]),
                pack_u32(max_render[0], max_render[1]),
                pack_f32(jitter[0], jitter[1]),
                pack_f32(mv_scale[0], mv_scale[1]),
                pack_f32(pre_exposure, sharpness),
                flags,
                pack_f32(camera[0], camera[1]),
                pack_f32(camera[2], camera[3]),
            ],
        );
    }

    /// Builds Metal structure `structure` as a bottom level of `geometries` (in their order: a
    /// geometry's index is its place), with `scratch` bytes of the library's scratch. A
    /// geometry's vertex buffer is operands `5 + 13 * i` and `6 + 13 * i`, its index buffer
    /// `9 + 13 * i` and `10 + 13 * i`, for [`Stream::fix_place`]. `unmapped`: the buffer a
    /// title address that is no longer mapped resolves to at submission (0: none); a
    /// geometry that names it is built with no triangle.
    pub(crate) fn build_bottom(&mut self, structure: Handle, usage: u64, scratch: u64, unmapped: Handle, geometries: &[RtGeometry]) {
        let mut o = Vec::with_capacity(RT_BOTTOM_HEAD + RT_GEOMETRY * geometries.len());
        o.extend([structure, usage, scratch, geometries.len() as u64, unmapped]);
        for g in geometries {
            o.extend_from_slice(g);
        }
        self.push(Kind::BuildBottom, &o);
    }

    /// Builds Metal structure `structure` as a top level of the indirect instance records at
    /// `instances` (buffer, offset; 72 bytes each, 3x4 transforms row-major), as many as the
    /// dword at `count` says and at most `most`.
    pub(crate) fn build_top(&mut self, structure: Handle, usage: u64, scratch: u64, instances: (Handle, u64), count: (Handle, u64), most: u64) {
        self.push(Kind::BuildTop, &[structure, usage, scratch, instances.0, instances.1, count.0, count.1, most]);
    }

    /// Decodes a console input format with a compute pass of the library's (`DECODE`
    /// and `POSITIONS`), from `source` (buffer, offset: operands 1 and 2, for
    /// [`Stream::fix_place`]) into `out` (a layer buffer, an offset on 4 bytes). `count`:
    /// triangles or vertices. `argument`: the corner swap (indices), the vertices' stride
    /// (positions). `most`: an index of it or more makes its triangle 0 0 0 (0: any index is kept).
    /// `unmapped`: as for [`Stream::build_bottom`]; such a source is read as zeros.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rt_decode(&mut self, pass: RtPass, source: (Handle, u64), out: (Handle, u64), count: u32, argument: u32, most: u32, unmapped: Handle) {
        self.push(Kind::RtDecode, &[pass as u64, source.0, source.1, out.0, out.1, u64::from(count), u64::from(argument), u64::from(most), unmapped]);
    }

    /// Copies Metal structure `from` into `to`: a clone (`to` of `from`'s size or more), or compacted
    /// (`to` of the compacted size [`Stream::rt_size`] gave, or more).
    pub(crate) fn rt_copy(&mut self, to: Handle, from: Handle, compact: bool) {
        self.push(Kind::RtCopy, &[to, from, u64::from(compact)]);
    }

    /// Writes the compacted size of `structure`, built earlier on this list or before, as a dword
    /// at `at` (a layer buffer, an offset on 4 bytes).
    pub(crate) fn rt_size(&mut self, structure: Handle, at: (Handle, u64)) {
        self.push(Kind::RtSize, &[structure, at.0, at.1]);
    }

    /// Copies the positions of the triangles of one geometry of a bottom level (`geometry`, its words as
    /// [`Stream::build_bottom`] takes them: operands [`RT_POSITIONS_HEAD`] on, for [`Stream::fix_place`]) into its
    /// copy in the positions' pool: `pool` is the pool's buffer and the copy's offset, `header` the bytes of the
    /// copy's header, `first` the geometry's first triangle in the copy, `vertices` its vertices. `unmapped`: as
    /// for [`Stream::build_bottom`]; such a source is read as zeros.
    pub(crate) fn rt_positions(&mut self, pool: (Handle, u64), header: u64, first: u64, vertices: u32, unmapped: Handle, geometry: &RtGeometry) {
        let mut o = Vec::with_capacity(RT_POSITIONS_HEAD + RT_GEOMETRY);
        o.extend([pool.0, pool.1, header, first, u64::from(vertices), unmapped]);
        o.extend_from_slice(geometry);
        self.push(Kind::RtPositions, &o);
    }

    /// Traces top level `top` straight down into the library's view texture of `size` texels:
    /// `view` is the centre's x and y, half the square's side, the z the rays start at, and the
    /// z range the colours' brightness runs over. `counts` (buffer, offset) gets two dwords
    /// added to: the rays that hit, and the sum of the hit instances' user IDs.
    pub(crate) fn rt_view(&mut self, top: Handle, counts: Option<(Handle, u64)>, size: [u32; 2], view: [f32; 6]) {
        let (buffer, offset) = counts.unwrap_or((0, 0));
        self.push(
            Kind::RtView,
            &[
                top,
                buffer,
                offset,
                u64::from(size[0]) | u64::from(size[1]) << 32,
                pair(view[0], view[1]),
                pair(view[2], view[3]),
                pair(view[4], view[5]),
            ],
        );
    }

    /// Copies `arguments` into the stream's bytes; their place, for a patch.
    fn keep(&mut self, arguments: &[u8]) -> usize {
        let at = self.bytes.len();
        self.last_kept = at;
        let units = arguments.len().div_ceil(16);
        self.bytes.reserve(units);
        // SAFETY: reserve provides units * 16 spare bytes. The copy and
        // zero padding initialize all of them before set_len. The source
        // cannot alias this exclusively borrowed vector, and every bit
        // pattern is valid for u128.
        unsafe {
            let dst = self.bytes.spare_capacity_mut().as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(arguments.as_ptr(), dst, arguments.len());
            let padding = units * 16 - arguments.len();
            if padding != 0 {
                dst.add(arguments.len()).write_bytes(0, padding);
            }
            self.bytes.set_len(at + units);
        }
        at
    }

    /// A compute dispatch of `pipeline` (its thread-group size `threads`)
    /// with the heaps bound at buffers 0 and 1 and `arguments` at 2.
    pub(crate) fn dispatch(
        &mut self,
        pipeline: Handle,
        threads: [u64; 3],
        heaps: (Handle, Handle),
        arguments: &[u8],
        groups: [u32; 3],
    ) {
        let at = self.keep(arguments);
        self.patches.push((self.words.len() + 4, at));
        self.push(
            Kind::Dispatch,
            &[
                pipeline,
                heaps.0,
                heaps.1,
                0,
                arguments.len() as u64,
                u64::from(groups[0]),
                u64::from(groups[1]),
                u64::from(groups[2]),
                threads[0],
                threads[1],
                threads[2],
            ],
        );
    }

    #[track_caller]
    pub(crate) fn barrier(&mut self) {
        if !self.last_barrier {
            barrier_census(std::panic::Location::caller(), None);
            self.push(Kind::Barrier, &[]);
        }
    }

    /// Stage- and visibility-scoped barrier (2-word `K_BARRIER`):
    /// bits 0..3 = before stages (1=dispatch, 2=blit, 4=accel, 8=render),
    /// bits 4..7 = after stages, bit 8 = device cache visibility (1=Device, 0=None).
    #[track_caller]
    pub(crate) fn barrier_scoped(&mut self, flags: u64) {
        if !self.last_barrier {
            barrier_census(std::panic::Location::caller(), Some(flags));
            self.push(Kind::Barrier, &[flags]);
        }
    }

    /// A scoped barrier ([`Stream::barrier_scoped`]) that is held while it is the last command: one the
    /// recorder may take out again ([`Stream::take_held_barrier`]) for a command that does not need it to go
    /// first, and put back after that command. Any other command recorded after it leaves it where it is.
    pub(crate) fn barrier_held(&mut self, flags: u64) {
        if let Some(at) = self.held {
            // The one held also covers these stages and this visibility.
            self.words[at + 1] |= flags;
            return;
        }
        // Recorded as [`Stream::push`] does, without ending the run: it may be taken out again.
        let at = self.words.len();
        self.last_barrier = false;
        self.last_op = at + 1;
        self.words.push(Kind::Barrier as u64 | 2 << 16);
        self.words.push(flags);
        self.commands += 1;
        self.held = Some(at);
    }

    fn run_clear(&mut self) {
        self.run_reads.clear();
        self.run_writes.clear();
        self.run_known = true;
    }

    /// The dispatch just recorded may read `reads` and write `writes` of title memory.
    pub(crate) fn run_touch(&mut self, reads: &[(u64, u64)], writes: &[(u64, u64)]) {
        for (kept, new) in [(&mut self.run_reads, reads), (&mut self.run_writes, writes)] {
            for r in new {
                if !kept.contains(r) {
                    kept.push(*r);
                }
            }
        }
        if self.run_reads.len() + self.run_writes.len() > 1024 {
            self.run_known = false;
        }
    }

    /// The dispatch just recorded may touch memory that cannot be told.
    pub(crate) fn run_poison(&mut self) {
        self.run_known = false;
    }

    /// Whether a dispatch that may read `reads` and write `writes` has to come after something recorded since
    /// the last point of order: it writes what one of them may read or write, or reads what one may write, or
    /// what they touched is not all known.
    pub(crate) fn run_conflicts(&self, reads: &[(u64, u64)], writes: &[(u64, u64)]) -> bool {
        let hit = |these: &[(u64, u64)], those: &[(u64, u64)]| these.iter().any(|&(s, e)| those.iter().any(|&(a, b)| s < b && a < e));
        !self.run_known || hit(writes, &self.run_reads) || hit(writes, &self.run_writes) || hit(reads, &self.run_writes)
    }

    /// A diagnostic of [`Stream::run_conflicts`]: 0 not all known, 1 with a range of `span` bytes (a root
    /// view), 2 a write of what was written, 3 a read of what was written, 4 a write of what was read; 5 none.
    pub(crate) fn run_conflict_why(&self, reads: &[(u64, u64)], writes: &[(u64, u64)], span: u64) -> usize {
        if !self.run_known {
            return 0;
        }
        let hit = |these: &[(u64, u64)], those: &[(u64, u64)]| -> Option<bool> {
            let mut found = None;
            for &(s, e) in these {
                for &(a, b) in those {
                    if s < b && a < e {
                        let root = e - s == span || b - a == span;
                        if !root {
                            return Some(false);
                        }
                        found = Some(true);
                    }
                }
            }
            found
        };
        let (ww, rw, wr) = (hit(writes, &self.run_writes), hit(reads, &self.run_writes), hit(writes, &self.run_reads));
        if ww == Some(false) {
            2
        } else if rw == Some(false) {
            3
        } else if wr == Some(false) {
            4
        } else if ww.is_some() || rw.is_some() || wr.is_some() {
            1
        } else {
            5
        }
    }

    /// Whether the last command is a held barrier.
    pub(crate) fn holds_barrier(&self) -> bool {
        self.held.is_some()
    }

    /// Takes the held barrier out of the stream: its scope, to give [`Stream::barrier_held`] after the command
    /// that goes ahead of it. `None`: the last command is no held barrier.
    pub(crate) fn take_held_barrier(&mut self) -> Option<u64> {
        let at = self.held.take()?;
        debug_assert_eq!(at + 2, self.words.len());
        let flags = self.words[at + 1];
        self.words.truncate(at);
        self.commands -= 1;
        Some(flags)
    }

    pub(crate) fn copy(&mut self, from: (Handle, u64), to: (Handle, u64), bytes: u64) {
        self.push(Kind::Copy, &[from.0, from.1, to.0, to.1, bytes]);
    }

    /// ExecuteIndirect of one argument: `records` records `stride` bytes
    /// apart at `at` (buffer, offset), or as many of them as the count word
    /// at `count` says; the library clamps them on the GPU before they run
    /// (`widest`: the most groups in x a dispatch runs).
    pub(crate) fn indirect(
        &mut self,
        what: Indirect<'_>,
        at: (Handle, u64),
        stride: u32,
        records: u32,
        count: Option<(Handle, u64)>,
        widest: u32,
    ) {
        let (kind, rest) = match what {
            Indirect::Draw { primitive } => (0, [primitive, 0, 0, 0, 0, 0, 0, 0]),
            Indirect::Indexed { primitive, wide, index } => (1, [primitive, u64::from(wide), index.0, index.1, 0, 0, 0, 0]),
            Indirect::Dispatch { pipeline, threads, heaps, arguments } => {
                let keep = self.keep(arguments);
                // The arguments' address: operand 11, after the header.
                self.patches.push((self.words.len() + 12, keep));
                (2, [pipeline, heaps.0, heaps.1, 0, arguments.len() as u64, threads[0], threads[1], threads[2]])
            }
            Indirect::Mesh { threads } => (3, [threads[0], threads[1], threads[2], 0, 0, 0, 0, 0]),
            Indirect::Geometry { sizes, indices } => match indices {
                None => (4, [sizes[0], sizes[1], sizes[2], 0, 0, 0, 0, 0]),
                Some(i) => (5, [sizes[0], sizes[1], sizes[2], if i.wide { 2 } else { 1 }, i.address, 0, 0, 0]),
            },
        };
        let (count, count_at) = count.unwrap_or((0, 0));
        let words = [
            kind,
            at.0,
            at.1,
            u64::from(stride),
            u64::from(records),
            count,
            count_at,
            u64::from(widest),
            rest[0],
            rest[1],
            rest[2],
            rest[3],
            rest[4],
            rest[5],
            rest[6],
            rest[7],
        ];
        self.push(Kind::Indirect, &words);
    }

    /// Binds vertex buffers for a pipeline with an input layout: per title
    /// slot, the buffer, offset and stride.
    pub(crate) fn vertex_buffers(&mut self, buffers: &[(u32, Handle, u64, u32)]) {
        let mut words = [0u64; 1 + 4 * 16];
        let n = buffers.len().min(16);
        words[0] = n as u64;
        for (i, &(slot, handle, offset, stride)) in buffers[..n].iter().enumerate() {
            let base = 1 + 4 * i;
            words[base] = u64::from(slot);
            words[base + 1] = handle;
            words[base + 2] = offset;
            words[base + 3] = u64::from(stride);
        }
        self.push(Kind::VertexBuffers, &words[..1 + 4 * n]);
    }

    /// Copies `size` texels of `from` (texture, level, slice) at `origin`
    /// into `to` (texture, level, slice) at `at`; same pixel format.
    pub(crate) fn copy_texture(&mut self, from: (Handle, u32, u32), origin: [u32; 3], size: [u32; 3], to: (Handle, u32, u32), at: [u32; 3]) {
        let w = |v: u32| u64::from(v);
        self.push(
            Kind::CopyTexture,
            &[
                from.0,
                w(from.2),
                w(from.1),
                w(origin[0]),
                w(origin[1]),
                w(origin[2]),
                w(size[0]),
                w(size[1]),
                w(size[2]),
                to.0,
                w(to.2),
                w(to.1),
                w(at[0]),
                w(at[1]),
                w(at[2]),
            ],
        );
    }

    pub(crate) fn fill(&mut self, buffer: Handle, offset: u64, bytes: u64, value: u8) {
        self.push(Kind::Fill, &[buffer, offset, bytes, u64::from(value)]);
    }

    /// Begins a render pass on up to 8 colour targets (their clear colours
    /// beside them), a depth and a stencil target; `size` and `samples` (and
    /// `layers`) matter when it has no target.
    pub(crate) fn pass(
        &mut self,
        colors: &[(Attachment, [f32; 4])],
        depth: Option<(Attachment, f32)>,
        stencil: Option<(Attachment, u8)>,
        size: (u32, u32),
        samples: u32,
        layers: u32,
    ) {
        let mut o = [0u64; 52];
        for (i, (a, c)) in colors.iter().take(8).enumerate() {
            o[5 * i..5 * i + 5].copy_from_slice(&[a.texture, a.place(), a.actions(), pair(c[0], c[1]), pair(c[2], c[3])]);
        }
        if let Some((a, clear)) = depth {
            o[40..44].copy_from_slice(&[a.texture, a.place(), a.actions(), u64::from(clear.to_bits())]);
        }
        if let Some((a, clear)) = stencil {
            o[44..48].copy_from_slice(&[a.texture, a.place(), a.actions(), u64::from(clear)]);
        }
        o[48..52].copy_from_slice(&[u64::from(size.0), u64::from(size.1), u64::from(samples), u64::from(layers)]);
        self.push(Kind::Pass, &o);
    }

    pub(crate) fn end_pass(&mut self) {
        self.push(Kind::EndPass, &[]);
    }

    /// Ends a pass whose programs may have written title memory (buffers, unordered access views): what they wrote
    /// is made visible at its other GPU addresses for the compute work behind it.
    pub(crate) fn end_pass_written(&mut self) {
        self.push(Kind::EndPass, &[1]);
    }

    pub(crate) fn render_pipeline(&mut self, pipeline: Handle, depth_stencil: Handle) {
        self.push(Kind::RenderPipeline, &[pipeline, depth_stencil]);
    }

    /// Cull (`MTLCullMode`), winding (`MTLWinding`), fill
    /// (`MTLTriangleFillMode`), depth bias, slope and clamp, depth clip
    /// (`MTLDepthClipMode`).
    pub(crate) fn raster(&mut self, cull: u64, winding: u64, fill: u64, bias: [f32; 3], clip: u64) {
        let b = bias.map(|f| u64::from(f.to_bits()));
        self.push(Kind::Raster, &[cull, winding, fill, b[0], b[1], b[2], clip]);
    }

    /// Viewports: x, y, width, height, near, far each.
    pub(crate) fn viewports(&mut self, viewports: &[[f32; 6]]) {
        let mut o = vec![viewports.len() as u64];
        for v in viewports {
            o.extend([pair(v[0], v[1]), pair(v[2], v[3]), pair(v[4], v[5])]);
        }
        self.push(Kind::Viewports, &o);
    }

    /// Scissor rectangles: x, y, width, height each.
    pub(crate) fn scissors(&mut self, rects: &[[u32; 4]]) {
        let mut o = vec![rects.len() as u64];
        for r in rects {
            o.extend([u64::from(r[0]) | u64::from(r[1]) << 32, u64::from(r[2]) | u64::from(r[3]) << 32]);
        }
        self.push(Kind::Scissors, &o);
    }

    pub(crate) fn blend_color(&mut self, c: [f32; 4]) {
        self.push(Kind::BlendColor, &[pair(c[0], c[1]), pair(c[2], c[3])]);
    }

    pub(crate) fn stencil_ref(&mut self, front: u32, back: u32) {
        self.push(Kind::StencilRef, &[u64::from(front), u64::from(back)]);
    }

    /// Commits the command buffer here ([`Kind::Drain`]); `wait`: and waits for the GPU to run it.
    pub(crate) fn drain(&mut self, wait: bool) {
        self.push(Kind::Drain, &[u64::from(wait)]);
    }

    /// Resolves multisample texture `from` (texture, level, slice) into single-sample `to`
    /// (texture, level, slice) of the same colour pixel format.
    pub(crate) fn resolve(&mut self, from: (Handle, u32, u32), to: (Handle, u32, u32)) {
        let w = |v: u32| u64::from(v);
        self.push(Kind::Resolve, &[from.0, w(from.2), w(from.1), to.0, w(to.2), w(to.1)]);
    }

    /// Clears rectangle `rect` (x, y, width, height) of `place` (level, first slice, slices) of render
    /// target `target` to `values` by drawing them, for a target no compute clear can write. `kind`: 0
    /// `values` are float bits, 1 unsigned, 2 signed, as the target's format is. Outside a render pass.
    pub(crate) fn clear_rect(&mut self, target: Handle, place: (u32, u32, u32), kind: u64, rect: [u32; 4], values: [u32; 4]) {
        let pair = |a: u32, b: u32| u64::from(a) | u64::from(b) << 32;
        self.push(
            Kind::ClearRect,
            &[
                target,
                u64::from(place.1),
                u64::from(place.0),
                u64::from(place.2),
                kind,
                pair(rect[0], rect[1]),
                pair(rect[2], rect[3]),
                pair(values[0], values[1]),
                pair(values[2], values[3]),
            ],
        );
    }

    /// `WINMAC_WIRE_OVERLAY`: darkens an upscaler's output by a wire coverage target ([`WireResolve`]).
    /// Outside a render pass.
    pub(crate) fn wire_resolve(&mut self, r: &WireResolve) {
        self.push(
            Kind::WireResolve,
            &[
                r.coverage,
                r.wire_depth,
                r.dst,
                u64::from(r.size[0]) | u64::from(r.size[1]) << 32,
                pair(r.gain, r.bias),
                pair(r.color[0], r.color[1]),
                u64::from(r.color[2].to_bits()) | u64::from(r.reversed) << 32,
                pair(r.shift[0], r.shift[1]),
                pair(r.scale[0], r.scale[1]),
                r.depth_resource_id,
                pair(r.look[0], r.look[1]),
            ],
        );
    }

    /// `WINMAC_RAIN_LAYER`: puts the layer of the raindrops over an upscaler's output ([`RainResolve`]). Outside a render pass.
    pub(crate) fn rain_resolve(&mut self, r: &RainResolve) {
        let size = u64::from(r.size[0]) | u64::from(r.size[1]) << 32;
        self.push(Kind::RainResolve, &[r.layer, r.dst, size, pair(r.jitter[0], r.jitter[1]), pair(r.scale[0], r.scale[1]), pair(r.near, r.edge), r.depth_resource_id, pair(r.look[0], r.look[1])]);
    }

    /// `WINMAC_CONES_SMOOTH`: smooths `cones` over neighbours whose `depth` lies on one plane with a pixel's, to
    /// `tolerance` of it, in twice `rounds` steps of 3 x 3; `swap`: 8 s in 16 only. Outside a render pass.
    pub(crate) fn smooth_cones(&mut self, cones: Handle, depth: Handle, size: [u32; 2], tolerance: f32, rounds: u32, swap: bool) {
        self.push(
            Kind::SmoothCones,
            &[
                cones,
                depth,
                u64::from(size[0]) | u64::from(size[1]) << 32,
                u64::from(tolerance.to_bits()) | u64::from(rounds) << 32,
                u64::from(swap),
            ],
        );
    }

    /// `other`'s commands after this stream's, with its argument bytes and title-address fixups.
    pub(crate) fn append(&mut self, other: &Stream) {
        if other.commands == 0 {
            return;
        }
        let (w, u) = (self.words.len(), self.bytes.len());
        self.words.extend_from_slice(&other.words);
        self.bytes.extend_from_slice(&other.bytes);
        self.patches.extend(other.patches.iter().map(|&(word, at)| (word + w, at + u)));
        self.fixups.extend(other.fixups.iter().map(|f| Fixup {
            fix: match f.fix {
                Fix::Place { handle, offset } => Fix::Place { handle: handle + w, offset: offset + w },
                Fix::Gpu { word } => Fix::Gpu { word: word + w },
                Fix::Bytes { unit, byte } => Fix::Bytes { unit: unit + u, byte },
                Fix::PairIndex { unit, byte, first, uav } => Fix::PairIndex { unit: unit + u, byte, first, uav },
                Fix::WrapOffset { unit, byte } => Fix::WrapOffset { unit: unit + u, byte },
            },
            ..*f
        }));
        self.commands += other.commands;
        self.last_op = other.last_op + w;
        self.last_kept = other.last_kept + u;
        self.last_barrier = other.last_barrier;
        self.held = None;
        self.run_known = false;
    }

    /// One stage's root arguments (at buffer 2) and heaps (at 0 and 1).
    pub(crate) fn args(&mut self, stage: RenderStage, heaps: (Handle, Handle), arguments: &[u8]) {
        let at = self.keep(arguments);
        self.patches.push((self.words.len() + 2, at));
        self.push(Kind::Args, &[stage as u64, 0, arguments.len() as u64, heaps.0, heaps.1]);
    }

    /// Non-indexed draw: `MTLPrimitiveType`, first vertex, vertices,
    /// instances, first instance.
    pub(crate) fn draw(&mut self, primitive: u64, start: u32, count: u32, instances: u32, base_instance: u32) {
        self.push(
            Kind::Draw,
            &[primitive, u64::from(start), u64::from(count), u64::from(instances), u64::from(base_instance)],
        );
    }

    /// Indexed draw from `index` (buffer, byte offset), 32-bit indices when
    /// `wide`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_indexed(
        &mut self,
        primitive: u64,
        count: u32,
        wide: bool,
        index: (Handle, u64),
        instances: u32,
        base_vertex: i32,
        base_instance: u32,
    ) {
        self.push(
            Kind::DrawIndexed,
            &[
                primitive,
                u64::from(count),
                u64::from(wide),
                index.0,
                index.1,
                u64::from(instances),
                base_vertex as i64 as u64,
                u64::from(base_instance),
            ],
        );
    }

    /// Mesh thread groups, each of `threads` (the program's group size).
    /// A triangle-list draw through a geometry pipeline with `sizes`:
    /// `count` vertices (or indices) per instance from `first`; indexed
    /// draws add `base_vertex`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_geometry(
        &mut self,
        sizes: GeometrySizes,
        indices: Option<GeometryIndices>,
        count: u32,
        instances: u32,
        first: u32,
        base_vertex: i32,
        base_instance: u32,
    ) {
        let (kind, address) = indices.map_or((0, 0), |i| (if i.wide { 2 } else { 1 }, i.address));
        self.push(
            Kind::DrawGeometry,
            &[
                kind,
                address,
                u64::from(count),
                u64::from(instances),
                u64::from(first),
                base_vertex as i64 as u64,
                u64::from(base_instance),
                sizes[0],
                sizes[1],
                sizes[2],
            ],
        );
    }

    pub(crate) fn draw_mesh(&mut self, groups: [u32; 3], threads: [u64; 3]) {
        self.push(
            Kind::DrawMesh,
            &[u64::from(groups[0]), u64::from(groups[1]), u64::from(groups[2]), threads[0], threads[1], threads[2]],
        );
    }

    /// Converts/copies between a 2D depth/stencil view and its compute-writable twin.
    /// `mode`: 0 u16->depth, 1 depth->u16, 2 u32->depth, 3 depth->u32, 4 u8->stencil, 5 stencil->u8.
    pub(crate) fn sync_depth(&mut self, mode: u64, src: Handle, dst: Handle, width: u32, height: u32) {
        self.push(Kind::SyncDepth, &[mode, src, dst, u64::from(width), u64::from(height)]);
    }

    /// Dispatches one `WINMAC_AMBIENT=estimate` pass (`pass`: 0 keep, 1 mean,
    /// 2 place, 3 gather, 4 raise, 5 air, 6 hold) with constants bytes copied into
    /// the stream.
    pub(crate) fn ambient(&mut self, pass: u64, uav: Handle, srv: Handle, sky: Handle, groups: [u32; 3], constants: &[u8]) {
        let at = self.keep(constants);
        // Header + pass(1) + uav(2) + srv(3) + sky(4) + gx(5) + gy(6) + gz(7) + const_ptr(8) + const_len(9)
        self.patches.push((self.words.len() + 8, at));
        self.push(
            Kind::Ambient,
            &[
                pass,
                uav,
                srv,
                sky,
                u64::from(groups[0]),
                u64::from(groups[1]),
                u64::from(groups[2]),
                0,
                constants.len() as u64,
            ],
        );
    }

    /// Clears a UAV buffer (`mode == 0`) or writable texture view (`mode 1..=9`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clear_uav(&mut self, mode: u64, handle: Handle, p2: u64, p3: u64, p4: u64, values: [u32; 4]) {
        self.push(
            Kind::ClearUav,
            &[
                mode,
                handle,
                p2,
                p3,
                p4,
                u64::from(values[0]) | (u64::from(values[1]) << 32),
                u64::from(values[2]) | (u64::from(values[3]) << 32),
            ],
        );
    }

    /// Schedules GPU-side rectangle-list vertex expansion before the open pass
    /// for the immediately following indirect draw (indexed or non-indexed), and
    /// binds the expanded vertex buffer at `slot` during the pass.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn expand_rects_indirect(
        &mut self,
        slot: u32,
        src_buf: Handle,
        src_off: u64,
        stride: u32,
        src_verts: u32,
        max_rects: u32,
        index: Option<(Handle, u64, bool)>,
        elems: &[u64],
    ) {
        let n = elems.len().min(16);
        let mut words = [0u64; 8 + 16];
        let (idx_buf, idx_off, flags) = match index {
            Some((h, off, wide)) => (h, off, (1u64 << 33) | (u64::from(wide) << 32)),
            None => (0, 0, 0),
        };
        words[0] = u64::from(slot) | flags;
        words[1] = src_buf;
        words[2] = src_off;
        words[3] = u64::from(stride) | (u64::from(src_verts) << 32);
        words[4] = u64::from(max_rects);
        words[5] = n as u64;
        words[6] = idx_buf;
        words[7] = idx_off;
        words[8..8 + n].copy_from_slice(&elems[..n]);
        self.push(Kind::ExpandRectsIndirect, &words[..8 + n]);
    }

    /// Copies rows from `buffer` at `offset` (`row` bytes apart, `image`
    /// bytes per depth slice) into `size` texels of `texture`'s level and
    /// slice at `origin`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload(
        &mut self,
        buffer: Handle,
        offset: u64,
        row: u64,
        image: u64,
        texture: Handle,
        level: u32,
        slice: u32,
        origin: [u32; 3],
        size: [u32; 3],
    ) {
        let o = origin.map(u64::from);
        let n = size.map(u64::from);
        self.push(
            Kind::Upload,
            &[buffer, offset, row, image, texture, u64::from(level), u64::from(slice), o[0], o[1], o[2], n[0], n[1], n[2]],
        );
    }

    /// Copies `size` texels of `texture`'s level and slice at `origin` into
    /// `buffer` at `offset`, `row` bytes apart (`image` per depth slice).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn download(
        &mut self,
        texture: Handle,
        level: u32,
        slice: u32,
        origin: [u32; 3],
        size: [u32; 3],
        buffer: Handle,
        offset: u64,
        row: u64,
        image: u64,
    ) {
        let o = origin.map(u64::from);
        let n = size.map(u64::from);
        self.push(
            Kind::Download,
            &[texture, u64::from(level), u64::from(slice), o[0], o[1], o[2], n[0], n[1], n[2], buffer, offset, row, image],
        );
    }

    /// Commands recorded.
    #[cfg(test)]
    pub(crate) fn commands(&self) -> usize {
        self.commands
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.commands == 0
    }

    /// The last command's operands `handle` and `offset` (a buffer and an
    /// offset in it) hold where title address `va` (`len` bytes) is.
    pub(crate) fn fix_place(&mut self, handle: usize, offset: usize, va: u64, len: u64) {
        let fix = Fix::Place { handle: self.last_op + handle, offset: self.last_op + offset };
        self.fixups.push(Fixup { va, len, fix });
    }

    /// The last command's operand `operand` holds title address `va`'s GPU
    /// address.
    pub(crate) fn fix_gpu(&mut self, operand: usize, va: u64, len: u64) {
        self.fixups.push(Fixup { va, len, fix: Fix::Gpu { word: self.last_op + operand } });
    }

    /// The last command's argument bytes hold these title-address fixups.
    pub(crate) fn fix_bytes(&mut self, fixes: &[ArgFix]) {
        let unit = self.last_kept;
        for &f in fixes {
            let (va, len, fix) = match f {
                ArgFix::Gpu { byte, va, len } => (va, len, Fix::Bytes { unit, byte }),
                ArgFix::PairIndex { byte, va, first, uav } => (va, 1, Fix::PairIndex { unit, byte, first, uav }),
                ArgFix::WrapOffset { byte, va } => (va, 1, Fix::WrapOffset { unit, byte }),
            };
            self.fixups.push(Fixup { va, len, fix });
        }
    }

    /// The stream as it runs now: when a title address it names resolves
    /// elsewhere than recorded (`resolve`: `(va, len, root_view)` -> buffer,
    /// buffer offset, offset within its wrap/span, GPU address, and page-table
    /// pair id), its words and argument bytes with every one written in, the
    /// argument addresses sealed to those bytes; `None` when nothing moved.
    /// Valid while the returned bytes live.
    pub(crate) fn resolved(&self, resolve: impl Fn(u64, u64, bool) -> (Handle, u64, u64, u64, Option<u32>)) -> Option<(Vec<u64>, Vec<u128>)> {
        if self.fixups.is_empty() {
            return None;
        }
        let read_u64 = |bytes: &[u128], unit: usize, byte: usize| -> u64 {
            // SAFETY: inside the unit run the command kept (8 bytes at a
            // root parameter's offset).
            unsafe { bytes.as_ptr().cast::<u8>().add(unit * 16 + byte).cast::<u64>().read_unaligned() }
        };
        let read_u32 = |bytes: &[u128], unit: usize, byte: usize| -> u32 {
            // SAFETY: inside the unit run the command kept (4 bytes at a
            // root constant's offset).
            unsafe { bytes.as_ptr().cast::<u8>().add(unit * 16 + byte).cast::<u32>().read_unaligned() }
        };
        let mut last_root: Option<(u64, (Handle, u64, u64, u64, Option<u32>))> = None;
        let now: Vec<(Handle, u64, u64, u64, Option<u32>)> = self
            .fixups
            .iter()
            .map(|f| {
                if matches!(f.fix, Fix::PairIndex { .. } | Fix::WrapOffset { .. }) {
                    if let Some((va, res)) = last_root
                        && va == f.va
                    {
                        return res;
                    }
                    let res = resolve(f.va, f.len, true);
                    last_root = Some((f.va, res));
                    res
                } else {
                    resolve(f.va, f.len, false)
                }
            })
            .collect();
        let moved = self.fixups.iter().zip(&now).any(|(f, &(handle, offset, wrap_offset, gpu, id))| match f.fix {
            Fix::Place { handle: h, offset: o } => self.words[h] != handle || self.words[o] != offset,
            Fix::Gpu { word } => self.words[word] != gpu,
            Fix::Bytes { unit, byte } => read_u64(&self.bytes, unit, byte) != gpu,
            Fix::PairIndex { unit, byte, first, uav } => {
                read_u32(&self.bytes, unit, byte) != super::pages::pair_index_of(first, id) + u32::from(uav)
            }
            Fix::WrapOffset { unit, byte } => read_u32(&self.bytes, unit, byte) != wrap_offset as u32,
        });
        if !moved {
            return None;
        }
        let (mut words, mut bytes) = (self.words.clone(), self.bytes.clone());
        for (f, &(handle, offset, wrap_offset, gpu, id)) in self.fixups.iter().zip(&now) {
            match f.fix {
                Fix::Place { handle: h, offset: o } => (words[h], words[o]) = (handle, offset),
                Fix::Gpu { word } => words[word] = gpu,
                // SAFETY: as in `read_u64`.
                Fix::Bytes { unit, byte } => unsafe {
                    bytes.as_mut_ptr().cast::<u8>().add(unit * 16 + byte).cast::<u64>().write_unaligned(gpu);
                },
                // SAFETY: as in `read_u32`.
                Fix::PairIndex { unit, byte, first, uav } => unsafe {
                    let value = super::pages::pair_index_of(first, id) + u32::from(uav);
                    bytes.as_mut_ptr().cast::<u8>().add(unit * 16 + byte).cast::<u32>().write_unaligned(value);
                },
                // SAFETY: as in `read_u32`.
                Fix::WrapOffset { unit, byte } => unsafe {
                    bytes.as_mut_ptr().cast::<u8>().add(unit * 16 + byte).cast::<u32>().write_unaligned(wrap_offset as u32);
                },
            }
        }
        let base = bytes.as_ptr() as u64;
        for &(word, at) in &self.patches {
            words[word] = base + at as u64 * 16;
        }
        Some((words, bytes))
    }

    /// The words as they are: sealed once [`Stream::sealed`] ran and nothing
    /// was recorded since.
    pub(crate) fn words(&self) -> &[u64] {
        &self.words
    }

    /// The words, with the argument addresses written in: valid while
    /// `self` lives unchanged (its buffers do not move when it does).
    pub(crate) fn sealed(&mut self) -> &[u64] {
        let base = self.bytes.as_ptr() as u64;
        for &(word, at) in &self.patches {
            self.words[word] = base + at as u64 * 16;
        }
        &self.words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_copies_clear_only_padding_and_preserve_earlier_blocks() {
        let mut stream = Stream::default();
        // Reuse nonzero capacity so missing padding writes cannot pass by chance.
        stream.bytes.resize(64, u128::MAX);
        stream.bytes.clear();
        let mut expected = Vec::new();
        for len in (0..=65).chain([127, 128, 129, 4095, 4096, 4097, 0]) {
            let args: Vec<u8> = (0..len).map(|i| (i + len) as u8).collect();
            let at = stream.keep(&args);
            assert_eq!(at, expected.len());
            assert_eq!(stream.last_kept, at);
            for chunk in args.chunks(16) {
                let mut block = [0; 16];
                block[..chunk.len()].copy_from_slice(chunk);
                expected.push(u128::from_ne_bytes(block));
            }
            assert_eq!(stream.bytes, expected);
        }
    }

    #[test]
    fn title_addresses_resolve_again_at_submission() {
        let mut s = Stream::default();
        s.copy((7, 0x10), (8, 0x20), 32);
        s.fix_place(0, 1, 0x1000, 32);
        s.fix_place(2, 3, 0x2000, 32);
        let mut args = [0u8; 24];
        args[8..16].copy_from_slice(&0xaaaa_0000u64.to_le_bytes());
        s.dispatch(9, [64, 1, 1], (3, 4), &args, [1, 1, 1]);
        s.fix_bytes(&[ArgFix::Gpu { byte: 8, va: 0x3000, len: 4 }]);
        // Where they were recorded: nothing to patch.
        let same = |va: u64, _len: u64, _root: bool| match va {
            0x1000 => (7, 0x10, 0x10, 0, None),
            0x2000 => (8, 0x20, 0x20, 0, None),
            _ => (0, 0, 0, 0xaaaa_0000, None),
        };
        assert!(s.resolved(same).is_none());
        // The destination remapped: its place and the root view move.
        let moved = |va: u64, _len: u64, _root: bool| match va {
            0x1000 => (7, 0x10, 0x10, 0, None),
            0x2000 => (11, 0x40, 0x40, 0, None),
            _ => (0, 0, 0, 0xbbbb_0000, None),
        };
        let (words, bytes) = s.resolved(moved).expect("patched");
        assert_eq!(&words[1..5], &[7, 0x10, 11, 0x40], "the copy's destination");
        // The dispatch's argument address points into the patched bytes.
        let dispatch = 6;
        assert_eq!(words[dispatch + 4], bytes.as_ptr() as u64);
        // SAFETY: the first unit's 8 bytes at byte 8.
        let gpu = unsafe { bytes.as_ptr().cast::<u8>().add(8).cast::<u64>().read_unaligned() };
        assert_eq!(gpu, 0xbbbb_0000, "the root view's GPU address");
    }

    #[test]
    fn root_view_pair_and_offset_resolve_again_at_submission() {
        let mut s = Stream::default();
        let mut args = [0u8; 16];
        // Pair index for id=5 (first=100, uav=true -> 100 + 2*5 + 1 = 111) and offset 0x40.
        args[0..4].copy_from_slice(&111u32.to_le_bytes());
        args[4..8].copy_from_slice(&0x40u32.to_le_bytes());
        s.dispatch(9, [64, 1, 1], (3, 4), &args, [1, 1, 1]);
        s.fix_bytes(&[
            ArgFix::PairIndex { byte: 0, va: 0x4000, first: 100, uav: true },
            ArgFix::WrapOffset { byte: 4, va: 0x4000 },
        ]);
        assert!(s.resolved(|_, _, root| { assert!(root); (1, 0x10040, 0x40, 0, Some(5)) }).is_none());
        let (_, bytes) = s.resolved(|_, _, root| { assert!(root); (2, 0x20080, 0x80, 0, Some(9)) }).expect("patched");
        // SAFETY: the first unit's two dwords at bytes 0 and 4.
        let pair = unsafe { bytes.as_ptr().cast::<u32>().read_unaligned() };
        let offset = unsafe { bytes.as_ptr().cast::<u32>().add(1).read_unaligned() };
        assert_eq!((pair, offset), (119, 0x80));
    }

    #[test]
    fn commands_are_framed_and_argument_addresses_sealed_in() {
        let mut s = Stream::default();
        s.fill(7, 64, 128, 0xab);
        s.dispatch(9, [64, 1, 1], (3, 4), &[1u8; 20], [2, 1, 1]);
        s.barrier();
        s.copy((7, 0), (8, 16), 32);
        assert_eq!(s.commands(), 4);
        let base = s.bytes.as_ptr() as u64;
        let w = s.sealed().to_vec();
        assert_eq!(w[0], 4 | 5 << 16);
        assert_eq!(&w[1..5], &[7, 64, 128, 0xab]);
        assert_eq!(w[5], 1 | 12 << 16);
        assert_eq!(&w[6..9], &[9, 3, 4]);
        assert_eq!(w[9], base);
        assert_eq!(w[10], 20);
        assert_eq!(&w[11..17], &[2, 1, 1, 64, 1, 1]);
        assert_eq!(w[17], 2 | 1 << 16);
        assert_eq!(w[18], 3 | 6 << 16);
        // SAFETY: the sealed address points at the stream's own bytes.
        let copied = unsafe { std::slice::from_raw_parts(w[9] as *const u8, 20) };
        assert_eq!(copied, &[1u8; 20]);
    }

    #[test]
    fn structure_builds_are_framed_with_their_geometries_and_fix_ups() {
        // A bottom level of two geometries, a top level, the view.
        let mut s = Stream::default();
        let g: RtGeometry = [7, 16, 12, 30, 8, 4, 1, 2, 1, 0, 0, 36, 12];
        s.build_bottom(40, 0, 4096, 77, &[g, [9; 13]]);
        s.fix_place(RT_BOTTOM_HEAD + RT_GEOMETRY, RT_BOTTOM_HEAD + RT_GEOMETRY + 1, 0x5000, 64);
        s.build_top(41, 2, 512, (50, 128), (50, 64), 3);
        s.rt_view(41, None, [384, 256], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let w = s.words();
        assert_eq!(w[0], 29 | 32 << 16);
        assert_eq!(&w[1..6], &[40, 0, 4096, 2, 77]);
        assert_eq!(&w[6..19], &g);
        assert_eq!(s.fixups[0].fix, Fix::Place { handle: 19, offset: 20 }, "the second geometry's vertex buffer");
        assert_eq!(w[32], 30 | 9 << 16);
        assert_eq!(&w[33..41], &[41, 2, 512, 50, 128, 50, 64, 3]);
        assert_eq!(w[41], 31 | 8 << 16);
        assert_eq!(w[45], 384 | 256 << 32);
        assert_eq!(w[46], u64::from(1.0f32.to_bits()) | u64::from(2.0f32.to_bits()) << 32);
        // A decode pass: its source is title memory, fixed up as a build's buffers are.
        s.rt_decode(RtPass::Positions, (7, 48), (60, 256), 100, 8, 0, 77);
        s.fix_place(1, 2, 0x6000, 832);
        let w = s.words();
        assert_eq!(w[49], 32 | 10 << 16);
        assert_eq!(&w[50..59], &[1, 7, 48, 60, 256, 100, 8, 0, 77]);
        assert_eq!(s.fixups[1].fix, Fix::Place { handle: 51, offset: 52 }, "the pass's source");
    }
}

/// `WINMAC_BARRIER_CENSUS=1` (a diagnostic): which places of the layer put barriers into the stream, counted by
/// source line (and scope word, for a scoped one) and logged every 20,000 barriers.
fn barrier_census(at: &'static std::panic::Location<'static>, scope: Option<u64>) {
    use std::sync::{Mutex, OnceLock};
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| crate::switch::on("WINMAC_BARRIER_CENSUS")) {
        return;
    }
    static SEEN: Mutex<(u64, Vec<((&'static str, u32, u64), u64)>)> = Mutex::new((0, Vec::new()));
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let key = (at.file(), at.line(), scope.unwrap_or(u64::MAX));
    match seen.1.iter_mut().find(|e| e.0 == key) {
        Some(e) => e.1 += 1,
        None => seen.1.push((key, 1)),
    }
    seen.0 += 1;
    if seen.0 % 20_000 == 0 {
        seen.1.sort_by(|a, b| b.1.cmp(&a.1));
        let text: Vec<String> = seen
            .1
            .iter()
            .take(16)
            .map(|((file, line, scope), n)| {
                let file = file.rsplit('/').next().unwrap_or(file);
                if *scope == u64::MAX { format!("{file}:{line} {n}") } else { format!("{file}:{line} scope {scope:#x} {n}") }
            })
            .collect();
        tracing::info!(frame = crate::frame::current(), "barrier census: {}", text.join("; "));
        seen.1.clear();
    }
}
