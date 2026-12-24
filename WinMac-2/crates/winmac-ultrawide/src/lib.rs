//! Ultrawide, 16:10, and arbitrary-resolution support.
//!
//! Covered by `NOTICE` for earlier GPL-3.0-or-later sources. Applied
//! synchronously to the mapped title image before any title thread runs,
//! without a background polling thread or Win32 window watcher (AppKit and
//! Metal presentation handle window fitting on macOS).
#![allow(unsafe_code, clippy::all)]
mod options;
mod patches;
mod sys;
mod tiles;

use std::path::PathBuf;

pub use options::{DisableUpscaling, Options};

/// Result of applying ultrawide / arbitrary-resolution patches to the title image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The resolution the title is patched for, when one is set.
    pub res: Option<(u32, u32)>,
    /// UI target size including `hud_scale` and the pause map adjustment.
    pub ui: Option<(u32, u32)>,
    /// Number of memory patches written into the title image.
    pub patch_count: usize,
    /// The options file path (when `uw-options.ini` is used).
    pub ini: PathBuf,
}

/// Parses a `<w>x<h>` resolution string if within the supported arbitrary
/// range (`640..=7680` by `360..=4320`).
pub fn parse_res(value: &str) -> Option<(u32, u32)> {
    let (w, h) = value.trim().split_once(['x', 'X'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    is_valid_res(w, h).then_some((w, h))
}

/// Whether `(w, h)` is within the supported arbitrary-resolution range.
pub fn is_valid_res(w: u32, h: u32) -> bool {
    (640..=7680).contains(&w) && (360..=4320).contains(&h)
}

/// The largest the title's UI plane gets for a `width` x `height` output
/// with the default `hud_scale`, including the pause map adjustment.
pub fn ui_plane(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (3840, 2160);
    }
    let (w, h) = (f64::from(width), f64::from(height));
    let mut k = (2160.0 / h).max(3840.0 / w).max(1.0).min(16384.0 / w.max(h));
    if (k - 1.0).abs() <= 1e-3 {
        if u64::from(width) * 9 == u64::from(height) * 16 {
            return (width, height);
        }
        k = 1.01;
    }
    ((w * k).round() as u32, (h * k).round() as u32)
}

/// The size the UI is laid out at for a `res` output with the default
/// `hud_scale`, including the pause map adjustment.
pub fn ui_size(res: (u32, u32)) -> (u32, u32) {
    let o = options::Options { res: Some(res), ..Default::default() };
    patches::ui_size(&o).unwrap_or(res)
}

fn resolve_options(custom: Option<(u32, u32)>, ini: impl FnOnce() -> options::Options) -> options::Options {
    if let Some(res) = custom {
        return options::Options { res: Some(res), hosted: false, ..Default::default() };
    }
    let mut o = ini();
    o.hosted = false;
    o
}

/// Applies ultrawide / 16:10 / arbitrary-resolution patches synchronously to
/// the title image mapped at `base`, before any title thread runs.
///
/// With an explicit `custom` resolution (e.g. from `WINMAC_OUTPUT=2560x1600`),
/// `uw-options.ini` is neither read nor created and only the resolution,
/// aspect, UI, and pool patches for that size are applied. Without `custom`,
/// reads (or creates) `uw-options.ini` in `dir`.
pub fn apply_to_image(
    base: usize,
    dir: PathBuf,
    game_dir: Option<PathBuf>,
    custom: Option<(u32, u32)>,
) -> Result<Applied, String> {
    let _ = std::fs::create_dir_all(&dir);
    let _ = sys::DIR.set(dir.clone());
    if let Some(game) = game_dir
        && std::env::var_os("WINMAC_GAME_DIR").is_none()
    {
        unsafe {
            sys::SetEnvironmentVariableW(
                sys::wide("WINMAC_GAME_DIR").as_ptr(),
                sys::wide(&game.to_string_lossy()).as_ptr(),
            );
        }
    }
    let o = resolve_options(custom, options::options);
    let ui = patches::ui_size(&o);
    if !patches::wanted(&o) {
        return Ok(Applied { res: o.res, ui, patch_count: 0, ini: dir.join("uw-options.ini") });
    }
    let patch_count = patches::apply_sync(base, &o)?;
    Ok(Applied { res: o.res, ui, patch_count, ini: dir.join("uw-options.ini") })
}

#[cfg(test)]
mod tests {
    use super::{is_valid_res, options, parse_res, patches, resolve_options, ui_plane, ui_size};

    #[test]
    fn parses_16_10_and_ultrawide_sizes() {
        assert_eq!(parse_res("2560x1600"), Some((2560, 1600)));
        assert_eq!(parse_res(" 3024X1890 "), Some((3024, 1890)));
        assert_eq!(parse_res("3440x1440"), Some((3440, 1440)));
        assert_eq!(parse_res("1280x800"), Some((1280, 800)));
        assert_eq!(parse_res("320x200"), None);
        assert_eq!(parse_res("9999x1080"), None);
        assert!(is_valid_res(1920, 1200));
    }

    #[test]
    fn explicit_size_ignores_ini_options() {
        let mut called = false;
        let resolved = resolve_options(Some((2560, 1600)), || {
            called = true;
            options::Options { res: Some((3440, 1440)), ..Default::default() }
        });
        assert!(!called);
        assert!(!resolved.hosted);
        assert_eq!(resolved.res, Some((2560, 1600)));
        assert_eq!(resolved.hud_scale, None);
        assert_eq!(patches::ui_size(&resolved), Some((3840, 2400)));
        assert_eq!(ui_size((2560, 1600)), (3840, 2400));
        assert_eq!(ui_plane(2560, 1600), (3840, 2400));
    }

    #[test]
    fn ui_plane_matches_patches_for_macbook_16_10() {
        for res in [(1280, 800), (1440, 900), (1920, 1200), (2560, 1600), (3024, 1890), (3440, 1440)] {
            assert_eq!(ui_plane(res.0, res.1), ui_size(res), "for {res:?}");
        }
    }
}
