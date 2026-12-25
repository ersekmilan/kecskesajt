//! Spread the sixteen typed-view shards over thirty presents. Keep texture
//! eviction's global byte thresholds and age ordering intact.

pub(crate) const SHARDS: usize = u16::BITS as usize;

/// One bit for each shard due in this batch. The async worker can receive
/// several presents at once. Combining their masks visits each shard at most
/// once and never loses a turn when the worker falls behind.
pub(super) fn due(presents: &[(u64, u64)], spread: bool, periodic: bool, pressure: bool) -> u16 {
    if pressure || (!spread && periodic) {
        return u16::MAX;
    }
    if !spread {
        return 0;
    }
    let mut mask = 0;
    for &(frame, _) in presents {
        let phase = (frame % 30) as usize;
        // On phases 0 and 15 the texture sweep is due and both quotients agree.
        let shard = phase * SHARDS / 30;
        if (phase + 1) * SHARDS / 30 != shard {
            mask |= 1u16 << shard;
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shard_once_in_any_thirty_frames_away_from_texture_sweeps() {
        for start in 0..30 {
            let mut seen = 0;
            for frame in start..start + 30 {
                let mask = due(&[(frame, 0)], true, frame % 30 == 0, false);
                assert!(mask.count_ones() <= 1);
                if frame % 15 == 0 {
                    assert_eq!(mask, 0);
                }
                assert_eq!(seen & mask, 0);
                seen |= mask;
            }
            assert_eq!(seen, u16::MAX);
        }
    }

    #[test]
    fn pressure_and_default_keep_the_full_pass() {
        for frame in 1..=60 {
            let periodic = frame % 30 == 0;
            let presents = [(frame, 0)];
            assert_eq!(
                due(&presents, false, periodic, false),
                if periodic { u16::MAX } else { 0 }
            );
            for spread in [true, false] {
                assert_eq!(due(&presents, spread, periodic, true), u16::MAX);
            }
        }
    }

    #[test]
    fn coalesced_presents_cover_wraparound_and_duplicate_phases() {
        let batch = [(29, 4), (30, 6), (31, 6), (61, 9)];
        assert_eq!(due(&batch, true, true, false), 0x8001);
        let long: Vec<_> = (7..100).map(|f| (f, 1)).collect();
        assert_eq!(due(&long, true, true, false), u16::MAX);
    }
}
