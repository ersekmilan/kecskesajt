//! DirectStorage RFC 1950 zlib inflation using `zlib-rs` + SIMD Adler-32 by
//! default (`WINMAC_DSTORAGE_ZLIB=0` or `miniz` falls back to `miniz_oxide`).
#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::RefCell;
use std::sync::OnceLock;

/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: i32 = 0x8007_000D_u32 as i32;

/// Whether DirectStorage zlib inflation uses `zlib-rs` with SIMD Adler-32.
/// On by default; set `WINMAC_DSTORAGE_ZLIB=0` or `miniz` to fall back to `miniz_oxide`.
pub(crate) fn use_zlib_rs_inflate() -> bool {
    static ZLIB_RS: OnceLock<bool> = OnceLock::new();
    *ZLIB_RS.get_or_init(|| {
        let off = std::env::var("WINMAC_DSTORAGE_ZLIB").is_ok_and(|v| {
            let v = v.trim();
            v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("miniz")
                || v.eq_ignore_ascii_case("miniz_oxide")
        });
        if off {
            tracing::info!(
                "WINMAC_DSTORAGE_ZLIB=miniz: DirectStorage zlib inflation uses miniz_oxide fallback"
            );
        }
        !off
    })
}

/// Inflates an RFC 1950 zlib stream into `out`, returning the bytes written.
pub(crate) fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, i32> {
    if use_zlib_rs_inflate() {
        inflate_zlib_rs(source, out)
    } else {
        inflate_miniz(source, out)
    }
}

fn inflate_miniz(source: &[u8], out: &mut [u8]) -> Result<usize, i32> {
    miniz_oxide::inflate::decompress_slice_iter_to_slice(out, std::iter::once(source), true, false)
        .map_err(|status| {
            tracing::debug!(?status, "dstorage: zlib stream");
            INVALID_DATA
        })
}

fn inflate_zlib_rs(source: &[u8], out: &mut [u8]) -> Result<usize, i32> {
    // RFC 1950 zlib stream: 2-byte header + raw deflate + 4-byte big-endian Adler-32.
    // DirectStorage `source_size` / `destination_size` are `u32`, so a single
    // `decompress` call sees the full input and output buffers at once.
    if source.len() < 6 || source.len() > u32::MAX as usize || out.len() > u32::MAX as usize {
        return Err(INVALID_DATA);
    }
    let cmf = source[0];
    let flg = source[1];
    // CM = 8 (deflate), CINFO <= 7 (<= 32 KiB window), FCHECK divisible by 31, FDICT = 0.
    if (cmf & 0x0f) != 8
        || (cmf >> 4) > 7
        || !((u16::from(cmf) << 8) | u16::from(flg)).is_multiple_of(31)
        || (flg & 0x20) != 0
    {
        tracing::debug!(cmf, flg, "dstorage: invalid zlib header");
        return Err(INVALID_DATA);
    }
    thread_local! {
        static STATE: RefCell<zlib_rs::Inflate> = RefCell::new(zlib_rs::Inflate::new(false, 15));
    }
    let (consumed, written) = STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.reset(false);
        match state.decompress(&source[2..], out, zlib_rs::InflateFlush::Finish) {
            Ok(zlib_rs::Status::StreamEnd) => {
                Ok((state.total_in() as usize, state.total_out() as usize))
            }
            Ok(status) => {
                tracing::debug!(?status, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
            Err(err) => {
                tracing::debug!(?err, msg = state.error_message(), "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })?;
    let trailer_pos = 2usize.checked_add(consumed).ok_or(INVALID_DATA)?;
    let Some(trailer) = source.get(trailer_pos..trailer_pos + 4) else {
        tracing::debug!(
            trailer_pos,
            len = source.len(),
            "dstorage: truncated zlib trailer"
        );
        return Err(INVALID_DATA);
    };
    let expected = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let actual = adler32_fast(&out[..written]);
    if actual != expected {
        tracing::debug!(expected, actual, "dstorage: zlib adler32 mismatch");
        return Err(INVALID_DATA);
    }
    Ok(written)
}

/// Fast Adler-32 over a complete output buffer. `zlib-rs 0.6.9` gates its NEON
/// path behind `target_arch = "aarch64"` and has no SSE2 path between AVX2 and
/// scalar (affecting Rosetta `x86_64`), so we dispatch to NEON on ARM64,
/// `zlib-rs` AVX2 on native x86_64, and a 4-lane vectorizable loop otherwise.
fn adler32_fast(data: &[u8]) -> u32 {
    #[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
    {
        adler32_neon(data)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("bmi2")
        {
            zlib_rs::adler32::adler32(1, data)
        } else {
            adler32_u32x4(data)
        }
    }
    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "arm64ec",
        target_arch = "x86_64"
    )))]
    {
        adler32_u32x4(data)
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec"))]
fn adler32_neon(data: &[u8]) -> u32 {
    use std::arch::aarch64::{
        vaddq_u32, vaddvq_u32, vdupq_n_u32, vget_low_u8, vget_low_u16, vld1q_u8, vld1q_u16,
        vmlal_high_u16, vmlal_u16, vmovl_high_u8, vmovl_u8, vpadalq_u16, vpaddlq_u8,
    };

    const BASE: u32 = 65521;
    const BASE64: u64 = BASE as u64;
    // 256 * 16 = 4096 bytes per chunk: max per-lane `v_ps` is 33.3M (< u32::MAX / 128).
    const CHUNK_BLOCKS: usize = 256;
    const CHUNK_BYTES: usize = CHUNK_BLOCKS * 16;

    let mut s1: u32 = 1;
    let mut s2: u32 = 0;

    let (big_chunks, after_big) = data.as_chunks::<CHUNK_BYTES>();
    let (tail_blocks, remainder) = after_big.as_chunks::<16>();

    // SAFETY: NEON is baseline on `aarch64` and `arm64ec`; every `[u8; 16]`
    // block has 16 bytes for `vld1q_u8`, and `w_lo`/`w_hi` point to 8-element `u16` arrays.
    unsafe {
        let w_lo = vld1q_u16([16u16, 15, 14, 13, 12, 11, 10, 9].as_ptr());
        let w_hi = vld1q_u16([8u16, 7, 6, 5, 4, 3, 2, 1].as_ptr());

        for chunk in big_chunks {
            let mut v_s1 = vdupq_n_u32(0);
            let mut v_ps = vdupq_n_u32(0);
            let mut v_s2 = vdupq_n_u32(0);
            for block in chunk.as_chunks::<16>().0 {
                let bytes = vld1q_u8(block.as_ptr());
                v_ps = vaddq_u32(v_ps, v_s1);
                v_s1 = vpadalq_u16(v_s1, vpaddlq_u8(bytes));
                let lo = vmovl_u8(vget_low_u8(bytes));
                let hi = vmovl_high_u8(bytes);
                v_s2 = vmlal_u16(v_s2, vget_low_u16(lo), vget_low_u16(w_lo));
                v_s2 = vmlal_high_u16(v_s2, lo, w_lo);
                v_s2 = vmlal_u16(v_s2, vget_low_u16(hi), vget_low_u16(w_hi));
                v_s2 = vmlal_high_u16(v_s2, hi, w_hi);
            }
            let sum_s1 = u64::from(vaddvq_u32(v_s1));
            let sum_ps = u64::from(vaddvq_u32(v_ps));
            let sum_s2 = u64::from(vaddvq_u32(v_s2));
            s2 = ((u64::from(s2)
                + (CHUNK_BYTES as u64) * u64::from(s1)
                + 16 * sum_ps
                + sum_s2)
                % BASE64) as u32;
            s1 = ((u64::from(s1) + sum_s1) % BASE64) as u32;
        }

        let tail_count = tail_blocks.len() as u64;
        if tail_count > 0 {
            let mut v_s1 = vdupq_n_u32(0);
            let mut v_ps = vdupq_n_u32(0);
            let mut v_s2 = vdupq_n_u32(0);
            for block in tail_blocks {
                let bytes = vld1q_u8(block.as_ptr());
                v_ps = vaddq_u32(v_ps, v_s1);
                v_s1 = vpadalq_u16(v_s1, vpaddlq_u8(bytes));
                let lo = vmovl_u8(vget_low_u8(bytes));
                let hi = vmovl_high_u8(bytes);
                v_s2 = vmlal_u16(v_s2, vget_low_u16(lo), vget_low_u16(w_lo));
                v_s2 = vmlal_high_u16(v_s2, lo, w_lo);
                v_s2 = vmlal_u16(v_s2, vget_low_u16(hi), vget_low_u16(w_hi));
                v_s2 = vmlal_high_u16(v_s2, hi, w_hi);
            }
            let sum_s1 = u64::from(vaddvq_u32(v_s1));
            let sum_ps = u64::from(vaddvq_u32(v_ps));
            let sum_s2 = u64::from(vaddvq_u32(v_s2));
            s2 = ((u64::from(s2) + 16 * tail_count * u64::from(s1) + 16 * sum_ps + sum_s2)
                % BASE64) as u32;
            s1 = ((u64::from(s1) + sum_s1) % BASE64) as u32;
        }
    }

    for &b in remainder {
        s1 += u32::from(b);
        if s1 >= BASE {
            s1 -= BASE;
        }
        s2 += s1;
        if s2 >= BASE {
            s2 -= BASE;
        }
    }
    (s2 << 16) | s1
}

#[cfg(any(test, not(any(target_arch = "aarch64", target_arch = "arm64ec"))))]
fn adler32_u32x4(data: &[u8]) -> u32 {
    const BASE: u32 = 65521;
    const BASE64: u64 = BASE as u64;
    const CHUNK_SIZE: usize = 5552 * 4;

    let mut a: u64 = 1;
    let mut b: u64 = 0;
    let mut a_vec = [0u32; 4];
    let mut b_vec = [0u32; 4];

    let (aligned, remainder) = data.split_at(data.len() - data.len() % 4);
    let (chunks, rem_chunk) = aligned.as_chunks::<CHUNK_SIZE>();
    for chunk in chunks {
        for g in chunk.as_chunks::<4>().0 {
            a_vec[0] += u32::from(g[0]);
            a_vec[1] += u32::from(g[1]);
            a_vec[2] += u32::from(g[2]);
            a_vec[3] += u32::from(g[3]);
            b_vec[0] += a_vec[0];
            b_vec[1] += a_vec[1];
            b_vec[2] += a_vec[2];
            b_vec[3] += a_vec[3];
        }
        b = (b + (CHUNK_SIZE as u64) * a) % BASE64;
        for v in &mut a_vec {
            *v %= BASE;
        }
        for v in &mut b_vec {
            *v %= BASE;
        }
    }
    for g in rem_chunk.as_chunks::<4>().0 {
        a_vec[0] += u32::from(g[0]);
        a_vec[1] += u32::from(g[1]);
        a_vec[2] += u32::from(g[2]);
        a_vec[3] += u32::from(g[3]);
        b_vec[0] += a_vec[0];
        b_vec[1] += a_vec[1];
        b_vec[2] += a_vec[2];
        b_vec[3] += a_vec[3];
    }
    b = (b + (rem_chunk.len() as u64) * a) % BASE64;
    for v in &mut a_vec {
        *v %= BASE;
    }
    for v in &mut b_vec {
        *v %= BASE;
    }

    let b_sum: u64 = b_vec.iter().map(|&v| u64::from(v)).sum();
    b += 4 * b_sum;
    b += BASE64 - u64::from(a_vec[1]);
    b += (BASE64 - u64::from(a_vec[2])) * 2;
    b += (BASE64 - u64::from(a_vec[3])) * 3;
    a += a_vec.iter().map(|&v| u64::from(v)).sum::<u64>();
    a %= BASE64;
    b %= BASE64;

    for &byte in remainder {
        a += u64::from(byte);
        if a >= BASE64 {
            a -= BASE64;
        }
        b += a;
        if b >= BASE64 {
            b -= BASE64;
        }
    }

    ((b as u32) << 16) | (a as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adler32_fast_matches_reference() {
        let mut state = 0x9e37_79b9u32;
        let data: Vec<u8> = (0..24_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();

        for len in (0..=257)
            .chain([4095, 4096, 4097, 5551, 5552, 5553, 22_207, 22_208, 22_209, 24_000])
        {
            let expected = zlib_rs::adler32::adler32(1, &data[..len]);
            assert_eq!(adler32_fast(&data[..len]), expected, "fast len={len}");
            assert_eq!(adler32_u32x4(&data[..len]), expected, "u32x4 len={len}");
        }
        // All-0xff worst case for chunk overflow bounds.
        let max_bytes = vec![0xffu8; 24_000];
        let expected = zlib_rs::adler32::adler32(1, &max_bytes);
        assert_eq!(adler32_fast(&max_bytes), expected);
        assert_eq!(adler32_u32x4(&max_bytes), expected);
    }

    #[test]
    fn inflate_zlib_rs_matches_miniz_and_rejects_corrupt_streams() {
        for len in [0usize, 1, 17, 1024, 65_536] {
            let plain: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
            let mut out_rs = vec![0u8; len + 16];
            let mut out_mz = vec![0u8; len + 16];
            let n_rs = inflate_zlib_rs(&packed, &mut out_rs).expect("zlib-rs inflate");
            let n_mz = inflate_miniz(&packed, &mut out_mz).expect("miniz inflate");
            assert_eq!(n_rs, n_mz);
            assert_eq!(&out_rs[..n_rs], &plain[..]);

            // Trailing bytes after the Adler-32 trailer are accepted as before.
            let mut with_tail = packed.clone();
            with_tail.extend_from_slice(&[0xaa, 0xbb, 0xcc]);
            assert_eq!(inflate_zlib_rs(&with_tail, &mut out_rs), Ok(len));
        }

        let plain = b"directstorage zlib verification payload".repeat(32);
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut out = vec![0u8; plain.len()];

        // Invalid header checksum.
        let mut bad_hdr = packed.clone();
        bad_hdr[1] ^= 0x01;
        assert_eq!(inflate_zlib_rs(&bad_hdr, &mut out), Err(INVALID_DATA));

        // Preset dictionary flag (FDICT = 0x20) rejected.
        let mut fdict = packed.clone();
        fdict[0] = 0x78;
        fdict[1] = 0xbb; // (0x78 << 8 | 0xbb) % 31 == 0, FDICT set
        assert_eq!(inflate_zlib_rs(&fdict, &mut out), Err(INVALID_DATA));

        // Truncated Adler-32 trailer.
        assert_eq!(
            inflate_zlib_rs(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );

        // Corrupted Adler-32 trailer.
        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 0x80;
        assert_eq!(inflate_zlib_rs(&bad_adler, &mut out), Err(INVALID_DATA));

        // Destination buffer too small.
        let mut short = vec![0u8; plain.len() - 1];
        assert_eq!(inflate_zlib_rs(&packed, &mut short), Err(INVALID_DATA));
    }

    #[test]
    #[ignore = "benchmarks miniz_oxide vs zlib-rs inflate throughput"]
    fn benchmark_zlib_inflate_ab() {
        let bcpack_tables: &[u8] = include_bytes!("../../../winmac-formats/src/bcpack-tables.bin");
        let dstorage_src: &[u8] = include_bytes!("dstorage.rs");

        // 256 KiB realistic mixed-entropy binary: short variable-length motifs,
        // structured records, and random bytes (~1.7x-2.1x at level 6).
        let mut mixed = Vec::with_capacity(256 * 1024);
        let mut rng = 0x1234_5678u32;
        let mut next_u32 = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng
        };
        let motifs: [[u8; 12]; 8] = std::array::from_fn(|m| {
            std::array::from_fn(|i| ((m * 31 + i * 17) ^ 0x5a) as u8)
        });
        while mixed.len() < 256 * 1024 {
            let r = next_u32();
            match r & 3 {
                0 => {
                    let m = &motifs[(r >> 2) as usize & 7];
                    let len = 4 + ((r >> 5) as usize % 9);
                    mixed.extend_from_slice(&m[..len]);
                }
                1 => {
                    let base = ((r >> 4) & 0xff) as u8;
                    for k in 0..8u8 {
                        mixed.push(base.wrapping_add(k));
                    }
                }
                _ => {
                    mixed.extend_from_slice(&r.to_le_bytes());
                }
            }
        }
        mixed.truncate(256 * 1024);

        // 256 KiB incompressible PRNG payload compressed at level 1 (Huffman literals).
        let mut state = 0x88_2231u32;
        let literals: Vec<u8> = (0..256 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();

        let mut stock_inflater = zlib_rs::Inflate::new(true, 15);
        let mut run = |name: &str, plain: &[u8], level: u8, iters: usize| {
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(plain, level);
            let mut out_miniz = vec![0u8; plain.len()];
            let mut out_rs = vec![0u8; plain.len()];
            let mut out_stock = vec![0u8; plain.len()];
            for _ in 0..4 {
                assert_eq!(inflate_miniz(&packed, &mut out_miniz), Ok(plain.len()));
                assert_eq!(inflate_zlib_rs(&packed, &mut out_rs), Ok(plain.len()));
                stock_inflater.reset(true);
                assert_eq!(
                    stock_inflater.decompress(&packed, &mut out_stock, zlib_rs::InflateFlush::Finish),
                    Ok(zlib_rs::Status::StreamEnd)
                );
                assert_eq!(stock_inflater.total_out() as usize, plain.len());
            }
            assert_eq!(out_miniz, plain);
            assert_eq!(out_rs, plain);
            assert_eq!(out_stock, plain);

            let t0 = std::time::Instant::now();
            for _ in 0..iters {
                assert_eq!(inflate_miniz(&packed, &mut out_miniz), Ok(plain.len()));
            }
            let miniz_dt = t0.elapsed();

            let t1 = std::time::Instant::now();
            for _ in 0..iters {
                assert_eq!(inflate_zlib_rs(&packed, &mut out_rs), Ok(plain.len()));
            }
            let rs_dt = t1.elapsed();

            let t2 = std::time::Instant::now();
            for _ in 0..iters {
                stock_inflater.reset(true);
                assert_eq!(
                    stock_inflater.decompress(&packed, &mut out_stock, zlib_rs::InflateFlush::Finish),
                    Ok(zlib_rs::Status::StreamEnd)
                );
            }
            let stock_dt = t2.elapsed();

            let total_mib = (plain.len() as f64 * iters as f64) / (1024.0 * 1024.0);
            let miniz_ms = miniz_dt.as_secs_f64() * 1e3;
            let rs_ms = rs_dt.as_secs_f64() * 1e3;
            let stock_ms = stock_dt.as_secs_f64() * 1e3;
            let miniz_mibs = total_mib / miniz_dt.as_secs_f64();
            let rs_mibs = total_mib / rs_dt.as_secs_f64();
            let stock_mibs = total_mib / stock_dt.as_secs_f64();
            let ratio = plain.len() as f64 / packed.len() as f64;
            eprintln!(
                "zlib-ab {name:16}: raw={:3}KiB z={:3}KiB ({ratio:.2}x) n={iters} | \
                 miniz={miniz_ms:6.2}ms ({miniz_mibs:6.1} MiB/s) | \
                 zlib-rs={rs_ms:6.2}ms ({rs_mibs:6.1} MiB/s, {:.2}x) | \
                 stock={stock_ms:6.2}ms ({stock_mibs:6.1} MiB/s, {:.2}x)",
                plain.len() / 1024,
                packed.len() / 1024,
                miniz_ms / rs_ms,
                miniz_ms / stock_ms,
            );
        };

        run("bcpack-tables", bcpack_tables, 6, 512);
        run("dstorage-rs", dstorage_src, 6, 384);
        run("mixed-256KiB", &mixed, 6, 192);
        run("literals-256KiB", &literals, 1, 128);
    }
}
