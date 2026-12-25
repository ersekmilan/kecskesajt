//! Pixel normals sampled conditionally can see an undefined neighbouring
//! coordinate. Differentiate both pairs at their shared join instead.
//! Adapted from earlier GPL-3.0-or-later projects (see NOTICE).

use super::{Attr, Const, HashMap, Module, Op, Ty, V};

impl Module {
    fn road_op(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    fn road_undef(&self, v: V) -> bool {
        matches!(v, V::Const(i) if matches!(self.consts[i as usize].1, Const::Undef))
    }

    // The sampler choices have already been lowered. Emit just one call.
    fn road_call(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut all = vec![self.i32(opcode)];
        all.extend_from_slice(args);
        let params = all.iter().map(|&x| self.type_of(x)).collect();
        let ty = self.func_ty(ret, params);
        self.ptr(ty);
        let f = self.function(&format!("dx.op.{name}"), ty, Some(attr), false);
        self.call(block, f, all)
    }

    pub(crate) fn road_normal_gradients(&mut self) -> bool {
        let Some(&sample) = self.func_ids.get("dx.op.sample.f32") else {
            return false;
        };
        let reached = self.reached();
        let blocks = || self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]);
        let mut joins = HashMap::new();
        let mut channels = HashMap::<u32, u32>::new();
        for (block, b) in blocks() {
            joins.extend(b.phis.iter().map(|&id| (V::Inst(id), block)));
            for &id in &b.body {
                if let Op::Extract(V::Inst(read), channel) = self.insts[id as usize].op {
                    *channels.entry(read).or_default() |=
                        1u32.checked_shl(channel).unwrap_or(u32::MAX);
                }
            }
        }

        // The normals are the only reads of two channels (dmask 3) at a
        // selected pair. Register and block numbers differ between hosts.
        let mut sites = Vec::new();
        for (block, b) in blocks() {
            for (at, &id) in b.body.iter().enumerate() {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                if *f != sample || args.len() != 11 || channels.get(&id) != Some(&3) {
                    continue;
                }
                // Require two-dimensional coordinates. Do not guess the
                // derivatives of an additional axis or array coordinate.
                if !self.road_undef(args[5]) || !self.road_undef(args[6]) {
                    continue;
                }
                let (Some(&Op::Select(cond, u, s)), Some(&Op::Select(other, v, t))) =
                    (self.road_op(args[3]), self.road_op(args[4]))
                else {
                    continue;
                };
                let uv = [u, v, s, t];
                let Some(&join) = joins.get(&u) else {
                    continue;
                };
                if cond == other && uv.iter().all(|x| joins.get(x) == Some(&join)) {
                    sites.push((block, at, id, cond, join, uv));
                }
            }
        }
        let &[(.., join, uv), _, _, _] = sites.as_slice() else {
            return false;
        };
        // Walk the existing dominance tree strictly below the common join.
        let tree = self.dominator_tree();
        let mut below = vec![false; self.blocks.len()];
        let mut todo = tree.children[join].clone();
        while let Some(b) = todo.pop() {
            below[b] = true;
            todo.extend_from_slice(&tree.children[b]);
        }
        if !sites
            .iter()
            .all(|&(block, .., j, pairs)| j == join && pairs == uv && below[block])
        {
            return false;
        }

        // At the end of the join's body: below its phis, above its branch.
        let float = self.float();
        let gradients = [85, 86].map(|fine| {
            uv.map(|x| self.road_call(join, "unary.f32", Attr::ReadNone, float, fine, &[x]))
        });
        let undef = self.undef(float);
        // From the last read of a block to its first: `at` stays right.
        for &(block, at, id, cond, ..) in sites.iter().rev() {
            let rest = self.blocks[block].body.split_off(at);
            let axes = gradients.map(|[u, v, s, t]| {
                let x = self.select(block, cond, u, s);
                [x, self.select(block, cond, v, t), undef]
            });
            let Op::Call(_, args) = &self.insts[id as usize].op else {
                unreachable!()
            };
            // The same arguments, with the gradients before the level clamp.
            let mut args = args[1..].to_vec();
            args.splice(9..9, axes.into_iter().flatten());
            let ret = self.insts[id as usize].ty;
            let V::Inst(read) =
                self.road_call(block, "sampleGrad.f32", Attr::ReadOnly, ret, 63, &args)
            else {
                unreachable!()
            };
            // The read keeps its number: what extracts from it stands.
            self.blocks[block].body.pop();
            self.insts[id as usize].op = self.insts[read as usize].op.clone();
            self.blocks[block].body.extend(rest);
        }
        // Module::kept_and_ids omits declarations without live calls.
        true
    }
}

#[cfg(test)]
mod road_tests {
    use super::*;
    use crate::emit::bitcode::TypeDef;
    use crate::emit::{
        bitcode::{Bin, Term, pred},
        container::SigElement,
        shader::Shader,
    };

    const SAMPLE: &str = "dx.op.sample.f32";
    const GRAD: &str = "dx.op.sampleGrad.f32";

    /// How a program differs from the road material.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Shape {
        Road,
        /// One layer reads three channels, so it is no normal.
        ThreeChannels,
        ThirdCoordinate,
        /// One layer selects its two coordinates by different conditions.
        MixedSelect,
        /// One layer swaps the two coordinates.
        SwappedPair,
        /// One layer reads at a pair that does not join with the others.
        OtherJoin,
        /// One layer is read in the join itself, not below it.
        InJoin,
        Layers(usize),
    }

    struct Road {
        s: Shader,
        join: usize,
        uv: [V; 4],
        /// Block, read and the condition of its coordinates.
        sites: Vec<(usize, V, V)>,
    }

    fn element(name: &str, kind: u8, interp: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }
    }

    /// Two coordinate pairs that join below a branch, then layers that are
    /// each read in a branch of their own, as the road material does.
    fn road(shape: Shape) -> Road {
        let mut s = Shader::new(true);
        let f32t = s.t.f32;
        s.inputs.push(element("TEXCOORD", 0, 2));
        s.outputs.push(element("SV_Target", 16, 0));
        s.clean = 0;
        let entry = s.entry;
        let (zero, undef_i, undef) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.undef(f32t));
        let input = [0, 1, 2, 3].map(|c| {
            let col = s.m.i8(c);
            let id = s.m.i32(0);
            s.op(
                entry,
                "loadInput.f32",
                Attr::ReadNone,
                f32t,
                4,
                &[id, zero, col, undef_i],
            )
        });
        let image = s.heap_handle(entry, zero, false, false, (2, 0x409));
        let sampler = s.heap_handle(entry, zero, true, false, (14, 0));
        let level = s.m.f32(0);
        let k = |s: &mut Shader, x: f32| s.m.f32(x.to_bits());

        // The parallax: a read in each arm keeps it a branch.
        let (left, right, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        let half = k(&mut s, 0.5);
        let steep = s.m.cmp(entry, pred::OGT, input[2], half);
        s.m.terminate(entry, Term::CondBr(steep, left, right));
        let arms = [left, right].map(|b| {
            let r = s.op(
                b,
                "sampleLevel.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                62,
                &[
                    image, sampler, input[0], input[1], undef, undef, zero, zero, undef_i, level,
                ],
            );
            let height = s.m.extract(b, r, u32::from(b == right));
            let uv = [0, 1, 2, 3].map(|n| {
                let by = k(&mut s, 0.25 * (n + 1) as f32);
                let by = s.m.bin(b, Bin::Mul, height, by);
                s.m.bin(b, Bin::Add, input[n % 2], by)
            });
            s.m.terminate(b, Term::Br(join));
            uv
        });
        let uv = [0, 1, 2, 3].map(|n| {
            let phi = s.m.phi(join, f32t);
            s.m.set_phi(phi, vec![(arms[0][n], left), (arms[1][n], right)]);
            phi
        });
        // A value after the phis, so that the gradients are seen to follow.
        let mut sum = [s.m.bin(join, Bin::Mul, uv[0], uv[3]); 2];

        let layers = if let Shape::Layers(n) = shape { n } else { 4 };
        let (mut at, mut pair, mut sites) = (join, uv, Vec::new());
        for n in 0..layers {
            let odd = n + 1 == layers;
            if odd && shape == Shape::OtherJoin {
                let (arm, next) = (s.m.new_block(), s.m.new_block());
                let one = k(&mut s, 0.125);
                let c = s.m.cmp(at, pred::OGT, sum[0], one);
                s.m.terminate(at, Term::CondBr(c, arm, next));
                let r = s.op(
                    arm,
                    "sampleLevel.f32",
                    Attr::ReadOnly,
                    s.t.res_ret,
                    62,
                    &[
                        image, sampler, uv[0], uv[1], undef, undef, zero, zero, undef_i, level,
                    ],
                );
                let moved = s.m.extract(arm, r, 2);
                s.m.terminate(arm, Term::Br(next));
                pair = uv.map(|x| {
                    let phi = s.m.phi(next, f32t);
                    s.m.set_phi(phi, vec![(x, at), (moved, arm)]);
                    phi
                });
                at = next;
            }
            let in_join = n == 0 && shape == Shape::InJoin;
            let (layer, next) = if in_join {
                (at, at)
            } else {
                (s.m.new_block(), s.m.new_block())
            };
            let edge = k(&mut s, 0.1 * (n + 1) as f32);
            if !in_join {
                let weight = s.m.cmp(at, pred::OGT, input[3], edge);
                s.m.terminate(at, Term::CondBr(weight, layer, next));
            }
            let cond = s.m.cmp(layer, pred::OLT, input[2], edge);
            let other = if odd && shape == Shape::MixedSelect {
                s.m.cmp(layer, pred::OLT, input[3], edge)
            } else {
                cond
            };
            let [u, v, s1, t] = pair;
            let mut xy = [
                s.m.select(layer, cond, u, s1),
                s.m.select(layer, other, v, t),
            ];
            if odd && shape == Shape::SwappedPair {
                xy.swap(0, 1);
            }
            let clamp = k(&mut s, n as f32);
            let shift = s.m.i32(n as u32);
            let z = if odd && shape == Shape::ThirdCoordinate {
                input[2]
            } else {
                undef
            };
            let read = s.op(
                layer,
                "sample.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                60,
                &[
                    image, sampler, xy[0], xy[1], z, undef, shift, zero, undef_i, clamp,
                ],
            );
            let mut xy = [0, 1].map(|c| s.m.extract(layer, read, c));
            if odd && shape == Shape::ThreeChannels {
                let z = s.m.extract(layer, read, 2);
                xy[1] = s.m.bin(layer, Bin::Mul, xy[1], z);
            }
            sites.push((layer, read, cond));
            let added = [0, 1].map(|c| s.m.bin(layer, Bin::Add, sum[c], xy[c]));
            if in_join {
                sum = added;
                continue;
            }
            s.m.terminate(layer, Term::Br(next));
            sum = [0, 1].map(|c| {
                let phi = s.m.phi(next, f32t);
                s.m.set_phi(phi, vec![(sum[c], at), (added[c], layer)]);
                phi
            });
            at = next;
        }
        for c in 0..4u8 {
            let (id, col) = (s.m.i32(0), s.m.i8(c));
            let x = sum[usize::from(c % 2)];
            s.op(
                at,
                "storeOutput.f32",
                Attr::NoUnwind,
                s.t.void,
                5,
                &[id, zero, col, x],
            );
        }
        s.m.terminate(at, Term::Ret);
        Road { s, join, uv, sites }
    }

    fn count(m: &Module, name: &str) -> usize {
        m.written_call_blocks(name).len()
    }

    fn call_args<'a>(m: &'a Module, v: V, name: &str) -> Option<&'a [V]> {
        let Op::Call(f, args) = m.road_op(v)? else {
            return None;
        };
        (m.funcs[*f as usize].name == name).then_some(args)
    }

    /// The gradient values of `x`: x and y, made at the end of `join`.
    fn gradients_of(m: &Module, join: usize, x: V) -> [V; 2] {
        [85, 86].map(|fine| {
            let of_x = |&v: &V| {
                call_args(m, v, "dx.op.unary.f32")
                    .is_some_and(|a| a.len() == 2 && m.int_value(a[0]) == Some(fine) && a[1] == x)
            };
            let made: Vec<V> = m.blocks[join]
                .body
                .iter()
                .map(|&i| V::Inst(i))
                .filter(of_x)
                .collect();
            assert_eq!(made.len(), 1, "opcode {fine}");
            made[0]
        })
    }

    #[test]
    fn road_reads_take_the_gradients_of_the_pair_they_select() {
        let Road {
            mut s,
            join,
            uv,
            sites,
        } = road(Shape::Road);
        let before: Vec<Vec<V>> = sites
            .iter()
            .map(|&(_, read, _)| call_args(&s.m, read, SAMPLE).unwrap().to_vec())
            .collect();
        let phis = s.m.blocks[join].phis.clone();
        let body = s.m.blocks[join].body.clone();
        let reads_below = count(&s.m, "dx.op.sampleLevel.f32");
        assert!(s.m.road_normal_gradients());

        let m = &s.m;
        // Eight derivatives at the end of the join, and nothing else moved.
        assert_eq!(m.blocks[join].phis, phis);
        assert_eq!(m.blocks[join].body[..body.len()], body);
        assert_eq!(m.blocks[join].body.len(), body.len() + 8);
        assert!(matches!(m.term(join), Some(Term::CondBr(..))));
        assert_eq!(count(m, "dx.op.unary.f32"), 8);
        let [du, dv, ds, dt] = uv.map(|x| gradients_of(m, join, x));

        assert_eq!((count(m, SAMPLE), count(m, GRAD)), (0, 4));
        assert_eq!(count(m, "dx.op.sampleLevel.f32"), reads_below);
        for (&(block, read, cond), old) in sites.iter().zip(&before) {
            let V::Inst(id) = read else { unreachable!() };
            let at = m.blocks[block]
                .body
                .iter()
                .position(|&i| i == id)
                .expect("read in its branch");
            let args = call_args(m, read, GRAD).unwrap();
            assert_eq!((old.len(), args.len()), (11, 17));
            assert_eq!(m.int_value(args[0]), Some(63));
            // Views, coordinates, offsets and the level clamp are as they were.
            assert_eq!(args[1..10], old[1..10]);
            assert_eq!(args[16], old[10]);
            for axis in 0..2 {
                let g = &args[10 + 3 * axis..13 + 3 * axis];
                for (x, yes, no) in [(g[0], du, ds), (g[1], dv, dt)] {
                    let V::Inst(i) = x else { panic!("a select") };
                    assert!(m.blocks[block].body[..at].contains(&i));
                    let Op::Select(c, a, b) = m.insts[i as usize].op else {
                        panic!("a select")
                    };
                    assert_eq!((c, a, b), (cond, yes[axis], no[axis]));
                }
                assert!(m.road_undef(g[2]));
            }
        }
        for (name, attr, params) in [
            ("dx.op.unary.f32", Attr::ReadNone, 2),
            (GRAD, Attr::ReadOnly, 17),
        ] {
            let f = &m.funcs[m.func_ids[name] as usize];
            assert_eq!(f.attr, Some(attr));
            let TypeDef::Func(_, p) = &m.types[f.ty.0 as usize] else {
                panic!()
            };
            assert_eq!(p.len(), params);
        }
        // WinMac drops unused function declarations when writing bitcode.
        assert!(m.written_call_blocks(SAMPLE).is_empty());
        // A second look finds nothing left to do.
        assert!(!s.m.road_normal_gradients());
        assert!(s.finish().starts_with(b"DXBC"));
    }

    #[test]
    fn other_shapes_keep_every_read_and_byte() {
        for shape in [
            Shape::ThreeChannels,
            Shape::ThirdCoordinate,
            Shape::MixedSelect,
            Shape::SwappedPair,
            Shape::OtherJoin,
            Shape::InJoin,
            Shape::Layers(3),
            Shape::Layers(5),
        ] {
            let Road { mut s, sites, .. } = road(shape);
            let before = s.m.write();
            assert!(!s.m.road_normal_gradients(), "{shape:?}");
            assert_eq!(s.m.write(), before, "{shape:?}");
            assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), (sites.len(), 0));
            // The unchanged fixture can still be serialized.
            assert!(s.finish().starts_with(b"DXBC"));
        }
    }

    #[test]
    fn a_read_the_join_does_not_dominate_is_refused() {
        let Road {
            mut s, join, sites, ..
        } = road(Shape::Road);
        let Some(Term::CondBr(weight, ..)) = s.m.term(join) else {
            panic!()
        };
        // A way into the first layer around the join.
        let (entry, bypass) = (s.entry, s.m.new_block());
        let Some(Term::CondBr(steep, left, right)) = s.m.term(entry) else {
            panic!()
        };
        let around = s.m.new_block();
        s.m.terminate(entry, Term::CondBr(steep, left, bypass));
        s.m.terminate(bypass, Term::CondBr(steep, right, around));
        s.m.terminate(around, Term::Br(sites[0].0));
        assert!(
            matches!(s.m.term(join), Some(Term::CondBr(c, to, _)) if c == weight && to == sites[0].0)
        );
        let insts = s.m.insts.len();
        assert!(!s.m.road_normal_gradients());
        assert_eq!(s.m.insts.len(), insts);
        assert_eq!((count(&s.m, SAMPLE), count(&s.m, GRAD)), (4, 0));
    }

    #[test]
    fn road_finish_respects_the_pixel_switch() {
        use crate::emit::{clean, shader::CleanScope};
        let run = |mask| {
            let _scope = CleanScope::new(mask);
            let mut s = road(Shape::Road).s;
            s.clean = Shader::new(true).clean;
            s.finish()
        };
        let off = run(clean::ALL);
        let on = run(clean::ALL | clean::ROAD);
        assert_ne!(off, on);
        assert_eq!(run(clean::ALL), off);
        assert_eq!(run(clean::ALL | clean::ROAD), on);
        #[cfg(target_os = "macos")]
        {
            use winmac_metal_host::msc;
            if msc::library_path().is_none() {
                assert!(
                    std::env::var_os("WINMAC_REQUIRE_MSC").is_none(),
                    "missing Metal Shader Converter"
                );
                eprintln!("Metal Shader Converter unavailable, conversion skipped");
                return;
            }
            // Pixel stage and graphics flags from native_metal::send_stage.
            for dxil in [off, on] {
                msc::convert(&dxil, 2, 0xc01, std::iter::empty(), &[], &[], false)
                    .expect("convert road pixel shader");
            }
        }
    }
}
