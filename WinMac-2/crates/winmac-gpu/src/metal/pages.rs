//! mac: the title-memory page table on Metal (`WINMAC_GPU=metal`), to the
//! contract of `winmac_shader::emit` ("Title memory"): per 64 KiB page
//! below 2^40, the resource-heap index of a pair of raw views (SRV, then
//! UAV) of the memory holding the page, and the low dword of that memory's
//! title address; level 1 names a block of pages per 256 MiB region.
//!
//! On Metal the memory holding a page is title memory itself, through its
//! wrap (`super::memory`): the GPU reads and writes it with no copy, so
//! nothing is brought up to date before a submission or copied back after
//! one, and the written-pages bitmap shaders mark is scratch nobody reads
//! ([`bitmap`]). Each wrap has an id; each view heap's twin keeps a pair of
//! entries per id after the title's slots (`first + 2 id`, both the wrap's
//! GPU address and length) and the null pair after them, and has a table
//! ([`Table`]) naming them. Which wrap holds each page changes as wraps
//! come and go ([`added`], [`unmap`], under the wraps' lock), and every
//! table is written in place then: a page's entry changes only where memory
//! was committed or released, which no GPU work in flight reads.
//!
//! A page is named only where a title buffer draws and dispatches use
//! covers it (one with a view in a heap, a root view, a root address read
//! as user data), or a window made for such an address outside buffers
//! ([`name_holding`]): the memory the D3D12 path makes copies of
//! (`crate::shadow`, on first use). Other memory reads 0 and takes no
//! writes, as there. Naming whole commits, then every buffer, would let
//! shaders following stale or garbage pointers overwrite the title's own data.
//!
//! shortcut: a page two wraps share is the one's that holds more of it, as
//! with the D3D12 path's copies; the other's part reads as missing.
//! shortcut: a named page is named whole and its view is its wrap's: a
//! buffer's 64 KiB pages are reachable, not just its bytes.
//! shortcut: at most [`IDS`] wraps and `CAPACITY` 256 MiB regions are
//! named; past that, memory reads as missing.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicU8;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use winmac_formats::pagetable::{BLOCK, CAPACITY, LEVEL1};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::Handle;
use crate::descriptor::metal::Entry;

/// Wraps a table can name.
pub(crate) const IDS: u32 = 1 << 18;
/// Entries a view heap's twin keeps after the title's slots: a pair per
/// id, then the null pair.
pub(crate) const PAIR_ENTRIES: u32 = 2 * IDS + 2;
/// A table's dwords: level 1, then the null block and `CAPACITY` more, two
/// dwords an entry.
const TABLE_DWORDS: usize = LEVEL1 + (CAPACITY + 1) * BLOCK * 2;
/// The written-pages bitmap: a bit per entry of every block.
const BITMAP_BYTES: usize = ((CAPACITY + 1) * BLOCK / 8).next_multiple_of(1 << 16);
const PAGE_SHIFT: u32 = 16;
const TOP: u64 = 1 << 40;

/// Memory of ours the GPU reads: committed, zeroed, wrapped.
pub(crate) struct Ours {
    pub(crate) at: *mut u8,
    handle: Handle,
    pub(crate) gpu: u64,
}

// SAFETY: plain memory of ours and a retained Metal object.
unsafe impl Send for Ours {}
// SAFETY: as above.
unsafe impl Sync for Ours {}

impl Ours {
    /// The wrap's handle.
    pub(crate) fn handle(&self) -> Handle {
        self.handle
    }

    pub(crate) fn new(bytes: usize) -> Option<Ours> {
        let m = super::metal()?;
        // SAFETY: a fresh, zeroed allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        if at.is_null() {
            return None;
        }
        match m.wrap(at, bytes) {
            Some(w) => Some(Ours { at, handle: w.handle, gpu: w.gpu }),
            None => {
                // SAFETY: ours, unused.
                unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
                None
            }
        }
    }
}

impl Drop for Ours {
    // The GPU may still read it: released and freed frames on.
    fn drop(&mut self) {
        super::memory::bury(self.handle);
        super::memory::bury_memory(self.at);
    }
}

/// A view heap twin's page table: its dwords, and where the twin's pairs
/// start among its entries.
pub(crate) struct Table {
    dwords: Ours,
    entries: *mut Entry,
    first: u32,
}

// SAFETY: plain memory, written only under [`OWNERS`]' lock; the entries
// outlive the table's registration ([`forget`]).
unsafe impl Send for Table {}
// SAFETY: as above.
unsafe impl Sync for Table {}

/// The heap index of wrap `id`'s pair (its raw SRV; the UAV is next) in a
/// view heap twin whose pairs start at `first`, else of its null pair.
pub(crate) fn pair_index_of(first: u32, id: Option<u32>) -> u32 {
    match id {
        Some(id) if id < IDS => first + 2 * id,
        _ => first + 2 * IDS,
    }
}

impl Table {
    /// Where this table's pairs start in its view heap twin.
    pub(crate) fn first(&self) -> u32 {
        self.first
    }

    /// The table's GPU address (the root SRV `t0` in the memory space).
    pub(crate) fn gpu(&self) -> u64 {
        self.dwords.gpu
    }

    /// The heap index of wrap `id`'s pair (its raw SRV; the UAV is next),
    /// or of the null pair, which reads 0 and takes no writes.
    pub(crate) fn pair_index(&self, id: Option<u32>) -> u32 {
        pair_index_of(self.first, id)
    }

    fn null(&self) -> u32 {
        self.first + 2 * IDS
    }

    fn set(&self, at: usize, value: u32) {
        debug_assert!(at < TABLE_DWORDS);
        // SAFETY: inside the table.
        unsafe { self.dwords.at.cast::<u32>().add(at).write_volatile(value) };
    }

    /// Packed `(pair_index, low_va)` 64-bit page-table entry value for `owner`.
    #[inline]
    fn packed_entry(&self, owner: Option<(u32, u64)>) -> u64 {
        let (index, low) = owner.map_or((self.null(), 0), |(id, va)| (self.first + 2 * id, va as u32));
        u64::from(index) | (u64::from(low) << 32)
    }

    /// Entry `entry` (block × BLOCK + page) names wrap `id` at title
    /// address `va`, or nothing.
    fn name(&self, entry: usize, owner: Option<(u32, u64)>) {
        let dword = LEVEL1 + 2 * entry;
        debug_assert!(dword + 1 < TABLE_DWORDS && dword.is_multiple_of(2));
        let packed = self.packed_entry(owner);
        // SAFETY: `self.dwords.at` is 64 KiB page-aligned (`VirtualAlloc`), `LEVEL1` is even,
        // and `dword + 1 < TABLE_DWORDS`, so `at + dword * 4` is 8-byte aligned inside the table.
        // A single 64-bit atomic store prevents concurrent GPU readers from observing a torn
        // `(pair_index, low_va)` pair.
        unsafe {
            (&*(self.dwords.at.cast::<u32>().add(dword) as *const AtomicU64)).store(packed, Ordering::Release);
        }
    }

    /// Id `id`'s pair: `len` bytes at GPU address `gpu` (0: null).
    fn pair(&self, id: u32, gpu: u64, len: u64) {
        let view = crate::descriptor::metal::stand_in_default();
        let e = if gpu == 0 {
            Entry { gpu: 0, view, metadata: 0 }
        } else {
            Entry { gpu, view, metadata: len.min(u64::from(u32::MAX)) }
        };
        // SAFETY: the twin keeps PAIR_ENTRIES entries from `first`.
        unsafe {
            crate::descriptor::metal::write_entry(self.entries.add((self.first + 2 * id) as usize), e);
            crate::descriptor::metal::write_entry(self.entries.add((self.first + 2 * id + 1) as usize), e);
        }
    }
}

/// A wrap the tables name.
#[derive(Clone, Copy)]
struct Named {
    va: u64,
    gpu: u64,
    len: u64,
    /// True once at least one page owned by this wrap was exposed in a page table.
    exposed: bool,
    /// True once this wrap has been retired by a deferred unmap while in-flight
    /// GPU work may still index its pair slot or read its pages from `Table::dwords`.
    retired: bool,
    /// True for an owned canonical multi-wrap span whose page-table publication
    /// on live tables is deferred through GPU-ordered `K_COPY` patches.
    owned_span: bool,
    /// mac: the wrap's buffer while it is not resident
    /// (`super::memory::lazy_residency`): made so when a page of it is
    /// exposed, the moment a shader can reach it by an address it computes.
    lazy: Option<Handle>,
}

impl Named {
    /// A page of this wrap is named in the page tables.
    fn expose(&mut self) {
        self.exposed = true;
        if let Some(handle) = self.lazy.take() {
            super::memory::section_pages_used(handle, self.gpu, self.len as usize);
            super::memory::resident_now(handle, 1);
        }
    }
}

/// One block's pages past the null block: who holds each, and how many
/// buffers and windows cover it.
struct Block {
    /// 0 none, else (wrap id + 1) | the bytes of the page it holds << 32.
    owner: Box<[u64]>,
    covered: Box<[u32]>,
}

/// Which wrap holds each page, the same for every table.
struct Owners {
    /// The block of each 256 MiB region (0: none).
    level1: Vec<u32>,
    blocks: Vec<Block>,
    /// Windows made for root addresses outside buffers, by start.
    windows: std::collections::BTreeSet<u64>,
    /// Title buffers named, by (start, length).
    named: std::collections::BTreeSet<(u64, u64)>,
    /// Wraps by id, and the ids free (FIFO so a freshly unmapped id is not
    /// reused immediately).
    ids: Vec<Option<Named>>,
    free: std::collections::VecDeque<u32>,
    tables: Vec<Weak<Table>>,
    /// Page-table entries whose GPU `Table.dwords` update is deferred to the
    /// next GPU-ordered `K_COPY` patch pass (`WINMAC_METAL_GPU_PAGE_PATCH`).
    gpu_patches: std::collections::BTreeSet<usize>,
    /// Per-entry count of emitted-but-not-yet-completed GPU `K_COPY` patches.
    inflight_entries: std::collections::BTreeMap<usize, u32>,
    /// Retired wrap ids whose submission token completed while at least one
    /// page in their VA range still had a queued or in-flight `K_COPY` patch;
    /// their pair slots stay live and unrecycled until every watched entry
    /// leaves both `gpu_patches` and `inflight_entries`.
    retired_pairs_waiting: Vec<(u32, Vec<usize>)>,
}

#[cfg(test)]
static GPU_PAGE_PATCH_TEST_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// `WINMAC_METAL_GPU_PAGE_PATCH` (on by default; set `=0` to disable):
/// apply page-table entry updates over retired in-flight wraps and owned-span
/// takeovers via GPU-ordered 8-byte `K_COPY` blits instead of overwriting
/// live GPU page tables on the CPU.
pub(crate) fn gpu_page_patch_enabled() -> bool {
    #[cfg(test)]
    match GPU_PAGE_PATCH_TEST_OVERRIDE.load(Ordering::Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("WINMAC_METAL_GPU_PAGE_PATCH").is_none_or(|v| v != "0");
        if !on {
            tracing::info!("WINMAC_METAL_GPU_PAGE_PATCH=0: disabled GPU-ordered page-table K_COPY patching");
        }
        on
    })
}

static HAS_GPU_PAGE_PATCHES: AtomicBool = AtomicBool::new(false);
static GPU_PAGE_PATCH_ENTRIES: AtomicU64 = AtomicU64::new(0);
static GPU_PAGE_PATCH_BATCHES: AtomicU64 = AtomicU64::new(0);

/// Lock-free check whether any page-table entries have pending GPU-ordered patches.
#[inline]
pub(crate) fn has_pending_gpu_patches() -> bool {
    HAS_GPU_PAGE_PATCHES.load(Ordering::Acquire)
}

/// Returns and resets `(entries_patched, batches_emitted)` since the last call.
pub(crate) fn take_gpu_page_patch_stats() -> (u64, u64) {
    (
        GPU_PAGE_PATCH_ENTRIES.swap(0, Ordering::Relaxed),
        GPU_PAGE_PATCH_BATCHES.swap(0, Ordering::Relaxed),
    )
}

/// Lock-free reverse map from 1-based block index to 256 MiB region index,
/// so [`drain_bitmap`] can convert set bits to title addresses without locking
/// [`OWNERS`].
static BLOCK_REGION: [AtomicU16; CAPACITY + 1] = [const { AtomicU16::new(0) }; CAPACITY + 1];
static BLOCK_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Lock-free 2 MiB bitset of covered 64 KiB pages below `TOP` (`1 << 24` pages),
/// updated under [`OWNERS`] in `Owners::cover` so `name_holding` skips locking
/// `OWNERS` for already-covered pages (called on every mirrored buffer view).
const COVERED_WORDS: usize = (1 << 24) / 64;
static COVERED: OnceLock<Box<[AtomicU64]>> = OnceLock::new();

fn covered_bits() -> &'static [AtomicU64] {
    COVERED.get_or_init(|| (0..COVERED_WORDS).map(|_| AtomicU64::new(0)).collect())
}

#[inline]
fn is_page_covered(address: u64) -> bool {
    let page = (address >> PAGE_SHIFT) as usize;
    let Some(bits) = COVERED.get() else { return false };
    (bits[page >> 6].load(Ordering::Acquire) & (1u64 << (page & 63))) != 0
}

static OWNERS: Mutex<Owners> = Mutex::new(Owners {
    level1: Vec::new(),
    blocks: Vec::new(),
    windows: std::collections::BTreeSet::new(),
    named: std::collections::BTreeSet::new(),
    ids: Vec::new(),
    free: std::collections::VecDeque::new(),
    tables: Vec::new(),
    gpu_patches: std::collections::BTreeSet::new(),
    inflight_entries: std::collections::BTreeMap::new(),
    retired_pairs_waiting: Vec::new(),
});

/// The bytes of a window made for a root address outside buffers, as the
/// D3D12 path's (`crate::shadow`, loose windows).
const WINDOW: u64 = 4 << 20;

fn owners() -> std::sync::MutexGuard<'static, Owners> {
    let mut o = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
    if o.level1.is_empty() {
        o.level1 = vec![0; LEVEL1];
    }
    o
}

/// The pages `[va, va + len)` touches below 2^40, each with the bytes of it
/// the range holds.
fn pages(va: u64, len: u64) -> impl Iterator<Item = (u64, u32)> {
    let end = va.saturating_add(len).min(TOP);
    let (first, last) = (va >> PAGE_SHIFT, end.saturating_sub(1) >> PAGE_SHIFT);
    (first..=last).filter(move |_| va < end).map(move |page| {
        let (start, stop) = ((page << PAGE_SHIFT).max(va), ((page + 1) << PAGE_SHIFT).min(end));
        (page, (stop - start) as u32)
    })
}

impl Owners {
    fn live(&self) -> impl Iterator<Item = Arc<Table>> + '_ {
        self.tables.iter().filter_map(Weak::upgrade)
    }

    /// Page `page`'s entry (block × BLOCK + page in block), its block made
    /// if `make`.
    fn entry(&mut self, page: u64, make: bool) -> Option<usize> {
        let region = (page >> 12) as usize;
        let mut block = self.level1[region];
        if block == 0 {
            if !make {
                return None;
            }
            if self.blocks.len() >= CAPACITY {
                return None;
            }
            self.blocks.push(Block { owner: vec![0; BLOCK].into_boxed_slice(), covered: vec![0; BLOCK].into_boxed_slice() });
            block = self.blocks.len() as u32;
            BLOCK_REGION[block as usize].store(region as u16, Ordering::Release);
            BLOCK_COUNT.store(block as usize, Ordering::Release);
            self.level1[region] = block;
            for t in self.live() {
                t.set(region, block);
            }
        }
        Some(block as usize * BLOCK + (page as usize & (BLOCK - 1)))
    }

    fn owner(&self, entry: usize) -> u64 {
        self.blocks[entry / BLOCK - 1].owner[entry % BLOCK]
    }

    fn covered(&self, entry: usize) -> bool {
        self.blocks[entry / BLOCK - 1].covered[entry % BLOCK] != 0
    }

    /// Whether a buffer or window covers the page of `address`.
    #[cfg(test)]
    fn covered_at(&self, address: u64) -> bool {
        let page = address >> PAGE_SHIFT;
        let block = self.level1.get((page >> 12) as usize).copied().unwrap_or(0);
        block != 0 && self.covered(block as usize * BLOCK + (page as usize & (BLOCK - 1)))
    }

    /// What the tables name at `entry`: its live (non-retired) owner, where the page is covered.
    fn named(&self, entry: usize) -> Option<(u32, u64)> {
        let word = self.owner(entry);
        if word == 0 || !self.covered(entry) {
            return None;
        }
        let id = (word & 0xffff_ffff) as u32 - 1;
        self.ids.get(id as usize).copied().flatten().filter(|n| !n.retired).map(|n| (id, n.va))
    }

    fn own(&mut self, entry: usize, owner: Option<(u32, u32)>) {
        self.own_entry_with(entry, owner, false, gpu_page_patch_enabled());
    }

    fn own_entry_with(
        &mut self,
        entry: usize,
        owner: Option<(u32, u32)>,
        allow_retired_cpu_clear: bool,
        gpu_patch: bool,
    ) {
        let prev_word = self.owner(entry);
        let prev_id = (prev_word & 0xffff_ffff) as u32;
        let new_id = owner.map_or(0, |(id, _)| id + 1);
        let prev_retired_exposed = !allow_retired_cpu_clear
            && prev_id != 0
            && self
                .ids
                .get((prev_id - 1) as usize)
                .copied()
                .flatten()
                .is_some_and(|n| n.retired && n.exposed);
        let new_owned_span = new_id != 0
            && new_id != prev_id
            && self
                .ids
                .get((new_id - 1) as usize)
                .copied()
                .flatten()
                .is_some_and(|n| n.owned_span);
        let defer_gpu = gpu_patch
            && !self.tables.is_empty()
            && (((prev_retired_exposed || new_owned_span) && self.covered(entry))
                || self.gpu_patches.contains(&entry)
                || self.inflight_entries.contains_key(&entry));
        let word = owner.map_or(0, |(id, bytes)| u64::from(id + 1) | u64::from(bytes) << 32);
        self.blocks[entry / BLOCK - 1].owner[entry % BLOCK] = word;
        let named = self.named(entry);
        if let Some((id, _)) = named
            && let Some(Some(n)) = self.ids.get_mut(id as usize)
        {
            n.expose();
        }
        if defer_gpu {
            self.gpu_patches.insert(entry);
            HAS_GPU_PAGE_PATCHES.store(true, Ordering::Release);
            return;
        }
        for t in self.live() {
            t.name(entry, named);
        }
    }

    /// Adds `delta` to the cover of the pages `[start, start + len)` touches,
    /// naming or unnaming those it changes.
    fn cover(&mut self, start: u64, len: u64, delta: i32) {
        self.cover_with(start, len, delta, gpu_page_patch_enabled());
    }

    fn cover_with(&mut self, start: u64, len: u64, delta: i32, gpu_patch: bool) {
        for (page, _) in pages(start, len) {
            let Some(entry) = self.entry(page, delta > 0) else { continue };
            let count = &mut self.blocks[entry / BLOCK - 1].covered[entry % BLOCK];
            let before = *count != 0;
            *count = count.saturating_add_signed(delta);
            let after = *count != 0;
            if before != after {
                let bits = covered_bits();
                let p = page as usize;
                let mask = 1u64 << (p & 63);
                if after {
                    bits[p >> 6].fetch_or(mask, Ordering::Release);
                } else {
                    bits[p >> 6].fetch_and(!mask, Ordering::Release);
                }
                let named = self.named(entry);
                if let Some((id, _)) = named
                    && let Some(Some(n)) = self.ids.get_mut(id as usize)
                {
                    n.expose();
                }
                let prev_word = self.owner(entry);
                let prev_id = (prev_word & 0xffff_ffff) as u32;
                let prev_retired_exposed = before
                    && !after
                    && prev_id != 0
                    && self
                        .ids
                        .get((prev_id - 1) as usize)
                        .copied()
                        .flatten()
                        .is_some_and(|n| n.retired && n.exposed);
                let new_owned_span = !before
                    && after
                    && named.is_some_and(|(id, _)| {
                        self.ids.get(id as usize).copied().flatten().is_some_and(|n| n.owned_span)
                    });
                let defer_gpu = gpu_patch
                    && !self.tables.is_empty()
                    && (prev_retired_exposed
                        || new_owned_span
                        || self.gpu_patches.contains(&entry)
                        || self.inflight_entries.contains_key(&entry));
                if defer_gpu {
                    self.gpu_patches.insert(entry);
                    HAS_GPU_PAGE_PATCHES.store(true, Ordering::Release);
                } else {
                    for t in self.live() {
                        t.name(entry, named);
                    }
                }
            }
        }
    }

    /// Zeroes and recycles any retired wrap ids whose watched page-table entries
    /// are no longer queued in `gpu_patches` or in flight in `inflight_entries`.
    fn drain_retired_pairs_waiting(&mut self) {
        if self.retired_pairs_waiting.is_empty() {
            return;
        }
        let mut ready_ids = Vec::new();
        let mut remaining = Vec::new();
        for (id, entries) in std::mem::take(&mut self.retired_pairs_waiting) {
            let still_pending = entries
                .iter()
                .any(|e| self.gpu_patches.contains(e) || self.inflight_entries.contains_key(e));
            if still_pending {
                remaining.push((id, entries));
            } else {
                ready_ids.push(id);
            }
        }
        self.retired_pairs_waiting = remaining;
        if !ready_ids.is_empty() {
            for &id in &ready_ids {
                self.ids[id as usize] = None;
            }
            for t in self.live() {
                for &id in &ready_ids {
                    t.pair(id, 0, 0);
                }
            }
            self.free.extend(ready_ids);
        }
    }
}

/// GPU-ordered page-table patch state kept alive by `Staging` until the
/// command buffer carrying its `K_COPY` blits completes on the GPU.
pub(crate) struct PagePatchPublished {
    entries: Vec<usize>,
    _keep_tables: Vec<Arc<Table>>,
}

impl Drop for PagePatchPublished {
    fn drop(&mut self) {
        if !self.entries.is_empty() {
            let mut o = owners();
            for &e in &self.entries {
                if let Some(c) = o.inflight_entries.get_mut(&e) {
                    *c = c.saturating_sub(1);
                    if *c == 0 {
                        o.inflight_entries.remove(&e);
                    }
                }
            }
            o.drain_retired_pairs_waiting();
        }
        // `self.keep_tables` drops after `OWNERS` is unlocked.
    }
}

/// Groups sorted `entry` indices into contiguous `(start_idx, count)` runs.
fn coalesce_entry_runs(entries: &[usize]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0usize;
    while i < entries.len() {
        let mut j = i + 1;
        while j < entries.len() && entries[j] == entries[i] + (j - i) {
            j += 1;
        }
        runs.push((i, j - i));
        i = j;
    }
    runs
}

/// Emits GPU-ordered 8-byte `K_COPY` blits into each live [`Table::dwords`] for
/// all deferred page-table entry updates, keeping `OWNERS` a strict leaf lock
/// (dropped before staging allocation).
pub(crate) fn take_gpu_patches(stream: &mut super::Stream) -> Option<super::texture::Staging> {
    if !HAS_GPU_PAGE_PATCHES.load(Ordering::Acquire) {
        return None;
    }
    let (sorted_entries, resolved, live) = {
        let mut o = owners();
        HAS_GPU_PAGE_PATCHES.store(false, Ordering::Release);
        if o.gpu_patches.is_empty() {
            return None;
        }
        let entries: Vec<usize> = std::mem::take(&mut o.gpu_patches).into_iter().collect();
        let live: Vec<Arc<Table>> = o.live().collect();
        if live.is_empty() {
            o.drain_retired_pairs_waiting();
            return None;
        }
        let resolved: Vec<(usize, Option<(u32, u64)>)> = entries.iter().map(|&e| (e, o.named(e))).collect();
        for &e in &entries {
            *o.inflight_entries.entry(e).or_insert(0) += 1;
        }
        (entries, resolved, live)
    };
    let elem_size = size_of::<u64>();
    let total_bytes = live.len() * resolved.len() * elem_size;
    let Some((src_buf, dst_ptr, mut staging)) = super::texture::stage(total_bytes) else {
        // Fallback when staging cannot be allocated: apply directly on CPU and
        // release inflight counts cleanly.
        let mut o = owners();
        for t in &live {
            for &(entry, owner) in &resolved {
                t.name(entry, owner);
            }
        }
        for &e in &sorted_entries {
            if let Some(c) = o.inflight_entries.get_mut(&e) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    o.inflight_entries.remove(&e);
                }
            }
        }
        o.drain_retired_pairs_waiting();
        return None;
    };
    let runs = coalesce_entry_runs(&sorted_entries);
    let mut elem_idx = 0usize;
    for t in &live {
        let table_base = elem_idx;
        for &(_, owner) in &resolved {
            // SAFETY: `stage(total_bytes)` is page-aligned and holds
            // `live.len() * resolved.len()` contiguous `u64` entries.
            unsafe { dst_ptr.cast::<u64>().add(elem_idx).write(t.packed_entry(owner)) };
            elem_idx += 1;
        }
        for &(run_start, run_len) in &runs {
            let first_entry = resolved[run_start].0;
            let dst_byte_off = ((LEVEL1 + 2 * first_entry) * 4) as u64;
            let src_byte_off = ((table_base + run_start) * elem_size) as u64;
            stream.copy(
                (src_buf, src_byte_off),
                (t.dwords.handle(), dst_byte_off),
                (run_len * elem_size) as u64,
            );
        }
    }
    stream.barrier();
    GPU_PAGE_PATCH_ENTRIES.fetch_add(resolved.len() as u64, Ordering::Relaxed);
    GPU_PAGE_PATCH_BATCHES.fetch_add(1, Ordering::Relaxed);
    staging.keep_page_patches(PagePatchPublished { entries: sorted_entries, _keep_tables: live });
    Some(staging)
}

/// A title buffer of `len` bytes at `start` is used: its pages are named
/// (once).
pub(crate) fn name_buffer(start: u64, len: u64) {
    let mut o = owners();
    if o.named.insert((start, len)) {
        o.cover(start, len, 1);
    }
}

/// A title buffer was released (`crate::shadow::unregister`): its pages,
/// if it was named, no longer.
pub(crate) fn buffer_released(start: u64, len: u64) {
    let mut o = owners();
    if o.named.remove(&(start, len)) {
        o.cover(start, len, -1);
    }
}

/// Names the memory draws use at `address` (`len` bytes), as the D3D12 path
/// copies it on first use: the title buffer holding it, else a window of
/// [`WINDOW`] bytes around it, kept for the run.
pub(crate) fn name_holding(address: u64, len: u64) {
    if address < 0x10000 || address >= TOP {
        return;
    }
    if is_page_covered(address) {
        return;
    }
    if let Some((start, len)) = crate::shadow::buffer_holding(address, len) {
        name_buffer(start, len);
        return;
    }
    let mut o = owners();
    let start = address & !(WINDOW - 1);
    if o.windows.insert(start) {
        o.cover(start, WINDOW, 1);
    }
}

/// A wrap of `len` bytes of title memory at `va`, GPU address `gpu`: its
/// id (none: past [`IDS`]); it takes the pages it holds more of than their
/// owners.
pub(crate) fn added(va: u64, len: u64, gpu: u64, lazy: Option<Handle>) -> Option<u32> {
    let mut o = owners();
    let id = match o.free.pop_front() {
        Some(id) => id,
        None if (o.ids.len() as u32) < IDS => {
            o.ids.push(None);
            o.ids.len() as u32 - 1
        }
        None => return None,
    };
    o.ids[id as usize] = Some(Named { va, gpu, len, exposed: false, retired: false, owned_span: false, lazy });
    for t in o.live() {
        t.pair(id, gpu, len);
    }
    for (page, bytes) in pages(va, len) {
        let Some(entry) = o.entry(page, true) else { continue };
        if o.owner(entry) >> 32 < u64::from(bytes) {
            o.own(entry, Some((id, bytes)));
        }
    }
    Some(id)
}

/// Wrap `id` (`len` bytes at `va`) is gone: the pages it held go to the
/// wrap `best` finds holding most of each (page start and end, from the
/// wraps left: its id and the bytes of the page it holds), else to none,
/// and its pair is cleared. Returns `(was_live, was_exposed)`: `was_live`
/// means the caller must return `id` via [`free_ids`]; `was_exposed` means
/// at least one page of this wrap was named in a page table so in-flight
/// GPU shaders may have indexed it.
#[cfg(test)]
pub(crate) fn unmap(id: u32, va: u64, len: u64, best: impl Fn(u64, u64) -> Option<(u32, u32)>) -> (bool, bool) {
    let mut o = owners();
    let Some(was) = o.ids.get(id as usize).copied().flatten() else {
        return (false, false);
    };
    for (page, _) in pages(va, len) {
        let Some(entry) = o.entry(page, false) else { continue };
        if o.owner(entry) & 0xffff_ffff == u64::from(id + 1) {
            let start = page << PAGE_SHIFT;
            let next = best(start, start + (1 << PAGE_SHIFT))
                .filter(|(other, _)| o.ids.get(*other as usize).copied().flatten().is_some_and(|n| !n.retired));
            o.own(entry, next);
        }
    }
    o.ids[id as usize] = None;
    for t in o.live() {
        t.pair(id, 0, 0);
    }
    (true, was.exposed)
}

/// Retires wrap `id` (`len` bytes at `va`) without synchronously overwriting
/// live GPU page-table entries or zeroing its pair slot while in-flight GPU
/// work may still reference it. Returns `(was_live, was_exposed, retired_deferred)`:
/// when `retired_deferred` is `true`, the caller must pass `(id, va, len)` to
/// [`finish_deferred_unmaps`] once in-flight GPU work finishes (instead of [`free_ids`]);
/// otherwise, if `was_live` is `true`, return `id` via [`free_ids`].
pub(crate) fn unmap_deferred(
    id: u32,
    va: u64,
    len: u64,
    touched: bool,
    best: impl Fn(u64, u64) -> Option<(u32, u32)>,
) -> (bool, bool, bool) {
    let mut o = owners();
    let Some(was) = o.ids.get(id as usize).copied().flatten().filter(|n| !n.retired) else {
        return (false, false, false);
    };
    let gpu_patch = gpu_page_patch_enabled();
    if !gpu_patch || (!was.exposed && !touched) {
        for (page, _) in pages(va, len) {
            let Some(entry) = o.entry(page, false) else { continue };
            if o.owner(entry) & 0xffff_ffff == u64::from(id + 1) {
                let start = page << PAGE_SHIFT;
                let next = best(start, start + (1 << PAGE_SHIFT))
                    .filter(|(other, _)| o.ids.get(*other as usize).copied().flatten().is_some_and(|n| !n.retired));
                o.own_entry_with(entry, next, true, gpu_patch);
            }
        }
        o.ids[id as usize] = None;
        for t in o.live() {
            t.pair(id, 0, 0);
        }
        return (true, was.exposed, false);
    }
    if let Some(Some(n)) = o.ids.get_mut(id as usize) {
        n.retired = true;
    }
    for (page, _) in pages(va, len) {
        let Some(entry) = o.entry(page, false) else { continue };
        if o.owner(entry) & 0xffff_ffff == u64::from(id + 1) {
            let start = page << PAGE_SHIFT;
            let next = best(start, start + (1 << PAGE_SHIFT))
                .filter(|(other, _)| o.ids.get(*other as usize).copied().flatten().is_some_and(|n| !n.retired));
            if next.is_some() {
                o.own_entry_with(entry, next, false, true);
            } else if was.exposed {
                // Keep `Table::dwords` untouched for in-flight GPU readers while
                // setting byte count to 0 so any new wrap mapping over this page
                // immediately wins ownership and queues a GPU-ordered `K_COPY`.
                o.blocks[entry / BLOCK - 1].owner[entry % BLOCK] = u64::from(id + 1);
            } else {
                o.own_entry_with(entry, None, true, true);
            }
        }
    }
    (true, was.exposed, true)
}

/// Retires a pair slot allocated by [`add_pair`], keeping its heap pair live
/// until [`finish_deferred_unmaps`] runs once in-flight GPU work completes.
/// Returns `(was_live, retired_deferred)`.
pub(crate) fn unmap_pair_deferred(id: u32) -> (bool, bool) {
    let mut o = owners();
    let Some(named) = o.ids.get_mut(id as usize) else {
        return (false, false);
    };
    let Some(n) = named.as_mut() else {
        return (false, false);
    };
    if n.retired {
        return (false, false);
    }
    if gpu_page_patch_enabled() {
        n.retired = true;
        return (true, true);
    }
    *named = None;
    for t in o.live() {
        t.pair(id, 0, 0);
    }
    (true, false)
}

/// Completes retired deferred unmaps once their GPU submission token has
/// finished: clears any pages still holding the retired id, and zeroes/recycles
/// each pair slot once no page in its range has a queued or in-flight `K_COPY`.
pub(crate) fn finish_deferred_unmaps(items: &[(u32, u64, u64)]) {
    if items.is_empty() {
        return;
    }
    let mut o = owners();
    let gpu_patch = gpu_page_patch_enabled();
    let mut ready_ids = Vec::new();
    for &(id, va, len) in items {
        let Some(named) = o.ids.get(id as usize).copied().flatten() else {
            continue;
        };
        if !named.retired {
            continue;
        }
        let retired_word = u64::from(id + 1);
        let mut pending_entries = Vec::new();
        for (page, _) in pages(va, len) {
            let Some(entry) = o.entry(page, false) else { continue };
            if o.owner(entry) == retired_word {
                o.own_entry_with(entry, None, true, gpu_patch);
            }
            if gpu_patch && (o.gpu_patches.contains(&entry) || o.inflight_entries.contains_key(&entry)) {
                pending_entries.push(entry);
            }
        }
        if !pending_entries.is_empty() {
            o.retired_pairs_waiting.push((id, pending_entries));
        } else {
            o.ids[id as usize] = None;
            ready_ids.push(id);
        }
    }
    if !ready_ids.is_empty() {
        for t in o.live() {
            for &id in &ready_ids {
                t.pair(id, 0, 0);
            }
        }
        o.free.extend(ready_ids);
    }
}

/// Allocates a descriptor-heap pair slot (`len` bytes at GPU address `gpu`)
/// for a multi-wrap span backing a root SRV/UAV, without altering page-table
/// ownership of the constituent 64 KiB pages.
pub(crate) fn add_pair(gpu: u64, len: u64) -> Option<u32> {
    let mut o = owners();
    let id = match o.free.pop_front() {
        Some(id) => id,
        None if (o.ids.len() as u32) < IDS => {
            o.ids.push(None);
            o.ids.len() as u32 - 1
        }
        None => return None,
    };
    o.ids[id as usize] = Some(Named { va: 0, gpu, len, exposed: true, retired: false, owned_span: false, lazy: None });
    for t in o.live() {
        t.pair(id, gpu, len);
    }
    Some(id)
}

/// Redirects the 64 KiB GPU page-table entries covering `[va, va + len)` onto
/// an owned multi-wrap span's canonical `MTLBuffer` GPU address `gpu`, reusing
/// `existing_id` when live or allocating a fresh pair id. Underlying
/// constituent wrap pairs stay live so in-flight GPU work finishes cleanly;
/// when the owned span goes, [`unmap`] restores page ownership to surviving
/// spans or wraps.
pub(crate) fn take_over_pages(va: u64, len: u64, gpu: u64, existing_id: Option<u32>) -> Option<u32> {
    if len == 0 {
        return existing_id;
    }
    let mut o = owners();
    let id = match existing_id {
        Some(id) if o.ids.get(id as usize).copied().flatten().is_some_and(|n| !n.retired) => id,
        _ => match o.free.pop_front() {
            Some(id) => id,
            None if (o.ids.len() as u32) < IDS => {
                o.ids.push(None);
                o.ids.len() as u32 - 1
            }
            None => return None,
        },
    };
    o.ids[id as usize] = Some(Named { va, gpu, len, exposed: true, retired: false, owned_span: true, lazy: None });
    for t in o.live() {
        t.pair(id, gpu, len);
    }
    for (page, bytes) in pages(va, len) {
        let Some(entry) = o.entry(page, true) else { continue };
        o.own(entry, Some((id, bytes)));
    }
    Some(id)
}

/// Returns unmapped wrap ids to the free pool once no in-flight GPU work
/// may still index their pairs.
pub(crate) fn free_ids(ids: &[u32]) {
    if ids.is_empty() {
        return;
    }
    let mut o = owners();
    o.free.extend(ids.iter().copied());
}

/// Returns the subset of `ids` that are missing, already exposed in a GPU
/// page table, retired, or covering any page currently marked `covered`.
pub(crate) fn exposed_or_covered_ids(ids: &[u32]) -> std::collections::HashSet<u32> {
    let mut out = std::collections::HashSet::new();
    if ids.is_empty() {
        return out;
    }
    let mut o = owners();
    for &id in ids {
        let Some(n) = o.ids.get(id as usize).copied().flatten() else {
            out.insert(id);
            continue;
        };
        if n.exposed || n.retired {
            out.insert(id);
            continue;
        }
        if pages(n.va, n.len).any(|(page, _)| o.entry(page, false).is_some_and(|e| o.covered(e))) {
            out.insert(id);
        }
    }
    out
}

/// A page table for a view heap twin whose entries are at `entries`, with
/// [`PAIR_ENTRIES`] of them from `first` for the pairs: written with every
/// wrap named now, and kept up to date until [`forget`].
pub(crate) fn table(entries: *mut Entry, first: u32) -> Option<Arc<Table>> {
    let dwords = Ours::new((TABLE_DWORDS * 4).next_multiple_of(1 << 16))?;
    let t = Arc::new(Table { dwords, entries, first });
    let mut o = owners();
    for entry in 0..(CAPACITY + 1) * BLOCK {
        t.name(entry, None);
    }
    for (region, &block) in o.level1.iter().enumerate() {
        t.set(region, block);
    }
    for (id, named) in o.ids.iter().enumerate() {
        let n = named.unwrap_or(Named { va: 0, gpu: 0, len: 0, exposed: false, retired: false, owned_span: false, lazy: None });
        t.pair(id as u32, n.gpu, n.len);
    }
    for b in 0..o.blocks.len() {
        for page in 0..BLOCK {
            let entry = (b + 1) * BLOCK + page;
            if let Some(named) = o.named(entry) {
                if let Some(Some(n)) = o.ids.get_mut(named.0 as usize) {
                    n.expose();
                }
                t.name(entry, Some(named));
            }
        }
    }
    o.tables.retain(|w| w.strong_count() > 0);
    o.tables.push(Arc::downgrade(&t));
    Some(t)
}

/// Stops writing `table` (before its twin's entries go).
pub(crate) fn forget(table: &Arc<Table>) {
    let mut o = owners();
    o.tables.retain(|w| w.strong_count() > 0 && !std::ptr::eq(w.as_ptr(), Arc::as_ptr(table)));
}

static BITMAP_BUF: OnceLock<Option<Ours>> = OnceLock::new();

/// The written-pages bitmap every shader marks (the root UAV `u0` in the
/// memory space): drained via [`drain_bitmap`] so tracked textures and heaps
/// over GPU-written title memory see the changes.
pub(crate) fn bitmap() -> Option<u64> {
    BITMAP_BUF.get_or_init(|| Ours::new(BITMAP_BYTES)).as_ref().map(|b| b.gpu)
}

/// Drains every 64 KiB page marked in [`BITMAP_BUF`] by GPU shaders writing
/// through the title-memory page table and notifies `crate::watch` so tracked
/// textures and descriptor heaps over those pages refresh.
pub(crate) fn drain_bitmap() -> u64 {
    let Some(Some(b)) = BITMAP_BUF.get() else { return 0 };
    let n_blocks = BLOCK_COUNT.load(Ordering::Acquire).min(CAPACITY);
    if n_blocks == 0 {
        return 0;
    }
    const WORDS_PER_BLOCK: usize = BLOCK / 64;
    let total_words = (n_blocks + 1) * WORDS_PER_BLOCK;
    // SAFETY: `b.at` holds `BITMAP_BYTES` bytes of shared memory (`>= (CAPACITY+1)*BLOCK/8`),
    // 64 KiB aligned; `AtomicU64` shares the layout of `u64`.
    let words = unsafe { std::slice::from_raw_parts(b.at.cast::<AtomicU64>(), total_words) };
    let mut marked = 0u64;
    for blk in 1..=n_blocks {
        let region = u64::from(BLOCK_REGION[blk].load(Ordering::Acquire)) << 28;
        let base_word = blk * WORDS_PER_BLOCK;
        let mut run: Option<(usize, usize)> = None;
        for w in 0..WORDS_PER_BLOCK {
            let slot = &words[base_word + w];
            if slot.load(Ordering::Relaxed) == 0 {
                if let Some((from, to)) = run.take() {
                    crate::watch::notify_written(from, to - from);
                }
                continue;
            }
            let mut bits = slot.swap(0, Ordering::AcqRel);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let page = w * 64 + bit;
                let from = (region | ((page as u64) << 16)) as usize;
                let to = from + (1 << 16);
                marked += 1;
                match run {
                    Some((r_from, r_to)) if r_to == from => run = Some((r_from, to)),
                    Some((r_from, r_to)) => {
                        crate::watch::notify_written(r_from, r_to - r_from);
                        run = Some((from, to));
                    }
                    None => run = Some((from, to)),
                }
            }
        }
        if let Some((from, to)) = run.take() {
            crate::watch::notify_written(from, to - from);
        }
    }
    marked
}

/// The view writes every shader with view marks takes (`winmac_shader::emit`,
/// "Write marks" and "Atomic locks"; the root UAV `VIEW_WRITES` in the
/// memory space), zeroed: its marks are scratch on Metal, where nothing is
/// copied back; its lock words are free again when each shader ends.
static VIEW_WRITES_BUF: OnceLock<Option<Ours>> = OnceLock::new();

pub(crate) fn view_writes() -> Option<u64> {
    let bytes = (winmac_shader::emit::VIEW_WRITES_BYTES as usize).next_multiple_of(1 << 16);
    VIEW_WRITES_BUF.get_or_init(|| Ours::new(bytes)).as_ref().map(|w| w.gpu)
}

/// A zeroed buffer nothing writes: what a vertex buffer slot the title left
/// unbound reads (D3D12 reads zeros there).
pub(crate) fn zeros() -> Option<Handle> {
    static ZEROS: OnceLock<Option<Ours>> = OnceLock::new();
    ZEROS.get_or_init(|| Ours::new(1 << 16)).as_ref().map(|z| z.handle)
}

/// What a root view with no memory of the title's behind it is bound to:
/// 1 MiB of ours (as much as the root views' ranges take), zeros for
/// reads; a root UAV's writes there are lost, as D3D12 drops writes
/// through a null view. A root view is a raw GPU address the shader reads
/// with no bounds, so 0 there faults the GPU.
pub(crate) fn no_memory(unordered: bool) -> Option<u64> {
    static ZEROS: OnceLock<Option<Ours>> = OnceLock::new();
    static SCRATCH: OnceLock<Option<Ours>> = OnceLock::new();
    let at = if unordered { &SCRATCH } else { &ZEROS };
    at.get_or_init(|| Ours::new(1 << 20)).as_ref().map(|z| z.gpu)
}

/// What a recorded command naming title memory no longer mapped is given
/// at submission (`memory::resolve`): 1 MiB of ours, its handle and GPU
/// address; reads find what earlier such writes left.
pub(crate) fn scratch() -> Option<(Handle, u64)> {
    scratch_buffer().map(|s| (s.handle(), s.gpu))
}

fn scratch_buffer() -> Option<&'static Ours> {
    static SCRATCH: OnceLock<Option<Ours>> = OnceLock::new();
    SCRATCH.get_or_init(|| Ours::new(1 << 20)).as_ref()
}

/// [`scratch`]'s 1 MiB on the CPU, for a test that fills it.
#[cfg(test)]
pub(crate) fn scratch_cpu() -> Option<*mut u8> {
    scratch_buffer().map(|s| s.at)
}

/// A view heap twin's view marks (the root SRV `VIEW_MARKS`): two dwords
/// per heap index, title slots and pairs, every one "mark nothing".
pub(crate) fn unmarked(slots: usize) -> Option<Ours> {
    let marks = Ours::new((slots * 8).next_multiple_of(1 << 16))?;
    for i in 0..slots {
        // SAFETY: inside the marks, 8 bytes a slot.
        unsafe { marks.at.cast::<[u32; 2]>().add(i).write([winmac_shader::emit::VIEW_MARK_NONE, 0]) };
    }
    Some(marks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_touches_its_pages_with_the_bytes_it_holds() {
        let got: Vec<_> = pages(0x1_8000, 0x2_0000).collect();
        assert_eq!(got, [(1, 0x8000), (2, 0x1_0000), (3, 0x8000)]);
        assert_eq!(pages(0x3_0000, 0x1_0000).collect::<Vec<_>>(), [(3, 0x1_0000)]);
        assert_eq!(pages(TOP, 0x1_0000).count(), 0, "at or above 2^40: block 0");
        assert_eq!(pages(0x5_0000, 0).count(), 0);
    }

    #[test]
    fn a_root_address_outside_buffers_gets_a_window_and_buffers_name_their_pages() {
        // Addresses no other test uses: the page state is the process's.
        let at = 0x77_1234_5678u64;
        name_holding(at, 1);
        let named = |a: u64| owners().covered_at(a);
        assert!(named(at) && named(0x77_1200_0000) && named(0x77_123f_0000), "the 4 MiB window around it");
        assert!(!named(0x77_1240_0000), "not past the window");
        name_buffer(0x77_5000_8000, 0x1_0000);
        assert!(named(0x77_5000_0000) && named(0x77_5001_0000), "both pages the buffer touches");
        assert!(!named(0x77_5002_0000));
        buffer_released(0x77_5000_8000, 0x1_0000);
        assert!(!named(0x77_5000_0000) && !named(0x77_5001_0000), "unnamed once released");
    }

    #[test]
    fn view_marks_mark_nothing_and_view_writes_start_zeroed() {
        let Some(marks) = unmarked(3) else {
            println!("SKIPPED view_marks_mark_nothing_and_view_writes_start_zeroed: no Metal bridge");
            return;
        };
        // SAFETY: the first three slots' 8 bytes each.
        let words = unsafe { std::slice::from_raw_parts(marks.at.cast::<u32>(), 6) };
        let none = winmac_shader::emit::VIEW_MARK_NONE;
        assert_eq!(words, [none, 0, none, 0, none, 0]);
        assert!(view_writes().is_some());
    }

    #[test]
    fn take_over_pages_redirects_page_table_and_unmap_restores_underlying_wrap() {
        const PAGE: u64 = 1 << PAGE_SHIFT;
        let va = 0x8c_0000_0000u64;
        let len = 2 * PAGE;
        let wrap_gpu = 0x51_0000_0000u64;
        let owned_gpu = 0x62_0000_0000u64;

        let wrap_id = added(va, len, wrap_gpu, None).expect("underlying wrap");
        name_buffer(va, len);
        let p0 = va >> PAGE_SHIFT;
        let p1 = (va + PAGE) >> PAGE_SHIFT;
        {
            let mut o = owners();
            let e0 = o.entry(p0, false).expect("p0 entry");
            let e1 = o.entry(p1, false).expect("p1 entry");
            assert_eq!(o.named(e0), Some((wrap_id, va)));
            assert_eq!(o.named(e1), Some((wrap_id, va)));
        }

        let owned_id = take_over_pages(va, len, owned_gpu, None).expect("take_over_pages");
        assert_ne!(owned_id, wrap_id);
        {
            let mut o = owners();
            let e0 = o.entry(p0, false).expect("p0 entry");
            let e1 = o.entry(p1, false).expect("p1 entry");
            assert_eq!(o.named(e0), Some((owned_id, va)));
            assert_eq!(o.named(e1), Some((owned_id, va)));
            assert_eq!(o.ids[owned_id as usize].map(|n| (n.va, n.gpu, n.len)), Some((va, owned_gpu, len)));
        }

        let reused_id = take_over_pages(va, len, owned_gpu, Some(owned_id)).expect("reuse owned_id");
        assert_eq!(reused_id, owned_id);

        let (live, exposed) = unmap(owned_id, va, len, |_, _| Some((wrap_id, PAGE as u32)));
        assert!(live && exposed);
        {
            let mut o = owners();
            let e0 = o.entry(p0, false).expect("p0 entry");
            let e1 = o.entry(p1, false).expect("p1 entry");
            assert_eq!(o.named(e0), Some((wrap_id, va)));
            assert_eq!(o.named(e1), Some((wrap_id, va)));
        }
        free_ids(&[owned_id]);

        let (wrap_live, _) = unmap(wrap_id, va, len, |_, _| None);
        if wrap_live {
            free_ids(&[wrap_id]);
        }
        buffer_released(va, len);
    }

    #[test]
    fn coalesce_entry_runs_groups_contiguous_page_entries() {
        assert_eq!(coalesce_entry_runs(&[]), vec![]);
        assert_eq!(coalesce_entry_runs(&[42]), vec![(0, 1)]);
        assert_eq!(coalesce_entry_runs(&[10, 11, 12, 20, 21, 30]), vec![(0, 3), (3, 2), (5, 1)]);
    }

    #[test]
    fn gpu_page_patch_defers_retired_overwrite_and_tracks_inflight() {
        let mut o = Owners {
            level1: vec![0; LEVEL1],
            blocks: Vec::new(),
            windows: std::collections::BTreeSet::new(),
            named: std::collections::BTreeSet::new(),
            ids: Vec::new(),
            free: std::collections::VecDeque::new(),
            tables: vec![Weak::new()],
            gpu_patches: std::collections::BTreeSet::new(),
            inflight_entries: std::collections::BTreeMap::new(),
            retired_pairs_waiting: Vec::new(),
        };
        let base = 0x7b_0000_0000u64;
        let page = 1u64 << PAGE_SHIFT;
        o.cover_with(base, page, 1, true);
        let entry = o.entry(base >> PAGE_SHIFT, true).unwrap();

        o.ids.push(Some(Named { va: base, gpu: 0x1000, len: page, exposed: true, retired: true, owned_span: false, lazy: None }));
        o.blocks[entry / BLOCK - 1].owner[entry % BLOCK] = 1;

        o.ids.push(Some(Named { va: base, gpu: 0x2000, len: page, exposed: false, retired: false, owned_span: false, lazy: None }));
        o.own_entry_with(entry, Some((1, page as u32)), false, true);
        assert!(o.gpu_patches.contains(&entry), "overwrite of retired exposed entry must queue GPU patch");
        assert_eq!(o.named(entry), Some((1, base)));

        o.ids[1].as_mut().unwrap().retired = true;
        assert_eq!(o.named(entry), None);

        o.gpu_patches.remove(&entry);
        *o.inflight_entries.entry(entry).or_insert(0) += 1;

        o.own_entry_with(entry, None, true, true);
        assert!(o.gpu_patches.contains(&entry), "inflight entry must defer CPU clear");
        o.gpu_patches.remove(&entry);
        o.cover_with(base, page, -1, true);
        assert!(o.gpu_patches.contains(&entry), "inflight entry must defer cover change");

        o.gpu_patches.remove(&entry);
        o.inflight_entries.remove(&entry);
        o.own_entry_with(entry, None, true, true);
        assert!(!o.gpu_patches.contains(&entry), "non-inflight clear should take CPU path");

        o.cover_with(base, page, 1, true);
        o.ids[0] = Some(Named { va: base, gpu: 0x1000, len: page, exposed: true, retired: true, owned_span: false, lazy: None });
        o.blocks[entry / BLOCK - 1].owner[entry % BLOCK] = 1;
        o.cover_with(base, page, -1, true);
        assert!(o.gpu_patches.contains(&entry), "uncovering retired exposed page must queue GPU patch");

        o.retired_pairs_waiting.push((0, vec![entry]));
        o.drain_retired_pairs_waiting();
        assert!(o.ids[0].is_some(), "retired pair must stay live while entry is in gpu_patches");
        o.gpu_patches.remove(&entry);
        *o.inflight_entries.entry(entry).or_insert(0) += 1;
        o.drain_retired_pairs_waiting();
        assert!(o.ids[0].is_some(), "retired pair must stay live while entry is in inflight_entries");
        o.inflight_entries.remove(&entry);
        o.drain_retired_pairs_waiting();
        assert!(o.ids[0].is_none(), "retired pair must clear once entry leaves gpu_patches and inflight_entries");
        assert!(o.free.contains(&0), "retired id must be returned to free pool once drained");
    }

    #[test]
    fn gpu_page_patch_defers_owned_span_takeover_and_cover() {
        let mut o = Owners {
            level1: vec![0; LEVEL1],
            blocks: Vec::new(),
            windows: std::collections::BTreeSet::new(),
            named: std::collections::BTreeSet::new(),
            ids: Vec::new(),
            free: std::collections::VecDeque::new(),
            tables: vec![Weak::new()],
            gpu_patches: std::collections::BTreeSet::new(),
            inflight_entries: std::collections::BTreeMap::new(),
            retired_pairs_waiting: Vec::new(),
        };
        let page = 1u64 << PAGE_SHIFT;
        let va_a = 0x7b_1000_0000u64;
        let va_b = 0x7b_1001_0000u64;
        let va_c = 0x7b_1002_0000u64;

        o.cover_with(va_a, page, 1, true);
        let e_a = o.entry(va_a >> PAGE_SHIFT, true).unwrap();
        o.ids.push(Some(Named { va: va_a, gpu: 0x1000, len: page, exposed: true, retired: false, owned_span: false, lazy: None }));
        o.ids.push(Some(Named { va: va_a, gpu: 0x2000, len: page, exposed: true, retired: false, owned_span: true, lazy: None }));
        o.blocks[e_a / BLOCK - 1].owner[e_a % BLOCK] = 1 | (page << 32);
        o.own_entry_with(e_a, Some((1, page as u32)), false, true);
        assert!(o.gpu_patches.contains(&e_a), "owned-span takeover of covered page must queue GPU patch");
        assert_eq!(o.named(e_a), Some((1, va_a)));

        o.gpu_patches.remove(&e_a);
        o.own_entry_with(e_a, Some((1, page as u32)), false, true);
        assert!(!o.gpu_patches.contains(&e_a), "same-id owned-span update must not re-queue GPU patch");

        let e_b = o.entry(va_b >> PAGE_SHIFT, true).unwrap();
        o.ids.push(Some(Named { va: va_b, gpu: 0x3000, len: page, exposed: true, retired: false, owned_span: true, lazy: None }));
        o.own_entry_with(e_b, Some((2, page as u32)), false, true);
        assert!(!o.gpu_patches.contains(&e_b), "uncovered owned-span page should not queue GPU patch yet");
        o.cover_with(va_b, page, 1, true);
        assert!(o.gpu_patches.contains(&e_b), "covering an owned-span page must queue GPU patch");

        let e_c = o.entry(va_c >> PAGE_SHIFT, true).unwrap();
        o.ids.push(Some(Named { va: va_c, gpu: 0x4000, len: page, exposed: false, retired: false, owned_span: false, lazy: None }));
        o.own_entry_with(e_c, Some((3, page as u32)), false, true);
        o.cover_with(va_c, page, 1, true);
        assert!(!o.gpu_patches.contains(&e_c), "covering a regular wrap must not queue GPU patch");
    }
}
