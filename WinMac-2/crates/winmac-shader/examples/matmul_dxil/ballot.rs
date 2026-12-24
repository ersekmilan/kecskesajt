use super::{bits, copy_i32, record};

type Site = (usize, usize);
const LOCKSTEP: usize = 441;
const GROUPS: [(usize, &[Site]); 9] = [
    (26837, &[(27262, 422), (28009, 421)]),
    (6405, &[(40140, 403), (40266, 399)]),
    (
        40415,
        &[
            (40442, 397),
            (40473, 396),
            (40504, 395),
            (40547, 394),
            (40584, 393),
        ],
    ),
    (40628, &[(40630, 392), (40651, 391)]),
    (40768, &[(40778, 390), (40829, 389)]),
    (40878, &[(40879, LOCKSTEP), (40891, 388)]),
    (41095, &[(41105, 385), (41156, 384)]),
    (41206, &[(41207, LOCKSTEP), (41219, 383)]),
    (6405, &[(41358, 381), (41413, 380), (41449, 379)]),
];

fn barrier(out: &mut Vec<u8>, next: usize) {
    record(out, 34, [0, 32768, 37, next + 367, next + 310, next + 311]);
}

fn exchange(out: &mut Vec<u8>, base: usize, predicate: usize, slot: usize) -> [usize; 2] {
    record(
        out,
        34,
        [0, 32768, 34, base + 368, base + 312, base - predicate],
    );
    record(out, 26, [1, 0]);
    record(out, 2, [base + 2 - 7, base + 2 + 331, 8]);
    record(out, 28, [1, base + 3 + 328, 36]);
    record(out, 29, [2, base + 4 + 350, 1]);
    record(out, 43, [0, 31, base + 5 + slot, base + 5 + 350, 1]);
    record(out, 44, [1, 5, 3, 0]);
    barrier(out, base + 6);
    if slot == LOCKSTEP {
        record(
            out,
            43,
            [0, 31, base + 6 + slot, base + 6 + 350, base + 6 + 350],
        );
        record(out, 20, [1, 3, 3, 0]);
        record(
            out,
            43,
            [0, 31, base + 8 + slot, base + 8 + 350, base + 8 + 348],
        );
        record(out, 20, [1, 3, 3, 0]);
        record(out, 2, [3, 1, 11]);
        barrier(out, base + 11);
        [base + 7, base + 9]
    } else {
        record(out, 2, [2, base + 6 + 306, 10]);
        record(out, 2, [3, base + 7 + 348, 11]);
        record(out, 43, [0, 31, base + 8 + slot, base + 8 + 350, 2]);
        record(out, 20, [1, 3, 3, 0]);
        record(out, 43, [0, 31, base + 10 + slot, base + 10 + 350, 3]);
        record(out, 20, [1, 3, 3, 0]);
        barrier(out, base + 12);
        [base + 9, base + 11]
    }
}

fn reuse(out: &mut Vec<u8>, base: usize, masks: [usize; 2]) {
    for offset in 0..12 {
        copy_i32(out, base + offset, masks[usize::from(offset == 11)]);
    }
}

pub fn rewrite(source: &[u8], mode: &str) -> Result<Vec<u8>, String> {
    let mut result = Vec::with_capacity(source.len());
    let mut cursor = 0;
    for (predicate, sites) in GROUPS {
        let mut masks = [0; 2];
        for (index, &(base, slot)) in sites.iter().enumerate() {
            let mut template = Vec::new();
            let pair = exchange(&mut template, base, predicate, slot);
            let start = cursor
                + source[cursor..]
                    .windows(template.len())
                    .position(|window| window == template)
                    .ok_or_else(|| format!("Unmatched HairOnly exchange at value {base}"))?;
            result.extend_from_slice(&source[cursor..start]);
            if index == 0 {
                masks = pair;
                result.extend_from_slice(&template);
            } else {
                reuse(&mut result, base, masks);
            }
            cursor = start + template.len();
        }
    }
    result.extend_from_slice(&source[cursor..]);
    if mode == "ballot" {
        Ok(result)
    } else {
        Ok(probe(source, mode == "votes-after"))
    }
}

fn probe(source: &[u8], optimized: bool) -> Vec<u8> {
    let mut out = source[..56448].to_vec();
    record(&mut out, 1, [1]);
    out.extend_from_slice(&source[56476..58350]);
    record(
        &mut out,
        34,
        [0, 32768, 29, 402, 347, 11, 383, 8, 5, 348, 348, 348, 348],
    );
    out.extend_from_slice(&source[58510..77940]);
    let mut next = 348;
    let mut sums = [0; 2];
    for (group, (_, sites)) in GROUPS.iter().enumerate() {
        let shift = [350, 348, 328, 319, 317, 331, 313, 265, 343][group];
        record(&mut out, 2, [next - 35, next + shift, 8]);
        record(&mut out, 2, [1, next + 1 + 348, 10]);
        record(&mut out, 28, [1, next + 2 + 350, 33]);
        let predicate = next + 2;
        next += 3;
        let mut first = [0; 2];
        for (index, &(_, slot)) in sites.iter().enumerate() {
            let pair = if index != 0 && optimized {
                reuse(&mut out, next, first);
                [next + 9, next + 11]
            } else {
                exchange(&mut out, next, predicate, slot)
            };
            if index == 0 {
                first = pair;
            }
            next += if slot == LOCKSTEP { 11 } else { 12 };
            for part in 0..2 {
                if sums[part] == 0 {
                    sums[part] = pair[part];
                    continue;
                }
                record(&mut out, 2, [next - sums[part], next - pair[part], 0]);
                sums[part] = next;
                next += 1;
            }
        }
    }
    let mut channels = [0; 4];
    for (part, sum) in sums.into_iter().enumerate() {
        for (index, (constant, op)) in [(298, 10), (322, 8)].into_iter().enumerate() {
            record(&mut out, 2, [next - sum, next + constant, op]);
            record(&mut out, 3, [1, 4, 6]);
            channels[part * 2 + index] = next + 1;
            next += 2;
        }
    }
    let [red, green, blue, alpha] = channels.map(|channel| next - channel);
    record(
        &mut out,
        34,
        [
            0,
            32768,
            63,
            next + 352,
            next + 15,
            next - 335,
            next - 25,
            next - 28,
            next + 315,
            red,
            green,
            blue,
            alpha,
            next + 292,
        ],
    );
    record(&mut out, 10, []);
    bits(&mut out, 0, 4);
    out
}
