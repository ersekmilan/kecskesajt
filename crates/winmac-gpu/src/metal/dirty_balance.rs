//! Balance dirty texture preparation while preserving the stream's upload order.

/// Estimate bytes touched, not bytes guaranteed to reach the GPU. Dirty ranges
/// have absolute, half-open addresses. First use, untracked memory and a mip
/// reveal with no ranges can all require inspecting the whole layout.
pub(super) fn estimate(
    full: u64,
    tracked: bool,
    tried: bool,
    copy: &[(usize, usize)],
    zero: &[(usize, usize)],
) -> u64 {
    let full = full.max(1);
    if !tracked || !tried || (copy.is_empty() && zero.is_empty()) {
        return full;
    }
    let mut bytes = 0u64;
    for &(start, end) in copy.iter().chain(zero) {
        bytes = bytes.saturating_add(end.saturating_sub(start) as u64);
        if bytes >= full {
            return full;
        }
    }
    if bytes == 0 { full } else { bytes }
}

/// The pixel scheduler already fixed the order of uploads. Move only the
/// boundaries between its buckets. Try the lower bound, then half the gap
/// to the old peak. Keep the original partition unless the peak falls.
pub(super) fn rebalance(buckets: &mut [Vec<usize>], weight: impl Fn(usize) -> u64) {
    let n = buckets.len();
    let count = buckets.iter().map(Vec::len).sum::<usize>();
    if !(2..=8).contains(&n) || count <= n {
        return;
    }
    let mut jobs = Vec::with_capacity(count);
    let (mut total, mut largest, mut peak) = (0u64, 0u64, 0u64);
    for bucket in buckets.iter() {
        let mut load = 0u64;
        for &id in bucket {
            let bytes = weight(id);
            jobs.push((id, bytes));
            largest = largest.max(bytes);
            load = load.saturating_add(bytes);
        }
        total = total.saturating_add(load);
        peak = peak.max(load);
    }
    let lower = largest.max(total.div_ceil(n as u64));
    if lower >= peak || total == u64::MAX {
        return;
    }
    for limit in [lower, lower + (peak - lower) / 2] {
        let mut ends = [0usize; 8];
        let mut start = 0;
        for (i, end) in ends[..n].iter_mut().enumerate() {
            // Leave at least one job per remaining worker.
            let stop = count - (n - i - 1);
            let mut load = 0;
            while start < stop && jobs[start].1 <= limit - load {
                load += jobs[start].1;
                start += 1;
            }
            *end = start;
        }
        if start == count {
            let mut first = 0;
            for (bucket, end) in buckets.iter_mut().zip(ends) {
                bucket.clear();
                bucket.extend(jobs[first..end].iter().map(|&(id, _)| id));
                first = end;
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_count_copy_and_zero_but_never_discount_first_use() {
        let copy = [(8192, 12288), (16384, 20480)];
        let zero = [(24576, 26624)];
        for (tracked, tried) in [(false, false), (false, true), (true, false)] {
            assert_eq!(estimate(65536, tracked, tried, &copy, &zero), 65536);
        }
        assert_eq!(estimate(65536, true, true, &copy, &zero), 10240);
        assert_eq!(estimate(65536, true, true, &[], &zero), 2048);
        assert_eq!(estimate(65536, true, true, &[], &[]), 65536);
        assert_eq!(estimate(4096, true, true, &copy, &zero), 4096);
    }

    #[test]
    fn eight_equal_textures_with_two_full_uploads() {
        let mut buckets = [vec![0, 2, 4, 6], vec![1, 3, 5, 7]];
        let bytes = |id| estimate(65536, true, id != 0 && id != 2, &[(0, 4096)], &[]);
        let peak = |bins: &[Vec<usize>]| {
            bins.iter()
                .map(|b| b.iter().copied().map(bytes).sum::<u64>())
                .max()
                .unwrap()
        };
        assert_eq!(peak(&buckets), 136 * 1024);
        rebalance(&mut buckets, bytes);
        assert_eq!(peak(&buckets), 88 * 1024);
        assert_eq!(buckets, [vec![0], vec![2, 4, 6, 1, 3, 5, 7]]);
    }

    #[test]
    fn order_and_peak_hold_for_two_to_eight_workers() {
        for n in 2..=8 {
            for count in n..=96 {
                let mut bins: Vec<Vec<usize>> =
                    (0..n).map(|i| (i..count).step_by(n).collect()).collect();
                let old = bins.clone();
                let bytes = |i: usize| 1u64 << ((i * 31 + count) % 12);
                let peak = |b: &[Vec<usize>]| {
                    b.iter()
                        .map(|v| v.iter().copied().map(bytes).sum::<u64>())
                        .max()
                        .unwrap()
                };
                rebalance(&mut bins, bytes);
                assert!(bins.iter().all(|b| !b.is_empty()));
                assert!(old.iter().flatten().eq(bins.iter().flatten()));
                assert!(old == bins || peak(&bins) < peak(&old));
            }
        }
    }
}
