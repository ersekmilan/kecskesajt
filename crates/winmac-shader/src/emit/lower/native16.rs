//! Native binary16 arithmetic (`Mac::native_f16`, `emit::Options::native_f16`,
//! `WINMAC_NATIVE_F16=1`).
//!
//! Without it an f16 addition, multiplication or multiply-add is computed in
//! f32 from operands widened with `legacyF16ToF32` and narrowed back with a
//! written nearest-even rounding ([`Lower::narrow16`], about 20 operations a
//! result), so a packed multiply-add costs about 60 to 80 operations. With
//! it the operands stay halves (`trunc` to i16, `bitcast` to `half`), the
//! arithmetic is the host's binary16 ALU, and the result's bits come back with
//! a `bitcast` and a `zext`: about 10 operations for the packed form.
//!
//! Exact where the host's binary16 arithmetic rounds once to nearest even and
//! keeps denormals, as the console's does with MODE's default 16-bit round
//! mode. The fused form is `dx.op.tertiary.f16` (FMad). A program point whose
//! 16-bit round mode is toward zero keeps the written forms.
//!
//! The source modifiers act on the sign bit (abs clears it, neg flips it), as
//! the hardware's do, NaNs included.

use super::*;

impl Lower<'_> {
    /// Whether f16 arithmetic at this program point is the host's binary16.
    pub(super) fn native16(&self) -> bool {
        self.mode16 != Some(3) && (self.x.mac.native_f16 || super::host16::forced("WINMAC_NATIVE_F16"))
    }

    /// The f16 in the low 16 bits of `bits` as a `half`, in `block`.
    pub(super) fn half_of_in(&mut self, block: usize, bits: V) -> V {
        self.s.flags |= flags::NATIVE16;
        let i16t = self.s.m.int(16);
        let ht = self.s.m.half();
        let t = self.s.m.cast(block, Cast::Trunc, bits, i16t);
        self.s.m.cast(block, Cast::Bitcast, t, ht)
    }

    /// The f16 in the low 16 bits of `bits` as a `half`.
    pub(super) fn half_of(&mut self, bits: V) -> V {
        self.half_of_in(self.cur, bits)
    }

    /// The bits of the `half` `h` in the low 16 bits of an i32, the rest zero.
    pub(super) fn bits_of(&mut self, h: V) -> V {
        let c = self.cur;
        let i16t = self.s.m.int(16);
        let i32t = self.s.t.i32;
        let t = self.s.m.cast(c, Cast::Bitcast, h, i16t);
        self.s.m.cast(c, Cast::ZExt, t, i32t)
    }

    /// `bits` (an f16 in the low 16 bits) with an abs and a neg modifier
    /// applied to its sign bit, as a `half`.
    pub(super) fn half_with(&mut self, bits: V, abs: bool, neg: bool) -> V {
        let c = self.cur;
        let mut x = bits;
        if abs {
            let m = self.s.m.i32(0x7FFF);
            x = self.s.m.bin(c, Bin::And, x, m);
        }
        if neg {
            let m = self.s.m.i32(0x8000);
            x = self.s.m.bin(c, Bin::Xor, x, m);
        }
        self.half_of(x)
    }

    /// `a * b + c` of three halves, fused (`dx.op.tertiary.f16`, FMad).
    pub(super) fn fma_half(&mut self, a: V, b: V, c: V) -> V {
        let ht = self.s.m.half();
        self.s.op(self.cur, "tertiary.f16", Attr::ReadNone, ht, 46, &[a, b, c])
    }

    /// Unary `half` operation (`dx.op.unary.f16`).
    pub(super) fn unary_half(&mut self, op: u32, x: V) -> V {
        let ht = self.s.m.half();
        self.s.op(self.cur, "unary.f16", Attr::ReadNone, ht, op, &[x])
    }

    /// Clamps a `half` to `[0, 1]` (`dx.op.unary.f16`, Saturate = 7).
    pub(super) fn saturate_half(&mut self, x: V) -> V {
        self.unary_half(7, x)
    }

    /// Maximum (`max`) or minimum of two halves (`dx.op.binary.f16`, FMax = 35, FMin = 36).
    pub(super) fn max_min_half(&mut self, max: bool, a: V, b: V) -> V {
        let ht = self.s.m.half();
        self.s.op(self.cur, "binary.f16", Attr::ReadNone, ht, if max { 35 } else { 36 }, &[a, b])
    }

    /// Scalar native binary16 lowering for [`Lower::valu16`]. Returns `None`
    /// when the instruction is not eligible for native binary16 arithmetic.
    pub(super) fn try_native16_scalar(&mut self, inst: &Inst, name: &str, guard: Option<V>) -> Option<Result<(), Why>> {
        let Fields::Valu(v) = &inst.fields else {
            return None;
        };
        let is_arith = matches!(
            name,
            "v_add_f16" | "v_sub_f16" | "v_subrev_f16" | "v_mul_f16" | "v_fma_f16" | "v_fmac_f16"
        );
        let is_unary = matches!(
            name,
            "v_trunc_f16" | "v_floor_f16" | "v_ceil_f16" | "v_rndne_f16"
        ) || (self.x.mac.dxil_fast_math
            && matches!(
                name,
                "v_rcp_f16" | "v_sqrt_f16" | "v_rsq_f16" | "v_log_f16" | "v_exp_f16" | "v_fract_f16"
            ));
        let is_minmax = self.x.mac.fast_minmax
            && matches!(name, "v_min_f16" | "v_max_f16" | "v_min3_f16" | "v_max3_f16" | "v_med3_f16");
        if !(self.native16() && v.omod == 0 && (is_arith || is_unary || is_minmax)) {
            return None;
        }
        Some(self.lower_native16_scalar(inst, name, guard))
    }

    fn lower_native16_scalar(&mut self, inst: &Inst, name: &str, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let c = self.cur;
        let half = |l: &mut Self, k: usize| -> Result<V, Why> {
            let h = l.half_src(inst, k)?;
            Ok(l.half_with(h, v.abs >> k & 1 != 0, v.neg >> k & 1 != 0))
        };
        let a = half(self, 0)?;
        let mut r = match name {
            "v_rcp_f16" => {
                let one_bits = self.s.m.i32(0x3C00);
                let one = self.half_of(one_bits);
                self.s.m.bin(c, Bin::SDiv, one, a)
            }
            "v_sqrt_f16" => self.unary_half(24, a),
            "v_rsq_f16" => self.unary_half(25, a),
            "v_log_f16" => self.unary_half(23, a),
            "v_exp_f16" => self.unary_half(21, a),
            "v_fract_f16" => self.unary_half(22, a),
            "v_trunc_f16" => self.unary_half(29, a),
            "v_floor_f16" => self.unary_half(27, a),
            "v_ceil_f16" => self.unary_half(28, a),
            "v_rndne_f16" => self.unary_half(26, a),
            _ => {
                let b = half(self, 1)?;
                match name {
                    "v_add_f16" => self.s.m.bin(c, Bin::Add, a, b),
                    "v_sub_f16" => self.s.m.bin(c, Bin::Sub, a, b),
                    "v_subrev_f16" => self.s.m.bin(c, Bin::Sub, b, a),
                    "v_mul_f16" => self.s.m.bin(c, Bin::Mul, a, b),
                    "v_max_f16" => self.max_min_half(true, a, b),
                    "v_min_f16" => self.max_min_half(false, a, b),
                    "v_max3_f16" => {
                        let d = half(self, 2)?;
                        let t = self.max_min_half(true, a, b);
                        self.max_min_half(true, t, d)
                    }
                    "v_min3_f16" => {
                        let d = half(self, 2)?;
                        let t = self.max_min_half(false, a, b);
                        self.max_min_half(false, t, d)
                    }
                    "v_med3_f16" => {
                        let d = half(self, 2)?;
                        let hi = self.max_min_half(true, a, b);
                        let lo = self.max_min_half(false, a, b);
                        let mid = self.max_min_half(false, hi, d);
                        self.max_min_half(true, lo, mid)
                    }
                    _ => {
                        let acc = if name == "v_fmac_f16" {
                            // The accumulator is the destination's half that is written.
                            let Some(Operand::Vector { reg, .. }) = v.dst else {
                                return Err("an accumulator");
                            };
                            let x = self.i32_of(inst.read(Reg::V(reg)).ok_or("an accumulator")?)?;
                            let x = if v.opsel >> 3 & 1 != 0 {
                                let k16 = self.s.m.i32(16);
                                self.s.m.bin(c, Bin::LShr, x, k16)
                            } else {
                                x
                            };
                            let m = self.s.m.i32(0xFFFF);
                            let x = self.s.m.bin(c, Bin::And, x, m);
                            self.half_of(x)
                        } else {
                            half(self, 2)?
                        };
                        self.fma_half(a, b, acc)
                    }
                }
            }
        };
        if v.clamp {
            r = self.saturate_half(r);
        }
        let bits = self.bits_of(r);
        self.write_half(inst, bits, guard)
    }

    /// Packed native binary16 lowering for [`Lower::packed16`]. Returns `None`
    /// when the instruction is not eligible for native binary16 arithmetic.
    pub(super) fn try_native16_packed(
        &mut self,
        inst: &Inst,
        op: &str,
        n: usize,
        float: bool,
        guard: Option<V>,
    ) -> Option<Result<(), Why>> {
        let is_arith = matches!(op, "add_f16" | "mul_f16" | "fma_f16" | "fmac_f16");
        let is_minmax = self.x.mac.fast_minmax && matches!(op, "min_f16" | "max_f16");
        if !(float && (is_arith || is_minmax) && self.native16()) {
            return None;
        }
        Some(self.lower_native16_packed(inst, op, n, guard))
    }

    fn lower_native16_packed(&mut self, inst: &Inst, op: &str, n: usize, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let c = self.cur;
        let mut halves = Vec::new();
        for high in [false, true] {
            let mut xs = Vec::new();
            for k in 0..n {
                let h = if op == "fmac_f16" {
                    self.fmac_half(inst, k, high)?
                } else {
                    self.packed_src(inst, k, high, true)?
                };
                let neg = if high { v.neg_hi } else { v.neg };
                xs.push(self.half_with(h, false, neg >> k & 1 != 0));
            }
            let mut r = match op {
                "add_f16" => self.s.m.bin(c, Bin::Add, xs[0], xs[1]),
                "mul_f16" => self.s.m.bin(c, Bin::Mul, xs[0], xs[1]),
                "max_f16" => self.max_min_half(true, xs[0], xs[1]),
                "min_f16" => self.max_min_half(false, xs[0], xs[1]),
                _ => self.fma_half(xs[0], xs[1], xs[2]),
            };
            if v.clamp {
                r = self.saturate_half(r);
            }
            halves.push(self.bits_of(r));
        }
        let k16 = self.s.m.i32(16);
        let hi = self.s.m.bin(c, Bin::Shl, halves[1], k16);
        let r = self.s.m.bin(c, Bin::Or, halves[0], hi);
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a packed result outside a VGPR");
        };
        self.write(inst, Reg::V(reg), r, guard);
        Ok(())
    }
}
