//! Opt-in observation of the Series mixer. Scanner identities and selector
//! semantics cross-checked with earlier GPL-3.0-or-later projects (see NOTICE).
//! Preserve every original send. Never take the final mix or record samples.

#[path = "pad_mix.rs"]
mod mix;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Source {
    Front,
    World,
}

fn source(ids: [u16; 2], count: u32, groups: usize, group: usize) -> Option<Source> {
    if ids[0] == ids[1]
        || ids
            .iter()
            .any(|&id| id == 0 || id == u16::MAX || u32::from(id) >= count)
    {
        return None;
    }
    if super::selected(groups, count, ids[0], group) {
        Some(Source::Front)
    } else if super::selected(groups, count, ids[1], group) {
        Some(Source::World)
    } else {
        None
    }
}

// SAFETY: the mixer owns this live group and its 256-frame buffers through
// this call. The callback cannot keep a reference to the mono block.
unsafe fn mono(group: *const u8, send: impl FnOnce(&[f32; 256])) {
    if group.is_null() {
        return;
    }
    // SAFETY: same layout and lifetime as the stereo reader in pad_audio.
    unsafe {
        if group.add(0x7d0).cast::<u32>().read_unaligned() != 1 {
            return;
        }
        let buffer = group
            .add(0x670)
            .cast::<*const [f32; 256]>()
            .read_unaligned();
        if !buffer.is_null() && buffer.is_aligned() {
            send(&*buffer);
        }
    }
}

fn peak(samples: &[f32; 256]) -> f32 {
    samples
        .iter()
        .filter(|v| v.is_finite())
        .fold(0.0f32, |a, b| a.max(b.abs()))
}

// The front group feeds the world group. Keep the latter out during
// dispatch and through brief pauses. Silent front buffers must not win.
fn route(
    mode: u32,
    source: Source,
    peak: f32,
    now_ms: u64,
    quiet_until: &std::sync::atomic::AtomicU64,
) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    match (mode, source) {
        (1, Source::Front) | (2, Source::World) => true,
        (3, Source::Front) if peak > 0.0001 => {
            quiet_until.store(now_ms + 80, Relaxed);
            true
        }
        (3, Source::World) => now_ms >= quiet_until.load(Relaxed),
        _ => false,
    }
}

#[cfg(windows)]
mod live {
    use super::{mix, mono, peak, source};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use winmac_gpu::dualsense;

    const FRONT: usize = 0xaa3_692e;
    const WORLD: usize = 0xaa3_6930;
    static TRACE: AtomicBool = AtomicBool::new(false);
    static BLOCKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
    static PEAKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

    pub(super) fn tracing() -> bool {
        TRACE.load(Ordering::Relaxed)
    }

    fn report() {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let six = mix::VISITS.swap(0, Ordering::Relaxed);
            let copied = mix::COPIES.swap(0, Ordering::Relaxed);
            let blocks = BLOCKS.each_ref().map(|a| a.swap(0, Ordering::Relaxed));
            let peaks = PEAKS
                .each_ref()
                .map(|a| f32::from_bits(a.swap(0, Ordering::Relaxed)));
            if six != 0 || copied != 0 || blocks != [0; 3] {
                let time = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                eprintln!(
                    "DualSense speaker time={time} selector6_visits={six} copied={copied} pad_blocks={} peak={:.5} scanner_fe_blocks={} peak={:.5} scanner_pos_blocks={} peak={:.5}",
                    blocks[2], peaks[2], blocks[0], peaks[0], blocks[1], peaks[1]
                );
            }
        }
    }

    // SAFETY: called during the verified group's synchronous output step.
    pub(crate) unsafe fn observe(
        base: usize,
        groups: usize,
        count: u32,
        group: usize,
        connection: u64,
    ) {
        if !dualsense::Observer::Speaker.ready() {
            return;
        }
        let trace = tracing();
        if mix::selected(groups, count, group) {
            if trace || dualsense::speaker_enabled() {
                // SAFETY: verified registered group and live mono buffer.
                unsafe {
                    mono(group as *const u8, |block| {
                        if trace {
                            BLOCKS[2].fetch_add(1, Ordering::Relaxed);
                            PEAKS[2].fetch_max(peak(block).to_bits(), Ordering::Relaxed);
                        }
                        dualsense::speaker_audio(connection, block);
                    });
                }
            }
            return;
        }
        let mode = dualsense::scanner_mode();
        if !trace && mode == 0 {
            return;
        }
        // SAFETY: validated aligned globals on the verified build.
        let ids = [FRONT, WORLD].map(|rva| unsafe { ((base + rva) as *const u16).read_volatile() });
        let Some(kind) = source(ids, count, groups, group) else {
            return;
        };
        // SAFETY: this is one of the two live groups. Keep only statistics
        // or a bounded copy of the selected source.
        unsafe {
            mono(group as *const u8, |block| {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                static QUIET_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let now = if mode == 3 {
                    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
                } else {
                    0
                };
                let amplitude = if trace || mode == 3 { peak(block) } else { 0. };
                if trace {
                    BLOCKS[kind as usize].fetch_add(1, Ordering::Relaxed);
                    PEAKS[kind as usize].fetch_max(amplitude.to_bits(), Ordering::Relaxed);
                }
                if super::route(mode, kind, amplitude, now, &QUIET_UNTIL) {
                    dualsense::scanner_audio(connection, block);
                }
            });
        }
    }

    // SAFETY: exact Series build verified by run.rs, before any title thread.
    pub(crate) unsafe fn install(image: &winmac_loader::LoadedImage) -> anyhow::Result<()> {
        if std::env::var("WINMAC_DUALSENSE_SPEAKER").as_deref() != Ok("1") {
            return Ok(());
        }
        anyhow::ensure!(
            image.info().sections.iter().any(|s| {
                s.characteristics & 0x6000_0000 == 0x4000_0000
                    && s.rva as usize <= FRONT
                    && (s.rva as usize + s.virtual_size as usize) >= WORLD + 2
            }),
            "scanner globals unavailable"
        );
        // SAFETY: same verified image as the scanner observer. Keep scanner
        // playback independent if the title-specific extension is unavailable.
        if let Err(err) = unsafe { mix::install(image) } {
            eprintln!("DualSense speaker title mix unavailable: {err}");
        }
        if std::env::var("WINMAC_DUALSENSE_TRACE").as_deref() == Ok("1") {
            std::thread::Builder::new()
                .name("speaker-trace".into())
                .spawn(report)?;
            TRACE.store(true, Ordering::Relaxed);
        }
        dualsense::Observer::Speaker.installed();
        println!(
            "DualSense      scanner observer ready, selector trace={}",
            TRACE.load(Ordering::Relaxed)
        );
        Ok(())
    }
}

#[cfg(windows)]
pub(super) use live::{install, observe};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_selects_one_source_and_returns_after_dispatch() {
        use Source::{Front, World};
        let until = std::sync::atomic::AtomicU64::new(0);
        for (mode, front, world) in [(0, false, false), (1, true, false), (2, false, true), (4, false, false)] {
            assert_eq!(route(mode, Front, 0.5, 1, &until), front);
            assert_eq!(route(mode, World, 0.5, 1, &until), world);
        }
        assert!(!route(3, Front, 0., 0, &until));
        assert!(route(3, World, 0.4, 0, &until));
        assert!(route(3, Front, 0.2, 10, &until));
        assert!(!route(3, World, 0.5, 10, &until));
        assert!(route(3, Front, 0.3, 25, &until));
        assert!(!route(3, Front, 0., 70, &until));
        assert!(!route(3, World, 0.5, 104, &until));
        assert!(route(3, World, 0.5, 105, &until));
    }

    #[test]
    fn speaker_excludes_the_main_mix_duplicates_and_stale_ids() {
        let base = 4096;
        assert_eq!(source([1, 2], 3, base, base + 0x820), Some(Source::Front));
        assert_eq!(source([1, 2], 3, base, base + 0x1040), Some(Source::World));
        for bad in [[1, 1], [0, 1], [1, 0], [u16::MAX, 2]] {
            assert_eq!(source(bad, 3, base, base + 0x820), None);
        }
        assert_eq!(source([1, 2], 3, base, base), None);
        assert_eq!(source([1, 2], 2, base, base + 0x1040), None);
    }

    #[test]
    fn speaker_accepts_only_live_mono_and_measures_finite_samples() {
        let mut data = [0f32; 256];
        data[0] = f32::NAN;
        data[255] = -0.7;
        let mut group = [0u8; 0x820];
        let mut seen = 0;
        for channels in [0u32, 1, 2, 4] {
            group[0x7d0..0x7d4].copy_from_slice(&channels.to_ne_bytes());
            for ptr in [0, data.as_ptr() as usize, data.as_ptr() as usize + 1] {
                group[0x670..0x678].copy_from_slice(&ptr.to_ne_bytes());
                // SAFETY: fixture owns both buffers. Rejected pointers are never dereferenced.
                unsafe {
                    mono(group.as_ptr(), |block| {
                        assert_eq!(peak(block), 0.7);
                        seen += 1;
                    })
                }
            }
        }
        assert_eq!(seen, 1);
    }
}
