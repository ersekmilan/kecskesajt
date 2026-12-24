//! Read PadHaptics and optionally observe the separate scanner groups.
//! Series layout from earlier GPL-3.0-or-later projects (see NOTICE).
//! The final mix is never read.
#[path = "pad_speaker.rs"]
mod speaker;
#[cfg(windows)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(windows)]
use winmac_gpu::dualsense;

#[cfg(windows)]
pub(super) fn requested() -> bool {
    let flag = |k| std::env::var(k).ok();
    flag("WINMAC_DUALSENSE_AUDIO").as_deref() == Some("1")
        && flag("WINMAC_DUALSENSE").as_deref() == Some("1")
        && flag("WINMAC_DUALSENSE_FEEDBACK").as_deref() != Some("0")
        && flag("WINMAC_HOST_PADS").as_deref() != Some("0")
}

fn selected(groups: usize, count: u32, id: u16, group: usize) -> bool {
    groups != 0
        && id != u16::MAX
        && u32::from(id) < count
        && groups.checked_add(usize::from(id) * 0x820) == Some(group)
}

// SAFETY: group is live for this mix step. Its non-null channel buffers
// each hold one complete 256-sample block, owned by the mixer thread.
unsafe fn read_group(group: *const u8, send: impl FnOnce(&[f32; 256], &[f32; 256])) {
    // SAFETY: only the stereo PadHaptics layout reaches this reader.
    unsafe {
        if group.is_null() || group.add(0x7d0).cast::<u32>().read_unaligned() != 2 {
            return;
        }
        let buffers = group.add(0x670).cast::<*const [f32; 256]>();
        let (left, right) = (buffers.read_unaligned(), buffers.add(1).read_unaligned());
        if !left.is_null() && !right.is_null() && left.is_aligned() && right.is_aligned() {
            send(&*left, &*right);
        }
    }
}

#[cfg(windows)]
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static BASE: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
const MANAGER: usize = 0xa92_4088;
#[cfg(windows)]
const GROUP_ID: usize = 0xaa3_6944;

#[cfg(windows)]
unsafe extern "system" fn output(group: usize) -> usize {
    if let Some(connection) = dualsense::audio_connection() {
        let base = BASE.load(Ordering::Acquire);
        // SAFETY: the manager, group table and id belong to this build and
        // are live on its mixer thread. Compare identity before reading audio.
        unsafe {
            let manager = ((base + MANAGER) as *const *const u8).read_volatile();
            if !manager.is_null() {
                let id = ((base + GROUP_ID) as *const u16).read_volatile();
                let count = manager.add(0x14).cast::<u32>().read_unaligned();
                let groups = manager.add(0x18).cast::<usize>().read_unaligned();
                speaker::observe(base, groups, count, group, connection);
                if selected(groups, count, id, group) {
                    read_group(group as *const u8, |left, right| {
                        dualsense::pad_audio(connection, left, right)
                    });
                }
            }
        }
    }
    // SAFETY: the loader publishes the original procedure before redirecting.
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(
            ORIGINAL.load(Ordering::Acquire),
        )
    };
    // SAFETY: the arguments, return type and mixer state are unchanged.
    unsafe { original(group) }
}

/// # Safety
/// Called only for the bound title image before any title thread runs.
#[cfg(windows)]
pub(super) unsafe fn install(image: &winmac_loader::LoadedImage) -> anyhow::Result<()> {
    const STEP: u32 = 0x4e5_9960;
    const ENTRY: &[u8] = &[
        0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xa0, 0, 0, 0, 0x48, 0x8b, 0xb1, 0xb0, 7, 0, 0,
    ];
    for offset in [MANAGER, GROUP_ID] {
        anyhow::ensure!(
            image.info().sections.iter().any(|s| {
                s.characteristics & 0x6000_0000 == 0x4000_0000
                    && s.rva as usize <= offset
                    && (s.rva as usize + s.virtual_size as usize) >= offset + 8
            }),
            "mixer globals unavailable"
        );
    }
    let entry = image.code_address(STEP)?;
    image.code_address(STEP + ENTRY.len() as u32 - 1)?;
    BASE.store(image.base(), Ordering::Release);
    // SAFETY: full non-relative instructions, exact ABI and pre-start install.
    unsafe { winmac_loader::detour(entry, ENTRY, &[], output as *const () as usize, &ORIGINAL)? };
    dualsense::Observer::Audio.installed();
    // SAFETY: still before startup on the same verified image. Leave the
    // independent haptic observer available if speaker checks fail.
    if let Err(e) = unsafe { speaker::install(image) } {
        eprintln!("DualSense      scanner observer unavailable ({e})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_audio_selects_only_the_requested_live_stereo_group() {
        assert!(selected(100, 2, 1, 100 + 0x820));
        assert!(!selected(100, 2, 1, 100));
        assert!(!selected(100, 1, 1, 100 + 0x820));
        assert!(!selected(usize::MAX, 2, 1, 0x81f));
        assert!(!selected(0, 100, 2, 0));
        assert!(!selected(1, 65536, u16::MAX, 1 + 65535 * 0x820));
        let left = [0.25f32; 256];
        let right = [-0.5f32; 256];
        let mut group = [0u8; 0x820];
        group[0x670..0x678].copy_from_slice(&(left.as_ptr() as usize).to_ne_bytes());
        group[0x678..0x680].copy_from_slice(&(right.as_ptr() as usize).to_ne_bytes());
        let mut seen = 0;
        for channels in [0u32, 1, 2, 4] {
            group[0x7d0..0x7d4].copy_from_slice(&channels.to_ne_bytes());
            // SAFETY: the fixture and its stereo buffers outlive the read.
            unsafe {
                read_group(group.as_ptr(), |l, r| {
                    assert_eq!((l[255], r[0]), (0.25, -0.5));
                    seen += 1;
                })
            };
        }
        assert_eq!(seen, 1);
    }
}
