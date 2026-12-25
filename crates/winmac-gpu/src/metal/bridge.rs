//! mac: the calls into `winmac_metal.so`, the unix side of the Metal
//! backend (built with the stub DLL by tools/macos/metal-bridge.sh).
//!
//! Wine loads the stub `winmac_metal.dll` as a builtin DLL and binds the
//! library to it, when the library's folder is on `WINEDLLPATH`. The stub
//! has to be found first: by its full path in `WINMAC_METAL_DLL`, else
//! beside winmac.exe (Wine does not search `WINEDLLPATH` for a builtin it
//! is asked for by name). `NtQueryVirtualMemory` with class 1000 gives the
//! library's handle, and ntdll's `__wine_unix_call` (or Wine 12's
//! `*__wine_unix_call_dispatcher`) runs entry `code` of its
//! `__wine_unix_call_funcs` with `args`.
//!
//! The argument structs below hold only 64-bit words and byte arrays, so
//! Win64 and SysV lay them out alike. They must match the library's; [`ABI`]
//! is checked at [`Call::Init`].

use std::ffi::c_void;

#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// The library's version of the entries, structs and stream commands;
/// raised with any change (tools/macos/metal-bridge.sh has the same).
pub(crate) const ABI: u64 = 42;

/// The library's entries, by their index in `__wine_unix_call_funcs`.
#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub(crate) enum Call {
    Init = 0,
    Nop = 1,
    Layer = 2,
    Present = 3,
    Wrap = 4,
    Release = 5,
    Pipeline = 6,
    Submit = 7,
    Wait = 8,
    Texture = 9,
    Sampler = 10,
    #[cfg(all(test, winmac_dxc_metal))]
    Region = 11,
    Graphics = 12,
    Depth = 13,
    View = 14,
    BufferView = 15,
    NewBuffer = 16,
    Resident = 17,
    Panel = 18,
    ThreadQos = 19,
    Memory = 20,
    Placed = 21,
    Structure = 22,
    PollMouse = 23,
    FlushArchive = 24,
    DualSense = 25,
    ArchiveStats = 26,
    VmRemap = 27,
    VmDetach = 28,
    HostMemory = 29,
    HdrDisplay = 30,
    MemoryWritable = 31,
}

/// Entry 26 (`archive_stats`): binary archive and Metal 4 / Metal 3 compiler summary.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ArchiveStatsArgs {
    pub(crate) flush: u64,
    pub(crate) enabled: u64,
    pub(crate) hits: u64,
    pub(crate) misses: u64,
    pub(crate) shards_loaded: u64,
    pub(crate) shards_written: u64,
    pub(crate) add_failures: u64,
    pub(crate) save_failures: u64,
    pub(crate) rename_failures: u64,
    pub(crate) compiler_mtl4: u64,
}

/// Alias `[src, src + size)` onto `[target, target + size)` in this task (`vm_remap`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct VmRemapArgs {
    pub(crate) target: u64,
    pub(crate) src: u64,
    pub(crate) size: u64,
    pub(crate) flags: u64,
    pub(crate) ok: u64,
    pub(crate) kr: u64,
    pub(crate) out_addr: u64,
}

/// Detach `[target, target + size)` back to fresh anonymous RW pages (`vm_detach`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct VmDetachArgs {
    pub(crate) target: u64,
    pub(crate) size: u64,
    pub(crate) ok: u64,
}

/// macOS host memory counters via `sysctlbyname` (`host_memory`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct HostMemoryArgs {
    pub(crate) ok: u64,
    pub(crate) total: u64,
    pub(crate) level: u64,
    pub(crate) has_compressor: u64,
    pub(crate) compressor: u64,
    pub(crate) has_swap: u64,
    pub(crate) swap: u64,
}

/// `poll_mouse`'s: the AppKit mouse look's input since the last call: relative motion
/// and scroll summed, `buttons` held or pressed since (bit 0 left, 1 right, 2 middle), whether the cursor is captured;
/// the click's Force Touch pressure (`WINMAC_TRACKPAD_PRESSURE`): last `pressure` 0..1 and `stage`, `pressure_seen`
/// 1 once the click held had a pressure event, `pressure_capable` 1 when its mouse down came from a pressure device
/// (a Force Touch trackpad; a plain mouse sends none). `ok` 0 until the window's monitor is in.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct PollMouseArgs {
    pub(crate) dx: f64,
    pub(crate) dy: f64,
    pub(crate) scroll_y: f64,
    pub(crate) pressure: f64,
    pub(crate) buttons: u64,
    pub(crate) captured: u64,
    pub(crate) stage: u64,
    pub(crate) pressure_seen: u64,
    pub(crate) pressure_capable: u64,
    pub(crate) ok: u64,
}

/// `structure`'s (`WINMAC_METAL_RT`, `super::rt`): Metal acceleration structures. `op` 0:
/// the sizes of the `count` descriptions at `descs` ([`RtDesc`] each); 1: a structure of
/// `size` bytes, resident, its handle and resource ID. `ok` stays 0 on a device with no ray
/// tracing.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct StructureArgs {
    pub(crate) op: u64,
    pub(crate) count: u64,
    pub(crate) descs: u64,
    pub(crate) size: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// One structure to size: a bottom level of `count` geometries (the address of
/// `super::stream::RtGeometry` words in `geometries`), or a top level (`top` 1) of at most
/// `count` indirect instances. `usage` is `MTLAccelerationStructureUsage`. Out: the
/// structure's bytes, its build's scratch and a refit's scratch.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct RtDesc {
    pub(crate) top: u64,
    pub(crate) count: u64,
    pub(crate) geometries: u64,
    pub(crate) usage: u64,
    pub(crate) size: u64,
    pub(crate) scratch: u64,
    pub(crate) refit_scratch: u64,
}

/// `panel`'s: one of the layer's own panels to draw over every picture
/// presented, or an option changed while the title runs
/// (`crate::overlay::mac`, `crate::live`; the entry's comment in
/// tools/macos/metal-bridge.sh says what each `op` reads).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct PanelArgs {
    pub(crate) op: u64,
    pub(crate) slot: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) pitch: u64,
    pub(crate) pixels: u64,
    pub(crate) place: u64,
    pub(crate) inset: u64,
    pub(crate) value: u64,
    pub(crate) ok: u64,
}

/// `memory`'s: the device's memory as the governor asks for it once a frame
/// (`super::governor`). In: `target`, what the layer aims to stay under (0:
/// none; above it the library gives its empty heaps back), and `detail`,
/// whether the pools are counted too. Out: what the device has allocated,
/// the working set macOS recommends, the bytes of empty heaps given back
/// since the start and, with `detail`, each pool's size and use (texture,
/// render-target and buffer heaps) and the residency set's allocated size.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct MemoryArgs {
    pub(crate) target: u64,
    pub(crate) detail: u64,
    pub(crate) allocated: u64,
    pub(crate) working_set: u64,
    pub(crate) pruned: u64,
    pub(crate) tex: u64,
    pub(crate) tex_used: u64,
    pub(crate) rt: u64,
    pub(crate) rt_used: u64,
    pub(crate) buf: u64,
    pub(crate) buf_used: u64,
    pub(crate) resident: u64,
}

/// `placed`'s: the title's alias pool as a placement heap
/// (`super::poolheap`). `op` 0: the size and alignment a private texture of
/// the description takes in a heap; 1: a placement heap of `size` bytes; 2:
/// a texture of the description in `heap` at `offset`.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct PlacedArgs {
    pub(crate) op: u64,
    pub(crate) heap: u64,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) align: u64,
    pub(crate) kind: u64,
    pub(crate) format: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) depth: u64,
    pub(crate) layers: u64,
    pub(crate) levels: u64,
    pub(crate) samples: u64,
    pub(crate) usage: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// Request to set the calling Darwin thread's QoS class and optional Mach
/// real-time time-constraint policy (`set_thread_qos`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ThreadQosArgs {
    pub(crate) qos_class: u64,
    pub(crate) relative: u64,
    pub(crate) rt_period_ns: u64,
    pub(crate) rt_comp_ns: u64,
    pub(crate) rt_constraint_ns: u64,
    pub(crate) ok: u64,
    pub(crate) qos_rc: u64,
    pub(crate) rt_kr: u64,
}

/// A shared, untracked Metal buffer (`make_buffer`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct NewBufferArgs {
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) gpu: u64,
    pub(crate) cpu: u64,
}

/// A typed buffer view: a texture buffer over a buffer (`make_buffer_view`).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct BufferViewArgs {
    pub(crate) buffer: u64,
    pub(crate) offset: u64,
    pub(crate) width: u64,
    pub(crate) format: u64,
    pub(crate) bytes_per_texel: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// A texture view: format, `MTLTextureType`, levels and slices, and a
/// swizzle (`MTLTextureSwizzle` per channel in bytes 0-3; 0: identity).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ViewArgs {
    pub(crate) texture: u64,
    pub(crate) format: u64,
    pub(crate) kind: u64,
    pub(crate) level: u64,
    pub(crate) levels: u64,
    pub(crate) slice: u64,
    pub(crate) slices: u64,
    pub(crate) swizzle: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

#[repr(C)]
pub(crate) struct InitArgs {
    pub(crate) abi: u64,
    pub(crate) ok: u64,
    /// PE words the library writes: the last serial finished, and the count
    /// of command buffers that ended in an error.
    pub(crate) completion: u64,
    pub(crate) errors: u64,
    /// A PE word the library adds each command buffer's GPU time to (ns).
    pub(crate) gpu_ns: u64,
    pub(crate) max_buffer: u64,
    pub(crate) working_set: u64,
    pub(crate) unified: u64,
    pub(crate) max_samplers: u64,
    /// Bit 0: archive read-only (`WINMAC_METAL_ARCHIVE_WRITE=0`); bit 1: offline prebuild mode.
    pub(crate) flags: u64,
    /// Host architecture flags: bit 0 = native arm64, bit 1 = Rosetta 2 translated.
    pub(crate) host_flags: u64,
    pub(crate) name: [u8; 64],
    pub(crate) err: [u8; 128],
    /// The folder for the library's shader cache, a POSIX path ending in
    /// NUL (empty: none, unless the environment names one).
    pub(crate) cache: [u8; 512],
}

#[repr(C)]
pub(crate) struct LayerArgs {
    pub(crate) hwnd: u64,
    pub(crate) ok: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) err: [u8; 128],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct PresentArgs {
    pub(crate) frame: u64,
    pub(crate) refit: u64,
    /// A texture handle to show, or 0 for the placeholder clear.
    pub(crate) texture: u64,
    /// A texture blended over it by its alpha, or 0.
    pub(crate) overlay: u64,
    pub(crate) ok: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) cpu_ns: u64,
    pub(crate) waited_ns: u64,
    /// Pipelines queued and not made yet, and made so far this run (the FPS
    /// counter's shader rows).
    pub(crate) pipes_left: u64,
    pub(crate) pipes_done: u64,
    /// 1 when `texture` is the title's HDR10 plane (BT.2020 PQ): shown as it is
    /// on the HDR10 layer; 0 for an SDR picture (`WINMAC_HDR`, `crate::hdr`).
    pub(crate) pq: u64,
}

/// `hdr_display`'s (entry 30): what HDR10 output can show, in nits; `on` 0 for
/// SDR (`WINMAC_HDR` unset, or no screen with headroom). Decided once in the library.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct DisplayArgs {
    pub(crate) on: u64,
    pub(crate) max_nits: f64,
    pub(crate) paper_white: f64,
    /// The screens' headroom over SDR white now and at most (`NSScreen`).
    pub(crate) headroom_now: f64,
    pub(crate) headroom_most: f64,
}

/// `resident`'s: the buffer wrapped without residency that is to be resident.
#[repr(C)]
#[derive(Default)]
pub(crate) struct ResidentArgs {
    pub(crate) handle: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct WrapArgs {
    pub(crate) va: u64,
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) gpu: u64,
}

#[repr(C)]
pub(crate) struct ReleaseArgs {
    pub(crate) handle: u64,
}

/// Set in `InitArgs::flags`: keep binary archives read-only.
pub(crate) const INIT_ARCHIVE_READONLY: u64 = 1;
/// Set in `InitArgs::flags`: offline archive-only prebuild mode.
pub(crate) const INIT_PREBUILD: u64 = 2;

/// Set in a pipeline's `kind`: its programs come from the library's IR cache
/// only; `ok` 2 when one is not there.
pub(crate) const ONLY_CACHED: u64 = 1 << 32;
/// Set in `Call::Pipeline`'s `kind`: convert DXIL to Metal IR (`.ir` cache)
/// only, without compiling a PSO.
pub(crate) const WARM_IR_ONLY: u64 = 1 << 33;
/// `GraphicsArgs::kind` flag: the bridge's wire coverage fragment program in place of the title's
/// (`WINMAC_WIRE_OVERLAY`, tools/metal/bridge/wire-overlay.h); not cached in binary archives.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WIRE_OVERLAY: u64 = 1 << 34;

#[repr(C)]
pub(crate) struct PipelineArgs {
    /// 0: compute; with [`ONLY_CACHED`].
    pub(crate) kind: u64,
    pub(crate) dxil: u64,
    pub(crate) len: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) threads: [u64; 3],
    pub(crate) convert_us: u64,
    pub(crate) build_us: u64,
    pub(crate) err: [u8; 256],
}

/// A render pipeline: `kind` 1, vertex and fragment programs; 2, mesh and
/// fragment. Formats are `MTLPixelFormat` values; each `blend` word packs
/// one target (see [`blend_word`]); `topology` is a vertex pipeline's
/// `MTLPrimitiveTopologyClass`. `threads` returns a mesh program's group size.
/// One vertex input of an input layout (`graphics_args.input`): the
/// converter's name for it (semantic in lower case, then its index),
/// `MTLVertexFormat`, byte offset, the title's slot, per instance, step rate.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct VertexInput {
    pub(crate) name: [u8; 40],
    pub(crate) format: u64,
    pub(crate) offset: u64,
    pub(crate) slot: u64,
    pub(crate) instanced: u64,
    pub(crate) step_rate: u64,
}

impl Default for VertexInput {
    fn default() -> Self {
        VertexInput { name: [0; 40], format: 0, offset: 0, slot: 0, instanced: 0, step_rate: 0 }
    }
}

#[repr(C)]
pub(crate) struct GraphicsArgs {
    pub(crate) kind: u64,
    pub(crate) first: u64,
    pub(crate) first_len: u64,
    pub(crate) geometry: u64,
    pub(crate) geometry_len: u64,
    pub(crate) fragment: u64,
    pub(crate) fragment_len: u64,
    pub(crate) colors: [u64; 8],
    pub(crate) depth: u64,
    pub(crate) stencil: u64,
    pub(crate) samples: u64,
    pub(crate) alpha_to_coverage: u64,
    pub(crate) topology: u64,
    pub(crate) blend: [u64; 8],
    pub(crate) inputs: u64,
    pub(crate) input: [VertexInput; 16],
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) threads: [u64; 3],
    pub(crate) convert_us: u64,
    pub(crate) build_us: u64,
    pub(crate) err: [u8; 256],
}

/// One render target's blend state as the library reads it: enabled,
/// source, destination and operation for colour, then for alpha
/// (`MTLBlendFactor`, `MTLBlendOperation`), and the `MTLColorWriteMask`.
pub(crate) fn blend_word(enabled: bool, color: [u64; 3], alpha: [u64; 3], mask: u64) -> u64 {
    u64::from(enabled)
        | color[0] << 1
        | color[1] << 6
        | color[2] << 11
        | alpha[0] << 14
        | alpha[1] << 19
        | alpha[2] << 24
        | (mask & 15) << 27
}

/// A depth-stencil state: `MTLCompareFunction` values; per face (front,
/// back) the `MTLStencilOperation`s for stencil fail, depth fail and pass,
/// and the stencil compare.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct DepthArgs {
    pub(crate) compare: u64,
    pub(crate) write: u64,
    pub(crate) stencil: u64,
    pub(crate) front: [u64; 4],
    pub(crate) back: [u64; 4],
    pub(crate) read_mask: u64,
    pub(crate) write_mask: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct SubmitArgs {
    pub(crate) stream: u64,
    pub(crate) words: u64,
    pub(crate) ok: u64,
    pub(crate) serial: u64,
    pub(crate) bad: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct WaitArgs {
    pub(crate) serial: u64,
    pub(crate) timeout_ms: u64,
    pub(crate) done: u64,
}

/// `MTLTextureType`, `MTLPixelFormat`, `MTLTextureUsage` and `MTLStorageMode`
/// values as the library passes them on.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct TextureArgs {
    pub(crate) kind: u64,
    pub(crate) format: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) depth: u64,
    pub(crate) layers: u64,
    pub(crate) levels: u64,
    pub(crate) samples: u64,
    pub(crate) usage: u64,
    pub(crate) storage: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

/// `MTLSamplerMinMagFilter`, `MTLSamplerMipFilter`, `MTLSamplerAddressMode`,
/// `MTLCompareFunction`, `MTLSamplerReductionMode` and `MTLSamplerBorderColor`
/// values; LOD clamps as float bits.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct SamplerArgs {
    pub(crate) min: u64,
    pub(crate) mag: u64,
    pub(crate) mip: u64,
    pub(crate) u: u64,
    pub(crate) v: u64,
    pub(crate) w: u64,
    pub(crate) compare: u64,
    pub(crate) reduction: u64,
    pub(crate) anisotropy: u64,
    pub(crate) lod_min: u64,
    pub(crate) lod_max: u64,
    pub(crate) lod_bias: u64,
    pub(crate) border: u64,
    pub(crate) normalized: u64,
    pub(crate) ok: u64,
    pub(crate) handle: u64,
    pub(crate) resource_id: u64,
}

#[cfg(all(test, winmac_dxc_metal))]
#[repr(C)]
#[derive(Default)]
pub(crate) struct RegionArgs {
    pub(crate) texture: u64,
    /// 1 uploads from `memory`, 0 reads into it.
    pub(crate) write: u64,
    pub(crate) level: u64,
    pub(crate) slice: u64,
    pub(crate) x: u64,
    pub(crate) y: u64,
    pub(crate) z: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) depth: u64,
    pub(crate) memory: u64,
    pub(crate) row_bytes: u64,
    pub(crate) image_bytes: u64,
    pub(crate) ok: u64,
}

/// A NUL-ended byte array as text.
pub(crate) fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(windows)]
type UnixCall = unsafe extern "system" fn(u64, u32, *mut c_void) -> i32;
#[cfg(windows)]
type QueryMemory = unsafe extern "system" fn(*mut c_void, *const c_void, i32, *mut c_void, usize, *mut usize) -> i32;

/// The loaded library.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) struct Bridge {
    handle: u64,
    unix_call: UnixCall,
}

#[cfg(target_os = "macos")]
type DirectCall = unsafe extern "C" fn(*mut c_void) -> i32;

/// The loaded native macOS Metal bridge (`arm64-unix/winmac_metal.dylib`).
#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
pub(crate) struct Bridge {
    funcs: *const DirectCall,
}

// SAFETY: `funcs` points at the immutable static `__wine_unix_call_funcs` table
// inside a `dlopen`ed dylib that stays loaded for the lifetime of the process.
#[cfg(target_os = "macos")]
unsafe impl Send for Bridge {}
// SAFETY: as above.
#[cfg(target_os = "macos")]
unsafe impl Sync for Bridge {}

static SHARED: std::sync::OnceLock<Bridge> = std::sync::OnceLock::new();

/// Promotes the calling macOS thread to `QOS_CLASS_USER_INTERACTIVE` (0x21)
/// and optionally Mach `THREAD_TIME_CONSTRAINT_POLICY` (when `realtime` is
/// true) through the Metal Unix bridge so Apple Silicon keeps it on P-cores.
/// Returns `(ok, status, qos_rc, rt_kr)`.
pub(crate) fn promote_current_thread_qos(realtime: bool) -> (bool, i32, i64, i64) {
    const QOS_CLASS_USER_INTERACTIVE: u64 = 0x21;
    let bridge = if let Some(&b) = SHARED.get() {
        b
    } else if let Ok(b) = Bridge::load() {
        let _ = SHARED.set(b);
        b
    } else {
        return (false, -1, -1, -1);
    };
    let mut args = ThreadQosArgs {
        qos_class: QOS_CLASS_USER_INTERACTIVE,
        relative: 0,
        rt_period_ns: if realtime { 5_333_333 } else { 0 },
        rt_comp_ns: if realtime { 4_800_000 } else { 0 },
        rt_constraint_ns: if realtime { 5_200_000 } else { 0 },
        ok: 0,
        qos_rc: 0,
        rt_kr: 0,
    };
    // SAFETY: `ThreadQosArgs` matches `struct thread_qos_args` in `metal-bridge.sh`.
    let status = unsafe { bridge.call(Call::ThreadQos, &mut args) };
    (status == 0 && args.ok != 0, status, args.qos_rc as i64, args.rt_kr as i64)
}

/// Which frame threads `WINMAC_METAL_THREAD_PRIORITY` promotes: `1` all, or a list of `submit`, `completion`, `heap`
/// and `upload`; unset or `0` none.
fn promotes(value: &str, thread: &str) -> bool {
    value.trim() == "1" || value.split(',').any(|v| v.trim().eq_ignore_ascii_case(thread))
}

/// `WINMAC_METAL_THREAD_PRIORITY`: promotes the calling thread, one of the few a frame waits for, so that macOS keeps
/// it on the performance cores while the storage and shader workers are busy. macOS refuses a QoS class on Wine's
/// threads, and the bridge then raises the thread's precedence instead. For Macs where the CPU holds the frame back.
pub(crate) fn promote_frame_thread(thread: &str) {
    if promotes(&std::env::var("WINMAC_METAL_THREAD_PRIORITY").unwrap_or_default(), thread) {
        let (ok, status, qos_rc, _) = promote_current_thread_qos(false);
        tracing::info!(thread, ok, status, qos_rc, "metal: frame thread promoted (WINMAC_METAL_THREAD_PRIORITY)");
    }
}

/// Whether `[at, at + len)` is mapped and writable, asked of the kernel (`memory_writable`) and not of Wine, whose
/// `VirtualQuery` holds its process-wide memory lock. `None`: no bridge, or memory Wine did not map; ask Wine.
pub(crate) fn memory_writable(at: usize, len: usize) -> Option<bool> {
    #[repr(C)]
    struct Args {
        at: u64,
        len: u64,
        answer: u64,
        tag: u64,
    }
    static BRIDGE: std::sync::OnceLock<Option<Bridge>> = std::sync::OnceLock::new();
    let bridge = (*BRIDGE.get_or_init(|| SHARED.get().copied().or_else(|| Bridge::load().ok())))?;
    let mut args = Args { at: at as u64, len: len as u64, answer: 2, tag: 0 };
    // SAFETY: `Args` matches `struct memory_writable_args` in `metal-bridge.sh`.
    let status = unsafe { bridge.call(Call::MemoryWritable, &mut args) };
    match (status, args.answer) {
        (0, 1) => Some(true),
        (0, 0) => Some(false),
        _ => None,
    }
}

/// `NtQueryVirtualMemory`'s class for a module's unix library (Wine's
/// `MemoryWineUnixFuncs`).
#[cfg(windows)]
const WINE_UNIX_FUNCS: i32 = 1000;

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
impl Bridge {
    /// Loads the stub and finds its unix library.
    pub(crate) fn load() -> Result<Bridge, String> {
        let path = std::env::var("WINMAC_METAL_DLL").unwrap_or_else(|_| "winmac_metal.dll".into());
        // SAFETY: plain loader calls with NUL-ended names; the function
        // pointers have the types of Wine's exports.
        unsafe {
            let module = LoadLibraryW(wide(&path).as_ptr());
            if module.is_null() {
                return Err(format!(
                    "{path} did not load (set WINMAC_METAL_DLL to the stub's path, and put its folder's parent on WINEDLLPATH)"
                ));
            }
            let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
            let query = GetProcAddress(ntdll, c"NtQueryVirtualMemory".as_ptr().cast());
            let call: Option<UnixCall> =
                if let Some(direct) = GetProcAddress(ntdll, c"__wine_unix_call".as_ptr().cast()) {
                    Some(std::mem::transmute(direct))
                } else if let Some(slot) =
                    GetProcAddress(ntdll, c"__wine_unix_call_dispatcher".as_ptr().cast())
                {
                    let ptr = *(slot as *const *const c_void);
                    if ptr.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute(ptr))
                    }
                } else {
                    None
                };
            let (Some(query), Some(unix_call)) = (query, call) else {
                return Err(
                    "ntdll has no __wine_unix_call or __wine_unix_call_dispatcher (not under Wine?)"
                        .into(),
                );
            };
            let query: QueryMemory = std::mem::transmute(query);
            let mut handle = 0u64;
            // The current process: the pseudo-handle -1.
            let status = query(
                -1isize as *mut c_void,
                module.cast_const(),
                WINE_UNIX_FUNCS,
                (&raw mut handle).cast(),
                size_of::<u64>(),
                std::ptr::null_mut(),
            );
            if status != 0 || handle == 0 {
                return Err(format!(
                    "{path} loaded without its unix library (status {status:#x}): is it the stamped stub, and is \
                     winmac_metal.so in x86_64-unix or aarch64-unix beside its folder on WINEDLLPATH?"
                ));
            }
            let bridge = Bridge { handle, unix_call };
            let _ = SHARED.set(bridge);
            Ok(bridge)
        }
    }

    /// Runs entry `call` with `args`; its status (0 when the call ran; the
    /// struct says how it went).
    ///
    /// # Safety
    /// `T` is the struct entry `call` reads and writes, and every address
    /// in it is valid for what the entry does with it.
    pub(crate) unsafe fn call<T>(&self, call: Call, args: &mut T) -> i32 {
        // SAFETY: the caller passes the entry's struct.
        unsafe { (self.unix_call)(self.handle, call as u32, (args as *mut T).cast()) }
    }

    /// Runs [`Call::Nop`]: the cost of a call.
    pub(crate) fn nop(&self) {
        // SAFETY: the entry reads nothing.
        unsafe { (self.unix_call)(self.handle, Call::Nop as u32, std::ptr::null_mut()) };
    }
}

#[cfg(target_os = "macos")]
impl Bridge {
    /// Loads `arm64-unix/winmac_metal.dylib` directly via `dlopen` and binds
    /// its `__wine_unix_call_funcs` entry table.
    pub(crate) fn load() -> Result<Bridge, String> {
        use std::ffi::{CStr, CString};
        use std::path::PathBuf;

        const RTLD_NOW: i32 = 2;
        const RTLD_LOCAL: i32 = 4;
        unsafe extern "C" {
            fn dlopen(filename: *const std::ffi::c_char, flag: i32) -> *mut c_void;
            fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
            fn dlerror() -> *const std::ffi::c_char;
        }

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(p) = std::env::var_os("WINMAC_METAL_DYLIB").filter(|v| !v.is_empty()) {
            candidates.push(winmac_core::normalize_host_path(PathBuf::from(p)));
        }
        if let Some(p) = std::env::var_os("WINMAC_METAL_DLL").filter(|v| !v.is_empty()) {
            let dll = winmac_core::normalize_host_path(PathBuf::from(p));
            if let Some(root) = dll.parent().and_then(|d| d.parent()) {
                candidates.push(root.join("arm64-unix").join("winmac_metal.dylib"));
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join("arm64-unix").join("winmac_metal.dylib"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("metal").join("arm64-unix").join("winmac_metal.dylib"));
                if let Some(grand) = parent.parent() {
                    candidates.push(grand.join("metal").join("arm64-unix").join("winmac_metal.dylib"));
                }
            }
        }

        let path = candidates
            .iter()
            .find(|p| p.is_file())
            .cloned()
            .ok_or_else(|| {
                let tried: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
                format!(
                    "arm64-unix/winmac_metal.dylib not found (tried: {}; set WINMAC_METAL_DYLIB or rebuild tools/macos/metal-bridge.sh)",
                    tried.join(", ")
                )
            })?;
        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| format!("invalid path for Metal bridge: {}", path.display()))?;

        // SAFETY: `c_path` is a valid NUL-terminated path; the exported symbol
        // `__wine_unix_call_funcs` is a static table of `DirectCall` pointers.
        unsafe {
            let handle = dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL);
            if handle.is_null() {
                let msg = dlerror();
                let err = if msg.is_null() {
                    "unknown dlopen error".to_owned()
                } else {
                    CStr::from_ptr(msg).to_string_lossy().into_owned()
                };
                return Err(format!("dlopen {} failed: {err}", path.display()));
            }
            let sym = dlsym(handle, c"__wine_unix_call_funcs".as_ptr());
            if sym.is_null() {
                return Err(format!("{} does not export __wine_unix_call_funcs", path.display()));
            }
            let bridge = Bridge { funcs: sym.cast::<DirectCall>() };
            let _ = SHARED.set(bridge);
            Ok(bridge)
        }
    }

    /// Runs entry `call` with `args`; returns its status (0 when the call ran).
    ///
    /// # Safety
    /// `T` is the struct entry `call` reads and writes, and every address
    /// in it is valid for what the entry does with it.
    pub(crate) unsafe fn call<T>(&self, call: Call, args: &mut T) -> i32 {
        // SAFETY: `call as usize` is within `__wine_unix_call_funcs` and `args` matches.
        unsafe { (*self.funcs.add(call as usize))((args as *mut T).cast()) }
    }

    /// Runs [`Call::Nop`]: the cost of a call.
    pub(crate) fn nop(&self) {
        // SAFETY: `Call::Nop` ignores its argument pointer.
        unsafe { (*self.funcs.add(Call::Nop as usize))(std::ptr::null_mut()) };
    }
}

#[cfg(test)]
mod thread_priority_tests {
    use super::promotes;

    #[test]
    fn the_switch_names_all_or_some_threads() {
        assert!(promotes("1", "submit") && promotes(" 1 ", "upload"));
        assert!(promotes("submit, Heap", "heap") && !promotes("submit,heap", "upload"));
        assert!(!promotes("", "submit") && !promotes("0", "submit"));
    }
}
