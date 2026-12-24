//! `image_bvh_intersect_ray` and `image_bvh64_intersect_ray` emulated
//! (decision 0005): one ray against one node of a BVH the console wrote, the
//! result in the hardware's encoding, so the program's own traversal runs
//! unchanged. Sources: the RDNA2 ISA guide ("Ray Tracing": operands, the
//! descriptor, return modes), AMD's GPURT (`IntersectCommon.hlsl`, its
//! software form of the instruction; node layouts in `BoxNode1_0.hlsli`,
//! `TriangleNode1_0.hlsli`, `Common.hlsl`) and Mesa RADV (`bvh.h`,
//! `radv_rt_common.c`: node structures, software box and triangle tests).
//!
//! * Address VGPRs, f32 unless named: node pointer (two dwords, low first, in
//!   the 64-bit form), ray extent, origin xyz, direction xyz, inverse
//!   direction xyz. (`a16` packs both directions as f16: refused.)
//! * Descriptor, 128 bits: base address over 256 in bits 0-39, box growth in
//!   ULPs 55-62, box sorting 63, node count minus 1 (a bound) 64-105, the
//!   triangle return mode 120 (1: barycentrics, 0: triangle id and hit
//!   status), a page-size hint 123, type 8 in 124-127. Programs build it in
//!   code; `resource` accepts box sorting, no growth, no bound and
//!   barycentrics (the page-size hint either way), what is emulated here.
//! * The node is at `base * 256 + (pointer & !7) * 8`; the pointer's low
//!   three bits are its type: 0-3 triangle, 4 box16, 5 box32, 6 instance, 7
//!   procedural. Instance and procedural nodes return four `0xffffffff`.
//! * Box nodes: child pointers in dwords 0-3, then four boxes, as f32 min xyz
//!   and max xyz (box32, 128 bytes) or f16 pairs `minx|miny, minz|maxx,
//!   maxy|maxz` (box16, 64 bytes). Per box and axis the planes give
//!   `(plane - origin) * inverse`; the near one (the min plane where the
//!   inverse is >= 0) bounds tmin, the far one tmax; `tmin = max(nears, 0)`,
//!   `tmax = min(fars, extent)`, a hit when `tmin <= tmax`. Hits keep their
//!   pointer, misses (and a NaN bound) give `0xffffffff`; the four are
//!   sorted by tmin with GPURT's network ((0,2), (1,3), (0,1), (2,3),
//!   (1,2)), misses last, equal distances in network order. Conservative
//!   where the sources differ: a ray lying in a plane (direction 0, origin on
//!   the plane: `0 * inf`) is not bounded by it, and the extent is inclusive.
//! * Triangle nodes, 64 bytes: vertices V0-V4 of three f32 from byte 0 (V4 at
//!   48, over the id fields of a node with fewer), the triangle id at 60.
//!   Type t tests (V0 V1 V2), (V1 V3 V2), (V2 V3 V4) or (V2 V4 V0) (GPURT's
//!   vertex table; its own builder writes types 0 and 1 only). Result: t's
//!   numerator and denominator, then the barycentric numerators that bits
//!   `8t..8t+1` (I) and `8t+2..8t+3` (J) of the triangle id pick (0 the first
//!   vertex's weight, 1 the second's, 2 the third's; 3, undefined, reads 0);
//!   RADV's nodes hold 9 there, the plain order. A positive denominator is a
//!   front face: the ray meets `(V1 - V0) x (V2 - V0)` head on. The test is
//!   watertight (Woop, Benthin and Wald, JCGT 2013, as RADV's): edges and
//!   vertices count as inside, a zero-area triangle and anything NaN miss,
//!   and a miss is `(+inf, 1, 0, 0)`. No extent test: programs compare t.
//!
//! The numerators' scale is the emulation's own (the hardware's is not
//! public); programs use the ratios and the denominator's sign.

use super::{Lower, Why};
use crate::emit::bitcode::{Bin, Cast, Module, Term, V, pred};
use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Reg};
use crate::emit::UserData;
use crate::resource::Source;
use crate::RootType;

const INVALID: u32 = u32::MAX;

/// A triangle node's result for a miss: t `+inf` over 1, barycentrics 0.
const TRIANGLE_MISS: [u32; 4] = [0x7F80_0000, 0x3F80_0000, 0, 0];

/// Where a site reads its nodes.
enum Nodes {
    /// A raw buffer and the node's byte offset in it.
    Buffer(V, V),
    /// The node's 64-bit GPU address.
    Raw(V),
}

/// A title-memory lookup of a node's byte: the raw buffer, the byte's
/// offset in it, its address's low dword.
#[derive(Clone, Copy)]
struct Lookup {
    h: V,
    at: V,
    lo: V,
}

/// A ray: extent, origin, direction, inverse direction (f32).
struct Ray {
    extent: V,
    origin: [V; 3],
    dir: [V; 3],
    inv: [V; 3],
}

impl Lower<'_> {
    pub(super) fn bvh(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            rsrc,
            a16,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        // Mac (`Options::ray_queries`): the instruction stands for a whole
        // walk, taken out of the program: a host ray query.
        if let Some(plan) = crate::emit::queries::current() {
            let at = inst.machine.offset;
            for q in &plan.queries {
                match &q.query.candidates {
                    None if q.query.at == at => return self.query(inst, q, b, i),
                    Some(c) if c.trace == at => return self.query_trace(inst, q, c, b, i),
                    Some(c) if q.query.at == at => return self.query_step(inst, q, c, b, i),
                    Some(c) if c.commit == at => return self.query_commit(inst, q, c, b, i),
                    _ => {}
                }
            }
        }
        if *a16 {
            return Err("a BVH intersection with 16-bit directions");
        }
        let wide = inst.name() == "image_bvh64_intersect_ray";
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        let word = |l: &mut Self, k: usize| -> Result<V, Why> {
            let v = regs
                .get(k)
                .and_then(|&r| inst.read(Reg::V(r)))
                .ok_or("a BVH intersection operand")?;
            l.i32_of(v)
        };
        let node = word(self, 0)?;
        let node_hi = if wide { Some(word(self, 1)?) } else { None };
        let first = 1 + usize::from(wide);
        let mut f = [self.s.m.f32(0); 10];
        for (k, x) in f.iter_mut().enumerate() {
            let w = word(self, first + k)?;
            *x = self.as_float(w);
        }
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            dir: [f[4], f[5], f[6]],
            inv: [f[7], f[8], f[9]],
        };
        let Operand::Vector { reg: out, .. } = *data else {
            return Err("a BVH intersection result");
        };
        let guard = self.guard(b, i)?;
        // Mac (`Mac::bvh_miss`): no node is
        // read; by the pointer's type, a triangle node gives the triangle
        // miss `(+inf, 1, 0, 0)` and any other node four `0xffffffff` (a box
        // without children, as instance and procedural nodes), so a walk
        // ends at its first node.
        if self.x.mac.bvh_miss {
            let c = self.cur;
            let seven = self.s.m.i32(7);
            let ty = self.s.m.bin(c, Bin::And, node, seven);
            let four = self.s.m.i32(4);
            let is_tri = self.s.m.cmp(c, pred::IULT, ty, four);
            let none = self.s.m.i32(INVALID);
            for (k, miss) in TRIANGLE_MISS.into_iter().enumerate() {
                let m = self.s.m.i32(miss);
                let x = self.s.m.select(c, is_tri, m, none);
                self.write(inst, Reg::V(out + k as u8), x, guard);
            }
            return Ok(());
        }
        let c = self.cur;
        let i64t = self.s.m.int(64);
        // The node's byte offset from the BVH's base: (pointer & !7) * 8.
        let not7 = self.s.m.i32(!7);
        let lo = self.s.m.bin(c, Bin::And, node, not7);
        let nodes = match self.descriptors.get(&((b, i), false)).copied() {
            Some(src) if matches!(src, Source::Built { .. }) => {
                // shortcut: the root address is taken to be 256-byte aligned
                // (the descriptor drops its low byte, not known here).
                let (k, dynamic) = self.built_offset(src)?;
                let three = self.s.m.i32(3);
                let mut at = self.s.m.bin(c, Bin::Shl, lo, three);
                let k = self.s.m.i32(k);
                at = self.s.m.bin(c, Bin::Add, at, k);
                if let Some(d) = dynamic {
                    at = self.s.m.bin(c, Bin::Add, at, d);
                }
                // A root view is title memory there (bounds-checked).
                match self.root_address(src) {
                    Some((root_lo, root_hi)) => {
                        self.s.flags |= super::flags::INT64;
                        let base = wide64(self, root_lo, root_hi);
                        let zero = self.s.m.i32(0);
                        let at = wide64(self, at, zero);
                        Nodes::Raw(self.s.m.bin(c, Bin::Add, base, at))
                    }
                    None => Nodes::Buffer(self.handle((b, i), src, false, (11, 0))?, at),
                }
            }
            Some(_) => return Err("a BVH descriptor"),
            None => {
                // base = (dword 0 | dword 1 bits 0-7 << 32) << 8.
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a BVH descriptor");
                };
                let mut d = Vec::new();
                for k in 0..2 {
                    let v = inst.read(Reg::S(code + k)).ok_or("a BVH descriptor")?;
                    d.push(self.i32_of(v)?);
                }
                self.s.flags |= super::flags::INT64;
                let ff = self.s.m.i32(0xFF);
                let hi = self.s.m.bin(c, Bin::And, d[1], ff);
                let base = wide64(self, d[0], hi);
                let k8 = self.s.m.int_const(i64t, 8);
                let base = self.s.m.bin(c, Bin::Shl, base, k8);
                let zero = self.s.m.i32(0);
                let ptr = wide64(self, lo, node_hi.unwrap_or(zero));
                let k3 = self.s.m.int_const(i64t, 3);
                let off = self.s.m.bin(c, Bin::Shl, ptr, k3);
                Nodes::Raw(self.s.m.bin(c, Bin::Add, base, off))
            }
        };
        // Inactive lanes may hold any pointer: they read nothing.
        let at = self.begin_guarded(guard);
        let r = self.bvh_lanes(&nodes, node, &ray);
        let r = match r {
            Ok(r) => r,
            Err(why) => {
                self.end_guarded(at, &[]);
                return Err(why);
            }
        };
        let zero = self.s.m.i32(0);
        let r = self.end_guarded(at, &r.map(|x| (x, zero)));
        for (k, &x) in r.iter().enumerate() {
            self.write(inst, Reg::V(out + k as u8), x, guard);
        }
        Ok(())
    }

    /// A walk as a host ray query (`emit::queries`; `ir::sites::substitute`
    /// says what `inst` reads and writes). D3D12's inline query: allocated
    /// in the entry block with its constant flags, traced with the walk's
    /// ray, t min and instance mask, and proceeded to its end. The walks
    /// taken have no candidate code: either every triangle is opaque to
    /// the query (a walk with no opacity test) or the non-opaque ones are
    /// left out (a walk that takes only opaque triangles), and the query
    /// commits the closest by itself.
    ///
    /// What the code after the walk finds in its registers:
    /// * the extent, or a t the walk computed: the committed t, or the
    ///   value on entry (the ray's t max) on a miss;
    /// * a barycentric: the committed triangle's, I its x and J its y;
    /// * the hit kind: 0xFE where the committed triangle faces the ray,
    ///   else 0xFF (the query's own facing, which takes the instance's
    ///   winding into account);
    /// * a node pointer: 1 on a hit (the code tests it against 0), the
    ///   value on entry on a miss;
    /// * a pass count: the value on entry. The count is of the console
    ///   walk's node tests against the title's cap on them, past which the
    ///   code takes the ray as a hit; the host's structure is another tree
    ///   whose traversal is not counted and not capped;
    /// * a flag that the walk reached its cap on passes: the constant it is
    ///   under the cap;
    /// * a register nothing reads, or one the walk leaves as it was: its
    ///   value on entry.
    fn query_structure(&mut self, structure: crate::emit::queries::Structure) -> Result<V, Why> {
        use crate::emit::queries::{SLOT_STRUCTURE, Structure, USER_STRUCTURE};
        match structure {
            Structure::Table { k, slot, dword } => {
                let free = self.x.native.layout.iter().map(|rp| u32::from(rp.user_data) + rp.sgprs).max().unwrap_or(0);
                let index = free + 4 + u32::from(k);
                self.user_reads.insert(
                    index,
                    UserData { index, slot, root: RootType::Other(USER_STRUCTURE + u32::from(k)), dword },
                );
                self.s.user_data = self.s.user_data.max(index + 1);
                Ok(self.s.structure_handle(SLOT_STRUCTURE + k))
            }
            Structure::Heap { load } => {
                self.heap[0] = true;
                let index = self.heap_index(load, 0, false)?;
                Ok(self.s.heap_structure_handle(self.cur, index, false))
            }
        }
    }

    fn query(&mut self, inst: &Inst, q: &crate::emit::queries::Planned, b: usize, i: usize) -> Result<(), Why> {
        use crate::emit::bitcode::Attr;
        use crate::ir::sites::{Cull, Opaque, Role, TMin};
        const FORCE_OPAQUE: u32 = 0x01;
        const ACCEPT_FIRST_HIT: u32 = 0x04;
        const CULL_BACK: u32 = 0x10;
        const CULL_FRONT: u32 = 0x20;
        const CULL_NON_OPAQUE: u32 = 0x80;
        const SKIP_PROCEDURAL: u32 = 0x200;
        /// `COMMITTED_TRIANGLE_HIT`.
        const TRIANGLE_HIT: u32 = 1;
        let guard = self.guard(b, i)?;
        let mut ray = Vec::new();
        for v in q.query.ray {
            let x = self.i32_of(v)?;
            ray.push(self.as_float(x));
        }
        let t_min = match q.query.t_min {
            TMin::Zero => self.s.m.f32(0),
            TMin::Value(v) => {
                let x = self.i32_of(v)?;
                self.as_float(x)
            }
        };
        let mut entry = Vec::new();
        for out in &q.query.results {
            entry.push(match out.entry {
                Some(v) => self.i32_of(v)?,
                None => self.s.m.i32(0),
            });
        }
        // The host is told which of the title's views the structure is: a
        // table slot (user-data dword it does not fill) or a heap index.
        let structure = self.query_structure(q.structure)?;
        // Occlusion-only walks that read no distance, barycentrics, facing, or
        // committed hit fields can end BVH traversal on the first opaque hit.
        let accept_first = q.query.fields.is_empty()
            && q.query.results.iter().all(|o| {
                matches!(
                    o.role,
                    Role::Pointer(_) | Role::Count | Role::Exec | Role::Kept | Role::Fixed(_)
                )
            });
        let flags = match q.query.opaque {
            Opaque::Force => FORCE_OPAQUE,
            Opaque::Only => CULL_NON_OPAQUE,
            Opaque::Found => 0,
            Opaque::ForceNon => 0x02,
        } | SKIP_PROCEDURAL
            | if accept_first { ACCEPT_FIRST_HIT } else { 0 }
            | match q.query.cull {
                Cull::None => 0,
                Cull::Back => CULL_BACK,
                Cull::Front => CULL_FRONT,
            };
        let flags = self.s.m.i32(flags);
        let (i32t, f32t, i1t, void) = (self.s.t.i32, self.s.t.f32, self.s.t.i1, self.s.t.void);
        let top = self.s.entry;
        let rq = self.s.op(top, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        self.query_handles.push((q.query.at, rq));
        // Only a ray the host can be given is traced; another is a miss.
        let dyn_flags = match q.query.flags {
            None => self.s.m.i32(0),
            Some(v) => {
                let x = self.i32_of(v)?;
                let valid_bits = self.s.m.i32(0x3FF);
                self.s.m.bin(self.cur, Bin::And, x, valid_bits)
            }
        };
        let valid = self.ray_valid(&ray, t_min);
        let traced = match guard {
            Some(g) => self.s.m.bin(self.cur, Bin::And, g, valid),
            None => valid,
        };
        let at = self.begin_guarded(Some(traced));
        let c = self.cur;
        let mask = self.s.m.i32(u32::from(q.query.mask));
        self.s.op(
            c,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            void,
            179,
            &[rq, structure, dyn_flags, mask, ray[1], ray[2], ray[3], t_min, ray[4], ray[5], ray[6], ray[0]],
        );
        let (step, done) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::Br(step));
        let more = self.s.op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[rq]);
        self.s.m.terminate(step, Term::CondBr(more, step, done));
        self.cur = done;
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        let committed = self.s.m.i32(TRIANGLE_HIT);
        let hit = self.s.m.cmp(done, pred::EQ, status, committed);
        let roles: Vec<Role> = q.query.results.iter().map(|o| o.role).collect();
        let t = (roles.contains(&Role::Extent) || roles.contains(&Role::T)).then(|| {
            let f = self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
            self.as_int(f)
        });
        // The committed triangle's barycentrics and facing, read where a
        // result asks for them.
        let mut bary = [None, None];
        for (k, role) in [Role::BaryI, Role::BaryJ].into_iter().enumerate() {
            if roles.contains(&role) {
                let component = self.s.m.i8(k as u8);
                let f = self.s.op(done, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 194, &[rq, component]);
                bary[k] = Some(self.as_int(f));
            }
        }
        let kind = roles.contains(&Role::HitKind).then(|| {
            let front = self.s.op(done, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 192, &[rq]);
            let (fe, ff) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
            self.s.m.select(done, front, fe, ff)
        });
        let mut values = Vec::new();
        for (out, &entry) in q.query.results.iter().zip(&entry) {
            let x = match out.role {
                Role::Extent | Role::T => self.s.m.select(done, hit, t.unwrap(), entry),
                Role::BaryI => self.s.m.select(done, hit, bary[0].unwrap(), entry),
                Role::BaryJ => self.s.m.select(done, hit, bary[1].unwrap(), entry),
                Role::HitKind => self.s.m.select(done, hit, kind.unwrap(), entry),
                Role::Pointer(_) => {
                    let pointer = self.s.m.i32(crate::emit::queries::pointer(q.id));
                    self.s.m.select(done, hit, pointer, entry)
                }
                Role::Fixed(k) => self.s.m.i32(k),
                _ => entry,
            };
            // (A ray that is not traced: the walk's constants all the
            // same, and each other result as on a miss.)
            values.push((x, if matches!(out.role, Role::Fixed(_)) { x } else { entry }));
        }
        let values = self.end_guarded(at, &values);
        for (out, x) in q.query.results.iter().zip(values) {
            self.write(inst, out.reg, x, guard);
        }
        Ok(())
    }

    /// Whether a ray is one to trace on the host: t min not above t max and
    /// no component a NaN. The console's walk of any other ray tests
    /// nodes and commits nothing; the host's answer to one is not defined.
    /// With [`Mac::ray_strict`] also every component finite and a direction
    /// that is not zero (a denormal counts as zero: the host flushes it),
    /// read from the exponent bits, which no float optimisation folds.
    fn ray_valid(&mut self, ray: &[V], t_min: V) -> V {
        let (c, strict) = (self.cur, self.x.mac.ray_strict);
        let mut ok = self.s.m.cmp(c, pred::OLE, t_min, ray[0]);
        // The strict test reads the exponent bits itself and finds NaNs too.
        if strict || !self.x.mac.nan_bits {
            return parts_valid(&mut self.s.m, c, strict, ok, &ray[1..7]);
        }
        for &x in &ray[1..7] {
            let nan = self.is_nan(x);
            let yes = self.s.m.bool(true);
            let ordered = self.s.m.bin(c, Bin::Xor, nan, yes);
            ok = self.s.m.bin(c, Bin::And, ok, ordered);
        }
        ok
    }

    /// The tracing instruction of a walk whose candidate code stays
    /// (`ir::sites::feed`): allocates the query and traces it with the ray
    /// in the walk's registers.
    fn query_trace(
        &mut self,
        inst: &Inst,
        q: &crate::emit::queries::Planned,
        c: &crate::ir::sites::Candidates,
        b: usize,
        i: usize,
    ) -> Result<(), Why> {
        use crate::emit::bitcode::Attr;
        use crate::ir::sites::{Cull, Mask, Opaque};
        let guard = self.guard(b, i)?;
        let read = |l: &mut Self, reg: Reg| -> Result<V, Why> {
            let v = inst.read(reg).ok_or("a query's register that is not read")?;
            l.i32_of(v)
        };
        let mut ray = Vec::new();
        for reg in c.ray {
            let x = read(self, reg)?;
            ray.push(self.as_float(x));
        }
        let t_min = match c.t_min {
            None => self.s.m.f32(0),
            Some(reg) => {
                let x = read(self, reg)?;
                self.as_float(x)
            }
        };
        let mask = match c.mask {
            Mask::Fixed(m) => self.s.m.i32(u32::from(m)),
            Mask::Register(reg) => {
                let x = read(self, reg)?;
                let low = self.s.m.i32(0xFF);
                self.s.m.bin(self.cur, Bin::And, x, low)
            }
        };
        let dyn_flags = match c.flags {
            None => self.s.m.i32(0),
            Some(reg) => {
                let x = read(self, reg)?;
                let valid_bits = self.s.m.i32(0x3FF);
                self.s.m.bin(self.cur, Bin::And, x, valid_bits)
            }
        };
        let structure = self.query_structure(q.structure)?;
        let flags = match q.query.opaque {
            Opaque::Force => 0x01,
            Opaque::Only => 0x80,
            Opaque::Found => 0,
            Opaque::ForceNon => 0x02,
        } | 0x200
            // A walk that ends a lane at its first commit: the host's
            // search ends there too (accept the first hit).
            | if c.state_kept { 0x04 } else { 0 }
            | match q.query.cull {
                Cull::None => 0,
                Cull::Back => 0x10,
                Cull::Front => 0x20,
            };
        let flags = self.s.m.i32(flags);
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let top = self.s.entry;
        let rq = self.s.op(top, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        self.query_handles.push((q.query.at, rq));
        // Only a ray the host can be given is traced, and only a traced
        // query is stepped: the stepping instruction reads which in the
        // pass's register.
        let valid = self.ray_valid(&ray, t_min);
        let traced = match guard {
            Some(g) => self.s.m.bin(self.cur, Bin::And, g, valid),
            None => valid,
        };
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let pass = self.s.m.select(self.cur, traced, one, zero);
        self.write(inst, crate::ir::sites::SCRATCH, pass, None);
        let at = self.begin_guarded(Some(traced));
        self.s.op(
            self.cur,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            void,
            179,
            &[rq, structure, dyn_flags, mask, ray[1], ray[2], ray[3], t_min, ray[4], ray[5], ray[6], ray[0]],
        );
        self.end_guarded(at, &[]);
        for &(reg, k) in &c.fixed {
            let x = self.s.m.i32(k);
            self.write(inst, reg, x, None);
        }
        for &(reg, scalar) in &c.copied {
            let x = read(self, scalar)?;
            self.write(inst, reg, x, None);
        }
        for &reg in &c.pointers {
            let x = self.s.m.i32(crate::emit::queries::pointer(q.id));
            self.write(inst, reg, x, None);
        }
        Ok(())
    }

    /// The ID (202, 208) or the contribution (214, 215) of a query's instance: 24 bits, with [`super::super::ray_places`] under
    /// half of the title's index.
    fn instance_word(&mut self, block: usize, rq: V, opcode: u32) -> V {
        let i32t = self.s.t.i32;
        let word = self.s.op(block, "rayQuery_StateScalar.i32", super::Attr::ReadOnly, i32t, opcode, &[rq]);
        if !super::super::ray_places() {
            return word;
        }
        let low = self.s.m.i32(0x00FF_FFFF);
        self.s.m.bin(block, Bin::And, word, low)
    }

    /// The stepping instruction: the query's next candidate, or once its
    /// committed hit where the walk has not seen it, as what the walk's
    /// triangle code reads of a triangle node (`ir::sites::Fed`).
    fn query_step(
        &mut self,
        inst: &Inst,
        q: &crate::emit::queries::Planned,
        c: &crate::ir::sites::Candidates,
        b: usize,
        i: usize,
    ) -> Result<(), Why> {
        use crate::emit::bitcode::Attr;
        use crate::ir::sites::{Fed, SCRATCH};
        let Some(&(_, rq)) = self.query_handles.iter().find(|h| h.0 == q.query.at) else {
            return Err("a ray query stepped before it is traced");
        };
        let guard = self.guard(b, i)?;
        let extent = inst.read(c.ray[0]).ok_or("a query's extent that is not read")?;
        let extent = self.i32_of(extent)?;
        let extent = self.as_float(extent);
        let (i32t, f32t, i1t) = (self.s.t.i32, self.s.t.f32, self.s.t.i1);
        // Only a query that was traced and has not ended (the pass before
        // was a candidate's, or this is the first).
        let before = inst.read(SCRATCH).ok_or("a query's pass that is not read")?;
        let before = self.i32_of(before)?;
        let one_ = self.s.m.i32(1);
        let live = self.s.m.cmp(self.cur, pred::EQ, before, one_);
        let stepped = match guard {
            Some(g) => self.s.m.bin(self.cur, Bin::And, g, live),
            None => live,
        };
        let at = self.begin_guarded(Some(stepped));
        let c0 = self.cur;
        let more = self.s.op(c0, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, 180, &[rq]);
        let (cand, last, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c0, Term::CondBr(more, cand, last));
        let (x0, x1) = (self.s.m.i8(0), self.s.m.i8(1));
        // The candidate: t, the facing, the barycentrics, the instance's
        // contribution.
        let t_c = self.s.op(cand, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[rq]);
        let front_c = self.s.op(cand, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 191, &[rq]);
        let u_c = self.s.op(cand, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 193, &[rq, x0]);
        let v_c = self.s.op(cand, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 193, &[rq, x1]);
        let n_c = self.instance_word(cand, rq, 214);
        let g_c = self.s.op(cand, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 203, &[rq]);
        let p_c = self.s.op(cand, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 204, &[rq]);
        self.s.m.terminate(cand, Term::Br(join));
        // No candidate: the committed hit, where it is nearer than the
        // walk's extent (an opaque triangle the host committed itself).
        let status = self.s.op(last, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(last, pred::EQ, status, one);
        let t_l = self.s.op(last, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
        let front_l = self.s.op(last, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, 192, &[rq]);
        let u_l = self.s.op(last, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 194, &[rq, x0]);
        let v_l = self.s.op(last, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, 194, &[rq, x1]);
        let n_l = self.instance_word(last, rq, 215);
        let g_l = self.s.op(last, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
        let p_l = self.s.op(last, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 210, &[rq]);
        let nearer = self.s.m.cmp(last, pred::OLT, t_l, extent);
        let unseen = self.s.m.bin(last, Bin::And, hit, nearer);
        let (zero, two) = (self.s.m.i32(0), self.s.m.i32(2));
        let pass_l = self.s.m.select(last, unseen, two, zero);
        self.s.m.terminate(last, Term::Br(join));
        self.cur = join;
        let joined = |l: &mut Self, ty, a: V, b2: V| {
            let phi = l.s.m.phi(join, ty);
            l.s.m.set_phi(phi, vec![(a, cand), (b2, last)]);
            phi
        };
        let t = joined(self, f32t, t_c, t_l);
        let front = joined(self, i1t, front_c, front_l);
        let u = joined(self, f32t, u_c, u_l);
        let v = joined(self, f32t, v_c, v_l);
        let n = joined(self, i32t, n_c, n_l);
        let geometry = joined(self, i32t, g_c, g_l);
        let primitive = joined(self, i32t, p_c, p_l);
        let pass = joined(self, i32t, one, pass_l);
        // The node test's dwords: the sign 1.0 for a front face and -1.0
        // for a back face, and the others times it, so the walk's own
        // division by it gives them back exactly.
        let (plus, minus, sign) = (self.s.m.i32(0x3F80_0000), self.s.m.i32(0xBF80_0000), self.s.m.i32(0x8000_0000));
        let flip = self.s.m.select(join, front, zero, sign);
        let den = self.s.m.select(join, front, plus, minus);
        let signed = |l: &mut Self, f: V| {
            let x = l.as_int(f);
            l.s.m.bin(l.cur, Bin::Xor, x, flip)
        };
        let dwords = [signed(self, t), den, signed(self, u), signed(self, v)];
        let none = self.s.m.cmp(join, pred::EQ, pass, zero);
        let seven = self.s.m.i32(7);
        let kind = self.s.m.select(join, none, seven, zero);
        let is_last = self.s.m.cmp(join, pred::EQ, pass, two);
        let opaque = self.s.m.select(join, is_last, one, zero);
        // The triangle node's words from +48: the geometry's index above
        // the low byte with the opaque bit below, the primitive's index
        // (twice: a node holds two triangles), and the order of the
        // vertices, each triangle's as stored.
        let eight = self.s.m.i32(8);
        let word = self.s.m.bin(join, Bin::Shl, geometry, eight);
        let word = self.s.m.bin(join, Bin::Or, word, opaque);
        let order = self.s.m.i32(crate::ir::sites::TRIANGLE_ORDER);
        // A node pointer: 1 while there is a triangle, 0 when the walk is
        // over (it ends at the top level, in no instance).
        let pointer = self.s.m.i32(crate::emit::queries::pointer(q.id));
        let pointer = self.s.m.select(join, none, zero, pointer);
        let low = self.s.m.i32(0x00FF_FFFF);
        let n = self.s.m.bin(join, Bin::And, n, low);
        let instance = self.s.m.bin(join, Bin::Shl, n, seven);
        let mut values: Vec<(V, V)> = Vec::new();
        for &(_, fed) in &c.fed {
            values.push(match fed {
                Fed::Dword(k) => (dwords[usize::from(k)], zero),
                Fed::Kind => (kind, seven),
                Fed::Pointer => (pointer, zero),
                Fed::Node(0) => (word, zero),
                Fed::Node(1 | 2) => (primitive, zero),
                Fed::Node(_) => (order, zero),
                Fed::Instance => (instance, zero),
            });
        }
        values.push((pass, zero));
        let values = self.end_guarded(at, &values);
        for (&reg, &x) in c.fed.iter().map(|f| &f.0).chain([&SCRATCH]).zip(&values) {
            self.write(inst, reg, x, None);
        }
        Ok(())
    }

    /// The committing instruction: where the walk's triangle code
    /// shortened its extent to the candidate's t, the candidate is
    /// committed on the host. The lane goes round again after a candidate.
    fn query_commit(
        &mut self,
        inst: &Inst,
        q: &crate::emit::queries::Planned,
        c: &crate::ir::sites::Candidates,
        b: usize,
        i: usize,
    ) -> Result<(), Why> {
        use crate::emit::bitcode::Attr;
        use crate::ir::sites::SCRATCH;
        let Some(&(_, rq)) = self.query_handles.iter().find(|h| h.0 == q.query.at) else {
            return Err("a ray query committed before it is traced");
        };
        let guard = self.guard(b, i)?;
        let extent = inst.read(c.ray[0]).ok_or("a query's extent that is not read")?;
        let extent = self.i32_of(extent)?;
        let pass = inst.read(SCRATCH).ok_or("a query's pass that is not read")?;
        let pass = self.i32_of(pass)?;
        let (f32t, void) = (self.s.t.f32, self.s.t.void);
        let one = self.s.m.i32(1);
        let candidate = self.s.m.cmp(self.cur, pred::EQ, pass, one);
        let ran = match guard {
            Some(g) => self.s.m.bin(self.cur, Bin::And, g, candidate),
            None => candidate,
        };
        let at = self.begin_guarded(Some(ran));
        let t = self.s.op(self.cur, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[rq]);
        let t = self.as_int(t);
        let taken = self.s.m.cmp(self.cur, pred::EQ, t, extent);
        let inner = self.begin_guarded(Some(taken));
        self.s.op(self.cur, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[rq]);
        self.end_guarded(inner, &[]);
        self.end_guarded(at, &[]);
        // The lane goes round again after a candidate: by the triangle
        // code's own state where it writes one (a walk that ends at its
        // first commit), else always.
        let go = if c.state_kept {
            let old = inst.read(c.state.0).ok_or("a query's state that is not read")?;
            self.i32_of(old)?
        } else {
            self.s.m.i32(c.state.1)
        };
        let stop = self.s.m.i32(u32::from(c.state.1 == 0));
        let x = self.s.m.select(self.cur, ran, go, stop);
        self.write(inst, c.state.0, x, None);
        for &reg in &c.more {
            self.write(inst, reg, one, None);
        }
        Ok(())
    }

    /// A load, after a walk taken as a query, of a field of the committed
    /// hit (`ir::sites::Field`): the query's committed field. The load ran
    /// where the walk left a node pointer, a hit; on a miss the code does
    /// not use what it reads.
    pub(super) fn query_field(
        &mut self,
        inst: &Inst,
        queries: &[(usize, u32)],
        field: crate::ir::sites::Field,
        candidate: bool,
        pointer: Option<crate::ir::Value>,
        b: usize,
        i: usize,
    ) -> Result<(), Why> {
        use crate::emit::bitcode::Attr;
        use crate::ir::sites::Field;
        let mut handles = Vec::new();
        for &(at, id) in queries {
            let Some(&(_, rq)) = self.query_handles.iter().find(|h| h.0 == at) else {
                return Err("a committed field read before its ray query");
            };
            handles.push((rq, id));
        }
        let rq = handles[0].0;
        let Fields::Flat { dst: Some(Operand::Vector { reg, .. }), addr, .. } = inst.fields else {
            return Err("a global load result");
        };
        let guard = self.guard(b, i)?;
        // A vertex: the slot's bytes in the node are the low bits of the
        // address (a node is 64 bytes, at a multiple of 64 from its
        // structure's address, which is 0).
        let vertex = if field == Field::TriangleVertex {
            let Some(Operand::Vector { reg: at, .. }) = addr else {
                return Err("a vertex load's address");
            };
            let at = inst.read(Reg::V(at)).ok_or("a vertex load's address")?;
            let at = self.i32_of(at)?;
            let low = self.s.m.i32(63);
            Some(self.s.m.bin(self.cur, Bin::And, at, low))
        } else {
            None
        };
        // Only in the lanes the load ran in: a query that was not traced,
        // or committed nothing, has no field to read.
        let guarded = self.begin_guarded(guard);
        let i32t = self.s.t.i32;
        let f32t = self.s.t.f32;
        // The dwords of the field of the committed hit (`false`) or of the
        // candidate, of the query `rq` whose structure is view `k`.
        let of = |l: &mut Self, candidate: bool, rq: V, k: Option<u8>| -> Vec<V> {
            let c = l.cur;
            let state = |l: &mut Self, opcode: u32| l.s.op(l.cur, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, opcode, &[rq]);
            match field {
                Field::InstanceBase => vec![l.s.m.i32(0)],
                // CommittedInstanceIndex / CandidateInstanceIndex; or the title's index out of the top bytes of the two below.
                Field::InstanceIndex if super::super::ray_places() => {
                    let (id, contribution) = (state(l, if candidate { 202 } else { 208 }), state(l, if candidate { 214 } else { 215 }));
                    let (top, high, eight) = (l.s.m.i32(24), l.s.m.i32(0xFF00), l.s.m.i32(16));
                    let id = l.s.m.bin(c, Bin::LShr, id, eight);
                    let id = l.s.m.bin(c, Bin::And, id, high);
                    let contribution = l.s.m.bin(c, Bin::LShr, contribution, top);
                    vec![l.s.m.bin(c, Bin::Or, id, contribution)]
                }
                Field::InstanceIndex => vec![state(l, if candidate { 201 } else { 207 })],
                // InstanceID.
                Field::InstanceId => vec![l.instance_word(c, rq, if candidate { 202 } else { 208 })],
                // InstanceContributionToHitGroupIndex.
                Field::InstanceContribution => vec![l.instance_word(c, rq, if candidate { 214 } else { 215 })],
                // GeometryIndex, in the node's place: above its low byte.
                Field::TriangleGeometry => {
                    let g = state(l, if candidate { 203 } else { 209 });
                    let eight = l.s.m.i32(8);
                    vec![l.s.m.bin(c, Bin::Shl, g, eight)]
                }
                // PrimitiveIndex.
                Field::TrianglePrimitive => vec![state(l, if candidate { 204 } else { 210 })],
                // A row of CommittedObjectToWorld3x4 /
                // CandidateObjectToWorld3x4.
                Field::InstanceTransform(row) => {
                    let opcode = if candidate { 186 } else { 188 };
                    let row = l.s.m.i32(u32::from(row));
                    (0..4)
                        .map(|col| {
                            let col = l.s.m.i8(col);
                            let x = l.s.op(c, "rayQuery_StateMatrix.f32", Attr::ReadOnly, f32t, opcode, &[rq, row, col]);
                            l.as_int(x)
                        })
                        .collect()
                }
                Field::TriangleOrder => vec![l.s.m.i32(crate::ir::sites::TRIANGLE_ORDER)],
                Field::BottomFrame => vec![l.s.m.i32(crate::ir::sites::BOTTOM_FRAME)],
                // The vertex in the slot, from the host's copy of the
                // bottom level's triangles (`winmac_gpu::rt`, `Range`; the
                // host binds the top level's instance array and the pool
                // as for a replacement that declares the view with
                // `positions`). A copy: dword 0 the geometries G, dwords 1
                // to G each geometry's first triangle, dword G + 1 the
                // triangles, then 36 bytes a triangle, its vertices in the
                // order of its indices. A query's triangle is of kind 1,
                // whose vertices 0, 1 and 2 are in the node's slots 1, 3
                // and 2. A hit whose bottom level has no copy, or whose
                // triangle is not in it, reads zeros.
                Field::TriangleVertex => {
                    use crate::emit::queries::{NO_COPY, SLOT_INSTANCES, SLOT_POOL};
                    let slot = vertex.expect("made above");
                    let k = k.expect("triangle vertices require a table structure");
                    let instances = l.s.root_uav_handle(SLOT_INSTANCES + k, false);
                    let pool = l.s.root_uav_handle(SLOT_POOL, false);
                    let instance = state(l, if candidate { 201 } else { 207 });
                    let geometry = state(l, if candidate { 203 } else { 209 });
                    let primitive = state(l, if candidate { 204 } else { 210 });
                    let (zero, four) = (l.s.m.i32(0), l.s.m.i32(4));
                    let at = l.s.m.bin(l.cur, Bin::Mul, instance, four);
                    let copy = l.raw_dword(instances, at);
                    let none = l.s.m.i32(NO_COPY);
                    let has = l.s.m.cmp(l.cur, pred::NE, copy, none);
                    let with_copy = l.begin_guarded(Some(has));
                    let geometries = l.raw_dword(pool, copy);
                    let in_copy = l.s.m.cmp(l.cur, pred::IULT, geometry, geometries);
                    let with_geometry = l.begin_guarded(Some(in_copy));
                    let c = l.cur;
                    let g4 = l.s.m.bin(c, Bin::Mul, geometry, four);
                    let g4 = l.s.m.bin(c, Bin::Add, g4, four);
                    let firsts = l.s.m.bin(c, Bin::Add, copy, g4);
                    let (first, next) = l.raw_pair(pool, firsts);
                    let count = l.s.m.bin(c, Bin::Sub, next, first);
                    let in_geometry = l.s.m.cmp(c, pred::IULT, primitive, count);
                    let with_triangle = l.begin_guarded(Some(in_geometry));
                    let c = l.cur;
                    // Slot 1 (byte 12) vertex 0, slot 3 (36) vertex 1,
                    // slot 2 (24) vertex 2.
                    let (b12, b24, b36) = (l.s.m.i32(12), l.s.m.i32(24), l.s.m.i32(36));
                    let is0 = l.s.m.cmp(c, pred::EQ, slot, b12);
                    let is1 = l.s.m.cmp(c, pred::EQ, slot, b36);
                    let v = l.s.m.select(c, is1, b12, b24);
                    let v = l.s.m.select(c, is0, zero, v);
                    let two = l.s.m.i32(2);
                    let header = l.s.m.bin(c, Bin::Add, geometries, two);
                    let header = l.s.m.bin(c, Bin::Mul, header, four);
                    let n = l.s.m.bin(c, Bin::Add, first, primitive);
                    let n = l.s.m.bin(c, Bin::Mul, n, b36);
                    let at = l.s.m.bin(c, Bin::Add, copy, header);
                    let at = l.s.m.bin(c, Bin::Add, at, n);
                    let at = l.s.m.bin(c, Bin::Add, at, v);
                    let (u, mask, al) = (l.s.m.undef(i32t), l.s.m.i8(7), four);
                    let r = l.raw_buffer_load(c, &[pool, at, u, mask, al]);
                    let mut xyz = Vec::new();
                    for d in 0..3 {
                        let x = l.s.m.extract(c, r, d);
                        xyz.push(l.as_int(x));
                    }
                    for at in [with_triangle, with_geometry, with_copy] {
                        let pairs: Vec<(V, V)> = xyz.iter().map(|&x| (x, zero)).collect();
                        xyz = l.end_guarded(at, &pairs);
                    }
                    xyz
                }
            }
        };
        // The structure view of each query (`None` for a heap-indexed view).
        let view = |at: usize| -> Option<u8> {
            crate::emit::queries::current().and_then(|plan| {
                plan.queries.iter().find(|q| q.query.at == at).and_then(|q| match q.structure {
                    crate::emit::queries::Structure::Table { k, .. } => Some(k),
                    crate::emit::queries::Structure::Heap { .. } => None,
                })
            })
        };
        let views: Vec<Option<u8>> = queries.iter().map(|q| view(q.0)).collect();
        if field == Field::TriangleVertex && views.iter().any(Option::is_none) {
            return Err("triangle vertices from a heap structure");
        }
        let zeros = |l: &mut Self, xs: &[V]| -> Vec<(V, V)> {
            let zero = l.s.m.i32(0);
            xs.iter().map(|&x| (x, zero)).collect()
        };
        let x = if candidate {
            // Inside the loop of a walk whose candidate code stays: the
            // candidate's, but in the last pass, which feeds the committed
            // hit (the query has no candidate then), the committed hit's.
            let pass = inst.read(crate::ir::sites::SCRATCH).ok_or("a candidate's field read with no pass")?;
            let pass = self.i32_of(pass)?;
            // (0 before 2, as the constants were first numbered.)
            let (_, two) = (self.s.m.i32(0), self.s.m.i32(2));
            let last = self.s.m.cmp(self.cur, pred::EQ, pass, two);
            let one = self.s.m.i32(1);
            let stepping = self.s.m.cmp(self.cur, pred::EQ, pass, one);
            let at_last = self.begin_guarded(Some(last));
            let committed = of(self, false, rq, views[0]);
            let pairs = zeros(self, &committed);
            let committed = self.end_guarded(at_last, &pairs);
            let at_candidate = self.begin_guarded(Some(stepping));
            let candidate = of(self, true, rq, views[0]);
            let pairs = zeros(self, &candidate);
            let candidate = self.end_guarded(at_candidate, &pairs);
            committed.iter().zip(&candidate).map(|(&a, &b)| self.s.m.select(self.cur, last, a, b)).collect()
        } else if let (Some(pointer), true) = (pointer, handles.len() > 1) {
            // Of the query whose number the lane's node pointer holds.
            let pointer = self.i32_of(pointer)?;
            let three = self.s.m.i32(3);
            let number = self.s.m.bin(self.cur, Bin::LShr, pointer, three);
            let mut x: Vec<V> = Vec::new();
            let zero = self.s.m.i32(0);
            for (n, &(rq, id)) in handles.iter().enumerate() {
                let id = self.s.m.i32(id);
                let this = self.s.m.cmp(self.cur, pred::EQ, number, id);
                let at = self.begin_guarded(Some(this));
                let y = of(self, false, rq, views[n]);
                let pairs = zeros(self, &y);
                let y = self.end_guarded(at, &pairs);
                x.resize(y.len(), zero);
                x = y.iter().zip(&x).map(|(&y, &x)| self.s.m.select(self.cur, this, y, x)).collect();
            }
            x
        } else {
            of(self, false, rq, views[0])
        };
        let pairs = zeros(self, &x);
        let x = self.end_guarded(guarded, &pairs);
        for (d, &x) in x.iter().enumerate() {
            self.write(inst, Reg::V(reg + d as u8), x, guard);
        }
        Ok(())
    }

    /// The four result dwords of `ray` against the node `node` points to.
    fn bvh_lanes(&mut self, nodes: &Nodes, node: V, ray: &Ray) -> Result<[V; 4], Why> {
        let (w, head) = self.node_dwords(nodes, 0, 16, None)?;
        let c = self.cur;
        let seven = self.s.m.i32(7);
        let ty = self.s.m.bin(c, Bin::And, node, seven);
        if self.x.mac.bvh_branch >= 2 {
            return self.bvh_lanes_by_kind(nodes, &w, head, ty, ray);
        }
        // The rest of a box32 node, read only for one.
        let five = self.s.m.i32(5);
        let is32 = self.s.m.cmp(c, pred::EQ, ty, five);
        let at = self.begin_guarded(Some(is32));
        let tail = match self.node_dwords(nodes, 16, 12, head) {
            Ok((t, _)) => t,
            Err(why) => {
                self.end_guarded(at, &[]);
                return Err(why);
            }
        };
        let zero = self.s.m.i32(0);
        let pairs: Vec<(V, V)> = tail.iter().map(|&t| (t, zero)).collect();
        let tail = self.end_guarded(at, &pairs);
        let w: Vec<V> = w.into_iter().chain(tail).collect();
        if self.x.mac.bvh_branch == 1 {
            // Mac (`Mac::bvh_branch` 1):
            // each test only where a lane's node is of its kind, so a wave
            // whose nodes are all boxes (most steps of a walk) skips the
            // triangle's.
            let c = self.cur;
            let four = self.s.m.i32(4);
            let six = self.s.m.i32(6);
            let is_tri = self.s.m.cmp(c, pred::IULT, ty, four);
            let t6 = self.s.m.bin(c, Bin::And, ty, six);
            let is_box = self.s.m.cmp(c, pred::EQ, t6, four);
            let none = self.s.m.i32(INVALID);
            let at = self.begin_guarded(Some(is_box));
            let boxes = self.bvh_box(&w, ty, None, ray);
            let boxes = self.end_guarded(at, &boxes.map(|x| (x, none)));
            let at = self.begin_guarded(Some(is_tri));
            let tri = self.bvh_triangle(&w, ty, ray);
            let tri = self.end_guarded(at, &tri.map(|x| (x, none)));
            let c = self.cur;
            return Ok(std::array::from_fn(|k| self.s.m.select(c, is_tri, tri[k], boxes[k])));
        }
        let boxes = self.bvh_box(&w, ty, None, ray);
        let tri = self.bvh_triangle(&w, ty, ray);
        let c = self.cur;
        let four = self.s.m.i32(4);
        let six = self.s.m.i32(6);
        let is_tri = self.s.m.cmp(c, pred::IULT, ty, four);
        let t6 = self.s.m.bin(c, Bin::And, ty, six);
        let is_box = self.s.m.cmp(c, pred::EQ, t6, four);
        let none = self.s.m.i32(INVALID);
        Ok(std::array::from_fn(|k| {
            let x = self.s.m.select(c, is_box, boxes[k], none);
            self.s.m.select(c, is_tri, tri[k], x)
        }))
    }

    /// [`Self::bvh_lanes`] under `Mac::bvh_branch` 2: the node's head `w` (16 dwords) tested
    /// by kind. A triangle needs neither the box slab tests nor their
    /// sorting network; instance and procedural nodes miss without either
    /// test; a box node's bounds are decoded on one branch per layout
    /// ([`Self::box_bounds`]) before the four children share the slab test.
    fn bvh_lanes_by_kind(
        &mut self,
        nodes: &Nodes,
        w: &[V],
        head: Option<Lookup>,
        ty: V,
        ray: &Ray,
    ) -> Result<[V; 4], Why> {
        let c = self.cur;
        let four = self.s.m.i32(4);
        let six = self.s.m.i32(6);
        let is_tri = self.s.m.cmp(c, pred::IULT, ty, four);
        let t6 = self.s.m.bin(c, Bin::And, ty, six);
        let is_box = self.s.m.cmp(c, pred::EQ, t6, four);
        let none = self.s.m.i32(INVALID);
        let tri_at = self.begin_guarded(Some(is_tri));
        let tri = self.bvh_triangle(w, ty, ray);
        let tri = self.end_guarded(tri_at, &tri.map(|v| (v, none)));
        let box_at = self.begin_guarded(Some(is_box));
        let bounds = match self.box_bounds(nodes, w, head, ty) {
            Ok(b) => b,
            Err(why) => {
                self.end_guarded(box_at, &[]);
                return Err(why);
            }
        };
        let boxes = self.bvh_box(&w[..4], ty, Some(&bounds), ray);
        // Outside the box branch, the triangle's result (or no child).
        let pairs: Vec<(V, V)> = boxes.into_iter().zip(tri).collect();
        let result = self.end_guarded(box_at, &pairs);
        Ok(std::array::from_fn(|i| result[i]))
    }

    /// A box node's four children's bounds (min xyz, max xyz), decoded on
    /// one branch per layout (`Mac::bvh_branch` 2): a
    /// box32 node reads its tail of 12 dwords there, a box16 node widens
    /// the halves its head holds (`w`: its 16 dwords).
    fn box_bounds(
        &mut self,
        nodes: &Nodes,
        w: &[V],
        head: Option<Lookup>,
        ty: V,
    ) -> Result<[[V; 6]; 4], Why> {
        let wide = self.s.m.new_block();
        let packed = self.s.m.new_block();
        let join = self.s.m.new_block();
        let five = self.s.m.i32(5);
        let is_wide = self.s.m.cmp(self.cur, pred::EQ, ty, five);
        self.s.m.terminate(self.cur, Term::CondBr(is_wide, wide, packed));

        self.cur = wide;
        let tail = match self.node_dwords(nodes, 16, 12, head) {
            Ok((t, _)) => t,
            Err(why) => {
                // Leave the blocks joined so the caller's guard can close.
                let at = self.cur;
                self.s.m.terminate(at, Term::Br(join));
                self.s.m.terminate(packed, Term::Br(join));
                self.cur = join;
                return Err(why);
            }
        };
        let full: Vec<V> = w[4..].iter().chain(&tail).map(|&v| self.as_float(v)).collect();
        let wide_end = self.cur;
        self.s.m.terminate(wide_end, Term::Br(join));

        self.cur = packed;
        let shift = self.s.m.i32(16);
        let mut halves = Vec::with_capacity(24);
        // f16 pairs: minx|miny, minz|maxx, maxy|maxz.
        for &pair in &w[4..] {
            let upper = self.s.m.bin(packed, Bin::LShr, pair, shift);
            halves.push(self.f16_to_f32(packed, pair));
            halves.push(self.f16_to_f32(packed, upper));
        }
        self.s.m.terminate(packed, Term::Br(join));

        self.cur = join;
        Ok(std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let k = 6 * i + j;
                let v = self.s.m.phi(join, self.s.t.f32);
                self.s.m.set_phi(v, vec![(full[k], wide_end), (halves[k], packed)]);
                v
            })
        }))
    }

    /// `n` dwords of the node from dword `from`, and in title memory the
    /// lookup they were read through, which reads past the first 64 bytes
    /// may reuse (`head`, [`Self::raw_load_past`]).
    fn node_dwords(
        &mut self,
        nodes: &Nodes,
        from: u32,
        n: u32,
        head: Option<Lookup>,
    ) -> Result<(Vec<V>, Option<Lookup>), Why> {
        let (h, at) = match (nodes, head) {
            (&Nodes::Buffer(h, at), _) => (h, at),
            (&Nodes::Raw(address), None) => {
                let (out, lookup) = self.raw_load(address, 4 * from, n);
                return Ok((out, Some(lookup)));
            }
            (&Nodes::Raw(address), Some(head)) => {
                return Ok((self.raw_load_past(address, head, 4 * from, n), None));
            }
        };
        let c = self.cur;
        let (u, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let mut out = Vec::new();
        for k in (0..n).step_by(4) {
            let m = (n - k).min(4);
            let off = self.s.m.i32(4 * (from + k));
            let off = self.s.m.bin(c, Bin::Add, at, off);
            let mask = self.s.m.i8((1u8 << m) - 1);
            let r = self.raw_buffer_load(c, &[h, off, u, mask, align]);
            for j in 0..m {
                let x = self.s.m.extract(c, r, j);
                out.push(self.as_int(x));
            }
        }
        Ok((out, None))
    }

    /// `dwords` dwords at byte `offset` past `address`, a 64-bit GPU address
    /// (`i64`), from title memory ([`Lower::memory`]), and the lookup they
    /// were read through.
    fn raw_load(&mut self, address: V, offset: u32, dwords: u32) -> (Vec<V>, Lookup) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let off = self.s.m.int_const(i64t, i64::from(offset));
        let a = self.s.m.bin(c, Bin::Add, address, off);
        let k32 = self.s.m.int_const(i64t, 32);
        let lo = self.s.m.cast(c, Cast::Trunc, a, self.s.t.i32);
        let hi = self.s.m.bin(c, Bin::LShr, a, k32);
        let hi = self.s.m.cast(c, Cast::Trunc, hi, self.s.t.i32);
        // Address bits 32-47, as the hardware takes them.
        let mask = self.s.m.i32(0xFFFF);
        let hi = self.s.m.bin(c, Bin::And, hi, mask);
        // A node (64 bytes, 64-byte aligned) lies in one 64 KiB page.
        self.pages.one_page = true;
        let (h, at) = self.memory(lo, hi, 4 * dwords, false, false, None);
        self.pages.one_page = false;
        let lookup = Lookup { h, at, lo };
        (self.raw_dwords(&lookup, 0, dwords), lookup)
    }

    /// [`Self::raw_load`] at byte `offset` past `address`, whose first byte
    /// `head` looked up. Where byte `offset` lies in the head's 64 KiB page
    /// the dwords are read through its lookup (the same view, its offset
    /// plus `offset`; a miss there is marked already): only lanes whose node
    /// crosses into the next page look up again.
    fn raw_load_past(&mut self, address: V, head: Lookup, offset: u32, dwords: u32) -> Vec<V> {
        let c = self.cur;
        let (page, last) = (self.s.m.i32(0xFFFF), self.s.m.i32(0x1_0000 - offset));
        let x = self.s.m.bin(c, Bin::And, head.lo, page);
        let crosses = self.s.m.cmp(c, pred::IUGE, x, last);
        if self.x.mac.bvh_branch == 4 {
            // The next page can belong to a different buffer. Read the
            // tail once per lane, through only the view owning that page.
            let same = self.s.m.new_block();
            let next = self.s.m.new_block();
            let join = self.s.m.new_block();
            self.s.m.terminate(c, Term::CondBr(crosses, next, same));
            self.cur = same;
            let reused = self.raw_dwords(&head, offset, dwords);
            self.s.m.terminate(same, Term::Br(join));
            self.cur = next;
            let (own, _) = self.raw_load(address, offset, dwords);
            // The page-miss bitmap update can create its own blocks.
            let end = self.cur;
            self.s.m.terminate(end, Term::Br(join));
            self.cur = join;
            return reused.into_iter().zip(own).map(|(a, b)| {
                let v = self.s.m.phi(join, self.s.t.i32);
                self.s.m.set_phi(v, vec![(a, same), (b, end)]);
                v
            }).collect();
        }
        let reused = self.raw_dwords(&head, offset, dwords);
        let at = self.begin_guarded(Some(crosses));
        let (own, _) = self.raw_load(address, offset, dwords);
        let pairs: Vec<(V, V)> = own.into_iter().zip(reused).collect();
        self.end_guarded(at, &pairs)
    }

    /// `dwords` dwords at byte `offset` past a lookup's byte.
    fn raw_dwords(&mut self, lookup: &Lookup, offset: u32, dwords: u32) -> Vec<V> {
        let c = self.cur;
        let (u, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let mut out = Vec::new();
        for k in (0..dwords).step_by(4) {
            let m = (dwords - k).min(4);
            let o = self.s.m.i32(offset + 4 * k);
            let o = self.s.m.bin(c, Bin::Add, lookup.at, o);
            let mask = self.s.m.i8((1u8 << m) - 1);
            let r = self.raw_buffer_load(c, &[lookup.h, o, u, mask, align]);
            for j in 0..m {
                let x = self.s.m.extract(c, r, j);
                out.push(self.as_int(x));
            }
        }
        out
    }

    /// The child pointers of a box node (`w`: its 28 dwords, past 16 zero
    /// unless box32), sorted by distance; with `bounds`, the children's
    /// bounds decoded already ([`Self::box_bounds`]) and `w` its first 4.
    fn bvh_box(&mut self, w: &[V], ty: V, bounds: Option<&[[V; 6]; 4]>, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let is16 = if bounds.is_none() {
            let four = self.s.m.i32(4);
            self.s.m.cmp(c, pred::EQ, ty, four)
        } else {
            self.s.m.bool(false)
        };
        let zero = self.s.m.f32(0);
        let (inf, ninf) = (
            self.s.m.f32(f32::INFINITY.to_bits()),
            self.s.m.f32(f32::NEG_INFINITY.to_bits()),
        );
        let none = self.s.m.i32(INVALID);
        let mut child = [none; 4];
        let mut key = [zero; 4];
        let compact = self.x.mac.bvh_branch >= 3;
        let signs = compact.then(|| ray.inv.map(|inv| self.s.m.cmp(c, pred::OGE, inv, zero)));
        for i in 0..4 {
            // min xyz, max xyz.
            let mut b = [zero; 6];
            match bounds {
                Some(bounds) => b = bounds[i],
                None => {
                    for (j, x) in b.iter_mut().enumerate() {
                        let wide = self.as_float(w[4 + 6 * i + j]);
                        // f16 pairs: minx|miny, minz|maxx, maxy|maxz.
                        let half = w[4 + 3 * i + j / 2];
                        let half = if j % 2 == 1 {
                            let k16 = self.s.m.i32(16);
                            self.s.m.bin(c, Bin::LShr, half, k16)
                        } else {
                            half
                        };
                        let half = self.f16_to_f32(c, half);
                        *x = self.s.m.select(c, is16, half, wide);
                    }
                }
            }
            let mut nan = self.s.m.bool(false);
            let (mut near, mut far) = (zero, inf);
            for a in 0..3 {
                let dlo = self.s.m.bin(c, Bin::Sub, b[a], ray.origin[a]);
                let dhi = self.s.m.bin(c, Bin::Sub, b[3 + a], ray.origin[a]);
                let tlo = self.s.m.bin(c, Bin::Mul, dlo, ray.inv[a]);
                let thi = self.s.m.bin(c, Bin::Mul, dhi, ray.inv[a]);
                let pos = match signs {
                    Some(signs) => signs[a],
                    None => self.s.m.cmp(c, pred::OGE, ray.inv[a], zero),
                };
                let mut n = self.s.m.select(c, pos, tlo, thi);
                let mut x = self.s.m.select(c, pos, thi, tlo);
                if compact {
                    // Ordered comparisons below already ignore NaNs, so a plane
                    // through the ray (0 * inf) is open without substitution.
                    // Reject every other NaN before losing the distance pairing.
                    for (t, d) in [(tlo, dlo), (thi, dhi)] {
                        let undefined = self.s.m.cmp(c, pred::UNO, t, t);
                        let off_plane = self.s.m.cmp(c, pred::UNE, d, zero);
                        let invalid = self.s.m.bin(c, Bin::And, undefined, off_plane);
                        nan = self.s.m.bin(c, Bin::Or, nan, invalid);
                    }
                } else {
                    // A ray in the plane (0 * inf) is not bounded by it.
                    for (t, d, open) in [(&mut n, [dlo, dhi], ninf), (&mut x, [dhi, dlo], inf)] {
                        let d = self.s.m.select(c, pos, d[0], d[1]);
                        let on = self.s.m.cmp(c, pred::OEQ, d, zero);
                        let undefined = self.s.m.cmp(c, pred::UNO, *t, *t);
                        let both = self.s.m.bin(c, Bin::And, on, undefined);
                        *t = self.s.m.select(c, both, open, *t);
                    }
                    for t in [n, x] {
                        let undefined = self.s.m.cmp(c, pred::UNO, t, t);
                        nan = self.s.m.bin(c, Bin::Or, nan, undefined);
                    }
                }
                let more = self.s.m.cmp(c, pred::OGT, n, near);
                near = self.s.m.select(c, more, n, near);
                let less = self.s.m.cmp(c, pred::OLT, x, far);
                far = self.s.m.select(c, less, x, far);
            }
            // A NaN extent bounds nothing.
            let less = self.s.m.cmp(c, pred::OLT, ray.extent, far);
            far = self.s.m.select(c, less, ray.extent, far);
            let within = self.s.m.cmp(c, pred::OLE, near, far);
            let t = self.s.m.bool(true);
            let not_nan = self.s.m.bin(c, Bin::Xor, nan, t);
            let hit = self.s.m.bin(c, Bin::And, within, not_nan);
            child[i] = self.s.m.select(c, hit, w[i], none);
            key[i] = near;
        }
        // GPURT's network: a valid child moves before a farther or invalid one.
        for (a, b) in [(0, 2), (1, 3), (0, 1), (2, 3), (1, 2)] {
            let valid_b = self.s.m.cmp(c, pred::NE, child[b], none);
            let closer = self.s.m.cmp(c, pred::OLT, key[b], key[a]);
            let move_b = self.s.m.bin(c, Bin::And, valid_b, closer);
            let invalid_a = self.s.m.cmp(c, pred::EQ, child[a], none);
            let swap = self.s.m.bin(c, Bin::Or, move_b, invalid_a);
            let (ca, cb) = (child[a], child[b]);
            child[a] = self.s.m.select(c, swap, cb, ca);
            child[b] = self.s.m.select(c, swap, ca, cb);
            let (ka, kb) = (key[a], key[b]);
            key[a] = self.s.m.select(c, swap, kb, ka);
            key[b] = self.s.m.select(c, swap, ka, kb);
        }
        child
    }

    /// The triangle result of a triangle node (`w`: its 16 dwords).
    fn bvh_triangle(&mut self, w: &[V], ty: V, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let zero = self.s.m.f32(0);
        // The vertices type 0, 1, 2 or 3 tests.
        let is = |l: &mut Self, t: u32| {
            let k = l.s.m.i32(t);
            l.s.m.cmp(c, pred::EQ, ty, k)
        };
        let (t1, t2, t3) = (is(self, 1), is(self, 2), is(self, 3));
        let vertex = |l: &mut Self, v: usize| -> [V; 3] {
            std::array::from_fn(|k| l.as_float(w[3 * v + k]))
        };
        let pick = |l: &mut Self, of: [usize; 4]| -> [V; 3] {
            let vs = of.map(|v| vertex(l, v));
            std::array::from_fn(|k| {
                let x = l.s.m.select(c, t1, vs[1][k], vs[0][k]);
                let x = l.s.m.select(c, t2, vs[2][k], x);
                l.s.m.select(c, t3, vs[3][k], x)
            })
        };
        let p = [
            pick(self, [0, 1, 2, 2]),
            pick(self, [1, 3, 3, 4]),
            pick(self, [2, 2, 4, 0]),
        ];
        // kz: the axis of the largest |direction| (ties to the lower axis),
        // kx and ky the next ones, swapped where the direction along kz is
        // negative (which keeps the winding).
        let abs = |l: &mut Self, x: V| {
            let i = l.as_int(x);
            let m = l.s.m.i32(0x7FFF_FFFF);
            let i = l.s.m.bin(c, Bin::And, i, m);
            l.as_float(i)
        };
        let ad = ray.dir.map(|d| abs(self, d));
        let x_ge_y = self.s.m.cmp(c, pred::OGE, ad[0], ad[1]);
        let x_ge_z = self.s.m.cmp(c, pred::OGE, ad[0], ad[2]);
        let y_ge_z = self.s.m.cmp(c, pred::OGE, ad[1], ad[2]);
        let z0 = self.s.m.bin(c, Bin::And, x_ge_y, x_ge_z);
        let t = self.s.m.bool(true);
        let y_gt_x = self.s.m.bin(c, Bin::Xor, x_ge_y, t);
        let z1 = self.s.m.bin(c, Bin::And, y_gt_x, y_ge_z);
        let by = |l: &mut Self, v: [V; 3], k: [usize; 3]| {
            let x = l.s.m.select(c, z1, v[k[1]], v[k[2]]);
            l.s.m.select(c, z0, v[k[0]], x)
        };
        let dz = by(self, ray.dir, [0, 1, 2]);
        let neg = self.s.m.cmp(c, pred::OLT, dz, zero);
        // (x, y, z) components in the sheared frame's axis order.
        let perm = |l: &mut Self, v: [V; 3]| -> [V; 3] {
            let x = by(l, v, [1, 2, 0]);
            let y = by(l, v, [2, 0, 1]);
            let z = by(l, v, [0, 1, 2]);
            [l.s.m.select(c, neg, y, x), l.s.m.select(c, neg, x, y), z]
        };
        let d = perm(self, ray.dir);
        let one = self.s.m.f32(1.0f32.to_bits());
        let sz = self.s.m.bin(c, Bin::SDiv, one, d[2]);
        let sx = self.s.m.bin(c, Bin::Mul, d[0], sz);
        let sy = self.s.m.bin(c, Bin::Mul, d[1], sz);
        let sheared = |l: &mut Self, v: [V; 3]| -> [V; 3] {
            let rel: [V; 3] = std::array::from_fn(|k| l.s.m.bin(c, Bin::Sub, v[k], ray.origin[k]));
            let r = perm(l, rel);
            let tx = l.s.m.bin(c, Bin::Mul, sx, r[2]);
            let ty = l.s.m.bin(c, Bin::Mul, sy, r[2]);
            [
                l.s.m.bin(c, Bin::Sub, r[0], tx),
                l.s.m.bin(c, Bin::Sub, r[1], ty),
                l.s.m.bin(c, Bin::Mul, sz, r[2]),
            ]
        };
        let [a, b, cc] = p.map(|v| sheared(self, v));
        let edge = |l: &mut Self, p: [V; 3], q: [V; 3]| {
            let m = l.s.m.bin(c, Bin::Mul, p[0], q[1]);
            let n = l.s.m.bin(c, Bin::Mul, p[1], q[0]);
            l.s.m.bin(c, Bin::Sub, m, n)
        };
        let u = edge(self, cc, b);
        let v = edge(self, a, cc);
        let ww = edge(self, b, a);
        let all = |l: &mut Self, p: u8| {
            let x = l.s.m.cmp(c, p, u, zero);
            let y = l.s.m.cmp(c, p, v, zero);
            let z = l.s.m.cmp(c, p, ww, zero);
            let xy = l.s.m.bin(c, Bin::And, x, y);
            l.s.m.bin(c, Bin::And, xy, z)
        };
        let (ge, le) = (all(self, pred::OGE), all(self, pred::OLE));
        let inside = self.s.m.bin(c, Bin::Or, ge, le);
        let vw = self.s.m.bin(c, Bin::Add, v, ww);
        let det = self.s.m.bin(c, Bin::Add, u, vw);
        let ua = self.s.m.bin(c, Bin::Mul, u, a[2]);
        let vb = self.s.m.bin(c, Bin::Mul, v, b[2]);
        let wc = self.s.m.bin(c, Bin::Mul, ww, cc[2]);
        let uv = self.s.m.bin(c, Bin::Add, ua, vb);
        let tnum = self.s.m.bin(c, Bin::Add, uv, wc);
        // t >= 0: the numerator has the denominator's sign (0 misses).
        let side = |l: &mut Self, p: u8, q: u8| {
            let x = l.s.m.cmp(c, p, det, zero);
            let y = l.s.m.cmp(c, q, tnum, zero);
            l.s.m.bin(c, Bin::And, x, y)
        };
        let (front, back) = (
            side(self, pred::OGT, pred::OGE),
            side(self, pred::OLT, pred::OLE),
        );
        let ahead = self.s.m.bin(c, Bin::Or, front, back);
        let hit = self.s.m.bin(c, Bin::And, inside, ahead);
        // Barycentrics as the triangle id's bits for this type pick them.
        let three = self.s.m.i32(3);
        let t3b = self.s.m.bin(c, Bin::And, ty, three);
        let sh = self.s.m.bin(c, Bin::Shl, t3b, three);
        let id = self.s.m.bin(c, Bin::LShr, w[15], sh);
        let bary = [u, v, ww].map(|x| self.as_int(x));
        let nil = self.s.m.i32(0);
        let pickb = |l: &mut Self, at: u32| {
            let k = l.s.m.i32(at);
            let s = l.s.m.bin(c, Bin::LShr, id, k);
            let s = l.s.m.bin(c, Bin::And, s, three);
            let mut x = nil;
            for (j, &bj) in bary.iter().enumerate() {
                let jk = l.s.m.i32(j as u32);
                let is = l.s.m.cmp(c, pred::EQ, s, jk);
                x = l.s.m.select(c, is, bj, x);
            }
            l.s.m.select(c, hit, x, nil)
        };
        let (bi, bj) = (pickb(self, 0), pickb(self, 2));
        let inf = self.s.m.i32(f32::INFINITY.to_bits());
        let onei = self.s.m.i32(1.0f32.to_bits());
        let tn = self.as_int(tnum);
        let dn = self.as_int(det);
        [
            self.s.m.select(c, hit, tn, inf),
            self.s.m.select(c, hit, dn, onei),
            bi,
            bj,
        ]
    }
}

/// `lo | hi << 32` as an `i64`.
fn wide64(l: &mut Lower<'_>, lo: V, hi: V) -> V {
    let c = l.cur;
    let i64t = l.s.m.int(64);
    let lo = l.s.m.cast(c, Cast::ZExt, lo, i64t);
    let hi = l.s.m.cast(c, Cast::ZExt, hi, i64t);
    let k32 = l.s.m.int_const(i64t, 32);
    let hi = l.s.m.bin(c, Bin::Shl, hi, k32);
    l.s.m.bin(c, Bin::Or, lo, hi)
}

/// `ok`, and each part of a ray (origin xyz, direction xyz) one the host
/// takes ([`Lower::ray_valid`]).
fn parts_valid(m: &mut Module, c: usize, strict: bool, mut ok: V, parts: &[V]) -> V {
    if strict {
        let (exponent, zero, int) = (m.i32(0x7F80_0000), m.i32(0), m.int(32));
        let mut direction = zero;
        for (k, &x) in parts.iter().enumerate() {
            let bits = m.cast(c, Cast::Bitcast, x, int);
            let e = m.bin(c, Bin::And, bits, exponent);
            let finite = m.cmp(c, pred::NE, e, exponent);
            ok = m.bin(c, Bin::And, ok, finite);
            if k >= 3 {
                direction = m.bin(c, Bin::Or, direction, e);
            }
        }
        let moves = m.cmp(c, pred::NE, direction, zero);
        return m.bin(c, Bin::And, ok, moves);
    }
    for &x in parts {
        let ordered = m.cmp(c, pred::ORD, x, x);
        ok = m.bin(c, Bin::And, ok, ordered);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::{Module, V, parts_valid, pred};

    const GOOD: [f32; 6] = [1.0, -2.0, 3.0, 0.0, 0.0, -1.0];

    /// The check of a ray whose parts are constants.
    fn check(strict: bool, ray: [f32; 6]) -> (Module, V) {
        let mut m = Module::default();
        let (c, ok) = (m.new_block(), m.bool(true));
        let parts = ray.map(|x| m.f32(x.to_bits()));
        let v = parts_valid(&mut m, c, strict, ok, &parts);
        (m, v)
    }

    #[test]
    fn a_strict_ray_is_finite_and_has_a_direction() {
        let traced = |ray| {
            let (m, v) = check(true, ray);
            m.constant_value(v)
        };
        assert_eq!(traced(GOOD), Some(1));
        assert_eq!(traced([0.0, 0.0, f32::MAX, f32::MIN_POSITIVE, 0.0, 0.0]), Some(1));
        for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            for k in 0..6 {
                let mut ray = GOOD;
                ray[k] = bad;
                assert_eq!(traced(ray), Some(0), "{bad} in part {k}");
            }
        }
        // The largest denormal counts as zero.
        for none in [0.0, -0.0, f32::from_bits(0x007F_FFFF)] {
            assert_eq!(traced([1.0, 2.0, 3.0, none, none, none]), Some(0), "direction {none:e}");
        }
    }

    /// Off, the parts are compared as floats; on, only their bits are read.
    #[test]
    fn only_the_strict_check_reads_the_exponent() {
        for strict in [false, true] {
            let (m, v) = check(strict, GOOD);
            let ordered = m.describe(v, 16).matches(&format!("Cmp{}(", pred::ORD)).count();
            assert_eq!((ordered, m.has_i32_const(0x7F80_0000)), if strict { (0, true) } else { (6, false) });
        }
    }
}
