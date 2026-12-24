use super::MetalHeap;
use crate::descriptor::pool;
use rayon::prelude::*;
use std::sync::OnceLock;

impl MetalHeap {
    pub(crate) fn sync_batches(&self, ranges: &[(u32, u32)], start: u64, step: u64) {
        static ASSIST: OnceLock<bool> = OnceLock::new();
        let assist = *ASSIST.get_or_init(|| crate::switch::on("WINMAC_METAL_HEAP_ASSIST"));
        dispatch(ranges, assist, pool::get, |batch| {
            self.sync_ranges(batch, start, step)
        });
    }
}

fn dispatch<'pool>(
    ranges: &[(u32, u32)],
    assist: bool,
    helpers: impl FnOnce() -> Option<&'pool pool::Pool>,
    sync: impl Fn(&[(u32, u32)]) + Sync,
) {
    if ranges.is_empty() {
        return;
    }
    if assist {
        let slots: u64 = ranges
            .iter()
            .map(|&(first, last)| u64::from(last - first))
            .sum();
        if slots <= 4096 {
            sync(ranges);
            return;
        }
        if let Some(pool) = helpers() {
            let chunk = ranges.len().div_ceil(pool.threads() * 2);
            pool.run(ranges.len().div_ceil(chunk), &|index| {
                let first = index * chunk;
                sync(&ranges[first..(first + chunk).min(ranges.len())]);
            });
            return;
        }
    }
    let workers = rayon::current_num_threads().clamp(1, 6);
    ranges
        .par_chunks(ranges.len().div_ceil(workers))
        .for_each(&sync);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{View, record_entry};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn small_passes_stay_on_the_caller_without_starting_helpers() {
        let caller = std::thread::current().id();
        let ranges = [(0, 1024), (1024, 2048), (2048, 3072), (3072, 4096)];
        dispatch(&[], true, || panic!(), |_| panic!());
        let calls = AtomicUsize::new(0);
        dispatch(
            &ranges,
            true,
            || panic!(),
            |batch| {
                assert_eq!(caller, std::thread::current().id());
                assert_eq!(batch, ranges);
                calls.fetch_add(1, Ordering::Relaxed);
            },
        );
        assert_eq!(calls.into_inner(), 1);
    }

    #[test]
    fn uneven_ranges_run_once_with_or_without_helpers() {
        let ranges: Vec<_> = (0..19)
            .map(|index| (index * 512, index * 512 + 500))
            .collect();
        let pool = pool::Pool::new(4);
        for assist in [false, true] {
            for helpers in [None, Some(&pool)] {
                let seen = [const { AtomicUsize::new(0) }; 19];
                dispatch(
                    &ranges,
                    assist,
                    || helpers,
                    |batch| {
                        for &(first, last) in batch {
                            assert_eq!(last, first + 500);
                            seen[first as usize / 512].fetch_add(1, Ordering::Relaxed);
                        }
                    },
                );
                assert_eq!(seen.map(AtomicUsize::into_inner), [1; 19]);
            }
        }
    }

    fn sampler() -> [u32; 4] {
        let mut record = [0; 4];
        record_entry(
            record.as_mut_ptr() as u64,
            View::Sampler([0x15, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 13.0f32.to_bits()]),
        );
        record
    }

    #[test]
    fn metal_ranges_update_and_clear_only_selected_slots() {
        let Some(heap) = MetalHeap::new(true, 8192) else {
            println!("SKIPPED: no Metal bridge");
            return;
        };
        let record = sampler();
        let key = u64::from(record[2]) << 32 | u64::from(record[1]);
        let mut records = vec![record; 8192];
        let ranges = [(0, 2048), (2048, 4096), (4097, 6144), (6144, 8191)];
        heap.sync_batches(&ranges, records.as_ptr() as u64, 16);
        for (index, slot) in heap.keys.iter().enumerate() {
            let expected = if index == 4096 || index == 8191 {
                0
            } else {
                key
            };
            assert_eq!(slot.load(Ordering::Acquire), expected, "slot {index}");
        }
        records.fill([0; 4]);
        heap.sync_batches(&ranges, records.as_ptr() as u64, 16);
        assert!(
            heap.keys
                .iter()
                .all(|slot| slot.load(Ordering::Acquire) == 0)
        );
    }

    #[test]
    #[ignore = "release timing with the Metal bridge and heap thread pool"]
    fn metal_heap_sync_timing() {
        use std::time::Instant;
        let pool = pool::get().expect("set WINMAC_HEAP_LOCKS=1 and WINMAC_HEAP_SYNC_THREADS=4");
        let heap = MetalHeap::new(true, 32768).expect("load the Metal bridge");
        let record = sampler();
        println!(
            "helpers including caller={} rayon={}",
            pool.threads(),
            rayon::current_num_threads()
        );
        for (count, stride) in [(4096, 0), (8192, 0), (32768, 0), (32768, 64), (32768, 8)] {
            let width = (count / 8).min(2048);
            let ranges: Vec<_> = (0..count)
                .step_by(width)
                .map(|first| (first as u32, (first + width) as u32))
                .collect();
            let empty = vec![[0u32; 4]; count];
            let mut written = empty.clone();
            if stride > 0 {
                for slot in written.iter_mut().step_by(stride) {
                    *slot = record;
                }
            }
            let mut samples = [Vec::new(), Vec::new()];
            let iterations = if stride == 0 { 200 } else { 20 };
            for round in 0..=12 {
                for assist in [round % 2 == 0, round % 2 != 0] {
                    let began = Instant::now();
                    for iteration in 0..iterations {
                        let records = if iteration % 2 == 0 { &written } else { &empty };
                        dispatch(
                            &ranges,
                            assist,
                            || Some(pool),
                            |batch| heap.sync_ranges(batch, records.as_ptr() as u64, 16),
                        );
                    }
                    if round != 0 {
                        samples[usize::from(assist)].push(began.elapsed().as_nanos() / iterations);
                    }
                }
            }
            println!("slots={count} stride={stride} ns/pass off/on={samples:?}");
        }
    }
}
