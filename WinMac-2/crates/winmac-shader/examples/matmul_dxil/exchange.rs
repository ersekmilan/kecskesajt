use winmac_shader::emit::sign_container;
#[path = "ballot.rs"]
mod ballot;

fn bits(output: &mut Vec<u8>, value: usize, width: usize) {
    output.extend((0..width).map(|bit| ((value >> bit) & 1) as u8));
}

fn record<const COUNT: usize>(output: &mut Vec<u8>, code: usize, operands: [usize; COUNT]) {
    bits(output, 3, 4);
    for mut value in [code, COUNT].into_iter().chain(operands) {
        while value >= 32 {
            bits(output, value | 32, 6);
            value >>= 5;
        }
        bits(output, value, 6);
    }
}

fn copy_i32(output: &mut Vec<u8>, dest: usize, source: usize) {
    record(output, 2, [dest - source, dest - source, 11]);
}

fn probe_tail(output: &mut Vec<u8>) {
    record(output, 11, [3, 2, 1]);
    record(output, 3, [467 - 416 - 1, 4, 6]);
    record(output, 3, [468 - 404 - 1, 4, 6]);
    record(output, 3, [469 - 454 - 1, 4, 11]);
    record(output, 3, [470 - 38 - 2, 4, 6]);
    record(
        output,
        34,
        [0, 32768, 63, 821, 484, 134, 444, 441, 784, 4, 3, 2, 1, 761],
    );
    record(output, 10, []);
    record(output, 10, []);
    bits(output, 0, 4);
}

pub fn uniform_tiles(program: &[u8], mode: &str) -> Result<Vec<u8>, String> {
    let optimized = mode != "probe";
    let probe = matches!(mode, "probe" | "uniform-probe");
    if program.len() != 281460
        || &program[360..364] != b"DXIL"
        || &program[281172..281176] != b"RTS0"
    {
        return Err("Unexpected HairOnly container layout".into());
    }
    let source: Vec<u8> = program[..281172]
        .iter()
        .flat_map(|byte| (0..8).map(move |shift| (byte >> shift) & 1))
        .collect();
    let mut result = source[..56448].to_vec();
    record(&mut result, 1, [if probe { 4 } else { 403 }]);
    result.extend_from_slice(&source[56476..58738]);
    if optimized {
        for dest in 40..51 {
            copy_i32(&mut result, dest, 38);
        }
        record(&mut result, 28, [51 - 38, 401, 32]);
    } else {
        result.extend_from_slice(&source[58738..59602]);
    }
    result.extend_from_slice(&source[59602..78384]);
    record(&mut result, 11, [if probe { 3 } else { 401 }, 1, 297]);
    result.extend_from_slice(&source[78430..78694]);
    if optimized {
        for dest in 355..=416 {
            copy_i32(&mut result, dest, if dest == 404 { 354 } else { 351 });
        }
        result.extend_from_slice(&source[82594..83000]);
        for dest in 424..465 {
            copy_i32(&mut result, dest, 423);
        }
        record(&mut result, 28, [465 - 454, 790 + (465 - 455), 32]);
    } else {
        result.extend_from_slice(&source[78694..85756]);
    }
    if probe {
        probe_tail(&mut result);
    } else {
        result.extend_from_slice(&source[85756..2249318]);
    }
    if matches!(mode, "ballot" | "votes-before" | "votes-after") {
        result = ballot::rewrite(&result, mode)?;
    }
    result.resize(result.len().next_multiple_of(32) + 32, 0);
    let mut updated: Vec<u8> = result
        .chunks_exact(8)
        .map(|byte| {
            byte.iter()
                .enumerate()
                .fold(0, |value, (bit, next)| value | next << bit)
        })
        .collect();
    updated.extend_from_slice(&program[281172..]);
    let removed = (program.len() - updated.len()) as u32;
    for (offset, delta) in [
        (24, removed),
        (56, removed),
        (364, removed),
        (372, removed / 4),
        (388, removed),
        (400, removed / 4),
        (7052, removed / 4),
    ] {
        let previous = u32::from_le_bytes(program[offset..offset + 4].try_into().unwrap());
        updated[offset..offset + 4].copy_from_slice(&(previous - delta).to_le_bytes());
    }
    updated[4..20].fill(0);
    updated[344..360].fill(0);
    sign_container(&mut updated)?;
    Ok(updated)
}
