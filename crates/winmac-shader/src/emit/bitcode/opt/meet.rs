//! [`MEET`](super::MEET): meetings of a thread group nothing needs.
//!
//! A console wave of 64 lanes runs here as two host waves of 32, and what one needs of the other goes through slots in
//! group-shared memory: every thread stores, the group meets at a barrier, every thread loads (`lower::exchange`, noted
//! in [`Module::meetings`]). A meeting costs far more than the instructions beside it, and these are for nothing:
//!
//! - one whose loads nothing reads. Its stores and barriers have effects of their own, so [`DEAD`](super::DEAD) keeps them.
//! - a read of the first lane's value where every lane that reads it holds the same ([`super::same`]): each takes its own
//!   ([`Module::own_firsts`]).
//! - a branch the whole group takes together. The code behind it is code the group had to run together as long as
//!   something in it might ask for the other half's lanes. Where in the end nothing there does, each thread branches on
//!   its own condition ([`Module::drop_meetings`]).
//! - the second barrier of one, which keeps the next store to its slots behind its loads, where the group meets at
//!   another barrier before any such store ([`Module::meet_once`]).
//!
//! Exact:
//!
//! - the stores of a meeting go to slots only its own loads read before they are stored again, and its barriers fence
//!   nothing but group-shared memory: the title's own accesses to it that need a barrier have one made for them
//!   (`lower::barriers`, `lower::lds_order`, `lower::lds_rounds`), which is no part of a meeting and stays.
//! - a thread that goes another way by itself than the group would have sent it does nothing on either: no store, no
//!   atomic, and no change to a register or mask that is read for good behind them. For a skip that was checked before it
//!   was made (`walk::idle`); of any other branch it is shown here ([`Module::harmless`]).
//! - the other threads must not miss it there. Nothing in the code may meet at a barrier, look at other lanes or take
//!   a derivative. A first-lane read may: a program in halves has one only of what every lane holds alike.
//!
//! Tests run whole thread groups before and after ([`super::group`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::{First, Module, Op, Skip, Term, Ty, TypeDef, V, Votes, for_each_operand, successors};
use super::need::Need;
use super::same::Same;
use super::{Effect, Tree};

/// D3D12's limit on a compute shader's group-shared memory, in bytes.
const SHARED_BYTES: u32 = 32768;

/// What something with an effect, or a branch, needs.
struct Live<'a> {
    m: &'a Module,
    /// The meeting an instruction is part of.
    of: &'a HashMap<u32, usize>,
    live: Vec<bool>,
    /// The meetings something reads.
    needed: Vec<bool>,
    work: Vec<u32>,
}

impl Live<'_> {
    fn mark(&mut self, v: V) {
        if let V::Inst(i) = v
            && !std::mem::replace(&mut self.live[i as usize], true)
        {
            self.work.push(i);
        }
    }

    fn run(&mut self) {
        let m = self.m;
        while let Some(i) = self.work.pop() {
            for_each_operand(&m.insts[i as usize].op, |v| self.mark(v));
            if let Some(&k) = self.of.get(&i)
                && !std::mem::replace(&mut self.needed[k], true)
            {
                let met = &m.meetings[k];
                for &j in met.stores.iter().chain(&met.barriers) {
                    self.mark(V::Inst(j));
                }
            }
        }
    }
}

impl Module {
    /// Runs the parts of this pass in turn.
    pub(super) fn meet(&mut self) {
        self.own_firsts();
        // A branch a thread takes by itself says more of what runs behind it.
        for _ in 0..4 {
            if !self.drop_meetings() {
                break;
            }
        }
        self.meet_once();
    }

    /// Gives a lane its own value where it reads the first lane's of one that every lane which reads it holds alike
    /// ([`super::same`]). Returns whether there was one.
    ///
    /// The lanes with their EXEC bit set hold the same value; the others hold what the register had before. So two
    /// things are asked: that the lanes with the bit hold the same, and that no lane without it reads the result for
    /// good ([`Need::needs`], of the module with the hand-over gone). All that can be are taken first, then those put
    /// back whose result is read elsewhere, until none is: the more hand-overs there are, the more is read.
    fn own_firsts(&mut self) -> bool {
        let firsts: Vec<(usize, First)> =
            self.meetings.iter().enumerate().filter_map(|(k, met)| Some((k, met.first?))).collect();
        if firsts.is_empty() || self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let mut taken: Vec<(usize, u32, First, Op)> = Vec::new();
        {
            let by_address = self.stores_by_address(&effects);
            let mut n = Need::new(self, &tree);
            let slots = self.meetings.iter().flat_map(|met| met.loads.iter().copied()).collect();
            let mut same = Same { n: &mut n, tree: &tree, effects: &effects, slots, lanes: true, by_address };
            for (k, first) in firsts {
                let V::Inst(i) = first.value else { continue };
                let at = same.n.at[i as usize];
                let bit = same.n.logic.lit(self, first.bit);
                if at == usize::MAX || bit == super::logic::NO_BIT {
                    continue;
                }
                let mut given = same.n.logic.terms(bit);
                given.push(bit);
                if same.is(first.own, at, given) {
                    taken.push((k, i, first, self.insts[i as usize].op.clone()));
                }
            }
        }
        let yes = self.bool(true);
        for (_, i, first, _) in &taken {
            self.insts[*i as usize].op = Op::Select(yes, first.own, first.own);
        }
        let bodies: Vec<Vec<u32>> = self.blocks.iter().map(|b| b.body.clone()).collect();
        while !taken.is_empty() {
            let gone: HashSet<u32> = (taken.iter())
                .flat_map(|t| self.meetings[t.0].stores.iter().chain(&self.meetings[t.0].barriers).copied())
                .collect();
            for (blk, whole) in self.blocks.iter_mut().zip(&bodies) {
                blk.body = whole.iter().copied().filter(|i| !gone.contains(i)).collect();
            }
            let back: Vec<bool> = {
                let mut n = Need::new(self, &tree);
                let need = n.needs(&effects, &tree);
                taken
                    .iter()
                    .map(|(_, i, first, _)| match &need {
                        None => true,
                        Some(need) => need[*i as usize].as_ref().is_some_and(|l| {
                            let bit = n.logic.lit(self, first.bit);
                            n.known(bit, n.at[*i as usize], l) != Some(true)
                        }),
                    })
                    .collect()
            };
            if !back.contains(&true) {
                break;
            }
            let mut k = 0;
            let insts = &mut self.insts;
            taken.retain_mut(|t| {
                k += 1;
                if back[k - 1] {
                    insts[t.1 as usize].op = std::mem::replace(&mut t.3, Op::Phi(Vec::new()));
                }
                !back[k - 1]
            });
        }
        if taken.is_empty() {
            for (blk, whole) in self.blocks.iter_mut().zip(bodies) {
                blk.body = whole;
            }
        }
        let mut k = 0;
        self.meetings.retain(|_| {
            k += 1;
            !taken.iter().any(|t| t.0 == k - 1)
        });
        !taken.is_empty()
    }

    /// Whether an instruction with an effect writes title memory by address.
    fn stores_by_address(&self, effects: &[Effect]) -> bool {
        self.blocks.iter().flat_map(|b| &b.body).any(|&i| match &self.insts[i as usize].op {
            Op::Call(f, args) => effects[*f as usize] == Effect::Writes && args.len() > 1 && self.by_address(args[1]),
            _ => false,
        })
    }

    /// Leaves out the meetings nothing needs. Returns whether there were any.
    fn drop_meetings(&mut self) -> bool {
        if self.meetings.is_empty() || self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let reached = self.reached();
        let mut of = HashMap::new();
        for (k, met) in self.meetings.iter().enumerate() {
            for &i in met.stores.iter().chain(&met.barriers).chain(&met.loads) {
                of.insert(i, k);
            }
        }
        // The skips each thread may take by itself, as far as is known: by the block that branches, the thread's
        // condition, the group's and the blocks gone round.
        let mut alone: BTreeMap<usize, (V, V, Vec<usize>)> = self.harmless(&effects, &tree, &reached);
        for s in self.meetings.iter().filter_map(|met| met.skip) {
            if reached[s.block]
                && s.by == Votes::Idle
                && let Some(inside) = self.gone_round(&tree, s)
            {
                alone.insert(s.block, (s.own, s.group, inside));
            }
        }
        let mut live = Live {
            m: self,
            of: &of,
            live: vec![false; self.insts.len()],
            needed: vec![false; self.meetings.len()],
            work: Vec::new(),
        };
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in &blk.body {
                if self.has_effect(&effects, i) && !of.contains_key(&i) {
                    live.mark(V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                live.mark(alone.get(&b).map_or(c, |a| a.0));
            }
        }
        // One skip that stays the group's is a meeting in the code another goes round.
        loop {
            live.run();
            let stays = alone.iter().find(|(_, (_, _, inside))| {
                inside.iter().any(|&b| {
                    let body = &self.blocks[b].body;
                    body.iter().any(|&i| live.live[i as usize] && self.needs_all(&effects, i))
                })
            });
            let Some((&b, &(_, group, _))) = stays else { break };
            alone.remove(&b);
            live.mark(group);
        }
        let needed = live.needed;
        if alone.is_empty() && needed.iter().all(|n| *n) {
            return false;
        }
        for (b, (own, ..)) in alone {
            if let Some(Term::CondBr(c, ..)) = &mut self.blocks[b].term {
                *c = own;
            }
        }
        let loads: HashSet<u32> = self.meetings.iter().flat_map(|met| met.loads.iter().copied()).collect();
        for blk in &mut self.blocks {
            blk.body.retain(|i| loads.contains(i) || of.get(i).is_none_or(|&k| needed[k]));
        }
        let mut k = 0;
        self.meetings.retain(|_| {
            k += 1;
            needed[k - 1]
        });
        true
    }

    /// Leaves out the second barrier of a meeting, which keeps the next store to its slots behind its loads, where the
    /// group meets at another barrier on every way from those loads to such a store. The slots the group's decisions share
    /// are parted for that: no two meetings share any where one's loads and the other's stores have no barrier between
    /// them. Returns whether a barrier went.
    fn meet_once(&mut self) -> bool {
        if self.meetings.is_empty() || self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        // Where each instruction is.
        let mut at: HashMap<u32, (usize, usize)> = HashMap::new();
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for (k, &i) in blk.body.iter().enumerate() {
                at.insert(i, (b, k));
            }
        }
        // The meetings as they are written: the slots, the last load, a store, the barrier after the loads.
        struct Slots {
            array: V,
            load: (usize, usize),
            store: (usize, usize),
            second: Option<u32>,
        }
        let array = |i: u32| match &self.insts[i as usize].op {
            Op::Store(V::Inst(p), _) | Op::Load(V::Inst(p)) => match self.insts[*p as usize].op {
                Op::Gep(_, base @ V::Global(_), _) => Some((base, *p)),
                _ => None,
            },
            _ => None,
        };
        let mut met: Vec<Option<Slots>> = Vec::new();
        for x in &self.meetings {
            let places = |l: &[u32]| l.iter().filter_map(|i| at.get(i).copied()).collect::<Vec<_>>();
            let (stores, loads, barriers) = (places(&x.stores), places(&x.loads), places(&x.barriers));
            let one = stores.iter().chain(&loads).chain(&barriers).all(|p| Some(p.0) == stores.first().map(|s| s.0));
            let slots: HashSet<V> = x.stores.iter().chain(&x.loads).filter_map(|&i| array(i).map(|a| a.0)).collect();
            let whole = one && stores.len() == x.stores.len() && loads.len() == x.loads.len() && barriers.len() == x.barriers.len();
            met.push(match (slots.len(), stores.iter().min(), loads.iter().max(), &x.barriers[..]) {
                (1, Some(&store), Some(&load), [_] | [_, _]) if whole => Some(Slots {
                    array: *slots.iter().next().expect("one"),
                    load,
                    store,
                    second: x.barriers.get(1).copied(),
                }),
                _ => None,
            });
        }
        // The barriers that stay whatever happens here: all but the second ones.
        let seconds: HashSet<u32> = met.iter().flatten().filter_map(|s| s.second).collect();
        let fences: Vec<Vec<usize>> = (self.blocks.iter().enumerate())
            .map(|(b, blk)| {
                let fence = |i: &u32| !seconds.contains(i) && self.waits(*i);
                if reached[b] { (0..blk.body.len()).filter(|k| fence(&blk.body[*k])).collect() } else { Vec::new() }
            })
            .collect();
        // The blocks entered without a barrier since the loads of a meeting, and how far its own block is run.
        let after = |s: &Slots| -> (HashSet<usize>, bool) {
            let (b, k) = s.load;
            if fences[b].iter().any(|f| *f > k) {
                return (HashSet::new(), false);
            }
            let mut seen = HashSet::new();
            let mut work: Vec<usize> = successors(self.blocks[b].term).to_vec();
            while let Some(x) = work.pop() {
                if seen.insert(x) && fences[x].is_empty() {
                    work.extend_from_slice(&successors(self.blocks[x].term));
                }
            }
            (seen, true)
        };
        let reach: Vec<_> = met.iter().map(|s| s.as_ref().map(&after)).collect();
        // Whether a store of `y` may come after the loads of `x` with no barrier between.
        let exposed = |x: usize, y: usize| -> bool {
            let (Some(sx), Some(sy), Some((seen, out))) = (&met[x], &met[y], &reach[x]) else {
                return true;
            };
            let (b, k) = sy.store;
            let open = !fences[b].iter().any(|f| *f < k);
            let here = b == sx.load.0 && k > sx.load.1 && !fences[b].iter().any(|f| *f > sx.load.1 && *f < k);
            here || *out && open && seen.contains(&b)
        };
        // The meetings on each array of slots, and those that keep their second barrier: it stands between what they
        // loaded and whatever comes next.
        let n = met.len();
        let keeps: Vec<bool> = (0..n).map(|x| exposed(x, x)).collect();
        let mut sets: Vec<(V, Vec<usize>)> = Vec::new();
        let mut first: HashMap<V, usize> = HashMap::new();
        let mut moves: Vec<(usize, usize)> = Vec::new();
        for x in 0..n {
            let Some(s) = &met[x] else { continue };
            let same = |set: &(V, Vec<usize>), m: &Self| {
                set.0 == s.array || first.contains_key(&s.array) && m.type_of(set.0) == m.type_of(s.array)
            };
            let free = |set: &(V, Vec<usize>)| {
                set.1.iter().all(|&y| (keeps[x] || !exposed(x, y)) && (keeps[y] || !exposed(y, x)))
            };
            match sets.iter().position(|set| same(set, self) && free(set)) {
                Some(k) => sets[k].1.push(x),
                None => sets.push((s.array, vec![x])),
            }
            let k = sets.iter().position(|set| set.1.last() == Some(&x)).expect("just put there");
            if *first.entry(s.array).or_insert(k) != k {
                moves.push((x, k));
            }
        }
        let used: u32 = self.globals.iter().filter(|g| g.space == 3).map(|g| self.bytes(g.ty)).sum();
        let more: u32 = (sets.iter().enumerate())
            .filter(|(k, set)| first.get(&set.0) != Some(k))
            .map(|(_, set)| self.slot_bytes(set.0))
            .sum();
        if used + more > SHARED_BYTES || (0..n).all(|x| met[x].as_ref().is_none_or(|s| s.second.is_none() || keeps[x])) {
            return false;
        }
        let mut arrays: Vec<V> = Vec::new();
        for (k, set) in sets.iter().enumerate() {
            arrays.push(if first.get(&set.0) == Some(&k) { set.0 } else { self.like(set.0, k) });
        }
        for (x, k) in moves {
            let of: Vec<u32> = self.meetings[x].stores.iter().chain(&self.meetings[x].loads).copied().collect();
            for i in of {
                let (Op::Store(V::Inst(p), _) | Op::Load(V::Inst(p))) = self.insts[i as usize].op else {
                    unreachable!("a store to slots or a load from them")
                };
                if let Op::Gep(_, base, _) = &mut self.insts[p as usize].op {
                    *base = arrays[k];
                }
            }
        }
        let gone: HashSet<u32> = (0..n).filter(|x| !keeps[*x]).filter_map(|x| met[x].as_ref()?.second).collect();
        for blk in &mut self.blocks {
            blk.body.retain(|i| !gone.contains(i));
        }
        for met in &mut self.meetings {
            met.barriers.retain(|i| !gone.contains(i));
        }
        !gone.is_empty()
    }

    /// Whether the group meets at instruction `i`: a barrier that syncs its threads and fences group-shared memory.
    fn waits(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        self.funcs[*f as usize].name == "dx.op.barrier"
            && args.get(1).and_then(|&a| self.int_value(a)).is_some_and(|mode| mode & 9 == 9)
    }

    /// The bytes a value of type `ty` takes in group-shared memory.
    fn bytes(&self, ty: Ty) -> u32 {
        match &self.types[ty.0 as usize] {
            TypeDef::Array(n, of) => n * self.bytes(*of),
            TypeDef::Int(bits) => bits.div_ceil(32) * 4,
            _ => 4,
        }
    }

    fn slot_bytes(&self, array: V) -> u32 {
        match array {
            V::Global(g) => self.bytes(self.globals[g as usize].ty),
            _ => 0,
        }
    }

    /// Another array of slots like `array`.
    fn like(&mut self, array: V, k: usize) -> V {
        let V::Global(g) = array else {
            unreachable!("slots in group-shared memory")
        };
        let (name, ty, space) = {
            let g = &self.globals[g as usize];
            (format!("{}.{k}", g.name), g.ty, g.space)
        };
        self.global(&name, ty, space)
    }

    /// The branches of a group that each thread may as well take by itself, though the thread it was no skip for: by the
    /// block that branches, the thread's condition, the group's, and the blocks up to where the two ways join.
    ///
    /// The threads that would go another way than the group are those that vote against it: say the group goes one way
    /// if some thread has `a & b & u`, and `u` is the same in every thread that has `a & b` ([`Same`]). Then a thread
    /// without it, where some thread has it, is one without `a & b`. It goes the other way and not this one; that makes
    /// no difference where on both ways nothing with an effect is run by a thread without `a & b`, and what joins behind
    /// them is read for good only by threads with it ([`Need::needs`]).
    fn harmless(&self, effects: &[Effect], tree: &Tree, reached: &[bool]) -> BTreeMap<usize, (V, V, Vec<usize>)> {
        let mut out = BTreeMap::new();
        let skips: Vec<Skip> = (self.meetings.iter())
            .filter_map(|met| met.skip)
            .filter(|s| s.by != Votes::Idle && reached[s.block])
            .collect();
        if skips.is_empty() {
            return out;
        }
        let by_address = self.stores_by_address(effects);
        let mut n = Need::new(self, tree);
        let Some(need) = n.needs(effects, tree) else { return out };
        // What the whole group loads alike: its decisions, and what a wave hands over where there is but one.
        let slots = (self.meetings.iter())
            .filter(|met| self.one_wave || met.skip.is_some())
            .flat_map(|met| met.loads.iter().copied())
            .collect();
        let ours: HashSet<u32> =
            self.meetings.iter().flat_map(|met| met.stores.iter().chain(&met.barriers).copied()).collect();
        let mut same = Same { n: &mut n, tree, effects, slots, lanes: self.one_wave, by_address };
        for s in skips {
            let Some((sides, join)) = self.sides(tree, s) else {
                continue;
            };
            // What a thread votes: the group goes the way of the votes if there is one.
            let own = same.n.logic.lit(self, s.own);
            if own == super::logic::NO_BIT {
                continue;
            }
            let vote = own ^ u32::from(s.by == Votes::All);
            // Its terms without those the voters agree on.
            let mut left = same.n.logic.terms(vote);
            if s.by == Votes::First {
                if !same.is(s.own, s.block, Vec::new()) {
                    continue;
                }
                left.clear();
            }
            let mut k = 0;
            while k < left.len() {
                let mut others = left.clone();
                let t = others.remove(k);
                if same.bit_is(t, s.block, others) {
                    left.remove(k);
                } else {
                    k += 1;
                }
            }
            let [(_, one), (_, two)] = &sides;
            // The way without a vote must end by itself for threads that have not gone it before.
            let away = if s.by == Votes::All { one } else { two };
            let round = |b: usize| successors(self.blocks[b].term).iter().any(|x| same.n.dominates(*x, b));
            let holds = |l: &[super::logic::Lit], b: usize, given: &[super::logic::Lit]| {
                l.iter().all(|&t| same.n.known(t, b, given) == Some(true))
            };
            // (Another meeting there is looked at below: it goes, or this branch stays the group's.)
            let effect = |i: u32| self.has_effect(effects, i) && !ours.contains(&i);
            let still = |b: usize| self.blocks[b].body.iter().any(|&i| effect(i)) && !holds(&left, b, &[]);
            let read = |p: u32| {
                let Op::Phi(incoming) = &self.insts[p as usize].op else { return true };
                let one = incoming.iter().all(|x| x.0 == incoming[0].0);
                !one && need[p as usize].as_ref().is_some_and(|l| !holds(&left, join, l))
            };
            if left.is_empty()
                || !away.iter().any(|&b| round(b))
                    && !one.iter().chain(two).any(|&b| still(b))
                    && !self.blocks[join].phis.iter().any(|&p| read(p))
            {
                out.insert(s.block, (s.own, s.group, one.iter().chain(two).copied().collect()));
            }
        }
        out
    }

    /// The two ways of the branch of `s`, each the block it goes to and the blocks only it leads to, up to the one block
    /// both lead to, and that block.
    #[allow(clippy::type_complexity)]
    fn sides(&self, tree: &Tree, s: Skip) -> Option<([(usize, Vec<usize>); 2], usize)> {
        let Some(Term::CondBr(c, t, f)) = self.blocks[s.block].term else {
            return None;
        };
        if c != s.group || t == f {
            return None;
        }
        let mut join = None;
        let mut meet = |b: usize| *join.get_or_insert(b) == b;
        let mut sides = [(t, Vec::new()), (f, Vec::new())];
        for (to, inside) in &mut sides {
            if tree.preds[*to][..] != [s.block] {
                if !meet(*to) {
                    return None;
                }
                continue;
            }
            inside.push(*to);
            let mut k = 0;
            while k < inside.len() {
                inside.extend(&tree.children[inside[k]]);
                k += 1;
            }
            let set: HashSet<usize> = inside.iter().copied().collect();
            for &b in inside.iter() {
                let next = successors(self.blocks[b].term);
                if next.is_empty() || next.iter().any(|x| !set.contains(x) && !meet(*x)) {
                    return None;
                }
            }
        }
        Some((sides, join?))
    }

    /// The blocks skip `s` goes round: those only its first way leads to, where they lead nowhere but to where its other
    /// way goes (or end the thread).
    fn gone_round(&self, tree: &Tree, s: Skip) -> Option<Vec<usize>> {
        let Some(Term::CondBr(c, t, f)) = self.blocks[s.block].term else {
            return None;
        };
        if c != s.group || t == f || tree.preds[t][..] != [s.block] {
            return None;
        }
        // Past the block of an edge, which only branches on.
        let edge = &self.blocks[f];
        let join = match edge.term {
            Some(Term::Br(x)) if tree.preds[f][..] == [s.block] && edge.phis.is_empty() && edge.body.is_empty() => x,
            _ => f,
        };
        let mut inside = vec![t];
        let mut k = 0;
        while k < inside.len() {
            inside.extend(&tree.children[inside[k]]);
            k += 1;
        }
        let set: HashSet<usize> = inside.iter().copied().collect();
        let leaves = |b: usize| successors(self.blocks[b].term).iter().any(|x| *x != join && !set.contains(x));
        (!inside.iter().any(|&b| leaves(b))).then_some(inside)
    }

    /// Whether instruction `i` does something else, or gives something else, where threads of the group are missing that
    /// would do nothing in its block.
    fn needs_all(&self, effects: &[Effect], i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let name = &self.funcs[*f as usize].name;
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        match effects[*f as usize] {
            Effect::Lanes => !name.starts_with("waveReadLaneFirst"),
            _ => {
                // The four derivatives are unary operations 83 to 86.
                let derivative = name.starts_with("unary.")
                    && args.first().and_then(|&a| self.int_value(a)).is_some_and(|x| (83..=86).contains(&x));
                derivative
                    || ["barrier", "sample.", "sampleBias.", "sampleCmp.", "calculateLOD"].iter().any(|n| name.starts_with(n))
            }
        }
    }
}
