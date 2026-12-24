//! The title's own render settings, by name: `WINMAC_TITLE_SET` and `WINMAC_TITLE_DUMP`.
//!
//! The title keeps its video and advanced graphics settings in one 0x6F8-byte block (the one the frame-rate
//! limit and motion blur are written into, [`super::settings`]). `WINMAC_TITLE_SET=name=value,name=value`
//! writes the named fields at every apply; `WINMAC_TITLE_DUMP=1` logs what the block holds for every field of
//! [`FIELDS`] at the first apply, before anything is written (which is how to see what a console profile
//! chose). Field offsets as found by earlier GPL-3.0-or-later projects (see NOTICE); beyond the frame-rate
//! limit and motion blur none has been checked in play here, so a field is written only where the block
//! holds a value of its kind already, and nothing is set by default. Some fields the title reads only when
//! the world is made again.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A quality level or a count: a small whole number, 4 bytes.
    I32,
    /// A whole number, 4 bytes.
    U32,
    /// A scale or a bias, 4 bytes.
    F32,
    /// One byte, 0 or 1.
    Bool,
}

/// Name, offset in the settings block, kind.
const FIELDS: &[(&str, usize, Kind)] = &[
    ("desired_fps", 0x49c, Kind::U32),
    ("directional_shadow_quality", 0x4a0, Kind::I32),
    ("global_illumination_quality", 0x4a8, Kind::I32),
    ("graphics_quality_preset", 0x4ac, Kind::F32),
    ("lighting_quality", 0x4b4, Kind::I32),
    ("local_shadow_quality", 0x4b8, Kind::I32),
    ("mirror_quality", 0x4bc, Kind::I32),
    ("particle_quality", 0x4c0, Kind::I32),
    ("reflection_quality", 0x4c4, Kind::I32),
    ("subsurface_scatter_quality", 0x4c8, Kind::I32),
    ("tessellation", 0x4d0, Kind::I32),
    ("texture_quality", 0x4d4, Kind::I32),
    ("volumetrics_quality", 0x4d8, Kind::I32),
    ("water_quality", 0x4dc, Kind::I32),
    ("async_compute_enabled", 0x4f0, Kind::Bool),
    ("alpha_transmission", 0x4f4, Kind::I32),
    ("bvh_quality", 0x4f8, Kind::I32),
    ("damage_models_enabled", 0x4fc, Kind::Bool),
    ("decal_quality", 0x500, Kind::I32),
    ("decoration_resolution_shift", 0x504, Kind::I32),
    ("deepsurface_quality", 0x508, Kind::I32),
    ("directional_screen_space_shadow_quality", 0x50c, Kind::F32),
    ("fur_display_quality", 0x514, Kind::I32),
    ("grass_lod", 0x518, Kind::F32),
    ("hair_gpu_memory_budget", 0x51c, Kind::I32),
    ("hair_simulation_quality", 0x520, Kind::I32),
    ("lod_scale", 0x524, Kind::F32),
    ("tex_lod_scale_global", 0x528, Kind::F32),
    ("tex_lod_scale_mat_high", 0x52c, Kind::F32),
    ("tex_lod_scale_mat_med", 0x530, Kind::F32),
    ("tex_lod_scale_mat_low", 0x534, Kind::F32),
    ("tex_lod_scale_buildings", 0x538, Kind::F32),
    ("tex_lod_scale_objects", 0x53c, Kind::F32),
    ("tex_lod_scale_hd", 0x540, Kind::F32),
    ("tex_lod_scale_orphan_hd", 0x544, Kind::F32),
    ("tex_lod_scale_lod", 0x548, Kind::F32),
    ("tex_lod_scale_slod1", 0x54c, Kind::F32),
    ("tex_lod_scale_slod2", 0x550, Kind::F32),
    ("tex_lod_scale_slod3", 0x554, Kind::F32),
    ("tex_lod_scale_slod4", 0x558, Kind::F32),
    ("small_cull_threshold", 0x55c, Kind::F32),
    ("max_tex_upgrades_per_frame", 0x560, Kind::I32),
    ("texture_streaming_quality", 0x564, Kind::I32),
    ("lens_flares_screen_res_div_exponent", 0x568, Kind::I32),
    ("ped_max_texture_quality", 0x57c, Kind::I32),
    ("ped_prop_max_texture_quality", 0x580, Kind::I32),
    ("pom_quality", 0x584, Kind::I32),
    ("rt_directional_shadows", 0x588, Kind::I32),
    ("rt_local_shadows", 0x58c, Kind::I32),
    ("rt_lod_light_shadows", 0x590, Kind::Bool),
    ("rt_dynamic_shadows", 0x591, Kind::Bool),
    ("shadow_alpha_shadow_quality", 0x59c, Kind::I32),
    ("shadow_alpha_tinted_shadows", 0x5a0, Kind::Bool),
    ("shadow_grass_shadows", 0x5a4, Kind::I32),
    ("shadow_long_shadows", 0x5a8, Kind::Bool),
    ("shadow_particle_shadows", 0x5a9, Kind::Bool),
    ("shadow_soft_shadows", 0x5ac, Kind::I32),
    ("sharpen_intensity", 0x5b4, Kind::F32),
    ("ssro_sample_count", 0x5b8, Kind::I32),
    ("transfer_queues_enabled", 0x5c4, Kind::Bool),
    ("tree_quality", 0x5c8, Kind::I32),
    ("tree_tessellation_enabled", 0x5cc, Kind::Bool),
    ("imposter_quality", 0x5d0, Kind::I32),
    ("vehicle_lod_bias", 0x5d4, Kind::F32),
    ("vehicle_max_texture_quality", 0x5d8, Kind::I32),
    ("vehicle_hd_count", 0x5dc, Kind::I32),
    ("volumetrics_lighting_quality", 0x5e0, Kind::I32),
    ("volumetrics_raymarch_resolution_unclamped", 0x5e8, Kind::Bool),
    ("water_lighting_quality", 0x5ec, Kind::I32),
    ("water_reflection_res_x", 0x5f0, Kind::I32),
    ("water_reflection_res_y", 0x5f4, Kind::I32),
    ("water_reflection_ssr", 0x5f8, Kind::Bool),
    ("water_simulation_quality", 0x604, Kind::I32),
    ("water_surface_wave_sim_quality", 0x608, Kind::I32),
    ("water_tessellation_quality", 0x60c, Kind::I32),
    ("weapon_max_texture_quality", 0x610, Kind::I32),
    ("world_height_shadow_quality", 0x614, Kind::F32),
    ("map_msaa", 0x618, Kind::Bool),
    ("vrs_enabled", 0x619, Kind::Bool),
    ("timecycle_quality", 0x61c, Kind::I32),
    ("manual_mip_bias", 0x620, Kind::F32),
];

/// The block's size: a field must lie inside it.
const BLOCK: usize = 0x6F8;

/// `WINMAC_TITLE_SET`'s fields: offset, kind and the value's bytes (little endian; one for a bool).
fn asked() -> &'static [(&'static str, usize, Kind, [u8; 4])] {
    static ASKED: OnceLock<Vec<(&'static str, usize, Kind, [u8; 4])>> = OnceLock::new();
    ASKED.get_or_init(|| parse(std::env::var("WINMAC_TITLE_SET").ok().as_deref().unwrap_or("")))
}

fn parse(text: &str) -> Vec<(&'static str, usize, Kind, [u8; 4])> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((name, value)) = part.split_once('=') else {
            tracing::warn!(part, "WINMAC_TITLE_SET: not name=value, ignored");
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        let Some(&(key, at, kind)) = FIELDS.iter().find(|f| f.0 == name) else {
            tracing::warn!(name, "WINMAC_TITLE_SET: no such field, ignored");
            continue;
        };
        let bytes = match kind {
            Kind::I32 => value.parse::<i32>().ok().filter(|v| (0..=65536).contains(v)).map(i32::to_le_bytes),
            Kind::U32 => value.parse::<u32>().ok().filter(|v| *v <= 65536).map(u32::to_le_bytes),
            Kind::F32 => value.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() <= 1024.0).map(f32::to_le_bytes),
            Kind::Bool => match value {
                "0" | "off" | "false" => Some([0; 4]),
                "1" | "on" | "true" => Some([1, 0, 0, 0]),
                _ => None,
            },
        };
        match bytes {
            Some(b) => out.push((key, at, kind, b)),
            None => tracing::warn!(name, value, "WINMAC_TITLE_SET: not a value of this field's kind, ignored"),
        }
    }
    out
}

/// What the block holds at `at` as `kind`, as text; `None` where it is no value of that kind (another layout).
///
/// # Safety
/// `settings` points to the title's settings block of [`BLOCK`] bytes.
unsafe fn held(settings: *const u8, at: usize, kind: Kind) -> Option<String> {
    if at + 4 > BLOCK {
        return None;
    }
    // SAFETY: inside the caller's block.
    let raw = unsafe { settings.add(at).cast::<[u8; 4]>().read_unaligned() };
    match kind {
        Kind::I32 => Some(i32::from_le_bytes(raw)).filter(|v| (0..=65536).contains(v)).map(|v| v.to_string()),
        Kind::U32 => Some(u32::from_le_bytes(raw)).filter(|v| *v <= 65536).map(|v| v.to_string()),
        Kind::F32 => Some(f32::from_le_bytes(raw))
            .filter(|v| v.is_finite() && v.abs() <= 1024.0 && (*v == 0.0 || v.abs() >= 1.0e-4))
            .map(|v| v.to_string()),
        Kind::Bool => (raw[0] <= 1).then(|| raw[0].to_string()),
    }
}

/// Logs the block's fields once (`WINMAC_TITLE_DUMP=1`), then writes `WINMAC_TITLE_SET`'s.
///
/// # Safety
/// `settings` points to the title's writable settings block of [`BLOCK`] bytes, on the applying thread.
pub(crate) unsafe fn applying(settings: *mut u8) {
    static DUMP: std::sync::Once = std::sync::Once::new();
    DUMP.call_once(|| {
        if std::env::var("WINMAC_TITLE_DUMP").is_ok_and(|v| v.trim() == "1") {
            for &(name, at, kind) in FIELDS {
                // SAFETY: the caller's block.
                let value = unsafe { held(settings, at, kind) };
                tracing::info!(name, value = value.as_deref().unwrap_or("not a value of its kind"), "title setting");
            }
        }
    });
    for &(name, at, kind, bytes) in asked() {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { held(settings, at, kind) }) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(name, "WINMAC_TITLE_SET: the settings block holds no value of this field's kind there; left alone"));
            continue;
        };
        let n = if kind == Kind::Bool { 1 } else { 4 };
        // SAFETY: `at + n` is inside the block (`held` checked `at + 4`).
        let same = unsafe { std::slice::from_raw_parts(settings.add(at), n) } == &bytes[..n];
        if !same {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), settings.add(at), n) };
            tracing::info!(name, was, "WINMAC_TITLE_SET: written into the title's settings");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_lie_in_the_block_and_have_one_name_each() {
        let mut names = std::collections::HashSet::new();
        for &(name, at, kind) in FIELDS {
            assert!(at + if kind == Kind::Bool { 1 } else { 4 } <= BLOCK, "{name}");
            assert!(names.insert(name), "{name} twice");
        }
    }

    #[test]
    fn a_setting_is_parsed_by_its_fields_kind() {
        let got = parse("rt_directional_shadows=1, lod_scale=0.75,vrs_enabled=on,nothing=3,lod_scale=x,grass_lod");
        let names: Vec<_> = got.iter().map(|g| g.0).collect();
        assert_eq!(names, ["rt_directional_shadows", "lod_scale", "vrs_enabled"]);
        assert_eq!(got[0].3, 1i32.to_le_bytes());
        assert_eq!(got[1].3, 0.75f32.to_le_bytes());
        assert_eq!(got[2].3, [1, 0, 0, 0]);
    }

    #[test]
    fn a_field_is_written_only_over_a_value_of_its_kind() {
        let mut block = vec![0u8; BLOCK];
        block[0x524..0x528].copy_from_slice(&1.0f32.to_le_bytes());
        // SAFETY: a block of the size.
        unsafe {
            assert_eq!(held(block.as_ptr(), 0x524, Kind::F32).as_deref(), Some("1"));
            block[0x524..0x528].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
            assert_eq!(held(block.as_ptr(), 0x524, Kind::F32), None);
            block[0x619] = 7;
            assert_eq!(held(block.as_ptr(), 0x619, Kind::Bool), None);
        }
    }
}
