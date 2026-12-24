//! XMA2 decode timing through the public API only, so the same file builds
//! before and after a decoder change. Decodes every saved stream in
//! `WINMAC_XMA_STREAMS=<dir>` (the `*.xma`/`*.ctx` pairs that
//! `WINMAC_XMA_DUMP` writes in a diagnostics build; title data, kept outside
//! the repository) `REPEATS` times and reports the median (p10-p90) per pass,
//! frames per second of decode, and a hash of all the PCM, so two builds can
//! be checked for identical output as well as compared for speed.
//!
//! WINMAC_XMA_STREAMS=<dir> cargo test --release -p winmac-formats --test xma_bench -- --ignored --nocapture

use std::hint::black_box;
use std::time::Instant;

use winmac_formats::xma::{Decoder, PACKET_BYTES, packet, read_frame};

const REPEATS: usize = 15;
/// The packet header's length in bits (four bytes).
const HEADER_BITS: usize = 32;

struct Stream {
    data: Vec<u8>,
    channels: usize,
    rate: u32,
}

fn streams() -> Vec<Stream> {
    let dir = std::env::var("WINMAC_XMA_STREAMS").expect("WINMAC_XMA_STREAMS=<dir of .xma/.ctx>");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "xma"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let data = std::fs::read(&path).ok()?;
            if data.len() < PACKET_BYTES || packet(&data, 0).is_none() {
                return None;
            }
            // Context word 1: sample rate in bits 27-28, stereo in bit 29.
            let ctx = std::fs::read(path.with_extension("ctx")).ok()?;
            let word = u32::from_le_bytes(ctx[4..8].try_into().ok()?);
            let rate = [24_000, 32_000, 44_100, 48_000][(word >> 27 & 3) as usize];
            Some(Stream {
                data,
                channels: 1 + (word >> 29 & 1) as usize,
                rate,
            })
        })
        .collect()
}

/// Decodes every stream once; returns frames decoded, errors and a hash of the PCM.
fn pass(streams: &[Stream]) -> (u64, u64, u64) {
    let (mut frames, mut errors, mut hash) = (0u64, 0u64, 0xcbf2_9ce4_8422_2325u64);
    let mut pcm = Vec::new();
    for s in streams {
        let mut decoder = Decoder::new(s.channels, s.rate);
        let mut at = Some(HEADER_BITS + packet(&s.data, 0).unwrap().first_frame_bit as usize);
        while let Some(frame) = at.and_then(|bit| read_frame(&s.data, bit)) {
            pcm.clear();
            errors += decoder.decode(&frame.data, frame.bits, &mut pcm).is_err() as u64;
            for &sample in &pcm {
                hash = (hash ^ sample as u16 as u64).wrapping_mul(0x0100_0000_01b3);
            }
            frames += 1;
            at = frame.next;
        }
        black_box(&pcm);
    }
    (frames, errors, hash)
}

#[test]
#[ignore = "benchmark; needs streams outside the repository"]
fn xma_decode_throughput() {
    let streams = streams();
    assert!(
        !streams.is_empty(),
        "WINMAC_XMA_STREAMS holds no usable .xma/.ctx pairs"
    );
    let (frames, errors, hash) = pass(&streams);
    let mut times: Vec<f64> = (0..REPEATS)
        .map(|_| {
            let start = Instant::now();
            black_box(pass(black_box(&streams)));
            start.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    times.sort_by(f64::total_cmp);
    let median = times[REPEATS / 2];
    println!(
        "{} streams, {frames} frames, {errors} bad, pcm hash {hash:016x}: {median:.2} ms per pass \
         (p10 {:.2}, p90 {:.2}), {:.0} frames/s",
        streams.len(),
        times[REPEATS / 10],
        times[REPEATS * 9 / 10],
        frames as f64 / (median / 1e3)
    );
}
