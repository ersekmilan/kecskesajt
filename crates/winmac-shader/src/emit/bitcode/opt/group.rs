//! Mac, tests only: a whole thread group run by a small interpreter, for the
//! passes that change where a group waits ([`super::meet`]). [`super::check`]
//! runs one thread, to which a barrier is an effect like any other.
//!
//! The group's threads are the lanes of host waves of 32, flat thread ids in
//! order. A wave runs one block at a time, for its lanes that are furthest
//! behind (a loop before what follows it), as a GPU does whose lanes meet
//! again where their ways join. Wave operations see the lanes in the block.
//! A wave stops at a barrier; when each of them has, they all go on.
//! Group-shared memory is kept exactly, so a wave that did not wait reads
//! what is not there yet: the waves run in turn, first to last or
//! last to first ([`Group::run`]'s `back`), and the two orders show both.
//! What reads of the title's memory give depends on their operands alone.
//!
//! What a thread did is the list of its effects outside group-shared memory.
//! A barrier only some lanes of a wave reach, or one wave and not another,
//! is a fault: on the GPU it may never end.

use std::collections::HashMap;

use super::super::{Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::Effect;
use super::check::{Event, constant, fit, hash, name_word, pure, small};

/// Lanes of a host wave.
const WAVE: usize = 32;

/// Blocks a wave runs before the group is stopped.
const MAX_BLOCKS: u32 = 6000;

/// What a group did.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Did {
    /// The effects of each thread, in order.
    pub threads: Vec<Vec<Event>>,
    /// Why the group could not go on.
    pub fault: Option<String>,
    /// Stopped at [`MAX_BLOCKS`].
    pub cut: bool,
    /// Barriers the group met at.
    pub met: u32,
}

const NOWHERE: usize = usize::MAX;

struct Wave {
    /// The block each lane runs next, and the one it came from; [`NOWHERE`]
    /// for one that ended.
    at: Vec<usize>,
    from: Vec<usize>,
    /// The blocks a lane has run since the last that did more than branch on.
    path: Vec<Vec<usize>>,
    /// Where the wave waits: the block, the place after the barrier.
    waits: Option<(usize, usize)>,
    blocks: u32,
}

pub(super) struct Group<'a> {
    m: &'a Module,
    seed: u64,
    size: [u32; 3],
    effects: Vec<Effect>,
    /// What runs in each block.
    body: Vec<Vec<u32>>,
    live: Vec<bool>,
    order: Vec<usize>,
    /// Per thread: each instruction's value, and whether it has one.
    vals: Vec<Vec<Option<u64>>>,
    shared: HashMap<u64, u64>,
    did: Did,
}

impl<'a> Group<'a> {
    pub(super) fn run(m: &'a Module, seed: u64, size: [u32; 3], back: bool) -> Did {
        let threads = size.iter().product::<u32>() as usize;
        let live = m.live();
        let mut g = Group {
            m,
            seed,
            size,
            effects: m.effects(),
            body: (m.blocks.iter()).map(|b| b.body.iter().copied().filter(|i| live[*i as usize]).collect()).collect(),
            order: order(m),
            live,
            vals: vec![vec![None; m.insts.len()]; threads],
            shared: HashMap::new(),
            did: Did { threads: vec![Vec::new(); threads], ..Did::default() },
        };
        let mut waves: Vec<Wave> = (0..threads.div_ceil(WAVE))
            .map(|w| {
                let n = WAVE.min(threads - w * WAVE);
                Wave { at: vec![0; n], from: vec![NOWHERE; n], path: vec![Vec::new(); n], waits: None, blocks: 0 }
            })
            .collect();
        loop {
            for k in 0..waves.len() {
                let w = if back { waves.len() - 1 - k } else { k };
                if let Err(why) = g.wave(w, &mut waves[w]) {
                    g.did.fault = Some(why);
                    return g.did;
                }
                if g.did.cut {
                    return g.did;
                }
            }
            let Some(first) = waves.iter().find_map(|w| w.waits) else {
                return g.did;
            };
            if let Some(w) = waves.iter().position(|w| w.waits != Some(first)) {
                g.did.fault = Some(format!("wave {w} is at {:?}, another waits at {first:?}", waves[w].waits));
                return g.did;
            }
            g.did.met += 1;
        }
    }

    fn value(&self, t: usize, v: V) -> Result<u64, String> {
        match v {
            V::Inst(i) => self.vals[t][i as usize].ok_or_else(|| format!("%{i} read before it ran")),
            V::Const(c) => Ok(constant(self.m, c, self.seed)),
            V::Global(g) => Ok(hash(self.seed, &[1, u64::from(g)])),
            V::Func(f) => Ok(hash(self.seed, &[2, u64::from(f)])),
        }
    }

    /// Runs wave `w` until it waits or ends.
    fn wave(&mut self, w: usize, wave: &mut Wave) -> Result<(), String> {
        let m = self.m;
        let first = w * WAVE;
        loop {
            // Where to go on: after the barrier, or at the block furthest behind.
            let (b, start) = match wave.waits.take() {
                Some(at) => at,
                None => {
                    let Some(&b) = wave.at.iter().filter(|b| **b != NOWHERE).min_by_key(|b| self.order[**b]) else {
                        return Ok(());
                    };
                    wave.blocks += 1;
                    if wave.blocks > MAX_BLOCKS {
                        self.did.cut = true;
                        return Ok(());
                    }
                    let lanes: Vec<usize> = (0..wave.at.len()).filter(|l| wave.at[*l] == b).collect();
                    for l in lanes {
                        self.joins(first + l, b, wave.from[l], &wave.path[l])?;
                    }
                    (b, 0)
                }
            };
            let lanes: Vec<usize> = (0..wave.at.len()).filter(|l| wave.at[*l] == b).collect();
            for k in start..self.body[b].len() {
                let i = self.body[b][k];
                if self.barrier(i) {
                    if lanes.len() != wave.at.len() {
                        return Err(format!("{} of {} lanes at the barrier %{i} of block {b}", lanes.len(), wave.at.len()));
                    }
                    wave.waits = Some((b, k + 1));
                    return Ok(());
                }
                self.step(first, &lanes, i)?;
            }
            let blk = &m.blocks[b];
            let on = blk.phis.is_empty() && matches!(blk.term, Some(Term::Br(_)));
            for &l in &lanes {
                let to = match blk.term {
                    None => return Err(format!("block {b} has no terminator")),
                    Some(Term::Ret) => {
                        self.did.threads[first + l].push(("ret".into(), Vec::new()));
                        NOWHERE
                    }
                    Some(Term::Br(t)) => t,
                    Some(Term::CondBr(c, t, f)) => {
                        if self.value(first + l, c)? & 1 != 0 { t } else { f }
                    }
                };
                if !on {
                    wave.path[l].clear();
                }
                wave.path[l].push(b);
                wave.from[l] = b;
                wave.at[l] = to;
            }
        }
    }

    fn joins(&mut self, t: usize, b: usize, from: usize, path: &[usize]) -> Result<(), String> {
        let m = self.m;
        let mut joined = Vec::new();
        for &p in &m.blocks[b].phis {
            let Op::Phi(incoming) = &m.insts[p as usize].op else {
                return Err(format!("%{p} among the joins is no join"));
            };
            let live = self.live[p as usize];
            let found = path.iter().rev().find_map(|&q| incoming.iter().find(|x| x.1 == q));
            let x = match found {
                Some(&(v, _)) => self.value(t, v),
                None => Err(format!("join %{p} has no value from block {from}")),
            };
            match x {
                Ok(x) => joined.push((p, Some(x))),
                Err(_) if !live => joined.push((p, None)),
                Err(e) => return Err(e),
            }
        }
        for (p, x) in joined {
            self.vals[t][p as usize] = x;
        }
        Ok(())
    }

    /// Whether instruction `i` is a barrier the group's threads meet at.
    fn barrier(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.m.insts[i as usize].op else {
            return false;
        };
        self.m.funcs[*f as usize].name == "dx.op.barrier"
            && args.get(1).and_then(|&a| self.m.int_value(a)).is_some_and(|mode| mode & 1 != 0)
    }

    /// Runs instruction `i` in the lanes `lanes` of the wave of thread `first`.
    fn step(&mut self, first: usize, lanes: &[usize], i: u32) -> Result<(), String> {
        let m = self.m;
        let inst = &m.insts[i as usize];
        let mut ops: Vec<V> = Vec::new();
        for_each_operand(&inst.op, |v| ops.push(v));
        let mut args = vec![Vec::with_capacity(ops.len()); lanes.len()];
        for (a, &l) in args.iter_mut().zip(lanes) {
            for &v in &ops {
                a.push(self.value(first + l, v)?);
            }
        }
        let (seed, ty) = (self.seed, inst.ty);
        let fresh = |p: u64| hash(seed, &[7, p]);
        let mut out: Vec<u64> = Vec::with_capacity(lanes.len());
        match &inst.op {
            Op::Extract(V::Inst(j), n) if self.called(*j) == Some("dx.op.waveActiveBallot") => {
                out.extend(args.iter().map(|a| if *n == 0 { a[0] & 0xFFFF_FFFF } else { 0 }));
            }
            Op::Extract(..) => out.extend(args.iter().map(|a| fit(m, ty, small(seed, pure(m, seed, inst, a))))),
            Op::Bin(..) | Op::Cmp(..) | Op::Select(..) | Op::Cast(..) | Op::Gep(..) => {
                out.extend(args.iter().map(|a| pure(m, seed, inst, a)));
            }
            Op::Load(_) => {
                for a in &args {
                    let x = self.shared.get(&a[0]).copied().unwrap_or_else(|| fresh(a[0]));
                    out.push(fit(m, ty, x));
                }
            }
            Op::Store(..) => {
                for a in &args {
                    self.shared.insert(a[0], a[1]);
                    out.push(0);
                }
            }
            Op::AtomicRmw(op, ..) => {
                for a in &args {
                    let old = self.shared.get(&a[0]).copied().unwrap_or_else(|| fit(m, ty, fresh(a[0])));
                    self.shared.insert(a[0], fit(m, ty, hash(seed, &[8, *op as u64, old, a[1]])));
                    out.push(old);
                }
            }
            Op::CmpXchg(..) => {
                for a in &args {
                    let old = self.shared.get(&a[0]).copied().unwrap_or_else(|| fresh(a[0]) & 0xFFFF_FFFF);
                    if old == a[1] {
                        self.shared.insert(a[0], a[2]);
                    }
                    out.push(hash(seed, &[9, old, u64::from(old == a[1])]));
                }
            }
            Op::Phi(_) => return Err(format!("join %{i} in a block's body")),
            Op::Call(f, _) => {
                let name = &m.funcs[*f as usize].name;
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                match self.effects[*f as usize] {
                    Effect::Lanes => out = self.lanes(short, lanes, &args)?,
                    Effect::Writes => {
                        for (a, &l) in args.iter().zip(lanes) {
                            let did = &mut self.did.threads[first + l];
                            did.push((name.clone(), a.clone()));
                            let n = did.len() as u64;
                            let mut w = vec![11, name_word(name), n, (first + l) as u64];
                            w.extend(a);
                            out.push(fit(m, ty, small(seed, hash(seed, &w))));
                        }
                    }
                    e => {
                        for (a, &l) in args.iter().zip(lanes) {
                            let t = (first + l) as u32;
                            let [x, y, _] = self.size;
                            let id = |c: u64| match c {
                                0 => t % x,
                                1 => t / x % y,
                                _ => t / x / y,
                            };
                            let bits = a.get(1).copied().unwrap_or(0) as u32;
                            let r = match short {
                                "flattenedThreadIdInGroup.i32" => u64::from(t),
                                "threadIdInGroup.i32" => u64::from(id(a[1])),
                                "groupId.i32" => hash(seed, &[12, a[1]]) >> 58,
                                "threadId.i32" => {
                                    let n = u64::from(self.size[(a[1] as usize).min(2)]);
                                    (hash(seed, &[12, a[1]]) >> 58) * n + u64::from(id(a[1]))
                                }
                                "unaryBits.i32" if a[0] == 31 => u64::from(bits.count_ones()),
                                "unaryBits.i32" if a[0] == 32 => u64::from(if bits == 0 { u32::MAX } else { bits.trailing_zeros() }),
                                _ => {
                                    let mut w = vec![10, name_word(name)];
                                    w.extend(a);
                                    let x = hash(seed, &w);
                                    if e == Effect::Reads { small(seed, x) } else { x }
                                }
                            };
                            out.push(fit(m, ty, r));
                        }
                    }
                }
            }
        }
        for (x, &l) in out.into_iter().zip(lanes) {
            self.vals[first + l][i as usize] = Some(x);
        }
        Ok(())
    }

    fn called(&self, i: u32) -> Option<&str> {
        match &self.m.insts[i as usize].op {
            Op::Call(f, _) => Some(&self.m.funcs[*f as usize].name),
            _ => None,
        }
    }

    /// Wave operation `name` in `lanes` for the operands `args` of each.
    fn lanes(&self, name: &str, lanes: &[usize], args: &[Vec<u64>]) -> Result<Vec<u64>, String> {
        let float = name.ends_with(".f32");
        let join = |op: u64, signed: bool, x: u64, y: u64| -> u64 {
            let (a, b) = (x as u32, y as u32);
            u64::from(if float {
                let (a, b) = (f32::from_bits(a), f32::from_bits(b));
                match op {
                    0 => a + b,
                    1 => a * b,
                    2 => a.min(b),
                    _ => a.max(b),
                }
                .to_bits()
            } else {
                match (op, signed) {
                    (0, _) => a.wrapping_add(b),
                    (1, _) => a.wrapping_mul(b),
                    (2, true) => (a as i32).min(b as i32) as u32,
                    (2, false) => a.min(b),
                    (_, true) => (a as i32).max(b as i32) as u32,
                    (_, false) => a.max(b),
                }
            })
        };
        let all = |x: u64| vec![x; lanes.len()];
        let of = |l: u64| lanes.iter().position(|x| *x as u64 == l);
        Ok(match name.split('.').next().unwrap_or(name) {
            "waveGetLaneIndex" => lanes.iter().map(|l| *l as u64).collect(),
            "waveGetLaneCount" => all(WAVE as u64),
            "waveIsFirstLane" => (0..lanes.len()).map(|k| u64::from(k == 0)).collect(),
            "waveReadLaneFirst" => all(args[0][1]),
            "waveReadLaneAt" => {
                let read = |a: &Vec<u64>| of(a[2]).map_or_else(|| hash(self.seed, &[13, a[2]]) & 0xFFFF_FFFF, |k| args[k][1]);
                args.iter().map(read).collect()
            }
            "waveActiveBallot" => {
                all(lanes.iter().zip(args).filter(|(_, a)| a[1] & 1 != 0).fold(0, |w, (l, _)| w | 1 << l))
            }
            "waveAnyTrue" => all(u64::from(args.iter().any(|a| a[1] & 1 != 0))),
            "waveAllTrue" => all(u64::from(args.iter().all(|a| a[1] & 1 != 0))),
            "waveActiveAllEqual" => all(u64::from(args.iter().all(|a| a[1] == args[0][1]))),
            "waveActiveOp" => {
                let (op, signed) = (args[0][2], args[0][3] == 0);
                all(args[1..].iter().fold(args[0][1], |x, a| join(op, signed, x, a[1])))
            }
            "waveActiveBit" => {
                let op = args[0][2];
                all(args[1..].iter().fold(args[0][1], |x, a| match op {
                    0 => x & a[1],
                    1 => x | a[1],
                    _ => x ^ a[1],
                }))
            }
            "wavePrefixOp" => {
                let (op, signed) = (args[0][2], args[0][3] == 0);
                if op != 0 {
                    return Err(format!("{name} of operation {op}"));
                }
                let mut sum = 0;
                let mut out = Vec::new();
                for a in args {
                    out.push(sum);
                    sum = join(op, signed, sum, a[1]);
                }
                out
            }
            _ => return Err(format!("{name} is not known here")),
        })
    }
}

/// A place for each block such that every block of a loop comes before what
/// follows the loop, and else a block before those it leads to.
fn order(m: &Module) -> Vec<usize> {
    let n = m.blocks.len();
    let mut place = vec![NOWHERE; n];
    let mut next = 0;
    // Regions still to place, the last first: their blocks, and the block they are entered at.
    // (An edge from a block nothing reaches is no way into a loop.)
    let reached = m.reached();
    let mut work: Vec<(Vec<usize>, usize)> = vec![((0..n).filter(|b| reached[*b]).collect(), 0)];
    while let Some((blocks, entry)) = work.pop() {
        if blocks.len() == 1 {
            place[blocks[0]] = next;
            next += 1;
            continue;
        }
        let inside: std::collections::HashSet<usize> = blocks.iter().copied().collect();
        // Tarjan, without the edges back to the entry; components come out last first.
        let (mut num, mut low) = (HashMap::new(), HashMap::new());
        let (mut open, mut comps): (Vec<usize>, Vec<Vec<usize>>) = (Vec::new(), Vec::new());
        let mut done: std::collections::HashSet<usize> = Default::default();
        let mut calls: Vec<(usize, usize)> = vec![(entry, 0)];
        num.insert(entry, 0usize);
        low.insert(entry, 0usize);
        open.push(entry);
        while let Some(&(b, k)) = calls.last() {
            let to = successors(m.blocks[b].term);
            if let Some(&s) = to.get(k) {
                calls.last_mut().expect("the block").1 += 1;
                if s == entry || !inside.contains(&s) {
                    continue;
                }
                match num.get(&s) {
                    None => {
                        let c = num.len();
                        num.insert(s, c);
                        low.insert(s, c);
                        open.push(s);
                        calls.push((s, 0));
                    }
                    Some(&c) if !done.contains(&s) => {
                        let l = low[&b].min(c);
                        low.insert(b, l);
                    }
                    Some(_) => {}
                }
                continue;
            }
            calls.pop();
            if let Some(&(p, _)) = calls.last() {
                let l = low[&p].min(low[&b]);
                low.insert(p, l);
            }
            if low[&b] == num[&b] {
                let mut comp = Vec::new();
                while let Some(x) = open.pop() {
                    done.insert(x);
                    comp.push(x);
                    if x == b {
                        break;
                    }
                }
                comps.push(comp);
            }
        }
        // `comps` holds the last component first: pushed in that order, the first is placed first.
        for comp in comps {
            // Entered at the block an edge from outside leads to.
            let set: std::collections::HashSet<usize> = comp.iter().copied().collect();
            let into = |x: &usize| blocks.iter().any(|p| !set.contains(p) && successors(m.blocks[*p].term).contains(x));
            let head = comp.iter().copied().find(|x| *x == entry || into(x)).unwrap_or(comp[0]);
            work.push((comp, head));
        }
    }
    place
}

/// The two runs compared: `None` where each thread did the same.
pub(super) fn differs(want: &Did, got: &Did) -> Option<String> {
    if want.fault.is_some() {
        // A program that could not run before cannot be judged.
        return None;
    }
    if let Some(why) = &got.fault {
        return Some(format!("fault: {why}"));
    }
    let cut = want.cut || got.cut;
    for (t, (a, b)) in want.threads.iter().zip(&got.threads).enumerate() {
        let n = if cut { a.len().min(b.len()) } else { a.len().max(b.len()) };
        if let Some(k) = (0..n).find(|k| a.get(*k) != b.get(*k)) {
            return Some(format!("thread {t}, effect {k} of {}/{}: {:?} became {:?}", a.len(), b.len(), a.get(k), b.get(k)));
        }
    }
    None
}
