//! [`NEED`](super::NEED): old values nothing reads, and conditions asked again.
//!
//! A console instruction writes a register only in the lanes that run it,
//! so the lowering keeps the old value in the others: a select between the
//! new and the old value, or a join behind the branch that skipped it. Most
//! of the time every later reader runs under the same lanes or fewer, and
//! nothing ever sees the old value: still it was computed, chosen, and kept
//! in a register from wherever that register was last written (often by code
//! that has nothing to do with this one).
//!
//! This pass goes through the module backwards and finds, for every value,
//! the conditions that hold wherever the value is read for good: read by an
//! effect, a branch, a read of memory or another lane, directly or through
//! arithmetic, joins and selects that choose it. Then
//!
//! - a select whose condition those conditions settle gives the operand it
//!   is known to choose,
//! - a join's value from a block whose way in those conditions rule out is
//!   left undefined, and a join left with one value is that value,
//! - a condition is made again ([`Logic`]) without the terms already known
//!   where it is read, and what several conditions share is made once, where
//!   the last of its terms is.
//!
//! Exact: no effect, no branch and no read of memory sees another value.
//! Not followed through: addresses, handles and divisors (a read is made,
//! and a division done, whether its result is needed or not: what they are
//! given must stay what it was), and operands of wave operations and
//! derivatives (another lane reads them, under conditions of its own).
//!
//! Why a condition may be compared at two places: a condition a value's
//! readers run under is a value computed on every way to them. Where it is
//! also an operand of the select itself, it was computed before the select
//! on every way there, and cannot be computed again between the select and
//! the reader without the select being run again too. Across a join only
//! conditions computed strictly above the join's block are kept, for the
//! same reason.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use super::super::{Bin, Const, Inst, Module, Op, Term, TypeDef, V, for_each_operand};
use super::logic::{FALSE, Lit, Logic, NO_BIT, Node, Place, TRUE};
use super::{Effect, Tree, opposite};

/// Rounds before the pass gives up (the sets only shrink; a few are enough
/// for every program seen).
const MAX_ROUNDS: usize = 64;

/// How far a condition is taken apart, and how many conditions one question
/// may look at.
const DEPTH: u32 = 8;
const FUEL: u32 = 600;

const NONE: usize = usize::MAX;

pub(super) type Needs = Vec<Option<Rc<[Lit]>>>;

pub(super) struct Need<'a> {
    pub m: &'a Module,
    /// Dominance by the tree's preorder and postorder numbers.
    pre: Vec<usize>,
    post: Vec<usize>,
    /// The block of each preorder number.
    blocks: Vec<usize>,
    /// The dominating block nearest to each (itself included) that learns
    /// something from its way in, and the one above it.
    source: Vec<usize>,
    above: Vec<usize>,
    /// What each block learns from its one way in.
    learned: Vec<Vec<Lit>>,
    /// The blocks that learn a condition.
    learned_in: HashMap<Lit, Vec<usize>>,
    /// The block each is dominated by, next to itself.
    pub parent: Vec<usize>,
    /// The block of each instruction.
    pub at: Vec<usize>,
    pub logic: Logic,
    /// [`Need::left`] where nothing more is known than the block does.
    left_in: HashMap<(Lit, usize), Lit>,
    fuel: Cell<u32>,
}

/// One change to the module.
enum Edit {
    /// The instruction is another value.
    Is(u32, V),
    /// The select's condition.
    Chooses(u32, Lit),
    /// The operand of this number, an i1.
    Reads(u32, usize, Lit),
    /// The join's value of this number: an i1, or (`None`) undefined.
    Joins(u32, usize, Option<Lit>),
    /// The block's branch condition.
    Goes(usize, Lit),
}

impl<'a> Need<'a> {
    pub(super) fn new(m: &'a Module, tree: &Tree) -> Self {
        let blocks = m.blocks.len();
        let (mut pre, mut post) = (vec![NONE; blocks], vec![0; blocks]);
        let mut parent = vec![NONE; blocks];
        let mut by_pre = Vec::new();
        let mut stack = vec![(0usize, false)];
        while let Some((b, done)) = stack.pop() {
            if done {
                post[b] = by_pre.len();
                continue;
            }
            pre[b] = by_pre.len();
            by_pre.push(b);
            stack.push((b, true));
            for &c in tree.children[b].iter().rev() {
                parent[c] = b;
                stack.push((c, false));
            }
        }
        let mut n = Need {
            m,
            pre,
            post,
            blocks: by_pre,
            source: vec![NONE; blocks],
            above: vec![NONE; blocks],
            learned: vec![Vec::new(); blocks],
            learned_in: HashMap::new(),
            parent,
            at: vec![NONE; m.insts.len()],
            logic: Logic::new(m.insts.len()),
            left_in: HashMap::new(),
            fuel: Cell::new(0),
        };
        let mut compares: HashMap<(u8, V, V), u32> = HashMap::new();
        for &b in &tree.order {
            let blk = &m.blocks[b];
            let place = |k: usize| (n.pre[b] as u32, k as u32);
            let all = blk.phis.iter().map(|&p| (p, 0));
            for (i, k) in all.chain(blk.body.iter().enumerate().map(|(k, &i)| (i, k + 1))) {
                n.at[i as usize] = b;
                if !m.is_bit(i) {
                    continue;
                }
                // The opposite of a comparison made on every way here.
                let mut twin = None;
                if let Op::Cmp(p, x, y) = m.insts[i as usize].op {
                    let above = |j: &u32| {
                        let d = n.at[*j as usize];
                        d == b || n.pre[d] <= n.pre[b] && n.post[b] <= n.post[d]
                    };
                    twin = compares.get(&(opposite(p), x, y)).copied().filter(above);
                    if !compares.get(&(p, x, y)).is_some_and(above) {
                        compares.insert((p, x, y), i);
                    }
                }
                if k == 0 {
                    n.logic.learn_join(i, place(0));
                } else {
                    n.logic.learn(m, i, place(k), twin);
                }
            }
        }
        for &b in &tree.order {
            let up = if b == 0 { NONE } else { n.source[n.parent[b]] };
            let learned = match tree.preds[b][..] {
                [p] if b != 0 => n.way(p, b),
                _ => Vec::new(),
            };
            if learned.is_empty() {
                n.source[b] = up;
                continue;
            }
            for &l in &learned {
                n.learned_in.entry(l).or_default().push(b);
            }
            n.learned[b] = learned;
            n.source[b] = b;
            n.above[b] = up;
        }
        n.left_in.clear();
        n
    }

    pub(super) fn dominates(&self, a: usize, b: usize) -> bool {
        self.pre[a] <= self.pre[b] && self.post[b] <= self.post[a]
    }

    /// Whether block `b` runs only where `l` holds.
    fn fact(&self, l: Lit, b: usize) -> bool {
        self.learned_in
            .get(&l)
            .is_some_and(|blocks| blocks.iter().any(|&d| self.dominates(d, b)))
    }

    /// What `l` is in block `b` where the conditions `extra` hold as well,
    /// if that settles it.
    pub(super) fn known(&self, l: Lit, b: usize, extra: &[Lit]) -> Option<bool> {
        self.fuel.set(FUEL);
        self.known_to(l, b, extra, DEPTH)
    }

    fn known_to(&self, l: Lit, b: usize, extra: &[Lit], depth: u32) -> Option<bool> {
        if l < 2 {
            return Some(l == TRUE);
        }
        for (l, holds) in [(l, true), (l ^ 1, false)] {
            if extra.contains(&l) || self.fact(l, b) {
                return Some(holds);
            }
        }
        let fuel = self.fuel.get();
        if depth == 0 || fuel == 0 {
            return None;
        }
        self.fuel.set(fuel - 1);
        let of = |l: Lit| self.known_to(l, b, extra, depth - 1);
        let known = match &self.logic.nodes[(l >> 1) as usize] {
            Node::All(terms) => {
                let mut all = Some(true);
                for &t in terms.iter() {
                    match of(t) {
                        Some(true) => {}
                        Some(false) => {
                            all = Some(false);
                            break;
                        }
                        None => all = None,
                    }
                }
                all
            }
            &Node::Choose(p, x, y) => match of(p) {
                Some(p) => of(if p { x } else { y }),
                None => of(x).filter(|&k| of(y) == Some(k)),
            },
            &Node::Differ(x, y) => match (of(x), of(y)) {
                (Some(x), Some(y)) => Some(x != y),
                _ => None,
            },
            _ => None,
        };
        known.map(|k| k == (l & 1 == 0))
    }

    /// `l` without what is known in block `b` where the conditions `extra`
    /// hold as well.
    pub(super) fn left(&mut self, l: Lit, b: usize, extra: &[Lit]) -> Lit {
        if l < 2 || l == NO_BIT {
            return l;
        }
        if extra.is_empty()
            && let Some(&l) = self.left_in.get(&(l, b))
        {
            return l;
        }
        self.fuel.set(FUEL);
        let left = self.left_to(l, b, extra, DEPTH);
        if extra.is_empty() {
            self.left_in.insert((l, b), left);
        }
        left
    }

    fn left_to(&mut self, l: Lit, b: usize, extra: &[Lit], depth: u32) -> Lit {
        if let Some(k) = self.known_to(l, b, extra, 1) {
            return if k { TRUE } else { FALSE };
        }
        if depth == 0 || self.fuel.get() == 0 {
            return l;
        }
        let sign = l & 1;
        match self.logic.nodes[(l >> 1) as usize].clone() {
            Node::All(terms) => {
                let mut left = Vec::with_capacity(terms.len());
                for &t in terms.iter() {
                    match self.left_to(t, b, extra, depth - 1) {
                        TRUE => {}
                        FALSE => return FALSE ^ sign,
                        t => left.push(t),
                    }
                }
                if left[..] == terms[..] {
                    return l;
                }
                self.logic.all(left) ^ sign
            }
            Node::Choose(p, x, y) => {
                let [p, x, y] = [p, x, y].map(|l| self.left_to(l, b, extra, depth - 1));
                self.logic.choose(p, x, y) ^ sign
            }
            Node::Differ(x, y) => {
                let [x, y] = [x, y].map(|l| self.left_to(l, b, extra, depth - 1));
                self.logic.differ(x, y) ^ sign
            }
            _ => l,
        }
    }

    /// What holds on the way from block `p` to block `b`, beyond what `p`
    /// knows.
    pub(super) fn way(&mut self, p: usize, b: usize) -> Vec<Lit> {
        let Some(Term::CondBr(c, t, f)) = self.m.blocks[p].term else {
            return Vec::new();
        };
        if t == f {
            return Vec::new();
        }
        let l = self.logic.lit(self.m, c) ^ u32::from(b != t);
        let left = self.left(l, p, &[]);
        if l < 2 || left < 2 {
            return Vec::new();
        }
        let mut out = self.logic.terms(l);
        out.extend(self.logic.terms(left));
        out.sort_unstable();
        out.dedup();
        out.retain(|&l| !self.fact(l, p));
        out
    }

    /// Notes that `v` is read in block `b` (or at its end) where also the
    /// conditions `extra` hold: what is kept is what every reader so far has
    /// in common, beyond what `v`'s own block knows. Returns whether that
    /// changed.
    fn read(&mut self, need: &mut Needs, v: V, b: usize, extra: &[Lit]) -> bool {
        let V::Inst(i) = v else { return false };
        let l = self.logic.of[i as usize];
        if l != NO_BIT {
            let l = self.left(l, b, extra);
            return self.read_bit(need, l, b, extra, DEPTH);
        }
        self.read_value(need, i as usize, b, extra)
    }

    /// [`Need::read`] of what the condition `l` is made of.
    fn read_bit(&self, need: &mut Needs, l: Lit, b: usize, extra: &[Lit], depth: u32) -> bool {
        let deeper = depth.saturating_sub(1);
        match &self.logic.nodes[(l >> 1) as usize] {
            Node::True => false,
            &Node::Of(i) => self.read_value(need, i as usize, b, extra),
            Node::All(terms) => {
                // In the order they are computed: where one does not hold, those after it do not matter.
                let mut terms = terms.to_vec();
                terms.sort_by_key(|&t| (self.logic.place(t), t));
                let (mut changed, mut inside) = (false, extra.to_vec());
                for t in terms {
                    changed |= self.read_bit(need, t, b, &inside, deeper);
                    if depth > 0 {
                        inside.extend(self.logic.terms(t));
                    }
                }
                changed
            }
            &Node::Choose(p, x, y) => {
                let mut changed = self.read_bit(need, p, b, extra, deeper);
                for (l, p) in [(x, p), (y, p ^ 1)] {
                    let mut inside = extra.to_vec();
                    if depth > 0 {
                        inside.extend(self.logic.terms(p));
                    }
                    changed |= self.read_bit(need, l, b, &inside, deeper);
                }
                changed
            }
            &Node::Differ(x, y) => {
                self.read_bit(need, x, b, extra, deeper) | self.read_bit(need, y, b, extra, deeper)
            }
        }
    }

    fn read_value(&self, need: &mut Needs, i: usize, b: usize, extra: &[Lit]) -> bool {
        let home = self.at[i];
        if home == NONE {
            return false;
        }
        match &need[i] {
            Some(old) if old.is_empty() => false,
            Some(old) => {
                let left: Vec<Lit> = old
                    .iter()
                    .copied()
                    .filter(|&l| self.known(l, b, extra) == Some(true))
                    .collect();
                if left.len() == old.len() {
                    return false;
                }
                need[i] = Some(left.into());
                true
            }
            None => {
                let mut all: Vec<Lit> = Vec::new();
                for &l in extra {
                    if !all.contains(&l) && !self.fact(l, home) {
                        all.push(l);
                    }
                }
                let mut d = self.source[b];
                while d != NONE && !self.dominates(d, home) {
                    for &l in &self.learned[d] {
                        if !all.contains(&l) && !self.fact(l, home) {
                            all.push(l);
                        }
                    }
                    d = self.above[d];
                }
                need[i] = Some(all.into());
                true
            }
        }
    }

    /// Whether the way from `p` to a join is ruled out where the join is
    /// needed (`need`, conditions settled above the join).
    pub(super) fn ruled_out(&self, need: &[Lit], p: usize, way: &[Lit]) -> bool {
        need.iter().any(|&l| self.known(l, p, way) == Some(false))
    }

    /// The conditions of `need` that a join in block `b` can hand on to the
    /// values it joins.
    pub(super) fn above_join(&self, need: &[Lit], b: usize) -> Vec<Lit> {
        need.iter()
            .copied()
            .filter(|&l| {
                let d = self.blocks[self.logic.place(l).0 as usize];
                d != b && self.dominates(d, b)
            })
            .collect()
    }

    /// Whether `i` is logic on conditions: read through its readers.
    fn is_logic(&self, i: u32) -> bool {
        self.m.is_bit(i)
            && matches!(
                self.m.insts[i as usize].op,
                Op::Bin(Bin::And | Bin::Or | Bin::Xor, ..) | Op::Select(..)
            )
    }

    /// The conditions the operands of `i` matter under where its result
    /// does under `mine`.
    fn inside(&self, i: u32, operand: usize, mine: &[Lit]) -> Vec<Lit> {
        let through = match &self.m.insts[i as usize].op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) => operand == 0 || !self.m.is_int(i),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                arithmetic(&self.m.funcs[*f as usize].name)
                    // Derivatives read the neighbours' values.
                    && !args.first().and_then(|&k| self.m.int_k(k)).is_none_or(|(_, k)| (83..=86).contains(&k))
            }
            _ => false,
        };
        if through { mine.to_vec() } else { Vec::new() }
    }

    /// Whether other lanes than the one that runs `i` count for its result: wave and quad operations, derivatives, and
    /// samples that take their level from them. A neighbour that never came to `i`'s block still gives the value its
    /// registers hold, and Apple's converter has counted lanes outside a branch in a ballot whose mask had become plain
    /// true. So what `i` reads is needed everywhere, as it is.
    fn crowd(&self, effects: &[Effect], i: u32) -> bool {
        let Op::Call(f, args) = &self.m.insts[i as usize].op else {
            return false;
        };
        let name = self.m.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or("");
        effects[*f as usize] == Effect::Lanes
            || ["sample.", "sampleBias.", "sampleCmp.", "sampleCmpBias.", "calculateLOD."].iter().any(|n| name.starts_with(n))
            || name.starts_with("unary.")
                && args.first().and_then(|&k| self.m.int_k(k)).is_none_or(|(_, k)| (83..=86).contains(&k))
    }

    /// Notes that `v` is read whatever holds, and so is what it is made of where that is logic on conditions.
    fn read_always(&self, need: &mut Needs, v: V) -> bool {
        let (mut changed, mut work, mut seen) = (false, vec![v], std::collections::HashSet::new());
        while let Some(v) = work.pop() {
            let V::Inst(i) = v else { continue };
            if !seen.insert(i) || self.at[i as usize] == NONE {
                continue;
            }
            if self.is_logic(i) {
                for_each_operand(&self.m.insts[i as usize].op, |v| work.push(v));
            }
            if need[i as usize].as_ref().is_none_or(|l| !l.is_empty()) {
                need[i as usize] = Some(Rc::from([]));
                changed = true;
            }
        }
        changed
    }

    /// Per instruction: the conditions that hold wherever its value is read
    /// for good, beyond those its block knows (`None`: it is not read).
    /// `None` when that does not settle.
    pub(super) fn needs(&mut self, effects: &[Effect], tree: &Tree) -> Option<Needs> {
        let m = self.m;
        let mut need: Needs = vec![None; m.insts.len()];
        for _ in 0..MAX_ROUNDS {
            let mut changed = false;
            for &b in tree.order.iter().rev() {
                if let Some(Term::CondBr(c, ..)) = m.blocks[b].term {
                    changed |= self.read(&mut need, c, b, &[]);
                }
                for &i in m.blocks[b].body.iter().rev() {
                    if self.is_logic(i) {
                        continue;
                    }
                    let mine: Rc<[Lit]> = match (&need[i as usize], m.has_effect(effects, i)) {
                        (_, true) => Rc::from([]),
                        (Some(l), false) => l.clone(),
                        (None, false) => continue,
                    };
                    if let Op::Select(c, x, y) = m.insts[i as usize].op {
                        let whole = self.logic.lit(m, c);
                        let c = self.left(whole, b, &mine);
                        if c < 2 {
                            changed |= self.read(&mut need, if c == TRUE { x } else { y }, b, &mine);
                            continue;
                        }
                        changed |= self.read_bit(&mut need, c, b, &mine, DEPTH);
                        for (v, turn) in [(x, 0), (y, 1)] {
                            let mut inside = mine.to_vec();
                            inside.extend(self.logic.terms(c ^ turn));
                            inside.extend(self.logic.terms(whole ^ turn));
                            changed |= self.read(&mut need, v, b, &inside);
                        }
                        continue;
                    }
                    let mut operands = Vec::new();
                    for_each_operand(&m.insts[i as usize].op, |v| operands.push(v));
                    if self.crowd(effects, i) {
                        for v in operands {
                            changed |= self.read_always(&mut need, v);
                        }
                        continue;
                    }
                    for (k, v) in operands.into_iter().enumerate() {
                        let inside = self.inside(i, k, &mine);
                        changed |= self.read(&mut need, v, b, &inside);
                    }
                }
                for &p in &m.blocks[b].phis {
                    let Some(mine) = need[p as usize].clone() else {
                        continue;
                    };
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        continue;
                    };
                    let mine = self.above_join(&mine, b);
                    for &(v, from) in incoming {
                        if self.pre[from] == NONE {
                            continue;
                        }
                        let mut way = self.way(from, b);
                        if self.ruled_out(&mine, from, &way) {
                            continue;
                        }
                        way.extend_from_slice(&mine);
                        changed |= self.read(&mut need, v, from, &way);
                    }
                }
            }
            if !changed {
                return Some(need);
            }
        }
        None
    }

    fn undefined(&self, v: V) -> bool {
        matches!(v, V::Const(k) if matches!(self.m.consts[k as usize].1, Const::Undef))
    }

    /// The changes the settled needs allow, and whether any of them is more
    /// than a condition made again.
    fn edits(&mut self, tree: &Tree, effects: &[Effect], need: &Needs) -> (Vec<Edit>, bool) {
        let m = self.m;
        let mut out = Vec::new();
        let mut more = false;
        for &b in &tree.order {
            for &p in &m.blocks[b].phis {
                let (Some(mine), Op::Phi(incoming)) = (&need[p as usize], &m.insts[p as usize].op)
                else {
                    continue;
                };
                let mine = self.above_join(mine, b);
                let (mut left, mut one): (Option<V>, bool) = (None, true);
                let mut edits = Vec::new();
                let mut without = false;
                for (k, &(v, from)) in incoming.iter().enumerate() {
                    if self.pre[from] == NONE {
                        continue;
                    }
                    let mut way = self.way(from, b);
                    if self.ruled_out(&mine, from, &way) {
                        if !self.undefined(v) {
                            edits.push(Edit::Joins(p, k, None));
                            without = true;
                        }
                        continue;
                    }
                    let bit = self.logic.lit(m, v);
                    if m.is_bit(p) && !self.undefined(v) {
                        way.extend_from_slice(&mine);
                        let bit = self.left(bit, from, &way);
                        edits.push(Edit::Joins(p, k, Some(bit)));
                        one = false;
                    }
                    if v == V::Inst(p) {
                        continue;
                    }
                    one &= left.is_none_or(|l| l == v);
                    left = Some(v);
                }
                more |= without;
                let everywhere = |v: V| match v {
                    V::Inst(i) => {
                        let d = self.at[i as usize];
                        d != NONE && d != b && self.dominates(d, b)
                    }
                    _ => true,
                };
                match left {
                    Some(v) if without && one && everywhere(v) => out.push(Edit::Is(p, v)),
                    _ => out.append(&mut edits),
                }
            }
            for &i in &m.blocks[b].body {
                if self.is_logic(i) {
                    continue;
                }
                let mine: Rc<[Lit]> = match (&need[i as usize], m.has_effect(effects, i)) {
                    (_, true) => Rc::from([]),
                    (Some(l), false) => l.clone(),
                    (None, false) => continue,
                };
                if let Op::Select(c, x, y) = m.insts[i as usize].op {
                    let c = self.logic.lit(m, c);
                    let c = self.left(c, b, &mine);
                    if c < 2 {
                        out.push(Edit::Is(i, if c == TRUE { x } else { y }));
                        more = true;
                    } else {
                        out.push(Edit::Chooses(i, c));
                    }
                    continue;
                }
                if self.crowd(effects, i) {
                    continue;
                }
                let mut bits = Vec::new();
                let mut k = 0;
                for_each_operand(&m.insts[i as usize].op, |v| {
                    if let V::Inst(j) = v
                        && self.logic.of[j as usize] != NO_BIT
                    {
                        bits.push((k, self.logic.of[j as usize]));
                    }
                    k += 1;
                });
                for (k, l) in bits {
                    let inside = self.inside(i, k, &mine);
                    let l = self.left(l, b, &inside);
                    out.push(Edit::Reads(i, k, l));
                }
            }
            if let Some(Term::CondBr(c, ..)) = m.blocks[b].term {
                let c = self.logic.lit(m, c);
                let c = self.left(c, b, &[]);
                out.push(Edit::Goes(b, c));
            }
        }
        (out, more)
    }
}

/// Whether the call `name` is arithmetic on its arguments: they matter only
/// where the result does.
pub(super) fn arithmetic(name: &str) -> bool {
    let name = name.strip_prefix("dx.op.").unwrap_or(name);
    let kind = name.split('.').next().unwrap_or(name);
    matches!(
        kind,
        "unary"
            | "binary"
            | "tertiary"
            | "unaryBits"
            | "dot2"
            | "dot3"
            | "dot4"
            | "isSpecialFloat"
            | "legacyF16ToF32"
            | "legacyF32ToF16"
    )
}

/// Makes the conditions of a [`Logic`] as instructions, each once and as
/// early as what it is made of.
struct Maker {
    logic: Logic,
    made: HashMap<Lit, V>,
    after: HashMap<Place, Vec<u32>>,
}

impl Maker {
    fn make(&mut self, m: &mut Module, l: Lit) -> V {
        if l < 2 {
            return m.bool(l == TRUE);
        }
        if let Some(&v) = self.made.get(&l) {
            return v;
        }
        let sign = l & 1;
        let op = match self.logic.nodes[(l >> 1) as usize].clone() {
            Node::Of(i) if sign == 0 => return V::Inst(i),
            Node::Of(i) => Op::Bin(Bin::Xor, V::Inst(i), m.bool(true)),
            Node::All(terms) => {
                if sign != 0
                    && (self.made.contains_key(&(l ^ 1)) || terms.iter().any(|t| t & 1 == 0))
                {
                    let v = self.make(m, l ^ 1);
                    Op::Bin(Bin::Xor, v, m.bool(true))
                } else {
                    // The terms known first come first: conditions asked in
                    // one region begin with the region's own.
                    let mut terms = terms.to_vec();
                    terms.sort_by_key(|&t| (self.logic.place(t), t));
                    let last = terms.pop().unwrap_or(TRUE);
                    let first = self.logic.all(terms);
                    let (a, b) = (self.make(m, first ^ sign), self.make(m, last ^ sign));
                    // Chosen, not `and` or `or`: where the first settles it, the last may be made of a value nothing
                    // needs (`Edit::Joins`), which fast maths may turn into poison, and only a select stops that.
                    let settled = m.bool(sign != 0);
                    if sign == 0 { Op::Select(a, b, settled) } else { Op::Select(a, settled, b) }
                }
            }
            Node::Choose(p, x, y) => Op::Select(
                self.make(m, p),
                self.make(m, x ^ sign),
                self.make(m, y ^ sign),
            ),
            Node::Differ(x, y) => Op::Bin(Bin::Xor, self.make(m, x), self.make(m, y ^ sign)),
            Node::True => return m.bool(sign == 0),
        };
        let ty = m.int(1);
        let i = m.insts.len() as u32;
        m.insts.push(Inst { ty, op });
        self.after.entry(self.logic.place(l)).or_default().push(i);
        self.made.insert(l, V::Inst(i));
        V::Inst(i)
    }
}

impl Module {
    fn is_bit(&self, i: u32) -> bool {
        self.int_bits(self.insts[i as usize].ty) == Some(1)
    }

    fn is_int(&self, i: u32) -> bool {
        matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Int(_))
    }

    /// Runs the pass once. Returns whether anything changed that can make
    /// more of the module unneeded.
    pub(super) fn drop_unneeded(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects = self.effects();
        let tree = self.dominator_tree();
        let (edits, more, logic, blocks) = {
            let mut n = Need::new(self, &tree);
            let Some(need) = n.needs(&effects, &tree) else {
                return false;
            };
            let (edits, more) = n.edits(&tree, &effects, &need);
            (edits, more, n.logic, n.blocks)
        };
        let mut maker = Maker {
            logic,
            made: HashMap::new(),
            after: HashMap::new(),
        };
        let mut repl: Vec<(u32, V)> = Vec::new();
        for e in edits {
            match e {
                Edit::Is(i, v) => repl.push((i, v)),
                Edit::Chooses(i, c) => {
                    let v = maker.make(self, c & !1);
                    if let Op::Select(c0, x, y) = &mut self.insts[i as usize].op {
                        *c0 = v;
                        if c & 1 != 0 {
                            std::mem::swap(x, y);
                        }
                    }
                }
                Edit::Reads(i, operand, l) => {
                    let new = maker.make(self, l);
                    let mut k = 0;
                    super::map_operands(&mut self.insts[i as usize].op, |v| {
                        k += 1;
                        if k == operand + 1 { new } else { v }
                    });
                }
                Edit::Joins(p, k, l) => {
                    let v = match l {
                        Some(l) => maker.make(self, l),
                        None => self.undef(self.insts[p as usize].ty),
                    };
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        incoming[k].0 = v;
                    }
                }
                Edit::Goes(b, l) => {
                    let v = maker.make(self, if l < 2 { l } else { l & !1 });
                    if let Some(Term::CondBr(_, t, f)) = self.blocks[b].term {
                        let (t, f) = if l >= 2 && l & 1 != 0 { (f, t) } else { (t, f) };
                        self.blocks[b].term = Some(Term::CondBr(v, t, f));
                    }
                }
            }
        }
        for (pre, &b) in blocks.iter().enumerate() {
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut body = maker.after.remove(&(pre as u32, 0)).unwrap_or_default();
            for (k, i) in old.into_iter().enumerate() {
                body.push(i);
                if let Some(new) = maker.after.remove(&(pre as u32, k as u32 + 1)) {
                    body.extend(new);
                }
            }
            self.blocks[b].body = body;
        }
        let mut by: Vec<Option<V>> = vec![None; self.insts.len()];
        for (i, v) in repl {
            by[i as usize] = Some(v);
        }
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| by[p as usize].is_none());
            blk.body.retain(|&p| by[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(super::resolve(&by, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                super::map_operands(&mut insts[i as usize].op, |v| super::resolve(&by, v));
            }
        }
        more
    }
}
