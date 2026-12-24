#!/bin/sh
# Compare the Metal recorder's packing helper with the previous two-step packing
# under Rosetta. No title files, Wine or GPU required.
set -eu
cd "$(dirname "$0")/../../.."
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
mkdir -p target/metal
{
    sed -n '/^fn append_constants(/,/^}/p' crates/winmac-gpu/src/list/metal.rs
    cat <<'RUST'
use std::hint::black_box;
use std::time::Instant;

#[inline(never)]
fn staged(out: &mut Vec<u8>, count: u32, input: &[(usize, u32)]) {
    let n = count as usize;
    let mut stack = [0u32; 64];
    let mut heap = Vec::new();
    let values = if n <= 64 {
        &mut stack[..n]
    } else {
        heap.resize(n, 0);
        &mut heap[..]
    };
    for &(index, value) in input {
        if let Some(v) = values.get_mut(index) {
            *v = value;
        }
    }
    out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
}

#[inline(never)]
fn direct(out: &mut Vec<u8>, count: u32, input: &[(usize, u32)]) {
    let values = append_constants(out, count);
    for &(index, value) in input {
        if let Some(v) = values.get_mut(index) {
            *v = value.to_le_bytes();
        }
    }
}

fn main() {
    let mut a = Vec::with_capacity(1024);
    let mut b = Vec::with_capacity(1024);
    // Include holes, ignored indices, an unaligned prefix and blocks beyond the old stack limit.
    for n in 0..=256 {
        let input: Vec<_> = (0..n+3).filter(|i| i % 3 != 1).map(|i| (i as usize, i * 98213)).collect();
        a.clear();
        b.clear();
        a.extend([11, 23, 7]);
        b.extend([11, 23, 7]);
        staged(&mut a, n, &input);
        direct(&mut b, n, &input);
        assert_eq!(a, b, "{n} words");
    }

    const REPS: usize = 100_000;
    for n in [2, 4, 8, 16, 32, 64, 80] {
        let input: Vec<_> = (0..n).map(|i| (i as usize, i * 98213)).collect();
        let mut times = [[0.0; 21]; 2];
        for j in 0..21 {
            for k in 0..2 {
                let mode = (k + j) % 2;
                let pack = if mode == 0 { staged } else { direct };
                let start = Instant::now();
                for _ in 0..REPS {
                    a.clear();
                    pack(&mut a, black_box(n), black_box(&input));
                    black_box(a.as_slice());
                }
                times[mode][j] = start.elapsed().as_nanos() as f64 / REPS as f64;
            }
        }
        for row in &mut times {
            row.sort_by(f64::total_cmp);
        }
        println!("{n:2} words  staged {:.2} ns  direct {:.2} ns", times[0][10], times[1][10]);
    }
}
RUST
} | rustc --edition 2024 -O --target x86_64-apple-darwin -o target/metal/argument-test -
target/metal/argument-test
