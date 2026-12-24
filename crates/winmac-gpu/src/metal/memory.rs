//! mac: title memory as Metal buffers, with no copy (`WINMAC_GPU=metal`).
//!
//! Each committed range of GPU-visible title memory is wrapped once as a
//! shared, untracked Metal buffer over the same pages
//! (`newBufferWithBytesNoCopy`), and stays resident. Metal refuses a wrap
//! over pages that are not committed (Wine maps them with no access), so a
//! wrap covers one commit: the title's `XMemVirtualAlloc` commits, our own
//! allocations the GPU reads, and mapped physical-page views. A wrap goes
//! before its memory is released or unmapped.
//!
//! The GPU address of title address `va` is its wrap's GPU address plus its
//! offset there ([`translate`]); a range that runs past its wrap's end has
//! no single GPU address, and is counted ([`crossings`]). Shaders that read
//! memory at addresses they compute find its wrap through the page table
//! (`super::pages`), which wraps enter as they come and go.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use super::Handle;

/// One wrapped range.
#[derive(Debug)]
pub(crate) struct Wrap {
    pub(crate) len: usize,
    pub(crate) handle: Handle,
    /// Byte offset of this wrap's start within `handle` (0 for standalone
    /// wraps, non-zero for mapped views backed by a physical-section buffer).
    pub(crate) base_offset: usize,
    pub(crate) gpu: u64,
    /// Its id in the page tables (none: they had no room).
    pub(crate) id: Option<u32>,
    /// Unique wrap instance id (used by `descriptor::metal::USES` and `TYPED`
    /// so unmapping one mapped view of a shared section invalidates only that
    /// view's heap slots and typed views).
    pub(crate) wrap_id: u64,
    /// True if this wrap owns `handle` and must bury it on unwrap; false for
    /// views/virtual spans sharing a `PhysicalHeap` backing buffer.
    pub(crate) owned: bool,
    /// True once `translate` or `span` handed out this wrap to GPU work.
    pub(crate) touched: AtomicBool,
    /// mac (`WINMAC_METAL_LAZY_RESIDENCY`): true while this wrap's buffer
    /// is not resident: a step of a large commit that nothing has used yet.
    pub(crate) lazy: AtomicBool,
    /// Last frame this wrap was handed to GPU work (`WINMAC_METAL_EVICT_IDLE_WRAPS`).
    pub(crate) last_used: AtomicU64,
}

impl Wrap {
    /// This wrap is handed to GPU work: it counts as touched, and a buffer
    /// that was left out of the residency set is resident when this
    /// returns.
    fn used(&self) {
        if !self.touched.load(Ordering::Relaxed) {
            self.touched.store(true, Ordering::Release);
        }
        let now = crate::frame::current();
        if self.last_used.load(Ordering::Relaxed) != now {
            self.last_used.store(now, Ordering::Relaxed);
        }
        if self.lazy.load(Ordering::Acquire) && !self.owned {
            // A view of a physical section made without residency
            // (`WINMAC_METAL_ALIAS_LAZY`): the section's buffer is
            // resident when this returns, whichever of its views came
            // first.
            section_pages_used(self.handle, self.gpu, self.len);
            resident_now(self.handle, 0);
            self.lazy.store(false, Ordering::Release);
        } else if self.lazy.load(Ordering::Acquire) {
            // Resident first, then no longer lazy: a second thread that
            // finds the flag still set makes the same call and is back
            // only when the buffer is resident too.
            if let Some(m) = super::metal() {
                m.make_resident(self.handle);
            }
            if self.lazy.swap(false, Ordering::AcqRel) {
                LAZY[1].fetch_add(1, Ordering::Relaxed);
                LAZY[2].fetch_add(self.len as u64, Ordering::Relaxed);
            }
        }
    }
}

/// mac: `WINMAC_METAL_LAZY_RESIDENCY=1` (off unless set): a commit of the
/// title's of [`LAZY_MIN`] bytes or more is wrapped as steps of [`LAZY_STEP`]
/// bytes, each a buffer of its own that is not resident until something
/// hands it to GPU work: a lookup here ([`Wrap::used`]) or a page of it
/// named in the page tables (`super::pages`), the only ways a shader
/// reaches title memory. A page the title committed and never wrote is not
/// wired then, so it does not exist. Late in the scripted scene 1.65 of the
/// 2.97 GiB of such commits had never been written
/// (`WINMAC_METAL_ZERO_SCAN`).
pub(crate) fn lazy_residency() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WINMAC_METAL_LAZY_RESIDENCY").is_ok_and(|v| v != "0"))
}

/// mac (`WINMAC_METAL_ALIAS_LAZY`): the buffers of physical sections made
/// without residency (`crate::alias::MetalPhysicalHeap::new_lazy`), each
/// with its bytes and whether it has been made resident since.
static LAZY_SECTIONS: RwLock<BTreeMap<Handle, (usize, bool)>> = RwLock::new(BTreeMap::new());

/// `handle` is the buffer of a physical section of `len` bytes made without
/// residency: a view of it is wrapped as not resident ([`wrap_slice`]).
pub(crate) fn section_lazy(handle: Handle, len: usize) {
    LAZY_SECTIONS.write().unwrap_or_else(|e| e.into_inner()).insert(handle, (len, false));
}

/// The section whose buffer is `handle` is gone.
pub(crate) fn section_gone(handle: Handle) {
    if LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    let mut sections = LAZY_SECTIONS.write().unwrap_or_else(|e| e.into_inner());
    if sections.remove(&handle).is_some() {
        SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    }
}

/// Whether `handle` is a section's buffer that is not resident yet.
fn section_waits(handle: Handle) -> bool {
    LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner()).get(&handle).is_some_and(|s| !s.1)
}

/// A buffer left out of the residency set is handed to GPU work, or a page
/// of it is named in the page tables: resident when this returns. For a
/// section's buffer the bridge is asked once, not once for each of its
/// views; a second thread that finds it still waiting makes the same call
/// and is back only when the buffer is resident too.
///
/// `why`, counted for a section: 0 a lookup handed a view of it to GPU work,
/// 1 a page of it was named in the page tables.
pub(crate) fn resident_now(handle: Handle, why: usize) {
    let known = LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner()).get(&handle).map(|s| s.1);
    if known == Some(true) {
        return;
    }
    if let Some(m) = super::metal() {
        m.make_resident(handle);
    }
    if known == Some(false)
        && let Some(s) = LAZY_SECTIONS.write().unwrap_or_else(|e| e.into_inner()).get_mut(&handle)
        && !s.1
    {
        s.1 = true;
        SECTION_WHY[why.min(1)].fetch_add(1, Ordering::Relaxed);
    }
}

/// The 64 KiB pages of sections made without residency that a view handed
/// to GPU work or named in the page tables has shown (by GPU address), keyed
/// by section handle so released sections drop their tracked pages.
static SECTION_PAGES: Mutex<BTreeMap<Handle, std::collections::BTreeSet<u64>>> = Mutex::new(BTreeMap::new());

/// A view of `len` bytes at GPU address `gpu` of the section whose buffer is
/// `handle` is used for the first time: its pages are counted.
pub(crate) fn section_pages_used(handle: Handle, gpu: u64, len: usize) {
    // Keep the section live through insertion. Otherwise section_gone can
    // remove the last pages between the membership check and the insert.
    let sections = LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner());
    if len == 0 || !sections.contains_key(&handle) {
        return;
    }
    let mut pages = SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let entry = pages.entry(handle).or_default();
    for page in (gpu >> 16)..(gpu + len as u64).div_ceil(1 << 16) {
        entry.insert(page);
    }
}

/// Sections made resident by a lookup and by a page named ([`resident_now`]).
static SECTION_WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the alias pool's line: the sections made resident by a lookup and
/// by a page named in the page tables; then, of the views mapped now onto
/// sections made without residency, their bytes and the bytes of those a
/// lookup has handed to GPU work; then the bytes of the distinct pages used
/// ([`SECTION_PAGES`]).
pub(crate) fn lazy_section_use() -> [u64; 5] {
    // Match the order in wrap_slice, which checks section_waits under WRAPS.
    let map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
    let sections = LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner());
    let (mut mapped, mut touched) = (0u64, 0u64);
    for w in map.values().filter(|w| !w.owned && sections.contains_key(&w.handle)) {
        mapped += w.len as u64;
        if w.touched.load(Ordering::Relaxed) {
            touched += w.len as u64;
        }
    }
    drop(map);
    // Snapshot page numbers under the locks. Count overlapping sections
    // only once, without rebuilding a tree while GPU work waits on us.
    let mut snapshot: Vec<u64> = {
        let pages = SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner());
        pages.values().flatten().copied().collect()
    };
    drop(sections);
    snapshot.sort_unstable();
    snapshot.dedup();
    let pages = snapshot.len() as u64;
    [SECTION_WHY[0].load(Ordering::Relaxed), SECTION_WHY[1].load(Ordering::Relaxed), mapped, touched, pages << 16]
}

/// (sections made without residency now, their bytes, those made resident
/// since, their bytes), for the alias pool's line (`super::poolheap`).
pub(crate) fn lazy_sections() -> [u64; 4] {
    let map = LAZY_SECTIONS.read().unwrap_or_else(|e| e.into_inner());
    let mut n = [0u64; 4];
    for &(len, resident) in map.values() {
        n[0] += 1;
        n[1] += len as u64;
        if resident {
            n[2] += 1;
            n[3] += len as u64;
        }
    }
    n
}

const LAZY_STEP: usize = 32 << 20;
const LAZY_MIN: usize = 64 << 20;
/// Steps wrapped without residency (count), those made resident since
/// (count, bytes), and the bytes of all steps.
static LAZY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The commits wrapped as steps: their start and whole length, for the
/// release that names only the start.
static SPLIT: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// (steps wrapped without residency, steps made resident since, their
/// bytes, the bytes of all steps), for the frame summary's line.
pub(crate) fn lazy_counts() -> [u64; 4] {
    std::array::from_fn(|i| LAZY[i].load(Ordering::Relaxed))
}

/// Monotonic unique id for every wrap and span instance.
static NEXT_WRAP_ID: AtomicU64 = AtomicU64::new(1);

fn next_wrap_id() -> u64 {
    NEXT_WRAP_ID.fetch_add(1, Ordering::Relaxed)
}

/// Wraps by their start.
static WRAPS: RwLock<BTreeMap<usize, Wrap>> = RwLock::new(BTreeMap::new());
/// Ranges asked for that ran past their wrap, and lookups that found none.
static CROSSINGS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Bytes wrapped now, wraps Metal refused, and wrap-addition epoch (for
/// descriptor heaps to retry forgotten slots only after new memory arrives).
static WRAPPED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static WRAP_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Incremented whenever any touched wrap or span is removed/replaced, or a new
/// wrap lands immediately adjacent to a touched wrap (so an existing segment's
/// resolved addresses or root-view spans could change).
static MOVE_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Incremented each time a new wrap is added.
pub(crate) fn wrap_epoch() -> u64 {
    WRAP_EPOCH.load(Ordering::Acquire)
}

/// Epoch bumped only when an active mapping/span could change out from under a
/// recorded segment (letting `queue::pump` skip `stream.resolved` otherwise).
pub(crate) fn move_epoch() -> u64 {
    MOVE_EPOCH.load(Ordering::Acquire)
}

/// Where `va` is: its wrap's handle, its offset in that buffer (`offset`), its
/// offset from the wrap's start (`wrap_offset`, matching `pages::Table` pairs),
/// its GPU address, and the bytes left in the wrap from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) handle: Handle,
    pub(crate) offset: u64,
    pub(crate) wrap_offset: u64,
    pub(crate) gpu: u64,
    pub(crate) left: usize,
    /// The wrap's page-table id (`super::pages`).
    pub(crate) id: Option<u32>,
    /// Unique instance id of the wrap or span that produced this place.
    pub(crate) wrap_id: u64,
}

fn find(map: &BTreeMap<usize, Wrap>, va: usize) -> Option<Place> {
    let (&start, w) = map.range(..=va).next_back()?;
    let offset = va - start;
    (offset < w.len).then(|| {
        w.used();
        Place {
            handle: w.handle,
            offset: (w.base_offset + offset) as u64,
            wrap_offset: offset as u64,
            gpu: w.gpu + offset as u64,
            left: w.len - offset,
            id: w.id,
            wrap_id: w.wrap_id,
        }
    })
}

/// Where title address `va` (`len` bytes from it) is now, for a recorded
/// command submitted again (`stream::Stream::resolved`): its buffer, the
/// offset in it, the GPU address, and its page-table id; memory no wrap
/// holds, our scratch. Pins the wrap if called inside [`collecting`].
pub(crate) fn resolve(va: u64, len: u64) -> (super::Handle, u64, u64, u64, Option<u32>) {
    match translate(va, len) {
        Some(p) => (p.handle, p.offset, p.wrap_offset, p.gpu, p.id),
        None => super::pages::scratch().map_or((0, 0, 0, 0, None), |(handle, gpu)| (handle, 0, 0, gpu, None)),
    }
}

/// Resolves a root SRV/UAV read through a heap pair slot (`ROOT_SRV_VIEW` /
/// `ROOT_UAV_VIEW` / `ROOT_VIEW_OFFSET`), spanning contiguous mapped wraps so
/// shaders reading past a single 64 KiB physical-page view stay in bounds.
pub(crate) fn resolve_root_view(va: u64) -> (super::Handle, u64, u64, u64, Option<u32>) {
    match translate_root_view(va) {
        Some(p) => (p.handle, p.offset, p.wrap_offset, p.gpu, p.id),
        None => super::pages::scratch().map_or((0, 0, 0, 0, None), |(handle, gpu)| (handle, 0, 0, gpu, None)),
    }
}

/// Translates `va` for a root SRV/UAV bound through a descriptor-heap pair:
/// if adjacent mapped wraps continue past `va`'s wrap (e.g. 64 KiB XMem
/// physical-page views of a larger vertex/compute buffer), spans the
/// contiguous mapped run (up to the enclosing title buffer or a 16–32 MiB
/// aligned window, stopping at any unmapped gap) and ensures the span has a
/// heap pair slot (`Place::id`).
pub(crate) fn translate_root_view(va: u64) -> Option<Place> {
    const CHUNK: u64 = 16 << 20;
    const MAX_BUF: u64 = 32 << 20;
    let buf = crate::shadow::buffer_holding(va, 1);
    let (lo_limit, hi_limit) = match buf {
        Some((start, len)) if len <= MAX_BUF => (start as usize, start.saturating_add(len) as usize),
        Some((start, len)) => {
            let end = start.saturating_add(len);
            let lo = (va & !(CHUNK - 1)).max(start);
            let hi = lo.saturating_add(2 * CHUNK).min(end);
            (lo as usize, hi as usize)
        }
        None => {
            let lo = va & !(CHUNK - 1);
            (lo as usize, lo.saturating_add(2 * CHUNK) as usize)
        }
    };
    let va_u = va as usize;
    // mac (`WINMAC_PAGER_ARENA`): in the pager's arena the window ends with the step `va` lies in, where no
    // hand-out runs from one step into the next: each step is a buffer of its own, and a window over two is a
    // third buffer of 64 MiB over both.
    let (lo_limit, hi_limit) = crate::pager::within_step(va_u, lo_limit, hi_limit);
    let mut map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
    let (&first, w) = match map.range(..=va_u).next_back() {
        Some((s, w)) if va_u - *s < w.len => (s, w),
        _ => {
            if UNWIRED_WRAPS_LEN.load(Ordering::Acquire) > 0 {
                drop(map);
                if try_rewrap_unwired(va) {
                    map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
                    match map.range(..=va_u).next_back() {
                        Some((s, w)) if va_u - *s < w.len => (s, w),
                        _ => {
                            MISSES.fetch_add(1, Ordering::Relaxed);
                            note_miss();
                            return None;
                        }
                    }
                } else {
                    MISSES.fetch_add(1, Ordering::Relaxed);
                    note_miss();
                    return None;
                }
            } else {
                MISSES.fetch_add(1, Ordering::Relaxed);
                note_miss();
                return None;
            }
        }
    };
    let first_end = first + w.len;
    // Fast path: this single wrap already reaches `hi_limit`, or no adjacent
    // wrap follows it. Prefer a covering owned multi-wrap span if one exists so
    // root views share the same canonical GPU VA (avoiding Apple Silicon cache
    // incoherency across aliased `MTLBuffer`s over the same physical pages).
    let found = if first_end >= hi_limit || !map.contains_key(&first_end) {
        let canon = match find_covering_owned_span_fast(va_u, first_end) {
            Some(p) if p.id.is_some() => Some(p),
            Some(_) => {
                let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
                let mut upgraded = None;
                if let Some(key) = find_covering_owned_span_key(&spans, va_u, first_end) {
                    let sw = spans.get_mut(&key).unwrap();
                    let changed = sw.id.is_none();
                    if changed {
                        sw.id = super::pages::take_over_pages(key.0 as u64, key.1 as u64, sw.gpu, None);
                    }
                    sw.used();
                    let offset = va_u - key.0;
                    upgraded = Some(Place {
                        handle: sw.handle,
                        offset: (sw.base_offset + offset) as u64,
                        wrap_offset: offset as u64,
                        gpu: sw.gpu + offset as u64,
                        left: sw.len - offset,
                        id: sw.id,
                        wrap_id: sw.wrap_id,
                    });
                    if changed {
                        sync_owned_index_from_spans(&spans);
                    }
                }
                upgraded
            }
            None => None,
        };
        canon.or_else(|| find(&map, va_u))
    } else {
        // Fast path for multi-wrap root views: if an existing span with a pair
        // id already covers `va` and reaches `hi_limit` (or ends at a gap),
        // use it directly without walking hundreds of 64 KiB wraps. Prefer the
        // largest covering owned span over any virtual span.
        let fast_span = find_covering_owned_root_span_fast(&map, va_u, hi_limit).or_else(|| {
            let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
            let max_len = SPAN_MAX.load(Ordering::Relaxed) as usize;
            let lowest = va_u.saturating_sub(max_len);
            spans
                .range((lowest, 0)..=(va_u, usize::MAX))
                .rev()
                .find(|&(&(s, l), w)| s + l > va_u && w.id.is_some() && (s + l >= hi_limit || !map.contains_key(&(s + l))))
                .map(|(&(s, _), w)| {
                    w.used();
                    let offset = va_u - s;
                    Place {
                        handle: w.handle,
                        offset: (w.base_offset + offset) as u64,
                        wrap_offset: offset as u64,
                        gpu: w.gpu + offset as u64,
                        left: w.len - offset,
                        id: w.id,
                        wrap_id: w.wrap_id,
                    }
                })
        });
        if let Some(p) = fast_span {
            Some(p)
        } else {
            // Walk forward over contiguous mapped wraps up to `hi_limit`, stopping
            // cleanly at the first unmapped gap rather than failing.
            let mut run_end = first_end;
            while run_end < hi_limit {
                let Some(next) = map.get(&run_end) else { break };
                run_end += next.len;
            }
            span_for_root_view(&map, va_u, first, run_end, lo_limit).or_else(|| find(&map, va_u))
        }
    };
    if let Some(p) = found {
        collect(p.handle);
    }
    found
}

/// Finds or builds a span covering `[va, run_end)` with an allocated heap pair
/// id, extending backward to contiguous wraps down to `lo_limit` so all root
/// views in the same chunk share one span. Under `WRAPS`' read lock (`map`).
fn span_for_root_view(map: &BTreeMap<usize, Wrap>, va: usize, first: usize, run_end: usize, lo_limit: usize) -> Option<Place> {
    let place_of = |start: usize, w: &Wrap| {
        let offset = va - start;
        Place {
            handle: w.handle,
            offset: (w.base_offset + offset) as u64,
            wrap_offset: offset as u64,
            gpu: w.gpu + offset as u64,
            left: w.len - offset,
            id: w.id,
            wrap_id: w.wrap_id,
        }
    };
    let canonical = canonical_spans_on();
    let find_key = |spans: &BTreeMap<(usize, usize), Wrap>, end: usize| -> Option<(usize, usize)> {
        if canonical
            && let Some(k) = find_covering_owned_span_key(spans, va, end)
        {
            return Some(k);
        }
        let max_len = SPAN_MAX.load(Ordering::Relaxed) as usize;
        if end.saturating_sub(va) > max_len {
            return None;
        }
        let lowest = end.saturating_sub(max_len);
        spans.range((lowest, 0)..=(va, usize::MAX)).rev().find(|&(&(s, l), _)| s + l >= end).map(|(&k, _)| k)
    };
    // Read fast path: existing span already covers `[va, run_end)`.
    let need_pair_upgrade = {
        let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = find_key(&spans, run_end) {
            let w = &spans[&key];
            if w.id.is_some() {
                w.used();
                return Some(place_of(key.0, w));
            }
            true
        } else {
            false
        }
    };
    if need_pair_upgrade {
        let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = find_key(&spans, run_end) {
            let (p, sync_owned) = {
                let w = spans.get_mut(&key).unwrap();
                let changed = w.id.is_none();
                if changed {
                    w.id = if w.owned && canonical {
                        super::pages::take_over_pages(key.0 as u64, key.1 as u64, w.gpu, None)
                    } else {
                        super::pages::add_pair(w.gpu, w.len as u64)
                    };
                }
                w.used();
                (place_of(key.0, w), changed && w.owned && canonical)
            };
            if sync_owned {
                sync_owned_index_from_spans(&spans);
            }
            return Some(p);
        }
    }
    // Extend backward to contiguous wraps down to `lo_limit` so nearby meshes
    // share one span.
    let mut run_start = first;
    while run_start > lo_limit {
        let Some((&prev_start, prev)) = map.range(..run_start).next_back() else { break };
        if prev_start + prev.len != run_start || prev_start < lo_limit {
            break;
        }
        run_start = prev_start;
    }
    let first_wrap = map.get(&run_start)?;
    let (first_handle, first_base, first_gpu) = (first_wrap.handle, first_wrap.base_offset, first_wrap.gpu);
    let mut same_section = true;
    let mut next_base = first_base + first_wrap.len;
    let mut cur = run_start + first_wrap.len;
    while cur < run_end {
        let Some(next) = map.get(&cur) else { break };
        if next.handle != first_handle || next.base_offset != next_base {
            same_section = false;
        }
        next_base = next.base_offset + next.len;
        cur += next.len;
    }
    if cur <= va {
        return None;
    }
    loop {
        let (mut span_start, mut span_end, mut span_same_section) = (run_start, cur, same_section);
        if canonical && may_overlap_owned_span_raw(span_start, span_end) {
            let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
            let (ms, me, overlapped) = coalesced_owned_bounds(map, &spans, span_start, span_end);
            if overlapped || (ms, me) != (span_start, span_end) {
                span_start = ms;
                span_end = me;
                span_same_section = false;
            }
        }
        let span_len = span_end - span_start;
        let (mut wrap, new_handle) = if span_same_section {
            mark_wraps_used(map, span_start, span_end, true);
            (
                Wrap {
                    len: span_len,
                    handle: first_handle,
                    base_offset: first_base,
                    gpu: first_gpu,
                    id: None,
                    wrap_id: next_wrap_id(),
                    owned: false,
                    touched: AtomicBool::new(true),
                    lazy: AtomicBool::new(false),
                    last_used: AtomicU64::new(crate::frame::current()),
                },
                None,
            )
        } else {
            mark_wraps_used(map, span_start, span_end, !canonical);
            let m = super::metal()?;
            // mac (`WINMAC_PAGER_ARENA`): a span over steps, said (the first of them).
            crate::pager::span_made(va, span_end - va, span_start, span_len);
            note_span_made(run_signature(map, span_start, span_end), span_len);
            let made = wrap_writable(m, span_start, span_len, false)?;
            (
                Wrap {
                    len: span_len,
                    handle: made.handle,
                    base_offset: 0,
                    gpu: made.gpu,
                    id: None,
                    wrap_id: next_wrap_id(),
                    owned: true,
                    touched: AtomicBool::new(true),
                    lazy: AtomicBool::new(false),
                    last_used: AtomicU64::new(crate::frame::current()),
                },
                Some((m, made.handle)),
            )
        };
        let mut retry = false;
        let mut superseded = Vec::new();
        let outcome = {
            let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
            if let Some(key) = find_key(&spans, cur) {
                let (p, sync_owned) = {
                    let w = spans.get_mut(&key).unwrap();
                    let changed = w.id.is_none();
                    if changed {
                        w.id = if w.owned && canonical {
                            super::pages::take_over_pages(key.0 as u64, key.1 as u64, w.gpu, None)
                        } else {
                            super::pages::add_pair(w.gpu, w.len as u64)
                        };
                    }
                    w.used();
                    (place_of(key.0, w), changed && w.owned && canonical)
                };
                if sync_owned {
                    sync_owned_index_from_spans(&spans);
                }
                Some((p, true))
            } else if let Some(w) = spans.get_mut(&(span_start, span_len)) {
                let changed = w.id.is_none();
                if changed {
                    w.id = if w.owned && canonical {
                        super::pages::take_over_pages(span_start as u64, span_len as u64, w.gpu, None)
                    } else {
                        super::pages::add_pair(w.gpu, w.len as u64)
                    };
                }
                w.used();
                let p = place_of(span_start, w);
                let sync_owned = changed && w.owned && canonical;
                if sync_owned {
                    sync_owned_index_from_spans(&spans);
                }
                Some((p, true))
            } else if wrap.owned && canonical && has_extending_owned_overlap(&spans, span_start, span_end) {
                retry = true;
                None
            } else {
                let is_owned_canon = wrap.owned && canonical;
                let w_wrap_id = wrap.wrap_id;
                if is_owned_canon {
                    record_subsumed_wraps(map, &spans, span_start, span_len, w_wrap_id);
                    wrap.id = super::pages::take_over_pages(span_start as u64, span_len as u64, wrap.gpu, None);
                    if wrap.id.is_some() {
                        superseded = take_superseded_owned_spans(&mut spans, span_start, span_end);
                    }
                } else {
                    wrap.id = super::pages::add_pair(wrap.gpu, span_len as u64);
                }
                let p = place_of(span_start, &wrap);
                spans.insert((span_start, span_len), wrap);
                SPAN_MAX.fetch_max(span_len as u64, Ordering::AcqRel);
                if is_owned_canon {
                    sync_owned_index_from_spans(&spans);
                    OWNED_SPAN_EPOCH.fetch_add(1, Ordering::AcqRel);
                    MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
                }
                Some((p, false))
            }
        };
        if retry {
            if let Some((m, handle)) = new_handle {
                m.release(handle);
            }
            continue;
        }
        if let Some((p, used_existing)) = outcome {
            if used_existing {
                if let Some((m, handle)) = new_handle {
                    m.release(handle);
                }
            } else {
                retire_superseded_spans(superseded);
            }
            return Some(p);
        }
        return None;
    }
}

/// mac, diagnostics (`WINMAC_METAL_HITCH_MS`): the physical pages a run of
/// wraps `[start, end)` shows, as a number: the sequence of each wrap's
/// buffer, offset in it and length. Two runs with the same number show the
/// same pages in the same order, wherever they are mapped.
fn run_signature(map: &BTreeMap<usize, Wrap>, start: usize, end: usize) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (_, w) in map.range(start..end) {
        for word in [w.handle, w.base_offset as u64, w.len as u64] {
            h = (h ^ word).wrapping_mul(0x0000_0100_0000_01b3);
            h ^= h >> 29;
        }
    }
    h
}

/// mac, diagnostics: spans made as buffers of their own, by whether a span
/// over the same physical pages ([`run_signature`]) was made before in this
/// run: never; within 8 frames; within 120; longer ago. Calls and bytes,
/// since the last [`take_span_counts`]. Sizes how much a store of spans kept
/// by their pages would save: each one made is an allocation the residency
/// set takes in, and each one let go one it gives up.
static SPAN_SEEN: Mutex<Option<std::collections::HashMap<u64, u64>>> = Mutex::new(None);
static SPANS_MADE: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

fn note_span_made(signature: u64, len: usize) {
    let frame = crate::frame::current();
    let mut seen = SPAN_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let before = seen.get_or_insert_with(Default::default).insert(signature, frame);
    let kind = match before.map(|at| frame.saturating_sub(at)) {
        None => 0,
        Some(0..=8) => 1,
        Some(9..=120) => 2,
        Some(_) => 3,
    };
    SPANS_MADE[kind][0].fetch_add(1, Ordering::Relaxed);
    SPANS_MADE[kind][1].fetch_add(len as u64, Ordering::Relaxed);
}

/// [`SPANS_MADE`], taken: `(calls, bytes)` for spans over pages never spanned
/// before, spanned within 8 frames, within 120, and longer ago.
pub(crate) fn take_span_counts() -> [(u64, u64); 4] {
    std::array::from_fn(|i| (SPANS_MADE[i][0].swap(0, Ordering::Relaxed), SPANS_MADE[i][1].swap(0, Ordering::Relaxed)))
}

/// Spans: one wrap over a run of adjacent wraps, made for ranges that cross
/// wraps (the title's GPU heaps are physical pages the runtime maps one
/// 64 KiB view at a time, each its own wrap, so a buffer there spans many;
/// Metal takes one wrap over adjacent mapped views). Keyed by `(start, len)`
/// so a longer span from the same start never orphans a shorter one;
/// released with the first of their wraps that goes. Changed under `WRAPS`'
/// lock.
static SPANS: RwLock<BTreeMap<(usize, usize), Wrap>> = RwLock::new(BTreeMap::new());
/// The longest span made: one starting further below an address cannot hold it.
static SPAN_MAX: AtomicU64 = AtomicU64::new(0);
/// Opt-in switch (`WINMAC_METAL_CANONICAL_SPANS=1` enables; off by default in
/// code, enabled by `tools/macos/play-main-mac.sh`): route lookups and GPU
/// page-table entries inside owned multi-wrap spans through the canonical
/// owned `MTLBuffer`.
pub(crate) fn canonical_spans_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("WINMAC_METAL_CANONICAL_SPANS")
            .ok()
            .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "on" | "yes"));
        if on {
            tracing::info!("WINMAC_METAL_CANONICAL_SPANS=1: canonical owned-span routing enabled");
        }
        on
    })
}

#[derive(Clone, Copy)]
struct OwnedSpanEntry {
    start: usize,
    len: usize,
    handle: Handle,
    base_offset: usize,
    gpu: u64,
    id: Option<u32>,
    wrap_id: u64,
}

/// Compact read-mostly index of only `owned: true` spans in `SPANS` (typically
/// a handful of entries vs thousands of virtual spans). Lock order: strictly
/// after `SPANS` (`BUILDING` -> `WRAPS` -> `SPANS` -> `OWNED_SPANS`).
static OWNED_SPANS: RwLock<Vec<OwnedSpanEntry>> = RwLock::new(Vec::new());
static OWNED_SPAN_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Longest `owned: true` multi-wrap span in `SPANS` (0 when none exists).
static OWNED_SPAN_MAX: AtomicU64 = AtomicU64::new(0);
static OWNED_SPAN_LO: AtomicU64 = AtomicU64::new(u64::MAX);
static OWNED_SPAN_HI: AtomicU64 = AtomicU64::new(0);
/// 4096-bit 2 MiB-granularity region prefilter (`(va >> 21) & 4095`) so
/// lookups outside owned spans skip `OWNED_SPANS.read()` completely.
const OWNED_BITMAP_WORDS: usize = 64;
const OWNED_BITMAP_SHIFT: usize = 21;
const OWNED_BITMAP_MASK: usize = OWNED_BITMAP_WORDS * 64 - 1;
static OWNED_BITMAP: [AtomicU64; OWNED_BITMAP_WORDS] = [const { AtomicU64::new(0) }; OWNED_BITMAP_WORDS];
/// Bumped whenever a new `owned: true` span is inserted into `SPANS`, so
/// thread-local `WRAP_CACHE` entries drop stale single-wrap mappings.
static OWNED_SPAN_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Constituent `wrap_id`s subsumed by newly created canonical owned spans,
/// drained outside `WRAPS`/`SPANS` around `descriptor::sync_heaps()`.
static SUBSUMED_WRAPS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static SUBSUMED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Rebuilds the compact `OWNED_SPANS` index and lock-free prefilter atomics
/// from `spans`. Caller must hold `SPANS.write()`.
fn sync_owned_index_from_spans(spans: &BTreeMap<(usize, usize), Wrap>) {
    let mut entries: Vec<OwnedSpanEntry> = Vec::new();
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut max_len = 0u64;
    let mut bits = [0u64; OWNED_BITMAP_WORDS];
    for (&(start, len), w) in spans {
        if !w.owned || len == 0 {
            continue;
        }
        entries.push(OwnedSpanEntry {
            start,
            len,
            handle: w.handle,
            base_offset: w.base_offset,
            gpu: w.gpu,
            id: w.id,
            wrap_id: w.wrap_id,
        });
        let s = start as u64;
        let e = s.saturating_add(len as u64);
        lo = lo.min(s);
        hi = hi.max(e);
        max_len = max_len.max(len as u64);
        let b0 = start >> OWNED_BITMAP_SHIFT;
        let b1 = (start.saturating_add(len - 1)) >> OWNED_BITMAP_SHIFT;
        if b1.saturating_sub(b0) >= OWNED_BITMAP_WORDS * 64 {
            bits.fill(u64::MAX);
        } else {
            for b in b0..=b1 {
                let idx = b & OWNED_BITMAP_MASK;
                bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
    }
    let count = entries.len();
    {
        let mut guard = OWNED_SPANS.write().unwrap_or_else(|e| e.into_inner());
        *guard = entries;
    }
    for (slot, word) in OWNED_BITMAP.iter().zip(bits) {
        slot.store(word, Ordering::Release);
    }
    OWNED_SPAN_LO.store(lo, Ordering::Release);
    OWNED_SPAN_HI.store(hi, Ordering::Release);
    OWNED_SPAN_MAX.store(max_len, Ordering::Release);
    OWNED_SPAN_COUNT.store(count, Ordering::Release);
}

#[inline]
fn may_hit_owned_span_raw(va: usize, end: usize) -> bool {
    if OWNED_SPAN_COUNT.load(Ordering::Acquire) == 0 || end < va {
        return false;
    }
    if (end - va) as u64 > OWNED_SPAN_MAX.load(Ordering::Acquire) {
        return false;
    }
    if (va as u64) < OWNED_SPAN_LO.load(Ordering::Acquire) || (end as u64) > OWNED_SPAN_HI.load(Ordering::Acquire) {
        return false;
    }
    let bit = (va >> OWNED_BITMAP_SHIFT) & OWNED_BITMAP_MASK;
    (OWNED_BITMAP[bit >> 6].load(Ordering::Acquire) & (1u64 << (bit & 63))) != 0
}

#[inline]
fn may_hit_owned_span(va: usize, end: usize) -> bool {
    canonical_spans_on() && may_hit_owned_span_raw(va, end)
}

fn find_covering_owned_span_index(va: usize, end: usize) -> Option<Place> {
    if !may_hit_owned_span_raw(va, end) {
        return None;
    }
    let owned = OWNED_SPANS.read().unwrap_or_else(|e| e.into_inner());
    let mut best: Option<OwnedSpanEntry> = None;
    for &e in owned.iter() {
        if e.start > va {
            break;
        }
        if e.start + e.len >= end && best.is_none_or(|b| e.len > b.len) {
            best = Some(e);
        }
    }
    best.map(|e| {
        let offset = va - e.start;
        Place {
            handle: e.handle,
            offset: (e.base_offset + offset) as u64,
            wrap_offset: offset as u64,
            gpu: e.gpu + offset as u64,
            left: e.len - offset,
            id: e.id,
            wrap_id: e.wrap_id,
        }
    })
}

fn find_covering_owned_span_fast(va: usize, end: usize) -> Option<Place> {
    if !canonical_spans_on() {
        return None;
    }
    find_covering_owned_span_index(va, end)
}

fn find_covering_owned_root_span_fast(map: &BTreeMap<usize, Wrap>, va: usize, hi_limit: usize) -> Option<Place> {
    if !may_hit_owned_span(va, va.saturating_add(1)) {
        return None;
    }
    let owned = OWNED_SPANS.read().unwrap_or_else(|e| e.into_inner());
    let mut best: Option<OwnedSpanEntry> = None;
    for &e in owned.iter() {
        if e.start > va {
            break;
        }
        if e.start + e.len > va
            && e.id.is_some()
            && (e.start + e.len >= hi_limit || !map.contains_key(&(e.start + e.len)))
            && best.is_none_or(|b| e.len > b.len)
        {
            best = Some(e);
        }
    }
    best.map(|e| {
        let offset = va - e.start;
        Place {
            handle: e.handle,
            offset: (e.base_offset + offset) as u64,
            wrap_offset: offset as u64,
            gpu: e.gpu + offset as u64,
            left: e.len - offset,
            id: e.id,
            wrap_id: e.wrap_id,
        }
    })
}

/// Returns the key `(start, len)` of the largest `owned: true` span in `spans`
/// covering `[va, end)`.
fn find_covering_owned_span_key(
    spans: &BTreeMap<(usize, usize), Wrap>,
    va: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let max_len = OWNED_SPAN_MAX.load(Ordering::Acquire) as usize;
    if max_len == 0 || end < va || end - va > max_len {
        return None;
    }
    let lowest = end.saturating_sub(max_len);
    let mut best: Option<(usize, usize)> = None;
    for (&(s, l), w) in spans.range((lowest, 0)..=(va, usize::MAX)) {
        if w.owned && s + l >= end && best.is_none_or(|(_, bl)| l > bl) {
            best = Some((s, l));
        }
    }
    best
}

fn best_for_page_fast(map: &BTreeMap<usize, Wrap>, lo: usize, hi: usize) -> Option<(u32, u32)> {
    if let Some(p) = find_covering_owned_span_fast(lo, hi)
        && let Some(id) = p.id
    {
        return Some((id, (hi - lo) as u32));
    }
    most_of(map, lo, hi)
}

fn record_subsumed_wraps(
    map: &BTreeMap<usize, Wrap>,
    spans: &BTreeMap<(usize, usize), Wrap>,
    start: usize,
    len: usize,
    new_wrap_id: u64,
) {
    let end = start.saturating_add(len);
    let mut ids = Vec::new();
    for (_, w) in map.range(start..end) {
        if w.wrap_id != new_wrap_id {
            ids.push(w.wrap_id);
        }
    }
    for (&(s, l), sw) in spans.range((start, 0)..(end, 0)) {
        if s >= start && s + l <= end && sw.wrap_id != new_wrap_id {
            ids.push(sw.wrap_id);
        }
    }
    if ids.is_empty() {
        return;
    }
    let added = ids.len() as u64;
    SUBSUMED_WRAPS.lock().unwrap_or_else(|e| e.into_inner()).extend(ids);
    SUBSUMED_COUNT.fetch_add(added, Ordering::Release);
}

/// Returns `true` when every byte of `[start, end)` is contiguously covered by
/// wraps in `map`.
fn wraps_contiguous(map: &BTreeMap<usize, Wrap>, start: usize, end: usize) -> bool {
    if end <= start {
        return false;
    }
    let mut at = start;
    while at < end {
        let Some((&s, w)) = map.range(..=at).next_back() else {
            return false;
        };
        let w_end = s.saturating_add(w.len);
        if w_end <= at {
            return false;
        }
        at = w_end;
    }
    true
}

/// Lock-free prefilter: returns `false` when no `owned: true` span can
/// possibly overlap `[start, end)`.
#[inline]
fn may_overlap_owned_span_raw(start: usize, end: usize) -> bool {
    if OWNED_SPAN_COUNT.load(Ordering::Acquire) == 0 || end <= start {
        return false;
    }
    (start as u64) < OWNED_SPAN_HI.load(Ordering::Acquire) && (end as u64) > OWNED_SPAN_LO.load(Ordering::Acquire)
}

/// Expands `[start, end)` to the fixed-point union with every `owned: true`
/// span in `spans` that overlaps it (not merely adjacent), verifying that the
/// resulting range remains contiguously covered by wraps in `map`. Returns
/// `(merged_start, merged_end, overlapped_owned)`.
fn coalesced_owned_bounds(
    map: &BTreeMap<usize, Wrap>,
    spans: &BTreeMap<(usize, usize), Wrap>,
    mut start: usize,
    mut end: usize,
) -> (usize, usize, bool) {
    let max_owned = OWNED_SPAN_MAX.load(Ordering::Acquire) as usize;
    if max_owned == 0 || end <= start {
        return (start, end, false);
    }
    let orig = (start, end);
    let mut overlapped = false;
    loop {
        let lowest = start.saturating_sub(max_owned);
        let mut next_start = start;
        let mut next_end = end;
        for (&(s, l), w) in spans.range((lowest, 0)..(end, 0)) {
            if w.owned && l > 0 && s + l > start {
                overlapped = true;
                next_start = next_start.min(s);
                next_end = next_end.max(s + l);
            }
        }
        if next_start == start && next_end == end {
            break;
        }
        start = next_start;
        end = next_end;
    }
    if (start, end) != orig && !wraps_contiguous(map, start, end) {
        return (orig.0, orig.1, false);
    }
    (start, end, overlapped)
}

/// Returns `true` when any `owned: true` span in `spans` overlaps `[start, end)`
/// and extends strictly below `start` or strictly above `end`.
fn has_extending_owned_overlap(spans: &BTreeMap<(usize, usize), Wrap>, start: usize, end: usize) -> bool {
    let max_owned = OWNED_SPAN_MAX.load(Ordering::Acquire) as usize;
    if max_owned == 0 || end <= start {
        return false;
    }
    let lowest = start.saturating_sub(max_owned);
    spans
        .range((lowest, 0)..(end, 0))
        .any(|(&(s, l), w)| w.owned && l > 0 && s + l > start && (s < start || s + l > end))
}

/// Removes every `owned: true` span strictly inside `[start, end)` from `spans`
/// so no superseded overlapping owned `MTLBuffer` remains active in `SPANS` or
/// `OWNED_SPANS`. Caller must have already called `record_subsumed_wraps` and
/// `pages::take_over_pages` for the replacement span.
fn take_superseded_owned_spans(spans: &mut BTreeMap<(usize, usize), Wrap>, start: usize, end: usize) -> Vec<(usize, Wrap)> {
    let keys: Vec<(usize, usize)> = spans
        .range((start, 0)..(end, 0))
        .filter(|&(&(s, l), w)| w.owned && s >= start && s + l <= end)
        .map(|(&k, _)| k)
        .collect();
    let mut retired = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(w) = spans.remove(&key) {
            retired.push((key.0, w));
        }
    }
    retired
}

/// Defers release of superseded owned spans' page-table pair slots and Metal
/// buffers once `SPANS.write()` has been dropped.
fn retire_superseded_spans(superseded: Vec<(usize, Wrap)>) {
    for (start, old) in superseded {
        if let Some(id) = old.id {
            bury_pair(id, start as u64, old.len as u64);
        }
        if old.owned {
            bury_wrap(&old);
        }
    }
}

/// Marks constituent wraps in `[start, end)` as touched; when `wake_lazy` is
/// `true`, also makes lazy constituent buffers resident. Canonical owned spans
/// pass `wake_lazy = false` so still-lazy step buffers that are immediately
/// superseded are not wired redundantly into the residency set.
fn mark_wraps_used(map: &BTreeMap<usize, Wrap>, start: usize, end: usize, wake_lazy: bool) {
    for (_, w) in map.range(start..end) {
        if wake_lazy {
            w.used();
        } else if !w.touched.load(Ordering::Relaxed) {
            w.touched.store(true, Ordering::Release);
        }
    }
}

/// Forgets descriptor-heap uses and typed buffer views referencing constituent
/// wraps subsumed by newly created canonical owned spans, so
/// `descriptor::sync_heaps()` re-mirrors those slots onto the canonical
/// `MTLBuffer`. Must be called outside `WRAPS` / `SPANS` / `BUILDING` locks.
/// Returns `true` only when at least one descriptor slot was actually forgotten.
pub(crate) fn drain_subsumed_wraps() -> bool {
    if !canonical_spans_on() || SUBSUMED_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let ids = {
        let mut q = SUBSUMED_WRAPS.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            SUBSUMED_COUNT.store(0, Ordering::Release);
            return false;
        }
        let mut taken = std::mem::take(&mut *q);
        SUBSUMED_COUNT.store(0, Ordering::Release);
        taken.sort_unstable();
        taken.dedup();
        taken
    };
    let (views, deferred_slots, any_forgotten) = {
        let _building = BUILDING.write().unwrap_or_else(|e| e.into_inner());
        crate::descriptor::metal::wrap_gone_batch(&ids, crate::descriptor::metal::ForgetMode::DeferUntilComplete)
    };
    if !deferred_slots.is_empty() {
        let token = super::queue::pending_token();
        if super::queue::token_finished(token) {
            crate::descriptor::metal::finish_forgotten_slots(deferred_slots);
        } else {
            DEFERRED_UNMAPS.lock().unwrap_or_else(|e| e.into_inner()).push_back(DeferredUnmap {
                token,
                ids: Vec::new(),
                retired_unmaps: Vec::new(),
                deferred_slots,
            });
        }
    }
    for v in views {
        bury_view(v);
    }
    any_forgotten
}

#[derive(Clone, Copy, Default)]
struct CachedWrap {
    start: u64,
    end: u64,
    base_offset: u64,
    base_gpu: u64,
    handle: Handle,
    id: Option<u32>,
    wrap_id: u64,
}

struct WrapCache {
    active: u32,
    next: usize,
    owned_epoch: u64,
    entries: [CachedWrap; 8],
}

impl WrapCache {
    const fn new() -> Self {
        Self {
            active: 0,
            next: 0,
            owned_epoch: 0,
            entries: [CachedWrap {
                start: 0,
                end: 0,
                base_offset: 0,
                base_gpu: 0,
                handle: 0,
                id: None,
                wrap_id: 0,
            }; 8],
        }
    }
}

thread_local! {
    static WRAP_CACHE: std::cell::RefCell<WrapCache> = const { std::cell::RefCell::new(WrapCache::new()) };
}

/// `WINMAC_METAL_PUMP_WRAP_CACHE=1` (off unless
/// set). A pump looks every address of a batch's commands up in the wraps,
/// each lookup taking the wraps' lock; with the switch it keeps
/// the thread's cache of the last wraps found ([`WrapCacheGuard`]) for the
/// batch, as the heap slots' sync does, under the `BUILDING` it reads anyway.
pub(crate) fn pump_wrap_cache() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_PUMP_WRAP_CACHE");
        if on {
            tracing::info!("WINMAC_METAL_PUMP_WRAP_CACHE=1: a batch of submissions resolves its addresses with the thread's wrap cache");
        }
        on
    })
}

/// Scoped guard activating the thread-local 8-entry wrap translation cache.
/// Caller MUST hold `BUILDING.read()` for the entire lifetime of this guard
/// (drop this guard before dropping `BUILDING.read()`).
pub(crate) struct WrapCacheGuard;

impl WrapCacheGuard {
    pub(crate) fn enter() -> Self {
        WRAP_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.active == 0 {
                c.next = 0;
                c.owned_epoch = OWNED_SPAN_EPOCH.load(Ordering::Acquire);
                for e in &mut c.entries {
                    e.end = 0;
                }
            }
            c.active += 1;
        });
        Self
    }
}

impl Drop for WrapCacheGuard {
    fn drop(&mut self) {
        WRAP_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            c.active = c.active.saturating_sub(1);
            if c.active == 0 {
                for e in &mut c.entries {
                    e.end = 0;
                }
            }
        });
    }
}

/// The first address in `[va, va + len)` no wrap
/// holds, found by walking from the wrap holding `va` to the wrap that
/// starts where it ends, and so on; `None` where wraps hold all of it.
/// Where a view of the range is cut short, this is the page a wrap must
/// arrive on for the view to be made whole.
pub(crate) fn first_gap(va: u64, len: u64) -> Option<u64> {
    let map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
    let end = va.saturating_add(len);
    let mut at = va;
    while at < end {
        match map.range(..=at as usize).next_back() {
            Some((&start, w)) if (at as usize) - start < w.len => at = (start + w.len) as u64,
            _ => return Some(at),
        }
    }
    None
}

/// The place of `va`, if it is in a wrap; `len` bytes from it lie in one
/// wrap, or in a span made over the run of adjacent wraps holding them
/// (else counted in [`crossings`], and the place in the first wrap given).
/// When called inside [`collecting`], pins the returned wrap while holding
/// `WRAPS`' read lock so a concurrent `unwrap` cannot bury it first.
pub(crate) fn translate(va: u64, len: u64) -> Option<Place> {
    translate_checked(va, len).map(|(p, _)| p)
}

/// Like [`translate`], also reporting whether the returned `Place` is a single
/// contiguous wrap (safe to range-cache for smaller sub-ranges while
/// `move_epoch` is unchanged) rather than a multi-wrap span.
pub(crate) fn translate_checked(va: u64, len: u64) -> Option<(Place, bool)> {
    if va == 0 {
        MISSES.fetch_add(1, Ordering::Relaxed);
        note_miss();
        return None;
    }
    let cur_owned = OWNED_SPAN_EPOCH.load(Ordering::Acquire);
    if let Some(hit) = WRAP_CACHE.with(|c| {
        let c = c.borrow();
        if c.active == 0 || c.owned_epoch != cur_owned {
            return None;
        }
        let end_need = va.checked_add(len.max(1))?;
        for e in &c.entries {
            if e.end != 0 && va >= e.start && end_need <= e.end {
                let d = va - e.start;
                return Some(Place {
                    handle: e.handle,
                    offset: e.base_offset + d,
                    wrap_offset: d,
                    gpu: e.base_gpu + d,
                    left: (e.end - va) as usize,
                    id: e.id,
                    wrap_id: e.wrap_id,
                });
            }
        }
        None
    }) {
        collect(hit.handle);
        return Some((hit, true));
    }
    let mut map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
    let mut place = find(&map, va as usize);
    if place.is_none() && UNWIRED_WRAPS_LEN.load(Ordering::Acquire) > 0 {
        drop(map);
        let rewrapped = try_rewrap_unwired(va);
        map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
        if rewrapped {
            place = find(&map, va as usize);
        }
    }
    let mut is_single = true;
    let found = match place {
        Some(p) if (p.left as u64) < len => match span(&map, va as usize, len as usize) {
            Some((span, owned)) => {
                // Owned spans are single contiguous MTLBuffers (`base_offset == 0`)
                // invalidated by `OWNED_SPAN_EPOCH` and `MOVE_EPOCH`, so both
                // `WRAP_CACHE` and `Recording::wrap_cache` can safely cache them.
                is_single = owned;
                Some(span)
            }
            None => {
                CROSSINGS.fetch_add(1, Ordering::Relaxed);
                note_miss();
                place
            }
        },
        Some(p) => {
            let need = len.max(1);
            if let Some(end) = (va as usize).checked_add(need as usize)
                && let Some(canon) = find_covering_owned_span_fast(va as usize, end)
            {
                Some(canon)
            } else {
                Some(p)
            }
        }
        None => {
            MISSES.fetch_add(1, Ordering::Relaxed);
            note_miss();
            None
        }
    };
    if let Some(p) = found {
        collect(p.handle);
        if is_single && (p.left as u64) >= len && p.wrap_offset <= va && p.wrap_offset <= p.offset && p.wrap_offset <= p.gpu {
            let now_owned = OWNED_SPAN_EPOCH.load(Ordering::Acquire);
            WRAP_CACHE.with(|c| {
                let mut c = c.borrow_mut();
                if c.active > 0 {
                    if c.owned_epoch != now_owned {
                        c.next = 0;
                        c.owned_epoch = now_owned;
                        for e in &mut c.entries {
                            e.end = 0;
                        }
                    }
                    let start = va - p.wrap_offset;
                    let end = va.saturating_add(p.left as u64);
                    let idx = c.next;
                    c.entries[idx] = CachedWrap {
                        start,
                        end,
                        base_offset: p.offset - p.wrap_offset,
                        base_gpu: p.gpu - p.wrap_offset,
                        handle: p.handle,
                        id: p.id,
                        wrap_id: p.wrap_id,
                    };
                    c.next = (idx + 1) & 7;
                }
            });
        }
    }
    found.map(|p| (p, is_single))
}

/// A span holding `[va, va + len)`: one made already, else one made now
/// over the run of adjacent wraps from the one holding `va` (`None` where a
/// gap breaks the run, or Metal refuses it). Returns `(place, is_owned)`.
/// Under `WRAPS`' lock (`map`).
fn span(map: &BTreeMap<usize, Wrap>, va: usize, len: usize) -> Option<(Place, bool)> {
    let end = va.checked_add(len)?;
    if let Some(canon) = find_covering_owned_span_fast(va, end) {
        return Some((canon, true));
    }
    let canonical = canonical_spans_on();
    let find_span = |spans: &BTreeMap<(usize, usize), Wrap>| -> Option<(Place, bool)> {
        if canonical
            && let Some(key) = find_covering_owned_span_key(spans, va, end)
        {
            let w = &spans[&key];
            w.used();
            let offset = va - key.0;
            return Some((
                Place {
                    handle: w.handle,
                    offset: (w.base_offset + offset) as u64,
                    wrap_offset: offset as u64,
                    gpu: w.gpu + offset as u64,
                    left: w.len - offset,
                    id: w.id,
                    wrap_id: w.wrap_id,
                },
                true,
            ));
        }
        let max_len = SPAN_MAX.load(Ordering::Relaxed) as usize;
        if len > max_len {
            return None;
        }
        let lowest = end.saturating_sub(max_len);
        let (&(start, _), w) = spans.range((lowest, 0)..=(va, usize::MAX)).rev().find(|&(&(s, l), _)| s + l >= end)?;
        w.used();
        let offset = va - start;
        Some((
            Place {
                handle: w.handle,
                offset: (w.base_offset + offset) as u64,
                wrap_offset: offset as u64,
                gpu: w.gpu + offset as u64,
                left: w.len - offset,
                id: w.id,
                wrap_id: w.wrap_id,
            },
            w.owned,
        ))
    };
    {
        let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = find_span(&spans) {
            return Some(p);
        }
    }
    // The run: wraps each starting where the last ended, up to `end`.
    let (&first, w) = map.range(..=va).next_back()?;
    let first_handle = w.handle;
    let first_base = w.base_offset;
    let first_gpu = w.gpu;
    let mut same_section = true;
    let mut next_base = w.base_offset + w.len;
    let mut run_end = first + w.len;
    while run_end < end {
        match map.get(&run_end) {
            Some(next) => {
                if next.handle != first_handle || next.base_offset != next_base {
                    same_section = false;
                }
                next_base = next.base_offset + next.len;
                run_end += next.len;
            }
            None => return None,
        }
    }
    loop {
        let (mut span_start, mut span_end, mut span_same_section) = (first, run_end, same_section);
        if canonical && may_overlap_owned_span_raw(span_start, span_end) {
            let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
            let (ms, me, overlapped) = coalesced_owned_bounds(map, &spans, span_start, span_end);
            if overlapped || (ms, me) != (span_start, span_end) {
                span_start = ms;
                span_end = me;
                span_same_section = false;
            }
        }
        let span_len = span_end - span_start;
        // Fast path: all views in the run are consecutive slices of the same
        // physical-section MTLBuffer. Record a virtual span (zero Metal wrap, zero
        // residency churn) so unmapping any constituent view still invalidates
        // slots/typed views made from it.
        let (mut wrap, new_handle) = if span_same_section {
            mark_wraps_used(map, span_start, span_end, true);
            (
                Wrap {
                    len: span_len,
                    handle: first_handle,
                    base_offset: first_base,
                    gpu: first_gpu,
                    id: None,
                    wrap_id: next_wrap_id(),
                    owned: false,
                    touched: AtomicBool::new(true),
                    lazy: AtomicBool::new(false),
                    last_used: AtomicU64::new(crate::frame::current()),
                },
                None,
            )
        } else {
            mark_wraps_used(map, span_start, span_end, !canonical);
            let m = super::metal()?;
            // mac (`WINMAC_PAGER_ARENA`): a span over steps of the pager's arena, said (the first of them).
            crate::pager::span_made(va, len, span_start, span_len);
            note_span_made(run_signature(map, span_start, span_end), span_len);
            let made = wrap_writable(m, span_start, span_len, false)?;
            (
                Wrap {
                    len: span_len,
                    handle: made.handle,
                    base_offset: 0,
                    gpu: made.gpu,
                    id: None,
                    wrap_id: next_wrap_id(),
                    owned: true,
                    touched: AtomicBool::new(true),
                    lazy: AtomicBool::new(false),
                    last_used: AtomicU64::new(crate::frame::current()),
                },
                Some((m, made.handle)),
            )
        };
        let (w_handle, w_base, w_gpu, w_len, w_wrap_id, w_owned) =
            (wrap.handle, wrap.base_offset, wrap.gpu, wrap.len, wrap.wrap_id, wrap.owned);
        let mut w_id = None;
        let mut retry = false;
        let mut superseded = Vec::new();
        let existing = {
            let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = find_span(&spans) {
                Some(p)
            } else if let Some(w) = spans.get(&(span_start, span_len)) {
                w.used();
                let offset = va - span_start;
                Some((
                    Place {
                        handle: w.handle,
                        offset: (w.base_offset + offset) as u64,
                        wrap_offset: offset as u64,
                        gpu: w.gpu + offset as u64,
                        left: w.len - offset,
                        id: w.id,
                        wrap_id: w.wrap_id,
                    },
                    w.owned,
                ))
            } else if w_owned && canonical && has_extending_owned_overlap(&spans, span_start, span_end) {
                retry = true;
                None
            } else {
                let is_owned_canon = w_owned && canonical;
                if is_owned_canon {
                    record_subsumed_wraps(map, &spans, span_start, span_len, w_wrap_id);
                    wrap.id = super::pages::take_over_pages(span_start as u64, span_len as u64, wrap.gpu, None);
                    w_id = wrap.id;
                    if wrap.id.is_some() {
                        superseded = take_superseded_owned_spans(&mut spans, span_start, span_end);
                    }
                }
                spans.insert((span_start, span_len), wrap);
                SPAN_MAX.fetch_max(span_len as u64, Ordering::AcqRel);
                if is_owned_canon {
                    sync_owned_index_from_spans(&spans);
                    OWNED_SPAN_EPOCH.fetch_add(1, Ordering::AcqRel);
                    MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
                }
                None
            }
        };
        if retry {
            if let Some((m, handle)) = new_handle {
                m.release(handle);
            }
            continue;
        }
        if let Some(p) = existing {
            // Another thread raced and inserted a covering span first; nobody
            // has seen `made.handle` yet, so release it immediately.
            if let Some((m, handle)) = new_handle {
                m.release(handle);
            }
            return Some(p);
        }
        retire_superseded_spans(superseded);
        let offset = va - span_start;
        return Some((
            Place {
                handle: w_handle,
                offset: (w_base + offset) as u64,
                wrap_offset: offset as u64,
                gpu: w_gpu + offset as u64,
                left: w_len - offset,
                id: w_id,
                wrap_id: w_wrap_id,
            },
            w_owned,
        ));
    }
}

/// `WINMAC_METAL_WRAP_FAST=1` (off unless set). A
/// wrap that overlaps none there is releases and changes no wrap, so it does
/// not need [`BUILDING`] for writing: it is added under the wraps' own lock.
/// Every wrap took `BUILDING` for writing, and every heap slot built on a
/// recording thread takes it for reading: while the world streams in (300
/// wraps a second) each recording thread stood 7 ms of a 49 ms frame waiting
/// to read it in `MetalHeap::sync_changed`, a third of the time it had work.
/// A slot that looked for the wrap just before it was added and missed is
/// made again by `wraps_arrived`, or by its own look at the wraps' epoch
/// after it noted the miss.
fn wrap_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_WRAP_FAST");
        if on {
            tracing::info!("WINMAC_METAL_WRAP_FAST=1: a wrap that overlaps no other is added without the slot builders' lock");
        }
        on
    })
}

/// Whether a wrap of `map` holds a byte of `[at, at + len)`.
fn has_overlap(map: &BTreeMap<usize, Wrap>, at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    map.range(at..end).next().is_some() || map.range(..at).next_back().is_some_and(|(&start, w)| start + w.len > at)
}

/// Registers a mapped physical-page view `[at, at + len)` backed by slice
/// `base_offset..base_offset + len` of an already-resident shared Metal buffer
/// `handle` (`gpu` is the slice's GPU address). No `newBufferWithBytesNoCopy`
/// call and no residency-set mutation occur.
pub(crate) fn wrap_slice(at: usize, len: usize, handle: Handle, base_offset: usize, gpu: u64) {
    if super::metal().is_none() || len == 0 || handle == 0 {
        return;
    }
    let mut fast = wrap_fast();
    loop {
        // mac: without the slot builders' lock while the range overlaps no wrap ([`wrap_fast`]).
        let _building = (!fast).then(|| BUILDING.write().unwrap_or_else(|e| e.into_inner()));
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&at)
            .is_some_and(|w| w.len == len && w.handle == handle && w.base_offset == base_offset && w.gpu == gpu)
        {
            return;
        }
        if fast && has_overlap(&map, at, len) {
            // Wraps to release: with the lock, from the start.
            fast = false;
            continue;
        }
        let removed = if fast { Removed::default() } else { remove_in(&mut map, at, len) };
        if !removed.is_empty() {
            drop(map);
            drop(_building);
            finish_removed(removed);
            continue;
        }
        let adj_touched = map.range(..at).next_back().is_some_and(|(&s, w)| s + w.len == at && w.touched.load(Ordering::Acquire))
            || map.get(&at.saturating_add(len)).is_some_and(|w| w.touched.load(Ordering::Acquire));
        // mac (`WINMAC_METAL_ALIAS_LAZY`): a view of a section whose buffer is not resident yet.
        let lazy = section_waits(handle);
        let id = super::pages::added(at as u64, len as u64, gpu, lazy.then_some(handle));
        map.insert(
            at,
            Wrap {
                len,
                handle,
                base_offset,
                gpu,
                id,
                wrap_id: next_wrap_id(),
                owned: false,
                touched: AtomicBool::new(false),
                lazy: AtomicBool::new(lazy),
                last_used: AtomicU64::new(crate::frame::current()),
            },
        );
        prune_unwired_overlap(at, len);
        WRAPPED.fetch_add(len as u64, Ordering::Relaxed);
        WRAP_EPOCH.fetch_add(1, Ordering::Release);
        if adj_touched {
            MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        WRAPS_MADE[4][0].fetch_add(1, Ordering::Relaxed);
        WRAPS_MADE[4][1].fetch_add(len as u64, Ordering::Relaxed);
        drop(map);
        drop(_building);
        crate::descriptor::metal::wraps_arrived(at as u64, len as u64);
        return;
    }
}

/// mac, diagnostics: wraps made that are buffers of their own (each one an
/// allocation added to the residency set), by who asked: the title's commits
/// (`crate::title_memory_committed`), mapped views of physical pages that
/// are not slices of a Metal-backed section (`crate::physical_runs::mapped`),
/// the lists' own memory, others; calls and bytes, since the last
/// [`take_wrap_counts`]. And the mapped views that are slices (no allocation).
static WRAPS_MADE: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];

/// [`WRAPS_MADE`], taken: `(calls, bytes)` for commits, mapped views, lists,
/// others and slices.
pub(crate) fn take_wrap_counts() -> [(u64, u64); 5] {
    std::array::from_fn(|i| (WRAPS_MADE[i][0].swap(0, Ordering::Relaxed), WRAPS_MADE[i][1].swap(0, Ordering::Relaxed)))
}

/// Wraps `len` bytes of committed memory at `at` (page-aligned), unless a
/// wrap already starts there with that length. Ranges overlapping older
/// wraps replace them (the memory was released and committed again).
#[track_caller]
pub(crate) fn wrap(at: usize, len: usize) {
    let Some(m) = super::metal() else { return };
    if len == 0 {
        return;
    }
    let asked = std::panic::Location::caller().file();
    let who = if asked.ends_with("lib.rs") {
        0
    } else if asked.ends_with("physical_runs.rs") {
        1
    } else if asked.contains("list") {
        2
    } else {
        3
    };
    // mac: a large commit of the title's as steps that are resident once
    // used (`lazy_residency`).
    if who == 0 && len >= LAZY_MIN && lazy_residency() {
        SPLIT.lock().unwrap_or_else(|e| e.into_inner()).insert(at, len);
        for from in (at..at + len).step_by(LAZY_STEP) {
            wrap_range(m, from, (at + len - from).min(LAZY_STEP), who, true);
        }
        return;
    }
    wrap_range(m, at, len, who, false);
}

/// mac (`WINMAC_PAGER_ARENA`, `crate::pager`): a step of the pager's arena,
/// committed just now, wrapped; with `lazy` as a step of a large commit is:
/// not resident until used, where `WINMAC_METAL_LAZY_RESIDENCY` is on.
pub(crate) fn wrap_step(at: usize, len: usize, lazy: bool) {
    let Some(m) = super::metal() else { return };
    wrap_range(m, at, len, 0, lazy && lazy_residency());
}

/// mac (`crate::pager`): whether the wrap that starts at `at` is one, and
/// its buffer still not resident (nothing has handed it to GPU work).
pub(crate) fn step_waits(at: usize) -> bool {
    WRAPS.read().unwrap_or_else(|e| e.into_inner()).get(&at).is_some_and(|w| w.lazy.load(Ordering::Acquire))
}

/// [`wrap`]'s one range; `lazy`: its buffer is not resident until used.
fn wrap_range(m: &super::Metal, at: usize, len: usize, who: usize, lazy: bool) {
    let mut fast = wrap_fast();
    loop {
        // mac: without the slot builders' lock while the range overlaps no wrap ([`wrap_fast`]).
        let _building = (!fast).then(|| BUILDING.write().unwrap_or_else(|e| e.into_inner()));
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        if map.get(&at).is_some_and(|w| w.len == len) {
            return;
        }
        if fast && has_overlap(&map, at, len) {
            // Wraps to release: with the lock, from the start.
            fast = false;
            continue;
        }
        // Remove any overlapping wraps before waiting for the GPU so no new
        // submission or heap mirror can pick them up while we drain.
        let removed = if fast { Removed::default() } else { remove_in(&mut map, at, len) };
        if !removed.is_empty() {
            drop(map);
            drop(_building);
            finish_removed(removed);
            continue;
        }
        let wrapped = match wrap_writable(m, at, len, lazy) {
            Some(w) => {
                let adj_touched = map.range(..at).next_back().is_some_and(|(&s, prev)| s + prev.len == at && prev.touched.load(Ordering::Acquire))
                    || map.get(&at.saturating_add(len)).is_some_and(|next| next.touched.load(Ordering::Acquire));
                if lazy {
                    LAZY[0].fetch_add(1, Ordering::Relaxed);
                    LAZY[3].fetch_add(len as u64, Ordering::Relaxed);
                }
                let id = super::pages::added(at as u64, len as u64, w.gpu, lazy.then_some(w.handle));
                map.insert(
                    at,
                    Wrap {
                        len,
                        handle: w.handle,
                        base_offset: 0,
                        gpu: w.gpu,
                        id,
                        wrap_id: next_wrap_id(),
                        owned: true,
                        touched: AtomicBool::new(false),
                        lazy: AtomicBool::new(lazy),
                        last_used: AtomicU64::new(crate::frame::current()),
                    },
                );
                prune_unwired_overlap(at, len);
                WRAPPED.fetch_add(len as u64, Ordering::Relaxed);
                WRAP_EPOCH.fetch_add(1, Ordering::Release);
                if adj_touched {
                    MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
                }
                WRAPS_MADE[who][0].fetch_add(1, Ordering::Relaxed);
                WRAPS_MADE[who][1].fetch_add(len as u64, Ordering::Relaxed);
                true
            }
            None => {
                if REFUSED.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::warn!(at = format_args!("{at:#x}"), len, "metal: title memory could not be wrapped");
                }
                false
            }
        };
        drop(map);
        drop(_building);
        if wrapped {
            crate::descriptor::metal::wraps_arrived(at as u64, len as u64);
        }
        return;
    }
}

/// Releases every wrap that overlaps `[at, at + len)` (`len` 0: the wrap
/// starting at `at`). Before the memory is released or unmapped.
///
/// The GPU runs behind the title: work submitted before the title unmaps
/// memory may not have run yet, and it reaches the memory's physical pages
/// through the wrap, which the title may map elsewhere next for its own
/// data. So everything submitted runs first. On the D3D12 path such writes
/// land in copies of title memory instead.
/// Wraps `[at, at + len)` of title memory for the GPU with every page
/// temporarily writable so Metal maps the pages read-write in the GPU MMU
/// even when the write watch currently guards them read-only.
fn wrap_writable(m: &super::Metal, at: usize, len: usize, lazy: bool) -> Option<super::Wrapped> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualProtect, VirtualQuery,
    };
    let end = at.saturating_add(len);
    let mut changed = Vec::new();
    let mut here = at;
    while here < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        if unsafe { VirtualQuery(here as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let region_end = (info.BaseAddress as usize + info.RegionSize).min(end);
        if info.State == MEM_COMMIT && info.Protect != PAGE_READWRITE && info.Protect != PAGE_EXECUTE_READWRITE {
            let mut old = 0;
            // SAFETY: committed title memory, given its protection back below.
            if unsafe { VirtualProtect(here as *const _, region_end - here, PAGE_READWRITE, &mut old) } != 0 {
                changed.push((here, region_end - here, old));
            }
        }
        here = region_end.max(here + 1);
    }
    let made = if lazy { m.wrap_deferred(at as *const u8, len) } else { m.wrap(at as *const u8, len) };
    for (from, bytes, old) in changed {
        let mut was = 0;
        // SAFETY: as above.
        unsafe { VirtualProtect(from as *const _, bytes, old, &mut was) };
        // Any CPU write that landed while the page was temporarily read-write
        // did not fault into `watch`; mark trackers over the range dirty.
        crate::watch::notify_written(from, bytes);
    }
    made
}

/// Taken shared while a heap slot is built from title memory (the wrap
/// found, its texture buffer made or reused, the slot noted as made from
/// it: `descriptor::metal`), and exclusively before wraps are released, so
/// that a release cannot fall between those steps. One did: it left a slot
/// with a texture buffer whose buffer had left the residency set, and the
/// GPU faulted on it (deterministic per run, never alone in a test).
pub(crate) static BUILDING: RwLock<()> = RwLock::new(());

/// Metal objects over title memory that went (wraps, spans, their texture
/// buffers), with the frame they went in: lists the title recorded before
/// and submits after may still name them (copies, root views, vertex and
/// index buffers, indirect arguments take their GPU addresses when
/// recorded), so they are released only a few frames on, once the GPU has
/// run everything submitted by then.
static GRAVE: Mutex<VecDeque<(u64, Gone)>> = Mutex::new(VecDeque::new());

/// What [`GRAVE`] keeps: a Metal object, a superseded page-table pair id, or
/// memory of ours to free.
enum Gone {
    Object(super::Handle),
    Memory(usize),
    Pair { id: u32, va: u64, len: u64 },
}

/// Frames a gone object waits before its release.
const GRAVE_FRAMES: u64 = 4;

/// Releases `handle` once no list may still name it ([`GRAVE`]).
pub(crate) fn bury(handle: super::Handle) {
    // Named by a recorded segment or in-flight submission: released once none does.
    {
        let mut state = PIN_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = state.get_or_insert_with(PinState::default);
        if state.counts.contains_key(&handle) {
            state.buried.insert(handle);
            return;
        }
    }
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).push_back((crate::frame::current(), Gone::Object(handle)));
}

/// Releases a texture buffer view over title memory once no list may still name it.
pub(crate) fn bury_view(handle: super::Handle) {
    bury(handle);
}

/// Releases a wrap or span once no list may still name it.
fn bury_wrap(w: &Wrap) {
    bury(w.handle);
}

/// Frees memory of ours at `at` (a `VirtualAlloc`) once no list may still
/// read it, as [`bury`] releases objects.
pub(crate) fn bury_memory(at: *mut u8) {
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).push_back((crate::frame::current(), Gone::Memory(at as usize)));
}

/// Clears and recycles a superseded span's page-table pair id once no
/// in-flight GPU work may still index it ([`GRAVE`]).
fn bury_pair(id: u32, va: u64, len: u64) {
    GRAVE.lock().unwrap_or_else(|e| e.into_inner()).push_back((crate::frame::current(), Gone::Pair { id, va, len }));
}

/// Objects lists or in-flight submissions still name, under one lock so
/// `bury`, `Pins::drop` and `reap` cannot race between pin counts and the
/// buried set.
#[derive(Default)]
struct PinState {
    counts: std::collections::HashMap<super::Handle, u32>,
    buried: std::collections::HashSet<super::Handle>,
}

static PIN_STATE: Mutex<Option<PinState>> = Mutex::new(None);

/// The objects one recorded segment or in-flight submission names (wraps
/// and spans), each pinned once until dropped.
#[derive(Default)]
pub(crate) struct Pins {
    handles: std::collections::HashSet<super::Handle>,
    /// True if any `translate` / `translate_root_view` missed or crossed a gap
    /// during this `collecting` scope.
    pub(crate) had_miss: bool,
}

impl Pins {
    /// Merges pins already acquired in `other` into `self`, releasing
    /// duplicate pin counts.
    pub(crate) fn extend_from(&mut self, mut other: Pins) {
        self.had_miss |= other.had_miss;
        if other.handles.is_empty() {
            return;
        }
        let mut duplicates = Vec::new();
        for h in other.handles.drain() {
            if !self.handles.insert(h) {
                duplicates.push(h);
            }
        }
        if !duplicates.is_empty() {
            unpin_handles(duplicates);
        }
    }
}

fn unpin_handles(handles: impl IntoIterator<Item = super::Handle>) {
    let mut to_grave = Vec::new();
    {
        let mut state = PIN_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = state.get_or_insert_with(PinState::default);
        for h in handles {
            if let Some(n) = state.counts.get_mut(&h) {
                *n -= 1;
                if *n == 0 {
                    state.counts.remove(&h);
                    if state.buried.remove(&h) {
                        to_grave.push(h);
                    }
                }
            }
        }
    }
    if to_grave.is_empty() {
        return;
    }
    let frame = crate::frame::current();
    let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
    for h in to_grave {
        grave.push_back((frame, Gone::Object(h)));
    }
}

impl Drop for Pins {
    fn drop(&mut self) {
        if !self.handles.is_empty() {
            unpin_handles(self.handles.drain());
        }
    }
}

thread_local! {
    /// Wraps `translate` pinned while a list records or resolves (`collecting`).
    static SINK: std::cell::RefCell<Option<Pins>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f`, returning with its result the wraps and spans `translate`
/// found and pinned meanwhile on this thread.
pub(crate) fn collecting<R>(f: impl FnOnce() -> R) -> (R, Pins) {
    let mut pins = Pins::default();
    let r = collecting_into(&mut pins, f);
    (r, pins)
}

/// Runs `f`, pinning wraps and spans `translate` finds directly into `pins`
/// so handles already pinned by the current segment skip `PIN_STATE` entirely.
pub(crate) fn collecting_into<R>(pins: &mut Pins, f: impl FnOnce() -> R) -> R {
    struct Guard<'a> {
        dst: &'a mut Pins,
        outer: Option<Pins>,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            if let Some(p) = SINK.with(|s| std::mem::replace(&mut *s.borrow_mut(), self.outer.take())) {
                *self.dst = p;
            }
        }
    }
    let taken = std::mem::take(pins);
    let outer = SINK.with(|s| s.borrow_mut().replace(taken));
    let _guard = Guard { dst: pins, outer };
    f()
}

fn note_miss() {
    SINK.with(|s| {
        if let Some(pins) = s.borrow_mut().as_mut() {
            pins.had_miss = true;
        }
    });
}

/// mac: pins `handle` as [`translate`] does when it finds it (a slot written from a kept buffer entry, which skips
/// the lookup).
pub(crate) fn pin(handle: super::Handle) {
    collect(handle);
}

fn collect(handle: super::Handle) {
    SINK.with(|s| {
        if let Some(pins) = s.borrow_mut().as_mut()
            && pins.handles.insert(handle)
        {
            let mut state = PIN_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let state = state.get_or_insert_with(PinState::default);
            *state.counts.entry(handle).or_default() += 1;
        }
    });
}

/// Each present's frame and the serial submitted by then, oldest first.
static PRESENTS: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());

/// Deferred unmap cleanup waiting for its GPU submission token to complete so
/// no in-flight shader can observe a reused page-table pair slot, a cleared
/// page-table entry, or a cleared descriptor heap slot.
struct DeferredUnmap {
    token: u64,
    ids: Vec<u32>,
    retired_unmaps: Vec<(u32, u64, u64)>,
    deferred_slots: crate::descriptor::metal::DeferredSlots,
}

static DEFERRED_UNMAPS: Mutex<VecDeque<DeferredUnmap>> = Mutex::new(VecDeque::new());

fn drain_deferred_ids() {
    super::queue::advance_finished_tokens();
    let mut ready_ids = Vec::new();
    let mut ready_retired = Vec::new();
    let mut ready_slots = Vec::new();
    {
        let mut q = DEFERRED_UNMAPS.lock().unwrap_or_else(|e| e.into_inner());
        while q.front().is_some_and(|entry| super::queue::token_finished(entry.token)) {
            if let Some(entry) = q.pop_front() {
                ready_ids.extend(entry.ids);
                ready_retired.extend(entry.retired_unmaps);
                ready_slots.extend(entry.deferred_slots);
            }
        }
    }
    if !ready_ids.is_empty() {
        super::pages::free_ids(&ready_ids);
    }
    if !ready_retired.is_empty() {
        super::pages::finish_deferred_unmaps(&ready_retired);
    }
    if !ready_slots.is_empty() {
        crate::descriptor::metal::finish_forgotten_slots(ready_slots);
    }
}

/// The newest frame all of whose submitted work the GPU has run, as [`reap`]
/// last found it (0 before any has).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// The newest frame all of whose submitted work the GPU has run: what was
/// submitted in it or before it (an upload, say) has been done, and any list
/// that has not run yet was submitted after it.
pub(crate) fn finished_frame() -> u64 {
    FINISHED.load(Ordering::Relaxed)
}

/// `WINMAC_METAL_ASYNC_REAP=1`: opt-in background worker (`winmac-metal-reap`)
/// that drains `GRAVE`, deferred unmaps, and periodic eviction off the submit
/// thread so `m.completed()` / `m.release()` / `VirtualFree` do not stall frame
/// pacing.
fn async_reap_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_ASYNC_REAP");
        if on {
            tracing::info!("WINMAC_METAL_ASYNC_REAP=1: offloading grave reaping and periodic eviction to winmac-metal-reap");
        }
        on
    })
}

#[derive(Default)]
struct ReapPending {
    presents: Vec<(u64, u64)>,
    latest_frame: u64,
    run_governor: bool,
    run_evict_tex: bool,
    run_evict_typed: bool,
}

struct ReapBatch {
    presents: Vec<(u64, u64)>,
    latest_frame: u64,
    run_governor: bool,
    run_evict_tex: bool,
    run_evict_typed: bool,
}

struct AsyncReapQueue {
    state: Mutex<ReapPending>,
    cvar: std::sync::Condvar,
    stopping: AtomicBool,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AsyncReapQueue {
    const fn new() -> Self {
        Self {
            state: Mutex::new(ReapPending {
                presents: Vec::new(),
                latest_frame: 0,
                run_governor: false,
                run_evict_tex: false,
                run_evict_typed: false,
            }),
            cvar: std::sync::Condvar::new(),
            stopping: AtomicBool::new(false),
            handle: Mutex::new(None),
        }
    }

    fn enqueue(&self, frame: u64, last_serial: u64, run_evict_tex: bool, run_evict_typed: bool) {
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if frame > st.latest_frame {
            st.latest_frame = frame;
        }
        st.run_governor = true;
        st.run_evict_tex |= run_evict_tex;
        st.run_evict_typed |= run_evict_typed;
        st.presents.push((frame, last_serial));
        self.cvar.notify_one();
    }

    fn take_batch(&self) -> Option<ReapBatch> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.stopping.load(Ordering::Acquire) {
                return None;
            }
            if !st.presents.is_empty() {
                let presents = std::mem::take(&mut st.presents);
                let batch = ReapBatch {
                    presents,
                    latest_frame: st.latest_frame,
                    run_governor: st.run_governor,
                    run_evict_tex: st.run_evict_tex,
                    run_evict_typed: st.run_evict_typed,
                };
                st.run_governor = false;
                st.run_evict_tex = false;
                st.run_evict_typed = false;
                return Some(batch);
            }
            st = self.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn start<F>(&self, worker: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let mut slot = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() || self.stopping.load(Ordering::Acquire) {
            return;
        }
        if let Ok(h) = std::thread::Builder::new()
            .name("winmac-metal-reap".into())
            .spawn(worker)
        {
            *slot = Some(h);
        }
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.cvar.notify_all();
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = h {
            let _ = h.join();
        }
    }
}

static ASYNC_REAP: AsyncReapQueue = AsyncReapQueue::new();

/// Signals the optional async reap worker to exit and joins it cleanly.
#[allow(dead_code)]
pub(crate) fn stop_reap_worker() {
    ASYNC_REAP.stop();
}

fn reap_batch(
    presents: &[(u64, u64)],
    latest_frame: u64,
    run_governor: bool,
    run_evict_tex: bool,
    run_evict_typed: bool,
) {
    // mac (`WINMAC_METAL_GOVERNOR`): the device's memory, looked at once a frame; past its target the pass runs
    // without waiting for its turn.
    let for_target = if run_governor {
        super::governor::look(latest_frame)
    } else {
        false
    };
    if (run_evict_tex || for_target) && latest_frame > 0 {
        super::texture::evict_unused(latest_frame);
    }
    if (run_evict_typed || for_target) && latest_frame > 0 {
        crate::descriptor::metal::evict_unused_typed(latest_frame);
        evict_cold_unexposed_wraps(latest_frame);
    }
    let Some(m) = super::metal() else { return };
    let done = m.completed();
    drain_deferred_ids();
    // The newest present whose work has all run.
    let mut finished = None;
    {
        let mut queue = PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
        for &(frame, last_serial) in presents {
            queue.push_back((frame, last_serial));
        }
        while queue.front().is_some_and(|&(_, serial)| serial <= done) {
            finished = queue.pop_front().map(|(f, _)| f);
        }
    }
    let Some(finished) = finished else { return };
    FINISHED.store(finished, Ordering::Relaxed);
    let mut popped = Vec::new();
    {
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        while grave.front().is_some_and(|&(at, _)| at + GRAVE_FRAMES <= finished) {
            if let Some((_, item)) = grave.pop_front() {
                popped.push(item);
            }
        }
    }
    if popped.is_empty() {
        return;
    }
    let mut objects = Vec::new();
    let mut memories = Vec::new();
    let mut pairs = Vec::new();
    for item in popped {
        match item {
            Gone::Object(h) => objects.push(h),
            Gone::Memory(at) => memories.push(at),
            Gone::Pair { id, va, len } => pairs.push((id, va, len)),
        }
    }
    // Never release a handle that is still pinned; move it to `buried` so
    // it returns to the grave once its last pin drops.
    if !objects.is_empty() {
        let mut state = PIN_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = state.get_or_insert_with(PinState::default);
        objects.retain(|&h| {
            if state.counts.contains_key(&h) {
                state.buried.insert(h);
                false
            } else {
                true
            }
        });
    }
    for handle in objects {
        m.release(handle);
    }
    for at in memories {
        // SAFETY: memory of ours, no longer read.
        unsafe { windows_sys::Win32::System::Memory::VirtualFree(at as *mut _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) };
    }
    if !pairs.is_empty() {
        let mut to_free = Vec::with_capacity(pairs.len());
        let mut to_finish = Vec::with_capacity(pairs.len());
        for (id, va, len) in pairs {
            let (live, deferred) = super::pages::unmap_pair_deferred(id);
            if deferred {
                to_finish.push((id, va, len));
            } else if live {
                to_free.push(id);
            }
        }
        super::pages::free_ids(&to_free);
        super::pages::finish_deferred_unmaps(&to_finish);
    }
}

/// Once a frame: releases what went [`GRAVE_FRAMES`] frames or more before
/// a frame whose submitted work the GPU has run (it runs frames behind:
/// waiting for all of it to be done, the grave never emptied).
pub(crate) fn reap(frame: u64, last_serial: u64) {
    let evict_tex = frame > 0 && frame.is_multiple_of(15);
    let evict_typed = frame > 0 && frame.is_multiple_of(30);
    if async_reap_on() {
        if ASYNC_REAP.stopping.load(Ordering::Acquire) || super::metal().is_none() {
            return;
        }
        ASYNC_REAP.start(|| {
            // SAFETY: a plain priority change on our own worker thread.
            unsafe {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            while let Some(batch) = ASYNC_REAP.take_batch() {
                reap_batch(
                    &batch.presents,
                    batch.latest_frame,
                    batch.run_governor,
                    batch.run_evict_tex,
                    batch.run_evict_typed,
                );
            }
        });
        ASYNC_REAP.enqueue(frame, last_serial, evict_tex, evict_typed);
        return;
    }
    reap_batch(&[(frame, last_serial)], frame, true, evict_tex, evict_typed);
}

/// Waits for the GPU to finish the work submitted so far, however long it
/// takes: the title reuses unmapped pages for its own data, so work still
/// to run there would write over it. Stops early only once the GPU has failed
/// a command buffer since it began (a queue in an error state may not move).
fn wait_for_gpu() {
    wait_for_serial(super::queue::pending_token());
}

/// Waits until the GPU has finished submission token `token` (with the same
/// error-state bailout as [`wait_for_gpu`]).
pub(crate) fn wait_for_serial(token: u64) {
    let Some(serial) = super::queue::serial_for_token(token) else { return };
    let Some(m) = super::metal() else { return };
    if m.completed() >= serial {
        super::queue::advance_finished_tokens();
        return;
    }
    let (started, errors) = (std::time::Instant::now(), m.errors());
    while m.completed() < serial {
        if m.errors() > 0 {
            // Once Metal enters an error state, encodeSignalEvent does not fire
            // on ignored command buffers even though completion handlers still
            // advance `m.completed()`. Avoid stalling 2 s per unmap.
            std::thread::sleep(std::time::Duration::from_millis(1));
            if m.errors() != errors || started.elapsed() > std::time::Duration::from_millis(200) {
                break;
            }
            continue;
        }
        if m.wait(serial, std::time::Duration::from_secs(2)) >= serial {
            break;
        }
        if m.errors() != errors {
            break;
        }
        // A submission that never finishes holds this thread, and with it
        // The title, for good and without a word: say so while waiting.
        let waited = started.elapsed().as_secs();
        if waited >= 4 && waited % 10 < 2 {
            tracing::warn!(
                serial,
                completed = m.completed(),
                seconds = waited,
                "metal: an unmapping is still waiting for the GPU to finish a submission"
            );
        }
    }
    super::queue::advance_finished_tokens();
    let waited = started.elapsed();
    if waited > std::time::Duration::from_secs(2) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 10 {
            tracing::warn!(ms = waited.as_secs_f64() * 1e3, "metal: an unmapping waited over 2 s for the GPU");
        }
    }
}

#[derive(Default)]
struct Removed {
    any_unmapped: bool,
    /// True if any removed wrap or span was ever handed out via `translate`
    /// or exposed in a page table, so in-flight GPU work may still access its
    /// physical pages or page-table id.
    needs_wait: bool,
    wraps: Vec<Wrap>,
    ids: Vec<u32>,
    retired_unmaps: Vec<(u32, u64, u64)>,
    views: Vec<Handle>,
    deferred_slots: crate::descriptor::metal::DeferredSlots,
}

impl Removed {
    fn is_empty(&self) -> bool {
        !self.any_unmapped
            && self.wraps.is_empty()
            && self.ids.is_empty()
            && self.retired_unmaps.is_empty()
            && self.views.is_empty()
            && self.deferred_slots.is_empty()
    }
}

/// mac: GPU waits on unmapping title memory, for the frame summary: (waits,
/// ns waited). In a 2026-12-04 city run on a 24 GB M5 Pro there were none.
static UNMAP_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// (waits, ms waited) since the last call.
pub(crate) fn take_unmap_waits() -> (u64, f64) {
    (UNMAP_WAITS[0].swap(0, Ordering::Relaxed), UNMAP_WAITS[1].swap(0, Ordering::Relaxed) as f64 / 1e6)
}

/// `WINMAC_METAL_EVICT_IDLE_WRAPS=1`: opt-in eviction of cold, untouched,
/// unexposed owned `WRAPS` entries under governor pressure, recorded in
/// `UNWIRED_WRAPS` so later accesses re-wrap transparently.
fn evict_idle_wraps_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_EVICT_IDLE_WRAPS");
        if on {
            tracing::info!("WINMAC_METAL_EVICT_IDLE_WRAPS=1: unwiring cold unexposed owned wraps under pressure");
        }
        on
    })
}

/// Leaf lock strictly below `WRAPS`: `(start -> len)` ranges of cold owned
/// wraps unwired under pressure so `try_rewrap_unwired` can restore them on
/// demand if accessed later.
static UNWIRED_WRAPS: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());
static UNWIRED_WRAPS_LEN: AtomicUsize = AtomicUsize::new(0);

fn prune_unwired_overlap_in(unwired: &mut BTreeMap<usize, usize>, start: usize, len: usize) {
    if len == 0 || unwired.is_empty() {
        return;
    }
    let end = start.saturating_add(len);
    let keys: Vec<usize> = unwired
        .range(..end)
        .rev()
        .take_while(|&(&s, &l)| s.saturating_add(l) > start)
        .map(|(&s, _)| s)
        .collect();
    for k in keys {
        unwired.remove(&k);
    }
}

fn find_unwired_covering_in(unwired: &BTreeMap<usize, usize>, va: usize) -> Option<(usize, usize)> {
    unwired
        .range(..=va)
        .next_back()
        .and_then(|(&s, &l)| (s.saturating_add(l) > va).then_some((s, l)))
}

fn prune_unwired_overlap(start: usize, len: usize) {
    if len == 0 || UNWIRED_WRAPS_LEN.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut unwired = UNWIRED_WRAPS.write().unwrap_or_else(|e| e.into_inner());
    prune_unwired_overlap_in(&mut unwired, start, len);
    UNWIRED_WRAPS_LEN.store(unwired.len(), Ordering::Release);
}

fn find_unwired_covering(va: usize) -> Option<(usize, usize)> {
    if UNWIRED_WRAPS_LEN.load(Ordering::Acquire) == 0 {
        return None;
    }
    let unwired = UNWIRED_WRAPS.read().unwrap_or_else(|e| e.into_inner());
    find_unwired_covering_in(&unwired, va)
}

#[derive(Clone, Copy)]
struct ColdWrapCandidate {
    start: usize,
    len: usize,
    wrap_id: u64,
    page_id: Option<u32>,
    owned: bool,
    lazy: bool,
    touched: bool,
    last_used: u64,
}

fn select_cold_unexposed_wraps(
    entries: &[ColdWrapCandidate],
    frame: u64,
    min_age: u64,
    exposed_or_covered: &std::collections::HashSet<u32>,
    pinned_wids: &std::collections::HashSet<u64>,
    max_evict: usize,
) -> Vec<(usize, usize, u64)> {
    let mut eligible: Vec<(u64, usize, usize, u64)> = entries
        .iter()
        .filter(|c| {
            c.owned
                && !c.lazy
                && !c.touched
                && frame.saturating_sub(c.last_used) >= min_age
                && !c.page_id.is_some_and(|id| exposed_or_covered.contains(&id))
                && !pinned_wids.contains(&c.wrap_id)
        })
        .map(|c| (c.last_used, c.start, c.len, c.wrap_id))
        .collect();
    eligible.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.2.cmp(&a.2)));
    eligible.into_iter().take(max_evict).map(|(_, s, l, wid)| (s, l, wid)).collect()
}

fn evict_cold_unexposed_wraps(frame: u64) {
    if !evict_idle_wraps_on() || super::governor::over() == 0 {
        return;
    }
    const MIN_AGE: u64 = 300;
    const MAX_EVICT_WRAPS: usize = 32;
    let cands: Vec<ColdWrapCandidate> = {
        let map = WRAPS.read().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (&start, w) in map.iter() {
            if !w.owned || w.lazy.load(Ordering::Acquire) || w.touched.load(Ordering::Acquire) {
                continue;
            }
            let last_used = w.last_used.load(Ordering::Relaxed);
            if frame.saturating_sub(last_used) < MIN_AGE {
                continue;
            }
            out.push(ColdWrapCandidate {
                start,
                len: w.len,
                wrap_id: w.wrap_id,
                page_id: w.id,
                owned: true,
                lazy: false,
                touched: false,
                last_used,
            });
        }
        out
    };
    if cands.is_empty() {
        return;
    }
    let page_ids: Vec<u32> = cands.iter().filter_map(|c| c.page_id).collect();
    let wids: Vec<u64> = cands.iter().map(|c| c.wrap_id).collect();
    let exposed = super::pages::exposed_or_covered_ids(&page_ids);
    let pinned = crate::descriptor::metal::live_uses_in_batch(&wids);
    let chosen = select_cold_unexposed_wraps(&cands, frame, MIN_AGE, &exposed, &pinned, MAX_EVICT_WRAPS);
    if chosen.is_empty() {
        return;
    }
    let mut retired_handles: Vec<Handle> = Vec::new();
    let mut live_ids: Vec<u32> = Vec::new();
    let mut deferred_unmaps: Vec<(u32, u64, u64)> = Vec::new();
    {
        let _building = BUILDING.write().unwrap_or_else(|e| e.into_inner());
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        let mut still_ok = Vec::with_capacity(chosen.len());
        let mut recheck_pids = Vec::with_capacity(chosen.len());
        let mut recheck_wids = Vec::with_capacity(chosen.len());
        for (start, len, wid) in chosen {
            let Some(w) = map.get(&start) else { continue };
            if w.wrap_id != wid
                || w.len != len
                || !w.owned
                || w.lazy.load(Ordering::Acquire)
                || w.touched.load(Ordering::Acquire)
                || frame.saturating_sub(w.last_used.load(Ordering::Relaxed)) < MIN_AGE
            {
                continue;
            }
            if let Some(pid) = w.id {
                recheck_pids.push(pid);
            }
            recheck_wids.push(wid);
            still_ok.push((start, len, wid));
        }
        if still_ok.is_empty() {
            return;
        }
        let exposed2 = super::pages::exposed_or_covered_ids(&recheck_pids);
        let pinned2 = crate::descriptor::metal::live_uses_in_batch(&recheck_wids);
        let mut unwired_ranges = Vec::new();
        let mut total_bytes = 0u64;
        for (start, len, wid) in still_ok {
            let Some(w) = map.get(&start) else { continue };
            if w.id.is_some_and(|id| exposed2.contains(&id)) || pinned2.contains(&wid) {
                continue;
            }
            if let Some(w) = map.remove(&start) {
                if let Some(id) = w.id {
                    let (live, _exposed, deferred) = super::pages::unmap_deferred(
                        id,
                        start as u64,
                        len as u64,
                        false,
                        |lo, hi| best_for_page_fast(&map, lo as usize, hi as usize),
                    );
                    if deferred {
                        deferred_unmaps.push((id, start as u64, len as u64));
                    } else if live {
                        live_ids.push(id);
                    }
                }
                total_bytes = total_bytes.saturating_add(len as u64);
                unwired_ranges.push((start, len));
                retired_handles.push(w.handle);
            }
        }
        if retired_handles.is_empty() {
            return;
        }
        WRAPPED.fetch_sub(total_bytes, Ordering::Relaxed);
        WRAP_EPOCH.fetch_add(1, Ordering::Release);
        MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
        let mut unwired = UNWIRED_WRAPS.write().unwrap_or_else(|e| e.into_inner());
        for (s, l) in unwired_ranges {
            prune_unwired_overlap_in(&mut unwired, s, l);
            unwired.insert(s, l);
        }
        UNWIRED_WRAPS_LEN.store(unwired.len(), Ordering::Release);
    }
    if !live_ids.is_empty() || !deferred_unmaps.is_empty() {
        let token = super::queue::pending_token();
        if super::queue::token_finished(token) {
            super::pages::free_ids(&live_ids);
            super::pages::finish_deferred_unmaps(&deferred_unmaps);
        } else {
            DEFERRED_UNMAPS.lock().unwrap_or_else(|e| e.into_inner()).push_back(DeferredUnmap {
                token,
                ids: live_ids,
                retired_unmaps: deferred_unmaps,
                deferred_slots: Vec::new(),
            });
        }
    }
    for handle in retired_handles {
        bury(handle);
    }
}

fn try_rewrap_unwired(va: u64) -> bool {
    if UNWIRED_WRAPS_LEN.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some((orig_s, orig_l)) = find_unwired_covering(va as usize) else {
        return false;
    };
    let Some(m) = super::metal() else {
        return false;
    };
    let orig_e = orig_s.saturating_add(orig_l);
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    let mut cur = orig_s;
    let mut ok = orig_l > 0 && orig_e > orig_s;
    while ok && cur < orig_e {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: query of our own address space.
        if unsafe { VirtualQuery(cur as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            ok = false;
            break;
        }
        let prot_ok = (info.Protect & (PAGE_GUARD | PAGE_NOACCESS)) == 0
            && (info.Protect & (PAGE_READWRITE | PAGE_READONLY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE)) != 0;
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if info.State != MEM_COMMIT || info.Type != MEM_PRIVATE || !prot_ok || region_end <= cur {
            ok = false;
            break;
        }
        cur = region_end;
    }
    if !ok {
        prune_unwired_overlap(orig_s, orig_l);
        return false;
    }
    wrap_range(m, orig_s, orig_l, 0, false);
    true
}

fn finish_removed(removed: Removed) {
    // Wait for every command buffer submitted before removal only when a
    // removed wrap/span was ever exposed to GPU work (`translate` or page table).
    // Wraps that were never referenced by the GPU (e.g. CPU-detiled textures
    // and unused streaming pages) cannot be touched by in-flight commands.
    if removed.needs_wait {
        let started = std::time::Instant::now();
        wait_for_gpu();
        UNMAP_WAITS[0].fetch_add(1, Ordering::Relaxed);
        UNMAP_WAITS[1].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    super::pages::free_ids(&removed.ids);
    super::pages::finish_deferred_unmaps(&removed.retired_unmaps);
    crate::descriptor::metal::finish_forgotten_slots(removed.deferred_slots);
    for v in removed.views {
        bury_view(v);
    }
    for w in &removed.wraps {
        bury_wrap(w);
    }
}

pub(crate) fn unwrap(at: usize, len: usize) {
    if super::metal().is_none() {
        return;
    }
    let removed = {
        let _building = BUILDING.write().unwrap_or_else(|e| e.into_inner());
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        let len = if len == 0 { whole(&map, at) } else { len };
        remove_in(&mut map, at, len)
    };
    if !removed.is_empty() {
        // The title gives the pages to other data once its unmapping returns:
        // remove first so no newly submitted work can resolve them, then drain
        // everything already submitted before returning.
        finish_removed(removed);
    }
}

/// Unmaps a physical-section-backed view without draining the GPU pipeline:
/// its backing `MetalPhysicalHeap` buffer stays live and resident until freed,
/// page-table ids are deferred until in-flight work finishes, and the caller
/// records the returned serial so any later reuse of the same physical page
/// waits only if that serial is still running.
pub(crate) fn unwrap_deferred(at: usize, len: usize) -> Option<u64> {
    super::metal()?;
    let removed = {
        let _building = BUILDING.write().unwrap_or_else(|e| e.into_inner());
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        let len = if len == 0 { whole(&map, at) } else { len };
        remove_in(&mut map, at, len)
    };
    finish_deferred(removed)
}

/// `WINMAC_METAL_UNMAP_BATCH=1` (off unless set, or `WINMAC_FRAME_BUDGET=adaptive` is). An
/// `XMemUnmap` over many physical-page views (the title's GPU heaps are mapped
/// one 64 KiB view at a time) released each view by itself, taking
/// [`BUILDING`], the wraps and the spans for writing once a view; every heap
/// slot built on a recording thread and every submission reads `BUILDING`.
/// With the switch the views of one unmap are joined into runs and released
/// in one hold of the three ([`unwrap_deferred_batch`]).
pub(crate) fn unmap_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        // Adaptive sizing (`crate::frame_budget`) gives the render targets back at every size change, a
        // thousand views at once: joined there unless the switch says 0 (810 -> 270 ms a change on M5 Pro,
        // with the overlap index).
        let on = match std::env::var_os("WINMAC_METAL_UNMAP_BATCH") {
            None => crate::frame_budget::adaptive(),
            set => crate::switch::value_is_on(set.as_deref()),
        };
        if on {
            tracing::info!("WINMAC_METAL_UNMAP_BATCH=1: the views of one unmap are released in one hold of the slot builders' lock");
        }
        on
    })
}

/// The ranges `(start, length)` sorted and joined where they touch or
/// overlap; a length of 0 counts as 1.
fn coalesce_ranges(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut intervals: Vec<(usize, usize)> = ranges
        .iter()
        .filter_map(|&(at, len)| {
            let end = at.saturating_add(len.max(1));
            (end > at).then_some((at, end))
        })
        .collect();
    intervals.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(intervals.len());
    for (s, e) in intervals {
        match merged.last_mut() {
            Some((_, last_e)) if s <= *last_e => *last_e = (*last_e).max(e),
            _ => merged.push((s, e)),
        }
    }
    merged.into_iter().map(|(s, e)| (s, e - s)).collect()
}

/// [`unwrap_deferred`] of every range of `ranges` (each with its length) in
/// one hold of `BUILDING`, the wraps and the spans: the serial to wait for
/// if any of them needs one.
pub(crate) fn unwrap_deferred_batch(ranges: &[(usize, usize)]) -> Option<u64> {
    if let [(at, len)] = *ranges {
        return unwrap_deferred(at, len);
    }
    if ranges.is_empty() {
        return None;
    }
    super::metal()?;
    let runs = coalesce_ranges(ranges);
    let removed = {
        let _building = BUILDING.write().unwrap_or_else(|e| e.into_inner());
        let mut map = WRAPS.write().unwrap_or_else(|e| e.into_inner());
        remove_ranges_in(&mut map, &runs)
    };
    finish_deferred(removed)
}

/// What [`unwrap_deferred`] does with what it took out, outside the locks:
/// the serial to wait for, if in-flight GPU work may still use any of it.
fn finish_deferred(removed: Removed) -> Option<u64> {
    if removed.is_empty() {
        return None;
    }
    let wait_token = if removed.needs_wait {
        // Lock-free FIFO token: never stalls the streaming thread on `flush_submits()`.
        let token = super::queue::pending_token();
        if super::queue::token_finished(token) {
            super::pages::free_ids(&removed.ids);
            super::pages::finish_deferred_unmaps(&removed.retired_unmaps);
            crate::descriptor::metal::finish_forgotten_slots(removed.deferred_slots);
            None
        } else {
            if !removed.ids.is_empty() || !removed.retired_unmaps.is_empty() || !removed.deferred_slots.is_empty() {
                DEFERRED_UNMAPS.lock().unwrap_or_else(|e| e.into_inner()).push_back(DeferredUnmap {
                    token,
                    ids: removed.ids,
                    retired_unmaps: removed.retired_unmaps,
                    deferred_slots: removed.deferred_slots,
                });
            }
            Some(token)
        }
    } else {
        super::pages::free_ids(&removed.ids);
        super::pages::finish_deferred_unmaps(&removed.retired_unmaps);
        crate::descriptor::metal::finish_forgotten_slots(removed.deferred_slots);
        None
    };
    for v in removed.views {
        bury_view(v);
    }
    for w in &removed.wraps {
        bury_wrap(w);
    }
    wait_token
}

/// What a release that names only the start `at` releases: the commit
/// wrapped as steps that began there (which is forgotten), else the wrap
/// starting there.
fn whole(map: &BTreeMap<usize, Wrap>, at: usize) -> usize {
    SPLIT.lock().unwrap_or_else(|e| e.into_inner()).remove(&at).unwrap_or_else(|| map.get(&at).map_or(1, |w| w.len))
}

fn remove_in(map: &mut BTreeMap<usize, Wrap>, at: usize, len: usize) -> Removed {
    remove_ranges_in(map, &[(at, len)])
}

/// [`remove_in`] of every range `(start, length)` of `ranges`, in their
/// order, the spans' lock taken once.
fn remove_ranges_in(map: &mut BTreeMap<usize, Wrap>, ranges: &[(usize, usize)]) -> Removed {
    let mut removed = Removed::default();
    let mut gone_wids: Vec<u64> = Vec::new();
    // Spans over any of it go first (with their typed views). Peek under a
    // bounded read lock first so unrelated streaming unmaps skip `SPANS.write()`.
    let span_max = SPAN_MAX.load(Ordering::Acquire) as usize;
    let any_span_hit = if span_max > 0 {
        let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
        ranges.iter().any(|&(at, len)| {
            let end = at.saturating_add(len.max(1));
            let lowest = at.saturating_sub(span_max);
            spans.range((lowest, 0)..(end, 0)).any(|(&(s, l), _)| s + l > at)
        })
    } else {
        false
    };
    if any_span_hit {
        let mut removed_spans: Vec<((usize, usize), Wrap)> = Vec::new();
        {
            let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
            let mut any_owned_removed = false;
            for &(at, len) in ranges {
                let end = at.saturating_add(len.max(1));
                let lowest = at.saturating_sub(span_max);
                let gone: Vec<(usize, usize)> =
                    spans.range((lowest, 0)..(end, 0)).filter(|&(&(s, l), _)| s + l > at).map(|(&k, _)| k).collect();
                for key in gone {
                    if let Some(w) = spans.remove(&key) {
                        if w.owned {
                            any_owned_removed = true;
                        }
                        removed_spans.push((key, w));
                    }
                }
            }
            if any_owned_removed {
                sync_owned_index_from_spans(&spans);
            }
            if spans.is_empty() {
                SPAN_MAX.store(0, Ordering::Release);
            }
        }
        let canonical = canonical_spans_on();
        for (key, w) in removed_spans {
            removed.any_unmapped = true;
            removed.needs_wait = true;
            if let Some(id) = w.id {
                if w.owned && canonical {
                    let (live, _, deferred) = super::pages::unmap_deferred(
                        id,
                        key.0 as u64,
                        key.1 as u64,
                        true,
                        |lo, hi| best_for_page_fast(map, lo as usize, hi as usize),
                    );
                    if deferred {
                        removed.retired_unmaps.push((id, key.0 as u64, key.1 as u64));
                    } else if live {
                        removed.ids.push(id);
                    }
                } else {
                    let (live, deferred) = super::pages::unmap_pair_deferred(id);
                    if deferred {
                        removed.retired_unmaps.push((id, 0, 0));
                    } else if live {
                        removed.ids.push(id);
                    }
                }
            }
            gone_wids.push(w.wrap_id);
            if w.owned {
                removed.wraps.push(w);
            }
        }
    }
    for &(at, len) in ranges {
        prune_unwired_overlap(at, len);
        // Wraps never overlap: walking back from the end, the ones that reach
        // past `at` come first, and the first that ends before it ends the run.
        let end = at.saturating_add(len);
        let overlapping: Vec<usize> =
            map.range(..end).rev().take_while(|&(&start, w)| start + w.len > at).map(|(&start, _)| start).collect();
        for start in overlapping {
            if let Some(w) = map.remove(&start) {
                removed.any_unmapped = true;
                let touched = w.touched.load(Ordering::Acquire);
                let mut exposed = false;
                if let Some(id) = w.id {
                    let left = &*map;
                    let (live, was_exposed, deferred) = super::pages::unmap_deferred(
                        id,
                        start as u64,
                        w.len as u64,
                        touched,
                        |lo, hi| most_of(left, lo as usize, hi as usize),
                    );
                    if deferred {
                        removed.retired_unmaps.push((id, start as u64, w.len as u64));
                    } else if live {
                        removed.ids.push(id);
                    }
                    exposed = was_exposed;
                }
                gone_wids.push(w.wrap_id);
                if touched || exposed {
                    removed.needs_wait = true;
                }
                let w_len = w.len;
                if w.owned {
                    removed.wraps.push(w);
                }
                WRAPPED.fetch_sub(w_len as u64, Ordering::Relaxed);
            }
        }
    }
    if !gone_wids.is_empty() {
        let (views, deferred_slots, any_forgotten) = crate::descriptor::metal::wrap_gone_batch(
            &gone_wids,
            crate::descriptor::metal::ForgetMode::DeferUntilComplete,
        );
        if !views.is_empty() || any_forgotten {
            removed.needs_wait = true;
        }
        removed.views.extend(views);
        removed.deferred_slots.extend(deferred_slots);
    }
    if removed.needs_wait {
        MOVE_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
    removed
}

/// The wrap holding most of `[lo, hi)`: its page-table id and the bytes it
/// holds there.
fn most_of(map: &BTreeMap<usize, Wrap>, lo: usize, hi: usize) -> Option<(u32, u32)> {
    map.range(..hi)
        .rev()
        .take_while(|&(&start, w)| start + w.len > lo)
        .filter_map(|(&start, w)| Some((w.id?, ((start + w.len).min(hi) - start.max(lo)) as u32)))
        .max_by_key(|&(_, bytes)| bytes)
}

/// (bytes wrapped now, wraps, wraps refused, ranges past their wrap,
/// lookups outside every wrap) so far.
/// mac: objects waiting for release, for the frame summary: (pinned by a
/// list or submission, gone but still pinned, in the grave). Buried or grave
/// counts that only grow mean objects are never released.
pub(crate) fn held() -> (usize, usize, usize) {
    let (pinned, buried) = PIN_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or((0, 0), |s| (s.counts.len(), s.buried.len()));
    (pinned, buried, GRAVE.lock().unwrap_or_else(|e| e.into_inner()).len())
}

/// mac: what is wrapped now, as (count, bytes): buffers of their own over
/// title memory, slices of a physical section's buffer, and spans that are
/// buffers of their own over views of sections (the same pages a second
/// time). For the line `WINMAC_METAL_HITCH_MS` adds to the frame summary.
pub(crate) fn wrapped_by_kind() -> [(usize, usize); 4] {
    let mut kinds = [(0, 0); 4];
    for w in WRAPS.read().unwrap_or_else(|e| e.into_inner()).values() {
        let kind = usize::from(!w.owned);
        kinds[kind] = (kinds[kind].0 + 1, kinds[kind].1 + w.len);
    }
    for w in SPANS.read().unwrap_or_else(|e| e.into_inner()).values() {
        let kind = if w.owned { 2 } else { 3 };
        kinds[kind] = (kinds[kind].0 + 1, kinds[kind].1 + w.len);
    }
    kinds
}

/// mac: the title memory wrapped as buffers of their own, (address, bytes).
pub(crate) fn own_ranges() -> Vec<(usize, usize)> {
    WRAPS.read().unwrap_or_else(|e| e.into_inner()).iter().filter(|(_, w)| w.owned).map(|(&at, w)| (at, w.len)).collect()
}

/// mac, diagnostics (`WINMAC_METAL_ZERO_SCAN=1`, off unless set): once, late
/// in a run, how much of the title memory that is wired for the GPU has
/// never been written: 16 KiB pages that are all zero, in the physical
/// sections and in the wraps that are buffers of their own. Both are wired
/// whole, touched or not. Read through the kernel, on a thread of its own.
pub(crate) fn zero_scan(frame: u64) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if frame < 2500 || std::env::var_os("WINMAC_METAL_ZERO_SCAN").is_none() || DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let sections = crate::alias::metal_physical_ranges();
    let own = own_ranges();
    let _ = std::thread::Builder::new().name("winmac zero scan".into()).spawn(move || {
        const HOST_PAGE: usize = 16 << 10;
        let count = |ranges: &[(usize, usize)]| {
            let mut page = vec![0u8; HOST_PAGE];
            let (mut pages, mut zero, mut unread) = (0u64, 0u64, 0u64);
            for &(at, len) in ranges {
                for offset in (0..len).step_by(HOST_PAGE) {
                    pages += 1;
                    if !crate::host::read_into((at + offset) as *const u8, &mut page) {
                        unread += 1;
                    } else if page.iter().all(|&b| b == 0) {
                        zero += 1;
                    }
                }
            }
            (pages, zero, unread)
        };
        let mib = |pages: u64| pages * HOST_PAGE as u64 >> 20;
        for (name, ranges) in [("the physical sections", &sections), ("wraps that are buffers of their own", &own)] {
            let began = std::time::Instant::now();
            let (pages, zero, unread) = count(ranges);
            tracing::info!(
                frame,
                ranges = ranges.len(),
                mib = mib(pages),
                zero_mib = mib(zero),
                unread_mib = mib(unread),
                seconds = format_args!("{:.1}", began.elapsed().as_secs_f64()),
                "metal zero scan (WINMAC_METAL_ZERO_SCAN): pages that are all zero in {name}"
            );
        }
        // The larger wraps one by one: which commits are mostly untouched.
        let mut large: Vec<(usize, usize)> = own.iter().copied().filter(|&(_, len)| len >= 64 << 20).collect();
        large.sort_by_key(|&(_, len)| std::cmp::Reverse(len));
        for (at, len) in large.into_iter().take(12) {
            let (pages, zero, unread) = count(&[(at, len)]);
            // Where the written pages lie: MiB written in each 32 MiB of the wrap.
            let map: Vec<String> = (0..len)
                .step_by(32 << 20)
                .map(|offset| {
                    let (pages, zero, unread) = count(&[(at + offset, (len - offset).min(32 << 20))]);
                    mib(pages - zero - unread).to_string()
                })
                .collect();
            tracing::info!(
                at = format_args!("{at:#x}"),
                mib = mib(pages),
                zero_mib = mib(zero),
                unread_mib = mib(unread),
                written_by_32_mib = map.join(" "),
                "metal zero scan: one wrap of its own"
            );
        }
        for &(at, len) in &sections {
            let map: Vec<String> = (0..len)
                .step_by(32 << 20)
                .map(|offset| {
                    let (pages, zero, unread) = count(&[(at + offset, (len - offset).min(32 << 20))]);
                    mib(pages - zero - unread).to_string()
                })
                .collect();
            tracing::info!(mib = len >> 20, written_by_32_mib = map.join(" "), "metal zero scan: one physical section");
        }
    });
}

pub(crate) fn counts() -> (u64, usize, u64, u64, u64) {
    let wraps = WRAPS.read().unwrap_or_else(|e| e.into_inner()).len();
    (
        WRAPPED.load(Ordering::Relaxed),
        wraps,
        REFUSED.load(Ordering::Relaxed),
        CROSSINGS.load(Ordering::Relaxed),
        MISSES.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(wraps: &[(usize, usize, u64)]) -> BTreeMap<usize, Wrap> {
        wraps
            .iter()
            .map(|&(at, len, gpu)| {
                (
                    at,
                    Wrap {
                        len,
                        handle: at as u64,
                        base_offset: 0,
                        gpu,
                        id: Some(at as u32 >> 16),
                        wrap_id: at as u64,
                        owned: true,
                        touched: AtomicBool::new(false),
                        lazy: AtomicBool::new(false),
                        last_used: AtomicU64::new(0),
                    },
                )
            })
            .collect()
    }

    /// The views of one unmap are joined into runs.
    #[test]
    fn ranges_that_touch_or_overlap_are_joined() {
        let out = coalesce_ranges(&[
            (0x3_0000, 0x1_0000),
            (0x1_0000, 0x1_0000),
            (0x2_0000, 0x1_0000),
            (0x8_0000, 0x2_0000),
            (0x9_0000, 0x2_0000),
        ]);
        assert_eq!(out, vec![(0x1_0000, 0x3_0000), (0x8_0000, 0x3_0000)]);
        assert_eq!(coalesce_ranges(&[(0x5_0000, 0)]), vec![(0x5_0000, 1)], "a length of 0 counts as 1");
        assert_eq!(coalesce_ranges(&[(usize::MAX, 0x1_0000)]), vec![], "nothing past the address space");
        assert!(coalesce_ranges(&[]).is_empty());
    }

    #[test]
    fn an_address_finds_its_wrap_its_offset_and_what_is_left() {
        let m = map(&[(0x1_0000, 0x2_0000, 0x9000_0000), (0x5_0000, 0x1_0000, 0x7000_0000)]);
        assert_eq!(
            find(&m, 0x1_8000),
            Some(Place {
                handle: 0x1_0000,
                offset: 0x8000,
                wrap_offset: 0x8000,
                gpu: 0x9000_8000,
                left: 0x1_8000,
                id: Some(1),
                wrap_id: 0x1_0000,
            })
        );
        assert_eq!(find(&m, 0x5_0000).map(|p| p.gpu), Some(0x7000_0000));
        assert_eq!(find(&m, 0x3_0000), None, "past the first wrap's end");
        assert_eq!(find(&m, 0x8000), None, "before every wrap");
    }

    #[test]
    fn a_page_goes_to_the_wrap_holding_most_of_it() {
        let m = map(&[(0x1_0000, 0x1_8000, 0), (0x2_c000, 0x4000, 0), (0x3_0000, 0x1_0000, 0)]);
        assert_eq!(most_of(&m, 0x2_0000, 0x3_0000), Some((0x1, 0x8000)), "32 KiB of the page beats 16 KiB");
        assert_eq!(most_of(&m, 0x3_0000, 0x4_0000), Some((0x3, 0x1_0000)));
        assert_eq!(most_of(&m, 0x5_0000, 0x6_0000), None);
    }

    #[test]
    fn a_longer_span_from_the_same_start_does_not_orphan_the_shorter_one() {
        let name = "a_longer_span_from_the_same_start_does_not_orphan_the_shorter_one";
        if super::super::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: three contiguous 64 KiB pages we wrap separately.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        for k in 0..3 {
            wrap(base + (k << 16), 1 << 16);
        }
        let short = translate(base as u64, 2 << 16).expect("2-page span");
        let long = translate(base as u64, 3 << 16).expect("3-page span");
        assert_ne!(short.handle, long.handle, "longer range made a second span");
        {
            let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
            if canonical_spans_on() {
                assert!(!spans.contains_key(&(base, 2 << 16)), "canonical longer span supersedes shorter span");
            } else {
                assert!(spans.contains_key(&(base, 2 << 16)), "shorter span stays tracked");
            }
            assert!(spans.contains_key(&(base, 3 << 16)), "longer span is tracked");
        }
        unwrap(base, 3 << 16);
        {
            let spans = SPANS.read().unwrap_or_else(|e| e.into_inner());
            assert!(!spans.contains_key(&(base, 2 << 16)), "shorter span removed on unwrap");
            assert!(!spans.contains_key(&(base, 3 << 16)), "longer span removed on unwrap");
        }
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn metal_physical_heap_remaps_slices_coalesces_virtual_spans_and_isolates_unmaps() {
        let name = "metal_physical_heap_remaps_slices_coalesces_virtual_spans_and_isolates_unmaps";
        let Some(m) = super::super::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        if !crate::watch::rosetta() {
            println!("SKIPPED {name}: requires Rosetta mach_vm_remap");
            return;
        }
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const PAGE: usize = 64 << 10;
        let heap = crate::alias::MetalPhysicalHeap::new(4 * PAGE).expect("MetalPhysicalHeap");
        // SAFETY: fresh 4-page VA range to remap onto `heap`.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        // SAFETY: fresh output buffer to receive GPU blit.
        let dst = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(dst, 0);
        wrap(dst, 4 * PAGE);

        for k in 0..4 {
            // SAFETY: `base + k * PAGE` is our committed view, `heap` outlives it.
            assert!(unsafe { heap.alias_view(base + k * PAGE, k * PAGE, PAGE) }, "alias_view page {k}");
            let (handle, off, gpu) = heap.slice(k * PAGE);
            wrap_slice(base + k * PAGE, PAGE, handle, off, gpu);
            // Write distinct sentinel into each page through title VA.
            // SAFETY: inside `base`.
            unsafe { ((base + k * PAGE) as *mut u32).write_volatile(0xa500_0000 | k as u32) };
        }

        // Translating across all 4 contiguous slices of one section must coalesce
        // into a virtual span without creating a new Metal buffer wrap.
        let whole = translate(base as u64, (4 * PAGE) as u64).expect("coalesced virtual span");
        assert!(
            SPANS.read().unwrap().get(&(base, 4 * PAGE)).is_some_and(|w| !w.owned),
            "virtual span must not create an owned Metal span"
        );
        let (sec_handle, _, sec_gpu) = heap.slice(0);
        assert_eq!(whole.handle, sec_handle);
        assert_eq!(whole.offset, 0);
        assert_eq!(whole.gpu, sec_gpu);
        assert_eq!(whole.left, 4 * PAGE);

        // GPU blit from the coalesced virtual span must see CPU writes across all 4 pages.
        let dst_place = translate(dst as u64, (4 * PAGE) as u64).expect("dst wrap");
        let mut s = super::super::Stream::default();
        s.copy((whole.handle, whole.offset), (dst_place.handle, dst_place.offset), (4 * PAGE) as u64);
        let serial = m.submit(&mut s).expect("submit blit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial);
        for k in 0..4 {
            // SAFETY: inside `dst`, GPU finished.
            let got = unsafe { ((dst + k * PAGE) as *const u32).read_volatile() };
            assert_eq!(got, 0xa500_0000 | k as u32, "page {k} GPU readback mismatch");
        }

        // Unmapping page 0 must remove page 0 and the virtual span, while leaving
        // page 1..3 intact and still readable on the GPU.
        let p1_before = translate((base + PAGE) as u64, PAGE as u64).expect("page 1 before");
        unwrap(base, PAGE);
        assert!(translate(base as u64, PAGE as u64).is_none(), "page 0 unmapped");
        let p1_after = translate((base + PAGE) as u64, PAGE as u64).expect("page 1 stays mapped");
        assert_eq!(p1_after.wrap_id, p1_before.wrap_id, "page 1 wrap_id preserved");
        assert_eq!(p1_after.offset, PAGE as u64);
        assert_eq!(p1_after.wrap_offset, 0, "slice wrap_offset is relative to slice start, not section");

        // Detaching page 0 via `metal_detach_view` replaces it with zeroed private
        // pages without disturbing the backing Metal heap or sibling page 1.
        // SAFETY: `base..base + PAGE` is inside our committed allocation.
        assert!(unsafe { crate::alias::metal_detach_view(base, PAGE) }, "metal_detach_view");
        // SAFETY: `base`, `base + PAGE`, and `heap.cpu_address()` are live readable memory.
        unsafe {
            assert_eq!((base as *const u32).read_volatile(), 0, "detached page is zeroed");
            (base as *mut u32).write_volatile(0xdead_beef);
            assert_eq!((heap.cpu_address() as *const u32).read_volatile(), 0xa500_0000, "heap isolated after detach");
            assert_eq!(((base + PAGE) as *const u32).read_volatile(), 0xa500_0001, "sibling page still aliased");
        }

        unwrap(base + PAGE, 3 * PAGE);
        unwrap(dst, 4 * PAGE);
        drop(heap);
        // SAFETY: ours, no longer used.
        unsafe {
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
            VirtualFree(dst as *mut _, 0, MEM_RELEASE);
        }
    }

    static TEST_OWNED_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn find_covering_owned_span_prefers_largest_owned_over_virtual() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const PAGE: usize = 64 << 10;
        let base = 0x4000_0000usize;
        let mk = |len, handle, gpu, owned, wrap_id| Wrap {
            len,
            handle,
            base_offset: 0,
            gpu,
            id: None,
            wrap_id,
            owned,
            touched: AtomicBool::new(true),
            lazy: AtomicBool::new(false),
            last_used: AtomicU64::new(0),
        };
        let mut spans = BTreeMap::new();
        spans.insert((base, 8 * PAGE), mk(8 * PAGE, 10, 0x100_0000, false, 100));
        spans.insert((base + 2 * PAGE, 2 * PAGE), mk(2 * PAGE, 20, 0x200_0000, true, 200));
        spans.insert((base + PAGE, 6 * PAGE), mk(6 * PAGE, 30, 0x300_0000, true, 300));

        sync_owned_index_from_spans(&spans);
        let picked = find_covering_owned_span_index(base + 2 * PAGE + 128, base + 2 * PAGE + 256)
            .expect("largest owned span must cover inner sub-range");
        assert_eq!(picked.handle, 30, "must prefer largest owned span over smaller owned and virtual spans");
        assert_eq!(picked.offset, (PAGE + 128) as u64);
        assert_eq!(picked.gpu, 0x300_0000 + (PAGE + 128) as u64);
        assert_eq!(picked.wrap_id, 300);

        assert!(find_covering_owned_span_index(base, base + 64).is_none());
        sync_owned_index_from_spans(&BTreeMap::new());
    }

    #[test]
    fn owned_span_index_bitmap_bounds_and_lookup() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const MIB: usize = 1 << 20;
        let a = 0x8000_0000usize;
        let b = 0x8400_0000usize; // 64 MiB above `a`, leaving a 60 MiB gap between them
        let mk = |len, handle, gpu, wrap_id| Wrap {
            len,
            handle,
            base_offset: 0,
            gpu,
            id: Some(7),
            wrap_id,
            owned: true,
            touched: AtomicBool::new(true),
            lazy: AtomicBool::new(false),
            last_used: AtomicU64::new(0),
        };
        let mut spans = BTreeMap::new();
        spans.insert((a, 4 * MIB), mk(4 * MIB, 11, 0x1100_0000, 1001));
        spans.insert((b, 2 * MIB), mk(2 * MIB, 22, 0x2200_0000, 1002));
        sync_owned_index_from_spans(&spans);

        // Inside span `a` and span `b` hit via bitmap + index.
        assert!(may_hit_owned_span_raw(a + 4096, a + 8192));
        assert_eq!(find_covering_owned_span_index(a + 4096, a + 8192).map(|p| p.handle), Some(11));
        assert_eq!(find_covering_owned_span_index(b + 1024, b + 2048).map(|p| p.handle), Some(22));

        // Gap between `a` and `b`, below `lo`, above `hi`, and oversized requests reject lock-free.
        assert!(!may_hit_owned_span_raw(a + 16 * MIB, a + 16 * MIB + 64));
        assert!(!may_hit_owned_span_raw(a - MIB, a - MIB + 64));
        assert!(!may_hit_owned_span_raw(b + 4 * MIB, b + 4 * MIB + 64));
        assert!(!may_hit_owned_span_raw(a, a + 8 * MIB));

        // Removing all owned spans clears count/bounds/bitmap back to 0.
        sync_owned_index_from_spans(&BTreeMap::new());
        assert_eq!(OWNED_SPAN_COUNT.load(Ordering::Acquire), 0);
        assert!(!may_hit_owned_span_raw(a + 4096, a + 8192));
    }

    #[test]
    fn coalesced_owned_bounds_merges_two_way_and_chained_overlaps() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const STEP: usize = 32 << 20;
        let base = 0xf_0000_0000usize;
        let step = |k: usize| base + k * STEP;
        let m = map(&[
            (step(0), STEP, 0x1000_0000),
            (step(1), STEP, 0x2000_0000),
            (step(2), STEP, 0x3000_0000),
            (step(3), STEP, 0x4000_0000),
            (step(4), STEP, 0x5000_0000),
            (step(5), STEP, 0x6000_0000),
        ]);
        let mk = |len, handle, gpu, owned, wrap_id| Wrap {
            len,
            handle,
            base_offset: 0,
            gpu,
            id: Some(wrap_id as u32),
            wrap_id,
            owned,
            touched: AtomicBool::new(true),
            lazy: AtomicBool::new(false),
            last_used: AtomicU64::new(0),
        };
        let mut spans = BTreeMap::new();
        spans.insert((step(0), 2 * STEP), mk(2 * STEP, 10, 0xa000_0000, true, 101));
        spans.insert((step(3), 2 * STEP), mk(2 * STEP, 20, 0xb000_0000, true, 102));
        sync_owned_index_from_spans(&spans);

        // 2-way overlap: `[step 1..3)` overlaps `[step 0..2)` -> `[step 0..3)`.
        assert_eq!(
            coalesced_owned_bounds(&m, &spans, step(1), step(3)),
            (step(0), step(3), true),
            "2-way partial overlap must expand to union"
        );
        // 3-way chained bridge: `[step 1..4)` bridges `[step 0..2)` and `[step 3..5)` -> `[step 0..5)`.
        assert_eq!(
            coalesced_owned_bounds(&m, &spans, step(1), step(4)),
            (step(0), step(5), true),
            "chained bridge must expand transitively across both existing owned spans"
        );
        // Adjacent non-overlapping `[step 2..3)` touches edges of both without overlapping either.
        assert_eq!(
            coalesced_owned_bounds(&m, &spans, step(2), step(3)),
            (step(2), step(3), false),
            "adjacent non-overlapping span must not merge"
        );

        // Non-contiguous gap in `map` falls back safely without expanding across an unmapped hole.
        let mut gapped = m;
        gapped.remove(&step(0));
        assert_eq!(
            coalesced_owned_bounds(&gapped, &spans, step(1), step(3)),
            (step(1), step(3), false),
            "must not expand across a gap in WRAPS"
        );

        sync_owned_index_from_spans(&BTreeMap::new());
    }

    #[test]
    fn has_extending_owned_overlap_detects_only_out_of_bounds_overlaps() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const STEP: usize = 32 << 20;
        let base = 0xe_0000_0000usize;
        let step = |k: usize| base + k * STEP;
        let mk = |len, owned, wrap_id| Wrap {
            len,
            handle: wrap_id,
            base_offset: 0,
            gpu: wrap_id << 20,
            id: Some(wrap_id as u32),
            wrap_id,
            owned,
            touched: AtomicBool::new(true),
            lazy: AtomicBool::new(false),
            last_used: AtomicU64::new(0),
        };
        let mut spans = BTreeMap::new();
        spans.insert((step(1), 2 * STEP), mk(2 * STEP, true, 201)); // `[step 1..3)` owned
        spans.insert((step(0), 6 * STEP), mk(6 * STEP, false, 202)); // virtual span extending outside
        sync_owned_index_from_spans(&spans);

        // Strictly contained inside `[step 0..4)` -> false (can be superseded directly).
        assert!(!has_extending_owned_overlap(&spans, step(0), step(4)));
        // Exact match -> false.
        assert!(!has_extending_owned_overlap(&spans, step(1), step(3)));
        // Disjoint / merely adjacent -> false.
        assert!(!has_extending_owned_overlap(&spans, step(3), step(5)));
        assert!(!has_extending_owned_overlap(&spans, step(0), step(1)));
        // Existing owned span extends left of `[step 2..4)` -> true.
        assert!(has_extending_owned_overlap(&spans, step(2), step(4)));
        // Existing owned span extends right of `[step 0..2)` -> true.
        assert!(has_extending_owned_overlap(&spans, step(0), step(2)));

        sync_owned_index_from_spans(&BTreeMap::new());
    }

    #[test]
    fn take_superseded_owned_spans_maintains_disjoint_owned_index() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const STEP: usize = 32 << 20;
        let base = 0xd_0000_0000usize;
        let step = |k: usize| base + k * STEP;
        let mk = |len, handle, gpu, owned, wrap_id| Wrap {
            len,
            handle,
            base_offset: 0,
            gpu,
            id: Some(wrap_id as u32),
            wrap_id,
            owned,
            touched: AtomicBool::new(true),
            lazy: AtomicBool::new(false),
            last_used: AtomicU64::new(0),
        };
        let mut spans = BTreeMap::new();
        spans.insert((step(0), 2 * STEP), mk(2 * STEP, 11, 0x1100_0000, true, 301));
        spans.insert((step(1), STEP), mk(STEP, 12, 0x1200_0000, false, 302)); // virtual inside merged range
        spans.insert((step(2), 2 * STEP), mk(2 * STEP, 13, 0x1300_0000, true, 303));
        spans.insert((step(4), 2 * STEP), mk(2 * STEP, 14, 0x1400_0000, true, 304)); // adjacent outside

        let removed = take_superseded_owned_spans(&mut spans, step(0), step(4));
        let mut removed_ids: Vec<u64> = removed.iter().map(|(_, w)| w.wrap_id).collect();
        removed_ids.sort_unstable();
        assert_eq!(removed_ids, vec![301, 303], "must remove both superseded owned spans");
        assert!(spans.contains_key(&(step(1), STEP)), "virtual span must remain untouched");
        assert!(spans.contains_key(&(step(4), 2 * STEP)), "adjacent outside owned span must remain");

        // Insert merged canonical span `[step 0..4)` and verify strict disjointness.
        spans.insert((step(0), 4 * STEP), mk(4 * STEP, 99, 0x9900_0000, true, 399));
        sync_owned_index_from_spans(&spans);
        {
            let owned = OWNED_SPANS.read().unwrap_or_else(|e| e.into_inner());
            assert_eq!(owned.len(), 2);
            assert!(owned[0].start + owned[0].len <= owned[1].start, "OWNED_SPANS must stay strictly disjoint");
        }
        for k in 0..4 {
            let p = find_covering_owned_span_index(step(k) + 4096, step(k) + 8192).expect("covered by merged span");
            assert_eq!(p.handle, 99, "step {k} must resolve to merged canonical span");
            assert_eq!(p.gpu, 0x9900_0000 + (k * STEP + 4096) as u64);
        }
        let adj = find_covering_owned_span_index(step(4) + 4096, step(4) + 8192).expect("covered by adjacent span");
        assert_eq!(adj.handle, 14);

        sync_owned_index_from_spans(&BTreeMap::new());
    }

    #[test]
    fn record_subsumed_wraps_captures_superseded_owned_spans_before_removal() {
        let _guard = TEST_OWNED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const STEP: usize = 32 << 20;
        let base = 0xc_0000_0000usize;
        let step = |k: usize| base + k * STEP;
        let m = map(&[
            (step(0), STEP, 0x1000_0000),
            (step(1), STEP, 0x2000_0000),
            (step(2), STEP, 0x3000_0000),
        ]);
        let mut spans = BTreeMap::new();
        spans.insert(
            (step(0), 2 * STEP),
            Wrap {
                len: 2 * STEP,
                handle: 55,
                base_offset: 0,
                gpu: 0x5500_0000,
                id: Some(55),
                wrap_id: 9001,
                owned: true,
                touched: AtomicBool::new(true),
                lazy: AtomicBool::new(false),
                last_used: AtomicU64::new(0),
            },
        );
        // Clear any residual state before measuring.
        {
            let mut q = SUBSUMED_WRAPS.lock().unwrap_or_else(|e| e.into_inner());
            q.clear();
            SUBSUMED_COUNT.store(0, Ordering::Release);
        }

        record_subsumed_wraps(&m, &spans, step(0), 3 * STEP, 9999);
        let removed = take_superseded_owned_spans(&mut spans, step(0), step(3));
        assert_eq!(removed.len(), 1);

        let recorded = {
            let mut q = SUBSUMED_WRAPS.lock().unwrap_or_else(|e| e.into_inner());
            let taken = std::mem::take(&mut *q);
            SUBSUMED_COUNT.store(0, Ordering::Release);
            taken
        };
        assert!(recorded.contains(&(step(0) as u64)), "constituent step 0 recorded");
        assert!(recorded.contains(&(step(1) as u64)), "constituent step 1 recorded");
        assert!(recorded.contains(&(step(2) as u64)), "constituent step 2 recorded");
        assert!(recorded.contains(&9001), "superseded owned span wrap_id recorded");
        assert!(!recorded.contains(&9999), "replacement span wrap_id not recorded");
    }

    #[test]
    fn section_pages_cleared_on_section_gone() {
        let h1: Handle = 0xfeed_0001;
        let h2: Handle = 0xfeed_0002;
        section_lazy(h1, 256 << 10);
        section_lazy(h2, 256 << 10);
        section_pages_used(h1, 0x1000_0000, 128 << 10);
        section_pages_used(h2, 0x2000_0000, 64 << 10);
        {
            let map = SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(map.get(&h1).map(|s| s.len()), Some(2));
            assert_eq!(map.get(&h2).map(|s| s.len()), Some(1));
        }
        section_gone(h1);
        {
            let map = SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!map.contains_key(&h1), "released section must drop its tracked pages");
            assert_eq!(map.get(&h2).map(|s| s.len()), Some(1));
        }
        section_gone(h2);
    }

    #[test]
    fn empty_views_and_late_reports_do_not_add_section_pages() {
        let h: Handle = 0xfeed_0003;
        section_lazy(h, 256 << 10);
        section_pages_used(h, 0x1000_0001, 0);
        // Cross a page boundary, then touch the second page again.
        section_pages_used(h, 0x1001_ffff, 2);
        section_pages_used(h, 0x1002_0000, 1);
        let seen = SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner())[&h].clone();
        section_gone(h);
        section_pages_used(h, 0x1003_0000, 1);
        assert!(!SECTION_PAGES.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&h));
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), [0x1001, 0x1002]);
    }

    #[test]
    fn unwired_wraps_interval_find_and_prune() {
        let mut unwired = BTreeMap::new();
        unwired.insert(0x10_0000, 0x4_0000);
        unwired.insert(0x20_0000, 0x2_0000);
        assert_eq!(find_unwired_covering_in(&unwired, 0x10_0000), Some((0x10_0000, 0x4_0000)));
        assert_eq!(find_unwired_covering_in(&unwired, 0x13_ffff), Some((0x10_0000, 0x4_0000)));
        assert_eq!(find_unwired_covering_in(&unwired, 0x14_0000), None);
        assert_eq!(find_unwired_covering_in(&unwired, 0x21_0000), Some((0x20_0000, 0x2_0000)));

        // Overlapping prune removes only intersecting intervals.
        prune_unwired_overlap_in(&mut unwired, 0x13_0000, 0x2_0000);
        assert_eq!(find_unwired_covering_in(&unwired, 0x10_0000), None);
        assert_eq!(find_unwired_covering_in(&unwired, 0x20_0000), Some((0x20_0000, 0x2_0000)));
    }

    #[test]
    fn select_cold_unexposed_wraps_filters_and_orders_oldest_then_largest() {
        let c = |start, len, wrap_id, page_id, owned, lazy, touched, last_used| ColdWrapCandidate {
            start,
            len,
            wrap_id,
            page_id,
            owned,
            lazy,
            touched,
            last_used,
        };
        let entries = vec![
            c(0x1000, 0x1000, 1, Some(1), false, false, false, 10), // non-owned
            c(0x2000, 0x1000, 2, Some(2), true, true, false, 10),   // lazy
            c(0x3000, 0x1000, 3, Some(3), true, false, true, 10),   // touched
            c(0x4000, 0x1000, 4, Some(4), true, false, false, 500), // too young
            c(0x5000, 0x1000, 5, Some(5), true, false, false, 10),  // exposed
            c(0x6000, 0x1000, 6, Some(6), true, false, false, 10),  // pinned
            c(0x7000, 0x2000, 7, Some(7), true, false, false, 50),  // eligible: newer
            c(0x8000, 0x1000, 8, Some(8), true, false, false, 20),  // eligible: oldest, smaller
            c(0x9000, 0x4000, 9, Some(9), true, false, false, 20),  // eligible: oldest, largest
        ];
        let exposed = std::collections::HashSet::from([5u32]);
        let pinned = std::collections::HashSet::from([6u64]);
        let picked = select_cold_unexposed_wraps(&entries, 600, 300, &exposed, &pinned, 2);
        assert_eq!(picked, vec![(0x9000, 0x4000, 9), (0x8000, 0x1000, 8)]);
    }

    #[test]
    fn async_reap_queue_coalesces_batches_preserves_present_order_and_stops_cleanly() {
        let q = std::sync::Arc::new(AsyncReapQueue::new());
        q.enqueue(10, 100, false, false);
        q.enqueue(11, 110, true, false);
        q.enqueue(12, 120, false, true);

        let batch = q.take_batch().expect("coalesced batch");
        assert_eq!(batch.presents, vec![(10, 100), (11, 110), (12, 120)]);
        assert_eq!(batch.latest_frame, 12);
        assert!(batch.run_governor);
        assert!(batch.run_evict_tex);
        assert!(batch.run_evict_typed);

        let q_worker = std::sync::Arc::clone(&q);
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen_worker = std::sync::Arc::clone(&seen);
        q.start(move || {
            while let Some(b) = q_worker.take_batch() {
                seen_worker.lock().unwrap_or_else(|e| e.into_inner()).extend(b.presents);
            }
        });
        q.enqueue(13, 130, false, false);
        // Let worker observe the queued item or stop immediately; either way stop() joins cleanly.
        q.stop();
        assert!(q.take_batch().is_none());
        let recorded = seen.lock().unwrap_or_else(|e| e.into_inner());
        assert!(recorded.is_empty() || *recorded == vec![(13, 130)]);
    }
}
