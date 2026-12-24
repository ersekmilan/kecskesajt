//! A program's walks of a ray-tracing structure as host ray queries
//! (`Options::ray_queries`; issue #241, phase 3): the translation itself
//! traces, with no replacement source and no table of programs.
//!
//! [`crate::ir::sites`] finds the walks and takes out each one it explains
//! in full, leaving one instruction that stands for a query
//! ([`crate::ir::sites::substitute`]). Here the program without those walks
//! is structured and tracked again and lowered with a [`Plan`]: which
//! instructions are queries and which host structure each traces
//! (`lower::bvh`), and which loads of a structure's root pointer are the
//! constant 1.
//!
//! The host binds the structure as it does for a replacement that declares
//! one (`winmac_gpu::shader_replace`, "Ray tracing"): root SRV
//! `t<SLOT_STRUCTURE + k> space1`, and a user-data dword of kind
//! [`USER_STRUCTURE`]` + k`, not read, that names the descriptor table and
//! the dword in it where the title's structure view stands.
//!
//! A program with a walk that is not taken is left as it is: half a
//! program's walks as queries would trace one structure two ways.

use std::cell::RefCell;
use std::rc::Rc;

use super::{EmitInput, HostShader, Options, emit_form, walk::Form};
use crate::ir::sites::{Query, fed, feed, sites, substitute};
use crate::native::HwStage;
use crate::{RootType, io, resource, structure};

/// The first root SRV of a host structure, `t248 space1`; at most
/// [`STRUCTURES`] of them.
pub const SLOT_STRUCTURE: u8 = 248;
pub const STRUCTURES: u8 = 4;
/// The user-data kind `USER_STRUCTURE + k` (`RootType::Other`): names the
/// structure view whose host top level is bound at
/// `t<SLOT_STRUCTURE + k>`. The number is the host's for a replacement's
/// declared view (`winmac_gpu::shader_replace::USER_RTAS`), so it binds a
/// translation's the same way.
pub const USER_STRUCTURE: u32 = 0x4c41_0105;

/// The root UAVs of a program that reads its hits' vertices
/// (`ir::sites::Field::TriangleVertex`), as the host binds them for a
/// replacement whose structure view is declared with `positions`
/// (`winmac_gpu::shader_replace`): `u<SLOT_INSTANCES + k> space1`, the
/// instance array of the top level at `t<SLOT_STRUCTURE + k>` (per instance
/// index, the pool offset of the copy of its bottom level's triangles, or
/// [`NO_COPY`]), and `u<SLOT_POOL> space1`, the pool of the copies.
pub const SLOT_INSTANCES: u8 = 248;
pub const SLOT_POOL: u8 = 254;
pub const NO_COPY: u32 = 0xffff_ffff;

/// Where the host ray-tracing structure a query traces is bound.
#[derive(Clone, Copy)]
pub(crate) enum Structure {
    /// Fixed slot in a descriptor table: bound at root SRV
    /// `t<SLOT_STRUCTURE + k> space1` with user-data `USER_STRUCTURE + k`.
    Table { k: u8, slot: u8, dword: u32 },
    /// View loaded from `RootType::ResourceHeap` at `(block, inst)`.
    Heap { load: resource::Site },
}

/// A query and the structure it traces.
pub(crate) struct Planned {
    pub query: Query,
    pub structure: Structure,
    /// The query's number, from 1: a node pointer the query leaves is
    /// `1 + 8 * id` ([`pointer`]), so code that two walks share (a lane
    /// that commits at one skips the other, and both go on to load the
    /// committed hit's fields) tells per lane whose hit it holds.
    pub id: u32,
}

/// The node pointer a query of number `id` leaves: a triangle's (kind 1),
/// not 0, with the query's number in the node's index. (The kind is what
/// places a hit's vertices in the node's slots: `lower::bvh`,
/// `Field::TriangleVertex`.)
pub(crate) fn pointer(id: u32) -> u32 {
    1 + 8 * id
}

pub(crate) struct Plan {
    pub queries: Vec<Planned>,
    /// Code offsets of the loads of a structure's root pointer.
    pub roots: Vec<usize>,
    /// For a load of a committed hit's field that more than one query
    /// names: the node pointer its address is made of, whose index is the
    /// number of the query the lane's hit is of.
    pub pointers: Vec<(usize, crate::ir::Value)>,
}

/// The node pointer the address of the load at code offset `at` is made
/// of: the one value shifted right by 3 (the node's index) on the way to
/// the address, back through the sums, shifts and joins. `None` where there
/// is not exactly one.
fn pointer_of(p: &crate::ir::Program, at: usize) -> Option<crate::ir::Value> {
    use crate::gfx10::{Fields, Operand};
    use crate::ir::{Reg, Value};
    use std::collections::{BTreeSet, HashMap};
    enum Made {
        Phi(usize, usize),
        Inst(usize, usize),
    }
    let mut made: HashMap<Value, Made> = HashMap::new();
    let mut load = None;
    for (b, block) in p.blocks.iter().enumerate() {
        for (k, phi) in block.phis.iter().enumerate() {
            made.insert(phi.value, Made::Phi(b, k));
        }
        for (i, inst) in block.insts.iter().enumerate() {
            for w in &inst.writes {
                made.insert(w.1, Made::Inst(b, i));
            }
            if inst.machine.offset == at && inst.name().starts_with("global_load_") {
                load = Some(inst);
            }
        }
    }
    let load = load?;
    let Fields::Flat { addr: Some(Operand::Vector { reg, .. }), .. } = &load.fields else { return None };
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut work = vec![load.read(Reg::V(*reg))?];
    while let Some(x) = work.pop() {
        if !seen.insert(x) || seen.len() > 4096 {
            continue;
        }
        match made.get(&x) {
            Some(&Made::Phi(b, k)) => work.extend(p.blocks[b].phis[k].args.iter().copied()),
            Some(&Made::Inst(b, i)) => {
                let inst = &p.blocks[b].insts[i];
                // What the register was before an instruction that writes it
                // only in its own lanes.
                let old = inst.writes.iter().find(|w| w.1 == x).and_then(|w| inst.read(w.0));
                // (A load's result is the bottom level's address: not on.)
                let Fields::Valu(valu) = &inst.fields else { continue };
                let operands = || {
                    valu.src.iter().filter_map(|o| match *o {
                        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
                        _ => None,
                    })
                };
                match inst.name() {
                    "v_lshrrev_b32" if valu.src.first() == Some(&Operand::Const(131)) => found.extend(operands()),
                    "v_mov_b32" | "v_or_b32" | "v_add_co_u32" | "v_add_nc_u32" | "v_lshlrev_b64" | "v_cndmask_b32"
                        if operands().next().is_some() =>
                    {
                        work.extend(operands())
                    }
                    // Float arithmetic, or a constant moved in, writes the
                    // register only in other lanes.
                    name if name.ends_with("_f32") || name.ends_with("_f16") => work.extend(old),
                    "v_mov_b32" if matches!(valu.src.first(), Some(Operand::Const(_) | Operand::Literal(_))) => work.extend(old),
                    _ => {}
                }
            }
            None => {}
        }
    }
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(v), None) => Some(v),
        _ => None,
    }
}


thread_local! {
    static PLAN: RefCell<Option<Rc<Plan>>> = const { RefCell::new(None) };
}

/// The plan of the form being lowered, if it has queries.
pub(crate) fn current() -> Option<Rc<Plan>> {
    PLAN.with(|p| p.borrow().clone())
}

/// `p` with every walk taken out ([`substitute`]) and the queries left in
/// their places; `None` (and why, [`last_why`]) where a walk is not one
/// `substitute` takes, or `p` has none.
///
/// The last walk in code order is taken first, then the sites are found
/// again. A walk leaves its scratch registers as they were at its end, and
/// the next walk's loop joins them at its head before it writes them: to
/// the reading of the first walk alone they are results something uses.
/// With the later walk gone, nothing does.
pub(crate) fn take_all(p: &crate::ir::Program) -> Option<(crate::ir::Program, Vec<Query>)> {
    let mut p = p.clone();
    let mut queries: Vec<Query> = Vec::new();
    // First the walks whose own code of a candidate stays (`feed`): each
    // numbers the program's values again, which a query taken whole names.
    loop {
        let all = sites(&p);
        let Some(site) = all.iter().rev().find(|site| fed(&p, site)) else { break };
        match feed(&p, site, &all) {
            Ok((next, query)) => {
                p = next;
                queries.push(query);
            }
            Err(e) => {
                note(format!("a walk at {:#x} is not taken (): {e}", p.blocks[site.entry].offset));
                return None;
            }
        }
    }
    loop {
        let all = sites(&p);
        if all.is_empty() {
            break;
        }
        let mut taken = None;
        let mut why = None;
        for site in all.iter().rev() {
            match substitute(&p, site) {
                Ok(t) => {
                    taken = Some(t);
                    break;
                }
                Err(e) => {
                    why.get_or_insert_with(|| {
                        let other: Vec<String> = site
                            .leaves
                            .iter()
                            .map(|(reg, from)| {
                                let from: Vec<String> = from.iter().map(|(at, role)| format!("{at:#x}{role:?}")).collect();
                                format!("{reg:?}<-[{}]", from.join(","))
                            })
                            .collect();
                        format!("a walk at {:#x} is not taken ({}): {e}", p.blocks[site.entry].offset, other.join(" "))
                    });
                }
            }
        }
        let Some((next, query)) = taken else {
            note(why.unwrap_or_default());
            return None;
        };
        p = next;
        // A query taken before this one (a later walk) may read this
        // walk's results.
        for earlier in &mut queries {
            earlier.renamed(&query);
        }
        queries.push(query);
    }
    (!queries.is_empty()).then_some((p, queries))
}

/// `input`'s program with its walks as host ray queries, if every walk is
/// one [`substitute`] takes and each traces a structure view of a table.
pub(super) fn form(input: &EmitInput<'_>, options: Options) -> Option<HostShader> {
    let native = input.native;
    if !options.ray_queries || native.stage != HwStage::Cs {
        return None;
    }
    WHY.with(|w| *w.borrow_mut() = None);
    LAST_TAKEN.with(|t| *t.borrow_mut() = false);
    let Some((p, queries)) = take_all(input.p) else {
        return None;
    };
    if queries.is_empty() {
        return None;
    }
    let st = structure::structure(&p).map_err(|e| note(format!("not structured: {e}"))).ok()?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).map_err(|e| note(format!("not tracked: {e}"))).ok()?;
    let io = io::raise(&p, native).map_err(|e| note(format!("io: {e}"))).ok()?;
    let site_at = |offset: usize| {
        p.blocks.iter().enumerate().find_map(|(b, block)| {
            block.insts.iter().position(|i| i.machine.offset == offset).map(|i| (b, i))
        })
    };
    let mut views: Vec<(u8, u32)> = Vec::new();
    let mut planned = Vec::new();
    let mut roots = Vec::new();
    for query in queries {
        let at_load = |offset: usize| site_at(offset).and_then(|site| res.scalar.iter().find(|(s, _)| *s == site)).map(|s| s.1);
        let Some(load_site) = query.view.and_then(site_at) else {
            note(format!("the query at {:#x} traces a view that is not read from a load", query.at));
            return None;
        };
        let Some(address) = res.scalar.iter().find(|(s, _)| *s == load_site).map(|s| s.1) else {
            note(format!("the query at {:#x} traces a view that is not read from a load", query.at));
            return None;
        };
        if let Some(other) = query.view_also.iter().find(|&&o| at_load(o) != Some(address)) {
            note(format!(
                "the query at {:#x} traces a view read from loads of more than one place ({:#x?} and {:#x}: {:?})",
                query.at,
                query.view,
                other,
                at_load(*other).map(|a| (a.param, a.offset))
            ));
            return None;
        }
        let Some(rp) = native.layout.get(address.param) else {
            note(format!("the query at {:#x} traces a view not in a root parameter ({})", query.at, address.param));
            return None;
        };
        let structure = match rp.root {
            RootType::Table if address.dynamic.is_none() && address.offset % 4 == 0 => {
                let view = (rp.slot, address.offset / 4);
                let k = match views.iter().position(|v| *v == view) {
                    Some(k) => k,
                    None => {
                        views.push(view);
                        views.len() - 1
                    }
                };
                if k >= usize::from(STRUCTURES) {
                    return None;
                }
                #[cfg(test)]
                if std::env::var("SITES_DEBUG").is_ok() {
                    eprintln!("planned: query at {:#x} traces view {k}: root parameter {} dword {}", query.at, view.0, view.1);
                }
                Structure::Table { k: k as u8, slot: view.0, dword: view.1 }
            }
            RootType::ResourceHeap => {
                if res.waterfall.loads.contains(&load_site) {
                    note(format!("the query at {:#x} traces a per-lane heap view", query.at));
                    return None;
                }
                let reads_vertices = query.fields.iter().any(|f| f.1 == crate::ir::sites::Field::TriangleVertex)
                    || query
                        .candidates
                        .as_ref()
                        .is_some_and(|c| c.fields.iter().any(|f| f.1 == crate::ir::sites::Field::TriangleVertex));
                if reads_vertices {
                    note(format!("the query at {:#x} reads triangle vertices from a heap structure", query.at));
                    return None;
                }
                #[cfg(test)]
                if std::env::var("SITES_DEBUG").is_ok() {
                    eprintln!("planned: query at {:#x} traces resource heap view loaded at {:?}", query.at, load_site);
                }
                Structure::Heap { load: load_site }
            }
            _ => {
                note(format!("the query at {:#x} traces a view that is not a table's", query.at));
                return None;
            }
        };
        roots.extend(query.root);
        let id = planned.len() as u32 + 1;
        planned.push(Planned { query, structure, id });
    }
    let form = Form { p, st, io, res };
    let input = EmitInput { c: input.c, native, p: &form.p, st: &form.st, io: &form.io, res: &form.res };
    // The loads of a committed hit's field that more than one query names.
    let mut pointers = Vec::new();
    let mut loads: Vec<usize> = planned.iter().flat_map(|q| q.query.fields.iter().map(|f| f.0)).collect();
    loads.sort_unstable();
    for pair in loads.windows(2) {
        if pair[0] == pair[1] && !pointers.iter().any(|x: &(usize, crate::ir::Value)| x.0 == pair[0]) {
            // (Where it is not read, the lowering refuses a field that
            // differs by query.)
            if let Some(pointer) = pointer_of(&form.p, pair[0]) {
                pointers.push((pair[0], pointer));
            }
        }
    }
    PLAN.with(|p| *p.borrow_mut() = Some(Rc::new(Plan { queries: planned, roots, pointers })));
    let made = emit_form(&input, options, None);
    PLAN.with(|p| *p.borrow_mut() = None);
    match made {
        Ok(shader) => {
            LAST_TAKEN.with(|t| *t.borrow_mut() = true);
            Some(shader)
        }
        Err(e) => {
            note(format!("not lowered: {e}"));
            None
        }
    }
}

thread_local! {
    static WHY: RefCell<Option<String>> = const { RefCell::new(None) };
    static LAST_TAKEN: RefCell<bool> = const { RefCell::new(false) };
}

fn note(why: String) {
    WHY.with(|w| *w.borrow_mut() = Some(why));
}

/// Why the last program on this thread was not translated with its walks
/// as queries (a diagnostic), taken.
pub fn last_why() -> Option<String> {
    WHY.with(|w| w.borrow_mut().take())
}

/// Whether the last program on this thread was translated with host ray
/// queries (including heap-indexed structures), taken.
pub fn last_taken() -> bool {
    LAST_TAKEN.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::super::shader::{NULL_STRUCTURE_VIEW, Shader, flags};

    #[test]
    fn heap_structure_handle_clamps_and_annotates_rtas_kind() {
        let mut s = Shader::new(false);
        let idx = s.m.i32(42);
        let _h = s.heap_structure_handle(s.entry, idx, false);
        assert_ne!(s.flags & flags::RAY_QUERIES, 0);
        assert_ne!(s.flags & flags::RESOURCE_HEAP, 0);
        s.m.terminate(s.entry, super::super::bitcode::Term::Ret);
        let dxil = s.finish();
        assert!(!dxil.is_empty());
        assert_eq!(NULL_STRUCTURE_VIEW, super::super::HEAP_VIEWS - 4);
    }

    #[test]
    fn uses_ray_queries_reads_sfi0_tier_1_1_bit_only() {
        let make_host = |dxil: Vec<u8>| super::super::HostShader {
            stage: super::HwStage::Cs,
            dxil,
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_srv_bytes: Vec::new(),
            memory: false,
            memory_writes: false,
            view_addresses: false,
            heap: true,
            heap_writes: false,
            view_marks: false,
            host_reads: std::sync::Arc::new(Vec::new()),
        };

        let mut rq = Shader::new(false);
        let idx = rq.m.i32(0);
        let _ = rq.heap_structure_handle(rq.entry, idx, false);
        rq.m.terminate(rq.entry, super::super::bitcode::Term::Ret);
        assert!(make_host(rq.finish()).uses_ray_queries());

        let mut plain = Shader::new(false);
        plain.flags |= flags::RESOURCE_HEAP;
        plain.m.terminate(plain.entry, super::super::bitcode::Term::Ret);
        assert!(!make_host(plain.finish()).uses_ray_queries());
    }
}
