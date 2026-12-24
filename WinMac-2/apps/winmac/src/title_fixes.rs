//! Two fixes of the title's own races, for the supported build
//! only, ported from earlier GPL-3.0-or-later projects (see NOTICE):
//!
//! - The range allocator (first by vMohammad24 in
//!   Victory-xmem PR #466). Its slot ensure reads a slot's two sizes outside
//!   the allocator's lock, so two workers can both pass the size test and
//!   overwrite a live node: the free lists take a cycle (a walker spins, the
//!   game hangs) or a link becomes -1, which `is_free_node` accepts and the
//!   merge scales into a write far outside the array (a crash). The slot
//!   ensure is wrapped whole in the allocator's own recursive lock, and the
//!   free-node head check's `je` becomes `jbe`, so -1 is never free.
//!   `WINMAC_RANGE_FIX=0` leaves both out.
//! - The rain height range. In rain the height-map build reads the rain
//!   volume's top and bottom when the render thread records it, by when the
//!   next tick may have written the next frame's, so the ground fog jumps
//!   for a frame whenever the range changes. The pair is copied at the rain
//!   phase's prepare, with the view it belongs to, and the build's two
//!   reads are pointed at the copy. `WINMAC_RAIN_RANGE_FIX=0` leaves it out.
//!
//! Every site is compared byte for byte before anything is written, and
//! nothing is placed on another build.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};


/// `slot_ensure(this, size, slot) -> usize`: push rsi, rdi, rbp, rbx ; sub
/// rsp, 28h ; mov ebp, [r8+4] ; mov rdi, r8.
const SLOT_ENSURE: usize = 0xBC_0380;
const SLOT_ENSURE_ENTRY: [u8; 15] =
    [0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x41, 0x8B, 0x68, 0x04, 0x4C, 0x89, 0xC7];
/// The allocator's recursive critical section, its lock and its unlock.
const ALLOCATOR_LOCK_OBJECT: usize = 0x76B_8E70;
const LOCK: usize = 0x4B40;
const UNLOCK: usize = 0x4D9_DAB0;
/// `is_free_node`'s head check: cmp word [head_a], cx ; je short -> jbe.
const FREE_NODE_HEAD: u32 = 0xAD_52DB;
const FREE_NODE_OLD: [u8; 9] = [0x66, 0x39, 0x0D, 0x4E, 0x9D, 0x5B, 0x08, 0x74, 0x0A];
const FREE_NODE_NEW: [u8; 9] = [0x66, 0x39, 0x0D, 0x4E, 0x9D, 0x5B, 0x08, 0x76, 0x0A];

/// `pass_rain_collision_render_prepare_q(phase) -> byte`: push rsi, rdi ;
/// sub rsp, 38h.
const RAIN_PREPARE: usize = 0x200_E050;
const RAIN_PREPARE_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38];
/// The height-map build's two calls of the rain phase's getter, each
/// followed by a load of `[rax+RANGE_AT]` (the top), then `+4` (the bottom).
const RAIN_READS: [(usize, [u8; 5]); 2] =
    [(0x359_DEFD, [0xE8, 0x2E, 0xB5, 0xC0, 0xFD]), (0x359_DF10, [0xE8, 0x1B, 0xB5, 0xC0, 0xFD])];
/// The top and the bottom in the rain phase object.
const RANGE_AT: usize = 0xF50;

static SLOT_ENSURE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LOCK_AT: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static RAIN_PREPARE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The top and bottom as the phase had them at its last prepare (bits).
static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

fn wanted(var: &str) -> bool {
    !matches!(std::env::var(var).ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// Places both fixes in the image at `base` where the bytes they replace
/// match. On by default; `WINMAC_RANGE_FIX=0` and
/// `WINMAC_RAIN_RANGE_FIX=0` leave each out.
///
/// # Safety
/// `base` is the mapped title image; no title thread runs yet.
#[cfg(windows)]
pub unsafe fn install(base: usize) {
    if wanted("WINMAC_RANGE_FIX") {
        // SAFETY: the caller's promise.
        let line = match unsafe { range_allocator(base) } {
            Ok(()) => "on (slot ensure under its lock, -1 never a free node)".to_owned(),
            Err(why) => format!("left out: {why}"),
        };
        println!("range fix      {line}");
    }
    if wanted("WINMAC_RAIN_RANGE_FIX") {
        // SAFETY: the caller's promise.
        let line = match unsafe { rain_range(base) } {
            Ok(()) => "on (height range copied with the rain view)".to_owned(),
            Err(why) => format!("left out: {why}"),
        };
        println!("rain fix       {line}");
    }
}

#[cfg(not(windows))]
pub unsafe fn install(_base: usize) {}

type LockFn = unsafe extern "system" fn(usize);
type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;

/// In place of the slot ensure: the body as it was, under the allocator's
/// own lock (recursive, so the helpers' own locking nests).
#[cfg(windows)]
unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    // SAFETY: stored before the detour was placed, never changed after.
    unsafe {
        let [object, lock, unlock] = [0, 1, 2].map(|i| LOCK_AT[i].load(Ordering::Relaxed));
        let lock: LockFn = std::mem::transmute(lock);
        let unlock: LockFn = std::mem::transmute(unlock);
        let original: SlotEnsureFn = std::mem::transmute(SLOT_ENSURE_ORIGINAL.load(Ordering::Acquire));
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

/// # Safety
/// As [`install`].
#[cfg(windows)]
unsafe fn range_allocator(base: usize) -> Result<(), String> {
    // Both sites compared before either is written.
    // SAFETY: inside the mapped image.
    let head = unsafe { std::slice::from_raw_parts((base + FREE_NODE_HEAD as usize) as *const u8, 9) };
    if head != FREE_NODE_OLD {
        return Err(format!("the free-node check at title+{FREE_NODE_HEAD:#x} is not as expected"));
    }
    LOCK_AT[0].store(base + ALLOCATOR_LOCK_OBJECT, Ordering::Relaxed);
    LOCK_AT[1].store(base + LOCK, Ordering::Relaxed);
    LOCK_AT[2].store(base + UNLOCK, Ordering::Relaxed);
    // SAFETY: the image's slot ensure, its prologue compared by `detour`
    // (whole instructions, no RIP-relative operand); no title thread runs.
    unsafe {
        winmac_loader::detour::detour(
            base + SLOT_ENSURE,
            &SLOT_ENSURE_ENTRY,
            &[],
            slot_ensure_locked as *const () as usize,
            &SLOT_ENSURE_ORIGINAL,
        )
    }
    .map_err(|e| format!("slot ensure not hooked: {e}"))?;
    if !winmac_loader::patch_code(base as u64, FREE_NODE_HEAD, &FREE_NODE_OLD, &FREE_NODE_NEW) {
        return Err("slot ensure locked, but the free-node check not patched".to_owned());
    }
    Ok(())
}

/// In place of the rain phase's prepare: as it was, then the height range
/// that goes with the view it copied.
#[cfg(windows)]
extern "system" fn rain_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 =
        unsafe { std::mem::transmute(RAIN_PREPARE_ORIGINAL.load(Ordering::Acquire)) };
    let result = original(phase);
    if phase != 0 {
        // SAFETY: two floats of the rain phase object, read as bits.
        let pair = unsafe { ((phase + RANGE_AT) as *const [u32; 2]).read_unaligned() };
        RANGE[0].store(pair[0], Ordering::Relaxed);
        RANGE[1].store(pair[1], Ordering::Relaxed);
    }
    result
}

/// In place of the rain phase's getter at the height-map build's two calls:
/// an address whose `RANGE_AT` is the copy.
#[cfg(windows)]
extern "system" fn rain_range_read() -> usize {
    (RANGE.as_ptr() as usize).wrapping_sub(RANGE_AT)
}

/// # Safety
/// As [`install`].
#[cfg(windows)]
unsafe fn rain_range(base: usize) -> Result<(), String> {
    for (rva, bytes) in RAIN_READS {
        // SAFETY: inside the mapped image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 5) } != bytes {
            return Err(format!("the height-map build's call at title+{rva:#x} is not as expected"));
        }
    }
    // SAFETY: the image's rain prepare, its prologue compared by `detour`.
    unsafe {
        winmac_loader::detour::detour(
            base + RAIN_PREPARE,
            &RAIN_PREPARE_ENTRY,
            &[],
            rain_prepared as *const () as usize,
            &RAIN_PREPARE_ORIGINAL,
        )
    }
    .map_err(|e| format!("rain prepare not hooked: {e}"))?;
    for (rva, bytes) in RAIN_READS {
        // SAFETY: a direct call of this image, compared above; the hook has
        // the getter's signature; no title thread runs.
        unsafe {
            winmac_loader::detour::call_site(base + rva, &bytes, rain_range_read as *const () as usize)
        }
        // The first call already changed: both reads must agree.
        .unwrap_or_else(|e| panic!("rain fix: call at title+{rva:#x} not changed after it was compared: {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_free_node_patch_is_one_byte_je_to_jbe() {
        assert_eq!(FREE_NODE_OLD[..7], FREE_NODE_NEW[..7]);
        assert_eq!((FREE_NODE_OLD[7], FREE_NODE_NEW[7]), (0x74, 0x76));
        assert_eq!(FREE_NODE_OLD[8], FREE_NODE_NEW[8]);
    }

    #[test]
    fn the_rain_reads_are_calls_of_one_getter() {
        let target = |(rva, b): (usize, [u8; 5])| {
            assert_eq!(b[0], 0xE8);
            (rva as i64 + 5 + i64::from(i32::from_le_bytes([b[1], b[2], b[3], b[4]]))) as usize
        };
        assert_eq!(target(RAIN_READS[0]), target(RAIN_READS[1]));
    }

    #[test]
    fn prologues_fit_a_detour() {
        assert!((5..=19).contains(&SLOT_ENSURE_ENTRY.len()));
        assert!((5..=19).contains(&RAIN_PREPARE_ENTRY.len()));
    }
}
