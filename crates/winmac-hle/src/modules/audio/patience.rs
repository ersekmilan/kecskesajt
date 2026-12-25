//! Keeps the title's sound output open over a short stall.
//!
//! The title waits up to 100 ms for each period's signal of its spatial audio stream. When one signal is later than
//! that, or a period cannot be written, it asks for the output to be made anew: every stream is let go, 100 ms are
//! slept and all is opened again, which is heard as a crackle and can stall the next period too. A console never
//! stalls that long; here it happens while the world loads. Such a request now counts only once the output has
//! taken nothing for `WINMAC_AUDIO_PATIENCE_MS` (`0`: at once, as the title does it). An output that is
//! really gone is still made anew then. Off unless `WINMAC_AUDIO_PATIENCE_MS` is set. Adapted from an earlier
//! GPL-3.0-or-later project (see NOTICE). Every request and every opening is in the log with its reason.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// The supported build: waits for the streams' signals; writes a period; opens the output.
const WAIT: (usize, &[u8]) = (0x43A_DE50, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53]);
const WRITE: (usize, &[u8]) = (0x43A_DF30, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55]);
const OPEN: (usize, &[u8]) = (0x43A_EA20, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55]);

static WAIT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static WRITE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OPEN_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// When the output last took a period or was opened, in milliseconds of `now`.
static GOOD: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);
static OPENED: AtomicU64 = AtomicU64::new(0);

/// The streams, and where the title wants to know that the output must be made anew.
type Step = extern "system" fn(usize, *mut u8) -> u8;
type Open = extern "system" fn(usize) -> u8;

fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn patience() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        let set = std::env::var("WINMAC_AUDIO_PATIENCE_MS").ok().and_then(|v| v.trim().parse().ok());
        set.unwrap_or(0).min(10_000)
    })
}

/// Whether a request to make the output anew is put off, `quiet` ms after it last took a period.
fn put_off(quiet: u64, patience: u64) -> bool {
    quiet < patience
}

fn asked(reason: &'static str, restart: *mut u8) {
    let quiet = now().saturating_sub(GOOD.load(Ordering::Relaxed));
    let kept = put_off(quiet, patience());
    let count = if kept { KEPT.fetch_add(1, Ordering::Relaxed) + 1 } else { 0 };
    // The first ones, then every hundredth: a period that fails can fail again every 10 ms.
    if !kept || count <= 40 || count.is_multiple_of(100) {
        tracing::info!(reason, quiet_ms = quiet, kept, count, "sound output: the title asks for a new one");
    }
    if kept {
        // SAFETY: the caller's flag, which the title's function has just written.
        unsafe { restart.write(0) };
    }
}

extern "system" fn wait(streams: usize, restart: *mut u8) -> u8 {
    // SAFETY: stored by the detour before this could be reached.
    let original: Step = unsafe { std::mem::transmute(WAIT_ORIGINAL.load(Ordering::Acquire)) };
    let result = original(streams, restart);
    // SAFETY: the title's flag, written by its function.
    if unsafe { restart.read() } != 0 {
        asked("no signal for 100 ms", restart);
    }
    result
}

extern "system" fn write(streams: usize, restart: *mut u8) -> u8 {
    // SAFETY: as in `wait`.
    let original: Step = unsafe { std::mem::transmute(WRITE_ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: the caller's flag; it cleared it itself before this call.
    let before = unsafe { restart.read() };
    let result = original(streams, restart);
    // SAFETY: as above.
    if unsafe { restart.read() } == 0 {
        GOOD.store(now(), Ordering::Relaxed);
    } else if before == 0 {
        asked("a period could not be written", restart);
    }
    result
}

extern "system" fn open(engine: usize) -> u8 {
    // SAFETY: as in `wait`.
    let original: Open = unsafe { std::mem::transmute(OPEN_ORIGINAL.load(Ordering::Acquire)) };
    let from = now();
    let ok = original(engine);
    GOOD.store(now(), Ordering::Relaxed);
    let count = OPENED.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(count, ok = ok != 0, took_ms = now() - from, "sound output: opened");
    ok
}

/// Puts the three in place, where `WINMAC_AUDIO_PATIENCE_MS` asks for patience and all three are the code known.
///
/// # Safety
/// The title is mapped at `base` for `size` bytes and none of its threads runs yet.
pub unsafe fn install(base: usize, size: usize) {
    if patience() == 0 {
        return;
    }
    let hooks = [
        (WAIT, wait as *const () as usize, &WAIT_ORIGINAL),
        (WRITE, write as *const () as usize, &WRITE_ORIGINAL),
        (OPEN, open as *const () as usize, &OPEN_ORIGINAL),
    ];
    let known = hooks.iter().all(|&((rva, entry), _, _)| {
        // SAFETY: by contract, checked against the image's size first.
        rva + entry.len() <= size && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, entry.len()) } == entry
    });
    if !known {
        tracing::warn!("sound output: not the code of the supported build; WINMAC_AUDIO_PATIENCE_MS does nothing");
        return;
    }
    for ((rva, entry), hook, original) in hooks {
        // SAFETY: by contract; the entry's bytes are whole pushes no branch leads into.
        if let Err(error) = unsafe { winmac_loader::detour(base + rva, entry, &[], hook, original) } {
            tracing::warn!(?error, "sound output: not watched");
            return;
        }
    }
    tracing::info!(patience_ms = patience(), "sound output: kept over short stalls (WINMAC_AUDIO_PATIENCE_MS)");
}

#[cfg(test)]
mod tests {
    use super::put_off;

    #[test]
    fn a_short_stall_keeps_the_output_and_a_dead_one_does_not() {
        assert!(put_off(100, 1_000));
        assert!(put_off(999, 1_000));
        assert!(!put_off(1_000, 1_000));
        // Off: as the title does it.
        assert!(!put_off(0, 0));
    }
}
