//! The console's rectangle lists on the host. A rectangle comes as three
//! corners in any order (the blits put the right angle at `v1`, the tiled
//! lighting at `v0`), and the hardware adds the fourth opposite the right
//! angle `vc`, at `va + vb - vc`, for the position and every attribute. The
//! host has no such primitive; a geometry shader made for the vertex shader
//! that feeds it takes each triangle `(v0, v1, v2)`, finds the right angle
//! opposite its longest side, and emits the triangle with its completion
//! `(va, vb, v3)` (`va` before `vc`, `vb` after it), both turning the same
//! way. Integer outputs (which can only be flat) keep `va`'s value at the
//! fourth corner.

use super::bitcode::{Attr, Bin, Term, V, pred};
use super::shader::Shader;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// Which of a rectangle's three corners (x and y of each) holds the right
/// angle: the one opposite the longest side, else (ties, NaN) `1`. The
/// geometry shader of [`rectangle_gs`] makes the same choice on the GPU.
pub fn right_angle(xy: [[f32; 2]; 3]) -> usize {
    let side = |i: usize, j: usize| {
        let (dx, dy) = (xy[i][0] - xy[j][0], xy[i][1] - xy[j][1]);
        dx * dx + dy * dy
    };
    let (d12, d20, d01) = (side(1, 2), side(2, 0), side(0, 1));
    if d12 > d20 && d12 > d01 {
        0
    } else if d01 > d12 && d01 > d20 {
        2
    } else {
        1
    }
}

/// The geometry shader that completes the rectangles of the vertex shader
/// container `vs` (its output signature is the shader's input and output).
pub fn rectangle_gs(vs: &[u8]) -> Result<Vec<u8>, ShaderError> {
    let c = Container::parse(vs)?;
    let part = c
        .part(FourCC::OSG1)
        .ok_or(ShaderError::Malformed("a vertex shader without outputs"))?;
    let mut elements = super::signature(part.data)?;
    elements.retain(|e| e.row.is_some());
    for e in &mut elements {
        e.usage = (1 << e.cols) - 1;
    }
    let mut s = Shader::new(false);
    s.gs = Some(6);
    let b = s.entry;
    // Corner k's values, element by element, component by component.
    let mut corners: Vec<Vec<Vec<super::bitcode::V>>> = Vec::new();
    for k in 0..3u32 {
        let mut values = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let (ty, suffix) = if e.comp == 9 {
                (s.t.f32, ".f32")
            } else {
                (s.t.i32, ".i32")
            };
            let mut comps = Vec::new();
            for col in 0..e.cols {
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), s.m.i32(k)];
                comps.push(s.op(b, &format!("loadInput{suffix}"), Attr::ReadNone, ty, 4, &args));
            }
            values.push(comps);
        }
        corners.push(values);
    }
    // The right angle, as [`right_angle`] picks it from the position.
    let position = elements
        .iter()
        .position(|e| e.kind == 3 && e.cols >= 2 && e.comp == 9)
        .ok_or(ShaderError::Malformed("a rectangle list without a position"))?;
    let side = |s: &mut Shader, i: usize, j: usize| {
        let mut sum = None;
        for (&p, &q) in corners[i][position].iter().zip(&corners[j][position]).take(2) {
            let d = s.m.bin(b, Bin::Sub, p, q);
            let sq = s.m.bin(b, Bin::Mul, d, d);
            sum = Some(match sum {
                Some(x) => s.m.bin(b, Bin::Add, x, sq),
                None => sq,
            });
        }
        sum.expect("two columns")
    };
    let (d12, d20, d01) = (side(&mut s, 1, 2), side(&mut s, 2, 0), side(&mut s, 0, 1));
    let longest = |s: &mut Shader, d: V, others: [V; 2]| {
        let [x, y] = others.map(|o| s.m.cmp(b, pred::OGT, d, o));
        s.m.bin(b, Bin::And, x, y)
    };
    let (at0, at2) = (longest(&mut s, d12, [d20, d01]), longest(&mut s, d01, [d12, d20]));
    // `x0` if the right angle is at v0, `x2` if at v2, else `x1`.
    let pick = |s: &mut Shader, [x0, x1, x2]: [V; 3]| {
        let x = s.m.select(b, at2, x2, x1);
        s.m.select(b, at0, x0, x)
    };
    // The completing triangle (va, vb, v3), element by element.
    let mut second: [Vec<Vec<V>>; 3] = Default::default();
    for (id, e) in elements.iter().enumerate() {
        let mut cols: [Vec<V>; 3] = Default::default();
        let [c0, c1, c2] = [0, 1, 2].map(|k| &corners[k][id]);
        for ((&v0, &v1), &v2) in c0.iter().zip(c1).zip(c2) {
            let va = pick(&mut s, [v2, v0, v1]);
            let vb = pick(&mut s, [v1, v2, v0]);
            let v3 = if e.comp == 9 {
                let vc = pick(&mut s, [v0, v1, v2]);
                let sum = s.m.bin(b, Bin::Add, va, vb);
                s.m.bin(b, Bin::Sub, sum, vc)
            } else {
                va
            };
            for (k, v) in [va, vb, v3].into_iter().enumerate() {
                cols[k].push(v);
            }
        }
        for (k, c) in cols.into_iter().enumerate() {
            second[k].push(c);
        }
    }
    corners.extend(second);
    for triangle in [[0, 1, 2], [3, 4, 5]] {
        for k in triangle {
            for (id, e) in elements.iter().enumerate() {
                let suffix = if e.comp == 9 { ".f32" } else { ".i32" };
                for col in 0..e.cols {
                    let v = corners[k][id][usize::from(col)];
                    let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), v];
                    s.op(b, &format!("storeOutput{suffix}"), Attr::NoUnwind, s.t.void, 5, &args);
                }
            }
            let stream = [s.m.i8(0)];
            s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &stream);
        }
        let stream = [s.m.i8(0)];
        s.op(b, "cutStream", Attr::NoUnwind, s.t.void, 98, &stream);
    }
    s.inputs = elements.clone();
    s.outputs = elements;
    s.m.terminate(b, Term::Ret);
    Ok(s.finish())
}

/// How far [`conservative_gs`] grows a triangle's bounds, in clip space (x, y): half a pixel of a target at
/// least 20 by 12 pixels. A grid's size is not known when its pipeline is made; more than half a pixel only
/// shades pixels the triangle does not touch, which the programs it is for turn away themselves. The title's
/// grids, a pixel for 32x32 of the picture, are that large from a render size of 640x384 on; below it, a box
/// that only grazes a cell may still miss it.
pub const CONSERVATIVE_MARGIN: [f32; 2] = [1.0 / 20.0, 1.0 / 12.0];

/// Which triangles [`conservative_gs`] leaves out, as the rasterizer it stands in for would have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Culled {
    None,
    Front,
    Back,
}

/// A geometry shader standing in for conservative rasterization, which a host may not have: for each triangle of
/// the vertex shader container `vs` it emits a rectangle over every pixel the triangle touches (its bounds after
/// clipping at the camera's plane, grown by [`CONSERVATIVE_MARGIN`]), at depth 0.5. The rectangle also covers
/// pixels the triangle does not touch, so it is only for programs that draw into no target and test each pixel
/// themselves (volumes binned into a grid, one pixel a cell). Culling is done here, from the triangle's own
/// facing (`ccw`: counter-clockwise triangles are the front ones), so it draws with culling off. Every
/// output but the position keeps the first corner's value: they have to be flat ([`only_flat_inputs`]).
pub fn conservative_gs(vs: &[u8], culled: Culled, ccw: bool) -> Result<Vec<u8>, ShaderError> {
    let c = Container::parse(vs)?;
    let part = c
        .part(FourCC::OSG1)
        .ok_or(ShaderError::Malformed("a vertex shader without outputs"))?;
    let mut elements = super::signature(part.data)?;
    elements.retain(|e| e.row.is_some());
    for e in &mut elements {
        e.usage = (1 << e.cols) - 1;
    }
    let position = elements
        .iter()
        .position(|e| e.kind == 3 && e.cols == 4 && e.comp == 9)
        .ok_or(ShaderError::Malformed("a vertex shader without a whole position"))?;
    let mut s = Shader::new(false);
    s.gs = Some(6);
    let b = s.entry;
    let load = |s: &mut Shader, id: usize, float: bool, col: u8, k: u32| {
        let (ty, suffix) = if float { (s.t.f32, ".f32") } else { (s.t.i32, ".i32") };
        let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), s.m.i32(k)];
        s.op(b, &format!("loadInput{suffix}"), Attr::ReadNone, ty, 4, &args)
    };
    let f = |s: &mut Shader, v: f32| s.m.f32(v.to_bits());
    // Corner k's x, y and w.
    let corners: [[V; 3]; 3] = [0, 1, 2].map(|k| [0, 1, 3].map(|col| load(&mut s, position, true, col, k)));
    // Bounds over the corners in front of the camera's plane and the points where edges cross it.
    let eps = f(&mut s, 1.0e-4);
    let front = corners.map(|p| s.m.cmp(b, pred::OGT, p[2], eps));
    let (far, near) = (f(&mut s, 4.0), f(&mut s, -4.0));
    let mut low = [far, far];
    let mut high = [near, near];
    let widen = |s: &mut Shader, at: [V; 2], when: V, low: &mut [V; 2], high: &mut [V; 2]| {
        for axis in 0..2 {
            // Points next to the plane lie far outside the target on the right side of it.
            let v = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[at[axis], far]);
            let v = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[v, near]);
            let (lo, hi) = (s.m.select(b, when, v, far), s.m.select(b, when, v, near));
            low[axis] = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[low[axis], lo]);
            high[axis] = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[high[axis], hi]);
        }
    };
    let one = f(&mut s, 1.0);
    for (p, &ahead) in corners.iter().zip(&front) {
        let w = s.m.select(b, ahead, p[2], one);
        let at = [0, 1].map(|axis| s.m.bin(b, Bin::SDiv, p[axis], w));
        widen(&mut s, at, ahead, &mut low, &mut high);
    }
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let (p, q) = (corners[i], corners[j]);
        let crosses = s.m.bin(b, Bin::Xor, front[i], front[j]);
        let along = s.m.bin(b, Bin::Sub, q[2], p[2]);
        let along = s.m.select(b, crosses, along, one);
        let to = s.m.bin(b, Bin::Sub, eps, p[2]);
        let t = s.m.bin(b, Bin::SDiv, to, along);
        let at = [0, 1].map(|axis| {
            let d = s.m.bin(b, Bin::Sub, q[axis], p[axis]);
            let d = s.m.bin(b, Bin::Mul, d, t);
            let v = s.m.bin(b, Bin::Add, p[axis], d);
            s.m.bin(b, Bin::SDiv, v, eps)
        });
        widen(&mut s, at, crosses, &mut low, &mut high);
    }
    let any = s.m.bin(b, Bin::Or, front[0], front[1]);
    let mut kept = s.m.bin(b, Bin::Or, any, front[2]);
    if culled != Culled::None {
        // The sign of |x y w| over the corners is the triangle's turning as seen from the camera, also where
        // corners lie behind it: above zero counter-clockwise (y up).
        let minor = |s: &mut Shader, i: usize, j: usize, a: usize, c: usize| {
            let x = s.m.bin(b, Bin::Mul, corners[i][a], corners[j][c]);
            let y = s.m.bin(b, Bin::Mul, corners[i][c], corners[j][a]);
            s.m.bin(b, Bin::Sub, x, y)
        };
        let (yw, xw, xy) = (minor(&mut s, 1, 2, 1, 2), minor(&mut s, 1, 2, 0, 2), minor(&mut s, 1, 2, 0, 1));
        let x = s.m.bin(b, Bin::Mul, corners[0][0], yw);
        let y = s.m.bin(b, Bin::Mul, corners[0][1], xw);
        let w = s.m.bin(b, Bin::Mul, corners[0][2], xy);
        let d = s.m.bin(b, Bin::Sub, x, y);
        let d = s.m.bin(b, Bin::Add, d, w);
        let zero = f(&mut s, 0.0);
        let turns = if ccw == (culled == Culled::Back) { pred::OGT } else { pred::OLT };
        let shown = s.m.cmp(b, turns, d, zero);
        kept = s.m.bin(b, Bin::And, kept, shown);
    }
    // One left out has no area, outside the target.
    let outside = f(&mut s, 2.0);
    for axis in 0..2 {
        let margin = f(&mut s, CONSERVATIVE_MARGIN[axis]);
        let (lo, hi) = (s.m.bin(b, Bin::Sub, low[axis], margin), s.m.bin(b, Bin::Add, high[axis], margin));
        low[axis] = s.m.select(b, kept, lo, outside);
        high[axis] = s.m.select(b, kept, hi, outside);
    }
    let half = f(&mut s, 0.5);
    let flat: Vec<Vec<V>> = elements
        .iter()
        .enumerate()
        .map(|(id, e)| {
            if id == position {
                return Vec::new();
            }
            (0..e.cols).map(|col| load(&mut s, id, e.comp == 9, col, 0)).collect()
        })
        .collect();
    let [x0, y0, x1, y1] = [low[0], low[1], high[0], high[1]];
    for triangle in [[[x0, y0], [x1, y0], [x0, y1]], [[x0, y1], [x1, y0], [x1, y1]]] {
        for at in triangle {
            for (id, e) in elements.iter().enumerate() {
                let suffix = if e.comp == 9 { ".f32" } else { ".i32" };
                let here = [at[0], at[1], half, one];
                for col in 0..e.cols {
                    let v = if id == position { here[usize::from(col)] } else { flat[id][usize::from(col)] };
                    let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), v];
                    s.op(b, &format!("storeOutput{suffix}"), Attr::NoUnwind, s.t.void, 5, &args);
                }
            }
            let stream = [s.m.i8(0)];
            s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &stream);
        }
        let stream = [s.m.i8(0)];
        s.op(b, "cutStream", Attr::NoUnwind, s.t.void, 98, &stream);
    }
    s.inputs = elements.clone();
    s.outputs = elements;
    s.m.terminate(b, Term::Ret);
    Ok(s.finish())
}

/// Whether the pixel shader container `ps` reads the same over [`conservative_gs`]'s rectangles as over the
/// triangles: its attributes are all flat (`nointerpolation`), and besides them it has only its position and the
/// barycentrics (which only blend attributes, here equal at every corner); no facing and no primitive id. Read
/// from its pipeline state validation; false where that can't be read.
pub fn only_flat_inputs(ps: &[u8]) -> bool {
    fn read(ps: &[u8]) -> Option<bool> {
        let c = Container::parse(ps).ok()?;
        let d = c.part(FourCC::PSV0)?.data;
        let word = |at: usize| Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?) as usize);
        let info = word(0)?;
        let inputs = usize::from(*d.get(4 + 28)?);
        let mut at = 4 + info;
        let resources = word(at)?;
        at += 4;
        if resources > 0 {
            at += 4 + resources * word(at)?;
        }
        at += 4 + word(at)?;
        at += 4 + 4 * word(at)?;
        if inputs == 0 {
            return Some(true);
        }
        let size = word(at)?;
        at += 4;
        // Per element: name, indices, rows, start row, columns, semantic kind, component type, interpolation mode.
        (0..inputs).try_fold(true, |flat, i| {
            let e = d.get(at + i * size..at + (i + 1) * size)?;
            Some(flat && matches!((*e.get(11)?, *e.get(13)?), (3 | 28, _) | (0, 1)))
        })
    }
    read(ps).unwrap_or(false)
}

#[cfg(test)]
mod rule_tests {
    use super::right_angle;

    /// The right angle is found wherever it is; triangles that are no
    /// rectangle's take the corner opposite their longest side (their
    /// widest angle), and ties and NaN keep the blits' corner, `v1`.
    #[test]
    fn right_angles_are_found_in_any_order() {
        let (tl, bl, br, tr) = ([0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]);
        assert_eq!(right_angle([tl, bl, br]), 1);
        assert_eq!(right_angle([tl, bl, tr]), 0);
        assert_eq!(right_angle([bl, tr, tl]), 2);
        assert_eq!(right_angle([[0.0, 0.0], [3.0, 1.0], [1.0, 0.0]]), 2, "obtuse at v2");
        assert_eq!(right_angle([tl, tl, tl]), 1, "a point");
        assert_eq!(right_angle([tl, [f32::NAN, 0.0], br]), 1);
    }
}

#[cfg(test)]
mod conservative_tests {
    use super::super::bitcode::Term;
    use super::super::container::SigElement;
    use super::super::shader::Shader;
    use super::{Culled, conservative_gs, only_flat_inputs};
    use crate::dxbc::{Container, FourCC};

    fn element(name: &str, kind: u8, comp: u8, interp: u8, row: Option<u32>, cols: u8) -> SigElement {
        SigElement { name: name.into(), index: 0, kind, comp, interp, row, col: 0, cols, usage: (1 << cols) - 1, half: false }
    }

    fn shader(pixel: bool, inputs: Vec<SigElement>, outputs: Vec<SigElement>) -> Vec<u8> {
        let mut s = Shader::new(pixel);
        let b = s.entry;
        s.inputs = inputs;
        s.outputs = outputs;
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    /// The light volumes' pixel program has its position, the flat number of its volume and the barycentrics
    /// the console's layout leaves it. One that interpolates or asks for its triangle's facing is another matter.
    #[test]
    fn only_programs_that_read_the_same_over_the_rectangle_qualify() {
        let position = || element("SV_Position", 3, 9, 4, Some(0), 4);
        let flat = || element("TEXCOORD", 0, 5, 1, Some(1), 1);
        let ps = |inputs| shader(true, inputs, Vec::new());
        assert!(only_flat_inputs(&ps(vec![position(), flat()])));
        assert!(only_flat_inputs(&ps(vec![position(), flat(), element("SV_Barycentrics", 28, 9, 2, None, 3)])));
        assert!(only_flat_inputs(&ps(vec![position()])));
        assert!(!only_flat_inputs(&ps(vec![position(), element("TEXCOORD", 0, 9, 2, Some(1), 2)])), "interpolated");
        assert!(!only_flat_inputs(&ps(vec![position(), flat(), element("SV_IsFrontFace", 13, 5, 1, Some(2), 1)])), "facing");
        assert!(!only_flat_inputs(b"no container"));
    }

    /// The geometry shader keeps the vertex shader's outputs, whatever it culls, and needs a position.
    #[test]
    fn the_geometry_shader_passes_on_the_vertex_shaders_outputs() {
        let outputs = || vec![element("SV_Position", 3, 9, 0, Some(0), 4), element("TEXCOORD", 0, 5, 0, Some(1), 1)];
        let vs = shader(false, Vec::new(), outputs());
        for culled in [Culled::None, Culled::Front, Culled::Back] {
            for ccw in [false, true] {
                let gs = conservative_gs(&vs, culled, ccw).unwrap();
                let c = Container::parse(&gs).unwrap();
                let of = |part| super::super::signature(c.part(part).unwrap().data).unwrap().iter().map(|e| (e.kind, e.cols)).collect::<Vec<_>>();
                assert_eq!(of(FourCC::OSG1), [(3, 4), (0, 1)]);
                assert_eq!(of(FourCC::ISG1), of(FourCC::OSG1));
            }
        }
        assert!(conservative_gs(&shader(false, Vec::new(), outputs().split_off(1)), Culled::None, false).is_err());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::bitcode::{Attr, Term};
    use super::super::container::SigElement;
    use super::super::host::{Draw, Host};
    use super::super::shader::Shader;

    fn element(name: &str, kind: u8, interp: u8, row: u32, cols: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(row),
            col: 0,
            cols,
            usage: (1 << cols) - 1,
            half: false,
        }
    }

    /// A shader copying its inputs to its outputs (vertex), or writing
    /// target 0 from TEXCOORD (pixel).
    fn shader(pixel: bool) -> Vec<u8> {
        let mut s = Shader::new(pixel);
        let b = s.entry;
        let (inputs, outputs) = if pixel {
            (
                vec![element("SV_Position", 3, 4, 0, 4), element("TEXCOORD", 0, 2, 1, 2)],
                vec![element("SV_Target", 16, 0, 0, 4)],
            )
        } else {
            (
                vec![element("POSITION", 0, 0, 0, 4), element("TEXCOORD", 0, 0, 1, 2)],
                vec![element("SV_Position", 3, 0, 0, 4), element("TEXCOORD", 0, 0, 1, 2)],
            )
        };
        let load = |s: &mut Shader, id: u32, col: u8| {
            let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args)
        };
        let values: Vec<_> = if pixel {
            let one = s.m.f32(1f32.to_bits());
            vec![load(&mut s, 1, 0), load(&mut s, 1, 1), one, one]
        } else {
            [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1)]
                .into_iter()
                .map(|(id, c)| load(&mut s, id, c))
                .collect()
        };
        let mut k = 0;
        for (id, e) in outputs.iter().enumerate() {
            for col in 0..e.cols {
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), values[k]];
                s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
                k += 1;
            }
        }
        s.inputs = inputs;
        s.outputs = outputs;
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    /// One rectangle with a coordinate attribute, its right angle at each of
    /// the three corners in turn (the blits' top left, bottom left, bottom
    /// right; the tiled lighting's top left, bottom left, top right; and
    /// one with it last): every pixel of the square is drawn, the attribute
    /// interpolated over it, the missing half included. Three corners on one
    /// line draw nothing.
    #[test]
    fn rectangles_get_their_fourth_corner() {
        let (vs, ps) = (shader(false), shader(true));
        let gs = super::rectangle_gs(&vs).unwrap();
        if let Ok(mut v) =
            super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref())
        {
            for c in [&vs, &gs, &ps] {
                v.validate(&mut c.clone()).unwrap();
            }
        }
        let corner = |x: f32, y: f32| [x, y, 0.5, 1.0, x, y];
        let (tl, bl, br, tr) = (corner(-0.5, 0.5), corner(-0.5, -0.5), corner(0.5, -0.5), corner(0.5, 0.5));
        let orders = [[tl, bl, br], [tl, bl, tr], [bl, tr, tl], [tl, corner(0.0, 0.0), br]];
        for warp in [false, true] {
            let Ok(host) = Host::new(warp) else { continue };
            let root = host.root_signature_for(&[]).unwrap();
            let pso = host.pipeline_gs(&root, &vs, &gs, &ps).unwrap();
            for (n, order) in orders.iter().enumerate() {
                let vertices = order.concat();
                let draw = Draw {
                    roots: Vec::new(),
                    textures: &[],
                    samplers: &[],
                    vertices: &vertices,
                    stride: 24,
                    size: (32, 32),
                    mesh_groups: 0,
                };
                let texels = host.draw(&root, &pso, &draw).unwrap();
                for (i, t) in texels.iter().enumerate() {
                    let (x, y) = ((i % 32) as f32, (i / 32) as f32);
                    let (u, v) = ((x + 0.5) / 16.0 - 1.0, 1.0 - (y + 0.5) / 16.0);
                    let inside = n < 3 && u.abs() < 0.5 && v.abs() < 0.5;
                    let want = if inside { [u, v, 1.0, 1.0] } else { [0.0; 4] };
                    let near = t.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4);
                    assert!(near, "warp {warp} order {n} pixel ({x}, {y}): {t:?}, want {want:?}");
                }
            }
        }
    }
}
