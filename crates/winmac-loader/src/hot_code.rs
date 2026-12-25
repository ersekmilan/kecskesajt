//! Four rewrites of hot title code for the supported build, adapted from earlier GPL-3.0-or-later projects (see
//! NOTICE). Each compares the title's bytes first and leaves any other code as it is. `WINMAC_HOT_CODE`: `1` all, or a
//! list of `lock,jobs,stream,prefetch`; unset or `0` none.
//!
//! - `lock` (the critical section's lock, +0x4b40): the spin phase retried a blind `lock cmpxchg` on the owner word, so
//!   every waiting core took the line exclusive. It now reads first and only exchanges on a free lock, and spins
//!   [`SPIN_CAP`] times at most before the title's own slow wait.
//! - `jobs` (the 2048-slot job queue's pop, +0x4d9da60): a `pause` before each retry.
//! - `stream` (the streaming bit's mark, +0x4d9edf0): the `lock or` only where the bit is not set yet.
//! - `prefetch` (the pre-render bucket's claim loop, +0x4eea9a0): the next record is prefetched.

use crate::detour::{DetourError, jump_stub, patch};

/// The most times the lock spins, whatever the lock's own count.
const SPIN_CAP: u32 = 1024;
/// The owner word of a free lock.
const LOCK_FREE: u64 = 0xffff_ffff_0000_0000;

const CRITICAL_SPIN_AT: usize = 0x4b8a;
/// Where the spin phase goes on: the slow wait, and the count's store once it has the lock.
const CRITICAL_SLOW: usize = 0x4bab;
const CRITICAL_ACQUIRED: usize = 0x4bdf;
const MPMC_POP_AT: usize = 0x4d9_da60;
const STREAM_BIT_AT: usize = 0x4d9_edf0;
const PREFETCH_AT: usize = 0x4ee_a9a0;

/// `test ebp, ebp; je slow; movabs r14, FREE; spin: mov rax, r14; lock cmpxchg [rsi], r15; je acquired;
/// call pause; dec ebp; jne spin`.
const CRITICAL_SPIN: [u8; 33] = [
    0x85, 0xed, 0x74, 0x1d, 0x49, 0xbe, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x4c, 0x89,
    0xf0, 0xf0, 0x4c, 0x0f, 0xb1, 0x3e, 0x74, 0x3d, 0xe8, 0x79, 0x6a, 0xf4, 0x04, 0xff, 0xcd, 0x75,
    0xed,
];
const CRITICAL_SLOW_HEAD: [u8; 13] = [
    0x49, 0xbe, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x4c, 0x39, 0xf3,
];
const CRITICAL_ACQUIRED_CODE: [u8; 7] = [
    0xc7, 0x46, 0x10, 0x01, 0x00, 0x00, 0x00,
];

/// The pop and the padding after it.
const MPMC_POP: [u8; 80] = [
    0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2, 0x41, 0x81, 0xe0, 0xff, 0x07, 0x00, 0x00, 0x8d,
    0x42, 0x01, 0x46, 0x8b, 0x4c, 0x81, 0x08, 0x41, 0x39, 0xc1, 0x75, 0x20, 0x89, 0xd0, 0xf0, 0x44,
    0x0f, 0xb1, 0x49, 0x04, 0x39, 0xc2, 0x75, 0xdb, 0x4a, 0x8b, 0x84, 0xc1, 0x08, 0x20, 0x00, 0x00,
    0x81, 0xc2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xc3, 0x79, 0xc2, 0x31, 0xc0,
    0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];
/// The same: not ready yet, `pause` and load the position again; exchange lost, `pause` and go on from what it found.
const MPMC_POP_PAUSED: [u8; 80] = [
    0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2, 0x41, 0x81, 0xe0, 0xff, 0x07, 0x00, 0x00, 0x8d,
    0x42, 0x01, 0x46, 0x8b, 0x4c, 0x81, 0x08, 0x41, 0x39, 0xc1, 0x75, 0x20, 0x89, 0xd0, 0xf0, 0x44,
    0x0f, 0xb1, 0x49, 0x04, 0x39, 0xc2, 0x75, 0x1a, 0x4a, 0x8b, 0x84, 0xc1, 0x08, 0x20, 0x00, 0x00,
    0x81, 0xc2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xc3, 0x78, 0x08, 0xf3, 0x90,
    0xeb, 0xbe, 0xf3, 0x90, 0xeb, 0xbd, 0x31, 0xc0, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];

const STREAM_BIT: [u8; 96] = [
    0x81, 0xe2, 0xff, 0xff, 0xff, 0x0f, 0x81, 0xfa, 0xff, 0xff, 0xff, 0x0f, 0x74, 0x3c, 0x89, 0xd0,
    0x48, 0x69, 0xc0, 0xcd, 0x49, 0x49, 0x10, 0x49, 0x89, 0xc0, 0x48, 0xc1, 0xe8, 0x2a, 0x49, 0xc1,
    0xe8, 0x25, 0x45, 0x69, 0xc8, 0xf7, 0x01, 0x00, 0x00, 0x44, 0x29, 0xca, 0x41, 0xb9, 0x01, 0x00,
    0x00, 0x00, 0x48, 0x8d, 0x14, 0x92, 0xc4, 0x42, 0x39, 0xf7, 0xc1, 0x48, 0xc1, 0xe2, 0x05, 0x48,
    0x8b, 0x4c, 0x11, 0x58, 0xf0, 0x44, 0x09, 0x04, 0x81, 0xc3, 0x48, 0x8b, 0x81, 0x78, 0x76, 0x00,
    0x00, 0xf0, 0x81, 0x88, 0x48, 0x49, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0xc3, 0xcc, 0xcc, 0xcc,
];
/// The same with `test [rcx+rax*4], r9d; jne ret` ahead of the `lock or`.
const STREAM_BIT_TESTED: [u8; 96] = [
    0x81, 0xe2, 0xff, 0xff, 0xff, 0x0f, 0x81, 0xfa, 0xff, 0xff, 0xff, 0x0f, 0x74, 0x3e, 0x89, 0xd0,
    0x48, 0x69, 0xc0, 0xcd, 0x49, 0x49, 0x10, 0x49, 0x89, 0xc0, 0x48, 0xc1, 0xe8, 0x2a, 0x49, 0xc1,
    0xe8, 0x25, 0x45, 0x69, 0xc8, 0xf7, 0x01, 0x00, 0x00, 0x44, 0x29, 0xca, 0x45, 0x31, 0xc9, 0x45,
    0x0f, 0xab, 0xc1, 0x48, 0x8d, 0x14, 0x92, 0x48, 0xc1, 0xe2, 0x05, 0x48, 0x8b, 0x4c, 0x11, 0x58,
    0x44, 0x85, 0x0c, 0x81, 0x75, 0x05, 0xf0, 0x44, 0x09, 0x0c, 0x81, 0xc3, 0x48, 0x8b, 0x81, 0x78,
    0x76, 0x00, 0x00, 0xf0, 0x81, 0x88, 0x48, 0x49, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0xc3, 0xcc,
];

const CLAIM_LOOP: [u8; 205] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0xb8, 0x01, 0x00,
    0x00, 0x00, 0x8b, 0x3d, 0xdc, 0x3a, 0x8c, 0x02, 0x48, 0x8b, 0x1d, 0xa9, 0x37, 0x8c, 0x02, 0xf0,
    0x0f, 0xc1, 0x01, 0x3b, 0x41, 0x04, 0x0f, 0x83, 0x8f, 0x00, 0x00, 0x00, 0x48, 0x89, 0xce, 0x4c,
    0x8d, 0x35, 0xfa, 0xe8, 0x18, 0xfb, 0x4c, 0x8d, 0x3d, 0x03, 0x45, 0x1a, 0xfb, 0x4c, 0x8d, 0x25,
    0x8c, 0x00, 0x00, 0x00, 0xeb, 0x1d, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xe8, 0xdb, 0xe8, 0x18, 0xfb, 0xb8, 0x01, 0x00, 0x00, 0x00, 0xf0, 0x0f, 0xc1, 0x06, 0x3b, 0x46,
    0x04, 0x73, 0x58, 0x89, 0xc0, 0x48, 0xc1, 0xe0, 0x05, 0xf6, 0x44, 0x03, 0x0c, 0x01, 0x74, 0x59,
    0x48, 0x8b, 0x14, 0x03, 0x48, 0x8b, 0x4a, 0x28, 0x48, 0x01, 0xd8, 0x41, 0x89, 0xf8, 0x4c, 0x8b,
    0x48, 0x10, 0x48, 0x8b, 0x01, 0x49, 0xc1, 0xe9, 0x08, 0x48, 0x8b, 0x40, 0x10, 0x4c, 0x39, 0xf0,
    0x74, 0xbe, 0x4c, 0x39, 0xf8, 0x74, 0x19, 0x4c, 0x39, 0xe0, 0x75, 0x1b, 0xe8, 0x2f, 0x00, 0x00,
    0x00, 0xeb, 0xb2, 0x66, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xe8, 0x8b, 0x44, 0x1a, 0xfb, 0xeb, 0x9e, 0xff, 0xd0, 0xeb, 0x9a, 0x48, 0x83, 0xc4, 0x28, 0x5b,
    0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f, 0xc3, 0x31, 0xd2, 0xeb, 0xa7,
];
/// The same with `prefetcht0 [rax+0x40]` in place of a register move that did nothing.
const CLAIM_LOOP_PREFETCHED: [u8; 205] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0xb8, 0x01, 0x00,
    0x00, 0x00, 0x8b, 0x3d, 0xdc, 0x3a, 0x8c, 0x02, 0x48, 0x8b, 0x1d, 0xa9, 0x37, 0x8c, 0x02, 0xf0,
    0x0f, 0xc1, 0x01, 0x3b, 0x41, 0x04, 0x0f, 0x83, 0x8f, 0x00, 0x00, 0x00, 0x48, 0x89, 0xce, 0x4c,
    0x8d, 0x35, 0xfa, 0xe8, 0x18, 0xfb, 0x4c, 0x8d, 0x3d, 0x03, 0x45, 0x1a, 0xfb, 0x4c, 0x8d, 0x25,
    0x8c, 0x00, 0x00, 0x00, 0xeb, 0x1d, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xe8, 0xdb, 0xe8, 0x18, 0xfb, 0xb8, 0x01, 0x00, 0x00, 0x00, 0xf0, 0x0f, 0xc1, 0x06, 0x3b, 0x46,
    0x04, 0x73, 0x58, 0x48, 0xc1, 0xe0, 0x05, 0x48, 0x01, 0xd8, 0x0f, 0x18, 0x48, 0x40, 0xf6, 0x40,
    0x0c, 0x01, 0x74, 0x55, 0x48, 0x8b, 0x10, 0x48, 0x8b, 0x4a, 0x28, 0x41, 0x89, 0xf8, 0x4c, 0x8b,
    0x48, 0x10, 0x48, 0x8b, 0x01, 0x49, 0xc1, 0xe9, 0x08, 0x48, 0x8b, 0x40, 0x10, 0x4c, 0x39, 0xf0,
    0x74, 0xbe, 0x4c, 0x39, 0xf8, 0x74, 0x19, 0x4c, 0x39, 0xe0, 0x75, 0x1b, 0xe8, 0x2f, 0x00, 0x00,
    0x00, 0xeb, 0xb2, 0x66, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xe8, 0x8b, 0x44, 0x1a, 0xfb, 0xeb, 0x9e, 0xff, 0xd0, 0xeb, 0x9a, 0x48, 0x83, 0xc4, 0x28, 0x5b,
    0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f, 0xc3, 0x31, 0xd2, 0xeb, 0xaa,
];

/// The spin phase's stand-in: RSI the lock, R15 the owner word wanted, EBP the lock's spin count; R14 and RAX are
/// free (the slow wait loads R14 again, nothing reads RAX).
fn critical_spin_stub(base: usize) -> Vec<u8> {
    let jump_to = |to: usize| {
        let mut jump = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [rip+0]
        jump.extend(to.to_le_bytes());
        jump
    };
    let mut code = vec![0x85, 0xed, 0x74, 0x00]; // test ebp, ebp; jz exhausted
    let to_exhausted = code.len() - 1;
    code.push(0xb8); // mov eax, SPIN_CAP
    code.extend(SPIN_CAP.to_le_bytes());
    code.extend([0x39, 0xc5, 0x0f, 0x47, 0xe8]); // cmp ebp, eax; cmova ebp, eax
    code.extend([0x49, 0xbe]); // movabs r14, LOCK_FREE
    code.extend(LOCK_FREE.to_le_bytes());
    let spin = code.len();
    code.extend([0x48, 0x8b, 0x06]); // mov rax, [rsi]
    code.extend([0x4c, 0x39, 0xf0, 0x75, 0x07]); // cmp rax, r14; jne pause
    code.extend([0xf0, 0x4c, 0x0f, 0xb1, 0x3e]); // lock cmpxchg [rsi], r15
    code.extend([0x74, 0x00]); // je acquired
    let to_acquired = code.len() - 1;
    code.extend([0xf3, 0x90, 0xff, 0xcd, 0x75]); // pause; dec ebp; jnz spin
    code.push((spin as isize - (code.len() + 1) as isize) as i8 as u8);
    let exhausted = code.len();
    code.extend(jump_to(base.wrapping_add(CRITICAL_SLOW)));
    let acquired = code.len();
    code.extend(jump_to(base.wrapping_add(CRITICAL_ACQUIRED)));
    code[to_exhausted] = (exhausted - (to_exhausted + 1)) as u8;
    code[to_acquired] = (acquired - (to_acquired + 1)) as u8;
    code
}

/// # Safety
/// As [`install`]; `rva` and `bytes` lie in the image.
unsafe fn holds(base: usize, rva: usize, bytes: &[u8]) -> Result<(), DetourError> {
    let at = base.wrapping_add(rva);
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(at as *const u8, bytes.len()) } == bytes {
        Ok(())
    } else {
        Err(DetourError::OtherCode(at))
    }
}

/// # Safety
/// As [`install`].
unsafe fn lock(base: usize) -> Result<(), DetourError> {
    // SAFETY: the caller's promise. The site is whole instructions that only its own loop branches into, the stub
    // keeps every register the two ways out read, and it leaves by jumps to them.
    unsafe {
        holds(base, CRITICAL_SLOW, &CRITICAL_SLOW_HEAD)?;
        holds(base, CRITICAL_ACQUIRED, &CRITICAL_ACQUIRED_CODE)?;
        jump_stub(base.wrapping_add(CRITICAL_SPIN_AT), &CRITICAL_SPIN, &critical_spin_stub(base))
    }
}

/// Which of the four `WINMAC_HOT_CODE` asks for.
fn asked(value: &str, name: &str) -> bool {
    value.trim() == "1" || value.split(',').any(|v| v.trim().eq_ignore_ascii_case(name))
}

/// Puts in the rewrites `WINMAC_HOT_CODE` names; `size` is the image's.
///
/// # Safety
/// The title's image is mapped at `base` for `size` bytes and stays mapped; no thread runs its code yet.
pub unsafe fn install(base: usize, size: usize) {
    let value = std::env::var("WINMAC_HOT_CODE").unwrap_or_default();
    if matches!(value.trim(), "" | "0") {
        return;
    }
    if size < PREFETCH_AT + CLAIM_LOOP.len() {
        tracing::warn!(size, "hot title code: the image is too small to be the known build");
        return;
    }
    let rewrite = |at: usize, old: &[u8], new: &[u8]| {
        // SAFETY: the caller's promise; a whole function or loop body with its padding, compared before the write.
        unsafe { patch(base + at, old, new) }
    };
    for name in ["lock", "jobs", "stream", "prefetch"].into_iter().filter(|n| asked(&value, n)) {
        let done = match name {
            // SAFETY: the caller's promise.
            "lock" => unsafe { lock(base) },
            "jobs" => rewrite(MPMC_POP_AT, &MPMC_POP, &MPMC_POP_PAUSED),
            "stream" => rewrite(STREAM_BIT_AT, &STREAM_BIT, &STREAM_BIT_TESTED),
            _ => rewrite(PREFETCH_AT, &CLAIM_LOOP, &CLAIM_LOOP_PREFETCHED),
        };
        match done {
            Ok(()) => tracing::info!("hot title code: {name} placed (WINMAC_HOT_CODE)"),
            Err(e) => tracing::warn!("hot title code: {name} left as it is: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    /// x86-64 code in executable memory, `pieces` at their offsets, traps between them.
    fn code(len: usize, pieces: &[(usize, &[u8])]) -> usize {
        // SAFETY: a fresh allocation, written before anything runs it.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE).cast::<u8>();
            assert!(!at.is_null());
            at.write_bytes(0xcc, len);
            for (offset, bytes) in pieces {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.add(*offset), bytes.len());
            }
            at as usize
        }
    }

    type Spin = unsafe extern "system" fn(*const u64, u64, u32, *mut u32) -> u32;

    /// The lock's spin phase between a prologue that loads its registers from (lock, owner word, count, left) and
    /// ends that answer 1 for the slow wait and 2 for the lock taken, patched as the title is.
    fn spin_phase() -> Spin {
        let entry = [
            0x55, 0x56, 0x41, 0x56, 0x41, 0x57, // push rbp; push rsi; push r14; push r15
            0x48, 0x89, 0xce, 0x49, 0x89, 0xd7, 0x44, 0x89, 0xc5, // mov rsi, rcx; mov r15, rdx; mov ebp, r8d
            0xe9, 0, 0, 0, 0, // jmp the spin phase
        ];
        let mut entry = entry.to_vec();
        let end = entry.len();
        entry[end - 4..].copy_from_slice(&((CRITICAL_SPIN_AT - end) as u32).to_le_bytes());
        let way_out = |head: &[u8], answer: u8| {
            let mut code = head.to_vec();
            code.extend([0x41, 0x89, 0x29, 0xb8, answer, 0, 0, 0]); // mov [r9], ebp; mov eax, answer
            code.extend([0x41, 0x5f, 0x41, 0x5e, 0x5e, 0x5d, 0xc3]); // pop r15; pop r14; pop rsi; pop rbp; ret
            code
        };
        let base = code(
            0x5000,
            &[
                (0, &entry),
                (CRITICAL_SPIN_AT, &CRITICAL_SPIN),
                (CRITICAL_SLOW, &way_out(&CRITICAL_SLOW_HEAD, 1)),
                (CRITICAL_ACQUIRED, &way_out(&CRITICAL_ACQUIRED_CODE, 2)),
            ],
        );
        // SAFETY: nothing runs the code yet; then a function of the signature given.
        unsafe {
            lock(base).unwrap();
            assert!(lock(base).is_err(), "patched once only");
            std::mem::transmute::<usize, Spin>(base)
        }
    }

    #[test]
    fn a_free_lock_is_taken_and_a_held_one_goes_to_the_slow_wait() {
        let spin = spin_phase();
        let want = 7u64 << 32 | 1;
        let run = |words: &[AtomicU64; 3], count| {
            let mut left = 0;
            // SAFETY: the lock's words outlive the call.
            let way = unsafe { spin(words.as_ptr().cast(), want, count, &mut left) };
            (way, left, words[0].load(Ordering::Relaxed))
        };
        let lock = |owner| [AtomicU64::new(owner), AtomicU64::new(0), AtomicU64::new(0)];
        assert_eq!(run(&lock(LOCK_FREE), 1000), (2, 1000, want));
        let held = 9u64 << 32 | 1;
        for count in [0, 1, 1000, SPIN_CAP, 100_000] {
            assert_eq!(run(&lock(held), count), (1, 0, held), "count {count}");
        }
        assert_eq!(run(&lock(LOCK_FREE), 0), (1, 0, LOCK_FREE), "no spin asked for: the slow wait");
    }

    #[test]
    fn the_lock_keeps_threads_apart() {
        let spin = spin_phase();
        let words = [AtomicU64::new(LOCK_FREE), AtomicU64::new(0), AtomicU64::new(0)];
        let inside = AtomicU32::new(0);
        let entered = AtomicU32::new(0);
        std::thread::scope(|s| {
            for id in 1..=4u64 {
                let (words, inside, entered) = (&words, &inside, &entered);
                s.spawn(move || {
                    for _ in 0..2000 {
                        let mut left = 0;
                        // SAFETY: as above.
                        while unsafe { spin(words.as_ptr().cast(), id << 32 | 1, 1000, &mut left) } != 2 {
                            std::thread::yield_now();
                        }
                        assert_eq!(inside.fetch_add(1, Ordering::AcqRel), 0);
                        entered.fetch_add(1, Ordering::Relaxed);
                        inside.fetch_sub(1, Ordering::AcqRel);
                        words[0].store(LOCK_FREE, Ordering::Release);
                    }
                });
            }
        });
        assert_eq!(entered.load(Ordering::Relaxed), 8000);
    }

    type Pop = unsafe extern "system" fn(*const AtomicU32) -> u64;

    #[test]
    fn the_job_queue_gives_every_job_once() {
        // The queue: the pop position at +4, a sequence number a slot at +8, the jobs at +0x2008.
        let queue: Vec<AtomicU32> = (0..(0x2008 + 2048 * 8) / 4 + 1).map(|_| AtomicU32::new(0)).collect();
        let fill = |jobs: u32| {
            queue[1].store(0, Ordering::Relaxed);
            for i in 0..2048u32 {
                queue[2 + i as usize].store(if i < jobs { i + 1 } else { i }, Ordering::Relaxed);
                queue[0x2008 / 4 + i as usize * 2].store(i + 1, Ordering::Relaxed);
            }
        };
        for body in [&MPMC_POP, &MPMC_POP_PAUSED] {
            // SAFETY: the title's leaf, a function of one pointer.
            let pop = unsafe { std::mem::transmute::<usize, Pop>(code(0x1000, &[(0, body)])) };
            fill(1500);
            let sum = AtomicU64::new(0);
            let taken = AtomicU32::new(0);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        loop {
                            // SAFETY: the queue outlives the threads.
                            let job = unsafe { pop(queue.as_ptr()) };
                            if job == 0 {
                                break;
                            }
                            sum.fetch_add(job, Ordering::Relaxed);
                            taken.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            assert_eq!((taken.load(Ordering::Relaxed), sum.load(Ordering::Relaxed)), (1500, 1500 * 1501 / 2));
            assert_eq!(queue[1].load(Ordering::Relaxed), 1500);
            assert_eq!(queue[2].load(Ordering::Relaxed), 0x800, "the slot is given back for the next round");
        }
    }

    #[test]
    fn a_streaming_bit_is_set_as_the_title_sets_it() {
        type Mark = unsafe extern "system" fn(*const u8, u32);
        // `marks` calls of one body: the words of the table every slot points to, and the whole-entity word.
        let run = |body: &[u8; 96], handles: &[u32]| {
            let table = vec![0u32; 1 << 15];
            let whole = vec![0u8; 0x10_4950];
            let mut slots = vec![0u8; 503 * 160 + 0x60];
            for slot in 0..503 {
                slots[slot * 160 + 0x58..][..8].copy_from_slice(&(table.as_ptr() as u64).to_le_bytes());
            }
            slots[0x7678..0x7680].copy_from_slice(&(whole.as_ptr() as u64).to_le_bytes());
            // SAFETY: the title's leaf; what it writes lies in `table` and `whole`.
            unsafe {
                let mark = std::mem::transmute::<usize, Mark>(code(0x1000, &[(0, body)]));
                for &h in handles {
                    mark(slots.as_ptr(), h);
                }
                let words = (0..table.len()).map(|i| table.as_ptr().add(i).read_volatile()).collect::<Vec<_>>();
                (words, whole.as_ptr().add(0x10_4948).cast::<u32>().read_unaligned())
            }
        };
        let handles: Vec<u32> = (0..20_000u32).map(|i| i.wrapping_mul(0x9e37_79b1) >> 4 & 0x0fff_fffe).collect();
        let twice = [&handles[..], &handles[..]].concat();
        let title = run(&STREAM_BIT, &twice);
        assert!(title.0.iter().any(|&w| w != 0) && title.1 == 0);
        assert!(run(&STREAM_BIT_TESTED, &twice) == title);
        assert_eq!(run(&STREAM_BIT_TESTED, &[0x0fff_ffff]).1, run(&STREAM_BIT, &[0x0fff_ffff]).1);
        assert_ne!(run(&STREAM_BIT, &[0x0fff_ffff]).1, 0);
    }

    #[test]
    fn the_switch_names_one_or_all() {
        assert!(asked("1", "lock") && asked("lock, Stream", "stream"));
        assert!(!asked("lock,stream", "jobs"));
    }
}
