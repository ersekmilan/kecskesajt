//! Opt-in fix (`WINMAC_HANDLE_FIX=1`, off by default) for the supported
//! build's instance handle-table freeze, adapted from earlier GPL-3.0-or-later
//! projects (see NOTICE).
//!
//! A view's finish job turns each CPU-path instance into a handle (index, pool,
//! slot generation) and looks it up in the instance handle table (`0x876FC48`)
//! with a linear probe that has no exit when the handle is absent: a missing
//! handle loops forever at `title+0x50EB823` and stops new frames. A frame task
//! empties the table (`0x55BFA00`) behind a guard word (`0x8D7A9B0`): the
//! scheduler adds finish jobs, each subtracts itself when done, and the emptier
//! claims bit 31 and waits for the count to drain. The title's emptier reads
//! the guard word non-atomically and empties immediately when it reads 0 (so
//! finish jobs counted in right after probe an emptied table forever), and
//! after waiting it stores 0 plainly (erasing finish jobs counted in after the
//! last one woke it, leaving the next emptier waiting forever at
//! `title+0x55BFC39`).
//!
//! When `WINMAC_HANDLE_FIX=1` is set on the supported build (where the
//! replaced entry bytes match), the emptier claims and releases the guard word with
//! atomic fetch-add/fetch-sub, drains counted jobs and active lookup probes
//! before clearing, and the lookup skips handles absent from the table after a
//! brief retry instead of looping forever.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};
#[cfg(windows)]
use std::sync::atomic::AtomicUsize;
#[cfg(windows)]
use std::time::{Duration, Instant};

/// The emptier: `sub rsp, 28h; mov eax, [rip+..]` (the guard word).
const EMPTY_AT: usize = 0x55B_FA00;
const EMPTY_ENTRY: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x8B, 0x05, 0xA6, 0xAF, 0x7B, 0x03];
const EMPTY_RIP: &[usize] = &[6];

/// The lookup: `push r15; push r14; push r13`.
const LOOKUP_AT: usize = 0x50E_B750;
const LOOKUP_ENTRY: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55];

/// The table: group count (u32, power of two), entry count (u32), and group
/// array pointer. Each group is 16 control bytes (`0x80` = empty, else low 7
/// bits of the hashed handle) followed by 16 8-byte slots (handle in low u32).
#[cfg(windows)]
const GROUPS: usize = 0x876_FC48;
#[cfg(windows)]
const COUNT: usize = 0x876_FC4C;
#[cfg(windows)]
const SLOTS: usize = 0x876_FC50;
const GROUP_SIZE: usize = 144;
const EMPTY_SLOT: u8 = 0x80;

/// Instance pools table: indexed by `*(u8*)(instance + 0x30)`.
#[cfg(windows)]
const POOLS: usize = 0xABB_E7C0;
/// Sentinel handle used when `instance == 0`.
#[cfg(windows)]
const NO_INSTANCE: u32 = 0x1_FFFF;

/// Guard word: finish jobs counted in (bits 0..30) and emptier claim (bit 31).
#[cfg(windows)]
const GUARD: usize = 0x8D7_A9B0;
#[cfg(windows)]
const CLAIM: u32 = 0x8000_0000;
#[cfg(windows)]
const COUNTED: u32 = 0x7FFF_FFFF;
/// A count this high underflowed below zero.
#[cfg(windows)]
const BELOW_ZERO: u32 = 0x4000_0000;

#[cfg(windows)]
static BASE: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static ORIGINAL_EMPTY: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static ORIGINAL_LOOKUP: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static START: OnceLock<Instant> = OnceLock::new();
#[cfg(windows)]
static LAST_EMPTY_END_US: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static LAST_REPORT_US: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static EMPTIER: Mutex<()> = Mutex::new(());

/// Reader/writer exclusion between `emptied` and active `looked_up` probes.
static EMPTYING: AtomicBool = AtomicBool::new(false);
static SEARCHING: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
enum Count {
    Empties,
    Waited,
    NoneCounted,
    CountedIn,
    Wrong,
    Views,
    ViewsHeld,
    EmptiesHeld,
    Missing,
    Late,
}
const COUNTS: usize = 10;
#[cfg(windows)]
const NOTABLE: [Count; 6] =
    [Count::CountedIn, Count::Wrong, Count::ViewsHeld, Count::EmptiesHeld, Count::Missing, Count::Late];
static TALLY: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
#[cfg(windows)]
static SAID: [AtomicU32; COUNTS] = [const { AtomicU32::new(0) }; COUNTS];

fn add(c: Count, n: u64) {
    TALLY[c as usize].fetch_add(n, Ordering::Relaxed);
}

#[cfg(windows)]
fn first(c: Count) -> bool {
    SAID[c as usize].fetch_add(1, Ordering::Relaxed) < 20
}

#[cfg(windows)]
fn now_us() -> u64 {
    START.get().map_or(0, |s| s.elapsed().as_micros() as u64)
}

fn wanted_value(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim), Some("1" | "true" | "on" | "yes"))
}

#[cfg(windows)]
fn wanted() -> bool {
    wanted_value(std::env::var("WINMAC_HANDLE_FIX").ok().as_deref())
}

/// Murmur3 finalizer matching the title's handle-table hash.
#[inline]
fn hash_handle(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^= h >> 16;
    h
}

/// Probes a handle table backing array for `handle`, stopping at the first
/// group containing an empty control byte or after visiting all `groups`
/// groups (never looping forever).
///
/// # Safety
/// `slots` must point to `groups * GROUP_SIZE` readable bytes (where `groups`
/// is a non-zero power of two).
unsafe fn present_in_slots(slots: *const u8, groups: u32, handle: u32) -> bool {
    if groups == 0 || slots.is_null() {
        return false;
    }
    let h = hash_handle(handle);
    let tag = (h & 0x7F) as u8;
    let mask = groups - 1;
    let mut g = h >> 7;
    for _ in 0..groups {
        // SAFETY: `g & mask < groups`, and each group is `GROUP_SIZE` bytes.
        let group = unsafe { slots.add(GROUP_SIZE * (g & mask) as usize) };
        let mut empty = false;
        for i in 0..16 {
            // SAFETY: control bytes occupy `[0..16)` within each group.
            let c = unsafe { std::ptr::read_volatile(group.add(i)) };
            if c == tag {
                // SAFETY: slot `i` occupies `[16 + 8*i .. 16 + 8*i + 8)`, handle in low u32.
                let slot_handle = unsafe { std::ptr::read_volatile(group.add(16 + 8 * i).cast::<u32>()) };
                if slot_handle == handle {
                    return true;
                }
            }
            empty |= c == EMPTY_SLOT;
        }
        if empty {
            return false;
        }
        g = g.wrapping_add(1);
    }
    false
}

/// Runs a table search closure while excluding any concurrent table emptying.
fn searching<R>(f: impl FnOnce() -> R) -> R {
    let mut held = false;
    loop {
        while EMPTYING.load(Ordering::SeqCst) {
            held = true;
            std::thread::yield_now();
        }
        SEARCHING.fetch_add(1, Ordering::SeqCst);
        if !EMPTYING.load(Ordering::SeqCst) {
            break;
        }
        SEARCHING.fetch_sub(1, Ordering::SeqCst);
    }
    add(Count::Views, 1);
    if held {
        add(Count::ViewsHeld, 1);
    }
    let result = f();
    SEARCHING.fetch_sub(1, Ordering::SeqCst);
    result
}

/// Blocks new searches and waits for in-flight searches to finish.
fn exclude() -> bool {
    EMPTYING.store(true, Ordering::SeqCst);
    let mut held = false;
    while SEARCHING.load(Ordering::SeqCst) != 0 {
        held = true;
        std::thread::yield_now();
    }
    held
}

fn include() {
    EMPTYING.store(false, Ordering::SeqCst);
}

/// Places the opt-in handle-table hooks in the image at `base` when
/// `WINMAC_HANDLE_FIX=1` is set and the replaced entry bytes match.
///
/// # Safety
/// `base` is the mapped title image; no title thread runs yet.
#[cfg(windows)]
pub unsafe fn install(base: usize) {
    if !wanted() {
        return;
    }
    let _ = START.set(Instant::now());
    BASE.store(base, Ordering::Release);
    // SAFETY: entry bytes are compared before patching; no title threads run yet.
    let placed = unsafe {
        winmac_loader::detour::detour(
            base + EMPTY_AT,
            EMPTY_ENTRY,
            EMPTY_RIP,
            emptied as *const () as usize,
            &ORIGINAL_EMPTY,
        )
    }
    .and_then(|()| {
        // SAFETY: as above.
        unsafe {
            winmac_loader::detour::detour(
                base + LOOKUP_AT,
                LOOKUP_ENTRY,
                &[],
                looked_up as *const () as usize,
                &ORIGINAL_LOOKUP,
            )
        }
    });
    match placed {
        Ok(()) => println!("handle fix     on (atomic guard claim/release and bounded handle lookup)"),
        Err(why) => println!("handle fix     left out: {why}"),
    }
}

#[cfg(windows)]
fn handle_of(base: usize, instance: usize) -> Option<u32> {
    if instance == 0 {
        return Some(NO_INSTANCE);
    }
    // SAFETY: reads the same fields in the same order as the title's lookup.
    unsafe {
        let pool_byte = std::ptr::read_volatile((instance + 0x30) as *const u8);
        let pool = std::ptr::read_volatile((base + POOLS + 8 * pool_byte as usize) as *const usize);
        if pool == 0 {
            return None;
        }
        let start = std::ptr::read_volatile(pool as *const usize);
        let size = std::ptr::read_volatile((pool + 8) as *const u32) as usize;
        if size == 0 {
            return None;
        }
        let index = ((instance.wrapping_sub(start) / size) as u32) & 0x1_FFFF;
        let generations = std::ptr::read_volatile((pool + 0x28) as *const usize);
        let generation = std::ptr::read_volatile((generations + 4 * index as usize) as *const u32);
        Some(((u32::from(pool_byte) & 0x1F) << 17) | index | ((generation << 5) & 0xFFC0_0000))
    }
}

#[cfg(windows)]
fn present(base: usize, handle: u32) -> bool {
    // SAFETY: reads the title's live handle table metadata.
    unsafe {
        let groups = std::ptr::read_volatile((base + GROUPS) as *const u32);
        let slots = std::ptr::read_volatile((base + SLOTS) as *const usize) as *const u8;
        present_in_slots(slots, groups, handle)
    }
}

#[cfg(windows)]
extern "system" fn looked_up(key: u64, instance: usize, item: usize, a: u64, b: u64, flags: u64, c: u64) -> u64 {
    searching(|| {
        // SAFETY: original function trampoline of the same ABI signature.
        let original: extern "system" fn(u64, usize, usize, u64, u64, u64, u64) -> u64 =
            unsafe { std::mem::transmute::<usize, _>(ORIGINAL_LOOKUP.load(Ordering::Acquire)) };
        let base = BASE.load(Ordering::Relaxed);
        let Some(handle) = handle_of(base, instance) else {
            return original(key, instance, item, a, b, flags, c);
        };
        if present(base, handle) {
            return original(key, instance, item, a, b, flags, c);
        }
        let since = Instant::now();
        while since.elapsed() < Duration::from_micros(200) {
            std::thread::yield_now();
            if present(base, handle) {
                add(Count::Late, 1);
                return original(key, instance, item, a, b, flags, c);
            }
        }
        add(Count::Missing, 1);
        if first(Count::Missing) {
            // SAFETY: reads table count, groups, and guard word as the title does.
            let (count, groups, guard) = unsafe {
                (
                    std::ptr::read_volatile((base + COUNT) as *const u32),
                    std::ptr::read_volatile((base + GROUPS) as *const u32),
                    std::ptr::read_volatile((base + GUARD) as *const u32),
                )
            };
            let since_emptying = now_us().saturating_sub(LAST_EMPTY_END_US.load(Ordering::Relaxed));
            tracing::warn!(
                handle = format_args!("{handle:#010x}"),
                pool = (handle >> 17) & 0x1F,
                index = handle & 0x1_FFFF,
                generation = handle >> 22,
                no_instance = instance == 0,
                count,
                groups,
                guard = format_args!("{guard:#010x}"),
                ms_since_emptying = format_args!("{:.1}", since_emptying as f64 / 1000.0),
                "handle table: missing handle skipped for this view and frame (first 20 logged)"
            );
        }
        0
    })
}

#[cfg(windows)]
fn drain(guard: &AtomicU32) {
    let since = Instant::now();
    while guard.load(Ordering::SeqCst) & COUNTED != 0 {
        let waited = since.elapsed();
        if waited > Duration::from_secs(10) {
            add(Count::Wrong, 1);
            if first(Count::Wrong) {
                tracing::warn!(
                    guard = format_args!("{:#010x}", guard.load(Ordering::SeqCst)),
                    "handle table: finish jobs still counted after 10 s; emptying anyway"
                );
            }
            return;
        }
        if waited < Duration::from_millis(1) {
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_micros(50));
        }
    }
}

#[cfg(windows)]
fn check(word: u32, when: &str) {
    if word & CLAIM != 0 || word & COUNTED >= BELOW_ZERO {
        add(Count::Wrong, 1);
        if first(Count::Wrong) {
            tracing::warn!(
                guard = format_args!("{word:#010x}"),
                when,
                "handle table: guard word read below zero or already claimed"
            );
        }
    }
}

#[cfg(windows)]
fn clear(base: usize) {
    // SAFETY: clears the title's live handle table control bytes and count.
    unsafe {
        let groups = std::ptr::read_volatile((base + GROUPS) as *const u32) as usize;
        if groups != 0 {
            let slots = std::ptr::read_volatile((base + SLOTS) as *const usize);
            for group in 0..groups {
                for i in 0..16 {
                    let c = (slots + GROUP_SIZE * group + i) as *mut u8;
                    if std::ptr::read_volatile(c) != EMPTY_SLOT {
                        std::ptr::write_volatile(c, EMPTY_SLOT);
                    }
                }
            }
        }
        std::ptr::write_volatile((base + COUNT) as *mut u32, 0);
    }
}

#[cfg(windows)]
fn maybe_report() {
    let now = now_us();
    let prev = LAST_REPORT_US.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < 60_000_000 {
        return;
    }
    if LAST_REPORT_US.compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let notable = NOTABLE.iter().any(|&c| TALLY[c as usize].load(Ordering::Relaxed) != 0);
    if !notable {
        return;
    }
    let n = |c: Count| TALLY[c as usize].swap(0, Ordering::Relaxed);
    tracing::info!(
        emptyings = n(Count::Empties),
        waited_for_finish_jobs = n(Count::Waited),
        found_none_counted = n(Count::NoneCounted),
        counted_in_during_window = n(Count::CountedIn),
        guard_read_wrong = n(Count::Wrong),
        views = n(Count::Views),
        views_held = n(Count::ViewsHeld),
        emptyings_held = n(Count::EmptiesHeld),
        skipped_not_in_table = n(Count::Missing),
        found_on_second_look = n(Count::Late),
        "handle table: counts since last report"
    );
}

#[cfg(windows)]
extern "system" fn emptied() -> u64 {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the guard word is a u32 updated by the title with locked adds.
    let guard = unsafe { &*((base + GUARD) as *const AtomicU32) };
    let _one = EMPTIER.lock().unwrap_or_else(|e| e.into_inner());
    add(Count::Empties, 1);

    let was = guard.fetch_add(CLAIM, Ordering::SeqCst);
    check(was, "at claim");
    add(if was & COUNTED != 0 { Count::Waited } else { Count::NoneCounted }, 1);
    let mut rounds = 0;
    loop {
        drain(guard);
        let held = exclude();
        let counted = guard.load(Ordering::SeqCst) & COUNTED;
        if counted == 0 || rounds >= 100 {
            if held {
                add(Count::EmptiesHeld, 1);
            }
            break;
        }
        include();
        add(Count::CountedIn, u64::from(counted.min(BELOW_ZERO)));
        if first(Count::CountedIn) {
            tracing::warn!(
                counted,
                "handle table: finish jobs counted in while emptier held claim; draining before clear"
            );
        }
        rounds += 1;
    }
    clear(base);
    include();
    guard.fetch_sub(CLAIM, Ordering::SeqCst);
    LAST_EMPTY_END_US.store(now_us(), Ordering::Relaxed);
    maybe_report();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_slot(buf: &mut [u8], group: usize, slot: usize, tag: u8, handle: u32) {
        let base = group * GROUP_SIZE;
        buf[base + slot] = tag;
        let off = base + 16 + slot * 8;
        buf[off..off + 4].copy_from_slice(&handle.to_le_bytes());
    }

    #[test]
    fn detours_fit_and_rip_reloc_in_bounds() {
        assert!((5..=19).contains(&EMPTY_ENTRY.len()));
        assert!((5..=19).contains(&LOOKUP_ENTRY.len()));
        assert!(EMPTY_RIP.iter().all(|&at| at + 4 <= EMPTY_ENTRY.len()));
        assert_eq!(EMPTY_AT, 0x55B_FA00);
        assert_eq!(LOOKUP_AT, 0x50E_B750);
    }

    #[test]
    fn switch_defaults_off_and_accepts_truthy_values() {
        assert!(!wanted_value(None));
        assert!(!wanted_value(Some("")));
        assert!(!wanted_value(Some("0")));
        assert!(!wanted_value(Some("off")));
        assert!(wanted_value(Some("1")));
        assert!(wanted_value(Some("true")));
        assert!(wanted_value(Some(" on ")));
        assert!(wanted_value(Some("yes")));
    }

    #[test]
    fn probe_finds_direct_and_wrapped_handles_and_terminates_on_full_table() {
        const N_GROUPS: u32 = 4;
        let mut buf = vec![0u8; N_GROUPS as usize * GROUP_SIZE];
        for g in 0..N_GROUPS as usize {
            buf[g * GROUP_SIZE..g * GROUP_SIZE + 16].fill(EMPTY_SLOT);
        }

        let h1 = 0x1234_5678u32;
        let hash1 = hash_handle(h1);
        let g1 = ((hash1 >> 7) & (N_GROUPS - 1)) as usize;
        write_slot(&mut buf, g1, 3, (hash1 & 0x7F) as u8, h1);
        // SAFETY: `buf` holds `N_GROUPS * GROUP_SIZE` bytes.
        assert!(unsafe { present_in_slots(buf.as_ptr(), N_GROUPS, h1) });
        assert!(!unsafe { present_in_slots(buf.as_ptr(), N_GROUPS, h1 ^ 1) });

        // Fill `g1` completely (no EMPTY_SLOT) and put `h2` in the next wrapped group.
        let h2 = 0xDEAD_BEEFu32;
        let hash2 = hash_handle(h2);
        let g2 = ((hash2 >> 7) & (N_GROUPS - 1)) as usize;
        let g2_next = (g2 + 1) % N_GROUPS as usize;
        for i in 0..16 {
            buf[g2 * GROUP_SIZE + i] = 0x7F; // non-empty dummy tag
        }
        write_slot(&mut buf, g2_next, 0, (hash2 & 0x7F) as u8, h2);
        assert!(unsafe { present_in_slots(buf.as_ptr(), N_GROUPS, h2) });

        // Fill EVERY control byte in the entire table with non-empty dummy tags and verify
        // a missing handle terminates cleanly instead of looping forever.
        for g in 0..N_GROUPS as usize {
            for i in 0..16 {
                buf[g * GROUP_SIZE + i] = 0x7E;
            }
        }
        assert!(!unsafe { present_in_slots(buf.as_ptr(), N_GROUPS, 0x0BAD_F00D) });
    }

    #[test]
    fn searching_and_exclude_do_not_overlap() {
        let in_search = std::sync::Arc::new(AtomicBool::new(false));
        let in_search_clone = in_search.clone();
        let entered = std::sync::Arc::new(AtomicBool::new(false));
        let entered_clone = entered.clone();
        let release = std::sync::Arc::new(AtomicBool::new(false));
        let release_clone = release.clone();

        let t = std::thread::spawn(move || {
            searching(|| {
                in_search_clone.store(true, Ordering::SeqCst);
                entered_clone.store(true, Ordering::SeqCst);
                while !release_clone.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
                in_search_clone.store(false, Ordering::SeqCst);
            });
        });

        while !entered.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            release.store(true, Ordering::SeqCst);
        });
        let held = exclude();
        assert!(held, "exclude must wait for active searching() reader");
        assert!(!in_search.load(Ordering::SeqCst), "reader must have exited before exclude returns");
        include();
        t.join().unwrap();
        releaser.join().unwrap();
    }
}
