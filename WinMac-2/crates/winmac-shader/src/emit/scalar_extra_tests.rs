//! Scalar sign extension (`s_sext_i32_i8` / `s_sext_i32_i16`), the scalar
//! absolute difference (`s_absdiff_i32`) and the float scale by a power of
//! two (`v_ldexp_f32`), lowered to DXIL. Every operand is a constant of the
//! program, so the translation's integer steps are over constants alone
//! (`Module::constant_call_args`, as `f64_tests` works its conversions):
//! the tests compare what the program stores with the CPU's own arithmetic.

use super::lower;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{gfx10, io, range, resource};

const S_ENDPGM: u32 = 0xBF81_0000;
const LITERAL: u32 = 255;

/// SOP1 `op s<dst>, <src>` (`src`: SGPR, an inline constant, or 255 with a
/// literal dword following).
const fn sop1(op: u32, dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | op << 8 | src
}

/// SOP2 `op s<dst>, <src0>, <src1>`.
const fn sop2(op: u32, dst: u32, src0: u32, src1: u32) -> u32 {
    0x8000_0000 | op << 23 | dst << 16 | src1 << 8 | src0
}

/// VOP1 `op v<dst>, <src>`.
const fn vop1(op: u32, dst: u32, src: u32) -> u32 {
    0x7E00_0000 | dst << 17 | op << 9 | src
}

/// VOP3 `op v<dst>, <src0>, <src1>` (two-source form, no modifiers).
const fn vop3(op: u32, dst: u32, src0: u32, src1: u32) -> [u32; 2] {
    [0x35 << 26 | op << 16 | dst, src0 | src1 << 9]
}

const S_SEXT_I32_I8: u32 = 0x019;
const S_SEXT_I32_I16: u32 = 0x01a;
const S_ABSDIFF_I32: u32 = 0x02c;
const V_LDEXP_F32: u32 = 0x362;
const V_MOV_B32: u32 = 0x001;

/// One scalar operation of a literal, its result moved to v0.
fn scalar_op(op: u32, x: u32) -> Vec<u32> {
    vec![sop1(op, 16, LITERAL), x, vop1(V_MOV_B32, 0, 16)]
}

/// `s_absdiff_i32` of two literals, its result moved to v0.
fn absdiff(a: u32, b: u32) -> Vec<u32> {
    vec![
        sop1(0x003, 16, LITERAL), // s_mov_b32 s16, a
        a,
        sop1(0x003, 17, LITERAL), // s_mov_b32 s17, b
        b,
        sop2(S_ABSDIFF_I32, 18, 16, 17),
        vop1(V_MOV_B32, 0, 18),
    ]
}

/// `v_ldexp_f32` of two literals in v1 and v2, its result left in v0.
fn ldexp(x: u32, n: i32) -> Vec<u32> {
    let mut w = vec![
        vop1(V_MOV_B32, 1, LITERAL),
        x,
        vop1(V_MOV_B32, 2, LITERAL),
        n as u32,
    ];
    w.extend(vop3(V_LDEXP_F32, 0, 256 + 1, 256 + 2));
    w
}

/// What the translation stores for each body, in order: a one-thread
/// compute program that runs each and stores v0 to its own dword of the raw
/// unordered view of the table at user data 4. `None` where the stored
/// value is not made from constants alone.
fn stored(bodies: &[Vec<u32>]) -> Vec<Option<u32>> {
    assert!(bodies.len() <= 1024);
    let mut code = vec![
        sop1(0x003, 5, 128), // s[4:5]: the table's address
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], null
    ];
    for (i, body) in bodies.iter().enumerate() {
        code.extend_from_slice(body);
        // buffer_store_dword v0, off, s[8:11], 0 offset:4 * i
        code.extend([0xE070_0000 | (4 * i as u32), 0x8002_0000]);
    }
    code.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 4,
            slot: 1,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [1, 1, 1],
        }),
        code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let (p, st) = range::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = st.unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let lowered = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
        atomic_locks: false,
        atomic_lock_rounds: false,
        atomic_umax: false,
        bias_as_gradients: false,
        host_wave32: false,
        narrow_waves: false,
        halves_local: Default::default(),
        mac: Default::default(),
        view_marks: false,
    })
    .unwrap();
    assert_eq!(lowered.stored_constants.len(), bodies.len());
    lowered.stored_constants
}

/// The test programs decode to the instructions their comments say.
#[test]
fn the_test_programs_are_what_their_comments_say() {
    let text = |words: &[u32]| {
        let code: Vec<u8> = words
            .iter()
            .chain(&[S_ENDPGM])
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let insts = gfx10::decode(&code).expect("decodes");
        let n = insts.len() - 1;
        insts[..n]
            .iter()
            .map(|i| i.text(true))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        text(&scalar_op(S_SEXT_I32_I8, 0x80)),
        "s_sext_i32_i8 s16, lit(0x00000080)\nv_mov_b32 v0, s16"
    );
    assert_eq!(
        text(&scalar_op(S_SEXT_I32_I16, 0x8000)),
        "s_sext_i32_i16 s16, lit(0x00008000)\nv_mov_b32 v0, s16"
    );
    assert_eq!(
        text(&absdiff(2, 5)),
        "s_mov_b32 s16, lit(0x00000002)\ns_mov_b32 s17, lit(0x00000005)\ns_absdiff_i32 s18, s16, s17\nv_mov_b32 v0, s18"
    );
    assert_eq!(
        text(&ldexp(0x3F80_0000, -3)),
        "v_mov_b32 v1, lit(0x3f800000)\nv_mov_b32 v2, lit(0xfffffffd)\nv_ldexp_f32 v0, v1, v2"
    );
}

#[test]
fn a_sign_extended_byte_or_word_is_the_cpus_own() {
    let mut values = vec![
        0, 1, 0x7F, 0x80, 0xFF, 0x100, 0x7FFF, 0x8000, 0xFFFF, 0x1_0000,
    ];
    values.extend([0x1234_5678, 0xFFFF_FF80, 0xFFFF_8000, u32::MAX, 0x8000_0000]);
    for op in [S_SEXT_I32_I8, S_SEXT_I32_I16] {
        let bodies: Vec<Vec<u32>> = values.iter().map(|&x| scalar_op(op, x)).collect();
        for (&x, got) in values.iter().zip(stored(&bodies)) {
            let want = if op == S_SEXT_I32_I8 {
                (x as u8 as i8 as i32) as u32
            } else {
                (x as u16 as i16 as i32) as u32
            };
            assert_eq!(got, Some(want), "op {op:#x} of {x:#010x}");
        }
    }
}
#[test]
fn an_absolute_difference_is_the_cpus_own_wrapping() {
    let values: [u32; 12] = [
        0,
        1,
        2,
        5,
        0x7FFF_FFFF,
        0x8000_0000,
        0x8000_0001,
        0xFFFF_FFFE,
        u32::MAX,
        0x1234_5678,
        0x4000_0000,
        0xC000_0000,
    ];
    let mut bodies = Vec::new();
    let mut wants = Vec::new();
    for &a in &values {
        for &b in &values {
            bodies.push(absdiff(a, b));
            // |a - b| wrapping: INT_MIN - 0 stays INT_MIN (the ISA's own
            // functional examples).
            wants.push((a as i32).wrapping_sub(b as i32).wrapping_abs() as u32);
        }
    }
    for (i, got) in stored(&bodies).into_iter().enumerate() {
        assert_eq!(
            got,
            Some(wants[i]),
            "case {i}: {wants:#x}",
            wants = wants[i]
        );
    }
    // The ISA's examples, spelled out.
    assert_eq!(stored(&[absdiff(0x8000_0000, 0)])[0], Some(0x8000_0000));
    assert_eq!(stored(&[absdiff(0x8000_0000, 1)])[0], Some(0x7FFF_FFFF));
    assert_eq!(stored(&[absdiff(0xFFFF_FFFF, 0)])[0], Some(1));
}

/// The absolute difference sets SCC iff its result is nonzero.
#[test]
fn an_absolute_difference_sets_scc_when_nonzero() {
    let bodies: Vec<Vec<u32>> = [(2u32, 5u32), (5, 2), (7, 7), (0x8000_0000, 0)]
        .iter()
        .map(|&(a, b)| {
            let mut w = absdiff(a, b);
            w.pop(); // drop the v_mov of the result
            w.extend([
                sop2(0x0a, 18, 129, 128), // s_cselect_b32 s18, 1, 0
                vop1(V_MOV_B32, 0, 18),
            ]);
            w
        })
        .collect();
    assert_eq!(stored(&bodies), vec![Some(1), Some(1), Some(0), Some(1)]);
}

/// Floats at the edges: zeros, denormals, the smallest normals, ordinary
/// numbers, the largest, infinities, NaNs.
fn float_edges() -> Vec<u32> {
    let mut v = vec![
        0x0000_0000,
        0x0000_0001,
        0x0000_1234,
        0x007F_FFFF,
        0x0080_0000,
        0x0080_0001,
        0x00C0_0000, // 1.5 * 2^-126: half-way ties below the normals
        0x3F00_0000,
        0x3F80_0000,
        0x4000_0000,
        0x3FC0_0000, // 1.5: mantissa bit 22 set
        0x4B80_0000,
        0x7F7F_FFFF,
        0x7F80_0000,
        0x7FC0_0000,
        0x7F80_0001,
        0x7FFF_FFFF,
        0x1F80_0000,
        0x5F80_0000,
    ];
    let negative: Vec<u32> = v.iter().map(|x| x | 0x8000_0000).collect();
    v.extend(negative);
    v
}

/// What `v_ldexp_f32` gives on the CPU: x * 2^n, with denormal inputs read
/// as zeros of their sign (the console's float mode), overflow to infinity
/// and underflow rounded to nearest even.
fn ldexp_model(x: u32, n: i32) -> u32 {
    let f = f32::from_bits(x);
    if f.is_nan() || f.is_infinite() {
        return x;
    }
    if x & 0x7F80_0000 == 0 {
        return x & 0x8000_0000;
    }
    let n = n.clamp(-300, 300);
    let scale = f64::exp2(f64::from(n));
    let r = f64::from(f) * scale;
    if r.is_infinite() || r > f64::from(f32::MAX) {
        return (x & 0x8000_0000) | 0x7F80_0000;
    }
    (r as f32).to_bits()
}

#[test]
fn a_scaled_float_is_the_cpus_own() {
    let exponents: [i32; 25] = [
        0,
        1,
        -1,
        2,
        -2,
        23,
        -23,
        24,
        -24,
        64,
        -64,
        100,
        -100,
        126,
        -126,
        127,
        -127,
        128,
        -128,
        149,
        -149,
        300,
        -300,
        i32::MIN,
        i32::MAX,
    ];
    let mut bodies = Vec::new();
    let mut wants = Vec::new();
    for &x in &float_edges() {
        for &n in &exponents {
            bodies.push(ldexp(x, n));
            wants.push(ldexp_model(x, n));
        }
    }
    let got = stored(&bodies);
    for (i, got) in got.into_iter().enumerate() {
        assert_eq!(
            got,
            Some(wants[i]),
            "case {i}: x={:#010x} n={} want {:#010x}",
            bodies[i][1],
            bodies[i][3] as i32,
            wants[i]
        );
    }
}

/// Denormal results round to nearest even, including the half-way cases
/// and the carry into the least normal.
#[test]
fn a_denormal_result_rounds_to_even() {
    // (x, n): 1.5 scaled to half-way between denormal encodings, and the
    // least normal plus a step halved (ties to even both ways).
    let cases: [(u32, i32); 8] = [
        (0x3FC0_0000, -149), // 1.5 * 2^-149: tie between 1 and 2, to even (2)
        (0x3FC0_0000, -150), // 0.75 * 2^-149: rounds to 1
        (0x3FA0_0000, -149), // 1.25 * 2^-149: rounds to 1
        (0x3FE0_0000, -149), // 1.75 * 2^-149: rounds to 2
        (0x0080_0001, -1),   // the least normal + 1 step, halved: tie to even
        (0x0080_0003, -1),   // ... odd quotient, up
        (0x7F7F_FFFF, 1),    // the largest float doubled: infinity
        (0x3FC0_0000, -128), // 1.5 * 2^-128: exact (0x0030_0000)
    ];
    let bodies: Vec<Vec<u32>> = cases.iter().map(|&(x, n)| ldexp(x, n)).collect();
    for (i, got) in stored(&bodies).into_iter().enumerate() {
        let (x, n) = cases[i];
        assert_eq!(got, Some(ldexp_model(x, n)), "x={x:#010x} n={n}");
    }
    assert_eq!(stored(&[ldexp(0x3FC0_0000, -149)])[0], Some(2));
    assert_eq!(stored(&[ldexp(0x3FC0_0000, -150)])[0], Some(1));
    assert_eq!(stored(&[ldexp(0x0080_0001, -1)])[0], Some(0x0040_0000));
    assert_eq!(stored(&[ldexp(0x0080_0003, -1)])[0], Some(0x0040_0002));
}

/// Zeros keep their sign whatever the exponent; denormal inputs read as
/// zeros of their sign; NaNs and infinities pass through untouched.
#[test]
fn special_inputs_keep_themselves() {
    let specials = [
        0x0000_0000u32,
        0x8000_0000,
        0x0000_0001,
        0x807F_FFFF,
        0x7F80_0000,
        0xFF80_0000,
        0x7FC0_0000,
        0x7F80_0001,
        0xFFF4_5678,
    ];
    let mut bodies = Vec::new();
    let mut wants = Vec::new();
    for &x in &specials {
        for n in [-1000i32, -1, 0, 1, 1000] {
            bodies.push(ldexp(x, n));
            wants.push(if x & 0x7FFF_FFFF >= 0x7F80_0000 {
                x // NaN or infinity: itself
            } else {
                x & 0x8000_0000 // zero or denormal: signed zero
            });
        }
    }
    for (i, got) in stored(&bodies).into_iter().enumerate() {
        assert_eq!(got, Some(wants[i]), "case {i}");
    }
}
