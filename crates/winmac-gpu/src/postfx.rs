//! Screen effects left out of the title's post-processing at the switches' request, after
//! earlier GPL-3.0-or-later projects (see NOTICE): `WINMAC_DEPTH_OF_FIELD=0`, `WINMAC_VIGNETTE=0`,
//! `WINMAC_DARK_EDGES=0` and `WINMAC_HEAT_HAZE=0`. Each effect is kept unless its switch is
//! `0` (or `off`, `false`, `no`). The translator patches only the programs of exactly the
//! shapes it looks for (`winmac_shader::emit::postfx_strips_for`): in the cache of the
//! supported build 13 vignette, 7 dark-edge (six composites and the local-exposure grid),
//! 12 depth of field and 6 heat haze programs. Those are translated under keys of their own
//! ([`key`]); every other program keeps its translation and its key.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use winmac_shader::emit::Strips;

/// Optional overrides set from `settings.ini` before shader translation starts.
/// Bits 0..=3: vignette, dark_edges, depth_of_field, heat_haze (1 = leave out).
/// Bit 7: overrides were published.
static SETTINGS_STRIPS: AtomicU8 = AtomicU8::new(0);

/// Publishes saved `settings.ini` post-processing strip preferences before
/// shader translation starts. Explicit `WINMAC_*` environment variables still
/// take precedence over saved preferences.
pub fn set_settings_strips(
    vignette_off: bool,
    dark_edges_off: bool,
    depth_of_field_off: bool,
    heat_haze_off: bool,
) {
    let bits = 0x80
        | u8::from(vignette_off)
        | (u8::from(dark_edges_off) << 1)
        | (u8::from(depth_of_field_off) << 2)
        | (u8::from(heat_haze_off) << 3);
    SETTINGS_STRIPS.store(bits, Ordering::Release);
}

/// Whether a switch's value asks for its effect to be left out.
fn left_out(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// The effects asked to be left out (`gradient` is the dark screen edges), read once.
pub(crate) fn asked() -> Strips {
    static ASKED: OnceLock<Strips> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let saved = SETTINGS_STRIPS.load(Ordering::Acquire);
        let has_saved = saved & 0x80 != 0;
        let off = |name: &str, bit: u8| match std::env::var(name).ok() {
            Some(v) if !v.trim().is_empty() => left_out(Some(&v)),
            _ => has_saved && (saved & (1 << bit) != 0),
        };
        let strips = Strips {
            vignette: off("WINMAC_VIGNETTE", 0),
            gradient: off("WINMAC_DARK_EDGES", 1),
            dof: off("WINMAC_DEPTH_OF_FIELD", 2),
            heat_haze: off("WINMAC_HEAT_HAZE", 3),
        };
        if strips.any() {
            tracing::info!(
                depth_of_field = !strips.dof,
                vignette = !strips.vignette,
                dark_edges = !strips.gradient,
                heat_haze = !strips.heat_haze,
                "screen effects: those off are left out of the programs that make them"
            );
        }
        strips
    })
}

/// Which of the effects asked to be left out ([`asked`]) change the program of `container`.
pub(crate) fn strips(container: &[u8]) -> Strips {
    let asked = asked();
    if !asked.any() {
        return Strips::default();
    }
    winmac_shader::emit::postfx_strips_for(container, asked)
}

/// The translation key of a program with `strips` left out, over the key `build` it has
/// otherwise: `build` itself without any, so the entries of every other program stay the
/// ones read.
pub(crate) fn key(build: &[u8; 32], strips: Strips) -> [u8; 32] {
    if !strips.any() {
        return *build;
    }
    let mut h = blake3::Hasher::new();
    h.update(build);
    h.update(b"postfx strips");
    h.update(&[
        u8::from(strips.vignette),
        u8::from(strips.gradient),
        u8::from(strips.dof),
        u8::from(strips.heat_haze),
    ]);
    *h.finalize().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::{Strips, key, left_out};

    #[test]
    fn only_an_off_value_leaves_an_effect_out() {
        for off in ["0", "off", "OFF", "false", "no", " 0 "] {
            assert!(left_out(Some(off)), "{off}");
        }
        for kept in [None, Some("1"), Some("on"), Some(""), Some("true"), Some("2")] {
            assert!(!left_out(kept), "{kept:?}");
        }
    }

    #[test]
    fn a_program_without_strips_keeps_its_key() {
        let none = Strips::default();
        assert_eq!(key(&[7; 32], none), [7; 32]);
        let keys = [
            key(&[7; 32], Strips { vignette: true, ..none }),
            key(&[7; 32], Strips { gradient: true, ..none }),
            key(&[7; 32], Strips { dof: true, ..none }),
            key(&[7; 32], Strips { heat_haze: true, ..none }),
            key(&[7; 32], Strips { vignette: true, gradient: true, dof: true, heat_haze: true }),
        ];
        for (n, k) in keys.iter().enumerate() {
            assert_ne!(*k, [7; 32]);
            assert!(keys[n + 1..].iter().all(|o| o != k));
        }
        assert_ne!(key(&[8; 32], Strips { vignette: true, ..none }), keys[0]);
    }
}
