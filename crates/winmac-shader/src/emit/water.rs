//! Water fixes, ported from an earlier GPL-3.0-or-later project (see NOTICE; its
//! `emit/by_hash.rs`, `by_hash/code.rs` and `emit/lower.rs`), which credits Nerr, aqu1nex,
//! TibixDev, iceboerg00 and PoolBoyVI for them.
//!
//! Two kinds, both for the water's programs alone and each keyed by the length and the FNV-1a
//! of the program's GFX10 code as stored (as that project keys them), so another build of a
//! program is left as it is:
//!
//! - [`CODE`]: stretches of console code replaced before anything reads the program (as
//!   [`super::postfx`] does). Each gives the same result on the console; on the host it fills
//!   what would otherwise come from memory nothing wrote (a group's shared words when its
//!   thread 0 is a dry pixel), takes no election across a console wave the host runs as two,
//!   or covers each 128x128 block of the water's resolve with both of its triangles.
//! - CS_TemporalResolve2_Water's two five-tap fallback searches ([`fallback_load`]): they
//!   take a neighbour's reflected radiance without the ray-ID test the program makes at its
//!   centre and its 85 guided taps. Where no ray was traced (an object in front of the
//!   water) the texel was never written and holds what another pass left in aliased memory:
//!   coloured specks along every edge between water and what stands in it. The lowering reads
//!   the ray ID at the same texel and takes black where it is rejected.
//!
//! Nothing changes unless [`with_water_fixes`] asks (`WINMAC_WATER_FIX`, `winmac-gpu`).
//!
//! The same mechanism carries one fix that is not the water's: CS_GenerateRayCoords, the
//! atmospheric fog's classifier ([`FOG_PROGRAMS`], `WINMAC_FOG_FIX`), from another of those
//! projects (its `by_hash/code.rs`), which credits geektechniquestudios and rinsrevenge.

use std::cell::Cell;

use crate::NativeProgram;

/// A replaced stretch: in the program whose code is `len` bytes with FNV-1a `fnv`, the bytes
/// `from..to` become `words`, then `s_nop` up to `to`.
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: &'static [u32],
}

const S_NOP: u32 = 0xBF80_0000;

/// The replacements (the water's entries of the project's `by_hash/code.rs`; its comments
/// there give each one's reasoning in full).
const CODE: &[Code] = &[
    // CS_TV_Tiled 5dc3b25986622949 (transmission volumetrics for water): thread 0 alone writes
    // the tile's two shared words; a tile whose thread 0 is dry reads words nothing wrote. Every
    // water lane writes the same two constants instead (the `v_cmpx` at 0x224).
    Code {
        len: 14528,
        fnv: 0xdd96_a4a9_16a1_62b7,
        from: 0x224,
        to: 0x228,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v19
    },
    // TV_Tiled_LocalLights 6f225b641c5b0708: the same tile and words (the `v_cmpx` at 0x238).
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x238,
        to: 0x23c,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v19
    },
    // TV_Tiled_LocalLights again: the light-bit loop carries the bits still to visit through
    // v105 and reads them back with `v_readfirstlane`; a host wave with none of the region's
    // lanes reads a v105 nothing wrote and loops to the limit. The scalar moves itself.
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3030,
        to: 0x3044,
        words: &[
            0xBED8_0300, // 3030 s_mov_b32 s88, s0 (v_mov_b32 v105, s0)
            0xBF82_0002, // 3034 s_branch 2 (to 0x3040, as in the title's code)
            0xBED8_0306, // 3038 s_mov_b32 s88, s6 (v_mov_b32 v105, s6)
                         // 303c, 3040 s_nop (v_readfirstlane_b32 s88, v105)
        ],
    },
    // CS_TransmissionVolumetrics 6871d6e4b3ac9a10: both copies of the body begin as
    // CS_TV_Tiled's tile does (black 16x16 blocks of render pixels along the waterline).
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x1c0,
        to: 0x1c4,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v20
    },
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x58b8,
        to: 0x58bc,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v20
    },
    // CS_TransmissionVolumetrics_VolumePortalsOnly a10179ab7eda0dc3: the same two copies.
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x1c0,
        to: 0x1c4,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v19
    },
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x5728,
        to: 0x572c,
        words: &[S_NOP], // v_cmpx_eq_u32 exec, 0, v19
    },
    // VS_WaterResolveTiled_Variant 24abbd85477b8da6: the corner of each vertex of a 128x128
    // block without vcc (v3 = ((place + 1) >> 1) & 2 added to v0), so the block's second
    // triangle covers it and the water's stencil and colour have no diamond holes.
    Code {
        len: 704,
        fnv: 0x38bf_6bf8_a176_2414,
        from: 0x1a4,
        to: 0x1dc,
        words: &[
            0x7E0A_540F, // 1a4 v_rcp_f32 v5, s15
            0x7E02_0D01, // 1a8 v_cvt_f32_u32 v1, v1
            0x7E04_0D02, // 1ac v_cvt_f32_u32 v2, v2
            0x2C06_0682, // 1b0 v_lshrrev_b32 v3, 2, v3: the block
            0x1608_0686, // 1b4 v_mul_u32_u24 v4, 6, v3: 6 * block
            0x4C06_0900, // 1b8 v_sub_nc_u32 v3, v0, v4: the place in the block
            0x7E08_540E, // 1bc v_rcp_f32 v4, s14
            0x4A06_0681, // 1c0 v_add_nc_u32 v3, 1, v3
            0x2C06_0681, // 1c4 v_lshrrev_b32 v3, 1, v3
            0x3606_0682, // 1c8 v_and_b32 v3, 2, v3
            0x4A00_0700, // 1cc v_add_nc_u32 v0, v0, v3
            0x0E08_08FF, // 1d0 v_mul_legacy_f32 v4, lit(0x43800000), v4
            0x4380_0000, // 1d4
                         // 1d8 s_nop
        ],
    },
    // TV_GenerateTiles 1aa247ed3653b616, the water's tile lists (dark blocks on the water):
    // each allocation elects one lane that adds the lane count; a console wave the host runs as
    // two takes slots the other half reserved. Here every lane adds 1 and takes the atomic's
    // own result as its slot.
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x6c8,
        to: 0x700,
        words: &[
            S_NOP,       // 6c8 (v_cmpx_eq_i32 exec, s14, v6: the election)
            0xBF88_0005, // 6cc s_cbranch_execz
            0xBE82_0381, // 6d0 s_mov_b32 s2, 1 (s_bcnt1_i32_b64 s2, s[2:3])
            0x7E0A_0202, // 6d4 v_mov_b32 v5, s2
            S_NOP,       // 6d8
            0xE0C8_4000, // 6dc buffer_atomic_add v5, off, s[36:39], 0 glc (dword 0)
            0x8009_0500, // 6e0
            0xBEFE_040C, // 6e4 s_mov_b64 exec, s[12:13]
            0x7E0C_0280, // 6e8 v_mov_b32 v6, 0 (v_mbcnt_lo_u32_b32 v6, exec_lo, 0)
            S_NOP,       // 6ec
            0xBF8C_3F70, // 6f0 s_waitcnt vmcnt(0)
            0xBE82_0380, // 6f4 s_mov_b32 s2, 0 (v_readfirstlane_b32 s2, v5)
            0x7E0A_0305, // 6f8 v_mov_b32 v5, v5 (v_mbcnt_hi_u32_b32 v5, exec_hi, v6)
                         // 6fc s_nop
        ],
    },
    Code {
        len: 2112,
        fnv: 0x377a_8d97_4fb8_631f,
        from: 0x72c,
        to: 0x76c,
        words: &[
            S_NOP,       // 72c (v_cmpx_eq_i32 exec, s14, v6: the election)
            0xBF88_0005, // 730 s_cbranch_execz
            0xBE82_0381, // 734 s_mov_b32 s2, 1 (s_bcnt1_i32_b64 s2, s[2:3])
            0x7E0A_0202, // 738 v_mov_b32 v5, s2
            S_NOP,       // 73c
            0xE0C8_4020, // 740 buffer_atomic_add v5, off, s[36:39], 0 offset:32 glc (dword 8)
            0x8009_0500, // 744
            0xBEFE_040C, // 748 s_mov_b64 exec, s[12:13]
            0xF420_008E, // 74c s_buffer_load_dword s2, s[28:31], 0xbc
            0xFA00_00BC, // 750
            0x7E0C_0280, // 754 v_mov_b32 v6, 0 (v_mbcnt_lo_u32_b32 v6, exec_lo, 0)
            S_NOP,       // 758
            0xBF8C_3F70, // 75c s_waitcnt vmcnt(0)
            0xBE83_0380, // 760 s_mov_b32 s3, 0 (v_readfirstlane_b32 s3, v5)
            0x7E0A_0305, // 764 v_mov_b32 v5, v5 (v_mbcnt_hi_u32_b32 v5, exec_hi, v6)
                         // 768 s_nop
        ],
    },
    // CS_GenerateRayCoords 022eb4531da1421b, the atmospheric fog's classifier: rectangular
    // patches of the previous frame's sky while panning past a bright sky.
    // Each group emits a 2x2 block of fog reconstruction tiles into one of two compacted lists
    // (an atomic reservation, then a store of the packed x:y). The final group can extend one
    // tile past the visible grid on either axis; a padded lane then takes a list slot and valid
    // tiles are left out of the indirect reconstruction. Each lane past the grid is masked after
    // the barriers and the intermediate texture writes and before the reservation, with the
    // dimensions of the list stride (s[12:13], the constants at 0xb90). The last instruction
    // keeps its offset: a PC-relative lookup table follows the code.
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x708,
        to: 0x718,
        words: &[
            0xBF88_002A, // 708 s_cbranch_execz 0x7b4 (the same exit, after the last barrier)
            0xF424_0318, // 70c s_buffer_load_dwordx2 s[12:13], s[48:51], 0xb90 (width, height)
            0xFA00_0B90, // 710
            0xBF8C_C07F, // 714 s_waitcnt lgkmcnt(0)
        ],
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x750,
        to: 0x75c,
        words: &[
            0x7DA8_000C, // 750 v_cmpx_gt_u32 s12, v0 (x < width)
            0x7DA8_0A0D, // 754 v_cmpx_gt_u32 s13, v5 (y < height)
            0xBF88_0016, // 758 s_cbranch_execz 0x7b4 (exit before the atomic and store)
        ],
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x76c,
        to: 0x780,
        words: &[
            0xD501_0002, // 76c v_cndmask_b32 v2, 1, 0, s4 (folds the list-select XOR)
            0x0011_0081, // 770
            0xD76F_0000, // 774 v_lshl_or_b32 v0, v0, 16, v5 (packs x:y)
            0x0415_2100, // 778
            0x7E02_0280, // 77c v_mov_b32 v1, 0 (an unused output channel)
        ],
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x798,
        to: 0x79c,
        words: &[
            0x9304_0D0C, // 798 s_mul_i32 s4, s12, s13 (the list stride)
        ],
    },
];

/// CS_TemporalResolve2_Water 9a33a94e28209a2f, by its code's length and FNV-1a.
const WATER_RESOLVE: (usize, u64) = (78_528, 0x50dd_1599_dd20_8467);

/// The byte offsets of its two five-tap fallback searches' radiance loads.
const FALLBACK_LOADS: &[usize] = &[
    0x12244, 0x12294, 0x122d0, 0x12314, 0x1236c, 0x1246c, 0x124bc, 0x124f8, 0x1253c, 0x12594,
];

/// (root parameter, dword in its table) of the radiance it searches and of the ray IDs.
pub(super) const RADIANCE: (u8, u32) = (1, 13 * 8);
pub(super) const RAY_ID: (u8, u32) = (1, 6 * 8);

/// Set in a texel's ray ID when its ray is rejected (also the no-ray sentinel); the centre and
/// the guided taps test it before taking radiance.
pub(super) const REJECT_BIT: u32 = 1 << 29;

/// The programs a fix applies to, by the first 16 hex digits of their container's BLAKE3 (as
/// the shader cache names them): which keys change, before the code is looked at.
const PROGRAMS: [&str; 7] = [
    "9a33a94e28209a2f",
    "5dc3b25986622949",
    "6f225b641c5b0708",
    "6871d6e4b3ac9a10",
    "a10179ab7eda0dc3",
    "24abbd85477b8da6",
    "1aa247ed3653b616",
];

/// The fog classifier's fix applies to this program (`WINMAC_FOG_FIX`).
const FOG_PROGRAMS: [&str; 1] = ["022eb4531da1421b"];

thread_local! {
    /// Whether this thread's translations take the fixes.
    static ON: Cell<bool> = const { Cell::new(false) };
    /// Whether the program being lowered is the water's resolve, with the fixes on.
    static RESOLVE: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with the water fixes on or off for what it translates; the setting before is put
/// back when `f` returns or unwinds.
pub fn with_water_fixes<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ON.set(self.0);
        }
    }
    let _restore = Restore(ON.replace(on));
    f()
}

/// Whether a fix is for the program whose container has the BLAKE3 `hash` (its first 16 hex
/// digits): the shader cache keys its translation apart.
pub fn water_fixes_for(hash: &str) -> bool {
    PROGRAMS.contains(&hash)
}

/// Whether the fog classifier's fix is for the program whose container has the BLAKE3 `hash`
/// (its first 16 hex digits); it is taken through [`with_water_fixes`] as the water's are.
pub fn fog_fix_for(hash: &str) -> bool {
    FOG_PROGRAMS.contains(&hash)
}

fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The fixes for `native`, in its console code before anything reads it; notes whether it is
/// the water's resolve for the lowering. Nothing unless [`with_water_fixes`] asks.
pub(super) fn apply(native: &mut NativeProgram) {
    RESOLVE.set(false);
    if !ON.get() {
        return;
    }
    let len = native.code.len();
    if len != WATER_RESOLVE.0 && !CODE.iter().any(|c| c.len == len) {
        return;
    }
    let fnv = code_key(&native.code);
    for c in CODE.iter().filter(|c| (c.len, c.fnv) == (len, fnv)) {
        let words = c.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (c.from..c.to).step_by(4).zip(words) {
            native.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    RESOLVE.set((len, fnv) == WATER_RESOLVE);
}

/// Whether the image load at byte `offset` of the program being lowered is one of the water
/// resolve's fallback radiance loads (with the fixes on).
pub(super) fn fallback_load(offset: usize) -> bool {
    RESOLVE.get() && FALLBACK_LOADS.contains(&offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stretch_fits_its_words_and_program() {
        for c in CODE {
            assert!(c.from < c.to && c.to <= c.len, "{:#x}..{:#x}", c.from, c.to);
            assert_eq!((c.from % 4, c.to % 4), (0, 0));
            assert!(c.words.len() * 4 <= c.to - c.from, "{:#x}", c.from);
        }
        assert!(FALLBACK_LOADS.iter().all(|&o| o % 4 == 0 && o < WATER_RESOLVE.0));
        assert_eq!(PROGRAMS.len(), 7);
        assert!(FOG_PROGRAMS.iter().all(|h| !PROGRAMS.contains(h)));
    }

    #[test]
    fn the_fog_fix_keeps_its_last_instruction_and_table_in_place() {
        // Its four stretches lie in the program, apart, and before 0x7b4, where its
        // `s_cbranch_execz`s land: the exit and the code after it are the title's.
        let fog: Vec<_> = CODE.iter().filter(|c| c.len == 2240).collect();
        assert_eq!(fog.len(), 4);
        assert!(fog.windows(2).all(|w| w[0].to <= w[1].from));
        assert!(fog.iter().all(|c| c.to <= 0x7b4 && c.fnv == 0x344d_95a2_00f6_26b7));
        // s_cbranch_execz simm16 jumps to pc + 4 + 4 * simm16.
        assert_eq!(0x708 + 4 + 4 * 0x2A, 0x7b4);
        assert_eq!(0x758 + 4 + 4 * 0x16, 0x7b4);
        assert!(fog_fix_for("022eb4531da1421b") && !water_fixes_for("022eb4531da1421b"));
    }

    #[test]
    fn the_fixes_stay_off_unless_asked() {
        assert!(!ON.get());
        assert!(with_water_fixes(true, || ON.get()));
        assert!(!ON.get());
        assert!(!fallback_load(FALLBACK_LOADS[0]));
    }
}
