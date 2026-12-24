//! Mac: [`super::meet`] on small groups written as `lower::exchange` writes them, by name and at random; each is run
//! whole before and after ([`super::group`]).

use super::super::{Attr, Bin, First, Module, Skip, Term, V, Votes, pred};
use super::group::{Did, Group, differs};
use super::{ALL, DEAD, MEET};

/// A program under construction: the block being written, and what it calls.
struct Kit {
    m: Module,
    b: usize,
    size: [u32; 3],
    load: V,
    store: V,
    flat: V,
    slots: u32,
    decisions: Option<V>,
}

impl Kit {
    fn new(size: [u32; 3]) -> Self {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let two = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(two);
        let load = m.function("dx.op.cbufferLoadLegacy.i32", two, Some(Attr::ReadOnly), false);
        let store = m.function("dx.op.bufferStore.i32", two, Some(Attr::NoUnwind), false);
        let one = m.func_ty(i32t, vec![i32t]);
        m.ptr(one);
        let id = m.function("dx.op.flattenedThreadIdInGroup.i32", one, Some(Attr::ReadNone), false);
        let main = m.func_ty(void, vec![]);
        m.ptr(main);
        m.function("main", main, None, true);
        let b = m.new_block();
        let k96 = m.i32(96);
        let flat = m.call(b, id, vec![k96]);
        m.one_wave = size.iter().product::<u32>() <= 64;
        Kit { m, b, size, load, store, flat, slots: 0, decisions: None }
    }

    /// What every lane holds alike: field `n` of a constant buffer.
    fn field(&mut self, n: u32) -> V {
        let (k, n) = (self.m.i32(59), self.m.i32(n));
        self.m.call(self.b, self.load, vec![k, n])
    }

    fn write(&mut self, at: u32, x: V) {
        let at = self.m.i32(at);
        self.m.call(self.b, self.store, vec![at, x]);
    }

    /// A store by the lanes `own` holds in.
    fn write_if(&mut self, own: V, at: u32, x: V) {
        let (then, on) = (self.m.new_block(), self.m.new_block());
        self.m.terminate(self.b, Term::CondBr(own, then, on));
        self.b = then;
        self.write(at, x);
        self.m.terminate(then, Term::Br(on));
        self.b = on;
    }

    fn ballot(&mut self, bit: V) -> V {
        let (i32t, i1) = (self.m.int(32), self.m.int(1));
        let four = self.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let ty = self.m.func_ty(four, vec![i32t, i1]);
        self.m.ptr(ty);
        let f = self.m.function("dx.op.waveActiveBallot", ty, Some(Attr::NoUnwind), false);
        let k = self.m.i32(116);
        let r = self.m.call(self.b, f, vec![k, bit]);
        self.m.extract(self.b, r, 0)
    }

    fn barrier(&mut self) {
        let (i32t, void) = (self.m.int(32), self.m.void());
        let ty = self.m.func_ty(void, vec![i32t, i32t]);
        self.m.ptr(ty);
        let f = self.m.function("dx.op.barrier", ty, Some(Attr::NoDuplicate), false);
        let (k, mode) = (self.m.i32(80), self.m.i32(9));
        self.m.call(self.b, f, vec![k, mode]);
    }

    fn wave(&mut self) -> V {
        let five = self.m.i32(5);
        self.m.bin(self.b, Bin::LShr, self.flat, five)
    }

    /// `xs`, each the same in every lane of a host wave, as both halves of the reader's console wave hold them.
    fn halves(&mut self, xs: &[V], again: bool) -> Vec<(V, V)> {
        let waves = self.size.iter().product::<u32>().div_ceil(64) * 2;
        let (i32t, n) = (self.m.int(32), xs.len() as u32);
        let array = self.m.array(waves * n, i32t);
        let slots = self.m.global(&format!("exchange{}", self.slots), array, 3);
        self.slots += 1;
        let (wave, width) = (self.wave(), self.m.i32(n));
        let (even, one) = (self.m.i32(!1), self.m.i32(1));
        let at = |k: &mut Self, w: V, i: u32| {
            let (base, i) = (k.m.bin(k.b, Bin::Mul, w, width), k.m.i32(i));
            let index = k.m.bin(k.b, Bin::Add, base, i);
            k.m.element(k.b, slots, index)
        };
        let from = self.m.made();
        for (i, &x) in (0..).zip(xs) {
            let own = at(self, wave, i);
            self.m.store(self.b, own, x);
        }
        self.barrier();
        let (lower, upper) = (self.m.bin(self.b, Bin::And, wave, even), self.m.bin(self.b, Bin::Or, wave, one));
        let mut out = Vec::new();
        for i in 0..n {
            let (lo, hi) = (at(self, lower, i), at(self, upper, i));
            out.push((self.m.load(self.b, lo), self.m.load(self.b, hi)));
        }
        if again {
            self.barrier();
        }
        self.m.met(from, None);
        out
    }

    /// How many lanes of the console wave `bit` holds in... as its two ballots, one dword each.
    fn votes(&mut self, bit: V, again: bool) -> V {
        let own = self.ballot(bit);
        let (lo, hi) = self.halves(&[own], again)[0];
        let k = self.m.i32(0x9E37_79B9);
        let hi = self.m.bin(self.b, Bin::Mul, hi, k);
        self.m.bin(self.b, Bin::Xor, lo, hi)
    }

    /// The first lane's `x` of the lanes `bit` holds in.
    fn first(&mut self, x: V, bit: V, again: bool) -> V {
        let own = self.ballot(bit);
        let i32t = self.m.int(32);
        let zero = self.m.i32(0);
        let ty = self.m.func_ty(i32t, vec![i32t, i32t]);
        let bits = self.m.function("dx.op.unaryBits.i32", ty, Some(Attr::ReadNone), false);
        let k32 = self.m.i32(32);
        let lowest = self.m.call(self.b, bits, vec![k32, own]);
        let none = self.m.cmp(self.b, pred::EQ, own, zero);
        let lane = self.m.select(self.b, none, zero, lowest);
        let ty = self.m.func_ty(i32t, vec![i32t, i32t, i32t]);
        self.m.ptr(ty);
        let read = self.m.function("dx.op.waveReadLaneAt.i32", ty, Some(Attr::NoUnwind), false);
        let k = self.m.i32(117);
        let theirs = self.m.call(self.b, read, vec![k, x, lane]);
        let got = self.halves(&[own, theirs], again);
        let ((lo_bits, hi_bits), (lo, hi)) = (got[0], got[1]);
        let lower = self.m.cmp(self.b, pred::NE, lo_bits, zero);
        let upper = self.m.cmp(self.b, pred::EQ, hi_bits, zero);
        let lower = self.m.bin(self.b, Bin::Or, lower, upper);
        let value = self.m.select(self.b, lower, lo, hi);
        self.m.met_for_first(First { value, own: x, bit });
        value
    }

    /// What the group decides from `own` by `by`, for the branch of the block being written.
    fn decide(&mut self, own: V, by: Votes) -> V {
        let waves = self.size.iter().product::<u32>().div_ceil(32);
        let i32t = self.m.int(32);
        let array = self.m.array(waves, i32t);
        let slots = *self.decisions.get_or_insert_with(|| self.m.global("lockstep", array, 3));
        let t = self.m.bool(true);
        let vote = if by == Votes::All { self.m.bin(self.b, Bin::Xor, own, t) } else { own };
        let bits = self.ballot(vote);
        let wave = self.wave();
        let at = self.m.element(self.b, slots, wave);
        let from = self.m.made();
        self.m.store(self.b, at, bits);
        self.barrier();
        let (zero, one) = (self.m.i32(0), self.m.i32(1));
        let at = self.m.element(self.b, slots, zero);
        let mut all = self.m.load(self.b, at);
        if by == Votes::First {
            all = self.m.bin(self.b, Bin::And, all, one);
        } else {
            for w in 1..waves {
                let w = self.m.i32(w);
                let at = self.m.element(self.b, slots, w);
                let x = self.m.load(self.b, at);
                all = self.m.bin(self.b, Bin::Or, all, x);
            }
        }
        self.barrier();
        let p = if by == Votes::All { pred::EQ } else { pred::NE };
        let group = self.m.cmp(self.b, p, all, zero);
        self.m.met(from, Some(Skip { block: self.b, group, own, by }));
        group
    }

    fn barriers(&self) -> usize {
        self.m.written_calls("dx.op.barrier")
    }

    fn runs(&self) -> Vec<Did> {
        (0..12).map(|n| Group::run(&self.m, INPUTS[n / 2], self.size, n % 2 != 0)).collect()
    }

    /// Ends the program, runs `passes` over it and checks that every thread does what it did. Returns the barriers
    /// written without and with them, and the group's meetings in both.
    fn clean(self, passes: u32) -> ([usize; 2], [u32; 2], Module) {
        self.clean_named(passes, "")
    }

    fn clean_named(mut self, passes: u32, name: &str) -> ([usize; 2], [u32; 2], Module) {
        self.m.terminate(self.b, Term::Ret);
        let (plain, want) = (self.barriers(), self.runs());
        assert_eq!(want.iter().find_map(|d| d.fault.clone()), None, "the program as made {name}");
        self.m.optimise(passes);
        let got = self.runs();
        for (n, (a, b)) in want.iter().zip(&got).enumerate() {
            assert_eq!(differs(a, b), None, "input {n} {name}");
        }
        self.m.write();
        let met = |d: &[Did]| d.iter().map(|d| d.met).sum();
        ([plain, self.barriers()], [met(&want), met(&got)], self.m)
    }
}

/// Small values mostly, and not: a branch then goes either way.
const INPUTS: [u64; 6] = [3, 5 | 1 << 63, 7 | 1 << 63, 11 | 1 << 63, 13, 17 | 1 << 63];

const SIZES: [[u32; 3]; 3] = [[8, 8, 1], [8, 5, 1], [8, 8, 2]];

#[test]
fn a_hand_over_nothing_reads_goes() {
    for size in SIZES {
        let mut k = Kit::new(size);
        let bit = k.field(0);
        let bit = k.m.cmp(k.b, pred::IULT, k.flat, bit);
        k.votes(bit, false);
        let read = k.votes(bit, true);
        k.write(0, read);
        let (barriers, ..) = k.clean(DEAD | MEET);
        // The other's second barrier kept a next store to its slots away: there is none.
        assert_eq!(barriers, [3, 1]);
    }
}

/// A skip round code in which some lanes store: each lane goes round it by itself, unless the group meets there.
#[test]
fn a_lane_goes_round_code_by_itself_where_nothing_in_it_meets() {
    for (inside, want) in [(false, [2, 0]), (true, [3, 2])] {
        let mut k = Kit::new([8, 8, 1]);
        let limit = k.field(1);
        let own = k.m.cmp(k.b, pred::IULT, k.flat, limit);
        let group = k.decide(own, Votes::Idle);
        let (then, join) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(group, then, join));
        k.b = then;
        let x = if inside { k.votes(own, false) } else { k.flat };
        k.write_if(own, 0, x);
        k.m.terminate(k.b, Term::Br(join));
        k.b = join;
        k.write(1, limit);
        let (barriers, ..) = k.clean(DEAD | MEET);
        assert_eq!(barriers, want);
    }
}

/// The first lane's value is the lane's own where all that read it hold it alike.
#[test]
fn a_first_lane_read_of_what_all_hold_is_none() {
    // What is read, whether lanes outside the bit store it too, and what is left.
    for (alike, outside, left) in [(true, false, 0), (true, true, 1), (false, false, 1)] {
        let mut k = Kit::new([8, 8, 1]);
        let limit = k.field(2);
        let bit = k.m.cmp(k.b, pred::IULT, k.flat, limit);
        // The register's old value where the bit is not set.
        let field = k.field(3);
        let new = if alike { field } else { k.m.bin(k.b, Bin::Add, field, k.flat) };
        let x = k.m.select(k.b, bit, new, k.flat);
        let first = k.first(x, bit, false);
        k.write_if(bit, 0, first);
        if outside {
            k.write(1, first);
        }
        let (barriers, ..) = k.clean(DEAD | MEET);
        assert_eq!(barriers, [1, left], "alike {alike}, read outside {outside}");
    }
}

/// Two decisions in a row meet twice, not four times; one that comes round again keeps its second barrier.
#[test]
fn a_decision_needs_one_barrier_where_another_follows() {
    for round in [false, true] {
        let mut k = Kit::new([8, 8, 1]);
        let i32t = k.m.int(32);
        let (head, out) = (k.m.new_block(), k.m.new_block());
        let entry = k.b;
        k.m.terminate(entry, Term::Br(head));
        let count = k.m.phi(head, i32t);
        k.b = head;
        let one = k.m.i32(1);
        let next = k.m.bin(head, Bin::Add, count, one);
        for n in 0..2 {
            // What the lanes differ in, so that the group has to decide.
            let limit = k.field(4 + n);
            let limit = k.m.bin(k.b, Bin::And, limit, next);
            let own = k.m.cmp(k.b, pred::IULT, k.flat, limit);
            let group = k.decide(own, Votes::Any);
            let (then, join) = (k.m.new_block(), k.m.new_block());
            k.m.terminate(k.b, Term::CondBr(group, then, join));
            k.b = then;
            k.write(n, next);
            k.m.terminate(then, Term::Br(join));
            k.b = join;
        }
        let latch = k.b;
        let rounds = k.m.i32(if round { 3 } else { 1 });
        let more = k.m.cmp(latch, pred::IULT, next, rounds);
        if round {
            k.m.terminate(latch, Term::CondBr(more, head, out));
        } else {
            k.m.terminate(latch, Term::Br(out));
        }
        let zero = k.m.i32(0);
        k.m.set_phi(count, if round { vec![(zero, entry), (next, latch)] } else { vec![(zero, entry)] });
        k.b = out;
        let (barriers, met, _) = k.clean(DEAD | MEET);
        assert_eq!(barriers, [4, 2]);
        assert_eq!(met[1] * 2, met[0]);
    }
}

/// A decision on a condition of the lanes and one they all hold alike: a lane that does not vote does nothing either way.
#[test]
fn a_lane_decides_by_itself_where_the_others_do_nothing() {
    // Whether what the lanes with the bit differ in decides too, or a lane without it stores.
    for (differ, outside, left) in [(false, false, 0), (true, false, 1), (false, true, 1)] {
        let mut k = Kit::new([8, 8, 1]);
        let limit = k.field(5);
        let bit = k.m.cmp(k.b, pred::IULT, k.flat, limit);
        let (field, two) = (k.field(6), k.m.i32(2));
        let u = if differ { k.m.bin(k.b, Bin::Add, field, k.flat) } else { field };
        let u = k.m.bin(k.b, Bin::And, u, two);
        let u = k.m.cmp(k.b, pred::NE, u, two);
        let own = k.m.bin(k.b, Bin::And, bit, u);
        let group = k.decide(own, Votes::Any);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(group, then, other));
        for (n, b) in [(0, then), (1, other)] {
            k.b = b;
            if outside {
                k.write(n, field);
            } else {
                k.write_if(bit, n, field);
            }
            k.m.terminate(k.b, Term::Br(join));
        }
        k.b = join;
        let (barriers, ..) = k.clean(DEAD | MEET);
        assert_eq!(barriers, [2, left], "differ {differ}, stored outside {outside}");
    }
}

// ---- on random programs ----

/// A random group's program: registers and conditions as the lowering keeps them (joined at every join, a write under a
/// guard keeping the old value), code all lanes run together with hand-overs and decisions in it, and lanes' own ifs.
struct Gen {
    k: Kit,
    rng: u64,
    regs: Vec<V>,
    conds: Vec<V>,
    writes: u32,
}

impl Gen {
    fn next(&mut self, n: u64) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) % n
    }

    fn reg(&mut self) -> V {
        let n = self.next(self.regs.len() as u64) as usize;
        self.regs[n]
    }

    fn cond(&mut self) -> V {
        let known = self.conds.len() as u64;
        let one = |g: &mut Self| {
            let n = g.next(known) as usize;
            g.conds[n]
        };
        let b = self.k.b;
        let made = match self.next(7) {
            0 | 1 if known > 0 => return one(self),
            2 | 3 if known > 1 => {
                let (x, y) = (one(self), one(self));
                self.k.m.bin(b, Bin::And, x, y)
            }
            4 if known > 0 => {
                let (x, t) = (one(self), self.k.m.bool(true));
                self.k.m.bin(b, Bin::Xor, x, t)
            }
            5 => {
                // One every lane holds alike.
                let (n, two) = (self.next(4) as u32, self.k.m.i32(2));
                let x = self.k.field(n);
                self.k.m.cmp(b, pred::IULT, x, two)
            }
            _ => {
                let p = [pred::IULT, pred::NE, pred::EQ, pred::SGT][self.next(4) as usize];
                let (x, y) = (self.reg(), self.next(40) as u32);
                let y = self.k.m.i32(y);
                self.k.m.cmp(b, p, x, y)
            }
        };
        self.conds.push(made);
        made
    }

    /// A register gets `x`, in the lanes of the guard if there is one.
    fn set(&mut self, x: V, guard: Option<V>) {
        let n = self.next(self.regs.len() as u64) as usize;
        self.regs[n] = match guard {
            Some(g) => self.k.m.select(self.k.b, g, x, self.regs[n]),
            None => x,
        };
    }

    fn statement(&mut self, guard: Option<V>) {
        let b = self.k.b;
        let x = match self.next(6) {
            0 | 1 => {
                let op = [Bin::Add, Bin::Xor, Bin::And, Bin::Mul][self.next(4) as usize];
                let (x, y) = (self.reg(), self.reg());
                self.k.m.bin(b, op, x, y)
            }
            2 => {
                let n = self.next(5) as u32;
                self.k.field(n)
            }
            3 => {
                let c = self.cond();
                let (x, y) = (self.reg(), self.reg());
                self.k.m.select(self.k.b, c, x, y)
            }
            _ => {
                let x = self.reg();
                self.writes += 1;
                match guard {
                    Some(g) => self.k.write_if(g, self.writes, x),
                    None => self.k.write(self.writes, x),
                }
                return;
            }
        };
        self.set(x, guard);
    }

    /// Code every lane of the group runs (`all`) or some do.
    fn code(&mut self, depth: u32, all: bool, guard: Option<V>) {
        for _ in 0..1 + self.next(4) {
            match self.next(10) {
                0 | 1 if depth > 0 => self.branch(depth - 1, guard),
                2 | 3 | 4 if depth > 0 && all => self.decision(depth - 1, guard),
                5 if depth > 0 && all => self.rounds(depth - 1, guard),
                6 | 7 if all => self.hand_over(guard),
                _ => self.statement(guard),
            }
        }
    }

    fn hand_over(&mut self, guard: Option<V>) {
        // (Its slots are its own and it may come round again.)
        let bit = match guard {
            Some(g) if self.next(3) != 0 => g,
            _ => self.cond(),
        };
        let x = if self.next(3) == 0 { self.k.votes(bit, true) } else {
            // The register as its lanes hold it.
            let (old, new) = (self.reg(), self.next(4) as u32);
            let new = if self.next(4) == 0 { self.reg() } else { self.k.field(new) };
            let x = self.k.m.select(self.k.b, bit, new, old);
            self.k.first(x, bit, true)
        };
        // Read under the bit, or everywhere.
        let guard = match (self.next(3), guard) {
            (0, _) => guard,
            (_, Some(g)) => Some(self.k.m.bin(self.k.b, Bin::And, g, bit)),
            _ => Some(bit),
        };
        self.set(x, guard);
    }

    /// The registers at the join of the two ways that end in `ends`.
    fn join(&mut self, join: usize, ends: [(Vec<V>, usize); 2]) {
        let i32t = self.k.m.int(32);
        let [(one, a), (two, b)] = ends;
        self.regs = (one.into_iter().zip(two))
            .map(|(x, y)| {
                let p = self.k.m.phi(join, i32t);
                self.k.m.set_phi(p, vec![(x, a), (y, b)]);
                p
            })
            .collect();
        self.k.b = join;
    }

    /// A lane's own if.
    fn branch(&mut self, depth: u32, guard: Option<V>) {
        let c = self.cond();
        self.ways(depth, c, false, [guard, guard]);
    }

    fn ways(&mut self, depth: u32, c: V, all: bool, guards: [Option<V>; 2]) {
        let (then, other, join) = (self.k.m.new_block(), self.k.m.new_block(), self.k.m.new_block());
        self.k.m.terminate(self.k.b, Term::CondBr(c, then, other));
        let (before, known) = (self.regs.clone(), self.conds.len());
        let mut ends = Vec::new();
        for (b, guard) in [(then, guards[0]), (other, guards[1])] {
            self.k.b = b;
            self.regs.clone_from(&before);
            if b == then || self.next(3) == 0 {
                self.code(depth, all, guard);
            }
            self.k.m.terminate(self.k.b, Term::Br(join));
            self.conds.truncate(known);
            ends.push((std::mem::take(&mut self.regs), self.k.b));
        }
        let ends: [_; 2] = ends.try_into().expect("two ways");
        self.join(join, ends);
    }

    /// A branch the group takes together.
    fn decision(&mut self, depth: u32, guard: Option<V>) {
        let c = self.cond();
        let narrowed = |g: &mut Self| match guard {
            Some(old) => g.k.m.bin(g.k.b, Bin::And, old, c),
            None => c,
        };
        match self.next(5) {
            0 | 1 => {
                // A skip: the lanes without the bit do nothing in the code.
                let own = narrowed(self);
                let group = self.k.decide(own, Votes::Idle);
                let (then, join) = (self.k.m.new_block(), self.k.m.new_block());
                self.k.m.terminate(self.k.b, Term::CondBr(group, then, join));
                let (before, from, known) = (self.regs.clone(), self.k.b, self.conds.len());
                self.k.b = then;
                self.conds.push(own);
                self.code(depth, true, Some(own));
                self.conds.truncate(known);
                self.k.m.terminate(self.k.b, Term::Br(join));
                let end = self.k.b;
                let after = std::mem::take(&mut self.regs);
                self.join(join, [(after, end), (before, from)]);
            }
            2 => {
                let own = narrowed(self);
                let group = self.k.decide(own, Votes::Any);
                self.ways(depth, group, true, [guard, guard]);
            }
            3 => {
                let group = self.k.decide(c, Votes::First);
                self.ways(depth, group, true, [guard, guard]);
            }
            _ => {
                // The code on both ways is some lanes' only.
                let bit = self.cond();
                let u = self.cond();
                let own = self.k.m.bin(self.k.b, Bin::And, bit, u);
                let (own, by) = if self.next(2) == 0 { (own, Votes::Any) } else {
                    let t = self.k.m.bool(true);
                    (self.k.m.bin(self.k.b, Bin::Xor, own, t), Votes::All)
                };
                let group = self.k.decide(own, by);
                let guard = match guard {
                    Some(g) => self.k.m.bin(self.k.b, Bin::And, g, bit),
                    None => bit,
                };
                self.ways(depth, group, true, [Some(guard), Some(guard)]);
            }
        }
    }

    /// A loop the whole group goes round together, as often as a count or its decision says.
    fn rounds(&mut self, depth: u32, guard: Option<V>) {
        let i32t = self.k.m.int(32);
        let (head, exit) = (self.k.m.new_block(), self.k.m.new_block());
        let before = self.k.b;
        self.k.m.terminate(before, Term::Br(head));
        let entering = self.regs.clone();
        let joins: Vec<V> = (0..self.regs.len()).map(|_| self.k.m.phi(head, i32t)).collect();
        let count = self.k.m.phi(head, i32t);
        self.regs.clone_from(&joins);
        let known = self.conds.len();
        self.k.b = head;
        self.code(depth, true, guard);
        let one = self.k.m.i32(1);
        let next = self.k.m.bin(self.k.b, Bin::Add, count, one);
        let limit = 1 + self.next(3) as u32;
        let limit = self.k.m.i32(limit);
        let mut more = self.k.m.cmp(self.k.b, pred::IULT, next, limit);
        if self.next(2) == 0 {
            let c = self.cond();
            let c = self.k.m.bin(self.k.b, Bin::And, more, c);
            more = self.k.decide(c, Votes::Any);
        }
        let latch = self.k.b;
        self.k.m.terminate(latch, Term::CondBr(more, head, exit));
        for (r, &p) in joins.iter().enumerate() {
            self.k.m.set_phi(p, vec![(entering[r], before), (self.regs[r], latch)]);
        }
        let zero = self.k.m.i32(0);
        self.k.m.set_phi(count, vec![(zero, before), (next, latch)]);
        self.conds.truncate(known);
        self.k.b = exit;
    }
}

fn random_group(seed: u64) -> Kit {
    let k = Kit::new(SIZES[seed as usize % 3]);
    let mut g = Gen { k, rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, regs: Vec::new(), conds: Vec::new(), writes: 100 };
    g.regs.push(g.k.flat);
    for n in 0..3 {
        let x = g.k.field(n);
        let x = if n == 0 { x } else { g.k.m.bin(g.k.b, Bin::Xor, x, g.k.flat) };
        g.regs.push(x);
    }
    g.code(3, true, None);
    g.code(2, true, None);
    for r in 0..g.regs.len() {
        g.k.write(r as u32, g.regs[r]);
    }
    g.k
}

#[test]
fn random_groups_do_what_they_did() {
    let (mut barriers, mut met) = ([0; 2], [0; 2]);
    for seed in 1..=120 {
        for passes in [MEET, ALL] {
            let (b, m, _) = random_group(seed).clean_named(passes, &format!("program {seed}, passes {passes}"));
            for n in 0..2 {
                barriers[n] += b[n];
                met[n] += m[n];
            }
        }
    }
    assert!(barriers[1] * 3 < barriers[0] * 2, "{barriers:?}");
    assert!(met[1] * 3 < met[0] * 2, "{met:?}");
}
