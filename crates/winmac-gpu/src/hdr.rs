//! mac: native HDR10 output (`WINMAC_HDR=1`, native Metal only, off by default).
//!
//! With `WINMAC_HDR=1` and a screen that has extended dynamic range (EDR)
//! headroom, `XDisplayTryEnableHdrMode` answers enabled with the screen's
//! luminance (`[least, most, most over the whole screen]` in nits). The title
//! then renders its scene plane in HDR10 (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`,
//! BT.2020 in PQ) and its UI plane in sRGB. The bridge shows the scene plane's
//! PQ code values as they are on a `BGR10A2Unorm` layer tagged
//! `kCGColorSpaceITUR_2100_PQ`, and turns the SDR planes (the UI plane, the
//! FPS counter, panels) into PQ with diffuse white at the paper white.
//! Without the switch, or without headroom, nothing here runs and the title
//! renders SDR as before.
//!
//! Adapted from earlier GPL-3.0-or-later projects (see NOTICE).

/// `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`, the colour space of an HDR10 plane.
#[cfg(any(windows, test))]
const HDR10: u32 = 12;

/// What the title and the layer were told, decided once.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Hdr {
    nits: [f32; 3],
    paper_white: f32,
}

#[cfg(windows)]
fn decided() -> Option<Hdr> {
    static HDR: std::sync::OnceLock<Option<Hdr>> = std::sync::OnceLock::new();
    *HDR.get_or_init(|| {
        if !crate::switch::on("WINMAC_HDR") {
            return None;
        }
        if !crate::metal::on() {
            tracing::warn!("WINMAC_HDR: HDR10 output needs the native Metal backend (WINMAC_GPU=metal); staying SDR");
            return None;
        }
        let Some(d) = crate::metal::hdr_display() else {
            tracing::warn!("WINMAC_HDR: no Metal backend to ask the screen; staying SDR");
            return None;
        };
        if d.on == 0 {
            tracing::warn!(
                headroom_now = d.headroom_now,
                headroom_most = d.headroom_most,
                "WINMAC_HDR: no screen has extended dynamic range headroom over SDR white (more than 1.0); staying SDR"
            );
            return None;
        }
        let asked = std::env::var("WINMAC_HDR_MAX_NITS").ok();
        let nits = luminance(d.max_nits as f32, asked.as_deref());
        tracing::info!(
            headroom_now = d.headroom_now,
            headroom_most = d.headroom_most,
            screen_nits = d.max_nits,
            min_nits = nits[0],
            max_nits = nits[1],
            paper_white = d.paper_white,
            "WINMAC_HDR: HDR10 output on (BT.2020 PQ layer); the title is told these nits"
        );
        Some(Hdr { nits, paper_white: d.paper_white as f32 })
    })
}

/// The luminance the title maps its picture to, in nits: least, most, and most
/// over the whole screen. `None` for SDR. Decided once, so the title's
/// `XDisplayTryEnableHdrMode` and the Metal layer always agree.
pub fn display_info() -> Option<[f32; 3]> {
    #[cfg(windows)]
    {
        decided().map(|h| h.nits)
    }
    #[cfg(not(windows))]
    None
}

/// Diffuse white of SDR pictures on the HDR10 layer, in nits (`WINMAC_HDR_PAPER_WHITE`,
/// 80 to 500, 203 unless set); `None` for SDR. The photo mode's PNG maps PQ back with it.
pub fn paper_white() -> Option<f32> {
    #[cfg(windows)]
    {
        decided().map(|h| h.paper_white)
    }
    #[cfg(not(windows))]
    None
}

/// macOS reports no separate full-screen ceiling, so the title is given the
/// peak for both most and most over the whole screen. `WINMAC_HDR_MAX_NITS`
/// replaces the peak, held to 200 to 10000 nits (what HDR10 can carry).
#[cfg(any(windows, test))]
fn luminance(display: f32, asked: Option<&str>) -> [f32; 3] {
    let max = asked
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|n| n.is_finite())
        .map_or(display, |n| n.clamp(200.0, 10_000.0));
    [0.001, max, max]
}

/// Which presented plane carries the HDR10 scene: the one in colour space 12.
/// With HDR on the title may hand its UI plane first, so neither order nor size
/// tells the scene plane.
#[cfg(any(windows, test))]
pub(crate) fn scene_plane(colour_spaces: &[u32]) -> Option<usize> {
    colour_spaces.iter().position(|&c| c == HDR10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_scene_is_the_plane_in_colour_space_12_wherever_it_is() {
        assert_eq!(scene_plane(&[0, HDR10]), Some(1));
        assert_eq!(scene_plane(&[HDR10, 0]), Some(0));
        assert_eq!(scene_plane(&[0, 0]), None);
        assert_eq!(scene_plane(&[]), None);
    }

    #[test]
    fn hdr_asked_peak_is_held_to_what_hdr10_carries() {
        assert_eq!(luminance(1000.0, None), [0.001, 1000.0, 1000.0]);
        assert_eq!(luminance(1000.0, Some("600"))[1], 600.0);
        assert_eq!(luminance(1000.0, Some(" 600 "))[2], 600.0);
        assert_eq!(luminance(1000.0, Some("5"))[1], 200.0);
        assert_eq!(luminance(1000.0, Some("99999"))[1], 10_000.0);
        assert_eq!(luminance(1000.0, Some("bright"))[1], 1000.0);
        assert_eq!(luminance(1000.0, Some("NaN"))[1], 1000.0);
        assert_eq!(luminance(1000.0, Some("inf"))[1], 1000.0);
    }

    #[test]
    fn hdr_is_off_without_windows_or_the_switch() {
        // The host build has no bridge: never HDR.
        #[cfg(not(windows))]
        {
            assert_eq!(display_info(), None);
            assert_eq!(paper_white(), None);
        }
    }
}
