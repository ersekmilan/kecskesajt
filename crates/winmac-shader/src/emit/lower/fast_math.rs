//! Exact shortcuts in the float lowering ([`Mac::fast_math`],
//! `emit::Options::fast_math`, `WINMAC_FAST_MATH=1`): `max_min` and
//! `legacy_mul`, for this line's float mode.
//!
//! The console runs with IEEE mode off and reads 32-bit denormals as zeros.
//! The host does neither, so [`Lower::max_min`] flushes both operands and
//! orders -0 below +0 (a compare and a select on the bits), and
//! [`Lower::legacy_mul`] tests both operands' exponent bits for a zero
//! (`0 × anything = +0`). Where an operand is known, part of that cannot
//! change the result, and is left out:
//!
//! * the same value twice ([`Lower::same_sources`]: both sources the same
//!   operand with the same modifiers, the title's `v_max_f32 x, x clamp`
//!   saturate): a minimum or maximum then sees two zeros of one sign, so
//!   the fix-up for zeros of opposite signs gives what the host's
//!   operation gives; a legacy square is the plain square, which is +0
//!   wherever the operand's exponent bits are 0 (the square of a zero, or
//!   of a denormal, at most 2^-252, rounds to +0 in any denormal mode);
//! * a minimum or maximum with a constant whose exponent bits are not all 0
//!   (a normal number, an infinity, a NaN): no zero after the flush, so the
//!   fix-up never applies. Where that constant beats every denormal (a
//!   maximum with a positive one, a minimum with a negative one), the other
//!   operand's flush is left out too: a denormal and the zero it flushes to
//!   both give the constant, and so does a NaN;
//! * a legacy multiply with a constant whose exponent bits are 0: +0;
//! * a legacy multiply of a positive normal constant and a value converted
//!   from an integer ([`Known::from_int`]: +0, or finite and at least 1 in
//!   size, never -0): the plain product is +0 exactly where the integer is
//!   0, and the legacy test says the same.
//!
//! Constants are known as the lowering makes float operands of literals and
//! inline constants: an integer constant cast to a float
//! ([`Lower::as_float`]). Nothing else is assumed of the host: its
//! minimum, maximum and product are used as before, on the same operands
//! wherever the result could differ.
//!
//! A float compare would treat a denormal constant as no zero; here a
//! constant's exponent bits decide, as
//! the lowering's own tests do.
//!
//! # Values known flushed
//!
//! Mac ([`Mac::fast_flush`], `emit::Options::fast_flush`,
//! `WINMAC_FAST_FLUSH=1`; this line's, in the same spirit). The flush
//! ([`Lower::ftz`]: five instructions on the bits) is the identity on a
//! value that is no denormal, and some values the lowering makes cannot
//! be one ([`Known::flushed`]):
//!
//! * what the flush itself gives;
//! * a minimum or maximum ([`Lower::max_min`], with or without the
//!   shortcuts above) and a median ([`Lower::med3`]): the host's operation
//!   gives one of its operands, which are flushed, or a NaN, or the
//!   fix-up's zero; where a shortcut keeps an operand unflushed, the
//!   constant beats it and a denormal gives the constant;
//! * a result after the output modifier, which flushes ([`Lower::write_f`]),
//!   and a clamp to [0, 1] of a flushed value (it gives the value, 0 or 1);
//! * a value converted from an integer ([`Known::from_int`]);
//! * a constant: its flush is worked out here, as a constant.
//!
//! So `v_max3_f32` flushes its first result no more, nor does a minimum of
//! a maximum (`min(max(x, 0), 1)` written as two instructions) or a
//! median of a clamp.

use super::*;

/// 32-bit float exponent bits.
const EXP: u32 = 0x7F80_0000;

/// What the lowering knows of float values it made ([`Mac::fast_math`]).
#[derive(Default)]
pub(super) struct Known {
    /// Float casts of integer constants, by their bits.
    pub consts: Map<V, u32>,
    /// Values converted from integers (`v_cvt_f32_*`): +0, or finite and at
    /// least 1 in size.
    pub from_int: Set<V>,
    /// Values that are no denormal ([`Mac::fast_flush`]; the module notes).
    pub flushed: Set<V>,
}

impl Lower<'_> {
    /// Notes that `f`, a float cast of `x`, is a constant where `x` is one.
    pub(super) fn note_float_const(&mut self, x: V, f: V) {
        if let Some(k) = self.s.m.int_value(x) {
            self.known.consts.insert(f, k as u32);
        }
    }

    /// Notes that `f` is a value converted from an integer (`v_cvt_f32_*`).
    pub(super) fn note_from_int(&mut self, f: V) {
        self.known.from_int.insert(f);
    }

    /// Notes that `f` is no denormal (the module notes, "Values known
    /// flushed"), with [`Mac::fast_flush`].
    pub(super) fn note_flushed(&mut self, f: V) {
        if self.x.mac.fast_flush {
            self.known.flushed.insert(f);
        }
    }

    /// [`Lower::ftz`] of a value known: itself, or a constant's flush as a
    /// constant; `None` otherwise, or without [`Mac::fast_flush`].
    pub(super) fn ftz_known(&mut self, f: V) -> Option<V> {
        if !self.x.mac.fast_flush {
            return None;
        }
        if self.known.flushed.contains(&f) || self.known.from_int.contains(&f) {
            return Some(f);
        }
        let k = *self.known.consts.get(&f)?;
        if k & EXP != 0 {
            self.known.flushed.insert(f);
            return Some(f);
        }
        let zero = self.s.m.i32(k & 0x8000_0000);
        let r = self.as_float(zero);
        self.known.flushed.insert(r);
        Some(r)
    }

    /// The output modifier `clamp` (DXIL `saturate`) of `f`: no denormal
    /// where `f` is none ([`Mac::fast_flush`]).
    pub(super) fn saturate_known(&mut self, f: V) -> V {
        let r = self.unary(7, f);
        if self.known.flushed.contains(&f) || self.known.from_int.contains(&f) {
            self.note_flushed(r);
        }
        r
    }

    /// The bits of a float constant operand, with [`Mac::fast_math`].
    fn known_bits(&self, v: V) -> Option<u32> {
        self.x
            .mac
            .fast_math
            .then(|| self.known.consts.get(&v).copied())
            .flatten()
    }

    /// Whether sources 0 and 1 of `inst` are one value: the same operand,
    /// the same modifiers, no DPP or SDWA, with [`Mac::fast_math`].
    pub(super) fn same_sources(&self, inst: &Inst) -> bool {
        let Fields::Valu(v) = &inst.fields else {
            return false;
        };
        let bit = |m: u8, k: u8| m >> k & 1;
        self.x.mac.fast_math
            && self.src0.is_none()
            && v.dpp.is_none()
            && v.sdwa.is_none()
            && v.src.len() >= 2
            && v.src[0] == v.src[1]
            && bit(v.abs, 0) == bit(v.abs, 1)
            && bit(v.neg, 0) == bit(v.neg, 1)
    }

    /// [`Lower::max_min`] where an operand makes part of it unnecessary (the
    /// module notes); `None`: as before.
    pub(super) fn max_min_known(&mut self, max: bool, a: V, b: V) -> Option<V> {
        if !self.x.mac.fast_math {
            return None;
        }
        let op = if max { 35 } else { 36 };
        if a == b {
            let f = self.ftz(a);
            return Some(self.binary(op, f, f));
        }
        // A constant that beats every denormal: positive for a maximum,
        // negative for a minimum (infinities included, NaNs not).
        let beats = |k: u32| {
            let size = k & 0x7FFF_FFFF;
            (0x0080_0000..=EXP).contains(&size) && (k >> 31 == 0) == max
        };
        // The operands keep their order (a NaN's payload is the host's choice).
        for constant_second in [true, false] {
            let (constant, other) = if constant_second { (b, a) } else { (a, b) };
            let Some(k) = self.known_bits(constant).filter(|k| k & EXP != 0) else {
                continue;
            };
            let other = if beats(k) { other } else { self.ftz(other) };
            let (x, y) = if constant_second { (other, constant) } else { (constant, other) };
            return Some(self.binary(op, x, y));
        }
        None
    }

    /// [`Lower::legacy_mul`] where an operand decides it (the module notes);
    /// `None`: as before.
    pub(super) fn legacy_mul_known(&mut self, a: V, b: V) -> Option<V> {
        if !self.x.mac.fast_math {
            return None;
        }
        let zero_exp = |l: &Self, v: V| l.known_bits(v).is_some_and(|k| k & EXP == 0);
        if zero_exp(self, a) || zero_exp(self, b) {
            return Some(self.s.m.f32(0));
        }
        let positive_normal = |l: &Self, v: V| l.known_bits(v).is_some_and(|k| (0x0080_0000..EXP).contains(&k));
        let int = |l: &Self, v: V| l.known.from_int.contains(&v);
        if a == b || positive_normal(self, a) && int(self, b) || positive_normal(self, b) && int(self, a) {
            return Some(self.s.m.bin(self.cur, Bin::Mul, a, b));
        }
        None
    }

    /// [`Lower::med3`] directly through DXIL `FMin`/`FMax` without denormal
    /// bitcast flushes or signed-zero ordering (`Mac::fast_minmax`).
    pub(super) fn med3_fast_minmax(&mut self, a: V, b: V, third: V) -> V {
        let c = self.cur;
        let lo = self.binary(36, a, b);
        let hi = self.binary(35, a, b);
        let t = self.binary(36, hi, third);
        let median = self.binary(35, lo, t);
        let least = self.binary(36, lo, third);
        let ab = self.s.m.cmp(c, pred::UNO, a, b);
        let nan3 = self.s.m.cmp(c, pred::UNO, third, third);
        let nan = self.s.m.bin(c, Bin::Or, ab, nan3);
        self.s.m.select(c, nan, least, median)
    }

    /// `a - floor(a)`, which on the hardware never reaches 1.0: where it
    /// would round to it (a tiny negative `a`), the result is `below_one`,
    /// the largest value under 1.0 in the operation's width. Hosts differ
    /// here (some give 1.0). Comparing against a `threshold` distinct from
    /// `below_one` prevents drivers (observed on NVIDIA) from folding
    /// `r > k ? k : r` into `minNum` (`FMNMX`) and swallowing NaN.
    pub(super) fn fract(&mut self, a: V, threshold: f32, below_one: f32) -> V {
        if self.x.mac.dxil_fast_math {
            return self.unary(22, a);
        }
        let c = self.cur;
        let r = self.unary(22, a);
        let limit = self.s.m.f32(threshold.to_bits());
        let k = self.s.m.f32(below_one.to_bits());
        let over = self.s.m.cmp(c, pred::OGE, r, limit);
        self.s.m.select(c, over, k, r)
    }

    /// Sine, or cosine, of an angle in turns, as the hardware takes it.
    pub(super) fn trig_turns(&mut self, x: V, cosine: bool) -> V {
        let c = self.cur;
        if self.x.mac.dxil_fast_math {
            let whole = self.unary(26, x);
            let part = self.s.m.bin(c, Bin::Sub, x, whole);
            let k = self.s.m.f32(TWO_PI.to_bits());
            let angle = self.s.m.bin(c, Bin::Mul, part, k);
            return self.unary(if cosine { 12 } else { 13 }, angle);
        }
        let zero = self.s.m.f32(0);
        let whole = self.unary(26, x);
        let part = self.s.m.bin(c, Bin::Sub, x, whole);
        let is_zero = self.s.m.cmp(c, pred::OEQ, x, zero);
        let part = self.s.m.select(c, is_zero, x, part);
        let k = self.s.m.f32(TWO_PI.to_bits());
        let angle = self.s.m.bin(c, Bin::Mul, part, k);
        let r = self.unary(if cosine { 12 } else { 13 }, angle);
        let at = if cosine { 0.25f32 } else { 0.5 };
        let at = self.s.m.f32(at.to_bits());
        let size = self.unary(6, part);
        let exact = self.s.m.cmp(c, pred::OEQ, size, at);
        let r = self.s.m.select(c, exact, zero, r);
        // The hardware returns NaN for NaN and for infinity, whose reduced
        // part is NaN. Metal's sin and cos give 0 there, so that NaN is
        // passed through here instead of relying on the host.
        let nan = self.s.m.cmp(c, pred::UNO, part, part);
        let r = self.s.m.select(c, nan, part, r);
        if cosine {
            return r;
        }
        // sin(±0) is ±0. Some Metal GPUs (M2) drop the sign through the
        // host's sin or a float select, so a zero input is passed through
        // as integer bits.
        let bits = self.as_int(x);
        let mask = self.s.m.i32(0x7fff_ffff);
        let magnitude = self.s.m.bin(c, Bin::And, bits, mask);
        let zero = self.s.m.i32(0);
        let is_zero = self.s.m.cmp(c, pred::EQ, magnitude, zero);
        let result = self.as_int(r);
        let result = self.s.m.select(c, is_zero, bits, result);
        self.as_float(result)
    }

    /// `a / (2^w - 1)` as float bits, exact to nearest even for `a` in
    /// `0..2^w` (not `0`, which the caller handles as 0), `w` in `2..=16`.
    pub(super) fn norm_quotient(&mut self, a: V, w: u32) -> V {
        if matches!(w, 11 | 12) {
            return self.exact_norm(a, w);
        }
        let c = self.cur;
        let d = (1u64 << w) - 1;
        let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
        let k = |l: &mut Self, v: u64| l.s.m.i32(v as u32);
        let (one, kv) = (k(self, 1), k(self, kk));
        let mut q = self.s.m.bin(c, Bin::Mul, a, kv);
        if r != 1 {
            let (rv, dv) = (k(self, r), k(self, d));
            let t = self.s.m.bin(c, Bin::Mul, a, rv);
            let more = self.s.m.bin(c, Bin::UDiv, t, dv);
            q = self.s.m.bin(c, Bin::Add, q, more);
        }
        // The bits to drop (1 to 8) from the exponent of `q >> 8`, which
        // converts exactly (fewer than 25 bits); none when `q` fits.
        let k8 = k(self, 8);
        let top = self.s.m.bin(c, Bin::LShr, q, k8);
        let top = self.s.m.cast(c, Cast::UiToFp, top, self.s.t.f32);
        let top = self.as_int(top);
        let k23 = k(self, 23);
        let e = self.s.m.bin(c, Bin::LShr, top, k23);
        let bias = k(self, 127 + 15);
        let shift = self.s.m.bin(c, Bin::Sub, e, bias);
        let (zero, b24) = (k(self, 0), k(self, 1 << 24));
        let fits = self.s.m.cmp(c, pred::IULT, q, b24);
        let shift = self.s.m.select(c, fits, zero, shift);
        // Rounded up when the highest dropped bit is set: `a / d` is never
        // exact, so a dropped half is more than half, never a tie.
        let up = self.s.m.bin(c, Bin::Shl, q, one);
        let up = self.s.m.bin(c, Bin::LShr, up, shift);
        let up = self.s.m.bin(c, Bin::And, up, one);
        let m = self.s.m.bin(c, Bin::LShr, q, shift);
        let m = self.s.m.bin(c, Bin::Add, m, up);
        // At most 2^24: exact as a float, and so its scale by 2^(shift - 32).
        let f = self.s.m.cast(c, Cast::UiToFp, m, self.s.t.f32);
        let b95 = k(self, 127 - 32);
        let scale = self.s.m.bin(c, Bin::Add, shift, b95);
        let scale = self.s.m.bin(c, Bin::Shl, scale, k23);
        let scale = self.as_float(scale);
        let f = self.s.m.bin(c, Bin::Mul, f, scale);
        self.as_int(f)
    }

    /// [`Self::norm_quotient`] in integers only, for any width up to 16.
    fn exact_norm(&mut self, a: V, w: u32) -> V {
        let c = self.cur;
        let d = (1u64 << w) - 1;
        let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
        let k = |l: &mut Self, v: u64| l.s.m.i32(v as u32);
        let (one, zero, dv, k8) = (k(self, 1), k(self, 0), k(self, d), k(self, 8));
        let kv = k(self, kk);
        let mut q = self.s.m.bin(c, Bin::Mul, a, kv);
        let mut rem = a;
        if r != 1 {
            let rv = k(self, r);
            let t = self.s.m.bin(c, Bin::Mul, a, rv);
            let more = self.s.m.bin(c, Bin::UDiv, t, dv);
            q = self.s.m.bin(c, Bin::Add, q, more);
            rem = self.s.m.bin(c, Bin::URem, t, dv);
        }
        // The exponent's bias less the 32 (or 40) fraction bits of `q`; the
        // shift below is added.
        let mut bias = k(self, 127 + 23 - 32);
        if kk < 1 << 24 {
            // Fewer than 25 bits for the smallest codes: 8 more.
            let t = self.s.m.bin(c, Bin::Shl, rem, k8);
            let more = self.s.m.bin(c, Bin::UDiv, t, dv);
            let rest = self.s.m.bin(c, Bin::URem, t, dv);
            let wide = self.s.m.bin(c, Bin::Shl, q, k8);
            let wide = self.s.m.bin(c, Bin::Or, wide, more);
            let limit = k(self, 1 << 24);
            let small = self.s.m.cmp(c, pred::IULT, q, limit);
            q = self.s.m.select(c, small, wide, q);
            rem = self.s.m.select(c, small, rest, rem);
            let b40 = k(self, 127 + 23 - 40);
            bias = self.s.m.select(c, small, b40, bias);
        }
        // Bits to drop: the bit length less 24, 1 to 8.
        let mut shift = one;
        for bit in 25..32 {
            let at = k(self, 1 << bit);
            let ge = self.s.m.cmp(c, pred::IUGE, q, at);
            let add = self.s.m.select(c, ge, one, zero);
            shift = self.s.m.bin(c, Bin::Add, shift, add);
        }
        let mant = self.s.m.bin(c, Bin::LShr, q, shift);
        let below = self.s.m.bin(c, Bin::Sub, shift, one);
        let half = self.s.m.bin(c, Bin::LShr, q, below);
        let half = self.s.m.bin(c, Bin::And, half, one);
        let low = self.s.m.bin(c, Bin::Shl, one, below);
        let low = self.s.m.bin(c, Bin::Sub, low, one);
        let low = self.s.m.bin(c, Bin::And, q, low);
        let rest = self.s.m.bin(c, Bin::Or, low, rem);
        let sticky = self.s.m.cmp(c, pred::NE, rest, zero);
        let odd = self.s.m.bin(c, Bin::And, mant, one);
        let tie = self.s.m.select(c, sticky, one, odd);
        let up = self.s.m.bin(c, Bin::And, half, tie);
        let mant = self.s.m.bin(c, Bin::Add, mant, up);
        // Rounding up to 2^24 moves to the next exponent.
        let k24 = k(self, 24);
        let carry = self.s.m.bin(c, Bin::LShr, mant, k24);
        let mant = self.s.m.bin(c, Bin::LShr, mant, carry);
        let e = self.s.m.bin(c, Bin::Add, bias, shift);
        let e = self.s.m.bin(c, Bin::Add, e, carry);
        let k23 = k(self, 23);
        let e = self.s.m.bin(c, Bin::Shl, e, k23);
        let fraction = k(self, 0x7F_FFFF);
        let m = self.s.m.bin(c, Bin::And, mant, fraction);
        let bits = self.s.m.bin(c, Bin::Or, e, m);
        let is_zero = self.s.m.cmp(c, pred::EQ, a, zero);
        self.s.m.select(c, is_zero, zero, bits)
    }
}
