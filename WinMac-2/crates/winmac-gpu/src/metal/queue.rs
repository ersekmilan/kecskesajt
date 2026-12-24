//! mac: the title's queues on Metal (`WINMAC_GPU=metal`).
//!
//! What the title submits is held per queue in order, behind the memory
//! values its segments wait for (`crate::hold`, as on the D3D12 path).
//! What may run is submitted to the one Metal queue at once, a command
//! buffer per segment, with no CPU wait: the title's work runs while it
//! records the next. Each submission owes, once the GPU has run it, its
//! segments' bottom-of-pipe writes and query values, and the fence Signals
//! queued behind it; a thread of ours waits for each serial in turn and pays
//! what it owes, then runs what that let run ([`completion`]). Every
//! submission goes to the same Metal queue, so a serial is run after every
//! smaller one: a Signal behind anything submitted is owed at the last
//! serial submitted.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::hold::{Held, Item, World};
use crate::list::metal::Segment;
use crate::object::This;
use crate::queue::Written;

mod packets;
use packets::Packet;

/// What a serial owes once the GPU has run it.
#[derive(Default)]
struct Owed {
    serial: u64,
    writes: Vec<(u64, Written, usize)>,
    signals: Vec<(usize, u64)>,
    /// IDs in [`PENDING`] cleared once `pay` has written `writes` and `signals`.
    pending_ids: Vec<u64>,
    /// The segments, kept until then (their streams' argument bytes and
    /// textures).
    segments: Vec<Arc<Segment>>,
    /// Wraps resolved anew at submission time, pinned until the GPU finishes.
    pins: super::memory::Pins,
    /// Staging memory of texture uploads.
    staging: Vec<super::texture::Staging>,
}

/// Bottom-of-pipe writes and fence signals already submitted to Metal's single
/// FIFO command queue but not yet paid to CPU memory / `crate::fence`.
/// Visible only to `pump()`'s GPU-to-GPU dependency checks so dependent work
/// streams onto the GPU without waiting for a CPU completion round-trip.
struct PendingEntry {
    id: u64,
    writes: Vec<(u64, Written, usize)>,
    signals: Vec<(usize, u64)>,
}

static NEXT_PENDING_ID: AtomicU64 = AtomicU64::new(1);
static PENDING: Mutex<VecDeque<PendingEntry>> = Mutex::new(VecDeque::new());

fn record_pending(writes: Vec<(u64, Written, usize)>, signals: Vec<(usize, u64)>) -> u64 {
    let id = NEXT_PENDING_ID.fetch_add(1, Ordering::Relaxed);
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push_back(PendingEntry { id, writes, signals });
    id
}

fn finish_pending(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.retain(|e| !ids.contains(&e.id));
}

fn pending_leaves_check(wait: &crate::hold::ValueWait) -> Option<Option<bool>> {
    let p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for e in p.iter().rev() {
        if let Some(&(at, what, bytes)) = e.writes.iter().rev().find(|&&(at, _, n)| wait.reads(at, n as u64)) {
            return Some(match what {
                Written::Value(v) if at == wait.address && bytes >= usize::from(wait.bytes) => wait.holds_for(v),
                _ => None,
            });
        }
    }
    None
}

fn pending_fence_value(f: usize) -> u64 {
    let mut v = crate::fence::value(f as This);
    let p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for e in p.iter() {
        for &(pf, pv) in &e.signals {
            if pf == f && pv > v {
                v = pv;
            }
        }
    }
    v
}

struct State {
    /// The frame whose viewed textures were brought up to date.
    refreshed: u64,
    held: Held<Arc<Segment>>,
}

/// Jobs handed from `execute` / `pump` / `upload_viewed` / `signal` to the
/// dedicated Metal submit worker in strict FIFO submission order.
enum SubmitJob {
    Batch {
        seq: u64,
        words: Packet,
        keep_bytes: Vec<Vec<u128>>,
        owed: Owed,
    },
    Uploads {
        seq: u64,
        stream: super::Stream,
        staging: Vec<super::texture::Staging>,
        coalesce_hint: bool,
    },
    Signal {
        fence: usize,
        value: u64,
        pending_id: u64,
    },
    Present {
        frame: u64,
        size: Option<(u32, u32)>,
        texture: Option<Arc<super::texture::MetalTexture>>,
        overlay: Option<Arc<super::texture::MetalTexture>>,
    },
    Sync(Arc<(Mutex<bool>, Condvar)>),
}

/// Lock-free submission token tracking so deferred unmaps (`memory::unwrap_deferred`)
/// capture an exact FIFO ordering token without stalling on `flush_submits()`.
static ENQUEUED_SEQ: AtomicU64 = AtomicU64::new(0);
static COMMITTED_SEQ: AtomicU64 = AtomicU64::new(0);
static FINISHED_SEQ: AtomicU64 = AtomicU64::new(0);
static COMMITTED_MAP: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());

fn record_committed_token(seq: u64, serial: u64) {
    if seq == 0 {
        return;
    }
    COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner()).push_back((seq, serial));
    COMMITTED_SEQ.fetch_max(seq, Ordering::Release);
}

/// Advances [`FINISHED_SEQ`] for all committed submission tokens whose Metal
/// command buffer serial has completed on the GPU.
pub(crate) fn advance_finished_tokens() {
    let Some(m) = super::metal() else { return };
    let done = m.completed();
    let mut advanced = 0u64;
    {
        let mut map = COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner());
        while map.front().is_some_and(|&(_, serial)| serial <= done) {
            if let Some((seq, _)) = map.pop_front() {
                advanced = advanced.max(seq);
            }
        }
    }
    if advanced != 0 {
        FINISHED_SEQ.fetch_max(advanced, Ordering::Release);
    }
}

/// Monotonic token covering every GPU submission enqueued so far (zero locks/stalls).
pub(crate) fn pending_token() -> u64 {
    ENQUEUED_SEQ.load(Ordering::Acquire)
}

/// Whether all GPU work covered by `token` has completed on the GPU.
pub(crate) fn token_finished(token: u64) -> bool {
    if token == 0 || FINISHED_SEQ.load(Ordering::Acquire) >= token {
        return true;
    }
    advance_finished_tokens();
    FINISHED_SEQ.load(Ordering::Acquire) >= token
}

/// Resolves `token` to the Metal command-buffer serial that must complete before
/// all work up to `token` is done, flushing the submit queue only if `token` has
/// not yet been committed. Returns `None` if already finished.
pub(crate) fn serial_for_token(token: u64) -> Option<u64> {
    if token_finished(token) {
        return None;
    }
    if COMMITTED_SEQ.load(Ordering::Acquire) < token {
        flush_submits();
    }
    if token_finished(token) {
        return None;
    }
    let map = COMMITTED_MAP.lock().unwrap_or_else(|e| e.into_inner());
    map.iter().find(|&&(seq, _)| seq >= token).map(|&(_, serial)| serial)
}

struct CompletionState {
    /// By serial, in order.
    owed: VecDeque<(u64, Owed)>,
    last: u64,
}

static STATE: Mutex<State> = Mutex::new(State { refreshed: u64::MAX, held: Held::new() });
static SUBMIT: Mutex<VecDeque<SubmitJob>> = Mutex::new(VecDeque::new());
static SUBMIT_CV: Condvar = Condvar::new();
static PENDING_PRESENTS: Mutex<u64> = Mutex::new(0);
static PRESENT_CV: Condvar = Condvar::new();
static COMPLETION: Mutex<CompletionState> = Mutex::new(CompletionState { owed: VecDeque::new(), last: 0 });
/// Wakes the completion thread when something is owed, or work stays held.
static OWING: Condvar = Condvar::new();
static STREAM_ERRORS: AtomicU64 = AtomicU64::new(0);

/// While work stays held, the completion thread tests it again this often: a
/// title's CPU store may let it go with no call of ours (titles wait for the GPU
/// by reading a fence's memory), as the D3D12 path's 2 ms timer does.
const HELD_POLL: Duration = Duration::from_millis(1);
const IDLE_POLL: Duration = Duration::from_millis(50);
static HOLDING: AtomicBool = AtomicBool::new(false);
/// Pieces of held work the completion thread's 1 ms test has run.
static POLL_RUNS: AtomicU64 = AtomicU64::new(0);

/// `WINMAC_METAL_HELD_POLL=1`: while work is held behind a wait, the completion thread
/// tests it every millisecond instead of every 50, and a fence's CPU Signal and a read of its completed value run
/// held work that is ready (`crate::queue::pump_held`). Off unless set.
pub(crate) fn held_poll() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("WINMAC_METAL_HELD_POLL"))
}

/// Pieces run by the 1 ms test since the last call (`WINMAC_METAL_HELD_POLL`).
pub(crate) fn take_poll_runs() -> u64 {
    POLL_RUNS.swap(0, Ordering::Relaxed)
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn try_state() -> Option<std::sync::MutexGuard<'static, State>> {
    match STATE.try_lock() {
        Ok(s) => Some(s),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// At a present of frame `frame` (called on `winmac metal submit` or after
/// `flush_submits`, so all prior submissions are already committed): reaps
/// finished deferred frees.
fn note_present_on_submit(frame: u64) {
    if super::metal().is_none() {
        return;
    }
    let last = COMPLETION.lock().unwrap_or_else(|e| e.into_inner()).last;
    let t = stats_timing_on().then(std::time::Instant::now);
    super::memory::reap(frame, last);
    if let Some(t) = t {
        REAP_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// Enqueues a present onto the async Metal submit worker so `PresentX` never
/// stalls the title's render thread waiting for command-buffer encoding or
/// drawable acquisition; runs synchronously only when attaching or refitting
/// the window layer (`macdrv->on_main_thread`). `WINMAC_METAL_PRESENT_DEPTH`
/// presents may be in flight at once (1 unless set).
pub(crate) fn present(
    frame: u64,
    size: Option<(u32, u32)>,
    texture: Option<Arc<super::texture::MetalTexture>>,
    overlay: Option<Arc<super::texture::MetalTexture>>,
) {
    // mac: the auto-exposure's step (`WINMAC_EXPOSURE_REALTIME`).
    crate::exposure_rate::presented();
    // `WINMAC_WIRE_OVERLAY`: wires no upscale drew this frame go, unless work held behind a wait may still
    // bring its upscale.
    if super::wire_overlay::on()
        && let Some(s) = try_state()
        && s.held.is_empty()
    {
        super::wire_overlay::presented();
    }
    let Some(m) = super::metal() else {
        return;
    };
    if !m.has_layer() || frame.is_multiple_of(super::REFIT) {
        flush_submits();
        note_present_on_submit(frame);
        capture_photo_if_pending(m, texture.as_deref());
        let tex_h = texture.as_ref().map_or(0, |t| t.handle);
        let ov_h = overlay.as_ref().map_or(0, |t| t.handle);
        let t0 = std::time::Instant::now();
        m.present(frame, size, tex_h, ov_h);
        crate::advisor::record_frame(frame, t0.elapsed().as_secs_f64() * 1000.0);
        return;
    }
    {
        let depth = present_depth();
        let mut pending = PENDING_PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
        let wait_start = (*pending >= depth && stats_timing_on()).then(std::time::Instant::now);
        while *pending >= depth {
            pending = PRESENT_CV.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
        if let Some(t) = wait_start {
            PRESENT_WAIT_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        *pending += 1;
    }
    enqueue_submit(SubmitJob::Present { frame, size, texture, overlay });
}

/// One-shot full-resolution texture readback for photo mode PNG export.
fn capture_photo_if_pending(m: &super::Metal, texture: Option<&super::texture::MetalTexture>) {
    let Some(sender) = crate::photo::claim_pending() else {
        return;
    };
    let Some(tex) = texture else {
        return;
    };
    let Some(format) = crate::photo::PhotoFormat::from_dxgi(tex.console_format) else {
        tracing::warn!(format = tex.console_format, "photo: unsupported Metal texture format");
        return;
    };
    let (w, h) = (tex.width, tex.height);
    if w == 0 || h == 0 {
        return;
    }
    let bytes_per_row = (w as usize * format.pixel_bytes()).next_multiple_of(256);
    let total = bytes_per_row.saturating_mul(h as usize);
    let aligned_len = total.next_multiple_of(16384);
    let Ok(layout) = std::alloc::Layout::from_size_align(aligned_len, 16384) else {
        return;
    };
    // SAFETY: non-zero page-aligned layout, freed before returning.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        return;
    }
    if let Some(wrapped) = m.wrap(ptr, aligned_len) {
        let mut stream = super::stream::Stream::default();
        stream.download(
            tex.handle,
            0,
            0,
            [0, 0, 0],
            [w, h, 1],
            wrapped.handle,
            0,
            bytes_per_row as u64,
            total as u64,
        );
        if let Ok(serial) = m.submit(&mut stream) {
            let _ = m.wait(serial, Duration::from_secs(2));
            // SAFETY: GPU finished writing `total` bytes into the wrapped buffer.
            let data = unsafe { std::slice::from_raw_parts(ptr, total).to_vec() };
            let _ = sender.send(crate::photo::PhotoFrame {
                width: w,
                height: h,
                pitch: bytes_per_row,
                format,
                hdr_paper_white: None,
                data,
            });
        }
        m.release(wrapped.handle);
    }
    // SAFETY: `ptr` was allocated with `layout` and the Metal buffer was released above.
    unsafe { std::alloc::dealloc(ptr, layout) };
}

/// Presents the title may have in flight at once (`WINMAC_METAL_PRESENT_DEPTH`,
/// 1 unless set, capped at 3). At 1 the render thread waits for the previous
/// present before it records the next frame, so its encode cannot overlap the
/// GPU; at 2 the submit worker encodes frame n+1 while the GPU runs frame n.
fn present_depth() -> u64 {
    static DEPTH: OnceLock<u64> = OnceLock::new();
    *DEPTH.get_or_init(|| {
        let depth = std::env::var("WINMAC_METAL_PRESENT_DEPTH")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1)
            .clamp(1, 3);
        if depth != 1 {
            tracing::info!(depth, "WINMAC_METAL_PRESENT_DEPTH: presents in flight");
        }
        depth
    })
}

/// Diagnostic (`WINMAC_METAL_SYNC=1`, off by default): each submission
/// waits until the GPU ran it, so the GPU never lags the title.
fn sync() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("WINMAC_METAL_SYNC"))
}

/// A memory value the title's waits read.
fn read(address: u64, bytes: u8) -> Option<u64> {
    let mut b = [0u8; 8];
    crate::host::read_into(address as *const u8, &mut b[..usize::from(bytes)]).then(|| u64::from_le_bytes(b))
}

fn enqueue_submit(mut job: SubmitJob) {
    workers();
    let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
    match &mut job {
        SubmitJob::Batch { seq, .. } | SubmitJob::Uploads { seq, .. } => {
            *seq = ENQUEUED_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
        }
        _ => {}
    }
    q.push_back(job);
    SUBMIT_CV.notify_one();
}

/// Waits until all queued submissions have been committed to the Metal command queue.
pub(crate) fn flush_submits() {
    if super::metal().is_none() {
        return;
    }
    workers();
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(SubmitJob::Sync(pair.clone()));
        SUBMIT_CV.notify_one();
    }
    let (lock, cv) = &*pair;
    let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !*done {
        done = cv.wait(done).unwrap_or_else(|e| e.into_inner());
    }
}

/// Pays what every finished serial owes outside any queue lock; returns whether
/// anything was finished.
fn complete() -> bool {
    let Some(m) = super::metal() else { return false };
    let started = stats_timing_on().then(std::time::Instant::now);
    advance_finished_tokens();
    let done = m.completed();
    let finished: Vec<Owed> = {
        let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while c.owed.front().is_some_and(|(serial, _)| *serial <= done) {
            out.push(c.owed.pop_front().unwrap().1);
        }
        out
    };
    if finished.is_empty() {
        if let Some(t) = started {
            COMPLETE_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        return false;
    }
    for owed in finished {
        pay(owed);
    }
    if let Some(t) = started {
        COMPLETE_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    true
}

fn pay(owed: Owed) {
    let mut texbacks = Vec::new();
    for seg in &owed.segments {
        seg.finish_downloads();
        texbacks.extend_from_slice(&seg.texbacks);
    }
    if !texbacks.is_empty() {
        crate::texback::land_all_metal(&texbacks);
    }
    for (address, what, bytes) in owed.writes {
        what.write(address as *mut u8, bytes);
    }
    for (fence, value) in owed.signals {
        crate::fence::set(fence as This, value);
    }
    finish_pending(&owed.pending_ids);
}

/// Runs what may run, queueing ready batches to the async Metal submit worker:
/// the pieces it ran.
fn pump(s: &mut State) -> u32 {
    if super::metal().is_none() {
        return 0;
    }
    let State { held, .. } = s;
    let fence = |f: usize| pending_fence_value(f);
    let submit_chunk = |items: Vec<(Arc<Segment>, bool)>| {
        static REUSE: OnceLock<bool> = OnceLock::new();
        let reuse = *REUSE.get_or_init(|| crate::switch::on("WINMAC_PACKET_REUSE"));
        let first_words = items.first().map_or(0, |(segment, _)| segment.stream.words().len());
        let mut batch_words = Packet::for_batch(reuse, items.len(), first_words);
        let mut keep_bytes: Vec<Vec<u128>> = Vec::new();
        let mut o = Owed::default();
        let mut any_commands = false;
        let mut pending_barrier = false;
        // Hold `BUILDING.read()` across `move_epoch` / address resolution AND
        // `enqueue_submit` so any concurrent `unwrap_deferred` (which takes
        // `BUILDING.write()` before sampling `pending_token()`) is guaranteed to
        // capture a token >= this batch's `seq`.
        let _building = super::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
        // `WINMAC_METAL_PUMP_WRAP_CACHE`; dropped before `_building`.
        let _wrap_cache = super::memory::pump_wrap_cache().then(super::memory::WrapCacheGuard::enter);
        for (segment, need_barrier) in items {
            o.writes.extend_from_slice(&segment.after);
            super::wire_overlay::submitted(&segment.wire_captures);
            let has_commands = !segment.stream.is_empty();
            if step_barrier(any_commands, &mut pending_barrier, need_barrier, has_commands) {
                batch_words.barrier();
            }
            if has_commands {
                // Depth/stencil textures with compute-writable twins: bring the side
                // this segment's first use needs up to date in submission order.
                let mut prelude = super::Stream::default();
                for u in &segment.twin_uses {
                    let Some(newer) = u.depth.twin_newer() else { continue };
                    let (to_depth, after) =
                        crate::list::metal::twin_submitted(u.first, u.late, u.last, newer.load(Ordering::Relaxed));
                    newer.store(after, Ordering::Relaxed);
                    if let Some(to_depth) = to_depth {
                        u.depth.record_twin_sync(to_depth, &mut prelude);
                    }
                }
                if !prelude.is_empty() {
                    batch_words.stream(prelude);
                }
                // The title addresses it names, where they are mapped now;
                // skip re-resolution when no active mapping changed since recording
                // (segment.pins already holds every wrap resolved at recording time).
                let resolved = if segment.move_epoch != 0
                    && !segment.pins.had_miss
                    && segment.move_epoch == super::memory::move_epoch()
                {
                    None
                } else {
                    let t = stats_timing_on().then(std::time::Instant::now);
                    let (res, resolved_pins) = super::memory::collecting(|| {
                        segment.stream.resolved(|va, len, root_view| {
                            if root_view { super::memory::resolve_root_view(va) } else { super::memory::resolve(va, len) }
                        })
                    });
                    if let Some(t) = t {
                        RESOLVE_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        RESOLVE_SEGS.fetch_add(1, Ordering::Relaxed);
                    }
                    o.pins.extend_from(resolved_pins);
                    res
                };
                segment.expand_rects();
                if let Some((w, b)) = resolved {
                    batch_words.resolved(w);
                    keep_bytes.push(b);
                } else {
                    batch_words.segment(&segment);
                }
                any_commands = true;
            }
            // `WINMAC_WIRE_OVERLAY`: the wires kept so far, drawn over the output of the upscale this segment
            // ends with.
            if let Some(target) = segment.wire_replay
                && let Some(mut overlay) = super::wire_overlay::replay(&super::wire_overlay::take(), &target)
            {
                let (resolved, pins) = super::memory::collecting(|| {
                    overlay.resolved(|va, len, root_view| {
                        if root_view { super::memory::resolve_root_view(va) } else { super::memory::resolve(va, len) }
                    })
                });
                o.pins.extend_from(pins);
                if any_commands {
                    batch_words.barrier();
                }
                if let Some((w, b)) = resolved {
                    batch_words.resolved(w);
                    keep_bytes.push(b);
                } else {
                    batch_words.resolved(overlay.sealed().to_vec());
                    keep_bytes.push(overlay.into_bytes());
                }
                any_commands = true;
            }
            o.segments.push(segment);
        }
        if !o.writes.is_empty() {
            let pid = record_pending(o.writes.clone(), Vec::new());
            o.pending_ids.push(pid);
        }
        // Drain any GPU-ordered page-table or deferred-forget descriptor patches
        // queued after `upload_viewed()` (or before a held segment became ready)
        // directly onto the front of this batch while holding `BUILDING.read()`.
        let want_pages = super::pages::has_pending_gpu_patches();
        let want_late = !crate::descriptor::metal::late_entries() && crate::descriptor::metal::has_late();
        if want_pages || want_late {
            let mut patch_stream = super::Stream::default();
            if want_late {
                o.staging.extend(crate::descriptor::metal::take_late(&mut patch_stream));
            }
            if want_pages {
                o.staging.extend(super::pages::take_gpu_patches(&mut patch_stream));
            }
            if !patch_stream.is_empty() {
                batch_words = batch_words.prepend(patch_stream);
            }
        }
        enqueue_submit(SubmitJob::Batch { seq: 0, words: batch_words, keep_bytes, owed: o });
    };
    // Stream large batches as reasonably-sized command buffers: first chunk
    // smaller so the GPU wakes up in < 0.7 ms while `winmac metal submit`
    // encodes the rest in parallel, without over-splitting into tiny CBs.
    let submit_batch = |items: Vec<(Arc<Segment>, bool)>| {
        const FIRST_MAX_SEGS: usize = 16;
        const FIRST_MAX_WORDS: usize = 20_000;
        const NEXT_MAX_SEGS: usize = 48;
        const NEXT_MAX_WORDS: usize = 56_000;
        let mut chunk: Vec<(Arc<Segment>, bool)> = Vec::new();
        let mut non_empty = 0usize;
        let mut words = 0usize;
        let mut first = true;
        for (seg, barrier) in items {
            let w = seg.stream.words().len();
            let (max_segs, max_words) = if first { (FIRST_MAX_SEGS, FIRST_MAX_WORDS) } else { (NEXT_MAX_SEGS, NEXT_MAX_WORDS) };
            if w > 0 && non_empty > 0 && (non_empty >= max_segs || words + w > max_words) {
                submit_chunk(std::mem::take(&mut chunk));
                non_empty = 0;
                words = 0;
                first = false;
            }
            if w > 0 {
                non_empty += 1;
                words += w;
            }
            chunk.push((seg, barrier));
        }
        if !chunk.is_empty() {
            submit_chunk(chunk);
        }
    };
    let mut run = |_queue: usize, segments: Vec<Arc<Segment>>| {
        submit_batch(segments.into_iter().map(|s| (s, false)).collect());
    };
    let mut run_joined = |_queue: Option<usize>, segments: Vec<(Arc<Segment>, bool)>| {
        submit_batch(segments);
    };
    let leaves = |s: &Arc<Segment>, wait: &crate::hold::ValueWait| -> Option<Option<bool>> {
        let &(at, what, bytes) = s.after.iter().rev().find(|&&(at, _, n)| wait.reads(at, n as u64))?;
        Some(match what {
            Written::Value(v) if at == wait.address && bytes >= usize::from(wait.bytes) => wait.holds_for(v),
            _ => None,
        })
    };
    let cap = crate::hold::joined::cap();
    let can_join = |piece: &[(Arc<Segment>, bool)], _next: &Arc<Segment>| piece.len() < cap;
    let mut signal = |f: usize, value: u64| {
        let pending_id = record_pending(Vec::new(), vec![(f, value)]);
        enqueue_submit(SubmitJob::Signal { fence: f, value, pending_id });
    };
    // Bottom-of-pipe writes come only from finished serials: test again
    // after paying them.
    let mut finished = |_: &[crate::hold::ValueWait], _: &[&Arc<Segment>]| false;
    let pumped = held.pump(&mut World {
        read: &read,
        fence: &fence,
        run: &mut run,
        signal: &mut signal,
        owed: &mut finished,
        ahead: false,
        met_ahead: &|_| false,
        joining: Some(crate::hold::Joining {
            leaves: &leaves,
            pending_leaves: Some(&pending_leaves_check),
            can_join: &can_join,
            run: &mut run_joined,
        }),
    });
    let holding = !held.is_empty();
    if holding != HOLDING.swap(holding, Ordering::Relaxed) && holding && held_poll() {
        OWING.notify_one();
    }
    pumped.pieces
}

/// Adds `o` to what `serial` owes (after what it owes already).
fn owe(owed: &mut VecDeque<(u64, Owed)>, serial: u64, o: Owed) {
    match owed.back_mut() {
        Some((s, last)) if *s == serial => {
            last.writes.extend(o.writes);
            last.signals.extend(o.signals);
            last.pending_ids.extend(o.pending_ids);
            last.segments.extend(o.segments);
            last.pins.extend_from(o.pins);
            last.staging.extend(o.staging);
        }
        _ => owed.push_back((serial, o)),
    }
}

/// `ExecuteCommandLists` on queue `queue`: the lists' segments, held in
/// order behind their waits, then what may run.
pub(crate) fn execute(queue: This, lists: &[This]) {
    workers();
    let timed = stats_timing_on();
    if timed {
        EXEC_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    // Notify `watch` of any title-memory pages shaders wrote via the page table
    // so tracked descriptor heaps and textures refresh before this submission.
    let t_bm = timed.then(std::time::Instant::now);
    super::pages::drain_bitmap();
    if let Some(t) = t_bm {
        BITMAP_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    // What the title wrote into its heaps as bytes, before the lists that
    // index them run (as the D3D12 path syncs before each submission).
    let t_sub = timed.then(std::time::Instant::now);
    let _ = super::memory::drain_subsumed_wraps();
    if let Some(t) = t_sub {
        SUB_DRAIN_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    let t_sync = timed.then(std::time::Instant::now);
    crate::descriptor::sync_heaps();
    if let Some(t) = t_sync {
        SYNC_HEAPS_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    let t_sub2 = timed.then(std::time::Instant::now);
    let need_resync = super::memory::drain_subsumed_wraps();
    if let Some(t) = t_sub2 {
        SUB_DRAIN_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    if need_resync {
        let t_sync2 = timed.then(std::time::Instant::now);
        crate::descriptor::sync_heaps();
        if let Some(t) = t_sync2 {
            SYNC_HEAPS_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
    let t_shadow = timed.then(std::time::Instant::now);
    crate::descriptor::metal::refresh_shadow_typed();
    if let Some(t) = t_shadow {
        SHADOW_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    upload_viewed();
    complete();
    let mut s = state();
    for &list in lists {
        for segment in crate::list::metal::segments(list) {
            let waits = segment.waits.clone();
            s.held.push(queue as usize, Item::Segment(segment, waits));
        }
    }
    pump(&mut s);
}

/// Whether the phases' times are kept
/// (`WINMAC_METAL_STATS`; the write watch's takes time their steps with it).
pub(crate) fn stats_timing_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WINMAC_METAL_STATS").is_some_and(|v| v != "0"))
}

/// Per-phase CPU time and count accumulators gated behind [`stats_timing_on`].
static EXEC_CALLS: AtomicU64 = AtomicU64::new(0);
static BITMAP_NS: AtomicU64 = AtomicU64::new(0);
static SYNC_HEAPS_NS: AtomicU64 = AtomicU64::new(0);
static SUB_DRAIN_NS: AtomicU64 = AtomicU64::new(0);
static SHADOW_NS: AtomicU64 = AtomicU64::new(0);
static UPLOAD_FULL_NS: AtomicU64 = AtomicU64::new(0);
static UPLOAD_UNTRIED_NS: AtomicU64 = AtomicU64::new(0);
static UPLOAD_UNTRIED_CALLS: AtomicU64 = AtomicU64::new(0);
static RESOLVE_NS: AtomicU64 = AtomicU64::new(0);
static RESOLVE_SEGS: AtomicU64 = AtomicU64::new(0);
static COMPLETE_NS: AtomicU64 = AtomicU64::new(0);
static REAP_NS: AtomicU64 = AtomicU64::new(0);
static SUBMIT_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static PRESENT_WAIT_NS: AtomicU64 = AtomicU64::new(0);

/// Per-frame Rust-side Metal queue phase breakdown reported every 5 s when
/// `WINMAC_METAL_STATS=1` is set.
pub(crate) struct PhaseStats {
    pub(crate) exec: f64,
    pub(crate) bitmap_ms: f64,
    pub(crate) sync_ms: f64,
    pub(crate) sub_ms: f64,
    pub(crate) shadow_ms: f64,
    pub(crate) up_full_ms: f64,
    pub(crate) up_un_ms: f64,
    pub(crate) up_un_calls: f64,
    pub(crate) resolve_ms: f64,
    pub(crate) resolve_segs: f64,
    pub(crate) comp_ms: f64,
    pub(crate) reap_ms: f64,
    pub(crate) sub_wait_ms: f64,
    pub(crate) present_wait_ms: f64,
}

/// Drains the phase accumulators and returns per-frame averages over `frames`.
pub(crate) fn take_phase_stats(frames: f64) -> PhaseStats {
    let f = frames.max(1.0);
    let ms = |c: &AtomicU64| c.swap(0, Ordering::Relaxed) as f64 / 1e6 / f;
    let cnt = |c: &AtomicU64| c.swap(0, Ordering::Relaxed) as f64 / f;
    PhaseStats {
        exec: cnt(&EXEC_CALLS),
        bitmap_ms: ms(&BITMAP_NS),
        sync_ms: ms(&SYNC_HEAPS_NS),
        sub_ms: ms(&SUB_DRAIN_NS),
        shadow_ms: ms(&SHADOW_NS),
        up_full_ms: ms(&UPLOAD_FULL_NS),
        up_un_ms: ms(&UPLOAD_UNTRIED_NS),
        up_un_calls: cnt(&UPLOAD_UNTRIED_CALLS),
        resolve_ms: ms(&RESOLVE_NS),
        resolve_segs: cnt(&RESOLVE_SEGS),
        comp_ms: ms(&COMPLETE_NS),
        reap_ms: ms(&REAP_NS),
        sub_wait_ms: ms(&SUBMIT_WAIT_NS),
        present_wait_ms: ms(&PRESENT_WAIT_NS),
    }
}

/// CPU time in [`upload_viewed`] (ns).
static UPLOAD_NS: AtomicU64 = AtomicU64::new(0);
/// The same, never reset: for a long frame's line (`WINMAC_METAL_HITCH_MS`).
static UPLOAD_ALL_NS: AtomicU64 = AtomicU64::new(0);

/// [`UPLOAD_ALL_NS`].
pub(crate) fn upload_all_ns() -> u64 {
    UPLOAD_ALL_NS.load(Ordering::Relaxed)
}

/// The CPU time spent bringing viewed textures up to date since the last call.
pub(crate) fn take_upload_ns() -> u64 {
    UPLOAD_NS.swap(0, Ordering::Relaxed)
}

/// Once a frame, before the frame's first submission and outside the
/// queues' lock: the uploads the textures heaps view need, submitted first.
/// On later submissions in the same frame, also uploads any newly bound
/// untried CPU-fed textures so mid-frame `sync_heaps` does not leave them
/// blank for a frame.
fn upload_viewed() {
    let frame = crate::frame::current();
    let full = {
        let mut s = state();
        if s.refreshed == frame {
            false
        } else {
            s.refreshed = frame;
            true
        }
    };
    if !full
        && !super::texture::has_untried()
        && !crate::descriptor::metal::has_late()
        && !super::pages::has_pending_gpu_patches()
        && !crate::mips::has_ops()
    {
        return;
    }
    if super::metal().is_none() {
        return;
    }
    let started = std::time::Instant::now();
    let mut uploads = super::Stream::default();
    let mut staging = if full {
        super::texture::refresh_viewed(frame, &mut uploads)
    } else {
        super::texture::refresh_untried(frame, &mut uploads)
    };
    // `WINMAC_MIPS_ON_CARD`: the mip handles' uploads, card copies and exchanges, in the order queued; the
    // slots an exchange writes again take their entries late, below.
    if crate::mips::on() {
        staging.extend(super::mipcard::drain(&mut uploads));
    }
    // `WINMAC_METAL_LATE_ENTRIES` and deferred-forget descriptor patches: after the uploads, the entries
    // of slots that waited for them, followed by any GPU-ordered page-table patches.
    let late_staging = crate::descriptor::metal::take_late(&mut uploads);
    let page_staging = super::pages::take_gpu_patches(&mut uploads);
    let coalesce_hint = late_staging.is_some() || page_staging.is_some() || crate::descriptor::metal::late_entries();
    staging.extend(late_staging);
    staging.extend(page_staging);
    let elapsed = started.elapsed().as_nanos() as u64;
    UPLOAD_NS.fetch_add(elapsed, Ordering::Relaxed);
    UPLOAD_ALL_NS.fetch_add(elapsed, Ordering::Relaxed);
    if stats_timing_on() {
        if full {
            UPLOAD_FULL_NS.fetch_add(elapsed, Ordering::Relaxed);
        } else {
            UPLOAD_UNTRIED_NS.fetch_add(elapsed, Ordering::Relaxed);
            UPLOAD_UNTRIED_CALLS.fetch_add(1, Ordering::Relaxed);
        }
    }
    if uploads.is_empty() {
        return;
    }
    enqueue_submit(SubmitJob::Uploads { seq: 0, stream: uploads, staging, coalesce_hint });
}

/// A queue's `Signal`: behind what the queue holds, else once what was
/// submitted has run.
pub(crate) fn signal(queue: This, fence: This, value: u64) {
    workers();
    complete();
    let mut s = state();
    if s.held.holds_work(queue as usize) {
        crate::fence::keep(fence);
        s.held.push(queue as usize, Item::Signal(fence as usize, value));
        pump(&mut s);
    } else {
        let pending_id = record_pending(Vec::new(), vec![(fence as usize, value)]);
        enqueue_submit(SubmitJob::Signal { fence: fence as usize, value, pending_id });
    }
}

/// A queue's fence `Wait`: the queue's later work waits for the value.
pub(crate) fn wait(queue: This, fence: This, value: u64) {
    if crate::fence::value(fence) >= value {
        return;
    }
    complete();
    let mut s = state();
    s.held.push(queue as usize, Item::FenceWait(fence as usize, value));
    pump(&mut s);
}

/// Runs what may run now (PresentX, a fence's CPU Signal).
pub(crate) fn run_ready() {
    complete();
    let mut s = state();
    pump(&mut s);
}

/// [`run_ready`]'s pump unless another thread is at it (a title polling a fence).
pub(crate) fn run_ready_if_free() {
    if let Some(mut s) = try_state() {
        pump(&mut s);
    }
}

/// Tests: `segment` held on `queue` behind its waits, then a pump.
#[cfg(test)]
pub(crate) fn hold(queue: usize, segment: Arc<Segment>) {
    workers();
    let mut s = state();
    let waits = segment.waits.clone();
    s.held.push(queue, Item::Segment(segment, waits));
    pump(&mut s);
}

/// Tests: whether `queue` holds work.
#[cfg(test)]
pub(crate) fn holds(queue: usize) -> bool {
    state().held.holds_work(queue)
}

const MAX_MERGED_WORDS: usize = 56_000;

fn merge_window(work: &VecDeque<SubmitJob>, wider: bool) -> usize {
    if wider && work.len() >= 2
        && matches!(work.front(), Some(SubmitJob::Batch { words, .. }) if !words.is_empty())
    {
        88_000
    } else {
        MAX_MERGED_WORDS
    }
}

/// Starts, once, the dedicated Metal submit worker and completion worker.
fn workers() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("winmac metal submit".into()).spawn(|| {
            let wider = std::env::var("WINMAC_PACKET_WINDOW").as_deref() == Ok("1");
            let Some(m) = super::metal() else { return };
            let mut scratch = Vec::new();
            loop {
                let job = {
                    let mut q = SUBMIT.lock().unwrap_or_else(|e| e.into_inner());
                    let wait_start = (q.is_empty() && stats_timing_on()).then(std::time::Instant::now);
                    while q.is_empty() {
                        q = SUBMIT_CV.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                    if let Some(t) = wait_start {
                        SUBMIT_WAIT_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                    let first = q.pop_front().unwrap();
                    // When uploads carry GPU-ordered patches (or `WINMAC_METAL_LATE_ENTRIES`),
                    // `execute` enqueues its batch right after: wait briefly to commit them together.
                    if matches!(first, SubmitJob::Uploads { coalesce_hint: true, .. }) && q.is_empty() {
                        q = SUBMIT_CV.wait_timeout(q, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                    let limit = merge_window(&q, wider);
                    // Coalesce an Uploads job with an immediately-following non-empty Batch,
                    // and coalesce back-to-back queued non-empty Batches within the window so
                    // steady-state CB count stays low while an idle queue still commits immediately.
                    let mut job = match first {
                        SubmitJob::Uploads { seq: up_seq, stream, staging, .. }
                            if matches!(q.front(), Some(SubmitJob::Batch { words, .. }) if !words.is_empty()) =>
                        {
                            let Some(SubmitJob::Batch { seq: b_seq, words, keep_bytes, mut owed }) = q.pop_front() else {
                                unreachable!()
                            };
                            let combined = words.prepend(stream);
                            owed.staging.extend(staging);
                            SubmitJob::Batch { seq: up_seq.max(b_seq), words: combined, keep_bytes, owed }
                        }
                        other => other,
                    };
                    if let SubmitJob::Batch { ref mut seq, ref mut words, ref mut keep_bytes, ref mut owed } = job
                        && !words.is_empty()
                    {
                        while matches!(
                            q.front(),
                            Some(SubmitJob::Batch { words: next, .. })
                                if !next.is_empty() && words.len() + next.len() <= limit
                        ) {
                            let Some(SubmitJob::Batch { seq: next_seq, words: next_words, keep_bytes: next_keep, owed: next_owed }) =
                                q.pop_front()
                            else {
                                unreachable!()
                            };
                            *seq = (*seq).max(next_seq);
                            words.join(next_words);
                            keep_bytes.extend(next_keep);
                            owed.writes.extend(next_owed.writes);
                            owed.signals.extend(next_owed.signals);
                            owed.pending_ids.extend(next_owed.pending_ids);
                            owed.segments.extend(next_owed.segments);
                            owed.pins.extend_from(next_owed.pins);
                            owed.staging.extend(next_owed.staging);
                        }
                    }
                    job
                };
                match job {
                    SubmitJob::Batch { seq, words, keep_bytes, owed } => {
                        if words.is_empty() {
                            let (pay_now, last) = {
                                let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                                let last = c.last;
                                let p = if can_pay_immediately(&c.owed, m.completed(), last) {
                                    Some(owed)
                                } else {
                                    owe(&mut c.owed, last, owed);
                                    OWING.notify_one();
                                    None
                                };
                                (p, last)
                            };
                            record_committed_token(seq, last);
                            if let Some(owed) = pay_now {
                                pay(owed);
                                let mut s = state();
                                pump(&mut s);
                            }
                            continue;
                        }
                        let res = m.submit_words(words.payload(&mut scratch));
                        if scratch.capacity() > 256 * 1024 {
                            scratch = Vec::new();
                        }
                        drop(keep_bytes);
                        let serial = match res {
                            Ok(serial) => {
                                if sync() {
                                    m.wait(serial, Duration::from_secs(2));
                                }
                                Some(serial)
                            }
                            Err(bad) => {
                                if STREAM_ERRORS.fetch_add(1, Ordering::Relaxed) == 0 {
                                    tracing::error!(word = bad, "metal: a recorded stream did not decode");
                                }
                                None
                            }
                        };
                        let mut owed = owed;
                        let s = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            let s = match serial {
                                Some(s) => {
                                    c.last = c.last.max(s);
                                    s
                                }
                                None => c.last,
                            };
                            owed.serial = s;
                            owe(&mut c.owed, s, owed);
                            OWING.notify_one();
                            s
                        };
                        record_committed_token(seq, s);
                    }
                    SubmitJob::Uploads { seq, mut stream, staging, .. } => {
                        let res = m.submit(&mut stream);
                        let s = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            match res {
                                Ok(serial) => {
                                    c.last = c.last.max(serial);
                                    owe(&mut c.owed, serial, Owed { staging, ..Default::default() });
                                    OWING.notify_one();
                                    serial
                                }
                                Err(_) => c.last,
                            }
                        };
                        record_committed_token(seq, s);
                    }
                    SubmitJob::Signal { fence, value, pending_id } => {
                        let immediate = {
                            let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            if can_pay_immediately(&c.owed, m.completed(), c.last) {
                                true
                            } else {
                                let last = c.last;
                                owe(
                                    &mut c.owed,
                                    last,
                                    Owed {
                                        signals: vec![(fence, value)],
                                        pending_ids: vec![pending_id],
                                        ..Default::default()
                                    },
                                );
                                OWING.notify_one();
                                false
                            }
                        };
                        if immediate {
                            crate::fence::set(fence as This, value);
                            finish_pending(&[pending_id]);
                        }
                    }
                    SubmitJob::Present { frame, size, texture, overlay } => {
                        note_present_on_submit(frame);
                        capture_photo_if_pending(m, texture.as_deref());
                        let tex_h = texture.as_ref().map_or(0, |t| t.handle);
                        let ov_h = overlay.as_ref().map_or(0, |t| t.handle);
                        let t0 = std::time::Instant::now();
                        m.present(frame, size, tex_h, ov_h);
                        crate::advisor::record_frame(frame, t0.elapsed().as_secs_f64() * 1000.0);
                        drop(texture);
                        drop(overlay);
                        let mut pending = PENDING_PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
                        *pending = pending.saturating_sub(1);
                        PRESENT_CV.notify_all();
                    }
                    SubmitJob::Sync(pair) => {
                        let (lock, cv) = &*pair;
                        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *done = true;
                        cv.notify_all();
                    }
                }
            }
        });
        let _ = std::thread::Builder::new().name("winmac metal completion".into()).spawn(|| {
            let Some(m) = super::metal() else { return };
            loop {
                let next = {
                    let mut c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                    while c.owed.is_empty() {
                        if !held_poll() {
                            c = OWING.wait_timeout(c, IDLE_POLL).unwrap_or_else(|e| e.into_inner()).0;
                            if c.owed.is_empty() {
                                drop(c);
                                let mut s = state();
                                if !s.held.is_empty() {
                                    // Held work whose waits a title store may meet.
                                    pump(&mut s);
                                }
                                c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                            }
                            continue;
                        }
                        let poll = if HOLDING.load(Ordering::Relaxed) { HELD_POLL } else { IDLE_POLL };
                        c = OWING.wait_timeout(c, poll).unwrap_or_else(|e| e.into_inner()).0;
                        if c.owed.is_empty() && HOLDING.load(Ordering::Relaxed) {
                            drop(c);
                            // Held work whose waits a title store may meet.
                            if let Some(mut s) = try_state() {
                                POLL_RUNS.fetch_add(u64::from(pump(&mut s)), Ordering::Relaxed);
                            }
                            c = COMPLETION.lock().unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    c.owed.front().map_or(0, |(serial, _)| *serial)
                };
                m.wait(next, Duration::from_millis(100));
                if complete() {
                    let mut s = state();
                    pump(&mut s);
                }
            }
        });
    });
}

/// Carries a segment boundary's `need_barrier` across empty segments so a
/// barrier requested on an empty segment still fires before the next non-empty
/// segment in the same batch.
fn step_barrier(any_commands: bool, pending_barrier: &mut bool, need_barrier: bool, has_commands: bool) -> bool {
    if need_barrier {
        *pending_barrier = true;
    }
    if !has_commands {
        return false;
    }
    let emit = any_commands && *pending_barrier;
    *pending_barrier = false;
    emit
}

/// Empty batches and fence signals may pay immediately only once both the GPU
/// has reached `last` and no earlier serial's writes/signals are still queued
/// in `owed` waiting for the completion thread to pay them.
fn can_pay_immediately(owed: &VecDeque<(u64, Owed)>, completed: u64, last: u64) -> bool {
    owed.is_empty() && completed >= last
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backlog_window_only_expands_for_ready_batches() {
        let batch = |count| {
            let mut words = Packet::new(false);
            words.resolved(vec![1; count]);
            SubmitJob::Batch { seq: 1, words, keep_bytes: Vec::new(), owed: Owed::default() }
        };
        let mut queue = VecDeque::from([batch(1)]);
        assert_eq!(merge_window(&queue, true), MAX_MERGED_WORDS);
        queue.push_back(batch(1));
        assert_eq!(merge_window(&queue, false), MAX_MERGED_WORDS);
        assert_eq!(merge_window(&queue, true), 88_000);
        queue.push_front(batch(0));
        assert_eq!(merge_window(&queue, true), MAX_MERGED_WORDS);
        queue.push_front(SubmitJob::Signal { fence: 0, value: 1, pending_id: 0 });
        assert_eq!(merge_window(&queue, true), MAX_MERGED_WORDS);
    }

    #[test]
    fn empty_segment_carries_barrier_to_next_non_empty_segment() {
        let mut any_commands = false;
        let mut pending = false;

        // First non-empty segment: no prior commands -> no barrier emitted.
        assert!(!step_barrier(any_commands, &mut pending, true, true));
        any_commands = true;
        assert!(!pending);

        // Empty segment requests a barrier: nothing emitted yet, carried forward.
        assert!(!step_barrier(any_commands, &mut pending, true, false));
        assert!(pending);

        // Second empty segment without its own barrier keeps pending set.
        assert!(!step_barrier(any_commands, &mut pending, false, false));
        assert!(pending);

        // Next non-empty segment (even with need_barrier=false) emits the carried barrier.
        assert!(step_barrier(any_commands, &mut pending, false, true));
        assert!(!pending);

        // Following non-empty segment without a barrier emits none.
        assert!(!step_barrier(any_commands, &mut pending, false, true));
    }

    #[test]
    fn fifo_completion_waits_while_earlier_owed_entries_remain_unpaid() {
        let mut owed = VecDeque::new();
        assert!(can_pay_immediately(&owed, 5, 5));
        assert!(!can_pay_immediately(&owed, 4, 5));

        // Even once GPU completed >= last, queued unpaid writes/signals must go first.
        owe(&mut owed, 5, Owed { signals: vec![(1, 10)], ..Default::default() });
        assert!(!can_pay_immediately(&owed, 5, 5));
        assert!(!can_pay_immediately(&owed, 99, 5));

        owed.pop_front();
        assert!(can_pay_immediately(&owed, 5, 5));
    }
}
