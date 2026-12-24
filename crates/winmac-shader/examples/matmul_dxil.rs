#[path = "matmul_dxil/exchange.rs"]
mod exchange;
use std::io::{Read, Write};
use winmac_shader::emit::StaticSampler;
use winmac_shader::emit::root::{
    Param, ParamKind, RootLayout, RootSampler, Visibility, with_root_signature,
};

fn main() -> Result<(), String> {
    let mut cache = Vec::new();
    std::io::stdin()
        .take(281474)
        .read_to_end(&mut cache)
        .map_err(|err| err.to_string())?;
    let target = std::env::args().nth(1).unwrap_or_else(|| "matmul".into());
    let (size, end, expected) = match target.as_str() {
        "hair" => (281473, 281180, 0x62263841688637ba),
        "nohair" => (195997, 195704, 0x79cff452a9d03aef),
        "matmul" => (66593, 66540, 0xe78e489732c0cf68u64),
        "horizontal" => (3884, 3760, 0x44a3ac0f2cbcd297),
        "vertical" => (3884, 3760, 0x8fc77a7b0f9d3c54),
        _ => return Err("Unsupported replay pipeline".into()),
    };
    if cache.len() != size
        || &cache[..8] != b"VSH2\x07\0\0\0"
        || u32::from_le_bytes(cache[8..12].try_into().unwrap()) as usize != end - 12
    {
        return Err("Unexpected VSH2 header".into());
    }
    let mut root = RootLayout {
        params: vec![
            Param {
                kind: ParamKind::Constants { dwords: 8 },
                register: 0,
                space: 0,
                visibility: Visibility::All,
            },
            Param {
                kind: ParamKind::Srv,
                register: 255,
                space: 1,
                visibility: Visibility::All,
            },
        ],
        samplers: vec![],
        flags: RootLayout::flags_for(true),
    };
    if matches!(target.as_str(), "horizontal" | "vertical") {
        root.params.truncate(1);
        let sampler = StaticSampler::from_words([0x92, 0xc00000, 0x14500000, 0]);
        root.samplers.push(RootSampler {
            sampler,
            filter: sampler.filter_for_host(true),
            register: 0,
            space: 0,
            visibility: Visibility::All,
        });
    }
    if matches!(target.as_str(), "hair" | "nohair") {
        let bytes = cache
            .get(end + 108..end + 268)
            .ok_or("Missing static samplers")?;
        for (index, entry) in bytes.chunks_exact(40).enumerate() {
            let words: [u32; 10] = std::array::from_fn(|slot| {
                u32::from_le_bytes(entry[slot * 4..slot * 4 + 4].try_into().unwrap())
            });
            let sampler = StaticSampler {
                filter: words[0],
                address: [words[1], words[2], words[3]],
                mip_lod_bias: f32::from_bits(words[4]),
                max_anisotropy: words[5],
                comparison: words[6],
                border: words[7],
                min_lod: f32::from_bits(words[8]),
                max_lod: f32::from_bits(words[9]),
            };
            root.samplers.push(RootSampler {
                sampler,
                filter: sampler.filter_for_host(true),
                register: index as u32,
                space: 0,
                visibility: Visibility::All,
            });
        }
    }
    let program = with_root_signature(&cache[12..end], &root.serialize())?;
    let hash = program.iter().fold(1469598103934665603u64, |value, byte| {
        (value ^ u64::from(*byte)).wrapping_mul(1099511628211)
    });
    if hash != expected {
        return Err(format!("Unexpected {target} DXIL fingerprint {hash:016x}"));
    }
    let program = match std::env::args().nth(2).as_deref() {
        Some(
            mode @ ("uniform" | "probe" | "uniform-probe" | "ballot" | "votes-before"
            | "votes-after"),
        ) if target == "hair" => exchange::uniform_tiles(&program, mode)?,
        None => program,
        _ => return Err("Unsupported SIMD variant".into()),
    };
    std::io::stdout()
        .write_all(&program)
        .map_err(|err| err.to_string())
}
