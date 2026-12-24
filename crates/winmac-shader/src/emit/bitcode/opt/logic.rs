//! One form for every condition (i1 value) of a module: what [`need`](super::need) reasons with.
//!
//! The lowering makes a condition where the console code names one, and in
//! code opened round skipped regions guards it with every region it stands
//! in, one after another and again for each condition: `a & (b | c) & d &
//! x`, then `a & (b | c) & d & y`. Here a condition is a list of terms that
//! all hold (or the opposite of one), each list kept once, so that two
//! conditions share what they have in common and a term known to hold can
//! be left out.

use std::collections::HashMap;
use std::rc::Rc;

use super::super::{Bin, Const, Module, Op, V};

/// A condition: a node of [`Logic`], and whether it is the opposite of it
/// (`node << 1 | opposite`).
pub(super) type Lit = u32;
pub(super) const TRUE: Lit = 0;
pub(super) const FALSE: Lit = 1;
/// Not an i1 value of a reached block.
pub(super) const NO_BIT: Lit = u32::MAX;

/// The most terms a list is made of; a longer one keeps lists as terms.
const MOST: usize = 40;

/// Where a value is computed: the block's number in the dominator tree's
/// preorder and the place in its body (joins 0, the body from 1). Of two
/// places that both come before a third on every way to it, the smaller
/// comes first.
pub(super) type Place = (u32, u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Node {
    True,
    /// The value of an instruction that is no logic on conditions.
    Of(u32),
    /// All of these hold (two or more, sorted).
    All(Rc<[Lit]>),
    /// The second where the first holds, otherwise the third.
    Choose(Lit, Lit, Lit),
    /// One of the two, not both.
    Differ(Lit, Lit),
}

pub(super) struct Logic {
    pub nodes: Vec<Node>,
    ids: HashMap<Node, u32>,
    /// Per node: where the last of what it is made of is computed.
    places: Vec<Place>,
    /// Per instruction: the condition it is ([`NO_BIT`]: none).
    pub of: Vec<Lit>,
}

impl Logic {
    pub fn new(insts: usize) -> Self {
        let mut l = Logic {
            nodes: Vec::new(),
            ids: HashMap::new(),
            places: Vec::new(),
            of: vec![NO_BIT; insts],
        };
        l.node(Node::True, (0, 0));
        l
    }

    fn node(&mut self, n: Node, place: Place) -> Lit {
        if let Some(&i) = self.ids.get(&n) {
            return i << 1;
        }
        let i = self.nodes.len() as u32;
        self.nodes.push(n.clone());
        self.places.push(place);
        self.ids.insert(n, i);
        i << 1
    }

    pub fn place(&self, l: Lit) -> Place {
        self.places[(l >> 1) as usize]
    }

    /// The terms that all hold where `l` does.
    pub fn terms(&self, l: Lit) -> Vec<Lit> {
        match &self.nodes[(l >> 1) as usize] {
            Node::All(t) if l & 1 == 0 => t.to_vec(),
            Node::True if l == TRUE => Vec::new(),
            _ => vec![l],
        }
    }

    /// The condition the i1 `v` is.
    pub fn lit(&self, m: &Module, v: V) -> Lit {
        match v {
            V::Inst(i) => self.of[i as usize],
            V::Const(k) => match m.consts[k as usize].1 {
                Const::Int(x) if x & 1 != 0 => TRUE,
                _ => FALSE,
            },
            _ => NO_BIT,
        }
    }

    /// Notes that the join `i` is an i1.
    pub fn learn_join(&mut self, i: u32, place: Place) {
        self.of[i as usize] = self.node(Node::Of(i), place);
    }

    /// Notes what instruction `i` (an i1, computed at `place`) is, after
    /// those it reads. `twin`: an earlier comparison it is the opposite of.
    pub fn learn(&mut self, m: &Module, i: u32, place: Place, twin: Option<u32>) {
        let of = |l: &Self, v: V| l.lit(m, v);
        let l = match m.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let t = vec![of(self, a), of(self, b)];
                self.all(t)
            }
            Op::Bin(Bin::Or, a, b) => {
                let t = vec![of(self, a) ^ 1, of(self, b) ^ 1];
                self.all(t) ^ 1
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (a, b) = (of(self, a), of(self, b));
                self.differ(a, b)
            }
            Op::Select(c, a, b) => {
                let (c, a, b) = (of(self, c), of(self, a), of(self, b));
                self.choose(c, a, b)
            }
            _ => match twin {
                Some(t) => self.of[t as usize] ^ 1,
                None => self.node(Node::Of(i), place),
            },
        };
        self.of[i as usize] = l;
    }

    /// The condition that all of `list` hold.
    pub fn all(&mut self, list: Vec<Lit>) -> Lit {
        let mut left = list;
        let mut terms: Vec<Lit> = Vec::new();
        loop {
            while let Some(l) = left.pop() {
                if l == TRUE || terms.contains(&l) {
                    continue;
                }
                if l == FALSE || terms.contains(&(l ^ 1)) {
                    return FALSE;
                }
                match &self.nodes[(l >> 1) as usize] {
                    Node::All(t) if l & 1 == 0 && terms.len() + t.len() <= MOST => {
                        left.extend_from_slice(t);
                    }
                    _ => terms.push(l),
                }
            }
            // `a & !(a & b)` is `a & !b`; `a & !(!a & b)` is `a`.
            let found = terms.iter().enumerate().find_map(|(k, &l)| {
                let Node::All(t) = &self.nodes[(l >> 1) as usize] else {
                    return None;
                };
                if l & 1 == 0 {
                    return None;
                }
                if t.iter().any(|x| terms.contains(&(x ^ 1))) {
                    return Some((k, None));
                }
                let rest: Vec<Lit> = t.iter().copied().filter(|x| !terms.contains(x)).collect();
                (rest.len() < t.len()).then_some((k, Some(rest)))
            });
            match found {
                None => break,
                Some((k, rest)) => {
                    terms.swap_remove(k);
                    if let Some(rest) = rest {
                        left.push(self.all(rest) ^ 1);
                    }
                }
            }
        }
        match terms[..] {
            [] => TRUE,
            [one] => one,
            _ => {
                terms.sort_unstable();
                let place = terms.iter().map(|&l| self.place(l)).max().unwrap_or((0, 0));
                self.node(Node::All(terms.into()), place)
            }
        }
    }

    pub fn differ(&mut self, a: Lit, b: Lit) -> Lit {
        for (k, c) in [(a, b), (b, a)] {
            if k < 2 {
                return c ^ 1 ^ (k & 1);
            }
        }
        if a >> 1 == b >> 1 {
            return if a == b { FALSE } else { TRUE };
        }
        // Where one implies the other: `a & !(a & b)`.
        for turn in 0..4u32 {
            let (x, y) = (a ^ (turn & 1), b ^ (turn >> 1));
            let sign = (turn & 1) ^ (turn >> 1);
            let (tx, ty) = (self.terms(x), self.terms(y));
            if tx.iter().all(|l| ty.contains(l)) {
                return self.all(vec![x, y ^ 1]) ^ sign;
            }
            if ty.iter().all(|l| tx.contains(l)) {
                return self.all(vec![y, x ^ 1]) ^ sign;
            }
        }
        let sign = (a ^ b) & 1;
        let (a, b) = ((a & !1).min(b & !1), (a & !1).max(b & !1));
        let place = self.place(a).max(self.place(b));
        self.node(Node::Differ(a, b), place) ^ sign
    }

    /// `x` where `p` holds, otherwise `y`.
    pub fn choose(&mut self, p: Lit, x: Lit, y: Lit) -> Lit {
        if p == TRUE {
            return x;
        }
        if p == FALSE {
            return y;
        }
        if p & 1 != 0 {
            return self.choose(p ^ 1, y, x);
        }
        let inside = |l: Lit, holds: Lit| match l {
            _ if l == holds => TRUE,
            _ if l == holds ^ 1 => FALSE,
            _ => l,
        };
        let (x, y) = (inside(x, p), inside(y, p ^ 1));
        if x == y {
            return x;
        }
        match (x, y) {
            (FALSE, _) => return self.all(vec![p ^ 1, y]),
            (TRUE, _) => return self.all(vec![p ^ 1, y ^ 1]) ^ 1,
            (_, FALSE) => return self.all(vec![p, x]),
            (_, TRUE) => return self.all(vec![p, x ^ 1]) ^ 1,
            _ => {}
        }
        if x == y ^ 1 {
            return self.differ(p, y);
        }
        // What both sides ask for, once; also as the opposites of two lists.
        for sign in 0..2 {
            let (tx, ty) = (self.terms(x ^ sign), self.terms(y ^ sign));
            let (mut both, only_x): (Vec<Lit>, Vec<Lit>) = tx.iter().partition(|l| ty.contains(l));
            if !both.is_empty() {
                let only_y = ty.into_iter().filter(|l| !both.contains(l)).collect();
                let (x, y) = (self.all(only_x), self.all(only_y));
                both.push(self.choose(p, x, y));
                return self.all(both) ^ sign;
            }
        }
        let place = self.place(p).max(self.place(x)).max(self.place(y));
        let sign = x & 1;
        self.node(Node::Choose(p, x ^ sign, y ^ sign), place) ^ sign
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `l` is for each of the 32 ways five terms can be.
    fn table(l: &Logic, of: Lit) -> u32 {
        const TERMS: [u32; 5] = [0xAAAA_AAAA, 0xCCCC_CCCC, 0xF0F0_F0F0, 0xFF00_FF00, 0xFFFF_0000];
        let t = match &l.nodes[(of >> 1) as usize] {
            Node::True => !0,
            &Node::Of(i) => TERMS[i as usize],
            Node::All(terms) => terms.iter().fold(!0, |t, &x| t & table(l, x)),
            &Node::Choose(p, x, y) => {
                let p = table(l, p);
                p & table(l, x) | !p & table(l, y)
            }
            &Node::Differ(x, y) => table(l, x) ^ table(l, y),
        };
        if of & 1 != 0 { !t } else { t }
    }

    #[test]
    fn a_condition_in_one_form_is_the_same_condition() {
        let mut state = 1u32;
        let mut next = |below: usize| {
            state = state.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            (state >> 8) as usize % below
        };
        for _ in 0..400 {
            let mut l = Logic::new(5);
            for i in 0..5 {
                l.learn_join(i, (0, i));
            }
            let mut made: Vec<(Lit, u32)> = (0..5).map(|i| l.of[i]).chain([TRUE]).map(|x| (x, table(&l, x))).collect();
            for _ in 0..40 {
                let mut any = || {
                    let (x, t) = made[next(made.len())];
                    if next(2) == 0 { (x, t) } else { (x ^ 1, !t) }
                };
                let (a, b, c, d) = (any(), any(), any(), any());
                let new = match next(3) {
                    0 => (l.all(vec![a.0, b.0, c.0, d.0]), a.1 & b.1 & c.1 & d.1),
                    1 => (l.differ(a.0, b.0), a.1 ^ b.1),
                    _ => (l.choose(a.0, b.0, c.0), a.1 & b.1 | !a.1 & c.1),
                };
                assert_eq!(table(&l, new.0), new.1);
                made.push(new);
            }
        }
    }
}
