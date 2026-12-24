//! mac: a shader-visible title heap's Metal twin (`WINMAC_GPU=metal`): an
//! array of Apple's shader-converter descriptor entries (24 bytes: GPU
//! address, texture view id, metadata) in the title's slot order, in memory
//! of ours wrapped for the GPU. Translated shaders index it at the title's
//! slot positions, as they index the D3D12 path's host heap.
//!
//! Entries come from the views the title's records name (`view_at`): a
//! buffer or constant buffer is its range's GPU address (through the wraps
//! of title memory, `crate::metal::memory`) and size; a sampler, a Metal
//! sampler state (one per distinct description); a texture, its Metal
//! view's id.
//!
//! A view heap's twin also serves shaders that read title memory at
//! addresses they compute: after the title's slots, a pair of entries per
//! wrap and a page table naming them (`crate::metal::pages`), and the view
//! addresses (`winmac_shader::emit`, "View addresses"), four dwords per
//! slot as the D3D12 path's host heap keeps them. Draws and dispatches with
//! no view heap bound use a twin of our own with no title slots ([`own`]).
//!
//! As translated shaders expect of the host's heaps (`winmac_shader::emit`,
//! "Heap indices" and "Buffer views at computed heap indices"): a view
//! heap's twin has at least `HEAP_VIEWS` entries and a sampler heap's
//! `HEAP_SAMPLERS`, those past the title's slots and the pairs null (the
//! null raw views at `NULL_BUFFER_VIEW` and the index below among them), and
//! a view heap's twin keeps the view-stride table (root SRV `t255`), a dword
//! per index: the stride and integer kind of the buffer view there, 0 for
//! none. Without them shaders indexing the heap read past its end (wild
//! descriptors) and found no buffer view at computed indices.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::{VIEW_TAG, View, view_at};

mod batches;
use crate::metal::pages::{self, Ours, Table};
use crate::metal::{Handle, SamplerArgs};
use crate::object::This;

/// One entry, as the converter's runtime lays it out.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) gpu: u64,
    pub(crate) view: u64,
    pub(crate) metadata: u64,
}

/// Writes a 24-byte converter descriptor entry without exposing a torn
/// `(gpu, metadata)` pair to a concurrently executing GPU shader: zeroes
/// `metadata` first (bounds = 0), updates `view` and `gpu`, then publishes
/// the new `metadata`.
///
/// # Safety
/// `dst` must point to a valid, 8-byte-aligned `Entry` in writable memory.
pub(crate) unsafe fn write_entry(dst: *mut Entry, entry: Entry) {
    // SAFETY: `Entry` is `#[repr(C)]` of three `u64`s (8-byte aligned).
    let words = unsafe { &*(dst.cast::<[AtomicU64; 3]>()) };
    words[2].store(0, Ordering::Release);
    words[1].store(entry.view, Ordering::Release);
    words[0].store(entry.gpu, Ordering::Release);
    words[2].store(entry.metadata, Ordering::Release);
}

/// Sentinel stored in `MetalHeap::keys` by [`forget_uses`] so `mirror` still
/// re-syncs a forgotten slot if the title later writes or clears it, while
/// clean unwritten null slots (`0`) can be skipped without locking.
const FORGOTTEN_KEY: u64 = u64::MAX;

/// Stripes of per-slot locks on [`MetalHeap`]: concurrent `mirror` calls
/// cannot tear `entries[index]` against `keys[index]`.
const SLOT_LOCKS: usize = 256;
/// Chunk size (`1 << WRAP_CHUNK_SHIFT` = 1,024 slots) used by [`USES`] so
/// per-slot buffer rewrites stay lock-free once their wrap is registered in the
/// chunk, while `forget_uses` only scans chunks that touched the gone wrap.
const WRAP_CHUNK_SHIFT: usize = 10;

/// Metadata collected while building one Metal heap entry (avoids TLS traffic).
#[derive(Default)]
struct SlotMeta {
    wrap_id: u64,
    null_view: u64,
    missed_va: u64,
    texture: Option<Arc<crate::metal::texture::MetalTexture>>,
    /// The first level of `texture`'s view, 3 for that or coarser.
    level: u8,
    /// `WINMAC_METAL_TEX_VIEW_LEVELS`: `texture` lacks a level its view names
    /// for now (`crate::metal::texture::take_deferred`): the slot is looked
    /// at again.
    revisit: bool,
    depth: Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    texback: Option<usize>,
    /// The texture the entry views, render targets too: a kept entry
    /// ([`VIEW_CACHE`]) is used only while it is not evicted.
    cache_owner: Option<Arc<crate::metal::texture::MetalTexture>>,
    /// A sampler's or a null view's entry: kept with no texture to check.
    cache_sampler: bool,
    /// `WINMAC_MIPS_ON_CARD`: the mip handle the entry is a
    /// view of (0: none). Such an entry is never kept: the handle's texture
    /// changes under it.
    mip: u64,
    /// mac: the shadow typed view the entry names, counted as shown by this slot ([`ShadowHold`]); none unless
    /// the shadows' uses are counted ([`shadow_uses_on`]).
    shadow: Option<ShadowHold>,
    /// mac: the view is of a mip handle: which texture its levels are (`mipcard::shown_and_ident`), and whether
    /// the handle showed none yet (the entry made is null).
    mip_ident: u64,
    mip_null: bool,
    /// Dimension-11 ray-tracing acceleration structure view's title VA (0 for null RTAS SRV).
    structure: Option<u64>,
    /// mac: a buffer entry's wrap handle (its pin) and the range named for computed addresses
    /// (`pages::name_holding`), for a kept buffer entry ([`buffer_cache_on`]); whether the entry must not be kept.
    wrap_handle: u64,
    named: (u64, u64),
    no_cache: bool,
    /// Typed buffer view (`MTLTexture` over a `MTLBuffer`) referenced by this
    /// slot so [`evict_unused_typed`] never evicts live views.
    typed_view: Option<Arc<TypedView>>,
}

/// `WINMAC_METAL_VIEW_CACHE=1`: the entries made
/// of the title's table views of textures and of its samplers, kept by the
/// view's index and generation, so that a slot given a view made before is
/// written without `VIEWS`, the resources' references, the texture lookup,
/// the texture's view map or `SAMPLERS`. An entry holds its textures weakly
/// and is not used once one is evicted ([`MetalTexture::is_evicted`]);
/// [`forget_cached_views`] drops the entries of the views the title let go.
/// Entries of buffers (whose wraps come and go), of views waiting on a
/// wrap or on a texture's finer levels, and of `texback` views are not
/// kept.
fn view_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_VIEW_CACHE");
        if on {
            tracing::info!("WINMAC_METAL_VIEW_CACHE=1: entries of texture and sampler views are kept by view index");
        }
        on
    })
}

const VIEW_CACHE_SHARDS: usize = 64;

/// An entry kept, and what writing it into a slot needs.
struct CachedMetalView {
    generation: u32,
    sampler: bool,
    entry: Entry,
    words: [u32; 4],
    stride_val: u32,
    null_view: u64,
    level: u8,
    owner: Option<Weak<crate::metal::texture::MetalTexture>>,
    texture: Option<Weak<crate::metal::texture::MetalTexture>>,
    depth: Option<(Weak<crate::metal::texture::MetalTexture>, bool)>,
    /// mac: a buffer entry's wrap ([`buffer_cache_on`]); none for the others.
    wrap: Option<BufferWrap>,
    /// Weak reference to a cached typed buffer view so `BUFFER_CACHE` never
    /// serves a resource ID after [`evict_unused_typed`] drops it.
    typed_view: Option<Weak<TypedView>>,
}

/// mac: what a kept buffer entry needs besides the entry: its wrap's id and handle, the wraps' move epoch it was
/// made in (it is not used once that moves), and the range it named.
#[derive(Clone, Copy)]
struct BufferWrap {
    wrap_id: u64,
    handle: u64,
    epoch: u64,
    named: (u64, u64),
}

/// A kept entry whose textures are all still live.
struct ResolvedCachedView {
    entry: Entry,
    words: [u32; 4],
    stride_val: u32,
    null_view: u64,
    level: u8,
    texture: Option<Arc<crate::metal::texture::MetalTexture>>,
    depth: Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
    wrap: Option<BufferWrap>,
    typed_view: Option<Arc<TypedView>>,
}

/// mac: `WINMAC_METAL_BUFFER_CACHE=1` (off unless set): entries of buffer views (constant, table and placed) are
/// kept by record while the wraps' move epoch (`crate::metal::memory::move_epoch`) stays where it was when they
/// were made: a heap sync made the same buffer view record ~25,000 times a frame in the city, for slots the title
/// copies it to (76 % of buffer entries made had been made that frame, 12 % 1-3 frames before). A slot written
/// from one pins its wrap, names its range and notes its use as a making does. Not kept: views cut short, typed
/// views of shadows (their slots count their shadows), and any with a texture. Kept per thread: the recording
/// threads write the same hot records, and a shared cache's lock on them cost as much as the making it saved.
/// Measured (16 GB M5, city): ~29,000 slots a frame written from kept entries, heap mirroring's thread time
/// 5-15 % lower, standing still 12.2 / 20.3 fps against 12.2 / 19.5 off, no GPU errors.
fn buffer_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_BUFFER_CACHE");
        if on {
            tracing::info!("WINMAC_METAL_BUFFER_CACHE=1: buffer view entries are kept by record while no wrap moves");
        }
        on
    })
}

/// Kept buffer entries a thread holds at most: past it its cache is emptied.
const BUFFER_CACHE_CAP: usize = 8192;

/// Inline buffer records carry the aligned address in their low bits.
#[derive(Default)]
struct KeyHasher(u64);

impl std::hash::Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_u64(&mut self, n: u64) {
        let h = (n ^ (n >> 29)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // Aligned CBVs of one size in the same 512 MiB region still share low bits.
        // Fold high bits into the low bits used for the first bucket.
        self.0 = h ^ (h >> 32);
    }
}

type KeyMap<V> = HashMap<u64, V, std::hash::BuildHasherDefault<KeyHasher>>;

struct BufferShard {
    epoch: u64,
    entries: KeyMap<CachedMetalView>,
}

thread_local! {
    /// Each thread's kept buffer entries: the recording threads write the same records into many slots at
    /// once, and a shared cache's lock on a hot record was most of a lookup's time.
    static BUFFER_CACHE: std::cell::RefCell<Option<BufferShard>> = const { std::cell::RefCell::new(None) };
}

/// Slots written from a kept buffer entry, and thread caches emptied because the epoch moved or the cap was reached.
static BUFFER_HITS: AtomicU64 = AtomicU64::new(0);
static BUFFER_CLEARS: AtomicU64 = AtomicU64::new(0);

fn lookup_buffer_cache(key: u64) -> Option<ResolvedCachedView> {
    let now = crate::metal::memory::move_epoch();
    BUFFER_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let shard = c.as_mut()?;
        if shard.epoch != now {
            if !shard.entries.is_empty() {
                BUFFER_CLEARS.fetch_add(1, Ordering::Relaxed);
            }
            shard.entries.clear();
            shard.epoch = now;
            return None;
        }
        let c = shard.entries.get(&key)?;
        let wrap = c.wrap.filter(|w| w.epoch == now)?;
        let typed_view = match &c.typed_view {
            Some(w) => {
                let tv = w.upgrade()?;
                tv.last_used.store(crate::frame::current(), Ordering::Relaxed);
                Some(tv)
            }
            None => None,
        };
        Some(ResolvedCachedView {
            entry: c.entry,
            words: c.words,
            stride_val: c.stride_val,
            null_view: c.null_view,
            level: 0,
            texture: None,
            depth: None,
            wrap: Some(wrap),
            typed_view,
        })
    })
}

fn insert_buffer_cache(entries: &mut Vec<(u64, CachedMetalView)>) {
    if entries.is_empty() {
        return;
    }
    let now = crate::metal::memory::move_epoch();
    BUFFER_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let shard = c.get_or_insert_with(|| BufferShard { epoch: now, entries: KeyMap::default() });
        for (key, e) in entries.drain(..) {
            if e.wrap.is_none_or(|w| w.epoch != now) {
                continue;
            }
            if shard.epoch != now || shard.entries.len() >= BUFFER_CACHE_CAP {
                if !shard.entries.is_empty() {
                    BUFFER_CLEARS.fetch_add(1, Ordering::Relaxed);
                }
                shard.entries.clear();
                shard.epoch = now;
            }
            shard.entries.insert(key, e);
        }
    });
}

/// mac: the buffer cache's line with the frame summary ([`buffer_cache_on`]).
pub(crate) fn buffer_cache_log(frames: f64) {
    if !buffer_cache_on() {
        return;
    }
    let hits = BUFFER_HITS.swap(0, Ordering::Relaxed);
    let clears = BUFFER_CLEARS.swap(0, Ordering::Relaxed);
    tracing::info!(
        "metal buffer cache: {:.0} slots a frame written from a kept buffer entry; {:.1} thread caches emptied a frame (a wrap moved or full)",
        hits as f64 / frames.max(1.0),
        clears as f64 / frames.max(1.0)
    );
}

/// Kept entries by view index: shard `i % 64`, place `i / 64`.
static VIEW_CACHE: [RwLock<Vec<Option<CachedMetalView>>>; VIEW_CACHE_SHARDS] =
    [const { RwLock::new(Vec::new()) }; VIEW_CACHE_SHARDS];
/// Diagnostics: slots written from a kept entry, and slots that looked for one and made theirs.
static VIEW_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static VIEW_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct CacheStats {
    buffer_hits: u64,
    view_hits: u64,
    makes: u64,
}

impl CacheStats {
    fn flush(self) {
        for (counter, count) in [
            (&BUFFER_HITS, self.buffer_hits),
            (&VIEW_CACHE_HITS, self.view_hits),
            (&VIEW_CACHE_MISSES, self.makes),
        ] {
            if count != 0 {
                counter.fetch_add(count, Ordering::Relaxed);
            }
        }
    }
}

/// Slots written from a kept entry and slots that made theirs, since the last call.
pub(crate) fn take_view_cache_counts() -> (u64, u64) {
    (VIEW_CACHE_HITS.swap(0, Ordering::Relaxed), VIEW_CACHE_MISSES.swap(0, Ordering::Relaxed))
}

fn resolve_cached_entry(cached: &CachedMetalView, sampler: bool, frame: u64) -> Option<ResolvedCachedView> {
    if cached.sampler != sampler {
        return None;
    }
    let live = |w: &Weak<crate::metal::texture::MetalTexture>| w.upgrade().filter(|t| !t.is_evicted());
    if let Some(w) = &cached.owner {
        live(w)?.touch(frame);
    }
    let texture = match &cached.texture {
        Some(w) => Some(live(w)?),
        None => None,
    };
    let depth = match &cached.depth {
        Some((w, unordered)) => Some((live(w)?, *unordered)),
        None => None,
    };
    Some(ResolvedCachedView {
        entry: cached.entry,
        words: cached.words,
        stride_val: cached.stride_val,
        null_view: cached.null_view,
        level: cached.level,
        texture,
        depth,
        wrap: None,
        typed_view: None,
    })
}

fn lookup_view_cache(i: u32, generation: u32, sampler: bool, frame: u64) -> Option<ResolvedCachedView> {
    let shard = VIEW_CACHE[(i as usize) & (VIEW_CACHE_SHARDS - 1)].read().unwrap_or_else(|e| e.into_inner());
    let cached = shard.get((i as usize) >> 6)?.as_ref()?;
    if cached.generation != generation {
        return None;
    }
    resolve_cached_entry(cached, sampler, frame)
}

/// Keep only empty allocations. Take the vectors out of TLS while working:
/// a release can re-enter the recorder and must see its own scratch space.
fn scratch_on() -> bool {
    const NAME: &str = "WINMAC_METAL_SYNC_SCRATCH";
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::ab::flag(NAME, *ON.get_or_init(|| crate::switch::on(NAME)), |v| v != "0")
}

type DeferredDrop = (
    Option<super::ViewPin>,
    Option<Arc<crate::metal::texture::MetalTexture>>,
    Option<(Arc<crate::metal::texture::MetalTexture>, bool)>,
);

#[derive(Default)]
struct BatchScratch {
    drops: Vec<DeferredDrop>,
    noted: Vec<(u64, u32)>,
    live: Vec<(u32, u64)>,
    keys: Vec<(u32, u32)>,
    pins: Vec<Option<super::ViewPin>>,
    inserts: Vec<(u32, u32, CachedMetalView)>,
}

#[derive(Default)]
struct CacheScratch {
    table: Vec<(u32, CachedMetalView)>,
    placed: Vec<(u64, CachedMetalView)>,
    buffers: Vec<(u64, CachedMetalView)>,
}

thread_local! {
    static CHANGED: std::cell::Cell<Vec<(u32, u64)>> = const { std::cell::Cell::new(Vec::new()) };
    static BATCH: std::cell::Cell<BatchScratch> = std::cell::Cell::default();
    static CACHE_WORK: std::cell::Cell<CacheScratch> = std::cell::Cell::default();
}

/// A whole heap scan must not leave its peak allocation on every worker.
/// Ten vectors, each capped at 64 KiB per recording thread.
fn recycle<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() * size_of::<T>() > 64 * 1024 {
        *v = Vec::new();
    }
}

/// Keeps entries made by [`MetalHeap::write_view_in_stripe`], each with its
/// record's index and generation: table views' in [`VIEW_CACHE`] (unless a
/// view was let go since `forgot_before`), placed views' in [`PLACED_CACHE`].
fn keep_cached(entries: impl ExactSizeIterator<Item = (u32, u32, CachedMetalView)>, forgot_before: u64) {
    if entries.len() == 0 {
        return;
    }
    let reuse = scratch_on();
    let mut work = if reuse { CACHE_WORK.take() } else { CacheScratch::default() };
    let CacheScratch { table, placed, buffers } = &mut work;
    if !reuse {
        table.reserve_exact(entries.len());
    }
    for (i, generation, c) in entries {
        if c.wrap.is_some() {
            buffers.push((u64::from(generation) << 32 | u64::from(i), c));
        } else if super::inline::kind(generation) == 0 {
            table.push((i, c));
        } else {
            placed.push((u64::from(generation) << 32 | u64::from(i), c));
        }
    }
    insert_view_cache_batch(table, forgot_before);
    insert_placed_cache_batch(placed);
    insert_buffer_cache(buffers);
    if reuse {
        recycle(table);
        recycle(placed);
        recycle(buffers);
        CACHE_WORK.set(work);
    }
}

/// Keeps `entries`, unless a view was let go since `forgot_before`
/// (`super::views_forgot`): one of them may be stale.
fn insert_view_cache_batch(entries: &mut Vec<(u32, CachedMetalView)>, forgot_before: u64) {
    if entries.is_empty() || super::views_forgot() != forgot_before {
        entries.clear();
        return;
    }
    entries.sort_unstable_by_key(|(i, _)| (*i as usize) & (VIEW_CACHE_SHARDS - 1));
    let mut it = entries.drain(..).peekable();
    while let Some(&(first, _)) = it.peek() {
        let s = (first as usize) & (VIEW_CACHE_SHARDS - 1);
        let mut shard = VIEW_CACHE[s].write().unwrap_or_else(|e| e.into_inner());
        if super::views_forgot() != forgot_before {
            return;
        }
        while let Some((i, cached)) = it.next_if(|(i, _)| (*i as usize) & (VIEW_CACHE_SHARDS - 1) == s) {
            let place = (i as usize) >> 6;
            if shard.len() <= place {
                shard.resize_with(place + 1, || None);
            }
            shard[place] = Some(cached);
        }
    }
}

/// `WINMAC_METAL_PLACED_CACHE=1` (with
/// `WINMAC_METAL_VIEW_CACHE=1`): the entries of texture views named whole
/// in their records (`super::inline::PLACED`: a view shape and an address),
/// kept by the record's 64 bits, which say all of the view. A shard that
/// grows past [`PLACED_CACHE_CAP`] drops the entries of evicted textures,
/// and all of them past twice that.
fn placed_cache_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = view_cache_on() && crate::switch::on("WINMAC_METAL_PLACED_CACHE");
        if on {
            tracing::info!("WINMAC_METAL_PLACED_CACHE=1: entries of placed texture views are kept by record");
        }
        on
    })
}

const PLACED_CACHE_CAP: usize = 2048;

/// One shard of [`PLACED_CACHE`]: its entries, and the size past which
/// the next insert walks them for evicted owners.
struct PlacedShard {
    entries: HashMap<u64, CachedMetalView>,
    prune_above: usize,
}

impl PlacedShard {
    fn new() -> Self {
        Self { entries: HashMap::new(), prune_above: PLACED_CACHE_CAP }
    }

    /// Past `prune_above`, drops the entries of evicted textures, and all
    /// of them past twice [`PLACED_CACHE_CAP`]. With
    /// `amortize` ([`amortize_placed_sweeps`]): when most owners are still
    /// live the shard is walked again only after it grows by a quarter of
    /// the cap (lookups check their own owner on every hit), not on every
    /// insert batch past the cap.
    fn trim(&mut self, amortize: bool) {
        if self.entries.len() <= self.prune_above {
            return;
        }
        let started = crate::metal::queue::stats_timing_on().then(std::time::Instant::now);
        self.entries.retain(|_, v| v.owner.as_ref().is_none_or(|w| w.upgrade().is_some_and(|t| !t.is_evicted())));
        if self.entries.len() > PLACED_CACHE_CAP * 2 {
            self.entries.clear();
        }
        if amortize {
            self.prune_above = (self.entries.len() + PLACED_CACHE_CAP / 4).clamp(PLACED_CACHE_CAP, PLACED_CACHE_CAP * 2);
        }
        PLACED_SWEEPS.fetch_add(1, Ordering::Relaxed);
        if let Some(started) = started {
            PLACED_SWEEP_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

/// `WINMAC_METAL_AMORTIZE_VIEW_PRUNE=1`: a placed
/// cache shard past its cap is swept again only after it grows.
fn amortize_placed_sweeps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_AMORTIZE_VIEW_PRUNE");
        if on {
            tracing::info!("WINMAC_METAL_AMORTIZE_VIEW_PRUNE=1: a placed view cache shard is swept again only after it grows");
        }
        on
    })
}

/// Kept entries of placed texture views, by record key.
static PLACED_CACHE: [RwLock<Option<PlacedShard>>; VIEW_CACHE_SHARDS] = [const { RwLock::new(None) }; VIEW_CACHE_SHARDS];
/// Sweeps of [`PLACED_CACHE`] shards, and their CPU time (ns, with `WINMAC_METAL_STATS`).
static PLACED_SWEEPS: AtomicU64 = AtomicU64::new(0);
static PLACED_SWEEP_NS: AtomicU64 = AtomicU64::new(0);

/// The placed cache's sweeps and their time (ns) since the last call.
pub(crate) fn take_placed_sweeps() -> (u64, u64) {
    (PLACED_SWEEPS.swap(0, Ordering::Relaxed), PLACED_SWEEP_NS.swap(0, Ordering::Relaxed))
}

fn placed_shard(key: u64) -> usize {
    ((key ^ (key >> 16) ^ (key >> 33)) as usize) & (VIEW_CACHE_SHARDS - 1)
}

fn lookup_placed_cache(key: u64, frame: u64) -> Option<ResolvedCachedView> {
    let shard = PLACED_CACHE[placed_shard(key)].read().unwrap_or_else(|e| e.into_inner());
    resolve_cached_entry(shard.as_ref()?.entries.get(&key)?, false, frame)
}

fn insert_placed_cache_batch(entries: &mut Vec<(u64, CachedMetalView)>) {
    if entries.is_empty() {
        return;
    }
    entries.sort_unstable_by_key(|(k, _)| placed_shard(*k));
    let mut it = entries.drain(..).peekable();
    while let Some(&(first, _)) = it.peek() {
        let s = placed_shard(first);
        let mut shard = PLACED_CACHE[s].write().unwrap_or_else(|e| e.into_inner());
        let shard = shard.get_or_insert_with(PlacedShard::new);
        while let Some((k, cached)) = it.next_if(|(k, _)| placed_shard(*k) == s) {
            shard.entries.insert(k, cached);
        }
        shard.trim(amortize_placed_sweeps());
    }
}

/// Drops the kept entries of the view indices `descriptor::forget` let go.
pub(crate) fn forget_cached_views(indices: &[u32]) {
    if indices.is_empty() || !view_cache_on() {
        return;
    }
    let mut sorted = indices.to_vec();
    sorted.sort_unstable_by_key(|&i| (i as usize) & (VIEW_CACHE_SHARDS - 1));
    for run in sorted.chunk_by(|a, b| (*a as usize) & (VIEW_CACHE_SHARDS - 1) == (*b as usize) & (VIEW_CACHE_SHARDS - 1)) {
        let mut shard = VIEW_CACHE[(run[0] as usize) & (VIEW_CACHE_SHARDS - 1)].write().unwrap_or_else(|e| e.into_inner());
        for &i in run {
            if let Some(place) = shard.get_mut((i as usize) >> 6) {
                *place = None;
            }
        }
    }
}

/// How [`wrap_gone_batch`] handles live GPU `MetalHeap::entries` / `addresses` /
/// `strides` for slots whose backing wrap was removed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForgetMode {
    /// Leave live GPU entries intact without tracking a deferred completion.
    #[cfg(test)]
    KeepLive,
    /// Leave live GPU entries intact until the caller passes the returned
    /// [`DeferredSlots`] to [`finish_forgotten_slots`] after in-flight GPU work
    /// completes; any interim re-mirror or clear of these slots is routed
    /// through GPU-ordered `K_COPY` (`LATE`) so CPU writes never clobber entries
    /// still read by in-flight GPU commands.
    DeferUntilComplete,
}

/// Slots deferred by [`wrap_gone_batch`] waiting for [`finish_forgotten_slots`]
/// once in-flight GPU work completes.
pub(crate) type DeferredSlots = Vec<(Weak<MetalHeap>, Vec<u32>)>;

static DEFERRED_FORGET_PATCHES: AtomicU64 = AtomicU64::new(0);

/// Returns and resets the number of descriptor slot re-mirrors routed through
/// GPU-ordered `K_COPY` because the slot had an unfinished deferred wrap forget.
pub(crate) fn take_deferred_forget_patches() -> u64 {
    DEFERRED_FORGET_PATCHES.swap(0, Ordering::Relaxed)
}

/// Per-stripe state guarded by `MetalHeap::slot_locks[sid]`.
#[derive(Default)]
struct StripeState {
    textures: HashMap<u32, Arc<crate::metal::texture::MetalTexture>>,
    /// Per-slot count of active `ForgetMode::DeferUntilComplete` entries waiting
    /// for `finish_forgotten_slots` after in-flight GPU work completes.
    deferred_forgets: HashMap<u32, u32>,
}

/// A title heap's Metal twin.
pub(crate) struct MetalHeap {
    sampler: bool,
    count: u32,
    entries: *mut Entry,
    bytes: usize,
    handle: Handle,
    /// The record key each slot was made from (generation << 32 | index;
    /// 0: null or never made).
    keys: Box<[AtomicU64]>,
    /// The wrap instance id currently referenced by each slot (0 if none),
    /// and the stand-in texture buffer id used if that wrap is forgotten.
    slot_wraps: Box<[AtomicU64]>,
    slot_nulls: Box<[AtomicU64]>,
    /// Diagnostics: [`SlotMeta::level`] of each slot that shows a texture.
    slot_levels: Box<[std::sync::atomic::AtomicU8]>,
    /// Per-chunk 8-entry lock-free cache of `wrap_id`s already registered in
    /// [`USES`] for `(self, chunk)` (`Release`-stored only after `USES` insert).
    chunk_seen: Box<[[AtomicU64; 8]]>,
    /// Per-slot stripe locks guarding `entries`/`addresses`/`strides`/`keys`,
    /// the currently-bound CPU-fed texture per slot, and deferred wrap forgets.
    slot_locks: Box<[Mutex<StripeState>]>,
    /// Lock-free bitset mirroring keys in `StripeState::textures` so non-texture slots skip HashMap lookup.
    tex_bits: Box<[AtomicU64]>,
    /// Lock-free bitset mirroring keys in `StripeState::deferred_forgets`.
    deferred_forget_bits: Box<[AtomicU64]>,
    /// The frame of the last whole scan.
    scanned: AtomicU64,
    /// Slots made null by [`forget_uses`] waiting to be re-mirrored once new
    /// wraps arrive, and the wrap epoch when we last checked them.
    forgotten: Mutex<Vec<u32>>,
    forgotten_epoch: AtomicU64,
    /// A view heap's page table, view addresses and view marks.
    memory: Option<(Arc<Table>, Ours, Ours)>,
    /// A view heap's view-stride table.
    strides: Option<Ours>,
    /// Slots currently viewing a depth/stencil texture: `(texture, unordered)`.
    depth_slots: RwLock<HashMap<u32, (Arc<crate::metal::texture::MetalTexture>, bool)>>,
    /// Lock-free bitset mirroring keys in `depth_slots` so non-depth slots skip locking.
    depth_bits: Box<[AtomicU64]>,
    /// Slots holding an unordered view of a texture kind named by `crate::texback`.
    texback_slots: RwLock<HashMap<u32, usize>>,
    /// Lock-free bitset mirroring keys in `texback_slots`.
    texback_bits: Box<[AtomicU64]>,
    /// Slots currently referencing a [`TypedView`], keeping its `Arc` alive
    /// while the slot holds its `resource_id`.
    typed_slots: RwLock<HashMap<u32, Arc<TypedView>>>,
    /// Lock-free bitset mirroring keys in `typed_slots` so non-typed slots skip locking.
    typed_bits: Box<[AtomicU64]>,
    /// Slots holding a dimension-11 ray-tracing acceleration structure SRV (`slot -> (title_va, last_gpu)`).
    structure_slots: RwLock<HashMap<u32, (u64, u64)>>,
    /// Lock-free bitset mirroring keys in `structure_slots`.
    structure_bits: Box<[AtomicU64]>,
    /// Number of active RTAS SRV slots (fast-path skip when zero).
    structure_count: AtomicU32,
    /// Bumped whenever an RTAS SRV slot is inserted or its `(title_va, last_gpu)` changes.
    structure_epoch: AtomicU64,
    /// Empty TLAS header GPU address last written to `NULL_STRUCTURE_VIEW` (0 if uninitialized).
    null_structure_gpu: AtomicU64,
    /// Slots with entries the GPU has yet to write ([`MetalHeap::set`]).
    late_bits: Box<[AtomicU64]>,
    /// mac: the shadow typed view each slot shows, as a [`ShadowHold`]'s raw pointer (0: none); empty unless the
    /// shadows' uses are counted ([`shadow_uses_on`]). Written under the slot's stripe lock, by [`forget_uses`]
    /// and when the heap goes.
    slot_shadows: Box<[std::sync::atomic::AtomicUsize]>,
    /// mac: the [`SlotMeta::mip_ident`] of the mip handle texture each slot shows (0: none or another view);
    /// empty for samplers. Written under the slot's stripe lock.
    slot_mip_idents: Box<[AtomicU64]>,
}

// SAFETY: the entries are plain memory written slot by slot; the handle is a
// retained Metal object.
unsafe impl Send for MetalHeap {}
// SAFETY: as above.
unsafe impl Sync for MetalHeap {}

impl MetalHeap {
    /// A twin of `count` slots, all null. Returned in `Arc` so its address is
    /// fixed in memory before any slot registers itself in [`USES`].
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Arc<MetalHeap>> {
        let m = crate::metal::metal()?;
        // A view heap's pairs after its slots (`crate::metal::pages`), below
        // the null views; at least as many entries as shaders may index.
        let (views, samplers) = (winmac_shader::emit::HEAP_VIEWS as usize, winmac_shader::emit::HEAP_SAMPLERS as usize);
        let entries_count = if sampler {
            (count as usize).max(samplers)
        } else {
            let pairs_end = count as usize + pages::PAIR_ENTRIES as usize;
            if pairs_end > winmac_shader::emit::NULL_STRUCTURE_VIEW as usize {
                tracing::warn!(count, "metal: a view heap too large for its pairs below the null views");
            }
            pairs_end.max(views)
        };
        let bytes = (entries_count * size_of::<Entry>()).next_multiple_of(1 << 16);
        // SAFETY: a fresh, zeroed allocation of ours.
        let entries = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<Entry>();
        if entries.is_null() {
            return None;
        }
        let Some(w) = m.wrap(entries.cast(), bytes) else {
            // SAFETY: ours, unused.
            unsafe { VirtualFree(entries.cast(), 0, MEM_RELEASE) };
            return None;
        };
        let keys = (0..count).map(|_| AtomicU64::new(0)).collect();
        let slot_wraps = (0..count).map(|_| AtomicU64::new(0)).collect();
        let slot_nulls = (0..count).map(|_| AtomicU64::new(0)).collect();
        let slot_levels = (0..count).map(|_| std::sync::atomic::AtomicU8::new(0)).collect();
        let chunks = (count as usize).div_ceil(1 << WRAP_CHUNK_SHIFT);
        let chunk_seen = (0..chunks).map(|_| [const { AtomicU64::new(0) }; 8]).collect();
        // Every entry a null one to begin with: the title's unwritten slots
        // and indices past them read as the console reads zeroed
        // descriptors (nothing, of any type), where an entry of zeros names
        // texture or sampler id 0, which faults the GPU.
        let null = unwritten(sampler);
        for i in 0..entries_count {
            // SAFETY: inside the entries.
            unsafe { entries.add(i).write(null) };
        }
        let mut heap = MetalHeap {
            sampler,
            count,
            entries,
            bytes,
            handle: w.handle,
            keys,
            slot_wraps,
            slot_nulls,
            slot_levels,
            chunk_seen,
            slot_locks: (0..SLOT_LOCKS).map(|_| Mutex::new(StripeState::default())).collect(),
            tex_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            deferred_forget_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            scanned: AtomicU64::new(u64::MAX),
            forgotten: Mutex::new(Vec::new()),
            forgotten_epoch: AtomicU64::new(0),
            memory: None,
            strides: None,
            depth_slots: RwLock::new(HashMap::new()),
            depth_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            texback_slots: RwLock::new(HashMap::new()),
            texback_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            typed_slots: RwLock::new(HashMap::new()),
            typed_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            structure_slots: RwLock::new(HashMap::new()),
            structure_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            structure_count: AtomicU32::new(0),
            structure_epoch: AtomicU64::new(0),
            null_structure_gpu: AtomicU64::new(0),
            late_bits: (0..(count as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            slot_mip_idents: if sampler { Box::default() } else { (0..count).map(|_| AtomicU64::new(0)).collect() },
            slot_shadows: if !sampler && (cfg!(test) || shadow_uses_on()) {
                (0..count).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect()
            } else {
                Box::default()
            },
        };
        if !sampler {
            // The null views shaders read where a slot holds no buffer view:
            // null raw views with a stand-in for typed accesses (a texture
            // buffer id 0 faults the GPU).
            let null = Entry { gpu: 0, view: stand_in(0).unwrap_or(0), metadata: 0 };
            for i in [winmac_shader::emit::NULL_BUFFER_VIEW - 1, winmac_shader::emit::NULL_BUFFER_VIEW] {
                if (i as usize) < entries_count {
                    // SAFETY: inside the entries.
                    unsafe { entries.add(i as usize).write(null) };
                }
            }
            // Pairs are raw buffer views: stride 4.
            heap.strides = Ours::new((entries_count * 4).next_multiple_of(1 << 16));
            if let Some(strides) = &heap.strides {
                for i in count as usize..(count as usize + pages::PAIR_ENTRIES as usize).min(entries_count) {
                    // SAFETY: inside the table, a dword per entry.
                    unsafe { strides.at.cast::<u32>().add(i).write(4) };
                }
            }
            let addresses = Ours::new((entries_count * 16).next_multiple_of(1 << 16));
            let marks = pages::unmarked(entries_count);
            heap.memory = pages::table(entries, count).zip(addresses).zip(marks).map(|((t, a), m)| (t, a, m));
            if heap.memory.is_none() {
                tracing::warn!(count, "metal: no page table for a view heap: its title memory reads read 0");
            }
        }
        let heap = Arc::new(heap);
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(Arc::as_ptr(&heap) as usize, Arc::downgrade(&heap));
        Some(heap)
    }

    /// A view heap's page table and view addresses (GPU addresses, the
    /// root SRVs `t0` and `t1` in the memory space).
    pub(crate) fn memory(&self) -> Option<(u64, u64)> {
        self.memory.as_ref().map(|(t, a, _)| (t.gpu(), a.gpu))
    }

    /// A view heap's view-stride table (GPU address, the root SRV `t255`).
    pub(crate) fn strides(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.gpu)
    }

    /// A view heap's view marks (GPU address, the root SRV `VIEW_MARKS` in
    /// the memory space): none marks anything on Metal.
    pub(crate) fn marks(&self) -> Option<u64> {
        self.memory.as_ref().map(|(_, _, m)| m.gpu)
    }

    /// A view heap's index of wrap `id`'s raw SRV (its UAV is next), else
    /// of the null pair (`crate::metal::pages`).
    pub(crate) fn pair_index(&self, id: Option<u32>) -> Option<u32> {
        self.memory.as_ref().map(|(t, _, _)| t.pair_index(id))
    }

    /// Where a view heap's pairs start among its entries.
    pub(crate) fn pair_first(&self) -> Option<u32> {
        self.memory.as_ref().map(|(t, _, _)| t.first())
    }

    /// The Metal buffer of its entries, to bind at buffer 0 or 1.
    pub(crate) fn handle(&self) -> Handle {
        self.handle
    }

    /// Entry `index` as it is now and its dword of the view-stride table, for a log line
    /// (`crate::shader_replace::logs_views`).
    pub(crate) fn peek(&self, index: usize) -> Option<(Entry, u32)> {
        if (index + 1) * size_of::<Entry>() > self.bytes {
            return None;
        }
        // SAFETY: inside the entries (checked); a racing mirror gives a torn entry at worst, for a log.
        let entry = unsafe { self.entries.add(index).read_volatile() };
        // SAFETY: the table holds a dword per entry.
        let stride = self.strides.as_ref().map_or(0, |s| unsafe { s.at.cast::<u32>().add(index).read_volatile() });
        Some((entry, stride))
    }

    /// Entry `index` as a test sets it, in place of a view of the title's.
    #[cfg(all(test, winmac_dxc_metal))]
    pub(crate) fn set_for_test(&self, index: usize, entry: Entry) {
        assert!(index * size_of::<Entry>() < self.bytes);
        // SAFETY: inside the entries (checked); no GPU work reads them while a test writes.
        unsafe { write_entry(self.entries.add(index), entry) };
    }

    /// Tracks active dimension-11 RTAS SRV slots as `(title_va, last_gpu)`.
    fn set_structure_slot(&self, index: u32, loc: Option<(u64, u64)>) {
        let idx_u = index as usize;
        let Some(word) = self.structure_bits.get(idx_u >> 6) else { return };
        let bit = 1u64 << (idx_u & 63);
        if loc.is_none() && (word.load(Ordering::Relaxed) & bit) == 0 {
            return;
        }
        let mut map = self.structure_slots.write().unwrap_or_else(|e| e.into_inner());
        match loc {
            Some(state) => {
                let prev = map.insert(index, state);
                if prev.is_none() {
                    word.fetch_or(bit, Ordering::Release);
                    self.structure_count.fetch_add(1, Ordering::Release);
                }
                if prev != Some(state) {
                    self.structure_epoch.fetch_add(1, Ordering::Release);
                }
            }
            None => {
                if map.remove(&index).is_some() {
                    word.fetch_and(!bit, Ordering::Release);
                    self.structure_count.fetch_sub(1, Ordering::Release);
                }
            }
        }
    }

    pub(crate) fn has_structures(&self) -> bool {
        self.structure_count.load(Ordering::Acquire) != 0
    }

    pub(crate) fn structure_epoch(&self) -> u64 {
        self.structure_epoch.load(Ordering::Acquire)
    }

    /// Refreshes active dimension-11 RTAS SRV slots and `NULL_STRUCTURE_VIEW`
    /// to their current Metal TLAS headers (or the empty top level). Slot
    /// writes go through `slot_locks` and `set_slot(..., late=true)` so a
    /// recycled slot overwritten by `write_view_in_stripe` is always ordered
    /// after any queued RTAS `K_COPY` in `LATE`. Call only with no descriptor-
    /// heap locks held because `rt::empty_header` may submit the one-time
    /// empty TLAS build.
    pub(crate) fn refresh_structures(&self, kept: &mut Vec<crate::metal::rt::Kept>) {
        let Some(empty_gpu) = crate::metal::rt::empty_header() else { return };
        let null_slot = winmac_shader::emit::NULL_STRUCTURE_VIEW;
        if self.null_structure_gpu.load(Ordering::Acquire) != empty_gpu {
            let cap = self.bytes / size_of::<Entry>();
            if (null_slot as usize) < cap {
                // SAFETY: inside our committed entry array above all title slots.
                unsafe {
                    write_entry(
                        self.entries.add(null_slot as usize),
                        Entry { gpu: empty_gpu, view: 0, metadata: 0 },
                    );
                }
                self.null_structure_gpu.store(empty_gpu, Ordering::Release);
            }
        }
        let snapshot: Vec<(u32, u64, u64)> = {
            let map = self.structure_slots.read().unwrap_or_else(|e| e.into_inner());
            map.iter().map(|(&slot, &(va, last_gpu))| (slot, va, last_gpu)).collect()
        };
        if snapshot.is_empty() {
            return;
        }
        let mut resolved: HashMap<u64, u64> = HashMap::new();
        let mut updates: Vec<(u32, u64, u64)> = Vec::new();
        for (slot, title_va, last_gpu) in snapshot {
            let desired_gpu = if title_va == 0 {
                empty_gpu
            } else {
                *resolved.entry(title_va).or_insert_with(|| match crate::metal::rt::top_for_heap(title_va) {
                    Some((header, k)) => {
                        kept.push(k);
                        header
                    }
                    None => empty_gpu,
                })
            };
            if desired_gpu != last_gpu {
                updates.push((slot, title_va, desired_gpu));
            }
        }
        if updates.is_empty() {
            return;
        }
        let mut grouped: std::collections::BTreeMap<usize, Vec<(u32, u64, u64)>> = std::collections::BTreeMap::new();
        for item in updates {
            let stripe_idx = (item.0 as usize >> 8) & (SLOT_LOCKS - 1);
            grouped.entry(stripe_idx).or_default().push(item);
        }
        for (stripe_idx, items) in grouped {
            let _stripe = self.slot_locks[stripe_idx].lock().unwrap_or_else(|e| e.into_inner());
            let mut to_set: Vec<(u32, u64)> = Vec::new();
            {
                let mut map = self.structure_slots.write().unwrap_or_else(|e| e.into_inner());
                for (slot, expected_va, desired_gpu) in items {
                    if let Some((va, last_gpu)) = map.get_mut(&slot)
                        && *va == expected_va
                        && *last_gpu != desired_gpu
                    {
                        *last_gpu = desired_gpu;
                        to_set.push((slot, desired_gpu));
                    }
                }
            }
            for (slot, desired_gpu) in to_set {
                self.set_slot(slot, Entry { gpu: desired_gpu, view: 0, metadata: 0 }, None, true, None);
            }
        }
    }

    pub(crate) fn depth_at(&self, index: u32) -> Option<(Arc<crate::metal::texture::MetalTexture>, bool)> {
        let idx = index as usize;
        if idx >= self.count as usize || (self.depth_bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0 {
            return None;
        }
        self.depth_slots.read().unwrap_or_else(|e| e.into_inner()).get(&index).cloned()
    }

    /// If slot `index` holds an unordered view of a `crate::texback` texture, returns its title resource.
    pub(crate) fn texback_at(&self, index: u32) -> Option<This> {
        let idx = index as usize;
        if idx >= self.count as usize || (self.texback_bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0 {
            return None;
        }
        self.texback_slots.read().unwrap_or_else(|e| e.into_inner()).get(&index).map(|&r| r as This)
    }

    /// mac: slot `index` shows shadow typed view `hold` from here (none: no shadow), and no longer the one it
    /// showed: that one is released, after the new one was taken, so a slot written again with a view of the same
    /// shadow never leaves it unshown in between.
    #[inline]
    fn show_shadow(&self, index: usize, hold: Option<ShadowHold>) {
        let Some(slot) = self.slot_shadows.get(index) else {
            return;
        };
        if hold.is_none() && slot.load(Ordering::Relaxed) == 0 {
            return;
        }
        let old = slot.swap(hold.map_or(0, ShadowHold::into_raw), Ordering::AcqRel);
        if old != 0 {
            // SAFETY: a slot holds what `ShadowHold::into_raw` gave, and the swap took it out of the slot.
            drop(unsafe { ShadowHold::from_raw(old) });
        }
    }

    /// Makes every slot's entry again where its record changed: slot `i`'s
    /// record at `start + i * step`.
    pub(crate) fn scan(&self, start: u64, step: u64) {
        // Check region readability with `source_region` (one `VirtualQuery` per
        // committed region instead of a `ReadProcessMemory` syscall per 64 KiB page).
        let mut reg_end = 0u64;
        let mut reg_ok = false;
        for i in 0..self.count {
            let at = start + u64::from(i) * step;
            if at >= reg_end {
                let (end, ok) = crate::host::source_region(at as usize);
                reg_end = end as u64;
                reg_ok = ok;
            }
            if reg_ok {
                self.mirror(i, at);
            }
        }
    }

    /// Re-mirrors any slots forgotten by [`forget_uses`] once new wraps have
    /// arrived since the last check.
    pub(crate) fn sync_forgotten(&self, start: u64, step: u64) {
        let epoch = crate::metal::memory::wrap_epoch();
        if self.forgotten_epoch.load(Ordering::Acquire) == epoch {
            return;
        }
        let mut slots = {
            let mut list = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
            if list.is_empty() {
                self.forgotten_epoch.store(epoch, Ordering::Release);
                return;
            }
            self.forgotten_epoch.store(epoch, Ordering::Release);
            std::mem::take(&mut *list)
        };
        slots.sort_unstable();
        slots.dedup();
        let mut reg_end = 0u64;
        let mut reg_ok = false;
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for i in slots {
            if i >= self.count {
                continue;
            }
            let at = start + u64::from(i) * step;
            if at >= reg_end {
                let (end, ok) = crate::host::source_region(at as usize);
                reg_end = end as u64;
                reg_ok = ok;
            }
            if reg_ok {
                match ranges.last_mut() {
                    Some((_, last)) if *last == i => *last = i + 1,
                    _ => ranges.push((i, i + 1)),
                }
            }
        }
        if !ranges.is_empty() {
            self.sync_ranges(&ranges, start, step);
        }
    }

    /// Whether frame `frame` has not had its whole scan yet (and takes it).
    pub(crate) fn scan_due(&self, frame: u64) -> bool {
        self.scanned.swap(frame, Ordering::Relaxed) != frame
    }

    /// Lock-free check whether slot `index` at `handle` differs from its mirrored key.
    #[inline]
    pub(crate) fn needs_mirror(&self, index: u32, handle: u64) -> bool {
        if index >= self.count {
            return false;
        }
        // SAFETY: the caller passes a mapped descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        let cur = self.keys[index as usize].load(Ordering::Acquire);
        !((tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0))
    }

    /// Mirrors a batch of changed `(index, handle)` slots, sorting by slot index
    /// so adjacent slots in the same stripe share one stripe lock, one `VIEWS`
    /// read lock, one `WrapCacheGuard`, and one sharded `USES` update.
    pub(crate) fn sync_indices(&self, slots: &mut [(u32, u64)]) {
        if slots.is_empty() {
            return;
        }
        if slots.len() > 1 {
            slots.sort_unstable_by_key(|&(idx, _)| idx);
            let mut w = 1usize;
            for r in 1..slots.len() {
                if slots[r].0 != slots[w - 1].0 {
                    slots[w] = slots[r];
                    w += 1;
                }
            }
            self.sync_changed(&slots[..w]);
            return;
        }
        self.sync_changed(slots);
    }

    /// Mirrors changed slots across mapped slot ranges `ranges` (each `[first, last)`
    /// in ascending order), fast-skipping unchanged/clean-null slots inline and
    /// hoisting `BUILDING.read()`, `WrapCacheGuard`, per-stripe locks, `VIEWS.read()`,
    /// and sharded `USES` updates across all ranges.
    pub(crate) fn sync_ranges(&self, ranges: &[(u32, u32)], start: u64, step: u64) {
        let _timed = SyncTimer::start(0);
        let reuse = scratch_on();
        let mut changed = if reuse { CHANGED.take() } else { Vec::new() };
        for &(first, last) in ranges {
            let end = last.min(self.count);
            for idx in first..end {
                let handle = start + u64::from(idx) * step;
                // SAFETY: caller verified the region containing `handle` is mapped.
                let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                let key = u64::from(generation) << 32 | u64::from(i);
                let cur = self.keys[idx as usize].load(Ordering::Acquire);
                if (tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0) {
                    continue;
                }
                changed.push((idx, handle));
            }
        }
        if !changed.is_empty() {
            self.sync_changed(&changed);
        }
        if reuse {
            recycle(&mut changed);
            CHANGED.set(changed);
        }
    }

    fn sync_changed(&self, changed: &[(u32, u64)]) {
        let _timed = SyncTimer::start(1);
        if make_kinds_on() {
            SYNC_CALLS[usize::from(changed.len() > 1)].fetch_add(1, Ordering::Relaxed);
            SYNC_CALLS[2].fetch_add(changed.len() as u64, Ordering::Relaxed);
        }
        let cache = view_cache_on();
        let frame = if cache { crate::frame::current() } else { 0 };
        if changed.len() == 1 {
            let (idx, handle) = changed[0];
            let mut drop_item = None;
            let mut cache_insert = None;
            let mut forgot_before = 0;
            {
                let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
                let _wrap_cache = crate::metal::memory::WrapCacheGuard::enter();
                let sid = (idx as usize >> 8) & (SLOT_LOCKS - 1);
                let mut stripe = self.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: the caller verified the page containing `handle` is mapped.
                let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                let key = u64::from(generation) << 32 | u64::from(i);
                let cur = self.keys[idx as usize].load(Ordering::Acquire);
                let noted = if (tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0) {
                    None
                } else if tag != VIEW_TAG || key == 0 {
                    drop_item = self.clear_in_stripe(&mut stripe.textures, idx);
                    None
                } else if let Some(hit) = self.cached_view(cache, i, generation, frame, None) {
                    let (d, n) = self.write_cached_in_stripe(&mut stripe.textures, idx, key, hit);
                    drop_item = d;
                    n
                } else {
                    forgot_before = super::views_forgot();
                    let view = view_at(i, generation);
                    let (d, n, cached) = self.write_view_in_stripe(&mut stripe.textures, idx, key, generation, view, cache, None);
                    drop_item = d;
                    cache_insert = cached.map(|c| (i, generation, c));
                    n
                };
                drop(stripe);
                keep_cached(cache_insert.into_iter(), forgot_before);
                if let Some((wrap_id, chunk)) = noted {
                    self.note_use_chunk(wrap_id, chunk);
                }
            }
            drop(drop_item);
            return;
        }
        let mut stats = CacheStats::default();
        let reuse = scratch_on();
        let mut batch = if reuse { BATCH.take() } else { BatchScratch::default() };
        let BatchScratch { drops, noted, live: stripe_live, keys: batch_keys, pins, inserts: cache_inserts } = &mut batch;
        {
            let t = SyncTimer::start(5);
            let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
            let _wrap_cache = crate::metal::memory::WrapCacheGuard::enter();
            drop(t);
            let mut pos = 0usize;
            while pos < changed.len() {
                let sid = (changed[pos].0 as usize >> 8) & (SLOT_LOCKS - 1);
                let mut end_pos = pos + 1;
                while end_pos < changed.len() && ((changed[end_pos].0 as usize >> 8) & (SLOT_LOCKS - 1)) == sid {
                    end_pos += 1;
                }
                let t = SyncTimer::start(6);
                let mut stripe = self.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
                drop(t);
                stripe_live.clear();
                batch_keys.clear();
                for &(idx, handle) in &changed[pos..end_pos] {
                    // Re-read under the stripe lock so a slower thread cannot overwrite a newer record.
                    // SAFETY: the caller verified the page containing `handle` is mapped.
                    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
                    let key = u64::from(generation) << 32 | u64::from(i);
                    let cur = self.keys[idx as usize].load(Ordering::Acquire);
                    if (tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0) {
                        continue;
                    }
                    if tag != VIEW_TAG || key == 0 {
                        if let Some(d) = self.clear_in_stripe(&mut stripe.textures, idx) {
                            drops.push(d);
                        }
                    } else if let Some(hit) = self.cached_view(cache, i, generation, frame, Some(&mut stats)) {
                        let (d, n) = self.write_cached_in_stripe(&mut stripe.textures, idx, key, hit);
                        if let Some(d) = d {
                            drops.push(d);
                        }
                        if let Some(u) = n {
                            noted.push(u);
                        }
                    } else {
                        stripe_live.push((idx, key));
                        batch_keys.push((i, generation));
                    }
                }
                if !batch_keys.is_empty() {
                    let forgot_before = super::views_forgot();
                    let t = SyncTimer::start(7);
                    super::views_at_batch(batch_keys, pins);
                    drop(t);
                    let records = stripe_live.iter().copied().zip(batch_keys.iter().copied());
                    for (((idx, key), (i, generation)), pin) in records.zip(pins.drain(..)) {
                        let (drop_item, use_item, cached) =
                            self.write_view_in_stripe(&mut stripe.textures, idx, key, generation, pin, cache, Some(&mut stats));
                        if let Some(d) = drop_item {
                            drops.push(d);
                        }
                        if let Some(u) = use_item {
                            noted.push(u);
                        }
                        cache_inserts.extend(cached.map(|c| (i, generation, c)));
                    }
                    drop(stripe);
                    let t = SyncTimer::start(8);
                    keep_cached(cache_inserts.drain(..), forgot_before);
                    drop(t);
                }
                pos = end_pos;
            }
            if !noted.is_empty() {
                let t = SyncTimer::start(9);
                self.note_uses_batch(noted);
                drop(t);
            }
            let t = SyncTimer::start(10);
            drop(_wrap_cache);
            drop(_building);
            drop(t);
        }
        // A report racing this sync can see its counts in the next interval.
        // Publish them after unlocking and before releasing anything that can reenter.
        stats.flush();
        let t = SyncTimer::start(10);
        // Pins and displaced textures must be released only after BUILDING
        // and the stripe locks are gone, even when reusing the allocation.
        if reuse {
            recycle(drops);
            recycle(noted);
            recycle(stripe_live);
            recycle(batch_keys);
            recycle(pins);
            recycle(cache_inserts);
            BATCH.set(batch);
        } else {
            drop(batch);
        }
        drop(t);
    }

    #[inline]
    fn chunk_has_wrap(&self, chunk: u32, wrap_id: u64) -> bool {
        for s in &self.chunk_seen[chunk as usize] {
            if s.load(Ordering::Acquire) == wrap_id {
                return true;
            }
        }
        false
    }

    #[inline]
    fn chunk_mark_wrap(&self, chunk: u32, wrap_id: u64) {
        let row = &self.chunk_seen[chunk as usize];
        for s in row {
            let cur = s.load(Ordering::Relaxed);
            if cur == wrap_id {
                return;
            }
            if cur == 0 && s.compare_exchange(0, wrap_id, Ordering::Release, Ordering::Relaxed).is_ok() {
                return;
            }
        }
        let slot = ((wrap_id ^ (wrap_id >> 17)) as usize) & 7;
        row[slot].store(wrap_id, Ordering::Release);
    }

    #[inline]
    fn set_typed_slot(&self, index: u32, tv: Option<Arc<TypedView>>) {
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let old = if let Some(tv) = tv {
            self.typed_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
            self.typed_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, tv)
        } else if (self.typed_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.typed_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
            self.typed_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index)
        } else {
            None
        };
        drop(old);
    }

    /// Clears slot `index` to unwritten while holding `BUILDING.read()` and its stripe lock.
    #[allow(clippy::type_complexity)]
    fn clear_in_stripe(
        &self,
        stripe: &mut HashMap<u32, Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
    ) -> Option<DeferredDrop> {
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let mut old_tex = None;
        let mut old_depth = None;
        if (self.tex_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.tex_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
            old_tex = stripe.remove(&index);
            if let Some(old) = &old_tex {
                crate::metal::texture::note_slot_level(old, self.slot_levels[idx_u].load(Ordering::Relaxed), false);
                crate::metal::texture::remove_slot(old);
            }
        }
        if (self.depth_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.depth_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        if (self.texback_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.texback_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        self.set_typed_slot(index, None);
        self.set_structure_slot(index, None);
        self.slot_wraps[idx_u].store(0, Ordering::Relaxed);
        self.slot_nulls[idx_u].store(0, Ordering::Relaxed);
        self.show_shadow(idx_u, None);
        self.set_slot(index, unwritten(self.sampler), Some(([0; 4], 0)), false, old_tex.as_ref());
        self.keys[idx_u].store(0, Ordering::Release);
        (old_tex.is_some() || old_depth.is_some()).then_some((None, old_tex, old_depth))
    }

    /// Writes resolved `view` for `key` into slot `index` while holding
    /// `BUILDING.read()` and its stripe lock.
    #[allow(clippy::type_complexity)]
    fn write_view_in_stripe(
        &self,
        stripe: &mut HashMap<u32, Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        generation: u32,
        view: Option<super::ViewPin>,
        cache: bool,
        stats: Option<&mut CacheStats>,
    ) -> (
        Option<DeferredDrop>,
        Option<(u64, u32)>,
        Option<CachedMetalView>,
    ) {
        let _timed = SyncTimer::start(4);
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let had_tex = (self.tex_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0;
        let mut old_tex = None;
        let mut old_depth = None;
        let mut meta = SlotMeta::default();
        let epoch_before = crate::metal::memory::wrap_epoch();
        let move_before = crate::metal::memory::move_epoch();
        // The slot stops showing its texture before the new entry is made, so
        // that a texture this slot alone showed from a finer level can be
        // made smaller for it (`WINMAC_METAL_TEX_VIEW_LEVELS`).
        if had_tex && let Some(old) = stripe.get(&index) {
            crate::metal::texture::note_slot_level(old, self.slot_levels[idx_u].load(Ordering::Relaxed), false);
        }
        // `WINMAC_MIPS_ON_CARD`: a view of a mip handle is
        // noted before its entry is made, under the stripe's lock: an
        // exchange of the handle's texture that runs meanwhile finds the
        // slot and writes it again when this is done ([`remake_mip`]).
        if let Some(View::Placed(_, resource, desc)) = view.as_deref()
            && resource[0] != 1
            && crate::mips::is_handle(u64::from(desc[10]) | u64::from(desc[11]) << 32)
        {
            let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            crate::metal::mipcard::slot_made(handle, self as *const MetalHeap as usize, index, key, resource, desc);
        }
        let kinds_at = make_kinds_on().then(std::time::Instant::now);
        let entry = match view.as_deref() {
            Some(v) => entry(v, self.sampler, &mut meta),
            None => unwritten(self.sampler),
        };
        if let Some(at) = kinds_at {
            note_make_kind(view.as_deref(), &meta, at.elapsed().as_nanos() as u64);
            note_make_recurrence(view.as_deref(), &meta, key);
        }
        // mac (`WINMAC_METAL_MIP_KEEP`, on): a view of a mip handle that shows no texture yet, in a slot showing
        // another level set of the same texture, keeps that one until the handle's exchange writes the slot again
        // ([`remake_mip`]) instead of reading zeros meanwhile (black, and see-through where alpha is tested).
        let keep = mip_keep_on()
            && keeps_level_set(
                meta.mip_null,
                meta.mip_ident,
                had_tex,
                self.slot_mip_idents.get(idx_u).map_or(0, |s| s.load(Ordering::Relaxed)),
                self.late_bits[idx_u >> 6].load(Ordering::Acquire) & bit != 0,
            )
            && match stripe.get(&index) {
                Some(old) => {
                    meta.texture = Some(old.clone());
                    meta.level = self.slot_levels[idx_u].load(Ordering::Relaxed);
                    true
                }
                None => false,
            };
        if keep {
            MIP_KEPT.fetch_add(1, Ordering::Relaxed);
        }
        let mip_ident = if keep || !meta.mip_null { meta.mip_ident } else { 0 };
        let had_shadow = meta.shadow.is_some();
        self.show_shadow(idx_u, meta.shadow.take());
        let revisit = meta.revisit;
        let new_tex = meta.texture;
        let new_depth = meta.depth;
        let new_texback = meta.texback;
        let wrap_id = meta.wrap_id;
        let null_view = meta.null_view;
        let words = if self.memory.is_some() {
            super::host::address_words(view.as_deref(), crate::shader_cache::descriptor_as_data())
        } else {
            [0; 4]
        };
        let stride_val = if self.strides.is_some() {
            view.as_deref().map_or(0, |v| super::host::view_stride(v) | super::host::view_kind(v))
        } else {
            0
        };
        let has_view = view.is_some();
        let cached = (cache
            && has_view
            && self.cacheable(generation)
            && wrap_id == 0
            && meta.missed_va == 0
            && new_texback.is_none()
            && !revisit
            && (meta.cache_owner.is_some() || meta.cache_sampler))
            .then(|| CachedMetalView {
                generation,
                sampler: self.sampler,
                entry,
                words,
                stride_val,
                null_view,
                level: meta.level,
                owner: meta.cache_owner.as_ref().map(Arc::downgrade),
                texture: new_tex.as_ref().map(Arc::downgrade),
                depth: new_depth.as_ref().map(|(t, unordered)| (Arc::downgrade(t), *unordered)),
                wrap: None,
                typed_view: None,
            });
        // mac (`WINMAC_METAL_BUFFER_CACHE`): a buffer entry of a wrap, whole, no texture, not a shadow's.
        let cached = cached.or_else(|| {
            (cache
                && buffer_cache_on()
                && !self.sampler
                && has_view
                && wrap_id != 0
                && meta.missed_va == 0
                && meta.wrap_handle != 0
                && !meta.no_cache
                && !had_shadow
                && !revisit
                && meta.mip == 0
                && new_texback.is_none()
                && new_tex.is_none()
                && new_depth.is_none()
                && meta.cache_owner.is_none())
            .then(|| CachedMetalView {
                generation,
                sampler: false,
                entry,
                words,
                stride_val,
                null_view,
                level: 0,
                owner: None,
                texture: None,
                depth: None,
                wrap: Some(BufferWrap { wrap_id, handle: meta.wrap_handle, epoch: move_before, named: meta.named }),
                typed_view: meta.typed_view.as_ref().map(Arc::downgrade),
            })
        });
        if cache && has_view && self.cacheable(generation) {
            if let Some(stats) = stats {
                stats.makes += 1;
            } else {
                VIEW_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
            }
        }
        let defer_view = view.as_ref().is_some_and(|v| v.has_held());
        self.slot_nulls[idx_u].store(null_view, Ordering::Relaxed);
        self.slot_wraps[idx_u].store(wrap_id, Ordering::Relaxed);
        let chunk = index >> WRAP_CHUNK_SHIFT;
        let wrap_noted = (wrap_id != 0 && !self.chunk_has_wrap(chunk, wrap_id)).then_some((wrap_id, chunk));
        if let Some(new) = new_tex.as_ref() {
            crate::metal::texture::note_slot_level(new, meta.level, true);
            self.slot_levels[idx_u].store(meta.level, Ordering::Relaxed);
        }
        let mut late = false;
        if new_tex.is_some() || had_tex {
            let same_tex = match (if had_tex { stripe.get(&index) } else { None }, new_tex.as_ref()) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same_tex {
                old_tex = match new_tex {
                    Some(t) => {
                        late = crate::metal::texture::add_slot(&t);
                        self.tex_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
                        stripe.insert(index, t)
                    }
                    None => {
                        self.tex_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
                        stripe.remove(&index)
                    }
                };
                if let Some(old) = &old_tex {
                    crate::metal::texture::remove_slot(old);
                }
            } else if late_entries() && let Some(t) = &new_tex {
                late = crate::metal::texture::queue_upload(t);
            }
        }
        if let Some(dt) = new_depth {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, dt);
            self.depth_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
        } else if (self.depth_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.depth_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        if let Some(tb) = new_texback {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, tb);
            self.texback_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
        } else if (self.texback_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.texback_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        self.set_typed_slot(index, meta.typed_view.take());
        self.set_structure_slot(index, meta.structure.map(|va| (va, entry.gpu)));
        // A kept slot's entry is the one it holds: not written again.
        if !keep {
            self.set_slot(index, entry, Some((words, stride_val)), late, old_tex.as_ref());
        } else {
            self.write_aux(index, words, stride_val);
        }
        if let Some(s) = self.slot_mip_idents.get(idx_u) {
            s.store(mip_ident, Ordering::Relaxed);
        }
        self.publish_key(index, if has_view { key } else { 0 }, meta.missed_va, || {
            crate::metal::memory::wrap_epoch() != epoch_before
                && crate::metal::memory::translate(meta.missed_va, 1).is_some()
        });
        if revisit {
            // As a slot whose wrap was missed: mirrored again at the next sync.
            self.keys[idx_u].store(FORGOTTEN_KEY, Ordering::Release);
            self.forgotten.lock().unwrap_or_else(|e| e.into_inner()).push(index);
            self.forgotten_epoch.store(u64::MAX, Ordering::Release);
        }
        let drop_item = (defer_view || old_tex.is_some() || old_depth.is_some()).then_some((
            if defer_view { view } else { None },
            old_tex,
            old_depth,
        ));
        (drop_item, wrap_noted, cached)
    }

    /// A page may arrive before registration (caught by the recheck) or after it
    /// (caught by wraps_arrived). The latter must be able to invalidate the key.
    fn publish_key(&self, index: u32, key: u64, missed_va: u64, arrived: impl FnOnce() -> bool) {
        let slot = &self.keys[index as usize];
        slot.store(key, Ordering::Release);
        if missed_va != 0 {
            note_missed_slot(missed_va >> 16, self as *const Self as usize, index);
            if arrived() {
                slot.store(FORGOTTEN_KEY, Ordering::Release);
                self.forgotten.lock().unwrap_or_else(|e| e.into_inner()).push(index);
                self.forgotten_epoch.store(u64::MAX, Ordering::Release);
            }
        }
    }

    /// Whether entries of views of record generation `generation` are kept:
    /// table views, and with `WINMAC_METAL_PLACED_CACHE` placed views in a
    /// view heap.
    fn cacheable(&self, generation: u32) -> bool {
        match super::inline::kind(generation) {
            0 => true,
            super::inline::PLACED => !self.sampler && placed_cache_on(),
            _ => false,
        }
    }

    /// The kept entry of view `(i, generation)` for this heap, if kept and live.
    #[inline]
    fn cached_view(
        &self,
        cache: bool,
        i: u32,
        generation: u32,
        frame: u64,
        stats: Option<&mut CacheStats>,
    ) -> Option<ResolvedCachedView> {
        let _timed = SyncTimer::start(2);
        if cache && !self.sampler && buffer_cache_on()
            && let Some(hit) = lookup_buffer_cache(u64::from(generation) << 32 | u64::from(i))
        {
            if let Some(stats) = stats {
                stats.buffer_hits += 1;
            } else {
                BUFFER_HITS.fetch_add(1, Ordering::Relaxed);
            }
            return Some(hit);
        }
        if !cache || !self.cacheable(generation) {
            return None;
        }
        let hit = if super::inline::kind(generation) == 0 {
            lookup_view_cache(i, generation, self.sampler, frame)?
        } else {
            lookup_placed_cache(u64::from(generation) << 32 | u64::from(i), frame)?
        };
        if let Some(stats) = stats {
            stats.view_hits += 1;
        } else {
            VIEW_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        }
        Some(hit)
    }

    /// Writes kept entry `hit` for `key` into slot `index` while holding
    /// `BUILDING.read()` and its stripe lock: [`write_view_in_stripe`] for a
    /// view of no wrap, with the entry already made.
    #[allow(clippy::type_complexity)]
    fn write_cached_in_stripe(
        &self,
        stripe: &mut HashMap<u32, Arc<crate::metal::texture::MetalTexture>>,
        index: u32,
        key: u64,
        hit: ResolvedCachedView,
    ) -> (
        Option<DeferredDrop>,
        Option<(u64, u32)>,
    ) {
        let _timed = SyncTimer::start(3);
        let idx_u = index as usize;
        let bit = 1u64 << (idx_u & 63);
        let had_tex = (self.tex_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0;
        let mut old_tex = None;
        let mut old_depth = None;
        if had_tex && let Some(old) = stripe.get(&index) {
            crate::metal::texture::note_slot_level(old, self.slot_levels[idx_u].load(Ordering::Relaxed), false);
        }
        self.slot_nulls[idx_u].store(hit.null_view, Ordering::Relaxed);
        // mac: a kept buffer entry does what its making did for its wrap: pinned, its range named, its use noted.
        let wrap_id = hit.wrap.map_or(0, |w| w.wrap_id);
        let mut wrap_noted = None;
        if let Some(w) = hit.wrap {
            crate::metal::memory::pin(w.handle);
            pages::name_holding(w.named.0, w.named.1);
            let chunk = index >> WRAP_CHUNK_SHIFT;
            wrap_noted = (!self.chunk_has_wrap(chunk, w.wrap_id)).then_some((w.wrap_id, chunk));
        }
        self.slot_wraps[idx_u].store(wrap_id, Ordering::Relaxed);
        self.show_shadow(idx_u, None);
        if let Some(new) = hit.texture.as_ref() {
            crate::metal::texture::note_slot_level(new, hit.level, true);
            self.slot_levels[idx_u].store(hit.level, Ordering::Relaxed);
        }
        let mut late = false;
        if hit.texture.is_some() || had_tex {
            let same_tex = match (if had_tex { stripe.get(&index) } else { None }, hit.texture.as_ref()) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same_tex {
                old_tex = match hit.texture {
                    Some(t) => {
                        late = crate::metal::texture::add_slot(&t);
                        self.tex_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
                        stripe.insert(index, t)
                    }
                    None => {
                        self.tex_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
                        stripe.remove(&index)
                    }
                };
                if let Some(old) = &old_tex {
                    crate::metal::texture::remove_slot(old);
                }
            } else if late_entries() && let Some(t) = &hit.texture {
                late = crate::metal::texture::queue_upload(t);
            }
        }
        if let Some(dt) = hit.depth {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).insert(index, dt);
            self.depth_bits[idx_u >> 6].fetch_or(bit, Ordering::Release);
        } else if (self.depth_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            old_depth = self.depth_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.depth_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        if (self.texback_bits[idx_u >> 6].load(Ordering::Relaxed) & bit) != 0 {
            self.texback_slots.write().unwrap_or_else(|e| e.into_inner()).remove(&index);
            self.texback_bits[idx_u >> 6].fetch_and(!bit, Ordering::Release);
        }
        self.set_typed_slot(index, hit.typed_view);
        self.set_structure_slot(index, None);
        self.set_slot(index, hit.entry, Some((hit.words, hit.stride_val)), late, old_tex.as_ref());
        self.keys[idx_u].store(key, Ordering::Release);
        ((old_tex.is_some() || old_depth.is_some()).then_some((None, old_tex, old_depth)), wrap_noted)
    }

    #[inline]
    fn write_aux(&self, index: u32, words: [u32; 4], stride_val: u32) {
        let idx_u = index as usize;
        if let Some((_, addresses, _)) = &self.memory {
            // SAFETY: the view addresses hold 16 bytes per slot.
            unsafe { addresses.at.cast::<[u32; 4]>().add(idx_u).write(words) };
        }
        if let Some(strides) = &self.strides {
            // SAFETY: the stride table holds a dword per slot.
            unsafe { strides.at.cast::<u32>().add(idx_u).write_volatile(stride_val) };
        }
    }

    /// Writes slot `index`'s entry (and optional `(addresses, stride)` aux data),
    /// or queues a GPU-ordered `K_COPY` ([`take_late`]) whenever `late` is set,
    /// the slot already has a pending GPU write, or the slot has an unfinished
    /// deferred wrap forget (`deferred_forget_bits`): work already submitted
    /// keeps reading the old entry/addresses/stride until the GPU executes the
    /// copy.
    fn set_slot(
        &self,
        index: u32,
        entry: Entry,
        aux: Option<([u32; 4], u32)>,
        late: bool,
        old: Option<&Arc<crate::metal::texture::MetalTexture>>,
    ) {
        let i = index as usize;
        if let Some(s) = self.slot_mip_idents.get(i) {
            s.store(0, Ordering::Relaxed);
        }
        let bit = 1u64 << (i & 63);
        let is_late = (self.late_bits[i >> 6].load(Ordering::Acquire) & bit) != 0;
        let deferred_forget = (self.deferred_forget_bits[i >> 6].load(Ordering::Acquire) & bit) != 0;
        if !late && !is_late && !deferred_forget {
            // SAFETY: inside our entries.
            unsafe { write_entry(self.entries.add(i), entry) };
            if let Some((words, stride_val)) = aux {
                self.write_aux(index, words, stride_val);
            }
            return;
        }
        if !late && !is_late && deferred_forget {
            DEFERRED_FORGET_PATCHES.fetch_add(1, Ordering::Relaxed);
        }
        let me = self as *const MetalHeap as usize;
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        *slots.get_or_insert_with(HashMap::new).entry((me, index)).or_default() += 1;
        self.late_bits[i >> 6].fetch_or(bit, Ordering::Release);
        {
            let mut q = LATE.lock().unwrap_or_else(|e| e.into_inner());
            q.push((me, index, entry, aux, old.cloned()));
            HAS_LATE.store(true, Ordering::Release);
        }
        LATE_WRITES.fetch_add(1, Ordering::Relaxed);
    }

    /// Writes slot `index`'s entry without modifying `addresses`/`strides`.
    fn set(&self, index: u32, entry: Entry, late: bool, old: Option<&Arc<crate::metal::texture::MetalTexture>>) {
        self.set_slot(index, entry, None, late, old);
    }

    /// `WINMAC_MIPS_ON_CARD`, [`remake_mip_batch`]: applies a slice of slot
    /// remakes belonging to one stripe of this heap under a single stripe lock,
    /// reusing computed [`Entry`] results for identical `(resource, desc)`
    /// descriptors within the batch. Appends displaced textures to `displaced`
    /// so they are dropped after locks are released.
    #[allow(clippy::type_complexity)]
    fn remake_stripe_batch(
        &self,
        stripe_idx: usize,
        items: &[(u32, u64, [u32; 14], [u32; 16])],
        cache: &mut Vec<(bool, [u32; 14], [u32; 16], Entry, Option<Arc<crate::metal::texture::MetalTexture>>, u8, u64, bool)>,
        displaced: &mut Vec<Arc<crate::metal::texture::MetalTexture>>,
        stale: &mut Vec<(usize, u32)>,
        heap_key: usize,
    ) -> u64 {
        let mut remade = 0u64;
        let mut stripe = self.slot_locks[stripe_idx].lock().unwrap_or_else(|e| e.into_inner());
        for &(index, key, resource, desc) in items {
            if index >= self.count {
                stale.push((heap_key, index));
                continue;
            }
            let i = index as usize;
            if self.keys[i].load(Ordering::Acquire) != key {
                stale.push((heap_key, index));
                continue;
            }
            let bit = 1u64 << (i & 63);
            let had_tex = self.tex_bits[i >> 6].load(Ordering::Relaxed) & bit != 0;
            if had_tex && let Some(old) = stripe.textures.get(&index) {
                crate::metal::texture::note_slot_level(old, self.slot_levels[i].load(Ordering::Relaxed), false);
            }
            let cached = cache
                .iter()
                .find(|(s, r, d, ..)| *s == self.sampler && *r == resource && *d == desc)
                .map(|(_, _, _, e, tex, lvl, ident, null)| (*e, tex.clone(), *lvl, *ident, *null));
            let (entry, texture, level, mip_ident, mip_null, shadow) = match cached {
                Some((e, tex, lvl, ident, null)) => (e, tex, lvl, ident, null, None),
                None => {
                    let mut meta = SlotMeta::default();
                    let e = entry(&View::Placed(false, resource, desc), self.sampler, &mut meta);
                    let shadow = meta.shadow.take();
                    if shadow.is_none() {
                        cache.push((
                            self.sampler,
                            resource,
                            desc,
                            e,
                            meta.texture.clone(),
                            meta.level,
                            meta.mip_ident,
                            meta.mip_null,
                        ));
                    }
                    (e, meta.texture, meta.level, meta.mip_ident, meta.mip_null, shadow)
                }
            };
            if let Some(s) = self.slot_mip_idents.get(i) {
                s.store(if mip_null { 0 } else { mip_ident }, Ordering::Relaxed);
            }
            self.show_shadow(i, shadow);
            let old = match texture {
                Some(t) => {
                    crate::metal::texture::note_slot_level(&t, level, true);
                    self.slot_levels[i].store(level, Ordering::Relaxed);
                    self.tex_bits[i >> 6].fetch_or(bit, Ordering::Release);
                    stripe.textures.insert(index, t)
                }
                None => {
                    self.tex_bits[i >> 6].fetch_and(!bit, Ordering::Release);
                    stripe.textures.remove(&index)
                }
            };
            self.set(index, entry, true, old.as_ref());
            if let Some(old) = old {
                displaced.push(old);
            }
            remade += 1;
        }
        remade
    }

    /// Makes slot `index`'s entry from the title's record at `handle`.
    pub(crate) fn mirror(&self, index: u32, handle: u64) {
        if index >= self.count {
            return;
        }
        // SAFETY: the caller passes a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        let slot = &self.keys[index as usize];
        let cur = slot.load(Ordering::Acquire);
        if (tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0) {
            return;
        }
        let cache = view_cache_on();
        let frame = if cache { crate::frame::current() } else { 0 };
        let drop_item = {
            let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
            let mut stripe = self.slot_locks[(index as usize >> 8) & (SLOT_LOCKS - 1)].lock().unwrap_or_else(|e| e.into_inner());
            // Re-read under the stripe lock so a slower thread cannot overwrite a newer record.
            // SAFETY: the caller passes a descriptor slot in title memory.
            let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
            let key = u64::from(generation) << 32 | u64::from(i);
            let cur = slot.load(Ordering::Acquire);
            let (drop_item, noted) = if (tag == VIEW_TAG && key != 0 && cur == key) || ((tag != VIEW_TAG || key == 0) && cur == 0) {
                (None, None)
            } else if tag != VIEW_TAG || key == 0 {
                (self.clear_in_stripe(&mut stripe.textures, index), None)
            } else if let Some(hit) = self.cached_view(cache, i, generation, frame, None) {
                self.write_cached_in_stripe(&mut stripe.textures, index, key, hit)
            } else {
                let forgot_before = super::views_forgot();
                let view = view_at(i, generation);
                let (d, n, cached) = self.write_view_in_stripe(&mut stripe.textures, index, key, generation, view, cache, None);
                let insert = cached.map(|c| (i, generation, c));
                drop(stripe);
                keep_cached(insert.into_iter(), forgot_before);
                if let Some((wrap, chunk)) = n {
                    self.note_use_chunk(wrap, chunk);
                }
                return drop(d);
            };
            drop(stripe);
            if let Some((wrap, chunk)) = noted {
                self.note_use_chunk(wrap, chunk);
            }
            drop_item
        };
        drop(drop_item);
    }

    /// Records that chunk `chunk` of this heap references wrap `wrap_id`, then
    /// publishes `wrap_id` in `chunk_seen[chunk]` so subsequent slots in this
    /// chunk referencing the same wrap skip `USES` completely.
    fn note_use_chunk(&self, wrap_id: u64, chunk: u32) {
        let me = self as *const MetalHeap as usize;
        {
            let mut uses = use_shard(wrap_id).lock().unwrap_or_else(|e| e.into_inner());
            uses.get_or_insert_with(HashMap::new).entry(wrap_id).or_default().insert((me, chunk));
        }
        self.chunk_mark_wrap(chunk, wrap_id);
    }

    /// Records a batch of `(wrap_id, chunk)` uses grouped by shard so each
    /// shard lock is acquired at most once per batch.
    fn note_uses_batch(&self, items: &mut [(u64, u32)]) {
        let me = self as *const MetalHeap as usize;
        if items.len() == 1 {
            let (wrap_id, chunk) = items[0];
            self.note_use_chunk(wrap_id, chunk);
            return;
        }
        items.sort_unstable_by_key(|&(wrap_id, chunk)| ((wrap_id as usize) & (USE_SHARDS - 1), wrap_id, chunk));
        let mut i = 0;
        while i < items.len() {
            let shard = (items[i].0 as usize) & (USE_SHARDS - 1);
            let mut j = i + 1;
            while j < items.len() && ((items[j].0 as usize) & (USE_SHARDS - 1)) == shard {
                j += 1;
            }
            {
                let mut uses = USES[shard].lock().unwrap_or_else(|e| e.into_inner());
                let map = uses.get_or_insert_with(HashMap::new);
                let mut prev = (0u64, u32::MAX);
                for &(wrap_id, chunk) in &items[i..j] {
                    if (wrap_id, chunk) == prev {
                        continue;
                    }
                    prev = (wrap_id, chunk);
                    map.entry(wrap_id).or_default().insert((me, chunk));
                }
            }
            let mut prev = (0u64, u32::MAX);
            for &(wrap_id, chunk) in &items[i..j] {
                if (wrap_id, chunk) == prev {
                    continue;
                }
                prev = (wrap_id, chunk);
                self.chunk_mark_wrap(chunk, wrap_id);
            }
            i = j;
        }
    }
}

/// A view heap twin of our own with no title slots, for draws and
/// dispatches that bind none (title memory through its page table only).
pub(crate) fn own() -> Option<&'static MetalHeap> {
    static OWN: std::sync::OnceLock<Option<Arc<MetalHeap>>> = std::sync::OnceLock::new();
    OWN.get_or_init(|| MetalHeap::new(false, 0)).as_deref()
}

/// Live heap twins by pinned `Arc::as_ptr` address (`Weak` so upgrading is
/// memory-safe and a moved stack value can never be registered).
static LIVE: Mutex<Option<HashMap<usize, Weak<MetalHeap>>>> = Mutex::new(None);
/// Sharded by wrap instance id: the `(twin, chunk)` 1,024-slot chunks that
/// contain slots made from that wrap (`forget_uses` scans each chunk's
/// `slot_wraps` under `BUILDING.write()`).
const USE_SHARDS: usize = 64;
type UseMap = HashMap<u64, std::collections::HashSet<(usize, u32)>>;
static USES: [Mutex<Option<UseMap>>; USE_SHARDS] = [const { Mutex::new(None) }; USE_SHARDS];

#[inline]
fn use_shard(wrap_id: u64) -> &'static Mutex<Option<UseMap>> {
    &USES[(wrap_id as usize) & (USE_SHARDS - 1)]
}

/// Returns the subset of `wrap_ids` that still have at least one descriptor
/// chunk recorded in `USES`.
pub(crate) fn live_uses_in_batch(wrap_ids: &[u64]) -> std::collections::HashSet<u64> {
    let mut out = std::collections::HashSet::new();
    if wrap_ids.is_empty() {
        return out;
    }
    let mut by_shard: Vec<(usize, u64)> = wrap_ids
        .iter()
        .map(|&id| ((id as usize) & (USE_SHARDS - 1), id))
        .collect();
    by_shard.sort_unstable();
    by_shard.dedup();
    let mut i = 0usize;
    while i < by_shard.len() {
        let shard = by_shard[i].0;
        let mut j = i + 1;
        while j < by_shard.len() && by_shard[j].0 == shard {
            j += 1;
        }
        let guard = USES[shard].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = guard.as_ref() {
            for &(_, wrap_id) in &by_shard[i..j] {
                if u.get(&wrap_id).is_some_and(|set| !set.is_empty()) {
                    out.insert(wrap_id);
                }
            }
        }
        i = j;
    }
    out
}

/// Slots forgotten because the wrap they named went.
static FORGOTTEN: AtomicU64 = AtomicU64::new(0);

/// Slots made null because their wrap went, so far.
#[cfg(test)]
pub(crate) fn forgotten() -> u64 {
    FORGOTTEN.load(Ordering::Relaxed)
}

/// Wrap instances in `wrap_ids` are gone: marks every slot still made from any
/// of them as forgotten (`FORGOTTEN_KEY`) without overwriting live GPU
/// `entries`/`addresses`/`strides` on the CPU. Under `ForgetMode::DeferUntilComplete`,
/// marks each slot in `deferred_forget_bits` and returns `(any_forgotten, deferred)`
/// so interim re-mirrors route through GPU-ordered `K_COPY` and un-remirrored
/// slots are zeroed safely in [`finish_forgotten_slots`] once in-flight GPU work
/// completes.
fn forget_uses_batch(wrap_ids: &[u64], mode: ForgetMode) -> (bool, DeferredSlots) {
    if wrap_ids.is_empty() {
        return (false, Vec::new());
    }
    let mut by_shard: Vec<(usize, u64)> = wrap_ids.iter().map(|&id| ((id as usize) & (USE_SHARDS - 1), id)).collect();
    by_shard.sort_unstable();
    by_shard.dedup();
    let mut used_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut chunks_by_heap: HashMap<usize, Vec<u32>> = HashMap::new();
    let mut i = 0usize;
    while i < by_shard.len() {
        let shard = by_shard[i].0;
        let mut j = i + 1;
        while j < by_shard.len() && by_shard[j].0 == shard {
            j += 1;
        }
        let mut guard = USES[shard].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = guard.as_mut() {
            for &(_, wrap_id) in &by_shard[i..j] {
                if let Some(list) = u.remove(&wrap_id) {
                    used_ids.insert(wrap_id);
                    for (heap, chunk) in list {
                        chunks_by_heap.entry(heap).or_default().push(chunk);
                    }
                }
            }
        }
        i = j;
    }
    if used_ids.is_empty() {
        return (false, Vec::new());
    }
    let heaps: HashMap<usize, Arc<MetalHeap>> = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().flatten().filter_map(|(&addr, w)| Some((addr, w.upgrade()?))).collect()
    };
    let mut total_forgotten = 0u64;
    let mut deferred: DeferredSlots = Vec::new();
    for (heap, mut chunks) in chunks_by_heap {
        let Some(h) = heaps.get(&heap) else {
            continue;
        };
        chunks.sort_unstable();
        chunks.dedup();
        let mut added = Vec::new();
        for chunk in chunks {
            let first = (chunk as usize) << WRAP_CHUNK_SHIFT;
            let last = ((chunk as usize + 1) << WRAP_CHUNK_SHIFT).min(h.count as usize);
            for slot in first..last {
                let w = h.slot_wraps[slot].load(Ordering::Relaxed);
                if w != 0 && used_ids.contains(&w) {
                    h.slot_wraps[slot].store(0, Ordering::Relaxed);
                    h.show_shadow(slot, None);
                    h.set_typed_slot(slot as u32, None);
                    h.keys[slot].store(FORGOTTEN_KEY, Ordering::Release);
                    added.push(slot as u32);
                }
            }
        }
        if !added.is_empty() {
            total_forgotten += added.len() as u64;
            if mode == ForgetMode::DeferUntilComplete {
                let mut pos = 0usize;
                while pos < added.len() {
                    let sid = (added[pos] as usize >> 8) & (SLOT_LOCKS - 1);
                    let mut end = pos + 1;
                    while end < added.len() && ((added[end] as usize >> 8) & (SLOT_LOCKS - 1)) == sid {
                        end += 1;
                    }
                    let mut stripe = h.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
                    for &slot in &added[pos..end] {
                        let idx = slot as usize;
                        *stripe.deferred_forgets.entry(slot).or_insert(0) += 1;
                        h.deferred_forget_bits[idx >> 6].fetch_or(1u64 << (idx & 63), Ordering::Release);
                    }
                    pos = end;
                }
                deferred.push((Arc::downgrade(h), added.clone()));
            }
            h.forgotten.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&added);
            h.forgotten_epoch.store(u64::MAX, Ordering::Release);
        }
    }
    if total_forgotten > 0 {
        FORGOTTEN.fetch_add(total_forgotten, Ordering::Relaxed);
        (true, deferred)
    } else {
        (false, deferred)
    }
}

/// Finishes deferred-forget descriptor slots once their GPU submission token
/// has completed: releases `deferred_forget_bits`, preserves any slot that was
/// already re-mirrored, and zeroes any slot still carrying `FORGOTTEN_KEY`.
pub(crate) fn finish_forgotten_slots(batch: DeferredSlots) {
    if batch.is_empty() {
        return;
    }
    let default_stand = stand_in(0).unwrap_or(0);
    for (weak, mut slots) in batch {
        let Some(h) = weak.upgrade() else {
            continue;
        };
        if slots.is_empty() {
            continue;
        }
        slots.sort_unstable();
        let mut pos = 0usize;
        while pos < slots.len() {
            let sid = (slots[pos] as usize >> 8) & (SLOT_LOCKS - 1);
            let mut end = pos + 1;
            while end < slots.len() && ((slots[end] as usize >> 8) & (SLOT_LOCKS - 1)) == sid {
                end += 1;
            }
            let mut stripe = h.slot_locks[sid].lock().unwrap_or_else(|e| e.into_inner());
            for &slot in &slots[pos..end] {
                let idx = slot as usize;
                let bit = 1u64 << (idx & 63);
                if let Some(c) = stripe.deferred_forgets.get_mut(&slot) {
                    *c = c.saturating_sub(1);
                    if *c == 0 {
                        stripe.deferred_forgets.remove(&slot);
                        h.deferred_forget_bits[idx >> 6].fetch_and(!bit, Ordering::Release);
                    }
                }
                if idx < h.keys.len() && h.keys[idx].load(Ordering::Acquire) == FORGOTTEN_KEY {
                    let null_view = h.slot_nulls[idx].load(Ordering::Relaxed);
                    let view = if null_view != 0 { null_view } else { default_stand };
                    h.set_slot(slot, Entry { view, ..Entry::default() }, Some(([0; 4], 0)), false, None);
                }
            }
            pos = end;
        }
    }
}

/// Slots whose buffer lookup missed a wrap, keyed by 64 KiB page (`va >> 16`),
/// so only newly arriving wraps covering that exact page re-queue those slots.
static MISSED_WAITS: Mutex<Option<HashMap<u64, Vec<(usize, u32)>>>> = Mutex::new(None);
static MISSED_WAITS_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn note_missed_slot(page: u64, heap: usize, slot: u32) {
    let mut map = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let list = map.get_or_insert_with(HashMap::new).entry(page).or_default();
    if !list.contains(&(heap, slot)) {
        list.push((heap, slot));
        MISSED_WAITS_COUNT.fetch_add(1, Ordering::Release);
    }
}

/// Wakes any descriptor slots waiting on pages inside `[at .. at + len)`.
pub(crate) fn wraps_arrived(at: u64, len: u64) {
    if len == 0 || MISSED_WAITS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let first_page = at >> 16;
    let last_page = at.saturating_add(len - 1) >> 16;
    let woken: Vec<(usize, u32)> = {
        let mut guard = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(map) = guard.as_mut() else { return };
        let pages: Vec<u64> = if (last_page - first_page) < map.len() as u64 {
            (first_page..=last_page).filter(|p| map.contains_key(p)).collect()
        } else {
            map.keys().copied().filter(|&p| p >= first_page && p <= last_page).collect()
        };
        if pages.is_empty() {
            return;
        }
        let mut out = Vec::new();
        for p in pages {
            if let Some(list) = map.remove(&p) {
                MISSED_WAITS_COUNT.fetch_sub(list.len(), Ordering::Release);
                out.extend(list);
            }
        }
        out
    };
    if woken.is_empty() {
        return;
    }
    let heaps: HashMap<usize, Arc<MetalHeap>> = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().flatten().filter_map(|(&addr, w)| Some((addr, w.upgrade()?))).collect()
    };
    let mut by_heap: HashMap<usize, Vec<u32>> = HashMap::new();
    for (heap, slot) in woken {
        by_heap.entry(heap).or_default().push(slot);
    }
    for (heap, slots) in by_heap {
        let Some(h) = heaps.get(&heap) else { continue };
        for &slot in &slots {
            if (slot as usize) < h.keys.len() {
                h.keys[slot as usize].store(FORGOTTEN_KEY, Ordering::Release);
            }
        }
        h.forgotten.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&slots);
        h.forgotten_epoch.store(u64::MAX, Ordering::Release);
    }
}

fn forget_missed_heap(heap: usize) {
    if MISSED_WAITS_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut guard = MISSED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = guard.as_mut() else { return };
    let mut removed = 0usize;
    map.retain(|_, list| {
        let before = list.len();
        list.retain(|&(h, _)| h != heap);
        removed += before - list.len();
        !list.is_empty()
    });
    if removed > 0 {
        MISSED_WAITS_COUNT.fetch_sub(removed, Ordering::Release);
    }
}

/// `WINMAC_METAL_LATE_ENTRIES=1`: a slot that
/// newly views a copy waiting for its upload, or one bound again whose
/// memory may have changed since it was uploaded (uploaded again before the
/// next submission, `crate::metal::texture::queue_upload`), takes its entry
/// on the GPU, recorded after that upload ([`take_late`]); until then work
/// already submitted reads the slot's old entry. The `Submit` worker also
/// waits up to 1 ms for the batch that follows an upload, to commit them
/// together.
pub(crate) fn late_entries() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_LATE_ENTRIES");
        if on {
            tracing::info!("WINMAC_METAL_LATE_ENTRIES=1: entries of slots that wait for an upload are written by the GPU after it");
        }
        on
    })
}

type LateEntry = (
    usize,
    u32,
    Entry,
    Option<([u32; 4], u32)>,
    Option<Arc<crate::metal::texture::MetalTexture>>,
);

/// Entries for the GPU to write ([`MetalHeap::set_slot`]): heap, slot, entry,
/// optional `(addresses, stride)` aux update, and the texture the slot viewed.
static LATE: Mutex<Vec<LateEntry>> = Mutex::new(Vec::new());
/// Lock-free mirror of `!LATE.is_empty()`.
static HAS_LATE: AtomicBool = AtomicBool::new(false);
/// Per (heap, slot): entries the GPU has yet to write.
static LATE_SLOTS: Mutex<Option<HashMap<(usize, u32), u32>>> = Mutex::new(None);
/// Entries made late, since the last [`take_late_writes`].
static LATE_WRITES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn take_late_writes() -> u64 {
    LATE_WRITES.swap(0, Ordering::Relaxed)
}

/// Lock-free check whether entries wait to be recorded for the GPU ([`take_late`]).
#[inline]
pub(crate) fn has_late() -> bool {
    HAS_LATE.load(Ordering::Acquire)
}

/// `WINMAC_MIPS_ON_CARD`: batched remake of mip-handle slots across heaps.
/// Resolves live heaps once, groups slot updates by `(heap, stripe)` so
/// `BUILDING.read()` and each stripe lock are acquired once per batch/group,
/// deduplicates identical `(resource, desc)` views, and drops displaced
/// textures after releasing all locks. Returns `(remade, stale)`.
#[allow(clippy::type_complexity)]
pub(crate) fn remake_mip_batch(
    slots: &[((usize, u32), (u64, [u32; 14], [u32; 16]))],
) -> (u64, Vec<(usize, u32)>) {
    if slots.is_empty() {
        return (0, Vec::new());
    }
    let mut heaps: HashMap<usize, Option<Arc<MetalHeap>>> = HashMap::new();
    {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        for &((heap, _), _) in slots {
            heaps
                .entry(heap)
                .or_insert_with(|| live.as_ref().and_then(|l| l.get(&heap)?.upgrade()));
        }
    }
    let mut grouped: std::collections::BTreeMap<(usize, usize), Vec<(u32, u64, [u32; 14], [u32; 16])>> =
        std::collections::BTreeMap::new();
    let mut stale = Vec::new();
    for &((heap, index), (key, resource, desc)) in slots {
        if heaps.get(&heap).and_then(|h| h.as_ref()).is_some() {
            let stripe = (index as usize >> 8) & (SLOT_LOCKS - 1);
            grouped.entry((heap, stripe)).or_default().push((index, key, resource, desc));
        } else {
            stale.push((heap, index));
        }
    }
    let mut remade = 0u64;
    let mut displaced = Vec::with_capacity(slots.len());
    let mut cache = Vec::new();
    if !grouped.is_empty() {
        let _building = crate::metal::memory::BUILDING.read().unwrap_or_else(|e| e.into_inner());
        for ((heap_key, stripe_idx), items) in grouped {
            if let Some(Some(heap)) = heaps.get(&heap_key) {
                remade += heap.remake_stripe_batch(
                    stripe_idx,
                    &items,
                    &mut cache,
                    &mut displaced,
                    &mut stale,
                    heap_key,
                );
            }
        }
    }
    drop(displaced);
    drop(cache);
    (remade, stale)
}

/// Entries a submission writes: their slots take entries at once again
/// when it is dropped, once the GPU ran it.
pub(crate) struct Published(Vec<(Arc<MetalHeap>, u32, Option<Arc<crate::metal::texture::MetalTexture>>)>);

impl Drop for Published {
    fn drop(&mut self) {
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        for (h, index, _) in &self.0 {
            written(&mut slots, Arc::as_ptr(h) as usize, *index, Some(h));
        }
    }
}

/// One of slot `index`'s late entries was written (or its heap `h` went).
fn written(slots: &mut Option<HashMap<(usize, u32), u32>>, heap: usize, index: u32, h: Option<&MetalHeap>) {
    let Some(map) = slots.as_mut() else { return };
    let Some(n) = map.get_mut(&(heap, index)) else { return };
    *n -= 1;
    if *n == 0 {
        map.remove(&(heap, index));
        if let Some(h) = h {
            let i = index as usize;
            h.late_bits[i >> 6].fetch_and(!(1u64 << (i & 63)), Ordering::Release);
        }
    }
}

/// Heap `heap` went: its entries are not written, nor into a heap made at
/// its address.
fn forget_late(heap: usize) {
    let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<LateEntry> = {
        let mut q = LATE.lock().unwrap_or_else(|e| e.into_inner());
        let extracted: Vec<LateEntry> = q.extract_if(.., |e| e.0 == heap).collect();
        if q.is_empty() {
            HAS_LATE.store(false, Ordering::Release);
        }
        extracted
    };
    for &(h, index, ..) in &gone {
        written(&mut slots, h, index, None);
    }
}

/// Records into `stream`, after the uploads it holds, the GPU's writes of
/// the late entries (plus any deferred `addresses` / `strides` updates): each
/// slot's last. Returns the staging memory to keep until the GPU ran it.
pub(crate) fn take_late(stream: &mut crate::metal::Stream) -> Option<crate::metal::texture::Staging> {
    if !HAS_LATE.load(Ordering::Acquire) {
        return None;
    }
    let (late, heaps) = {
        let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let late = {
            let mut q = LATE.lock().unwrap_or_else(|e| e.into_inner());
            HAS_LATE.store(false, Ordering::Release);
            std::mem::take(&mut *q)
        };
        let heaps: HashMap<usize, Arc<MetalHeap>> =
            late.iter().filter_map(|&(h, ..)| Some((h, live.as_ref()?.get(&h)?.upgrade()?))).collect();
        (late, heaps)
    };
    if late.is_empty() {
        return None;
    }
    let mut last_entries = std::collections::BTreeMap::new();
    let mut last_addrs = std::collections::BTreeMap::new();
    let mut last_strides = std::collections::BTreeMap::new();
    let mut kept = Vec::with_capacity(late.len());
    {
        let mut slots = LATE_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        for (heap, index, entry, aux, old) in late {
            match heaps.get(&heap) {
                Some(h) => {
                    last_entries.insert((heap, index), entry);
                    if let Some((words, stride_val)) = aux {
                        if h.memory.is_some() {
                            last_addrs.insert((heap, index), words);
                        }
                        if h.strides.is_some() {
                            last_strides.insert((heap, index), stride_val);
                        }
                    }
                    kept.push((h.clone(), index, old));
                }
                None => written(&mut slots, heap, index, None),
            }
        }
    }
    let published = Published(kept);
    if last_entries.is_empty() {
        return None;
    }
    let entry_size = size_of::<Entry>();
    let addr_size = size_of::<[u32; 4]>();
    let stride_size = size_of::<u32>();
    let addr_off = (last_entries.len() * entry_size).next_multiple_of(16);
    let stride_off = (addr_off + last_addrs.len() * addr_size).next_multiple_of(4);
    let total_bytes = stride_off + last_strides.len() * stride_size;
    let Some((buffer, at, mut staging)) = crate::metal::texture::stage(total_bytes) else {
        for (&(heap, index), &entry) in &last_entries {
            // SAFETY: inside a live heap's entries.
            unsafe { write_entry(heaps[&heap].entries.add(index as usize), entry) };
        }
        for (&(heap, index), &words) in &last_addrs {
            if let Some((_, addresses, _)) = &heaps[&heap].memory {
                // SAFETY: inside a live heap's view addresses.
                unsafe { addresses.at.cast::<[u32; 4]>().add(index as usize).write(words) };
            }
        }
        for (&(heap, index), &stride_val) in &last_strides {
            if let Some(strides) = &heaps[&heap].strides {
                // SAFETY: inside a live heap's stride table.
                unsafe { strides.at.cast::<u32>().add(index as usize).write_volatile(stride_val) };
            }
        }
        return None;
    };
    let mut entry_runs: Vec<(usize, u32, usize, u32)> = Vec::new();
    for (k, (&(heap, index), &entry)) in last_entries.iter().enumerate() {
        // SAFETY: inside the staging memory, page-aligned.
        unsafe { at.cast::<Entry>().add(k).write(entry) };
        match entry_runs.last_mut() {
            Some((h, first, _, n)) if *h == heap && *first + *n == index => *n += 1,
            _ => entry_runs.push((heap, index, k, 1)),
        }
    }
    for (heap, first, k, n) in entry_runs {
        let to = u64::from(first) * entry_size as u64;
        stream.copy((buffer, (k * entry_size) as u64), (heaps[&heap].handle, to), u64::from(n) * entry_size as u64);
    }
    if !last_addrs.is_empty() {
        let mut addr_runs: Vec<(usize, u32, usize, u32)> = Vec::new();
        for (k, (&(heap, index), &words)) in last_addrs.iter().enumerate() {
            // SAFETY: `addr_off` is 16-byte aligned and inside `total_bytes`.
            unsafe { at.add(addr_off).cast::<[u32; 4]>().add(k).write(words) };
            match addr_runs.last_mut() {
                Some((h, first, _, n)) if *h == heap && *first + *n == index => *n += 1,
                _ => addr_runs.push((heap, index, k, 1)),
            }
        }
        for (heap, first, k, n) in addr_runs {
            if let Some((_, addresses, _)) = &heaps[&heap].memory {
                let to = u64::from(first) * addr_size as u64;
                stream.copy(
                    (buffer, (addr_off + k * addr_size) as u64),
                    (addresses.handle(), to),
                    u64::from(n) * addr_size as u64,
                );
            }
        }
    }
    if !last_strides.is_empty() {
        let mut stride_runs: Vec<(usize, u32, usize, u32)> = Vec::new();
        for (k, (&(heap, index), &stride_val)) in last_strides.iter().enumerate() {
            // SAFETY: `stride_off` is 4-byte aligned and inside `total_bytes`.
            unsafe { at.add(stride_off).cast::<u32>().add(k).write(stride_val) };
            match stride_runs.last_mut() {
                Some((h, first, _, n)) if *h == heap && *first + *n == index => *n += 1,
                _ => stride_runs.push((heap, index, k, 1)),
            }
        }
        for (heap, first, k, n) in stride_runs {
            if let Some(strides) = &heaps[&heap].strides {
                let to = u64::from(first) * stride_size as u64;
                stream.copy(
                    (buffer, (stride_off + k * stride_size) as u64),
                    (strides.handle(), to),
                    u64::from(n) * stride_size as u64,
                );
            }
        }
    }
    stream.barrier();
    staging.keep(published);
    Some(staging)
}

impl Drop for MetalHeap {
    fn drop(&mut self) {
        let self_addr = self as *const MetalHeap as usize;
        forget_missed_heap(self_addr);
        forget_late(self_addr);
        for slot in self.slot_shadows.iter() {
            let old = slot.swap(0, Ordering::AcqRel);
            if old != 0 {
                // SAFETY: a slot holds what `ShadowHold::into_raw` gave, and the swap took it out of the slot.
                drop(unsafe { ShadowHold::from_raw(old) });
            }
        }
        for stripe in self.slot_locks.iter() {
            let textures = std::mem::take(&mut stripe.lock().unwrap_or_else(|e| e.into_inner()).textures);
            for (index, t) in textures {
                crate::metal::texture::note_slot_level(&t, self.slot_levels[index as usize].load(Ordering::Relaxed), false);
                crate::metal::texture::remove_slot(&t);
            }
        }
        if let Some(live) = LIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            live.remove(&self_addr);
        }
        // The page table writes pairs into the entries: no longer.
        if let Some((table, _, _)) = &self.memory {
            pages::forget(table);
        }
        // Lists recorded or running may still read it: released and freed
        // frames on (`metal::memory::bury`).
        crate::metal::memory::bury(self.handle);
        crate::metal::memory::bury_memory(self.entries.cast());
        let _ = self.bytes;
    }
}

/// A buffer view's range from its description words: (offset, size) in
/// bytes, given the buffer's size. SRV and UAV descriptions differ in where
/// the buffer fields are.
pub(crate) fn buffer_range(desc: &[u32; 10], unordered: bool, len: u64) -> (u64, u64) {
    let (format, dimension) = (desc[0], desc[1]);
    const BUFFER: u32 = 1;
    const RAW: u32 = 1;
    if dimension != BUFFER {
        return (0, len);
    }
    // SRV: union at word 4; UAV: at word 2 (no component mapping).
    let at = if unordered { 2 } else { 4 };
    let first = u64::from(desc[at]) | u64::from(desc[at + 1]) << 32;
    let (elements, stride) = (u64::from(desc[at + 2]), u64::from(desc[at + 3]));
    // The flags are word 8 in both.
    let flags = desc[8];
    let size = if flags & RAW != 0 {
        4
    } else if stride != 0 {
        stride
    } else {
        crate::resource::element(format).map_or(4, |(bytes, _)| bytes)
    };
    let offset = (first * size).min(len);
    (offset, (elements * size).min(len - offset))
}

fn entry(view: &View, sampler: bool, meta: &mut SlotMeta) -> Entry {
    match view {
        View::Constant(address, size) => {
            pages::name_holding(*address, u64::from(*size));
            buffer(*address, u64::from(*size), meta)
        }
        View::Shader(resource, desc) | View::Unordered(resource, _, desc) => {
            let unordered = matches!(view, View::Unordered(..));
            // A ray-tracing structure's view (`WINMAC_STRUCTURE_VIEWS=1`):
            // shaders walk it by address.
            if crate::mac_switches::structure_views()
                && let Some(location) = super::host::structure_location(view)
            {
                pages::name_holding(location, 1);
            }
            if !unordered && desc.is_some_and(|d| d[1] == 11) {
                let location = super::host::structure_location(view).unwrap_or(0);
                meta.structure = Some(location);
                let gpu = crate::metal::rt::header_now(location);
                return Entry { gpu, view: 0, metadata: 0 };
            }
            if *resource == 0 {
                meta.cache_sampler = true;
                return null_view(desc.as_ref(), unordered);
            }
            match crate::resource::buffer_bytes(*resource as This) {
                Some((at, len)) => buffer_view(at as u64, len, desc.as_ref(), unordered, meta),
                None => match texture_entry(*resource as This, desc.as_ref(), unordered, meta) {
                    Some(e) => e,
                    None => {
                        meta.depth = None;
                        meta.texback = None;
                        meta.cache_owner = None;
                        null_view(desc.as_ref(), unordered)
                    }
                },
            }
        }
        // Views of memory the title placed itself, as the D3D12 path makes
        // them: a texture's as a view of the title texture made at that
        // memory, a buffer's as a view of the memory's range.
        View::Placed(unordered, resource, desc) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            if resource[0] == 1 {
                let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
                let words: Option<[u32; 10]> = desc[..10].try_into().ok();
                buffer_view(address, len, words.as_ref(), *unordered, meta)
            } else if address == 0 {
                meta.cache_sampler = true;
                null_view(desc[..10].try_into().ok(), *unordered)
            } else if crate::mips::is_handle(address) {
                // `WINMAC_MIPS_ON_CARD`: a view of a mip
                // handle is a view of the texture the handle shows now
                // (`crate::metal::mipcard`), the view's levels the title's
                // ([`MetalTexture::view`] takes the texture's first level
                // off); null while it shows none, and written again when
                // its texture changes ([`remake_mip`]).
                meta.mip = address;
                let words: Option<&[u32; 10]> = desc[..10].try_into().ok();
                let (shown, ident, stood) = crate::metal::mipcard::shown_and_ident(address, mip_keep_on());
                meta.mip_ident = ident;
                if stood {
                    MIP_STOOD_IN.fetch_add(1, Ordering::Relaxed);
                }
                let made = shown.and_then(|(t, first)| {
                    let held = t.drop.max(first);
                    let mut e = texture_entry_of(t, std::ptr::null(), words, *unordered, meta, first)?;
                    // Diagnostics (`WINMAC_MIPS_VIEW_FLOOR=<n>`, unset: 0): the view shows no level
                    // finer than `n`, by its LOD clamp, to tell what a finer level adds to the picture
                    // from a fault (the levels are on the card all the same).
                    let floor = crate::metal::mipcard::view_floor();
                    let starts = crate::metal::mipcard::first_mip(&desc[..10]).max(held);
                    if floor > starts && e.metadata == 0 {
                        e.metadata = u64::from(((floor - starts) as f32).to_bits());
                    }
                    Some(e)
                });
                meta.cache_owner = None;
                match made {
                    Some(e) => e,
                    None => {
                        MIP_NULLS.fetch_add(1, Ordering::Relaxed);
                        meta.mip_null = true;
                        crate::metal::mipcard::note_null(address);
                        meta.texture = None;
                        meta.depth = None;
                        null_view(words, *unordered)
                    }
                }
            } else {
                match super::host::placed_texture(view) {
                    Some(v) => entry(&v, sampler, meta),
                    None => {
                        note_placed_miss(resource, desc);
                        null_view(desc[..10].try_into().ok(), *unordered)
                    }
                }
            }
        }
        View::Sampler(words) if sampler => {
            meta.cache_sampler = true;
            sampler_entry(*words)
        }
        View::ConsoleSampler(words) if sampler => {
            meta.cache_sampler = true;
            let d = crate::sampler::console(words, true);
            let b = d.BorderColor;
            sampler_entry([
                d.Filter.0 as u32,
                d.AddressU.0 as u32,
                d.AddressV.0 as u32,
                d.AddressW.0 as u32,
                d.MipLODBias.to_bits(),
                d.MaxAnisotropy,
                d.ComparisonFunc.0 as u32,
                b[0].to_bits(),
                b[1].to_bits(),
                b[2].to_bits(),
                b[3].to_bits(),
                d.MinLOD.to_bits(),
                d.MaxLOD.to_bits(),
            ])
        }
        _ => unwritten(sampler),
    }
}

/// The entry of a slot the title has not written (or holds no view of
/// ours): for views, a 2D null texture over zeros (its type unknown; a
/// mismatch reads nothing, id 0 faults); for samplers, a linear, clamped
/// sampler.
fn unwritten(sampler: bool) -> Entry {
    static ENTRIES: std::sync::OnceLock<[Entry; 2]> = std::sync::OnceLock::new();
    let e = ENTRIES.get_or_init(|| {
        let view = Entry { gpu: 0, view: null_texture(2, 0, false).unwrap_or(0), metadata: 0 };
        // D3D12_SAMPLER_DESC: linear, clamp, no bias, anisotropy 1, never,
        // border 0, LOD 0 to max.
        let sampler = sampler_entry([0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0, f32::MAX.to_bits()]);
        [view, sampler]
    });
    e[usize::from(sampler)]
}

/// The entry of a view Metal has nothing for (D3D12's null views, made
/// with no resource, and views of textures not made): reads give 0 and
/// writes are dropped, as through D3D12's null view of that dimension, the
/// D3D12 path's `null_like`. A typed access must still find a texture of
/// the view's type and kind: through id 0 it faults or hangs the GPU.
fn null_view(desc: Option<&[u32; 10]>, unordered: bool) -> Entry {
    let (dxgi, dimension) = desc.map_or((0, 4), |d| (d[0], d[1]));
    // A buffer: no range, and a texture buffer for typed accesses.
    if dimension == 1 {
        return Entry { view: stand_in(dxgi).unwrap_or(0), ..Entry::default() };
    }
    // Metal texture types by D3D12 view dimension, as `texture_entry`, but
    // 1D as 2D: the title fills empty slots with null 1D views its shaders
    // read as 2D textures; D3D12's null views (and the console's) have no
    // type, Metal's textures do (shader validation: "Invalid texture type
    // MTLTextureType1D bound to shader, expected MTLTextureType2D").
    let kind = match dimension {
        2 => 2,
        3 => 3,
        5 => 3,
        6 => 4,
        7 => 8,
        8 => 7,
        9 => 5,
        10 => 6,
        _ => 2,
    };
    Entry { view: null_texture(kind, dxgi, unordered).unwrap_or(0), ..Entry::default() }
}

/// A 1×1 texture of Metal type `kind` over zeros of ours, of DXGI format
/// `dxgi`'s kind (float, unsigned or signed): what null views of that type
/// name. Made once per type and kind; shaders may write the ones not
/// multisampled.
fn null_texture(kind: u64, dxgi: u32, _unordered: bool) -> Option<u64> {
    use crate::metal::format::mtl;
    static FAST_NULLS: [[AtomicU64; 3]; 9] = [const { [const { AtomicU64::new(0) }; 3] }; 9];
    static MADE_NULLS: Mutex<Option<HashMap<(u64, u64), u64>>> = Mutex::new(None);
    let (fk, format) = match super::host::integer_format(crate::resource::pc_format(dxgi)) {
        Some(false) => (1usize, mtl::RGBA32_UINT),
        Some(true) => (2usize, mtl::RGBA32_SINT),
        None => (0usize, mtl::RGBA32_FLOAT),
    };
    if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
        let id = cell.load(Ordering::Acquire);
        if id != 0 {
            return Some(id);
        }
    }
    let mut made = MADE_NULLS.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    if let Some(&id) = made.get(&(kind, format)) {
        if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
            cell.store(id, Ordering::Release);
        }
        return Some(id);
    }
    let multisampled = kind == 4 || kind == 8;
    let t = crate::metal::metal()?.texture(crate::metal::TextureArgs {
        kind,
        format,
        width: 1,
        height: 1,
        depth: 1,
        layers: 1,
        levels: 1,
        samples: if multisampled { 4 } else { 1 },
        // Shader read and write (not multisampled), pixel-format views.
        usage: 1 | 0x10 | if multisampled { 0 } else { 2 },
        // Shared: fresh pages of zeros.
        storage: 0,
        ..Default::default()
    })?;
    made.insert((kind, format), t.resource_id);
    if let Some(cell) = FAST_NULLS.get(kind as usize).and_then(|row| row.get(fk)) {
        cell.store(t.resource_id, Ordering::Release);
    }
    Some(t.resource_id)
}

/// Views of memory the title placed itself with no title texture there
/// (`host::placed_texture`): counted, the first few logged.
static PLACED_MISSES: AtomicU64 = AtomicU64::new(0);

/// mac: slots made null because the mip handle they view showed no texture yet (they read zeros, black, until
/// the handle's first change completes and [`remake_mip`] writes them again).
static MIP_NULLS: AtomicU64 = AtomicU64::new(0);

/// mac: of [`MIP_NULLS`], slots that kept the other level set of the same texture they showed instead
/// (`WINMAC_METAL_MIP_KEEP`).
static MIP_KEPT: AtomicU64 = AtomicU64::new(0);

/// mac: views of a mip handle showing no texture yet that took the texture another handle of the same texture
/// shows (another level set of it) instead of a null (`WINMAC_METAL_MIP_KEEP`).
static MIP_STOOD_IN: AtomicU64 = AtomicU64::new(0);

/// mac: whether a slot keeps the texture it shows for a view of a mip handle (`WINMAC_METAL_MIP_KEEP`): the view's
/// handle shows none yet (`null`), its texture is known (`ident`, 0: not), the slot shows a texture, the texture of
/// the same `ident` (`slot_ident`), and has no late entry still to write (whose order a kept entry would break).
fn keeps_level_set(null: bool, ident: u64, had_tex: bool, slot_ident: u64, late: bool) -> bool {
    null && ident != 0 && had_tex && slot_ident == ident && !late
}

/// mac: `WINMAC_METAL_MAKE_KINDS=1` (off; diagnostics): the entries heap syncs make (not from a kept entry), by
/// kind, with the time their making took, in a line with the frame summary.
fn make_kinds_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("WINMAC_METAL_MAKE_KINDS"))
}

/// The kinds of [`note_make_kind`].
const MAKE_KINDS: [&str; 10] = [
    "none",
    "constant",
    "table buffer",
    "table texture",
    "sampler",
    "placed buffer",
    "placed null",
    "placed mip handle",
    "placed texture",
    "other",
];
static MAKE_N: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
static MAKE_NS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn note_make_kind(view: Option<&View>, meta: &SlotMeta, ns: u64) {
    let k = match view {
        None => 0,
        Some(View::Constant(..)) => 1,
        Some(View::Shader(..) | View::Unordered(..)) => {
            if meta.cache_owner.is_some() || meta.texture.is_some() {
                3
            } else {
                2
            }
        }
        Some(View::Sampler(_) | View::ConsoleSampler(_)) => 4,
        Some(View::Placed(_, resource, desc)) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            if resource[0] == 1 {
                5
            } else if address == 0 {
                6
            } else if meta.mip != 0 {
                7
            } else {
                8
            }
        }
    };
    MAKE_N[k].fetch_add(1, Ordering::Relaxed);
    MAKE_NS[k].fetch_add(ns, Ordering::Relaxed);
}

/// With [`make_kinds_on`] and `WINMAC_METAL_MAKE_RECUR=1` (a lock per making and a map of every record: for
/// measuring only): buffer entries made (constant, table and placed buffer views, of no missed wrap), by
/// when their record was last made: this frame, 1-3 frames before, 4-60, longer, never.
static RECUR: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);
static RECUR_N: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn note_make_recurrence(view: Option<&View>, meta: &SlotMeta, key: u64) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| crate::switch::on("WINMAC_METAL_MAKE_RECUR")) {
        return;
    }
    let buffer = match view {
        Some(View::Constant(..)) => true,
        Some(View::Shader(..) | View::Unordered(..)) => meta.cache_owner.is_none() && meta.texture.is_none(),
        Some(View::Placed(_, resource, _)) => resource[0] == 1,
        _ => false,
    };
    if !buffer || meta.missed_va != 0 {
        return;
    }
    let frame = crate::frame::current();
    let last = RECUR.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, frame);
    let b = match last.map(|l| frame.saturating_sub(l)) {
        Some(0) => 0,
        Some(1..=3) => 1,
        Some(4..=60) => 2,
        Some(_) => 3,
        None => 4,
    };
    RECUR_N[b].fetch_add(1, Ordering::Relaxed);
}

/// With [`make_kinds_on`]: thread time in the heap syncs' parts (ns): `sync_ranges` whole, `sync_changed`, kept
/// entry lookups, writing kept entries, making entries ([`MetalHeap::write_view_in_stripe`]).
static SYNC_PART_NS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// With [`make_kinds_on`]: `sync_changed` calls of one slot, of more, and the slots they had.
static SYNC_CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

struct SyncTimer(usize, Option<std::time::Instant>);

impl SyncTimer {
    #[inline]
    fn start(part: usize) -> Self {
        Self(part, make_kinds_on().then(std::time::Instant::now))
    }
}

impl Drop for SyncTimer {
    fn drop(&mut self) {
        if let Some(at) = self.1 {
            SYNC_PART_NS[self.0].fetch_add(at.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

/// The line of [`make_kinds_on`], per frame over `frames`.
pub(crate) fn make_kinds_log(frames: f64) {
    if !make_kinds_on() {
        return;
    }
    let mut parts = Vec::new();
    for (i, name) in MAKE_KINDS.iter().enumerate() {
        let n = MAKE_N[i].swap(0, Ordering::Relaxed);
        let ns = MAKE_NS[i].swap(0, Ordering::Relaxed);
        if n > 0 {
            parts.push(format!("{name} {:.0} in {:.2} ms ({:.0} ns each)", n as f64 / frames, ns as f64 / 1e6 / frames, ns as f64 / n as f64));
        }
    }
    tracing::info!("metal entries made by heap syncs, a frame (thread time): {}", parts.join(", "));
    let p: Vec<f64> = SYNC_PART_NS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    tracing::info!(
        "metal heap sync parts, ms a frame of thread time: sync_ranges {:.1}, of it sync_changed {:.1}: kept lookups {:.1}, kept writes {:.1}, makings {:.1}; batches: BUILDING and wrap cache {:.1}, stripe locks {:.1}, view records {:.1}, keeping entries {:.1}, uses {:.1}, ends and drops {:.1}",
        p[0],
        p[1],
        p[2],
        p[3],
        p[4],
        p[5],
        p[6],
        p[7],
        p[8],
        p[9],
        p[10]
    );
    let c: Vec<f64> = SYNC_CALLS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!("metal sync_changed a frame: {:.0} calls of one slot, {:.0} of more, {:.0} slots", c[0], c[1], c[2]);
    let r: Vec<u64> = RECUR_N.iter().map(|n| n.swap(0, Ordering::Relaxed)).collect();
    let records = RECUR.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len);
    tracing::info!(
        "metal buffer entries made, by when their record was last made: this frame {}, 1-3 frames before {}, 4-60 {}, longer {}, never {} ({records} records seen)",
        r[0],
        r[1],
        r[2],
        r[3],
        r[4]
    );
}

/// mac: `WINMAC_METAL_MIP_KEEP` (on; `0` off): see `write_view_in_stripe`.
fn mip_keep_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("WINMAC_METAL_MIP_KEEP").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "WINMAC_METAL_MIP_KEEP: a slot made at a mip handle with no texture yet shows another level set of the same texture, the one another handle shows or the one the slot showed");
        on
    })
}

/// mac: one line with the frame summary when slots were made null since the last (`MIP_NULLS`,
/// `PLACED_MISSES`): the views that read black until their texture is there, to match with black flashes.
pub(crate) fn null_views_log(frames: f64) {
    static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let now = [
        MIP_NULLS.load(Ordering::Relaxed),
        PLACED_MISSES.load(Ordering::Relaxed),
        MIP_KEPT.load(Ordering::Relaxed),
        MIP_STOOD_IN.load(Ordering::Relaxed),
    ];
    let d: Vec<u64> = now.iter().zip(&LAST).map(|(&n, l)| n - l.swap(n, Ordering::Relaxed)).collect();
    let w = crate::metal::mipcard::take_null_waits();
    if d.iter().any(|&n| n > 0) {
        tracing::info!(
            "metal null views: {:.1} slots a frame made at a mip handle showing no texture yet ({} of them kept the same texture's other levels instead), {} took another handle's levels of the same texture, {:.1} placed views with no texture ({} and {} since the last line); handles that then showed one, by frames null: 0 {}, 1 {}, 2-3 {}, 4-15 {}, 16+ {}",
            d[0] as f64 / frames.max(1.0),
            d[2],
            d[3],
            d[1] as f64 / frames.max(1.0),
            d[0],
            d[1],
            w[0],
            w[1],
            w[2],
            w[3],
            w[4]
        );
    }
}

fn note_placed_miss(resource: &[u32; 14], desc: &[u32; 16]) {
    if PLACED_MISSES.fetch_add(1, Ordering::Relaxed) < 6 {
        tracing::warn!(?resource, ?desc, "metal: a placed texture view with no title texture at its memory");
    }
}

/// Whether a shader view of console format `viewed` kept as Metal `format` reads alpha as one: the
/// B8G8R8X8 formats (88, its typeless 92 and sRGB 93), which have no alpha channel.
fn no_alpha(viewed: u32, format: u64) -> bool {
    use crate::metal::format::mtl;
    matches!(crate::resource::pc_format(viewed), 88 | 92 | 93) && matches!(format, mtl::BGRA8_UNORM | mtl::BGRA8_UNORM_SRGB)
}

/// D3D12 `Shader4ComponentMapping` plus format channel-order differences as
/// Metal's packed `ViewArgs.swizzle` (0 for identity; bit 32 marks a non-identity
/// swizzle so an all-zero channel map is not mistaken for identity). `opaque`: alpha reads as
/// one ([`no_alpha`]).
fn srv_swizzle(format: u64, mapping: u32, opaque: bool) -> u64 {
    use crate::metal::format::mtl;
    // MTLTextureSwizzle: Zero=0, One=1, Red=2, Green=3, Blue=4, Alpha=5.
    let mut base: [u8; 4] = match format {
        // D3D12 X32_TYPELESS_G8X24_UINT / X24_TYPELESS_G8_UINT places stencil in G;
        // Metal X32_Stencil8 places stencil in R.
        mtl::X32_STENCIL8 => [0, 2, 0, 1],
        // D3D12 B4G4R4A4_UNORM [B,G,R,A] vs Metal ABGR4Unorm [A,B,G,R].
        mtl::ABGR4_UNORM => [3, 4, 5, 2],
        _ => [2, 3, 4, 5],
    };
    // B8G8R8X8: its texels are kept as BGRA8, whose fourth byte Metal reads as alpha; D3D12 reads one.
    if opaque {
        base[3] = 1;
    }
    let m = if mapping == 0 { 0x1688 } else { mapping };
    let mut ch = [0u8; 4];
    for (c, out) in ch.iter_mut().enumerate() {
        *out = match (m >> (3 * c)) & 7 {
            s @ 0..=3 => base[s as usize],
            4 => 0,
            5 => 1,
            _ => base[c],
        };
    }
    if ch == [2, 3, 4, 5] {
        0
    } else {
        u64::from(ch[0])
            | (u64::from(ch[1]) << 8)
            | (u64::from(ch[2]) << 16)
            | (u64::from(ch[3]) << 24)
            | (1u64 << 32)
    }
}

/// A texture entry for a shader-resource (or unordered-access) view of title
/// texture `resource` with D3D12 view description `desc` (none: all of it
/// in its own format): its Metal view's id. The texture is listed for the
/// uploads before submissions (`crate::metal::texture::refresh_viewed`).
fn texture_entry(resource: This, desc: Option<&[u32; 10]>, unordered: bool, meta: &mut SlotMeta) -> Option<Entry> {
    // In the view's format where Metal views the texture's so, else the
    // memory's texture in that format.
    // The first level a 2D shader view names (`WINMAC_METAL_TEX_VIEW_LEVELS`:
    // the texture has that level and the coarser ones); other views name 0.
    let first = match desc {
        Some(d) if !unordered && d[1] == 4 => d[4],
        _ => 0,
    };
    let t = match desc.map(|d| d[0]) {
        Some(dxgi) if dxgi != 0 => crate::metal::texture::texture_as_viewed(resource, dxgi, Some(first))?,
        _ => crate::metal::texture::texture_viewed(resource, first)?,
    };
    meta.revisit = crate::metal::texture::take_deferred();
    texture_entry_of(t, resource, desc, unordered, meta, 0)
}

/// [`texture_entry`] of the texture `t` found for `resource` (null: a mip
/// handle's texture, which has no resource object).
fn texture_entry_of(
    t: Arc<crate::metal::texture::MetalTexture>,
    resource: This,
    desc: Option<&[u32; 10]>,
    unordered: bool,
    meta: &mut SlotMeta,
    first: u32,
) -> Option<Entry> {
    use crate::metal::format;
    meta.cache_owner = Some(t.clone());
    if !t.target {
        meta.texture = Some(t.clone());
    }
    if format::has_depth(t.format) || format::has_stencil(t.format) {
        meta.depth = Some((t.clone(), unordered));
    }
    let all = |n: u32, of: u32| if n == u32::MAX || n == 0 { of } else { n };
    if unordered {
        crate::metal::texture::note_unordered(&t);
        if !resource.is_null() && crate::texback::wanted(resource) {
            meta.texback = Some(resource as usize);
        }
        // Depth/stencil textures written via compute UAV route to their writable
        // colour twin (matching `crate::twin` on D3D12, e.g. 16-bit material depth
        // and shadow-map copies).
        if format::has_depth(t.format) || format::has_stencil(t.format) {
            let twin = t.depth_twin()?;
            let (dxgi, dimension, level, slice, slices, plane) = match desc {
                Some(d) => {
                    let w = &d[2..];
                    let plane = match d[1] {
                        4 => w[1] as usize,
                        5 => w[3] as usize,
                        _ => 0,
                    };
                    let (lvl, sl, sls) = match d[1] {
                        3 | 5 => (w[0], w[1], all(w[2], t.depth_or_layers.saturating_sub(w[1]))),
                        _ => (w[0], 0, 1),
                    };
                    (d[0], d[1], lvl, sl, sls, plane)
                }
                None => (0, 4, 0, 0, 1, 0),
            };
            let pt = twin.planes.get(plane)?;
            let kind = match dimension {
                2 => 2,
                3 => 3,
                // 16-bit depth-map compute copies write via RWTexture2DArray (`write_texture_2d_array`),
                // which silently drops writes on Apple GPUs when bound to `MTLTextureType2D`
                // even when the title passes `D3D12_UAV_DIMENSION_TEXTURE2D` for 1-slice targets.
                4 if plane == 0 && matches!(t.console_format, 53 | 55) => 3,
                4 => 2,
                5 => 3,
                _ => pt.kind,
            };
            let level = level.min(pt.mips.saturating_sub(1));
            let max_slices = pt.depth_or_layers.max(1);
            let slice = slice.min(max_slices.saturating_sub(1));
            let slices = if matches!(kind, 0 | 2) { 1 } else { slices.min(max_slices.saturating_sub(slice)).max(1) };
            let pc = if dxgi == 0 { 0 } else { crate::resource::pc_format(dxgi) };
            let is_int = super::host::integer_format(pc).is_some() || matches!(pc, 22 | 47);
            let view_format = if plane == 1 {
                format::mtl::R8_UINT
            } else if twin.is_u16 {
                if pc == 0 || is_int { format::mtl::R16_UINT } else { format::mtl::R16_UNORM }
            } else if pc == 0 || is_int {
                format::mtl::R32_UINT
            } else {
                format::mtl::R32_FLOAT
            };
            let view = pt.view((view_format, kind, level, 1, slice, slices, 0))?;
            return Some(Entry { gpu: 0, view: view.resource_id, metadata: 0 });
        }
    }
    // Single-sample RGB9E5_FLOAT textures are backed by R32_UINT so aliased
    // UAVs can write them without remaking; default/format-0 SRVs view as RGB9E5.
    let rgb9e5_default = |res: This| -> bool {
        !unordered
            && t.format == format::mtl::R32_UINT
            && !res.is_null()
            && crate::resource::texture_memory(res).is_some_and(|(_, rd)| crate::resource::pc_format(rd.format) == 67)
    };
    let Some(d) = desc else {
        crate::metal::texture::note_viewed_mip(&t, 0);
        crate::metal::texture::note_view_made(&t, None);
        let format = if rgb9e5_default(resource) { format::mtl::RGB9E5_FLOAT } else { t.format };
        let swizzle = if unordered { 0 } else { srv_swizzle(format, 0x1688, no_alpha(t.console_format, format)) };
        if format != t.format || swizzle != 0 {
            let slices = if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) };
            let view = t.view((format, t.kind, 0, t.mips, 0, slices, swizzle))?;
            return Some(Entry { gpu: 0, view: view.resource_id, metadata: 0 });
        }
        return Some(Entry { gpu: 0, view: t.resource_id, metadata: 0 });
    };
    let (dxgi, dimension) = (d[0], d[1]);
    // Metal texture types by D3D12 view dimension (SRV and UAV numbering
    // agree for these): 1D/1D array are backed by 2D/2D array of height 1
    // because Apple's Metal Shader Converter lowers DXIL Texture1D/1DArray
    // accesses to texture2d / texture2d_array; 2D, 2D array, 2D MS, 2D MS
    // array, 3D, cube, cube array.
    let raw_kind = match dimension {
        2 => 2,
        3 => 3,
        4 => 2,
        5 => 3,
        6 => 4,
        7 => 8,
        8 => 7,
        9 => 5,
        10 => 6,
        _ => t.kind,
    };
    let kind = if t.kind == 7 { 7 } else { raw_kind };
    // The view's mips and slices: SRVs (most detailed mip, mip count, then
    // first slice and count for arrays) from word 4; UAVs (one mip, then
    // first slice and count) from word 2.
    let (level, levels, slice, slices) = if unordered {
        let w = &d[2..];
        match dimension {
            3 | 5 => (w[0], 1, w[1], all(w[2], t.depth_or_layers.saturating_sub(w[1]))),
            _ => (w[0], 1, 0, 1),
        }
    } else {
        let w = &d[4..];
        let levels = |first: u32, n: u32| all(n, t.mips.saturating_sub(first)).min(t.mips.saturating_sub(first)).max(1);
        match dimension {
            3 | 5 => (w[0], levels(w[0], w[1]), w[2], all(w[3], t.depth_or_layers.saturating_sub(w[2]))),
            7 => (0, 1, w[0], all(w[1], t.depth_or_layers.saturating_sub(w[0]))),
            6 => (0, 1, 0, 1),
            10 => (w[0], levels(w[0], w[1]), w[2], all(w[3].saturating_mul(6), t.depth_or_layers.saturating_sub(w[2]))),
            9 => (w[0], levels(w[0], w[1]), 0, 6.min(t.depth_or_layers)),
            _ => (w[0], levels(w[0], w[1]), 0, 1),
        }
    };
    // Clamp level/levels and slice/slices to the texture's actual extents:
    // console/D3D12 descriptors frequently pass 15 / 4095 for "all remaining".
    let level = level.min(t.mips.saturating_sub(1));
    let levels = levels.min(t.mips.saturating_sub(level)).max(1);
    let (level, levels) = crate::metal::mipcard::visible_levels(level, levels, first);
    crate::metal::texture::note_viewed_mip(&t, level);
    crate::metal::texture::note_view_made(&t, Some(level));
    meta.level = level.min(3) as u8;
    let max_slices = if t.kind == 7 { 1 } else { t.depth_or_layers.max(1) };
    let slice = if t.kind == 7 { 0 } else { slice.min(max_slices.saturating_sub(1)) };
    let avail = max_slices.saturating_sub(slice).max(1);
    let mut slices = if t.kind == 7 || matches!(kind, 0 | 2 | 4) { 1 } else { slices.min(avail).max(1) };
    if kind == 5 {
        if avail < 6 {
            return None;
        }
        slices = 6;
    } else if kind == 6 {
        if avail < 6 {
            return None;
        }
        slices = (slices / 6).max(1) * 6;
    }
    let requested = if dxgi == 0 { format::mtl::INVALID } else { format::pixel(crate::resource::pc_format(dxgi)) };
    let format = if t.format == format::mtl::DEPTH32_FLOAT_STENCIL8 && requested == format::mtl::X32_STENCIL8 {
        format::mtl::X32_STENCIL8
    } else if dxgi == 0 {
        if rgb9e5_default(resource) { format::mtl::RGB9E5_FLOAT } else { t.format }
    } else if format::has_depth(t.format)
        || format::has_stencil(t.format)
        || requested == format::mtl::INVALID
        // No view keeps texels of another size: a B4G4R4A4 target made
        // RGBA8 (`format::target`) is read in its own format, which needs no swizzle.
        || !format::same_texel_size(t.format, requested)
    {
        t.format
    } else {
        requested
    };
    let viewed = if dxgi == 0 { t.console_format } else { dxgi };
    let swizzle = if unordered { 0 } else { srv_swizzle(format, d[2], no_alpha(viewed, format)) };
    let Some(view) = t.view((format, kind, level, levels, slice, slices, swizzle)) else {
        static VIEW_FAILS: AtomicU64 = AtomicU64::new(0);
        if VIEW_FAILS.fetch_add(1, Ordering::Relaxed) < 12 {
            tracing::warn!(
                t_fmt = t.format, t_kind = t.kind, t_mips = t.mips, t_layers = t.depth_or_layers,
                format, kind, level, levels, slice, slices, swizzle = format_args!("{swizzle:#x}"),
                unordered, ?d, "metal: texture_entry view failed"
            );
        }
        return None;
    };
    let min_lod_bits = if unordered {
        0u32
    } else {
        let w = &d[4..];
        let raw = match dimension {
            2 | 8 | 9 => w[2],
            4 => w[3],
            3 | 10 => w[4],
            5 => w[5],
            _ => 0,
        };
        let clamp = f32::from_bits(raw);
        crate::metal::texture::note_lod_clamp(&t, clamp);
        crate::metal::texture::note_view_words(&t, d);
        if clamp.is_finite() && clamp > 0.0 {
            (clamp - level as f32).max(0.0).to_bits()
        } else {
            0
        }
    };
    Some(Entry { gpu: 0, view: view.resource_id, metadata: u64::from(min_lod_bits) })
}

/// A buffer view's entry: `len` bytes of title memory at `at`, as view
/// description `desc` (none: all of it) of a shader-resource or unordered
/// view says. Typed views are counted: made as raw ones for now.
fn buffer_view(at: u64, len: u64, desc: Option<&[u32; 10]>, unordered: bool, meta: &mut SlotMeta) -> Entry {
    let (offset, size) = desc.map_or((0, len), |d| buffer_range(d, unordered, len));
    // Shaders may reach it at computed addresses too (`crate::metal::pages`).
    pages::name_holding(at + offset, size);
    // A typed view (a format, neither raw nor structured): a texture buffer
    // in its format, starting where the view does.
    let typed = desc.filter(|d| {
        let words = if unordered { 2 } else { 4 };
        d[1] == 1 && d[0] != 0 && d[8] & 1 == 0 && d[words + 3] == 0
    });
    let place = crate::metal::memory::translate(at + offset, size);
    let entry = match place {
        Some(p) => {
            meta.wrap_id = p.wrap_id;
            meta.wrap_handle = p.handle;
            meta.named = (at + offset, size);
            if typed.is_none() && (p.left as u64) < size {
                // Cut short: the slot is made again when the rest arrives.
                meta.missed_va = cut_waits_on(at + offset, size);
            }
            Entry { gpu: p.gpu, view: 0, metadata: size.min(p.left as u64).min(u64::from(u32::MAX)) }
        }
        None => {
            if at + offset != 0 {
                meta.missed_va = at + offset;
            }
            Entry::default()
        }
    };
    // What the slot takes when its wrap goes: a stand-in, typed or not.
    let stand = stand_in(desc.map_or(0, |d| d[0])).unwrap_or(0);
    meta.null_view = stand;
    if let Some(d) = typed {
        match typed_view(place, at + offset, size, d[0], unordered, meta) {
            Ok(id) => return Entry { view: id, ..entry },
            // A typed access must find a texture buffer: id 0 faults the GPU
            // where D3D12's null view takes it. A stand-in of the format's
            // kind reads 0 and takes the writes.
            Err(why) => {
                if why == 3 && at + offset != 0 {
                    meta.missed_va = at + offset;
                }
                return Entry { view: stand, ..entry };
            }
        }
    }
    // A raw or structured view: the console keeps a format in every buffer
    // descriptor, and shaders may issue typed accesses through views described
    // as raw or structured. A stand-in texture buffer prevents a GPU fault.
    Entry { view: stand, ..entry }
}

/// The default float stand-in texture buffer resource id (0 if unavailable).
pub(crate) fn stand_in_default() -> u64 {
    stand_in(0).unwrap_or(0)
}

/// A texture buffer typed accesses may go through where a view has none of
/// its own, for DXGI format `dxgi`'s kind (float, unsigned or signed
/// integer): 64K texels of four 32-bit channels over zeros of ours, made
/// once per kind.
fn stand_in(dxgi: u32) -> Option<u64> {
    use crate::metal::format::mtl;
    static STAND_INS: [std::sync::OnceLock<Option<(crate::metal::pages::Ours, u64)>>; 3] =
        [const { std::sync::OnceLock::new() }; 3];
    let (kind, format) = match super::host::integer_format(crate::resource::pc_format(dxgi)) {
        Some(false) => (1, mtl::RGBA32_UINT),
        Some(true) => (2, mtl::RGBA32_SINT),
        None => (0, mtl::RGBA32_FLOAT),
    };
    STAND_INS[kind]
        .get_or_init(|| {
            const TEXELS: u64 = 1 << 16;
            let zeros = crate::metal::pages::Ours::new((TEXELS * 16) as usize)?;
            let v = crate::metal::metal()?.buffer_view(zeros.handle(), 0, TEXELS, format, 16)?;
            Some((zeros, v.resource_id))
        })
        .as_ref()
        .map(|(_, id)| *id)
}

/// Frames an unreferenced [`TypedView`] must remain unused before
/// [`evict_unused_typed`] drops it.
const TYPED_IDLE_FRAMES: u64 = 60;

/// Refcounted buffer-backed `MTLTexture` view kept in [`TYPED`] and referenced
/// by any live descriptor heap slot showing its `resource_id`. Dropping the
/// last `Arc` buries the Metal handle through `memory::bury_view`.
pub(crate) struct TypedView {
    handle: Handle,
    resource_id: u64,
    last_used: AtomicU64,
}

impl Drop for TypedView {
    fn drop(&mut self) {
        if self.handle != 0 {
            crate::metal::memory::bury_view(self.handle);
        }
    }
}

/// Sharded by wrap instance id: typed buffer views keyed by `wrap_id` ->
/// `(buffer handle, offset in it, texels, Metal format) -> Arc<TypedView>`.
/// Keying by `wrap_id` makes [`wrap_gone`] O(1) instead of scanning the shard.
const TYPED_SHARDS: usize = 16;
type TypedKey = (Handle, u64, u64, u64);
type TypedMap = HashMap<u64, HashMap<TypedKey, Arc<TypedView>>>;
static TYPED: [RwLock<Option<TypedMap>>; TYPED_SHARDS] = [const { RwLock::new(None) }; TYPED_SHARDS];

#[inline]
fn typed_shard(wrap_id: u64) -> &'static RwLock<Option<TypedMap>> {
    &TYPED[(wrap_id as usize) & (TYPED_SHARDS - 1)]
}

/// Shadow typed SRV buffers for formats Metal lacks natively (`RGB32` `dxgi=6/7/8`,
/// widened 12->16 B/element to `RGBA32`) and for unaligned (`offset % 16 != 0`)
/// typed SRVs. Keyed by `wrap_id` so [`wrap_gone`] releases them in O(1).
struct ShadowTyped {
    view_handle: Handle,
    buf: ShadowBuf,
    resource_id: u64,
    /// Bytes of its buffer (a 64 KiB multiple) and of the data it holds.
    alloc_bytes: usize,
    data_bytes: usize,
    /// What it copies, for `WINMAC_METAL_SHADOW_REFRESH`: the title's bytes (address and length), where they go
    /// (the CPU address of its piece of the buffer) and the fourth word of a widened RGB32 element.
    source: (u64, usize, usize, Option<u32>),
    /// The heap slots that show it ([`ShadowHold`]); nothing counts in it unless [`shadow_uses_on`].
    uses: Arc<ShadowUse>,
}

/// mac: how the shadow typed views are copied again from title memory (`WINMAC_METAL_SHADOW_REFRESH`, see
/// [`refresh_shadow_typed`]).
#[derive(Clone, Copy, PartialEq)]
enum ShadowRefresh {
    Off,
    All,
    Spans,
    Shown,
}

fn shadow_refresh_mode() -> ShadowRefresh {
    static MODE: std::sync::OnceLock<ShadowRefresh> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("WINMAC_METAL_SHADOW_REFRESH").as_deref() {
        Ok("1") => {
            tracing::info!("WINMAC_METAL_SHADOW_REFRESH=1: shadow typed views are copied again from title memory before each submission");
            ShadowRefresh::All
        }
        Ok("spans") => {
            tracing::info!(
                "WINMAC_METAL_SHADOW_REFRESH=spans: shadow typed views are copied again from title memory before each submission, one read for each run of shadows within {SPAN_GAP} bytes"
            );
            ShadowRefresh::Spans
        }
        Ok("shown") => {
            tracing::info!(
                "WINMAC_METAL_SHADOW_REFRESH=shown: the shadow typed views a heap slot shows are copied again from title memory before each submission, one read for each run of them within {SPAN_GAP} bytes; one no slot has shown for {SHADOW_IDLE_FRAMES} frames is let go"
            );
            ShadowRefresh::Shown
        }
        _ => ShadowRefresh::Off,
    })
}

/// mac: whether heap slots count the shadows they show: with `WINMAC_METAL_SHADOW_REFRESH=shown`, which needs the
/// counts, and with `WINMAC_METAL_SHADOW_USES=1` (off unless set, to measure: the counts are kept and told with the
/// frame summary while the refresh is whatever it is set to; `scan` also reads every live heap's entries at each
/// summary to check the counts, and tells of every sixteenth shadow made).
fn shadow_uses_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let set = std::env::var("WINMAC_METAL_SHADOW_USES").is_ok_and(|v| v == "1" || v == "scan");
        if set {
            tracing::info!("WINMAC_METAL_SHADOW_USES: the shadow typed views heap slots show are counted and told with the frame summary");
        }
        set || shadow_refresh_mode() == ShadowRefresh::Shown
    })
}

fn shadow_scan_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WINMAC_METAL_SHADOW_USES").is_ok_and(|v| v == "scan"))
}

/// mac: with `WINMAC_METAL_SHADOW_REFRESH=shown`, a shadow no heap slot has shown for this many frames is let go
/// ([`sweep_idle_shadows`]): its view and its buffer (or its piece of a slab) are buried as a gone wrap's are. A view
/// of the same memory made later makes a new one, filled then. Long enough that a shadow shown again within a few
/// seconds is the one kept (it is filled again from title memory when it is: [`shadow_hold`]).
const SHADOW_IDLE_FRAMES: u64 = 256;
/// Idle shadows are looked for once in this many frames.
const SHADOW_SWEEP_FRAMES: u64 = 16;

/// mac: which heap slots show a shadow, counted so that the refresh can leave out those none shows. A shadow lives as
/// long as its wrap (or, idle, until it is let go), but a slot names it only until the slot is written again.
struct ShadowUse {
    /// Heap slots that show it now.
    slots: std::sync::atomic::AtomicU32,
    /// The frame its last slot stopped showing it.
    idle_since: AtomicU64,
    /// The frame it was made in.
    made: u64,
}

/// What the counting tells: shadows a slot shows, slots that show one, and since the last frame summary the shadows
/// made, shown again after no slot showed them (by how many frames none did: 1 at most, up to 8, 64, 512, more), let
/// go idle, and slots given a shadow.
static SHADOWS_SHOWN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SHADOW_SLOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SHADOWS_MADE: AtomicU64 = AtomicU64::new(0);
static SHADOWS_AGAIN: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static SHADOWS_LET_GO: AtomicU64 = AtomicU64::new(0);
static SHADOW_HOLDS: AtomicU64 = AtomicU64::new(0);
/// Moves whenever a shadow starts or stops being shown by any slot: the refresh's plan of shown shadows is made
/// again.
static SHADOW_USE_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Refreshes, and their shadows, reads, bytes and changed shadows, since the last frame summary.
static SHADOW_REFRESHES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// One heap slot's showing of a shadow: counted from its making ([`shadow_hold`], under `SHADOW_TYPED`'s lock, so
/// that an idle shadow is not let go between its lookup and the slot's write) until it is dropped, when the slot is
/// written again, cleared or forgotten, or its heap goes.
struct ShadowHold(Arc<ShadowUse>);

impl ShadowHold {
    /// For a heap's `slot_shadows`: the hold as a word, never 0.
    fn into_raw(self) -> usize {
        let me = std::mem::ManuallyDrop::new(self);
        Arc::as_ptr(&me.0) as usize
    }

    /// # Safety
    /// `raw` is from [`ShadowHold::into_raw`] and is turned back once.
    unsafe fn from_raw(raw: usize) -> ShadowHold {
        // SAFETY: by the caller, `raw` is the pointer of an `Arc` whose count `into_raw` kept.
        ShadowHold(unsafe { Arc::from_raw(raw as *const ShadowUse) })
    }
}

impl Drop for ShadowHold {
    fn drop(&mut self) {
        SHADOW_SLOTS.fetch_sub(1, Ordering::Relaxed);
        if self.0.slots.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle_since.store(crate::frame::current(), Ordering::Relaxed);
            SHADOWS_SHOWN.fetch_sub(1, Ordering::Relaxed);
            SHADOW_USE_GENERATION.fetch_add(1, Ordering::Release);
        }
    }
}

/// One more slot shows shadow `s`. Called with `SHADOW_TYPED` locked. A shadow no slot showed is filled from title
/// memory here, before the slot's entry names it: with `WINMAC_METAL_SHADOW_REFRESH=shown` it was left out of the
/// refreshes meanwhile, and is as fresh from here as one just made.
fn shadow_hold(s: &ShadowTyped) -> ShadowHold {
    SHADOW_HOLDS.fetch_add(1, Ordering::Relaxed);
    SHADOW_SLOTS.fetch_add(1, Ordering::Relaxed);
    if s.uses.slots.fetch_add(1, Ordering::AcqRel) == 0 {
        SHADOWS_SHOWN.fetch_add(1, Ordering::Relaxed);
        SHADOW_USE_GENERATION.fetch_add(1, Ordering::Release);
        let idle = crate::frame::current().saturating_sub(s.uses.idle_since.load(Ordering::Relaxed));
        let bucket = match idle {
            0..=1 => 0,
            2..=8 => 1,
            9..=64 => 2,
            65..=512 => 3,
            _ => 4,
        };
        SHADOWS_AGAIN[bucket].fetch_add(1, Ordering::Relaxed);
        let (address, len, cpu, widen) = s.source;
        let _ = fill_shadow_typed(address, len, cpu, widen, &mut Vec::new());
    }
    ShadowHold(s.uses.clone())
}

/// mac (`WINMAC_METAL_SHADOW_REFRESH=shown`): lets go the shadows no heap slot has shown for
/// [`SHADOW_IDLE_FRAMES`], once in [`SHADOW_SWEEP_FRAMES`] frames. A shadow otherwise leaves only with its wrap, and
/// the title makes about one a frame at an address it does not view again, in wraps that live as long as the
/// session.
fn sweep_idle_shadows(frame: u64) {
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    let last = SWEPT.load(Ordering::Relaxed);
    if frame < last + SHADOW_SWEEP_FRAMES || SWEPT.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    if SHADOW_TYPED_COUNT.load(Ordering::Relaxed) <= SHADOWS_SHOWN.load(Ordering::Relaxed) {
        return;
    }
    let_go_idle_shadows(frame);
}

/// Lets go every shadow that no slot shows and none has shown since frame `frame - SHADOW_IDLE_FRAMES`: how many.
fn let_go_idle_shadows(frame: u64) -> usize {
    let mut gone = Vec::new();
    {
        // Under the write lock no slot can take a hold of a shadow ([`shadow_typed_view`] holds the lock for that),
        // so one found idle here is named by no slot when it goes.
        let mut guard = SHADOW_TYPED.write().unwrap_or_else(|e| e.into_inner());
        let Some(map) = guard.as_mut() else { return 0 };
        map.retain(|_, shadows| {
            shadows.retain(|_, s| {
                let idle = s.uses.slots.load(Ordering::Acquire) == 0 && s.uses.idle_since.load(Ordering::Relaxed) + SHADOW_IDLE_FRAMES <= frame;
                if idle {
                    gone.push((s.view_handle, s.buf, s.alloc_bytes, s.data_bytes));
                }
                !idle
            });
            !shadows.is_empty()
        });
        if !gone.is_empty() {
            // As in [`wrap_gone`]: a refresh's plan never holds a shadow that has gone.
            SHADOW_GENERATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    let n = gone.len();
    SHADOW_TYPED_COUNT.fetch_sub(n, Ordering::Relaxed);
    SHADOWS_LET_GO.fetch_add(n as u64, Ordering::Relaxed);
    for (view, buf, alloc_bytes, data_bytes) in gone {
        SHADOW_TYPED_BYTES[0].fetch_sub(alloc_bytes, Ordering::Relaxed);
        SHADOW_TYPED_BYTES[1].fetch_sub(data_bytes, Ordering::Relaxed);
        // Released frames on, after any list that may still name them (`metal::memory::bury`).
        crate::metal::memory::bury_view(view);
        if let Some(h) = shadow_buf_gone(buf) {
            crate::metal::memory::bury(h);
        }
    }
    n
}

/// mac: with the frame summary (`frames` since the last one), where shadows are refreshed or their uses counted: the
/// shadows, how many of them a slot shows, what the refresh read; with `WINMAC_METAL_SHADOW_USES=scan` also what a
/// pass over every live heap's entries finds, to check the counts against.
pub(crate) fn shadow_log(frames: f64) {
    let live = SHADOW_TYPED_COUNT.load(Ordering::Relaxed);
    if live == 0 || shadow_refresh_mode() == ShadowRefresh::Off && !shadow_uses_on() {
        return;
    }
    let r: [f64; 5] = std::array::from_fn(|i| SHADOW_REFRESHES[i].swap(0, Ordering::Relaxed) as f64);
    let each = |i: usize| if r[0] > 0.0 { r[i] / r[0] } else { 0.0 };
    if !shadow_uses_on() {
        tracing::info!(
            "metal shadows: {live} live; {:.1} refreshes a frame, each of {:.0} shadows in {:.0} reads of {:.2} MiB, {:.0} changed",
            r[0] / frames,
            each(1),
            each(2),
            each(3) / 1048576.0,
            each(4),
        );
        return;
    }
    let again: [u64; 5] = std::array::from_fn(|i| SHADOWS_AGAIN[i].swap(0, Ordering::Relaxed));
    tracing::info!(
        "metal shadows: {live} live, {} shown by {} heap slots; a frame: {:.2} made, {:.2} shown again after none showed them          (idle a frame at most {}, up to 8 {}, up to 64 {}, up to 512 {}, longer {}), {:.2} let go, {:.0} slots given one; {:.1}          refreshes a frame, each of {:.0} shadows in {:.0} reads of {:.2} MiB, {:.0} changed",
        SHADOWS_SHOWN.load(Ordering::Relaxed),
        SHADOW_SLOTS.load(Ordering::Relaxed),
        SHADOWS_MADE.swap(0, Ordering::Relaxed) as f64 / frames,
        again.iter().sum::<u64>() as f64 / frames,
        again[0],
        again[1],
        again[2],
        again[3],
        again[4],
        SHADOWS_LET_GO.swap(0, Ordering::Relaxed) as f64 / frames,
        SHADOW_HOLDS.swap(0, Ordering::Relaxed) as f64 / frames,
        r[0] / frames,
        each(1),
        each(2),
        each(3) / 1048576.0,
        each(4),
    );
    if !shadow_scan_on() {
        return;
    }
    // The shadows by view id, with their counted slots and their age; then every live view heap's entries.
    let frame = crate::frame::current();
    let mut by_id: HashMap<u64, (u32, u64, u32)> = HashMap::new();
    {
        let guard = SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner());
        for s in guard.iter().flat_map(|m| m.values()).flat_map(|w| w.values()) {
            by_id.insert(s.resource_id, (s.uses.slots.load(Ordering::Relaxed), frame.saturating_sub(s.uses.made), 0));
        }
    }
    let heaps: Vec<Arc<MetalHeap>> = LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter().flatten().filter_map(|(_, w)| w.upgrade()).collect();
    let (mut view_heaps, mut slots, mut naming) = (0usize, 0u64, 0u64);
    for h in heaps.iter().filter(|h| !h.sampler) {
        view_heaps += 1;
        slots += u64::from(h.count);
        for i in 0..h.count as usize {
            // SAFETY: inside the heap's entries; a racing write gives a torn entry at worst, for a count.
            let view = unsafe { h.entries.add(i).read_volatile() }.view;
            if let Some(found) = by_id.get_mut(&view) {
                found.2 += 1;
                naming += 1;
            }
        }
    }
    drop(heaps);
    // By age in frames (to 16, 256, 4096, older): the shadows an entry names, and the others.
    let bucket = |age: u64| match age {
        0..=16 => 0,
        17..=256 => 1,
        257..=4096 => 2,
        _ => 3,
    };
    let (mut named, mut idle) = ([0u32; 4], [0u32; 4]);
    let (mut differ, mut counted) = (0u32, 0u64);
    for &(count, age, found) in by_id.values() {
        if found > 0 { named[bucket(age)] += 1 } else { idle[bucket(age)] += 1 }
        differ += u32::from(count != found);
        counted += u64::from(count);
    }
    tracing::info!(
        "metal shadows, scan: {view_heaps} view heaps of {slots} slots; {naming} entries name {} of {} shadows (counted: {counted} slots;          {differ} shadows counted otherwise than found); by age in frames to 16 / 256 / 4096 / older: named {named:?}, named by none {idle:?}",
        named.iter().sum::<u32>(),
        by_id.len(),
    );
}

type ShadowKey = (u64, u64, u32);
type ShadowMap = HashMap<u64, HashMap<ShadowKey, ShadowTyped>>;
static SHADOW_TYPED: RwLock<Option<ShadowMap>> = RwLock::new(None);
static SHADOW_TYPED_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// mac: bytes of the live shadows' buffers and of their data, for the frame
/// summary (they leave only with their wrap, so long-lived wraps keep them).
static SHADOW_TYPED_BYTES: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// Where a shadow's bytes live: a buffer of its own, or a piece of a slab.
#[derive(Clone, Copy)]
enum ShadowBuf {
    Own(Handle),
    Slab(u64),
}

/// mac: small shadows packed into shared slabs (`WINMAC_METAL_SHADOW_SLABS=1`,
/// off by default). A shadow buffer of its own is a 64 KiB multiple (so the
/// bridge suballocates it from `buf_heaps`), while the shadows the city makes
/// hold about 1.3 KB each: on a 24 GB M5 Pro 6,639 of them held 8 MiB of data
/// in 415 MiB, growing about 50 MiB a minute until the GPU working set was
/// full (out-of-memory command buffers after ~40 minutes). Packed at
/// [`SLAB_ALIGN`] steps they take about what they hold. A slab goes once it is
/// no longer the one being filled and its last shadow has gone (with the
/// shadows' views, through the same burial: after in-flight GPU work).
const SLAB_BYTES: usize = 4 << 20;
/// Larger shadows keep a buffer of their own.
const SLAB_MAX: usize = 256 << 10;
/// Offset step inside a slab (a texture buffer's offset needs at most this).
const SLAB_ALIGN: usize = 256;

struct Slab {
    handle: Handle,
    cpu: usize,
    used: usize,
    live: usize,
}

#[derive(Default)]
struct Slabs {
    current: Option<u64>,
    next: u64,
    all: HashMap<u64, Slab>,
}

static SLABS: Mutex<Option<Slabs>> = Mutex::new(None);

fn slabs_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("WINMAC_METAL_SHADOW_SLABS").is_ok_and(|v| v == "1");
        if on {
            tracing::info!("WINMAC_METAL_SHADOW_SLABS=1: shadow typed views of up to 256 KiB packed into 4 MiB slabs");
        }
        on
    })
}

/// A piece of `bytes` (at most [`SLAB_MAX`]) of a slab: (slab id, buffer,
/// offset, CPU address). A slab given up here and already empty is buried.
fn slab_take(m: &crate::metal::Metal, bytes: usize) -> Option<(u64, Handle, usize, usize)> {
    let mut gone = None;
    let taken = {
        let mut guard = SLABS.lock().unwrap_or_else(|e| e.into_inner());
        let s = guard.get_or_insert_with(Slabs::default);
        let fits = s.current.and_then(|id| s.all.get(&id).map(|sl| (id, sl.used.next_multiple_of(SLAB_ALIGN)))).filter(|&(_, at)| at + bytes <= SLAB_BYTES);
        let (id, at) = match fits {
            Some(f) => f,
            None => {
                let b = m.new_buffer(SLAB_BYTES)?;
                if let Some(old) = s.current.take()
                    && s.all.get(&old).is_some_and(|sl| sl.live == 0)
                {
                    gone = s.all.remove(&old).map(|sl| sl.handle);
                }
                let id = s.next;
                s.next += 1;
                s.all.insert(id, Slab { handle: b.handle, cpu: b.cpu, used: 0, live: 0 });
                s.current = Some(id);
                (id, 0)
            }
        };
        let sl = s.all.get_mut(&id)?;
        sl.used = at + bytes;
        sl.live += 1;
        Some((id, sl.handle, at, sl.cpu + at))
    };
    if let Some(h) = gone {
        crate::metal::memory::bury(h);
    }
    taken
}

/// A shadow in slab `id` has gone: the slab's buffer, to bury, if that was
/// its last and it is no longer being filled.
fn slab_give(id: u64) -> Option<Handle> {
    let mut guard = SLABS.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.as_mut()?;
    let sl = s.all.get_mut(&id)?;
    sl.live = sl.live.saturating_sub(1);
    if sl.live == 0 && s.current != Some(id) {
        return s.all.remove(&id).map(|sl| sl.handle);
    }
    None
}

/// The buffer handles to bury once a shadow with this backing has gone.
fn shadow_buf_gone(buf: ShadowBuf) -> Option<Handle> {
    match buf {
        ShadowBuf::Own(h) => Some(h),
        ShadowBuf::Slab(id) => slab_give(id),
    }
}

/// (count, buffer bytes, data bytes) of the live shadow typed views.
pub(crate) fn shadow_typed_live() -> (usize, usize, usize) {
    (
        SHADOW_TYPED_COUNT.load(Ordering::Relaxed),
        SHADOW_TYPED_BYTES[0].load(Ordering::Relaxed),
        SHADOW_TYPED_BYTES[1].load(Ordering::Relaxed),
    )
}

/// Copies (or widens 12->16 B/element when `widen_w` is `Some`) `src_bytes`
/// from title memory `address` into shared Metal buffer memory `dst_cpu`.
fn fill_shadow_typed(address: u64, src_bytes: usize, dst_cpu: usize, widen_w: Option<u32>, tmp: &mut Vec<u8>) -> bool {
    tmp.resize(src_bytes, 0);
    if !crate::host::read_into(address as *const u8, &mut tmp[..src_bytes]) {
        return false;
    }
    if let Some(w) = widen_w {
        let count = src_bytes / 12;
        // SAFETY: `dst_cpu` is a live Metal shared buffer of at least `count * 16` bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(dst_cpu as *mut u32, count * 4) };
        for i in 0..count {
            let s = i * 12;
            dst[i * 4] = u32::from_le_bytes(tmp[s..s + 4].try_into().unwrap());
            dst[i * 4 + 1] = u32::from_le_bytes(tmp[s + 4..s + 8].try_into().unwrap());
            dst[i * 4 + 2] = u32::from_le_bytes(tmp[s + 8..s + 12].try_into().unwrap());
            dst[i * 4 + 3] = w;
        }
    } else {
        // SAFETY: `dst_cpu` is a live Metal shared buffer of at least `src_bytes` bytes.
        let dst = unsafe { std::slice::from_raw_parts_mut(dst_cpu as *mut u8, src_bytes) };
        dst.copy_from_slice(&tmp[..src_bytes]);
    }
    true
}

fn shadow_typed_view(
    wrap_id: u64,
    address: u64,
    src_bytes: u64,
    dxgi: u32,
    mtl_format: u64,
    texels: u64,
    dst_elem_bytes: u64,
    widen_w: Option<u32>,
    mut hold: Option<&mut Option<ShadowHold>>,
) -> Result<u64, usize> {
    const MAX_SHADOW_BYTES: u64 = 16 << 20;
    let dst_bytes = texels.checked_mul(dst_elem_bytes).ok_or(0usize)?;
    if src_bytes == 0 || dst_bytes == 0 || dst_bytes > MAX_SHADOW_BYTES {
        return Err(0);
    }
    let key = (address, src_bytes, dxgi);
    if let Some(id) = SHADOW_TYPED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&wrap_id))
        .and_then(|w| w.get(&key))
        .map(|s| {
            // Taken under the read lock: an idle shadow is let go under the write lock only.
            if let Some(hold) = hold.as_deref_mut() {
                *hold = Some(shadow_hold(s));
            }
            s.resource_id
        })
    {
        return Ok(id);
    }
    let m = crate::metal::metal().ok_or(4usize)?;
    let packed = (slabs_on() && (dst_bytes as usize) <= SLAB_MAX)
        .then(|| slab_take(m, (dst_bytes as usize).next_multiple_of(SLAB_ALIGN)))
        .flatten();
    let (backing, handle, offset, cpu, alloc_len) = match packed {
        Some((id, handle, offset, cpu)) => (ShadowBuf::Slab(id), handle, offset, cpu, (dst_bytes as usize).next_multiple_of(SLAB_ALIGN)),
        None => {
            // 64 KiB multiple so `make_buffer` suballocates from `buf_heaps` with no residency churn.
            let alloc_len = (dst_bytes as usize).next_multiple_of(65536);
            let buf = m.new_buffer(alloc_len).ok_or(4usize)?;
            (ShadowBuf::Own(buf.handle), buf.handle, 0, buf.cpu, alloc_len)
        }
    };
    let mut tmp = Vec::new();
    let _ = fill_shadow_typed(address, src_bytes as usize, cpu, widen_w, &mut tmp);
    let Some(v) = m.buffer_view(handle, offset as u64, texels, mtl_format, dst_elem_bytes) else {
        if let Some(h) = shadow_buf_gone(backing) {
            crate::metal::memory::bury(h);
        }
        return Err(4);
    };
    let mut guard = SHADOW_TYPED.write().unwrap_or_else(|e| e.into_inner());
    let entry = guard.get_or_insert_with(HashMap::new).entry(wrap_id).or_default();
    if let Some(existing) = entry.get(&key) {
        crate::metal::memory::bury_view(v.handle);
        if let Some(h) = shadow_buf_gone(backing) {
            crate::metal::memory::bury(h);
        }
        if let Some(hold) = hold {
            *hold = Some(shadow_hold(existing));
        }
        return Ok(existing.resource_id);
    }
    let id = v.resource_id;
    // Counted as shown by the slot it is made for from the start (it was filled just now). One made with its uses
    // not counted keeps a count of one for good: it is refreshed in every mode and is never let go idle.
    let frame = crate::frame::current();
    let uses = Arc::new(ShadowUse { slots: std::sync::atomic::AtomicU32::new(1), idle_since: AtomicU64::new(frame), made: frame });
    if let Some(hold) = hold {
        SHADOW_HOLDS.fetch_add(1, Ordering::Relaxed);
        SHADOW_SLOTS.fetch_add(1, Ordering::Relaxed);
        SHADOWS_SHOWN.fetch_add(1, Ordering::Relaxed);
        SHADOW_USE_GENERATION.fetch_add(1, Ordering::Release);
        *hold = Some(ShadowHold(uses.clone()));
        if shadow_scan_on() && SHADOWS_MADE.load(Ordering::Relaxed) % 16 == 0 {
            tracing::info!(
                frame,
                wrap_id,
                address = format_args!("{address:#x}"),
                src_bytes,
                dxgi,
                widened = widen_w.is_some(),
                "metal shadow made"
            );
        }
    }
    SHADOWS_MADE.fetch_add(1, Ordering::Relaxed);
    entry.insert(
        key,
        ShadowTyped {
            view_handle: v.handle,
            buf: backing,
            resource_id: id,
            alloc_bytes: alloc_len,
            data_bytes: dst_bytes as usize,
            source: (address, src_bytes as usize, cpu, widen_w),
            uses,
        },
    );
    SHADOW_GENERATION.fetch_add(1, Ordering::Relaxed);
    SHADOW_TYPED_COUNT.fetch_add(1, Ordering::Relaxed);
    SHADOW_TYPED_BYTES[0].fetch_add(alloc_len, Ordering::Relaxed);
    SHADOW_TYPED_BYTES[1].fetch_add(dst_bytes as usize, Ordering::Relaxed);
    Ok(id)
}

/// mac: `WINMAC_METAL_SHADOW_REFRESH=1` (off until measured): every live shadow typed view is copied again from
/// title memory before each submission. A shadow is otherwise filled once, when its view is first made, and each later
/// view of the same address, size and format is given that copy: a typed view the title rewrites every frame (a ring
/// of per-frame slots, read through an RGB32 or an unaligned view) kept the bytes of the frame it was first made in.
/// Under 1 MiB of shadows at the night save.
///
/// mac: `1` reads each shadow with a `ReadProcessMemory` call of its own (a system call through Wine and Rosetta);
/// the shadows leave only with their wrap, and the title submits 7 to 18 times a frame. In scenes with many shadows
/// (10-15k) the refresh took 65 of an 85 ms frame on the title's render thread. `WINMAC_METAL_SHADOW_REFRESH=spans`
/// copies the same, every
/// shadow before every submission, with one call for each run of shadows lying within [`SPAN_GAP`] bytes of one
/// another ([`plan_spans`]; a run whose read fails is read shadow by shadow), and writes a shadow's buffer only where
/// its bytes changed. Measured in the same scenes: 10.9k shadows in 1.9k
/// runs, the frame GPU-bound again (47 ms, against 85 with `1`). (A refresh of only the shadows that changed lately was
/// tried and dropped: nearly every shadow changes within seconds, and the few left out showed stale bytes, textures
/// flashing.)
///
/// mac: `WINMAC_METAL_SHADOW_REFRESH=shown` copies as `spans` does, the shadows a heap slot shows and no others. The
/// title views about one new address a frame through a shadow and does not view it again, in wraps that live as long
/// as the session, so the shadows only grew (13,000 to 16,000 in a long session, 13 to 16 ms a frame of
/// reads on the submitting thread, 11 Dec 2026) while the slots, written again every frame, show a few hundred of
/// them. Every heap slot counts the shadow its entry names ([`ShadowHold`], [`MetalHeap::show_shadow`]); a shadow
/// whose count is not 0 is refreshed before each submission exactly as before; one no slot shows is left out, is
/// filled again the moment a slot is given it ([`shadow_hold`]), and is let go after [`SHADOW_IDLE_FRAMES`] frames
/// of that ([`sweep_idle_shadows`]). A shader can reach a shadow only through a slot's entry, so none that a
/// submission can read is left out.
pub(crate) fn refresh_shadow_typed() {
    let mode = shadow_refresh_mode();
    if mode == ShadowRefresh::Shown {
        sweep_idle_shadows(crate::frame::current());
    }
    refresh_shadows(mode);
}

/// [`refresh_shadow_typed`] in mode `mode`.
fn refresh_shadows(mode: ShadowRefresh) {
    use ShadowRefresh as Mode;
    if mode == Mode::Off || SHADOW_TYPED_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let guard = SHADOW_TYPED.read().unwrap_or_else(|e| e.into_inner());
    let Some(map) = guard.as_ref() else { return };
    if mode == Mode::All {
        let mut tmp = Vec::new();
        for shadows in map.values() {
            for s in shadows.values() {
                let (address, len, cpu, widen) = s.source;
                let _ = fill_shadow_typed(address, len, cpu, widen, &mut tmp);
            }
        }
        return;
    }
    // One refresh at a time uses the plan (refreshes from two queues wrote the same buffers before, too).
    let mut plan = SHADOW_PLAN.lock().unwrap_or_else(|e| e.into_inner());
    let plan = &mut *plan;
    // The generation moves under the write lock with every shadow made or gone, so read here under the read lock it
    // tells whether the plan's buffers are all still live.
    // `shown`: the plan holds the shadows a slot shows, and is made again too whenever one starts or stops being
    // shown. The use generation is read before the shadows are looked at and moves after a count does: a change the
    // plan missed has moved it past what was read here.
    let shown = mode == Mode::Shown;
    let generation = (SHADOW_GENERATION.load(Ordering::Relaxed), if shown { SHADOW_USE_GENERATION.load(Ordering::Acquire) } else { 0 }, shown);
    if plan.generation != Some(generation) {
        plan.items.clear();
        for shadows in map.values() {
            plan.items.extend(shadows.values().filter(|s| !shown || s.uses.slots.load(Ordering::Acquire) != 0).map(|s| s.source));
        }
        plan.spans = plan_spans(&mut plan.items);
        plan.generation = Some(generation);
    }
    let (mut calls, mut bytes, mut changed) = (0u64, 0u64, 0u64);
    for &(start, len, ref range) in &plan.spans {
        plan.tmp.resize(len, 0);
        calls += 1;
        bytes += len as u64;
        let whole = crate::host::read_into(start as *const u8, &mut plan.tmp[..len]);
        for &(address, n, cpu, widen) in &plan.items[range.clone()] {
            let src = if whole {
                let at = (address - start) as usize;
                &plan.tmp[at..at + n]
            } else {
                // A page of the run is not readable: each shadow alone, as `1` reads them.
                calls += 1;
                plan.one.resize(n, 0);
                if !crate::host::read_into(address as *const u8, &mut plan.one[..n]) {
                    continue;
                }
                &plan.one[..n]
            };
            let dst_len = widen.map_or(n, |_| n / 12 * 16);
            // SAFETY: `cpu` is a live shadow's Metal shared buffer memory of at least `dst_len` bytes: the plan was
            // made at this generation, and the read lock keeps every shadow of it from going meanwhile.
            let dst = unsafe { std::slice::from_raw_parts_mut(cpu as *mut u8, dst_len) };
            changed += copy_if_changed(src, dst, widen) as u64;
        }
    }
    for (sum, n) in SHADOW_REFRESHES.iter().zip([1, plan.items.len() as u64, calls, bytes, changed]) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
    let note = (plan.items.len(), plan.spans.len(), calls, bytes, changed);
    drop(guard);
    shadow_refresh_note(note);
}

/// mac: shadows lying closer than this to the run before them are read with it (`WINMAC_METAL_SHADOW_REFRESH=spans`).
const SPAN_GAP: u64 = 4096;
/// A run is not made longer than this (bytes), unless one shadow alone is.
const SPAN_MAX: u64 = 1 << 20;

/// Moves with every shadow made or gone, under `SHADOW_TYPED`'s write lock.
static SHADOW_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The shadows sorted by address and their runs, made again when the generation moves.
struct ShadowPlan {
    generation: Option<(u64, u64, bool)>,
    items: Vec<(u64, usize, usize, Option<u32>)>,
    spans: Vec<(u64, usize, std::ops::Range<usize>)>,
    tmp: Vec<u8>,
    one: Vec<u8>,
}
static SHADOW_PLAN: Mutex<ShadowPlan> =
    Mutex::new(ShadowPlan { generation: None, items: Vec::new(), spans: Vec::new(), tmp: Vec::new(), one: Vec::new() });

/// Sorts `items` (title address, bytes, ...) by address and cuts them into runs read with one call: (start, bytes,
/// the items in it). A shadow joins the run before it when it starts within [`SPAN_GAP`] of its end and the run stays
/// within [`SPAN_MAX`]; shadows may overlap.
fn plan_spans<T>(items: &mut [(u64, usize, usize, T)]) -> Vec<(u64, usize, std::ops::Range<usize>)> {
    items.sort_unstable_by_key(|i| i.0);
    let mut spans: Vec<(u64, usize, std::ops::Range<usize>)> = Vec::new();
    for (k, item) in items.iter().enumerate() {
        let end = item.0 + item.1 as u64;
        if let Some(last) = spans.last_mut() {
            let last_end = last.0 + last.1 as u64;
            if item.0 <= last_end.saturating_add(SPAN_GAP) && end.max(last_end) - last.0 <= SPAN_MAX {
                last.1 = (end.max(last_end) - last.0) as usize;
                last.2.end = k + 1;
                continue;
            }
        }
        spans.push((item.0, item.1, k..k + 1));
    }
    spans
}

/// Puts the title's bytes `src` into a shadow's `dst` (widened 12 -> 16 bytes an element, the fourth word `w`, when
/// `widen` is `Some(w)`) if they differ from what it holds: whether they did.
fn copy_if_changed(src: &[u8], dst: &mut [u8], widen: Option<u32>) -> bool {
    match widen {
        None => {
            let dst = &mut dst[..src.len()];
            if dst == src {
                return false;
            }
            dst.copy_from_slice(src);
            true
        }
        Some(w) => {
            let mut changed = false;
            for (s, d) in src.chunks_exact(12).zip(dst.chunks_exact_mut(16)) {
                if d[..12] != *s || d[12..] != w.to_le_bytes() {
                    d[..12].copy_from_slice(s);
                    d[12..].copy_from_slice(&w.to_le_bytes());
                    changed = true;
                }
            }
            changed
        }
    }
}

/// `WINMAC_METAL_SHADOW_REFRESH=spans`: a line every 4096 refreshes, of the last one's shadows and runs and the
/// average reads, bytes and changed shadows a refresh since the line before.
fn shadow_refresh_note((shadows, spans, calls, bytes, changed): (usize, usize, u64, u64, u64)) {
    static SUMS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    let refresh = SUMS[0].fetch_add(1, Ordering::Relaxed) + 1;
    SUMS[1].fetch_add(calls, Ordering::Relaxed);
    SUMS[2].fetch_add(bytes, Ordering::Relaxed);
    SUMS[3].fetch_add(changed, Ordering::Relaxed);
    if refresh % 4096 == 0 {
        let per = |i: usize| SUMS[i].swap(0, Ordering::Relaxed) as f64 / 4096.0;
        let (calls, bytes, changed) = (per(1), per(2), per(3));
        tracing::info!(
            "metal shadow refresh: {shadows} shadows in {spans} runs; a refresh over the last 4096: {calls:.0} reads, {:.2} MiB, {changed:.0} shadows changed",
            bytes / 1048576.0
        );
    }
}

/// A texture buffer for a typed view of `size` bytes of title memory at
/// `address` in DXGI format `dxgi`: its resource id. Widens `RGB32` SRVs
/// (`dxgi=6/7/8`) to `RGBA32`, clamps to the available contiguous wrap prefix,
/// and shadows unaligned (`offset % 16 != 0`) typed SRVs so shaders read real
/// data instead of zeros.
fn typed_view(
    place: Option<crate::metal::memory::Place>,
    address: u64,
    size: u64,
    dxgi: u32,
    unordered: bool,
    meta: &mut SlotMeta,
) -> Result<u64, usize> {
    use crate::metal::format;
    let pc = crate::resource::pc_format(dxgi);
    let (bytes, block) = crate::resource::element(dxgi).ok_or(0usize)?;
    if bytes == 0 || size < bytes {
        return Err(0);
    }
    if block != 1 {
        return Err(1);
    }
    let Some(place) = place else {
        if address >= 0x10000 {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 12 {
                tracing::warn!(address = format_args!("{address:#x}"), size, dxgi, "metal: a typed view outside any wrap");
            }
        }
        return Err(3);
    };
    let avail = place.left as u64;
    if avail < size {
        // Re-mirror this slot if tail pages arrive later, while reading the valid prefix now.
        if address != 0 {
            meta.missed_va = address.saturating_add(avail);
        }
        if avail < bytes {
            return Err(3);
        }
    }
    let effective = size.min(avail);
    // 3-channel 32-bit typed SRVs (`R32G32B32_FLOAT/UINT/SINT`, dxgi=6/7/8):
    // Metal has no 96-bit texture buffer format, so widen to RGBA32 (matching D3D12).
    if matches!(pc, 6..=8) {
        if unordered {
            return Err(0);
        }
        let (mtl_fmt, w) = match pc {
            6 => (format::mtl::RGBA32_FLOAT, 1.0f32.to_bits()),
            7 => (format::mtl::RGBA32_UINT, 1u32),
            _ => (format::mtl::RGBA32_SINT, 1u32),
        };
        let texels = effective / 12;
        meta.no_cache = true;
        return shadow_typed_view(place.wrap_id, address, texels * 12, dxgi, mtl_fmt, texels, 16, Some(w), shadow_uses_on().then_some(&mut meta.shadow));
    }
    let format = format::pixel(pc);
    if format == format::mtl::INVALID {
        return Err(0);
    }
    let width = effective / bytes;
    if place.offset % 16 != 0 {
        if unordered {
            return Err(2);
        }
        meta.no_cache = true;
        return shadow_typed_view(place.wrap_id, address, width * bytes, dxgi, format, width, bytes, None, shadow_uses_on().then_some(&mut meta.shadow));
    }
    let key = (place.handle, place.offset, width, format);
    let shard = typed_shard(place.wrap_id);
    let frame = crate::frame::current();
    if let Some(tv) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&place.wrap_id))
        .and_then(|w| w.get(&key))
        .cloned()
    {
        tv.last_used.store(frame, Ordering::Relaxed);
        let id = tv.resource_id;
        meta.typed_view = Some(tv);
        return Ok(id);
    }
    let mut typed = shard.write().unwrap_or_else(|e| e.into_inner());
    let by_wrap = typed.get_or_insert_with(HashMap::new).entry(place.wrap_id).or_default();
    if let Some(tv) = by_wrap.get(&key).cloned() {
        tv.last_used.store(frame, Ordering::Relaxed);
        let id = tv.resource_id;
        meta.typed_view = Some(tv);
        return Ok(id);
    }
    let v = crate::metal::metal().and_then(|m| m.buffer_view(place.handle, place.offset, width, format, bytes)).ok_or(4usize)?;
    let tv = Arc::new(TypedView {
        handle: v.handle,
        resource_id: v.resource_id,
        last_used: AtomicU64::new(frame),
    });
    by_wrap.insert(key, Arc::clone(&tv));
    meta.typed_view = Some(tv);
    Ok(v.resource_id)
}

/// Evicts cold, unreferenced [`TypedView`]s (`Arc::strong_count == 1`, idle
/// for at least [`TYPED_IDLE_FRAMES`]) across all [`TYPED`] shards so dynamic
/// typed buffer views on long-lived wraps do not accumulate indefinitely.
pub(crate) fn evict_unused_typed(frame: u64) {
    for shard in &TYPED {
        let mut evicted: Vec<Arc<TypedView>> = Vec::new();
        {
            let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
            if let Some(map) = guard.as_mut() {
                map.retain(|_, by_wrap| {
                    by_wrap.retain(|_, tv| {
                        let cold = Arc::strong_count(tv) == 1
                            && frame.saturating_sub(tv.last_used.load(Ordering::Relaxed)) >= TYPED_IDLE_FRAMES;
                        if cold {
                            evicted.push(Arc::clone(tv));
                            false
                        } else {
                            true
                        }
                    });
                    !by_wrap.is_empty()
                });
            }
        }
        // Drop evicted `Arc<TypedView>` values outside the shard lock so
        // `TypedView::drop` buries their handles cleanly without lock nesting.
        drop(evicted);
    }
}

/// Wrap instances in `wrap_ids` are released (`crate::metal::memory`): slots
/// made from any of them are forgotten according to `mode` in a single batched
/// pass, and their typed/shadowed views are removed and buried once in-flight
/// GPU work finishes. Returns `(views, deferred_slots, any_slots_forgotten)`.
pub(crate) fn wrap_gone_batch(wrap_ids: &[u64], mode: ForgetMode) -> (Vec<Handle>, DeferredSlots, bool) {
    if wrap_ids.is_empty() {
        return (Vec::new(), Vec::new(), false);
    }
    let (any_forgotten, deferred) = forget_uses_batch(wrap_ids, mode);
    let mut views = Vec::new();
    let mut by_shard: Vec<(usize, u64)> = wrap_ids.iter().map(|&id| ((id as usize) & (TYPED_SHARDS - 1), id)).collect();
    by_shard.sort_unstable();
    by_shard.dedup();
    let mut i = 0usize;
    while i < by_shard.len() {
        let shard = by_shard[i].0;
        let mut j = i + 1;
        while j < by_shard.len() && by_shard[j].0 == shard {
            j += 1;
        }
        let mut removed_typed = Vec::new();
        {
            let mut guard = TYPED[shard].write().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = guard.as_mut() {
                for &(_, wrap_id) in &by_shard[i..j] {
                    if let Some(removed) = m.remove(&wrap_id) {
                        removed_typed.push(removed);
                    }
                }
            }
        }
        // Drop removed `Arc<TypedView>` maps outside the shard lock so
        // `TypedView::drop` buries handles without lock nesting.
        drop(removed_typed);
        i = j;
    }
    // The generation moves under the write lock, so a refresh's plan never holds a shadow that has gone.
    if SHADOW_TYPED_COUNT.load(Ordering::Relaxed) != 0 {
        let removed_maps: Vec<_> = {
            let mut guard = SHADOW_TYPED.write().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            if let Some(m) = guard.as_mut() {
                for &(_, wrap_id) in &by_shard {
                    if let Some(removed) = m.remove(&wrap_id) {
                        out.push(removed);
                    }
                }
                if !out.is_empty() {
                    SHADOW_GENERATION.fetch_add(1, Ordering::Relaxed);
                }
            }
            out
        };
        for removed in removed_maps {
            SHADOW_TYPED_COUNT.fetch_sub(removed.len(), Ordering::Relaxed);
            for s in removed.into_values() {
                SHADOW_TYPED_BYTES[0].fetch_sub(s.alloc_bytes, Ordering::Relaxed);
                SHADOW_TYPED_BYTES[1].fetch_sub(s.data_bytes, Ordering::Relaxed);
                views.push(s.view_handle);
                views.extend(shadow_buf_gone(s.buf));
            }
        }
    }
    (views, deferred, any_forgotten)
}

/// Wrap instance `wrap_id` is released (`crate::metal::memory`): the slots
/// made from it are forgotten, and its typed views are removed in O(1) and
/// returned to be buried once in-flight GPU work finishes.
#[cfg(test)]
pub(crate) fn wrap_gone(wrap_id: u64) -> Vec<Handle> {
    wrap_gone_batch(&[wrap_id], ForgetMode::KeepLive).0
}

/// `WINMAC_METAL_CUT_WAITS=0` turns it off. A
/// view whose range wraps hold only the start of is cut at the end of its
/// first wrap, and its slot kept that cut for good though the rest was
/// wrapped a moment later: a shader that read past the cut read nothing
/// (seen: lamps that stop lighting, light that pulses, by the luck of
/// when pages were wrapped). The address such a slot waits on: the first of
/// the range no wrap holds. A wrap arriving there has the slot made again,
/// as a typed view's is ([`wraps_arrived`]). 0 where wraps hold all of it.
fn cut_waits_on(address: u64, size: u64) -> u64 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if address == 0 || !*ON.get_or_init(|| std::env::var_os("WINMAC_METAL_CUT_WAITS").is_none_or(|v| v != "0")) {
        return 0;
    }
    let gap = crate::metal::memory::first_gap(address, size).unwrap_or(0);
    if gap != 0 {
        // Told at 1, 2, 4, ... of them.
        static CUT: AtomicU64 = AtomicU64::new(0);
        let n = CUT.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                address = format_args!("{address:#x}"),
                size,
                have = gap - address,
                "metal: a buffer view is cut short where the wraps end and waits for the rest"
            );
        }
    }
    gap
}

/// A buffer entry for `size` bytes of title memory at `address`: its GPU
/// address and size, or null where no wrap holds it.
fn buffer(address: u64, size: u64, meta: &mut SlotMeta) -> Entry {
    let view = stand_in(0).unwrap_or(0);
    match crate::metal::memory::translate(address, size) {
        Some(p) => {
            meta.wrap_id = p.wrap_id;
            meta.wrap_handle = p.handle;
            meta.named = (address, size);
            meta.null_view = view;
            if (p.left as u64) < size {
                // Cut short: the slot is made again when the rest arrives.
                meta.missed_va = cut_waits_on(address, size);
            }
            Entry { gpu: p.gpu, view, metadata: size.min(p.left as u64).min(u64::from(u32::MAX)) }
        }
        None => {
            if address != 0 {
                meta.missed_va = address;
            }
            Entry { gpu: 0, view, metadata: 0 }
        }
    }
}

type SamplerKey = [u32; 13];

/// The global map owns every sampler for the device's lifetime. A recording
/// thread may therefore keep recent IDs without retaining another handle.
static SAMPLERS: Mutex<Option<HashMap<SamplerKey, (Handle, u64)>>> = Mutex::new(None);

#[derive(Default)]
struct RecentSamplers {
    entries: [(SamplerKey, u64); 16],
    next: usize,
    len: usize,
}

impl RecentSamplers {
    fn get(&self, key: &SamplerKey) -> Option<u64> {
        self.entries[..self.len].iter().find(|(k, _)| k == key).map(|&(_, id)| id)
    }

    fn insert(&mut self, key: SamplerKey, id: u64) {
        self.entries[self.next] = (key, id);
        self.next = (self.next + 1) % self.entries.len();
        self.len = (self.len + 1).min(self.entries.len());
    }
}

thread_local! {
    static RECENT_SAMPLERS: std::cell::RefCell<RecentSamplers> = std::cell::RefCell::default();
}

fn shared_sampler_id(key: SamplerKey) -> Option<u64> {
    let mut map = SAMPLERS.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    if let Some(&(_, id)) = map.get(&key) {
        return Some(id);
    }
    let s = crate::metal::metal()?.sampler(sampler_args(&key))?;
    map.insert(key, (s.handle, s.resource_id));
    Some(s.resource_id)
}

/// Quantizes D3D12 `MipLODBias` float bits to S4.6 fixed-point (`[-16.0, 15.984375]`,
/// 1/64 steps) so near-duplicate biases share Metal argument-buffer sampler slots.
pub(crate) fn quantize_lod_bias_s4_6(bits: u32) -> u32 {
    let v = f32::from_bits(bits);
    if !v.is_finite() || v == 0.0 {
        return 0;
    }
    let q = (v.clamp(-16.0, 1023.0 / 64.0) * 64.0).round() / 64.0;
    if q == 0.0 { 0 } else { q.to_bits() }
}

/// LOD bias is per heap entry when software bias is active, or baked into the
/// native Metal sampler (`MTLSamplerDescriptor.lodBias`) when `native_lod_bias()`
/// is enabled (with `metadata = 0` so shaders never double-bias).
fn sampler_entry(mut words: SamplerKey) -> Entry {
    let native = crate::metal::metal().is_some_and(|m| m.native_lod_bias());
    let bias = if native {
        words[4] = quantize_lod_bias_s4_6(words[4]);
        0
    } else {
        std::mem::take(&mut words[4])
    };
    let id = RECENT_SAMPLERS.with(|cache| cache.borrow().get(&words));
    let gpu = match id {
        Some(id) => id,
        None => {
            let Some(id) = shared_sampler_id(words) else { return Entry::default() };
            RECENT_SAMPLERS.with(|cache| cache.borrow_mut().insert(words, id));
            id
        }
    };
    Entry { gpu, view: 0, metadata: u64::from(bias) }
}

/// The table Apple's converter adds after a root signature's parameters
/// when it has static samplers (its reflection: a `Table` of slot and space
/// −1 at the end of the top-level argument buffer): a sampler entry per
/// static sampler, in the root signature's order, as heap entries are. The
/// shaders read it for the samplers they do not make constant; without it
/// they read a pointer from past the arguments (shader validation: a load
/// at offset 32 of a 32-byte argument buffer). Tables are shared by every
/// pipeline with the same samplers; their GPU address.
pub(crate) fn static_sampler_table(samplers: &[winmac_shader::emit::root::RootSampler]) -> Option<u64> {
    if samplers.is_empty() {
        return None;
    }
    // D3D12_SAMPLER_DESC words: the filter the host takes, address modes,
    // LOD bias, anisotropy, comparison, border colour, LOD range.
    let words: Vec<[u32; 13]> = samplers
        .iter()
        .map(|r| {
            let s = &r.sampler;
            // D3D12_STATIC_BORDER_COLOR: transparent black, opaque black,
            // opaque white (and their integer forms).
            let border = match s.border {
                1 | 3 => [0.0, 0.0, 0.0, 1.0],
                2 | 4 => [1.0, 1.0, 1.0, 1.0],
                _ => [0.0f32; 4],
            };
            [
                r.filter,
                s.address[0],
                s.address[1],
                s.address[2],
                s.mip_lod_bias.to_bits(),
                s.max_anisotropy,
                s.comparison,
                border[0].to_bits(),
                border[1].to_bits(),
                border[2].to_bits(),
                border[3].to_bits(),
                s.min_lod.to_bits(),
                s.max_lod.to_bits(),
            ]
        })
        .collect();
    struct Tables {
        made: HashMap<Vec<[u32; 13]>, u64>,
        blocks: Vec<pages::Ours>,
        used: usize,
    }
    static TABLES: Mutex<Option<Tables>> = Mutex::new(None);
    const BLOCK: usize = 1 << 20;
    let mut tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    let t = tables.get_or_insert_with(|| Tables { made: HashMap::new(), blocks: Vec::new(), used: BLOCK });
    if let Some(&gpu) = t.made.get(&words) {
        return Some(gpu);
    }
    let bytes = words.len() * size_of::<Entry>();
    if bytes > BLOCK {
        return None;
    }
    if t.used + bytes > BLOCK {
        t.blocks.push(pages::Ours::new(BLOCK)?);
        t.used = 0;
    }
    let block = t.blocks.last()?;
    for (i, w) in words.iter().enumerate() {
        let e = sampler_entry(*w);
        // SAFETY: inside the block: `used + bytes` fits.
        unsafe { block.at.add(t.used).cast::<Entry>().add(i).write(e) };
    }
    let gpu = block.gpu + t.used as u64;
    t.used += bytes;
    t.made.insert(words, gpu);
    Some(gpu)
}

/// A D3D12 sampler description as Metal's.
fn sampler_args(w: &[u32; 13]) -> SamplerArgs {
    let filter = w[0];
    let linear = |bit: u32| u64::from(filter >> bit & 1);
    let anisotropic = filter & 0x40 != 0;
    let reduction_kind = (filter >> 7) & 3;
    let comparison = reduction_kind == 1;
    let reduction = match reduction_kind {
        2 => 1, // MTLSamplerReductionModeMinimum
        3 => 2, // MTLSamplerReductionModeMaximum
        _ => 0, // MTLSamplerReductionModeWeightedAverage
    };
    // D3D12 address modes (wrap 1, mirror 2, clamp 3, border 4, mirror
    // once 5) as Metal's.
    let address = |m: u32| match m {
        1 => 2,
        2 => 3,
        4 => 5,
        5 => 1,
        _ => 0,
    };
    // Metal's border colours: transparent black 0, opaque black 1, opaque
    // white 2. Depth/shadow samplers often specify (1, 0, 0, 0) for far-plane
    // white in R; map both (1, 1, 1, 1) and (1, 0, 0, 0) to opaque white.
    let (r, g, b, a) = (f32::from_bits(w[7]), f32::from_bits(w[8]), f32::from_bits(w[9]), f32::from_bits(w[10]));
    let border = if r >= 0.5 && (a >= 0.5 || (g < 0.5 && b < 0.5)) {
        2
    } else if a >= 0.5 {
        1
    } else {
        0
    };
    let min = if anisotropic { 1 } else { linear(4) };
    let mag = if anisotropic { 1 } else { linear(2) };
    // Metal: not mipmapped 0, nearest 1, linear 2.
    let mut mip = 1 + linear(0);
    // Metal ignores MTLSamplerReductionMode when mipFilter is Nearest/NotMipmapped
    // or min/mag is Nearest. Promote linear min/mag reduction samplers (e.g.
    // D3D12_FILTER_MINIMUM_MIN_MAG_LINEAR_MIP_POINT = 0x114) to Linear mipFilter
    // so integer-LOD depth-pyramid reads honor hardware min/max reduction.
    let promoted_mip = reduction != 0 && min == 1 && mag == 1 && mip != 2;
    if promoted_mip {
        mip = 2;
    }
    if reduction != 0 {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(
                filter = format_args!("{filter:#x}"),
                reduction,
                min,
                mag,
                mip,
                promoted_mip,
                "metal: min/max reduction sampler"
            );
        }
    }
    SamplerArgs {
        min,
        mag,
        mip,
        u: address(w[1]),
        v: address(w[2]),
        w: address(w[3]),
        compare: if comparison { crate::pipeline::metal::compare(windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC(w[6] as i32)) } else { 0 },
        reduction,
        anisotropy: if anisotropic { u64::from(w[5].clamp(1, 16)) } else { 1 },
        lod_min: u64::from(w[11]),
        lod_max: u64::from(w[12]),
        lod_bias: u64::from(w[4]),
        border,
        normalized: 1,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::keeps_level_set;

    #[test]
    fn sampler_args_maps_reduction_modes() {
        let mut w = [0u32; 13];
        w[6] = 4; // D3D12_COMPARISON_FUNC_LESS_EQUAL -> MTLCompareFunctionLessEqual (3)
        w[0] = 0x15; // standard linear
        let std = super::sampler_args(&w);
        assert_eq!((std.reduction, std.compare), (0, 0));

        w[0] = 0x95; // comparison linear
        let cmp = super::sampler_args(&w);
        assert_eq!((cmp.reduction, cmp.compare), (0, 3));

        w[0] = 0x115; // minimum reduction linear
        let min = super::sampler_args(&w);
        assert_eq!((min.reduction, min.compare), (1, 0));

        w[0] = 0x195; // maximum reduction linear
        let max = super::sampler_args(&w);
        assert_eq!((max.reduction, max.compare, max.mip), (2, 0, 2));

        w[0] = 0x114; // minimum reduction linear with point mip -> promoted to linear mip
        let min_pt = super::sampler_args(&w);
        assert_eq!((min_pt.reduction, min_pt.mip), (1, 2));

        w[0] = 0x194; // maximum reduction linear with point mip -> promoted to linear mip
        let max_pt = super::sampler_args(&w);
        assert_eq!((max_pt.reduction, max_pt.mip), (2, 2));

        w[0] = 0x14; // standard linear with point mip -> stays nearest mip
        let std_pt = super::sampler_args(&w);
        assert_eq!((std_pt.reduction, std_pt.mip), (0, 1));
    }

    #[test]
    fn sampler_lod_bias_quantizes_s4_6_and_passes_through() {
        assert_eq!(super::quantize_lod_bias_s4_6(0.0f32.to_bits()), 0);
        assert_eq!(super::quantize_lod_bias_s4_6((-0.0f32).to_bits()), 0);
        assert_eq!(super::quantize_lod_bias_s4_6(f32::NAN.to_bits()), 0);
        assert_eq!(super::quantize_lod_bias_s4_6(f32::INFINITY.to_bits()), 0);
        assert_eq!(f32::from_bits(super::quantize_lod_bias_s4_6((-0.5f32).to_bits())), -0.5);
        assert_eq!(f32::from_bits(super::quantize_lod_bias_s4_6((-20.0f32).to_bits())), -16.0);
        assert_eq!(f32::from_bits(super::quantize_lod_bias_s4_6((20.0f32).to_bits())), 1023.0 / 64.0);
        // Nearby floats within 1/128 quantize to the same S4.6 step.
        assert_eq!(
            super::quantize_lod_bias_s4_6((-0.501f32).to_bits()),
            super::quantize_lod_bias_s4_6((-0.499f32).to_bits())
        );

        let mut w = [0u32; 13];
        w[4] = (-0.5f32).to_bits();
        let sa = super::sampler_args(&w);
        assert_eq!(sa.lod_bias, u64::from((-0.5f32).to_bits()));
    }

    /// B8G8R8X8 textures (88, typeless 92, sRGB 93) are kept as BGRA8, whose fourth byte is not alpha:
    /// a shader view reads one there, as D3D12 does, also through a mapping that moves alpha.
    #[test]
    fn views_of_formats_with_no_alpha_read_alpha_as_one() {
        use crate::metal::format::mtl;
        use super::{no_alpha, srv_swizzle};
        // `MTLTextureSwizzle`: zero 0, one 1, red 2, green 3, blue 4, alpha 5; bit 32: not the identity.
        let packed = |c: [u64; 4]| c[0] | c[1] << 8 | c[2] << 16 | c[3] << 24 | 1 << 32;
        for (viewed, format) in [(88, mtl::BGRA8_UNORM), (92, mtl::BGRA8_UNORM), (93, mtl::BGRA8_UNORM_SRGB)] {
            assert!(no_alpha(viewed, format), "format {viewed}");
            assert_eq!(srv_swizzle(format, 0x1688, true), packed([2, 3, 4, 1]), "format {viewed}");
        }
        // B8G8R8A8 keeps its alpha, and so does a no-alpha format kept as other texels.
        assert!(!no_alpha(87, mtl::BGRA8_UNORM) && !no_alpha(91, mtl::BGRA8_UNORM_SRGB));
        assert!(!no_alpha(88, mtl::RGBA8_UNORM));
        assert_eq!(srv_swizzle(mtl::BGRA8_UNORM, 0x1688, false), 0);
        // Alpha in every channel (component 3 four times): one in each.
        let all_alpha = 3 | 3 << 3 | 3 << 6 | 3 << 9 | 1 << 12;
        assert_eq!(srv_swizzle(mtl::BGRA8_UNORM, all_alpha, true), packed([1, 1, 1, 1]));
        assert_eq!(srv_swizzle(mtl::BGRA8_UNORM, all_alpha, false), packed([5, 5, 5, 5]));
    }

    /// mac: a slot keeps its texture for a mip handle with none yet only when it shows the same texture of the
    /// title's, and has no late entry to write.
    #[test]
    fn a_slot_keeps_only_the_same_textures_other_levels() {
        assert!(keeps_level_set(true, 7, true, 7, false), "the same texture, nothing late");
        assert!(!keeps_level_set(false, 7, true, 7, false), "the handle shows a texture: made as usual");
        assert!(!keeps_level_set(true, 0, true, 0, false), "a handle of no known texture");
        assert!(!keeps_level_set(true, 7, false, 7, false), "the slot shows no texture");
        assert!(!keeps_level_set(true, 7, true, 8, false), "another texture in the slot");
        assert!(!keeps_level_set(true, 7, true, 7, true), "a late entry still to write");
    }

    use super::*;

    #[test]
    fn aligned_buffer_records_spread_across_initial_buckets() {
        use std::hash::BuildHasher;

        let cache = KeyMap::<()>::default();
        for stride in [256, 4096] {
            let mut buckets = [false; 512];
            for i in 0..256 {
                let view = View::Constant(0x1_0000_0000 + i * stride, 256);
                let [index, generation] = super::super::inline::words(&view, false).unwrap();
                let key = u64::from(generation) << 32 | u64::from(index);
                buckets[cache.hasher().hash_one(key) as usize & 511] = true;
            }
            // Before folding, just two buckets for 256-byte strides and one for pages.
            assert!(buckets.into_iter().filter(|&used| used).count() >= 128, "stride {stride}");
        }
    }

    #[test]
    fn scratch_releases_every_item_and_limits_retained_capacity() {
        let held = Arc::new(());
        let mut v = vec![held.clone(); 4];
        let ptr = v.as_ptr();
        recycle(&mut v);
        assert_eq!(Arc::strong_count(&held), 1);
        assert!(v.is_empty());
        assert_eq!(ptr, v.as_ptr());
        v.reserve(65537);
        recycle(&mut v);
        assert_eq!(v.capacity(), 0);
    }

    #[test]
    fn scratch_handles_multiple_stripes_and_alternating_batch_sizes() {
        let Some(h) = MetalHeap::new(false, 260) else {
            println!("SKIPPED scratch_handles_multiple_stripes_and_alternating_batch_sizes: no Metal bridge");
            return;
        };
        // SAFETY: allocate a fresh range to back the constant views.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let mut records = [[0u32; 8]; 260];
        let step = size_of::<[u32; 8]>() as u64;
        for (reuse, count) in [(0, 260), (1, 260), (1, 1), (1, 7), (0, 2)] {
            crate::ab::force(Some(crate::ab::parse(&format!("METAL_SYNC_SCRATCH={reuse}:1")).unwrap()), true);
            assert_eq!(scratch_on(), reuse == 1);
            for (index, r) in records.iter_mut().take(count).enumerate() {
                // The 260-slot repeat can hit the buffer cache throughout.
                // Use fresh addresses for the seven-slot batch to require pins.
                let offset = index % 128 + if count == 7 { 128 } else { 0 };
                let v = View::Constant(at + offset as u64 * 256, 256);
                let [i, generation] = super::super::inline::words(&v, false).unwrap();
                r[..3].copy_from_slice(&[VIEW_TAG, i, generation]);
            }
            h.sync_ranges(&[(0, 260)], records.as_ptr() as u64, step);
            for (idx, r) in records.iter().enumerate() {
                let expected = (u64::from(r[2]) << 32) | u64::from(r[1]);
                assert_eq!(h.keys[idx].load(Ordering::Acquire), expected);
            }
            records.fill([0; 8]);
            h.sync_ranges(&[(0, 260)], records.as_ptr() as u64, step);
            assert!(h.keys.iter().all(|k| k.load(Ordering::Acquire) == 0));
            if reuse == 1 {
                let work = BATCH.take();
                assert!(work.pins.is_empty());
                if count == 7 {
                    assert!(work.pins.capacity() >= count);
                }
                assert!(work.drops.is_empty() && work.inserts.is_empty() && work.noted.is_empty());
                BATCH.set(work);
            }
        }
        crate::ab::force(None, false);
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: our allocation, no longer wrapped or referenced by the heap.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// Fixed work for eight recorders, independent of camera, GPU load and frame pacing.
    /// Two sets of constant views alternate over disjoint 256-slot stripes.
    #[test]
    #[ignore = "requires the Metal bridge, timings only"]
    fn scratch_timing() {
        const WORKERS: usize = 8;
        const BATCHES: usize = 1024;
        let h = MetalHeap::new(false, WORKERS as u32 * 256).expect("Metal bridge required");
        // SAFETY: allocate one page range for our constant views.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let records: [[u32; 8]; 256] = std::array::from_fn(|index| {
            let v = View::Constant(at + index as u64 * 256, 256);
            let [i, generation] = super::super::inline::words(&v, false).unwrap();
            [VIEW_TAG, i, generation, 0, 0, 0, 0, 0]
        });
        let mut times = [Vec::new(), Vec::new()];
        for i in 0..12 {
            for reuse in [i % 2, 1 - i % 2] {
                let start = std::sync::Barrier::new(WORKERS + 1);
                let elapsed = std::thread::scope(|scope| {
                    let mut threads = Vec::new();
                    for worker in 0..WORKERS {
                        let (start, h, records) = (&start, &h, &records);
                        threads.push(scope.spawn(move || {
                            crate::ab::force(Some(crate::ab::parse(&format!("METAL_SYNC_SCRATCH={reuse}:1")).unwrap()), true);
                            start.wait();
                            for j in 0..BATCHES {
                                let first = j % 16 * 8;
                                let mut slots: [_; 8] = std::array::from_fn(|k| {
                                    let record = &records[first + k + (j / 16 % 2) * 128];
                                    ((worker * 256 + first + k) as u32, record.as_ptr() as u64)
                                });
                                h.sync_indices(&mut slots);
                            }
                        }));
                    }
                    start.wait();
                    let begin = std::time::Instant::now();
                    for t in threads {
                        t.join().unwrap();
                    }
                    begin.elapsed().as_micros()
                });
                times[reuse].push(elapsed);
            }
        }
        let us = times.map(|mut v| { v.sort_unstable(); (v[6], v[10]) });
        eprintln!("65536 changed slots, eight threads, median/p90 us [off, on]: {us:?}");
        crate::metal::memory::unwrap(at as usize, 1 << 16);
        // SAFETY: our allocation, no longer wrapped.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// An amortized shard is swept again only after
    /// it grows past where its last sweep left it, still drops dead owners
    /// then, and is still cleared past twice the cap.
    /// mac: a kept buffer entry is found by its record while the wraps' move epoch is the one it was made in, and
    /// one made in another epoch is not kept.
    #[test]
    fn buffer_entries_are_kept_only_within_their_move_epoch() {
        let entry = |epoch: u64, gpu: u64| CachedMetalView {
            generation: 7,
            sampler: false,
            entry: Entry { gpu, view: 3, metadata: 256 },
            words: [1, 2, 3, 4],
            stride_val: 16,
            null_view: 3,
            level: 0,
            owner: None,
            texture: None,
            depth: None,
            wrap: Some(BufferWrap { wrap_id: 42, handle: 9, epoch, named: (0x1000, 256) }),
            typed_view: None,
        };
        let key = 0x7_dead_beef_u64 << 8;
        // Other tests may move the epoch meanwhile: try again then.
        let mut found = None;
        for _ in 0..16 {
            let now = crate::metal::memory::move_epoch();
            insert_buffer_cache(&mut vec![(key, entry(now, 0xabc0))]);
            found = lookup_buffer_cache(key);
            if crate::metal::memory::move_epoch() == now {
                break;
            }
        }
        let hit = found.expect("kept within its epoch");
        assert_eq!((hit.entry.gpu, hit.words, hit.stride_val), (0xabc0, [1, 2, 3, 4], 16));
        let w = hit.wrap.expect("its wrap");
        assert_eq!((w.wrap_id, w.handle, w.named), (42, 9, (0x1000, 256)));
        let other = key + 1;
        let stale = crate::metal::memory::move_epoch().wrapping_sub(1);
        insert_buffer_cache(&mut vec![(other, entry(stale, 0xdef0))]);
        assert!(lookup_buffer_cache(other).is_none(), "an entry of another epoch is not kept");
    }

    #[test]
    fn placed_shard_spaces_sweeps_and_keeps_its_limit() {
        let view = || CachedMetalView {
            generation: 1,
            sampler: false,
            entry: Entry::default(),
            words: [0; 4],
            stride_val: 0,
            null_view: 0,
            level: 0,
            owner: None,
            texture: None,
            depth: None,
            wrap: None,
            typed_view: None,
        };
        let mut shard = PlacedShard::new();
        for key in 0..=PLACED_CACHE_CAP as u64 {
            shard.entries.insert(key, view());
        }
        shard.trim(true);
        let next = shard.prune_above;
        assert!(next > shard.entries.len());
        // A dead owner stays until the next sweep; a lookup refuses it.
        shard.entries.get_mut(&0).unwrap().owner = Some(Weak::new());
        shard.trim(true);
        assert!(shard.entries.contains_key(&0));
        assert!(resolve_cached_entry(&shard.entries[&0], false, 1).is_none());
        for key in shard.entries.len() as u64..=next as u64 {
            shard.entries.insert(key, view());
        }
        shard.trim(true);
        assert!(!shard.entries.contains_key(&0));
        for key in next as u64 + 1..=2 * PLACED_CACHE_CAP as u64 + 1 {
            shard.entries.insert(key, view());
        }
        shard.trim(true);
        assert!(shard.entries.is_empty());
        assert_eq!(shard.prune_above, PLACED_CACHE_CAP);
        // Not amortized: every trim past the cap sweeps, as before.
        let mut shard = PlacedShard::new();
        for key in 0..=PLACED_CACHE_CAP as u64 {
            shard.entries.insert(key, view());
        }
        shard.trim(false);
        assert_eq!(shard.prune_above, PLACED_CACHE_CAP);
        assert_eq!(shard.entries.len(), PLACED_CACHE_CAP + 1);
    }

    /// A raw or structured view over a range that
    /// only its first page is wrapped for is cut at the end of what is
    /// wrapped, and its slot waits on the rest, else it stays cut when the
    /// rest arrives.
    fn partly_wrapped_view_waits(name: &str, make: fn(u64, &mut SlotMeta) -> Entry) {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 2 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let mut meta = SlotMeta::default();
        let e = make(at, &mut meta);
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        assert_ne!(e.gpu, 0, "the wrapped page is read now");
        assert_eq!(e.metadata, 1 << 16, "cut at the end of the wrapped page");
        assert_eq!(meta.missed_va, at + (1 << 16), "the slot waits on the page that is missing");
    }

    #[test]
    fn a_buffer_that_is_only_partly_wrapped_waits_for_the_rest() {
        partly_wrapped_view_waits("a_buffer_that_is_only_partly_wrapped_waits_for_the_rest", |at, meta| buffer(at, 2 << 16, meta));
    }

    #[test]
    fn a_raw_buffer_view_that_is_only_partly_wrapped_waits_for_the_rest() {
        partly_wrapped_view_waits("a_raw_buffer_view_that_is_only_partly_wrapped_waits_for_the_rest", |at, meta| {
            buffer_view(at, 2 << 16, None, false, meta)
        });
    }

    #[test]
    fn a_wrap_after_the_miss_check_still_refreshes_the_slot() {
        let Some(h) = MetalHeap::new(false, 1) else {
            println!("SKIPPED a_wrap_after_the_miss_check_still_refreshes_the_slot: no Metal bridge");
            return;
        };
        // SAFETY: a fresh page of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        let [i, generation] = super::super::inline::words(&View::Constant(at, 256), false).unwrap();
        let record = [VIEW_TAG, i, generation, 0, 0, 0, 0, 0];
        let key = (u64::from(generation) << 32) | u64::from(i);
        h.publish_key(0, key, at, || {
            // A real wrap lands between the negative lookup and the writer returning.
            let arrived = crate::metal::memory::translate(at, 1).is_some();
            std::thread::spawn(move || crate::metal::memory::wrap(at as usize, 1 << 16)).join().unwrap();
            arrived
        });
        let invalidated = h.keys[0].load(Ordering::Acquire);
        h.sync_forgotten(record.as_ptr() as u64, size_of::<[u32; 8]>() as u64);
        // SAFETY: the only slot of the heap, after both threads have finished writing.
        let gpu = unsafe { h.entries.read().gpu };
        let restored = h.keys[0].load(Ordering::Acquire);
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: the page is ours and is no longer wrapped.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        assert_eq!(invalidated, FORGOTTEN_KEY, "the writer overwrote the wake");
        assert_eq!(restored, key);
        assert_ne!(gpu, 0, "sync kept the stand-in");
    }

    /// A view over three pages with the first two
    /// wrapped is cut by the third: its slot waits on that page, not on the
    /// second, which it has, and the wrap that arrives there has the slot
    /// made again.
    #[test]
    fn a_view_cut_by_a_gap_further_on_waits_on_the_gap() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let name = "a_view_cut_by_a_gap_further_on_waits_on_the_gap";
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 3 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        crate::metal::memory::wrap(at as usize + (1 << 16), 1 << 16);
        assert_eq!(crate::metal::memory::first_gap(at, 3 << 16), Some(at + (2 << 16)));
        assert_eq!(crate::metal::memory::first_gap(at, 2 << 16), None, "two pages are all wrapped");
        let mut meta = SlotMeta::default();
        let e = buffer(at, 3 << 16, &mut meta);
        assert_ne!(e.gpu, 0, "the wrapped pages are read now");
        assert_eq!(meta.missed_va, at + (2 << 16), "the slot waits on the page no wrap holds");
        note_missed_slot(meta.missed_va >> 16, Arc::as_ptr(&h) as usize, 2);
        h.keys[2].store(9, Ordering::Release);
        crate::metal::memory::wrap(at as usize + (2 << 16), 1 << 16);
        assert_eq!(h.keys[2].load(Ordering::Acquire), FORGOTTEN_KEY, "the gap was wrapped: the slot is made again");
        for page in [2, 1, 0] {
            crate::metal::memory::unwrap(at as usize + (page << 16), 0);
        }
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// `WINMAC_METAL_SHADOW_REFRESH=changed`: a shadow's bytes are put in only when they differ, widened RGB32
    /// elements get their fourth word, and a change is reported.
    #[test]
    fn shadow_copy_if_changed_copies_only_changes() {
        let src: Vec<u8> = (0..24u8).collect();
        let mut dst = vec![0u8; 24];
        assert!(copy_if_changed(&src, &mut dst, None));
        assert_eq!(dst, src);
        assert!(!copy_if_changed(&src, &mut dst, None), "the same bytes again are no change");

        let mut wide = vec![0u8; 32];
        assert!(copy_if_changed(&src, &mut wide, Some(1)));
        assert_eq!(&wide[..12], &src[..12]);
        assert_eq!(&wide[12..16], &1u32.to_le_bytes());
        assert_eq!(&wide[16..28], &src[12..24]);
        assert_eq!(&wide[28..32], &1u32.to_le_bytes());
        assert!(!copy_if_changed(&src, &mut wide, Some(1)));
        let mut later = src.clone();
        later[13] = 99;
        assert!(copy_if_changed(&later, &mut wide, Some(1)));
        assert_eq!(wide[17], 99);
    }

    /// `WINMAC_METAL_SHADOW_REFRESH=spans`: shadows are sorted by address; close ones (overlapping, touching or
    /// within `SPAN_GAP`) share a run, far ones and those past `SPAN_MAX` start their own.
    #[test]
    fn plan_spans_joins_close_shadows() {
        let base = 0x1_0000_0000u64;
        let mut items = vec![
            (base + 10_000, 100, 3, ()),
            (base, 64, 1, ()),
            (base + 32, 64, 2, ()),
            (base + 96 + SPAN_GAP, 16, 4, ()),
            (base + (8 << 20), 1300, 5, ()),
            (base + (8 << 20) + 1300, SPAN_MAX as usize, 6, ()),
        ];
        let spans = plan_spans(&mut items);
        assert_eq!(items.iter().map(|i| i.2).collect::<Vec<_>>(), vec![1, 2, 4, 3, 5, 6], "sorted by address");
        assert_eq!(spans[0], (base, 96 + SPAN_GAP as usize + 16, 0..3), "overlapping and within the gap");
        assert_eq!(spans[1], (base + 10_000, 100, 3..4), "past the gap");
        assert_eq!(spans[2], (base + (8 << 20), 1300, 4..5));
        assert_eq!(spans[3], (base + (8 << 20) + 1300, SPAN_MAX as usize, 5..6), "the run would pass SPAN_MAX");
        for (start, len, range) in &spans {
            for i in &items[range.clone()] {
                assert!(i.0 >= *start && i.0 + i.1 as u64 <= start + *len as u64, "each shadow lies in its run");
            }
        }
    }

    /// `WINMAC_METAL_SHADOW_SLABS=1`: two small RGB32 shadows land in one
    /// slab, 256 bytes apart, Metal makes a texture buffer at the second
    /// offset, each holds its texels widened to RGBA32, and their wrap going
    /// returns only the views (the slab is still being filled).
    #[test]
    fn small_shadow_typed_views_pack_into_one_slab() {
        let name = "small_shadow_typed_views_pack_into_one_slab";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        // SAFETY: before any shadow asks for the switch in this process.
        unsafe { std::env::set_var("WINMAC_METAL_SHADOW_SLABS", "1") };
        if !slabs_on() {
            println!("SKIPPED {name}: the switch was read before this test set it");
            return;
        }
        const RGBA32_UINT: u64 = 123; // MTLPixelFormatRGBA32Uint
        let wrap_id = u64::MAX - 7;
        let texels = 8u64;
        let a: Vec<u32> = (0..texels as u32 * 3).collect();
        let b: Vec<u32> = (100..100 + texels as u32 * 3).collect();
        let (before, ..) = shadow_typed_live();
        let first = shadow_typed_view(wrap_id, a.as_ptr() as u64, texels * 12, 7, RGBA32_UINT, texels, 16, Some(1), None).expect("first shadow");
        let second = shadow_typed_view(wrap_id, b.as_ptr() as u64, texels * 12, 7, RGBA32_UINT, texels, 16, Some(1), None).expect("second shadow");
        assert_ne!(first, second);
        assert_eq!(shadow_typed_live().0, before + 2);
        let (slab, live, cpu) = {
            let guard = SLABS.lock().unwrap();
            let s = guard.as_ref().expect("slabs");
            let id = s.current.expect("a slab being filled");
            let sl = &s.all[&id];
            (id, sl.live, sl.cpu)
        };
        assert!(live >= 2, "slab {slab} holds {live} shadows");
        let entries = SHADOW_TYPED.read().unwrap();
        let mine = &entries.as_ref().unwrap()[&wrap_id];
        let offsets: Vec<usize> = [a.as_ptr(), b.as_ptr()]
            .iter()
            .map(|p| match mine[&(*p as u64, texels * 12, 7)].buf {
                ShadowBuf::Slab(id) => {
                    assert_eq!(id, slab);
                    let at = SLABS.lock().unwrap().as_ref().unwrap().all[&id].used;
                    at
                }
                ShadowBuf::Own(_) => panic!("a small shadow got a buffer of its own"),
            })
            .collect();
        drop(entries);
        assert_eq!(offsets[0], offsets[1], "one slab, filled to the same mark");
        let used = offsets[0];
        assert!(used >= 2 * SLAB_ALIGN, "two shadows of 128 bytes take two 256-byte steps, used {used}");
        // The second shadow starts one step after the first.
        // SAFETY: the slab is live and holds both shadows.
        let words = unsafe { std::slice::from_raw_parts((cpu + used - 2 * SLAB_ALIGN) as *const u32, (2 * SLAB_ALIGN) / 4) };
        for (k, src) in [&a, &b].into_iter().enumerate() {
            let base = k * SLAB_ALIGN / 4;
            for t in 0..texels as usize {
                assert_eq!(&words[base + t * 4..base + t * 4 + 3], &src[t * 3..t * 3 + 3], "shadow {k} texel {t}");
                assert_eq!(words[base + t * 4 + 3], 1, "shadow {k} texel {t} w");
            }
        }
        let gone = wrap_gone(wrap_id);
        assert_eq!(gone.len(), 2, "the two views, not the slab still being filled");
        assert_eq!(shadow_typed_live().0, before);
        for h in gone {
            crate::metal::memory::bury(h);
        }
    }

    /// The words of a shadow's copy: `texels` RGBA32 elements at the CPU address its `source` names.
    fn shadow_words(wrap_id: u64, key: ShadowKey, texels: usize) -> Option<Vec<u32>> {
        let guard = SHADOW_TYPED.read().unwrap();
        let s = guard.as_ref()?.get(&wrap_id)?.get(&key)?;
        // SAFETY: a live shadow's buffer holds `texels` widened elements.
        Some(unsafe { std::slice::from_raw_parts(s.source.2 as *const u32, texels * 4) }.to_vec())
    }

    /// `WINMAC_METAL_SHADOW_REFRESH=shown`: a shadow a slot shows is copied again by the refresh, one no slot shows
    /// is left out, shown again it is filled at once, and idle for [`SHADOW_IDLE_FRAMES`] it is let go while one
    /// still shown and one whose uses are not counted stay.
    #[test]
    fn shown_shadows_are_refreshed_and_idle_ones_let_go() {
        let name = "shown_shadows_are_refreshed_and_idle_ones_let_go";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        const RGBA32_UINT: u64 = 123; // MTLPixelFormatRGBA32Uint
        let wrap_id = u64::MAX - 11;
        let texels = 8u64;
        let mut a: Vec<u32> = (0..texels as u32 * 3).collect();
        let b: Vec<u32> = (500..500 + texels as u32 * 3).collect();
        let c: Vec<u32> = (900..900 + texels as u32 * 3).collect();
        let key = |v: &Vec<u32>| (v.as_ptr() as u64, texels * 12, 7u32);
        let make = |v: &Vec<u32>, hold: Option<&mut Option<ShadowHold>>| {
            shadow_typed_view(wrap_id, v.as_ptr() as u64, texels * 12, 7, RGBA32_UINT, texels, 16, Some(1), hold).expect("a shadow")
        };
        let first = |wrap_id, key| shadow_words(wrap_id, key, texels as usize).map(|w| w[0]);
        let (mut hold_a, mut hold_b) = (None, None);
        let id_a = make(&a, Some(&mut hold_a));
        make(&b, Some(&mut hold_b));
        // `c`'s uses are not counted: as every shadow is with the switch unset.
        make(&c, None);
        assert!(hold_a.is_some() && hold_b.is_some());
        assert_eq!(first(wrap_id, key(&a)), Some(0));

        // Shown: the refresh copies what the title wrote since.
        a[0] = 77;
        refresh_shadows(ShadowRefresh::Shown);
        assert_eq!(first(wrap_id, key(&a)), Some(77), "a shown shadow is refreshed");

        // No slot shows it: left out, and still there.
        drop(hold_a.take());
        a[0] = 78;
        refresh_shadows(ShadowRefresh::Shown);
        assert_eq!(first(wrap_id, key(&a)), Some(77), "a shadow no slot shows is left out of the refresh");
        // `spans` copies every shadow, as before.
        refresh_shadows(ShadowRefresh::Spans);
        assert_eq!(first(wrap_id, key(&a)), Some(78), "spans refreshes every shadow");

        // Shown again: the same shadow, filled before its id is given back.
        a[0] = 79;
        assert_eq!(make(&a, Some(&mut hold_a)), id_a);
        assert_eq!(first(wrap_id, key(&a)), Some(79), "a shadow shown again is filled at once");

        // A second slot, then the first written again: never idle in between.
        let mut second = None;
        make(&a, Some(&mut second));
        drop(hold_a.take());
        a[0] = 80;
        refresh_shadows(ShadowRefresh::Shown);
        assert_eq!(first(wrap_id, key(&a)), Some(80), "one slot still shows it");
        drop(second.take());

        // Idle long enough, `a` goes; `b` (shown) and `c` (not counted) stay. Other tests' shadows are not counted.
        let frame = crate::frame::current();
        let_go_idle_shadows(frame);
        assert!(first(wrap_id, key(&a)).is_some(), "idle for no time yet");
        let_go_idle_shadows(frame + SHADOW_IDLE_FRAMES + 1);
        assert_eq!(first(wrap_id, key(&a)), None, "an idle shadow is let go");
        assert_eq!(first(wrap_id, key(&b)), Some(500), "a shown shadow stays");
        assert_eq!(first(wrap_id, key(&c)), Some(900), "a shadow whose uses are not counted stays");
        refresh_shadows(ShadowRefresh::Shown);

        // Made again after it went: a new shadow with the title's bytes of now.
        a[0] = 81;
        make(&a, Some(&mut hold_a));
        assert_eq!(first(wrap_id, key(&a)), Some(81));
        drop((hold_a, hold_b));
        for h in wrap_gone(wrap_id) {
            crate::metal::memory::bury(h);
        }
        assert_eq!(first(wrap_id, key(&b)), None);
    }

    /// A heap slot's hold of a shadow goes when the slot is given another, is cleared, or its heap goes; a slot given
    /// the shadow it shows already leaves it shown throughout.
    #[test]
    fn heap_slots_hold_the_shadows_they_show() {
        let name = "heap_slots_hold_the_shadows_they_show";
        if crate::metal::metal().is_none() {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        }
        let Some(heap) = MetalHeap::new(false, 16) else {
            println!("SKIPPED {name}: no heap");
            return;
        };
        let new = || Arc::new(ShadowUse { slots: std::sync::atomic::AtomicU32::new(0), idle_since: AtomicU64::new(0), made: 0 });
        let hold = |u: &Arc<ShadowUse>| {
            // As `shadow_hold` counts, without a shadow to fill.
            SHADOW_SLOTS.fetch_add(1, Ordering::Relaxed);
            if u.slots.fetch_add(1, Ordering::AcqRel) == 0 {
                SHADOWS_SHOWN.fetch_add(1, Ordering::Relaxed);
            }
            ShadowHold(u.clone())
        };
        let slots = |u: &Arc<ShadowUse>| u.slots.load(Ordering::Acquire);
        let (x, y) = (new(), new());
        heap.show_shadow(3, Some(hold(&x)));
        heap.show_shadow(4, Some(hold(&x)));
        assert_eq!(slots(&x), 2);
        // Written again with a view of the same shadow: the new hold is taken before the old one goes.
        let again = hold(&x);
        assert_eq!(slots(&x), 3);
        heap.show_shadow(3, Some(again));
        assert_eq!(slots(&x), 2);
        heap.show_shadow(3, Some(hold(&y)));
        assert_eq!((slots(&x), slots(&y)), (1, 1));
        heap.show_shadow(4, None);
        assert_eq!(slots(&x), 0);
        heap.show_shadow(4, None);
        // Past the heap's slots: the hold is dropped, nothing is kept.
        heap.show_shadow(99, Some(hold(&x)));
        assert_eq!(slots(&x), 0);
        drop(heap);
        assert_eq!(slots(&y), 0, "a heap that goes lets its shadows go");
        assert_eq!((Arc::strong_count(&x), Arc::strong_count(&y)), (1, 1));
    }

    #[cfg(winmac_dxc_metal)]
    const TYPED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-typed.dxil"));

    /// Typed buffer views as texture buffers (`typed_view`): typed-test.hlsl
    /// reads 16 RGBA8 unorm texels through a typed SRV made from a view
    /// description and writes 3i + 1 through an R32 uint typed UAV, every
    /// value checked.
    #[cfg(winmac_dxc_metal)]
    #[test]
    fn typed_buffer_views_read_and_write_in_their_format() {
        use winmac_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "typed_buffer_views_read_and_write_in_their_format";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(TYPED, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("WINMAC_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, uav, out, heap) = (alloc(), alloc(), alloc(), alloc());
        for at in [data, uav, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            // Title buffers, so naming them leaves no window over memory
            // other tests take after (`pages::name_holding`).
            pages::name_buffer(at, 1 << 16);
        }
        // Texel k (from element 4, so 16 bytes in): bytes (k, 2k, 3k, 255).
        for k in 0..64u64 {
            // SAFETY: inside `data`.
            unsafe { ((data + (4 + k) * 4) as *mut [u8; 4]).write([k as u8, 2 * k as u8, 3 * k as u8, 255]) };
        }
        // An RGBA8_UNORM SRV of 64 elements from element 4; an R32_UINT UAV of 64.
        let mut srv = [0u32; 10];
        (srv[0], srv[1], srv[4], srv[6]) = (28, 1, 4, 64);
        let mut uav_desc = [0u32; 10];
        (uav_desc[0], uav_desc[1], uav_desc[4]) = (42, 1, 64);
        let entries = [
            Entry::default(),
            buffer_view(data, 1 << 16, Some(&srv), false, &mut SlotMeta::default()),
            buffer_view(uav, 1 << 16, Some(&uav_desc), true, &mut SlotMeta::default()),
            buffer(out, 1 << 16, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "texture buffers made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        assert_eq!(m.errors(), 0);
        // SAFETY: the outputs' first words; the GPU is done.
        let (floats, words) = unsafe { (std::slice::from_raw_parts(out as *const f32, 64), std::slice::from_raw_parts(uav as *const u32, 16)) };
        for k in 0..16 {
            let want = [k as f32 / 255.0, 2.0 * k as f32 / 255.0, 3.0 * k as f32 / 255.0, 1.0];
            for (j, w) in want.iter().enumerate() {
                assert!((floats[k * 4 + j] - w).abs() < 1e-3, "texel {k} channel {j}: {} for {w}", floats[k * 4 + j]);
            }
            assert_eq!(words[k], 3 * k as u32 + 1, "element {k} written in its format");
        }
        for at in [data, uav, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, uav, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_placed_buffer_view_is_the_range_of_its_memory() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED a_placed_buffer_view_is_the_range_of_its_memory: no Metal bridge");
            return;
        }
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        // A buffer of 64 KiB; a raw SRV of 0x20 elements from element 0x10.
        let mut resource = [0u32; 14];
        resource[0] = 1;
        resource[4] = 1 << 16;
        let mut desc = [0u32; 16];
        desc[0] = 39;
        desc[1] = 1;
        desc[4] = 0x10;
        desc[6] = 0x20;
        desc[8] = 1;
        desc[10] = at as u32;
        desc[11] = (at >> 32) as u32;
        let e = entry(&View::Placed(false, resource, desc), false, &mut SlotMeta::default());
        let base = crate::metal::memory::translate(at, 1).expect("wrapped").gpu;
        assert_eq!((e.gpu, e.metadata), (base + 0x40, 0x80));
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[cfg(winmac_dxc_metal)]
    const BOUNDS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-bounds.dxil"));

    /// D3D12 reads 0 past a view's end and drops writes there, and titles
    /// count on it; through Metal, where the entry's length is all that
    /// bounds a raw view, such accesses must not fault the GPU either:
    /// bounds-test.hlsl, reading and writing 16 MiB past 256-byte views.
    #[cfg(winmac_dxc_metal)]
    #[test]
    fn accesses_past_a_views_end_read_zero_and_do_not_fault() {
        use winmac_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "accesses_past_a_views_end_read_zero_and_do_not_fault";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(BOUNDS, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("WINMAC_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, out, heap) = (alloc(), alloc(), alloc());
        for at in [data, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            // As title buffers (see the typed test).
            pages::name_buffer(at, 1 << 16);
        }
        // SAFETY: inside `data`.
        unsafe { std::slice::from_raw_parts_mut(data as *mut u32, 1 << 14) }.fill(0x1234_5678);
        // An R32_UINT typed SRV of 64 elements.
        let mut typed = [0u32; 10];
        (typed[0], typed[1], typed[6]) = (42, 1, 64);
        let entries = [
            Entry::default(),
            buffer(data, 256, &mut SlotMeta::default()),
            buffer_view(data, 256, Some(&typed), false, &mut SlotMeta::default()),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[2].view != 0, "a texture buffer: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let past = 16u32 << 20;
        let arguments: Vec<u8> = [1u32, 2, 3, past].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
        let errors = m.errors();
        // SAFETY: the output's first words; the GPU is done.
        let got = unsafe { std::slice::from_raw_parts(out as *const u32, 32) }.to_vec();
        for at in [data, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert_eq!(errors, 0, "an access past a view's end faulted the GPU");
        assert!(got.iter().all(|&w| w == 0), "reads past the end give 0: {got:x?}");
    }

    #[test]
    fn null_views_name_a_texture_of_their_type_and_kind() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED null_views_name_a_texture_of_their_type_and_kind: no Metal bridge");
            return;
        }
        // A null 2D R32_UINT SRV, a 3D RGBA16F one, a cube, a 2D array UAV.
        let srv = |dxgi: u32, dimension: u32| {
            let mut d = [0u32; 10];
            (d[0], d[1]) = (dxgi, dimension);
            d
        };
        let views = [srv(42, 4), srv(10, 8), srv(28, 9), srv(28, 5)];
        assert_eq!(null_view(Some(&srv(42, 2)), false).view, null_view(Some(&srv(42, 4)), false).view, "a null 1D view is a 2D one");
        let ids: Vec<u64> = views.iter().map(|d| null_view(Some(d), false).view).collect();
        assert!(ids.iter().all(|&id| id != 0), "every null view names a texture: {ids:x?}");
        let mut distinct = ids.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), ids.len(), "one per type and kind");
        assert_eq!(null_view(Some(&srv(42, 4)), true).view, ids[0], "made once");
        // A null typed buffer view: no range, a texture buffer.
        let b = null_view(Some(&srv(42, 1)), false);
        assert_eq!((b.gpu, b.metadata), (0, 0));
        assert_ne!(b.view, 0);
    }

    #[cfg(winmac_dxc_metal)]
    const OOB_WRITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-oob-write.dxil"));

    /// D3D12 drops writes past a view's end; through Metal they must not
    /// fault or hang the GPU either: oob-write-test.hlsl stores 64K
    /// elements past a typed buffer view of 64 and a null 3D texture.
    #[cfg(winmac_dxc_metal)]
    #[test]
    fn writes_past_a_views_end_do_not_fault() {
        use winmac_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "writes_past_a_views_end_do_not_fault";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(OOB_WRITE, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("WINMAC_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (data, out, heap) = (alloc(), alloc(), alloc());
        for at in [data, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            pages::name_buffer(at, 1 << 16);
        }
        // An R32_UINT typed UAV of 64 elements; a null 3D UAV.
        let mut typed = [0u32; 10];
        (typed[0], typed[1], typed[4]) = (42, 1, 64);
        let mut volume = [0u32; 10];
        (volume[0], volume[1]) = (2, 8);
        let entries = [
            Entry::default(),
            buffer_view(data, 256, Some(&typed), true, &mut SlotMeta::default()),
            null_view(Some(&volume), true),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "views made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 1 << 16].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        let finished = m.wait(serial, std::time::Duration::from_secs(10)) >= serial;
        let errors = m.errors();
        // SAFETY: the output's first words, once the GPU is done.
        let done = unsafe { std::slice::from_raw_parts(out as *const u32, 16) }.to_vec();
        for at in [data, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [data, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert!(finished, "the GPU did not finish");
        assert_eq!(errors, 0, "writes past a view's end faulted the GPU");
        assert!(done.iter().all(|&w| w == 1), "the shader ran to its end: {done:?}");
    }

    #[cfg(winmac_dxc_metal)]
    const KIND: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metal-kind.dxil"));

    /// The title's shaders read integer-format typed views as floats (a
    /// typed multiply over R16G16B16A16_UINT views hung the GPU in the
    /// world): kind-test.hlsl must run to its end through Metal.
    #[cfg(winmac_dxc_metal)]
    #[test]
    fn typed_views_read_in_another_kind_do_not_hang() {
        use winmac_shader::emit::root::{Param, ParamKind, RootLayout, Visibility, with_root_signature};
        let name = "typed_views_read_in_another_kind_do_not_hang";
        let Some(m) = crate::metal::metal() else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let layout = RootLayout {
            params: vec![Param { kind: ParamKind::Constants { dwords: 4 }, register: 0, space: 0, visibility: Visibility::All }],
            samplers: Vec::new(),
            flags: RootLayout::flags_for(true),
        };
        let container = with_root_signature(KIND, &layout.serialize()).expect("container");
        let pipeline = match m.compute_pipeline(&container) {
            Ok(p) => p,
            Err(e) if e.contains("WINMAC_MSC_LIB") => {
                println!("SKIPPED {name}: {e}");
                return;
            }
            Err(e) => panic!("pipeline: {e}"),
        };
        // SAFETY: fresh allocations of ours.
        let alloc = || unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let (a, b, out, heap) = (alloc(), alloc(), alloc(), alloc());
        for at in [a, b, out] {
            crate::metal::memory::wrap(at as usize, 1 << 16);
            pages::name_buffer(at, 1 << 16);
        }
        // R16G16B16A16_UINT UAVs of 64 elements.
        let mut d = [0u32; 10];
        (d[0], d[1], d[4]) = (12, 1, 64);
        let entries = [
            Entry::default(),
            buffer_view(a, 512, Some(&d), true, &mut SlotMeta::default()),
            buffer_view(b, 512, Some(&d), true, &mut SlotMeta::default()),
            buffer(out, 256, &mut SlotMeta::default()),
        ];
        assert!(entries[1].view != 0 && entries[2].view != 0, "views made: {entries:?}");
        // SAFETY: the heap's first four entries.
        unsafe { std::ptr::copy_nonoverlapping(entries.as_ptr(), heap as *mut Entry, 4) };
        let heap_wrap = m.wrap(heap as *const u8, 1 << 16).expect("wrap the heap");
        let arguments: Vec<u8> = [1u32, 2, 3, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = crate::metal::Stream::default();
        s.dispatch(pipeline.handle, pipeline.threads, (heap_wrap.handle, 0), &arguments, [1, 1, 1]);
        let serial = m.submit(&mut s).expect("submit");
        let finished = m.wait(serial, std::time::Duration::from_secs(10)) >= serial;
        let errors = m.errors();
        // SAFETY: the output's first words, once the GPU is done.
        let done = unsafe { std::slice::from_raw_parts(out as *const u32, 16) }.to_vec();
        for at in [a, b, out] {
            pages::buffer_released(at, 1 << 16);
            crate::metal::memory::unwrap(at as usize, 0);
        }
        m.release(heap_wrap.handle);
        m.release(pipeline.handle);
        for at in [a, b, out, heap] {
            // SAFETY: ours, no longer used.
            unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
        }
        assert!(finished, "the GPU did not finish");
        assert_eq!(errors, 0, "a typed view read in another kind faulted the GPU");
        assert!(done.iter().all(|&w| w == 1), "the shader ran to its end: {done:?}");
    }

    #[test]
    fn slots_made_from_a_wrap_are_null_once_it_goes() {
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED slots_made_from_a_wrap_are_null_once_it_goes: no Metal bridge");
            return;
        };
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let mut meta = SlotMeta::default();
        let e = buffer(at + 256, 4096, &mut meta);
        assert_ne!(e.gpu, 0, "a buffer entry");
        assert_ne!(meta.wrap_id, 0, "the wrap it came from");
        // SAFETY: inside the entries.
        unsafe { h.entries.add(3).write(e) };
        h.keys[3].store(77, Ordering::Release);
        h.slot_nulls[3].store(5, Ordering::Relaxed);
        h.slot_wraps[3].store(meta.wrap_id, Ordering::Relaxed);
        h.note_use_chunk(meta.wrap_id, 3 >> WRAP_CHUNK_SHIFT);
        let before = forgotten();
        crate::metal::memory::unwrap(at as usize, 0);
        // SAFETY: inside the entries.
        let after = unsafe { h.entries.add(3).read() };
        assert_eq!((after.gpu, after.view, after.metadata), (0, 5, 0), "the slot is null, with its stand-in");
        assert_eq!(h.keys[3].load(Ordering::Acquire), FORGOTTEN_KEY, "marked forgotten and made again when next named");
        assert!(forgotten() > before);
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn slots_noted_before_moving_a_twin_are_still_forgotten_when_its_wrap_goes() {
        // Simulates `Heap::metal()` calling `scan()` on a freshly created twin
        // before moving it into a `OnceLock`.
        if crate::metal::metal().is_none() {
            println!("SKIPPED slots_noted_before_moving_a_twin_are_still_forgotten_when_its_wrap_goes: no Metal bridge");
            return;
        }
        let cell: std::sync::OnceLock<Arc<MetalHeap>> = std::sync::OnceLock::new();
        // SAFETY: a fresh allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        crate::metal::memory::wrap(at as usize, 1 << 16);
        let placed = cell.get_or_init(|| {
            let Some(h) = MetalHeap::new(false, 8) else {
                panic!("Metal bridge required");
            };
            let mut meta = SlotMeta::default();
            let e = buffer(at + 128, 1024, &mut meta);
            assert_ne!(e.gpu, 0);
            assert_ne!(meta.wrap_id, 0);
            // SAFETY: inside the entries.
            unsafe { h.entries.add(2).write(e) };
            h.keys[2].store(99, Ordering::Release);
            h.slot_nulls[2].store(7, Ordering::Relaxed);
            h.slot_wraps[2].store(meta.wrap_id, Ordering::Relaxed);
            h.note_use_chunk(meta.wrap_id, 2 >> WRAP_CHUNK_SHIFT);
            h
        });
        let before = unsafe { placed.entries.add(2).read() };
        assert_ne!(before.gpu, 0, "live entry found before unwrap");
        crate::metal::memory::unwrap(at as usize, 0);
        let after = unsafe { placed.entries.add(2).read() };
        assert_eq!((after.gpu, after.view, after.metadata), (0, 7, 0), "slot forgotten after moving twin");
        // SAFETY: ours, no longer used.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn unwritten_slots_name_a_null_texture_or_sampler_not_id_0() {
        let Some(views) = MetalHeap::new(false, 16) else {
            println!("SKIPPED unwritten_slots_name_a_null_texture_or_sampler_not_id_0: no Metal bridge");
            return;
        };
        let samplers = MetalHeap::new(true, 16).expect("a sampler heap twin");
        // A title slot never written, and an index past the title's slots.
        for i in [3usize, 100_000] {
            // SAFETY: inside the entries.
            let (v, s) = unsafe { (views.entries.add(i).read(), samplers.entries.add(i.min(1000)).read()) };
            assert_ne!(v.view, 0, "view slot {i}: a null texture");
            assert_ne!(s.gpu, 0, "sampler slot {i}: a sampler");
        }
    }

    #[test]
    fn a_view_heap_twin_covers_every_index_shaders_may_take() {
        use winmac_shader::emit::{HEAP_SAMPLERS, HEAP_VIEWS, NULL_BUFFER_VIEW};
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED a_view_heap_twin_covers_every_index_shaders_may_take: no Metal bridge");
            return;
        };
        assert!(h.bytes >= HEAP_VIEWS as usize * size_of::<Entry>(), "{} bytes", h.bytes);
        let strides = h.strides.as_ref().expect("the view-stride table");
        // SAFETY: inside the table, a dword per entry.
        let stride = |i: usize| unsafe { strides.at.cast::<u32>().add(i).read() };
        assert_eq!(stride(0), 0, "an empty title slot");
        assert_eq!(stride(8), 4, "the first pair: a raw view");
        assert_eq!(stride(NULL_BUFFER_VIEW as usize), 0);
        for i in [NULL_BUFFER_VIEW - 1, NULL_BUFFER_VIEW] {
            // SAFETY: inside the entries.
            let e = unsafe { h.entries.add(i as usize).read() };
            assert_eq!((e.gpu, e.metadata), (0, 0), "the null raw views");
            assert_ne!(e.view, 0, "a stand-in texture buffer for typed accesses");
        }
        let samplers = MetalHeap::new(true, 4).expect("a sampler heap twin");
        assert!(samplers.bytes >= HEAP_SAMPLERS as usize * size_of::<Entry>());
    }

    #[test]
    fn buffer_views_take_their_ranges_from_their_descriptions() {
        // A raw SRV: R32_TYPELESS, buffer, mapping, pad, first 16, 64 elements, stride 0, flags RAW.
        let raw = [39, 1, 0x1688, 0, 16, 0, 64, 0, 1, 0];
        assert_eq!(buffer_range(&raw, false, 4096), (64, 256));
        // A structured UAV: unknown format, buffer, first 2, 10 elements of 48 bytes.
        let structured = [0, 1, 2, 0, 10, 48, 0, 0, 0, 0];
        assert_eq!(buffer_range(&structured, true, 4096), (96, 480));
        // A typed SRV of RGBA32F: 16 bytes an element; clipped to the buffer.
        let typed = [2, 1, 0x1688, 0, 4, 0, 1000, 0, 0, 0];
        assert_eq!(buffer_range(&typed, false, 1024), (64, 960));
    }

    #[test]
    fn recent_samplers_compare_all_words_and_wrap() {
        let mut cache = RecentSamplers::default();
        let mut key = [0; 13];
        assert_eq!(cache.get(&key), None);
        cache.insert(key, 42);
        for i in 0..key.len() {
            key[i] = 1;
            assert_eq!(cache.get(&key), None);
            key[i] = 0;
        }
        for i in 1..=16 {
            key[12] = i;
            cache.insert(key, u64::from(i));
        }
        assert_eq!(cache.get(&[0; 13]), None);
        assert_eq!(cache.get(&key), Some(16));
    }

    #[test]
    fn sampler_bias_stays_with_each_entry_across_threads() {
        if crate::metal::metal().is_none() {
            println!("SKIPPED sampler bias: no Metal bridge");
            return;
        }
        let mut words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0, 13.0f32.to_bits()];
        let plain = sampler_entry(words);
        assert_ne!(plain.gpu, 0);
        words[4] = (-0.75f32).to_bits();
        let biased = sampler_entry(words);
        assert_eq!(biased, Entry { metadata: u64::from(words[4]), ..plain });
        assert_eq!(std::thread::spawn(move || sampler_entry(words)).join().unwrap(), biased);
        assert_eq!(plain.metadata, 0);
    }

    #[test]
    #[ignore = "manual Metal sampler lookup benchmark"]
    fn sampler_lookup_benchmark() {
        if std::env::var_os("WINMAC_BENCH_SAMPLERS").is_none() {
            return;
        }
        let keys: [SamplerKey; 8] = std::array::from_fn(|i| {
            [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0, ((i + 1) as f32).to_bits()]
        });
        for key in keys {
            assert_ne!(sampler_entry(key).gpu, 0);
        }
        for workers in [1, 4] {
            for local in [false, true, false, true] {
                let start = std::time::Instant::now();
                std::thread::scope(|scope| {
                    for _ in 0..workers {
                        scope.spawn(|| {
                            for i in 0..100_000 {
                                let key = std::hint::black_box(keys[i % keys.len()]);
                                let id = if local { sampler_entry(key).gpu } else { shared_sampler_id(key).unwrap() };
                                std::hint::black_box(id);
                            }
                        });
                    }
                });
                println!("workers={workers} local={local} elapsed={:?}", start.elapsed());
            }
        }
    }

    #[test]
    fn d3d12_samplers_become_metal_samplers() {
        // Linear everything, wrap, LOD 0..13.
        let s = sampler_args(&[0x15, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 13.0f32.to_bits()]);
        assert_eq!((s.min, s.mag, s.mip, s.u), (1, 1, 2, 2));
        // Point, clamp; comparison less-equal; opaque white border.
        let c = sampler_args(&[0x80, 3, 4, 3, 0, 1, 4, 1.0f32.to_bits(), 1.0f32.to_bits(), 1.0f32.to_bits(), 1.0f32.to_bits(), 0, 0]);
        assert_eq!((c.min, c.mag, c.mip, c.u, c.v, c.compare, c.border), (0, 0, 1, 0, 5, 3, 2));
        // Anisotropic.
        let a = sampler_args(&[0x55, 1, 1, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!((a.min, a.mag, a.anisotropy), (1, 1, 8));
    }
    #[test]
    fn late_entries_are_written_by_the_gpu_and_hold_later_ones_back() {
        let name = "late_entries_are_written_by_the_gpu_and_hold_later_ones_back";
        let (Some(m), Some(h)) = (crate::metal::metal(), MetalHeap::new(false, 8)) else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let entry = |v: u64| Entry { gpu: v, view: v + 1, metadata: v + 2 };
        // SAFETY: inside the entries.
        let read = |i: usize| unsafe { h.entries.add(i).read() };
        let late = || h.late_bits[0].load(Ordering::Acquire) & (1 << 5) != 0;
        h.set(5, entry(10), false, None);
        assert_eq!(read(5), entry(10), "written at once");
        h.set(5, entry(20), true, None);
        assert_eq!(read(5), entry(10), "work submitted before reads the old entry");
        h.set(5, entry(30), false, None);
        assert_eq!(read(5), entry(10), "a later entry waits behind the late one");
        h.set(6, entry(40), false, None);
        assert_eq!(read(6), entry(40), "other slots are written at once");
        let mut stream = crate::metal::Stream::default();
        if let Some(staging) = take_late(&mut stream) {
            let serial = m.submit(&mut stream).expect("submitted");
            assert!(m.wait(serial, std::time::Duration::from_secs(5)) >= serial, "the GPU did not finish");
            drop(staging);
        }
        // Another test's submission may have taken them: it writes them too.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (read(5) != entry(30) || late()) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(read(5), entry(30), "the GPU wrote the slot's last entry");
        assert!(!late(), "and the slot takes entries at once again");
        h.set(5, entry(50), false, None);
        assert_eq!(read(5), entry(50));
    }

    #[test]
    fn a_heap_that_goes_drops_its_late_entries() {
        let name = "a_heap_that_goes_drops_its_late_entries";
        let Some(h) = MetalHeap::new(false, 8) else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let at = Arc::as_ptr(&h) as usize;
        h.set(2, Entry::default(), true, None);
        drop(h);
        let late = LATE.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!late.iter().any(|e| e.0 == at), "no entry is left for a heap made at its address");
    }

    #[test]
    fn wrap_gone_batch_returns_false_when_unused() {
        let (views, deferred, forgotten) = wrap_gone_batch(&[], ForgetMode::DeferUntilComplete);
        assert!(views.is_empty() && deferred.is_empty() && !forgotten);
        let (views, deferred, forgotten) =
            wrap_gone_batch(&[u64::MAX - 101, u64::MAX - 102, u64::MAX - 101], ForgetMode::DeferUntilComplete);
        assert!(views.is_empty() && deferred.is_empty() && !forgotten);
    }

    #[test]
    fn deferred_forget_routes_remirror_through_gpu_k_copy_until_finished() {
        let name = "deferred_forget_routes_remirror_through_gpu_k_copy_until_finished";
        let (Some(m), Some(heap)) = (crate::metal::metal(), MetalHeap::new(false, 16)) else {
            println!("SKIPPED {name}: no Metal bridge");
            return;
        };
        let slot_a = 6u32;
        let slot_b = 7u32;
        let wrap_a = 0xDEAD_BEEF_0001u64;
        let wrap_b = 0xDEAD_BEEF_0002u64;
        let stand = stand_in(0).unwrap_or(0);
        let e1 = Entry { gpu: 0x1000_0000, view: stand, metadata: 4096 };
        let e2 = Entry { gpu: 0x2000_0000, view: stand, metadata: 8192 };
        let addr1 = [1u32, 2, 3, 4];
        let addr2 = [5u32, 6, 7, 8];
        let stride1 = 16u32;
        let stride2 = 32u32;

        for &(slot, wid) in &[(slot_a, wrap_a), (slot_b, wrap_b)] {
            heap.set_slot(slot, e1, Some((addr1, stride1)), false, None);
            heap.keys[slot as usize].store(0x7000_0000 + u64::from(slot), Ordering::Release);
            heap.slot_wraps[slot as usize].store(wid, Ordering::Release);
            heap.slot_nulls[slot as usize].store(stand, Ordering::Relaxed);
            heap.note_use_chunk(wid, slot >> WRAP_CHUNK_SHIFT);
        }

        let (_, deferred, forgotten) = wrap_gone_batch(&[wrap_a, wrap_b], ForgetMode::DeferUntilComplete);
        assert!(forgotten);
        assert!(!deferred.is_empty());
        assert_eq!(heap.keys[slot_a as usize].load(Ordering::Acquire), FORGOTTEN_KEY);
        assert_eq!(heap.keys[slot_b as usize].load(Ordering::Acquire), FORGOTTEN_KEY);
        assert_ne!(heap.deferred_forget_bits[0].load(Ordering::Acquire) & (1u64 << slot_a), 0);
        assert_ne!(heap.deferred_forget_bits[0].load(Ordering::Acquire) & (1u64 << slot_b), 0);
        // Live GPU entries, addresses, and strides remain intact on CPU.
        assert_eq!(unsafe { heap.entries.add(slot_a as usize).read() }, e1);
        assert_eq!(unsafe { heap.entries.add(slot_b as usize).read() }, e1);
        if let Some((_, addresses, _)) = &heap.memory {
            assert_eq!(unsafe { addresses.at.cast::<[u32; 4]>().add(slot_a as usize).read() }, addr1);
        }
        if let Some(strides) = &heap.strides {
            assert_eq!(unsafe { strides.at.cast::<u32>().add(slot_a as usize).read() }, stride1);
        }

        // Re-mirror slot_a before finish_forgotten_slots runs: must route through GPU K_COPY.
        heap.set_slot(slot_a, e2, Some((addr2, stride2)), false, None);
        heap.keys[slot_a as usize].store(0x7000_0099, Ordering::Release);
        assert!(has_late(), "re-mirror of deferred-forgotten slot must mark HAS_LATE");
        assert_eq!(unsafe { heap.entries.add(slot_a as usize).read() }, e1, "CPU must not overwrite live slot_a entry");
        if let Some((_, addresses, _)) = &heap.memory {
            assert_eq!(unsafe { addresses.at.cast::<[u32; 4]>().add(slot_a as usize).read() }, addr1);
        }
        if let Some(strides) = &heap.strides {
            assert_eq!(unsafe { strides.at.cast::<u32>().add(slot_a as usize).read() }, stride1);
        }

        let errs0 = m.errors();
        let mut s = crate::metal::Stream::default();
        if let Some(st) = take_late(&mut s) {
            let ser = m.submit(&mut s).expect("submit deferred-forget GPU patch");
            assert!(m.wait(ser, std::time::Duration::from_secs(5)) >= ser, "GPU patch timed out");
            assert_eq!(m.errors(), errs0, "Metal error on deferred-forget GPU patch");
            drop(st);
        }
        assert_eq!(unsafe { heap.entries.add(slot_a as usize).read() }, e2, "GPU K_COPY must land e2 into slot_a");
        if let Some((_, addresses, _)) = &heap.memory {
            assert_eq!(unsafe { addresses.at.cast::<[u32; 4]>().add(slot_a as usize).read() }, addr2);
        }
        if let Some(strides) = &heap.strides {
            assert_eq!(unsafe { strides.at.cast::<u32>().add(slot_a as usize).read() }, stride2);
        }

        finish_forgotten_slots(deferred);
        assert_eq!(heap.deferred_forget_bits[0].load(Ordering::Acquire) & (1u64 << slot_a), 0);
        assert_eq!(heap.deferred_forget_bits[0].load(Ordering::Acquire) & (1u64 << slot_b), 0);
        assert_eq!(unsafe { heap.entries.add(slot_a as usize).read() }, e2, "finish_forgotten_slots must preserve re-mirrored slot_a");
        assert_eq!(
            unsafe { heap.entries.add(slot_b as usize).read() },
            Entry { view: stand, ..Entry::default() },
            "finish_forgotten_slots must zero un-remirrored slot_b"
        );
        if let Some((_, addresses, _)) = &heap.memory {
            assert_eq!(unsafe { addresses.at.cast::<[u32; 4]>().add(slot_b as usize).read() }, [0; 4]);
        }
        if let Some(strides) = &heap.strides {
            assert_eq!(unsafe { strides.at.cast::<u32>().add(slot_b as usize).read() }, 0);
        }
    }

    #[test]
    fn evict_unused_typed_keeps_referenced_and_recent_views() {
        let wrap_id = u64::MAX - 99;
        let held = Arc::new(TypedView {
            handle: 0,
            resource_id: 101,
            last_used: AtomicU64::new(10),
        });
        let recent = Arc::new(TypedView {
            handle: 0,
            resource_id: 102,
            last_used: AtomicU64::new(50),
        });
        let cold = Arc::new(TypedView {
            handle: 0,
            resource_id: 103,
            last_used: AtomicU64::new(10),
        });
        let held_ref = Arc::clone(&held);
        let k_held = (1, 0, 16, 70);
        let k_recent = (1, 64, 16, 70);
        let k_cold = (1, 128, 16, 70);
        {
            let mut guard = typed_shard(wrap_id).write().unwrap();
            let by_wrap = guard.get_or_insert_with(HashMap::new).entry(wrap_id).or_default();
            by_wrap.insert(k_held, held);
            by_wrap.insert(k_recent, recent);
            by_wrap.insert(k_cold, cold);
        }

        // At frame 80: `cold` (age 70, unreferenced) is evicted; `held` (strong_count 2)
        // and `recent` (age 30) stay.
        evict_unused_typed(80);
        {
            let guard = typed_shard(wrap_id).read().unwrap();
            let by_wrap = guard.as_ref().unwrap().get(&wrap_id).unwrap();
            assert!(by_wrap.contains_key(&k_held));
            assert!(by_wrap.contains_key(&k_recent));
            assert!(!by_wrap.contains_key(&k_cold));
        }

        // Drop the external reference and advance past `TYPED_IDLE_FRAMES`:
        // both remaining views evict and the empty `wrap_id` map is pruned.
        drop(held_ref);
        evict_unused_typed(120);
        let guard = typed_shard(wrap_id).read().unwrap();
        assert!(guard.as_ref().is_none_or(|m| !m.contains_key(&wrap_id)));
    }

    #[test]
    fn rtas_srv_entry_records_structure_location_without_caching() {
        let mut desc = [0u32; 10];
        desc[1] = 11; // D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE
        desc[4] = 0x1234_5678;
        desc[5] = 0x0000_0001;
        let view = View::Shader(0, Some(desc));
        let mut meta = SlotMeta::default();
        let e = entry(&view, false, &mut meta);
        assert_eq!(meta.structure, Some(0x0000_0001_1234_5678));
        assert!(!meta.cache_sampler);
        assert!(meta.cache_owner.is_none());
        assert_eq!(e.view, 0);
        assert_eq!(e.metadata, 0);

        let mut null_desc = [0u32; 10];
        null_desc[1] = 11;
        let null_rtas = View::Shader(0, Some(null_desc));
        let mut null_meta = SlotMeta::default();
        let ne = entry(&null_rtas, false, &mut null_meta);
        assert_eq!(null_meta.structure, Some(0));
        assert!(!null_meta.cache_sampler);
        assert_eq!(ne.view, 0);
        assert_eq!(ne.metadata, 0);
    }

    #[test]
    fn rtas_late_update_does_not_clobber_recycled_slot() {
        let Some(m) = crate::metal::metal() else { return };
        let Some(heap) = MetalHeap::new(false, 16) else { return };
        let slot = 3u32;
        let rtas_entry = Entry { gpu: 0xDEAD_0000, view: 0, metadata: 0 };
        let tex_entry = Entry { gpu: 0x1111_2222, view: 0x3333_4444, metadata: 0x5555_6666 };
        let words = [0x100u32, 0, 0, 0];
        let stride = 16u32;

        // Simulate an RTAS refresh queuing a late GPU K_COPY for `slot`.
        heap.set_structure_slot(slot, Some((0x1_0000_0000, rtas_entry.gpu)));
        heap.set_slot(slot, rtas_entry, None, true, None);
        assert_ne!(heap.late_bits[0].load(Ordering::Acquire) & (1u64 << slot), 0);

        // Recycle the slot on CPU before the RTAS K_COPY executes: must route through LATE.
        heap.set_structure_slot(slot, None);
        heap.set_slot(slot, tex_entry, Some((words, stride)), false, None);
        assert!(!heap.has_structures());

        let errs0 = m.errors();
        let mut s = crate::metal::Stream::default();
        if let Some(st) = take_late(&mut s) {
            let ser = m.submit(&mut s).expect("submit late RTAS overwrite test");
            assert!(m.wait(ser, std::time::Duration::from_secs(5)) >= ser, "GPU patch timed out");
            assert_eq!(m.errors(), errs0, "Metal error on late RTAS overwrite test");
            drop(st);
        }
        assert_eq!(unsafe { heap.entries.add(slot as usize).read() }, tex_entry);
    }
}
