//! Split a large streamed 2D level at macro-tile rows (inspired by upstream revision a23390a7).
//! Use three persistent helpers, independent of the render workers. A competing
//! storage read runs inline instead of waiting for somebody else's texture.

use std::sync::{Mutex, OnceLock};

use rayon::{ThreadPool, ThreadPoolBuilder};
use winmac_formats::texture::{Error, Layout};

const MIN_BYTES: usize = 2 << 20;
static POOL: OnceLock<Option<ThreadPool>> = OnceLock::new();
static BUSY: Mutex<()> = Mutex::new(());

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("WINMAC_MIP_BANDS"))
}

/// Only the tight, single-image staging slices of rows_of. None means
/// use the normal walk. No slice escapes the scope, even on error.
pub(super) fn try_detile(
    layout: &Layout,
    tiled: &[u8],
    level: u32,
    slice: u32,
    out: &mut [u8],
) -> Option<Result<(), Error>> {
    let mip = layout.mips.get(level as usize)?;
    let row = mip.width as usize * layout.desc.element_bytes as usize;
    let height = mip.height as usize;
    let block = layout.block[1] as usize;
    if out.len() < MIN_BYTES
        || mip.depth != 1
        || mip.tail.is_some()
        || height <= block
        || row.checked_mul(height)? != out.len()
    {
        return None;
    }
    let _busy = BUSY.try_lock().ok()?;
    let pool = POOL
        .get_or_init(|| {
            ThreadPoolBuilder::new()
                .num_threads(3)
                .thread_name(|i| format!("winmac mip {i}"))
                .build()
                .map_err(|e| tracing::warn!(%e, "mip helpers unavailable, detiling inline"))
                .ok()
        })
        .as_ref()?;
    let rows = height.div_ceil(4).next_multiple_of(block);
    let mut results = [Ok(()); 3];
    let mut chunks = out.chunks_mut(rows * row);
    let first = chunks.next()?;
    let copy = |i: usize, dst: &mut [u8]| {
        let start = i * rows;
        layout.detile_rows_band(
            tiled,
            level,
            slice,
            dst,
            row,
            start as u32..(start + rows).min(height) as u32,
        )
    };
    let local = pool.in_place_scope(|scope| {
        for (i, (dst, result)) in chunks.zip(&mut results).enumerate() {
            scope.spawn(move |_| *result = copy(i + 1, dst));
        }
        copy(0, first)
    });
    Some(local.and_then(|()| results.into_iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use winmac_formats::texture::{Desc, Dimension, Swizzle};

    fn layout(width: u32, height: u32, depth: u32, block: u32) -> Layout {
        Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width,
            height,
            depth,
            mips: 3,
            element_bytes: if block == 4 { 16 } else { 4 },
            block,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap()
    }

    #[test]
    fn bands_match_serial_including_partial_blocks_and_array_slices() {
        for (l, level, slice) in [(layout(2048, 1024, 1, 1), 0, 0), (layout(4111, 2123, 2, 4), 1, 1)] {
            let src: Vec<u8> = (0..l.size).map(|i| (i ^ (i >> 11) ^ (i >> 18)) as u8).collect();
            let (row, bytes, _) = super::super::rows_of(&l, level);
            let mut expected = vec![0; bytes as usize];
            l.detile(&src, level, slice, &mut expected, row as usize, bytes as usize)
                .unwrap();
            let mut actual = vec![0x55; expected.len()];
            assert_eq!(try_detile(&l, &src, level, slice, &mut actual), Some(Ok(())));
            assert!(actual == expected);
            assert_eq!(
                try_detile(&l, &[], level, slice, &mut actual),
                Some(Err(Error::TooSmall))
            );
            assert!(actual == expected);
            assert_eq!(try_detile(&l, &src, level, slice, &mut actual[1..]), None);
            assert_eq!(try_detile(&l, &src, level, slice, &mut actual[..1024]), None);
            let _busy = BUSY.lock().unwrap();
            assert_eq!(try_detile(&l, &src, level, slice, &mut actual), None);
        }
    }

    #[test]
    #[ignore = "timing on synthetic texture data"]
    fn mip_band_timing() {
        use std::time::Instant;
        for (w, h) in [(1024, 1024), (2048, 1024), (2048, 2048), (4096, 4096)] {
            let l = layout(w, h, 1, 4);
            let src = vec![123; l.size as usize];
            let (row, bytes, _) = super::super::rows_of(&l, 0);
            let mut dst = vec![0; bytes as usize];
            let mut times = [Vec::new(), Vec::new()];
            for i in 0..64 {
                for mode in [i % 2, 1 - i % 2] {
                    let start = Instant::now();
                    if mode == 1
                        && let Some(result) = try_detile(&l, &src, 0, 0, &mut dst)
                    {
                        result.unwrap();
                    } else {
                        l.detile(&src, 0, 0, &mut dst, row as usize, bytes as usize).unwrap();
                    }
                    std::hint::black_box(&dst);
                    times[mode].push(start.elapsed().as_micros());
                }
            }
            let us = times.map(|mut v| {
                v.sort_unstable();
                (v[32], v[57])
            });
            eprintln!("{w}x{h} BC7 median/p90 us [serial, switch]: {us:?}");
        }
    }
}
