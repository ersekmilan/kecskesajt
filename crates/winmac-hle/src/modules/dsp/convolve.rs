//! The DSP's convolution, computed on the CPU.
//!
//! The title hands over each impulse response already in the coprocessor's
//! layout. Read from the responses the retail title passes to `XDspActivate`
//! (every block below checked against its neighbours): blocks of 2048 floats, each
//! the unscaled 2048-point FFT of a 2048-sample window of the response that
//! starts one block (1024 samples) before that block's own 1024 samples
//! (window k covers samples (k-1)*1024 .. (k+1)*1024, zeros before 0). The
//! bins are interleaved re/im, 0 to 1023 in natural order; bin 0's imaginary
//! slot is 0 (the Nyquist bin is not kept). A last block that starts with
//! the word 0xFFFFACE1 holds the hardware's schedule and is not response data.
//!
//! With windows like that, an input block zero-padded to 2048 samples and
//! multiplied with window k gives, in the second half of the inverse FFT,
//! that block's part of the output k blocks later: each output block is the
//! second half of IFFT(sum over k of X[t-k] * H[k]) / 2048. How the hardware
//! scales its result is not known; `dsp::GAIN` makes up for it.

const N: usize = 2048;
const B: usize = 1024;
const TRAILER: u32 = 0xFFFF_ACE1;

/// A complex radix-2 FFT of 2048 points with contiguous per-stage twiddle
/// tables for SIMD butterfly kernels.
struct Fft {
    /// Per-stage contiguous `(cos, sin)` tables for stages `len = 2, 4, ..., N`
    /// (both forward and inverse signs precomputed so the inner loop has no
    /// sign multiply).
    stages_fwd: Vec<(Vec<f32>, Vec<f32>)>,
    stages_inv: Vec<(Vec<f32>, Vec<f32>)>,
    rev: Vec<u16>,
}

fn fft() -> &'static Fft {
    static FFT: std::sync::OnceLock<Fft> = std::sync::OnceLock::new();
    FFT.get_or_init(|| {
        let bits = N.trailing_zeros();
        let rev = (0..N)
            .map(|i| (i.reverse_bits() >> (usize::BITS - bits)) as u16)
            .collect();
        let (cos, sin): (Vec<f32>, Vec<f32>) = (0..N / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / N as f64;
                (a.cos() as f32, a.sin() as f32)
            })
            .unzip();
        let mut stages_fwd = Vec::new();
        let mut stages_inv = Vec::new();
        let mut len = 2;
        while len <= N {
            let half = len / 2;
            let step = N / len;
            let wr: Vec<f32> = (0..half).map(|k| cos[k * step]).collect();
            let wi_fwd: Vec<f32> = (0..half).map(|k| sin[k * step]).collect();
            let wi_inv: Vec<f32> = wi_fwd.iter().map(|&v| -v).collect();
            stages_fwd.push((wr.clone(), wi_fwd));
            stages_inv.push((wr, wi_inv));
            len *= 2;
        }
        Fft {
            stages_fwd,
            stages_inv,
            rev,
        }
    })
}

impl Fft {
    /// In place; `inverse` flips the sign of the exponent and does not scale.
    fn run(&self, re: &mut [f32; N], im: &mut [f32; N], inverse: bool) {
        for i in 0..N {
            let j = self.rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let stages = if inverse {
            &self.stages_inv
        } else {
            &self.stages_fwd
        };
        fft_stages(re, im, stages);
    }
}

fn fft_stages(re: &mut [f32; N], im: &mut [f32; N], stages: &[(Vec<f32>, Vec<f32>)]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: AVX2 and FMA verified above.
            unsafe { fft_stages_avx2(re, im, stages) };
            return;
        }
        // SAFETY: SSE2 is baseline on x86-64.
        unsafe { fft_stages_sse2(re, im, stages) };
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is baseline on aarch64.
        unsafe { fft_stages_neon(re, im, stages) };
        return;
    }
    #[allow(unreachable_code)]
    fft_stages_scalar(re, im, stages);
}

fn fft_stages_scalar(re: &mut [f32; N], im: &mut [f32; N], stages: &[(Vec<f32>, Vec<f32>)]) {
    for (wr, wi) in stages {
        let half = wr.len();
        let len = half * 2;
        for start in (0..N).step_by(len) {
            for k in 0..half {
                let (c, s) = (wr[k], wi[k]);
                let (a, b) = (start + k, start + k + half);
                let (br, bi) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                re[b] = re[a] - br;
                im[b] = im[a] - bi;
                re[a] += br;
                im[a] += bi;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn fft_stage_sse2(re: &mut [f32; N], im: &mut [f32; N], wr: &[f32], wi: &[f32]) {
    use std::arch::x86_64::*;
    let half = wr.len();
    let len = half * 2;
    if half < 4 {
        for start in (0..N).step_by(len) {
            for k in 0..half {
                let (c, s) = (wr[k], wi[k]);
                let (a, b) = (start + k, start + k + half);
                let (br, bi) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                re[b] = re[a] - br;
                im[b] = im[a] - bi;
                re[a] += br;
                im[a] += bi;
            }
        }
        return;
    }
    for start in (0..N).step_by(len) {
        let mut k = 0;
        while k < half {
            let a = start + k;
            let b = a + half;
            // SAFETY: `half` is a power of two >= 4 and `b + 4 <= N`.
            unsafe {
                let c = _mm_loadu_ps(wr.as_ptr().add(k));
                let s = _mm_loadu_ps(wi.as_ptr().add(k));
                let ar = _mm_loadu_ps(re.as_ptr().add(a));
                let ai = _mm_loadu_ps(im.as_ptr().add(a));
                let br = _mm_loadu_ps(re.as_ptr().add(b));
                let bi = _mm_loadu_ps(im.as_ptr().add(b));
                let tr = _mm_sub_ps(_mm_mul_ps(br, c), _mm_mul_ps(bi, s));
                let ti = _mm_add_ps(_mm_mul_ps(br, s), _mm_mul_ps(bi, c));
                _mm_storeu_ps(re.as_mut_ptr().add(a), _mm_add_ps(ar, tr));
                _mm_storeu_ps(im.as_mut_ptr().add(a), _mm_add_ps(ai, ti));
                _mm_storeu_ps(re.as_mut_ptr().add(b), _mm_sub_ps(ar, tr));
                _mm_storeu_ps(im.as_mut_ptr().add(b), _mm_sub_ps(ai, ti));
            }
            k += 4;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn fft_stages_sse2(re: &mut [f32; N], im: &mut [f32; N], stages: &[(Vec<f32>, Vec<f32>)]) {
    for (wr, wi) in stages {
        // SAFETY: SSE2 enabled on caller.
        unsafe { fft_stage_sse2(re, im, wr, wi) };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn fft_stages_avx2(re: &mut [f32; N], im: &mut [f32; N], stages: &[(Vec<f32>, Vec<f32>)]) {
    use std::arch::x86_64::*;
    for (wr, wi) in stages {
        let half = wr.len();
        let len = half * 2;
        if half < 8 {
            // SAFETY: SSE2 is a subset of AVX2.
            unsafe { fft_stage_sse2(re, im, wr, wi) };
            continue;
        }
        for start in (0..N).step_by(len) {
            let mut k = 0;
            while k < half {
                let a = start + k;
                let b = a + half;
                // SAFETY: `half` is a power of two >= 8 and `b + 8 <= N`.
                unsafe {
                    let c = _mm256_loadu_ps(wr.as_ptr().add(k));
                    let s = _mm256_loadu_ps(wi.as_ptr().add(k));
                    let ar = _mm256_loadu_ps(re.as_ptr().add(a));
                    let ai = _mm256_loadu_ps(im.as_ptr().add(a));
                    let br = _mm256_loadu_ps(re.as_ptr().add(b));
                    let bi = _mm256_loadu_ps(im.as_ptr().add(b));
                    let tr = _mm256_fmsub_ps(br, c, _mm256_mul_ps(bi, s));
                    let ti = _mm256_fmadd_ps(br, s, _mm256_mul_ps(bi, c));
                    _mm256_storeu_ps(re.as_mut_ptr().add(a), _mm256_add_ps(ar, tr));
                    _mm256_storeu_ps(im.as_mut_ptr().add(a), _mm256_add_ps(ai, ti));
                    _mm256_storeu_ps(re.as_mut_ptr().add(b), _mm256_sub_ps(ar, tr));
                    _mm256_storeu_ps(im.as_mut_ptr().add(b), _mm256_sub_ps(ai, ti));
                }
                k += 8;
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn fft_stages_neon(re: &mut [f32; N], im: &mut [f32; N], stages: &[(Vec<f32>, Vec<f32>)]) {
    use std::arch::aarch64::*;
    for (wr, wi) in stages {
        let half = wr.len();
        let len = half * 2;
        if half < 4 {
            for start in (0..N).step_by(len) {
                for k in 0..half {
                    let (c, s) = (wr[k], wi[k]);
                    let (a, b) = (start + k, start + k + half);
                    let (br, bi) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                    re[b] = re[a] - br;
                    im[b] = im[a] - bi;
                    re[a] += br;
                    im[a] += bi;
                }
            }
            continue;
        }
        for start in (0..N).step_by(len) {
            let mut k = 0;
            while k < half {
                let a = start + k;
                let b = a + half;
                // SAFETY: `half` is a power of two >= 4 and `b + 4 <= N`.
                unsafe {
                    let c = vld1q_f32(wr.as_ptr().add(k));
                    let s = vld1q_f32(wi.as_ptr().add(k));
                    let ar = vld1q_f32(re.as_ptr().add(a));
                    let ai = vld1q_f32(im.as_ptr().add(a));
                    let br = vld1q_f32(re.as_ptr().add(b));
                    let bi = vld1q_f32(im.as_ptr().add(b));
                    let tr = vfmsq_f32(vmulq_f32(br, c), bi, s);
                    let ti = vfmaq_f32(vmulq_f32(br, s), bi, c);
                    vst1q_f32(re.as_mut_ptr().add(a), vaddq_f32(ar, tr));
                    vst1q_f32(im.as_mut_ptr().add(a), vaddq_f32(ai, ti));
                    vst1q_f32(re.as_mut_ptr().add(b), vsubq_f32(ar, tr));
                    vst1q_f32(im.as_mut_ptr().add(b), vsubq_f32(ai, ti));
                }
                k += 4;
            }
        }
    }
}

/// Complex multiply-accumulate over `B = 1024` frequency bins:
/// `yr[i] += xr[i]*hr[i] - xi[i]*hi[i]`, `yi[i] += xr[i]*hi[i] + xi[i]*hr[i]`.
fn accumulate(yr: &mut [f32], yi: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    debug_assert_eq!(yr.len(), B);
    debug_assert_eq!(yi.len(), B);
    debug_assert_eq!(xr.len(), B);
    debug_assert_eq!(xi.len(), B);
    debug_assert_eq!(hr.len(), B);
    debug_assert_eq!(hi.len(), B);
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: AVX2 and FMA verified above; all slices have length B = 1024.
            unsafe { accumulate_avx2(yr, yi, xr, xi, hr, hi) };
            return;
        }
        // SAFETY: SSE2 is baseline on x86-64; all slices have length B = 1024.
        unsafe { accumulate_sse2(yr, yi, xr, xi, hr, hi) };
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is baseline on aarch64; all slices have length B = 1024.
        unsafe { accumulate_neon(yr, yi, xr, xi, hr, hi) };
        return;
    }
    #[allow(unreachable_code)]
    for bin in 0..B {
        yr[bin] += xr[bin] * hr[bin] - xi[bin] * hi[bin];
        yi[bin] += xr[bin] * hi[bin] + xi[bin] * hr[bin];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn accumulate_sse2(
    yr: &mut [f32],
    yi: &mut [f32],
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
) {
    use std::arch::x86_64::*;
    let mut bin = 0;
    while bin < B {
        // SAFETY: all slices have length B = 1024, multiple of 4.
        unsafe {
            let vxr = _mm_loadu_ps(xr.as_ptr().add(bin));
            let vxi = _mm_loadu_ps(xi.as_ptr().add(bin));
            let vhr = _mm_loadu_ps(hr.as_ptr().add(bin));
            let vhi = _mm_loadu_ps(hi.as_ptr().add(bin));
            let vyr = _mm_loadu_ps(yr.as_ptr().add(bin));
            let vyi = _mm_loadu_ps(yi.as_ptr().add(bin));
            let dr = _mm_sub_ps(_mm_mul_ps(vxr, vhr), _mm_mul_ps(vxi, vhi));
            let di = _mm_add_ps(_mm_mul_ps(vxr, vhi), _mm_mul_ps(vxi, vhr));
            _mm_storeu_ps(yr.as_mut_ptr().add(bin), _mm_add_ps(vyr, dr));
            _mm_storeu_ps(yi.as_mut_ptr().add(bin), _mm_add_ps(vyi, di));
        }
        bin += 4;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn accumulate_avx2(
    yr: &mut [f32],
    yi: &mut [f32],
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
) {
    use std::arch::x86_64::*;
    let mut bin = 0;
    while bin < B {
        // SAFETY: all slices have length B = 1024, multiple of 8.
        unsafe {
            let vxr = _mm256_loadu_ps(xr.as_ptr().add(bin));
            let vxi = _mm256_loadu_ps(xi.as_ptr().add(bin));
            let vhr = _mm256_loadu_ps(hr.as_ptr().add(bin));
            let vhi = _mm256_loadu_ps(hi.as_ptr().add(bin));
            let vyr = _mm256_loadu_ps(yr.as_ptr().add(bin));
            let vyi = _mm256_loadu_ps(yi.as_ptr().add(bin));
            let nr = _mm256_fnmadd_ps(vxi, vhi, _mm256_fmadd_ps(vxr, vhr, vyr));
            let ni = _mm256_fmadd_ps(vxi, vhr, _mm256_fmadd_ps(vxr, vhi, vyi));
            _mm256_storeu_ps(yr.as_mut_ptr().add(bin), nr);
            _mm256_storeu_ps(yi.as_mut_ptr().add(bin), ni);
        }
        bin += 8;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn accumulate_neon(
    yr: &mut [f32],
    yi: &mut [f32],
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
) {
    use std::arch::aarch64::*;
    let mut bin = 0;
    while bin < B {
        // SAFETY: all slices have length B = 1024, multiple of 4.
        unsafe {
            let vxr = vld1q_f32(xr.as_ptr().add(bin));
            let vxi = vld1q_f32(xi.as_ptr().add(bin));
            let vhr = vld1q_f32(hr.as_ptr().add(bin));
            let vhi = vld1q_f32(hi.as_ptr().add(bin));
            let vyr = vld1q_f32(yr.as_ptr().add(bin));
            let vyi = vld1q_f32(yi.as_ptr().add(bin));
            let nr = vfmsq_f32(vfmaq_f32(vyr, vxr, vhr), vxi, vhi);
            let ni = vfmaq_f32(vfmaq_f32(vyi, vxr, vhi), vxi, vhr);
            vst1q_f32(yr.as_mut_ptr().add(bin), nr);
            vst1q_f32(yi.as_mut_ptr().add(bin), ni);
        }
        bin += 4;
    }
}

/// One mono convolution stream's state.
pub(super) struct Convolver {
    /// The response's windows: `parts` blocks of 1024 bins, split re/im.
    h_re: Vec<f32>,
    h_im: Vec<f32>,
    parts: usize,
    /// The last `parts` input spectra, a ring; `head` is the newest.
    x_re: Vec<f32>,
    x_im: Vec<f32>,
    head: usize,
    /// Input blocks in a row that were silent: once the ring holds only
    /// silence, the output is silence without any arithmetic.
    quiet: usize,
}

impl Convolver {
    /// `None` when the response is not in the layout described above.
    pub(super) fn new(ir: &[f32]) -> Option<Self> {
        if ir.is_empty() || !ir.len().is_multiple_of(N) {
            return None;
        }
        let mut blocks = ir.len() / N;
        if ir[(blocks - 1) * N].to_bits() == TRAILER {
            blocks -= 1;
        }
        // trailing windows of zeros add nothing
        while blocks > 0 && ir[(blocks - 1) * N..blocks * N].iter().all(|&v| v == 0.0) {
            blocks -= 1;
        }
        let parts = blocks.max(1);
        let mut h_re = vec![0f32; parts * B];
        let mut h_im = vec![0f32; parts * B];
        for k in 0..blocks {
            let block = &ir[k * N..(k + 1) * N];
            for bin in 0..B {
                let (r, i) = (block[2 * bin], block[2 * bin + 1]);
                // a non-finite value is not response data; leave it out
                h_re[k * B + bin] = if r.is_finite() { r } else { 0.0 };
                h_im[k * B + bin] = if i.is_finite() { i } else { 0.0 };
            }
        }
        Some(Self {
            h_re,
            h_im,
            parts,
            x_re: vec![0f32; parts * B],
            x_im: vec![0f32; parts * B],
            head: 0,
            quiet: usize::MAX,
        })
    }

    /// One block: 1024 input samples in, 1024 output samples out, times `gain`.
    pub(super) fn process(&mut self, input: &[f32], output: &mut [f32], gain: f32) {
        let silent = input.iter().all(|&v| v == 0.0 || !v.is_finite());
        self.quiet = if silent { self.quiet.saturating_add(1) } else { 0 };
        self.head = (self.head + 1) % self.parts;
        let slot = self.head * B;
        if silent {
            self.x_re[slot..slot + B].fill(0.0);
            self.x_im[slot..slot + B].fill(0.0);
            if self.quiet >= self.parts {
                output.fill(0.0);
                return;
            }
        } else {
            let mut re = [0f32; N];
            let mut im = [0f32; N];
            for (r, &v) in re.iter_mut().zip(input) {
                *r = if v.is_finite() { v } else { 0.0 };
            }
            fft().run(&mut re, &mut im, false);
            self.x_re[slot..slot + B].copy_from_slice(&re[..B]);
            self.x_im[slot..slot + B].copy_from_slice(&im[..B]);
        }
        // sum over k of X[t-k] * H[k]
        let mut yr = [0f32; N];
        let mut yi = [0f32; N];
        for k in 0..self.parts {
            let x = ((self.head + self.parts - k) % self.parts) * B;
            let h = k * B;
            let (xr, xi) = (&self.x_re[x..x + B], &self.x_im[x..x + B]);
            let (hr, hi) = (&self.h_re[h..h + B], &self.h_im[h..h + B]);
            accumulate(&mut yr[..B], &mut yi[..B], xr, xi, hr, hi);
        }
        // the spectrum of a real signal: the upper half mirrors the lower (Nyquist bin stays 0)
        for bin in 1..B {
            yr[N - bin] = yr[bin];
            yi[N - bin] = -yi[bin];
        }
        yi[0] = 0.0;
        fft().run(&mut yr, &mut yi, true);
        let scale = gain / N as f32;
        for (o, &v) in output.iter_mut().zip(&yr[B..]) {
            *o = v * scale;
        }
    }
}

/// Builds a response in the hardware layout from time-domain samples, as
/// The title's responses were found to be laid out.
#[cfg(test)]
pub(super) fn layout(ir: &[f32]) -> Vec<f32> {
    // one window more than the response has blocks: its first half holds the last block
    let blocks = ir.len().div_ceil(B) + 1;
    let mut out = vec![0f32; (blocks + 1) * N];
    for k in 0..blocks {
        let mut re = [0f32; N];
        let mut im = [0f32; N];
        for (i, r) in re.iter_mut().enumerate() {
            let t = (k * B + i) as isize - B as isize;
            if t >= 0 && (t as usize) < ir.len() {
                *r = ir[t as usize];
            }
        }
        fft().run(&mut re, &mut im, false);
        for bin in 0..B {
            out[k * N + 2 * bin] = re[bin];
            out[k * N + 2 * bin + 1] = if bin == 0 { 0.0 } else { im[bin] };
        }
    }
    out[blocks * N] = f32::from_bits(TRAILER);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_a_direct_convolution_across_blocks() {
        let ir: Vec<f32> = (0..2500).map(|i| ((i * 37 % 101) as f32 - 50.0) / 400.0 * (-(i as f32) / 900.0).exp()).collect();
        let mut c = Convolver::new(&layout(&ir)).unwrap();
        let input: Vec<f32> = (0..B * 5).map(|i| ((i * 13 % 29) as f32 - 14.0) / 20.0).collect();
        let mut got = vec![0f32; B * 5];
        for (i, o) in input.chunks(B).zip(got.chunks_mut(B)) {
            c.process(i, o, 1.0);
        }
        for n in 0..B * 5 {
            let want: f32 = (0..=n).filter(|&m| n - m < ir.len()).map(|m| input[m] * ir[n - m]).sum();
            assert!((got[n] - want).abs() < 2e-3, "sample {n}: {} vs {want}", got[n]);
        }
    }

    #[test]
    fn a_silent_ring_gives_silence() {
        let mut c = Convolver::new(&layout(&[1.0, 0.5])).unwrap();
        let mut out = vec![1f32; B];
        for _ in 0..4 {
            c.process(&[0.0; B], &mut out, 1.0);
        }
        assert!(out.iter().all(|&v| v == 0.0));
    }
}
