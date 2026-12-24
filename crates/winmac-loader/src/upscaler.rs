//! Opt-in upscaler routing (`WINMAC_UPSCALER`) and flexible render scale
//! (`WINMAC_RENDER_SCALE`, `WINMAC_RENDER_SIZE`). Off unless set.
//!
//! Every change is an in-place x86-64 guest code patch applied before any title
//! thread starts, with no host-callable detours, so the same mechanism works
//! identically under Rosetta (`x86_64`) and native ARM64/ARM64EC Wine.
//!
//! - `WINMAC_UPSCALER=fsr|metalfx|ffx|fidelityfx|own|title` (numeric aliases
//!   `7|6`): forces both copies of the title's upscaler picker (`picker` and
//!   `picker_copy`) to return type `6` (title's own upscaler) or type `7`
//!   (FidelityFX, allowing Series X profiles to route through host MetalFX or
//!   FidelityFX).
//! - `WINMAC_RENDER_SCALE=<0.2..2.0>` / `WINMAC_RENDER_SIZE=<w>x<h>`: patches
//!   the render scale constant on both the title's own upscaler (`own_scale`,
//!   `own_scale_max`, and `own_scale_clamp` when `scale > 1.0`) and the
//!   FidelityFX render-size selector (`ffx_scale`, when `scale <= 1.0`).
//!
//! Site offsets and expected pre-patch bytes come from the title profile's
//! `[upscaler]` (`winmac_game::profile::Upscaler`), else from [`built_in`].
//! Every site is compared byte-for-byte before any page is made writable.

/// Switch selecting the title's upscaler (`own`/`title`/`6`, `fsr`/`metalfx`/`ffx`/`fidelityfx`/`7`).
pub const UPSCALER_SWITCH: &str = "WINMAC_UPSCALER";
/// Switch setting an explicit render scale multiplier (`0.2` to `2.0`).
pub const RENDER_SCALE_SWITCH: &str = "WINMAC_RENDER_SCALE";
/// Switch setting an explicit render resolution (`<w>x<h>`); requires `WINMAC_OUTPUT`
/// and takes precedence over `WINMAC_RENDER_SCALE`.
pub const RENDER_SIZE_SWITCH: &str = "WINMAC_RENDER_SIZE";

/// Minimum supported render scale (matches the title's lower clamp).
pub const MIN_SCALE: f32 = 0.2;
/// Maximum supported render scale.
pub const MAX_SCALE: f32 = 2.0;
/// Largest render dimensions permitted by a render scale override.
pub const MAX_RENDER: (u32, u32) = (3840, 2160);
/// Largest internal render dimensions that fit in the Series X FidelityFX
/// render-target pool (`0x2c600000`, 710 MiB; exact 16:9 1440p, even and
/// 16-aligned). Larger internal dimensions under Series X type `7`
/// (`metalfx`/`fsr`/`ffx`) risk exceeding the pool cap and asserting during
/// init.
pub const MAX_SERIES_X_FFX_RENDER: (u32, u32) = (2560, 1440);
/// Default output size on Series X when `WINMAC_OUTPUT` is unset.
pub const DEFAULT_SERIES_X_OUTPUT: (u32, u32) = (3840, 2160);
/// Default output size on Series S when `WINMAC_OUTPUT` is unset.
pub const DEFAULT_SERIES_S_OUTPUT: (u32, u32) = (1920, 1080);

/// A site to patch: image RVA, expected original bytes, and replacement bytes
/// (`new.len() <= old.len()`).
pub type Site = (u32, Vec<u8>, Vec<u8>);

/// The image offsets and pre-patch bytes for upscaler routing and render scale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub picker: (u32, Vec<u8>),
    pub picker_copy: (u32, Vec<u8>),
    pub own_scale: (u32, Vec<u8>),
    pub own_scale_max: (u32, Vec<u8>),
    pub own_scale_clamp: (u32, Vec<u8>),
    pub ffx_scale: (u32, Vec<u8>),
}

/// Built-in table for the supported title build, overridden by `[upscaler]`
/// in a title profile when present.
pub fn built_in() -> Table {
    Table {
        picker: (
            0x007e_93f0,
            vec![
                0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0x6d, 0xf0, 0x3a, 0x07, 0x00, 0x75, 0x09, 0x83, 0x3d, 0x68,
                0xf0, 0x3a, 0x07, 0x00, 0x74, 0x28, 0xe8, 0x35, 0xbd, 0x88, 0xff, 0x8a, 0x0d, 0x5b, 0xf0, 0x3a,
                0x07, 0x80, 0xe1, 0x40, 0x80, 0xf9, 0x01, 0xb9, 0x07, 0x00, 0x00, 0x00, 0x83, 0xd9, 0x00, 0x84,
                0xc0, 0xb8, 0x06, 0x00, 0x00, 0x00, 0x0f, 0x45, 0xc1, 0x48, 0x83, 0xc4, 0x28, 0xc3,
            ],
        ),
        picker_copy: (0x0540_0190, vec![0x48, 0x83, 0xec, 0x28, 0x48, 0x8b]),
        own_scale: (0x028f_1e78, vec![0xc7, 0x81, 0x90, 0x00, 0x00, 0x00, 0xab, 0xaa, 0x2a, 0x3f]),
        own_scale_max: (0x028f_1e87, vec![0xc5, 0xfa, 0x5f, 0x86, 0x90, 0x00, 0x00, 0x00]),
        own_scale_clamp: (0x007e_9459, vec![0xc5, 0xf2, 0x5d, 0xc8]),
        ffx_scale: (
            0x028e_f6a4,
            vec![
                0x84, 0xc0, 0x75, 0x0a, 0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08, 0xc5, 0xfa,
                0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03,
            ],
        ),
    }
}

/// Validates the two upscaler picker sites.
pub fn fits_upscaler(table: &Table) -> Result<(), &'static str> {
    if table.picker.1.len() < 6 || table.picker.1[..4] != [0x48, 0x83, 0xec, 0x28] {
        return Err("the upscaler picker does not start with `sub rsp, 0x28`");
    }
    if table.picker_copy.1.len() < 6 || table.picker_copy.1[..4] != [0x48, 0x83, 0xec, 0x28] {
        return Err("the per-frame upscaler picker does not start with `sub rsp, 0x28`");
    }
    Ok(())
}

/// Validates the render-scale sites for both upscaler paths.
pub fn fits_render_scale(table: &Table) -> Result<(), &'static str> {
    let s = &table.own_scale.1;
    if !(s.len() == 10 && s[0..2] == [0xc7, 0x81]) {
        return Err("own_scale is not `mov dword [rcx + disp32], imm32`");
    }
    let m = &table.own_scale_max.1;
    if !(m.len() == 8 && m[0..3] == [0xc5, 0xfa, 0x5f]) {
        return Err("own_scale_max is not `vmaxss xmm0, xmm0, [reg + disp32]`");
    }
    if table.own_scale_clamp.1 != [0xc5, 0xf2, 0x5d, 0xc8] {
        return Err("own_scale_clamp is not `vminss xmm1, xmm1, xmm0`");
    }
    let f = &table.ffx_scale.1;
    if !(f.len() == 22
        && f[0..4] == [0x84, 0xc0, 0x75, 0x0a]
        && f[4..8] == [0xc5, 0xfa, 0x10, 0x05]
        && f[12..18] == [0xeb, 0x08, 0xc5, 0xfa, 0x10, 0x05])
    {
        return Err("ffx_scale is not the expected 22-byte console-select sequence");
    }
    Ok(())
}

/// Validates every site in `table`.
pub fn fits(table: &Table) -> Result<(), &'static str> {
    fits_upscaler(table)?;
    fits_render_scale(table)
}

/// Render dimensions produced for `output` at `scale` (truncated in `f32`,
/// matching the title's own calculation).
pub fn render_size(output: (u32, u32), scale: f32) -> (u32, u32) {
    ((output.0 as f32 * scale) as u32, (output.1 as f32 * scale) as u32)
}

fn within_max_render(output: (u32, u32), scale: f32) -> bool {
    let (w, h) = render_size(output, scale);
    w <= MAX_RENDER.0 && h <= MAX_RENDER.1
}

/// Parses `WINMAC_UPSCALER`: `own`/`title` (`6`, title's own) or
/// `fsr`/`ffx`/`fidelityfx`/`metalfx` (`7`, FidelityFX / MetalFX).
pub fn wanted_upscaler(value: &str) -> Result<u32, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "6" | "own" | "title" => Ok(6),
        "7" | "fsr" | "ffx" | "fidelityfx" | "metalfx" => Ok(7),
        _ => Err(format!(
            "{UPSCALER_SWITCH}={value}: expected own/title (6) or fsr/ffx/fidelityfx/metalfx (7)"
        )),
    }
}

/// Parses a render scale multiplier in `MIN_SCALE..=MAX_SCALE`.
pub fn parse_render_scale(spec: &str) -> Option<f32> {
    spec.trim()
        .parse::<f32>()
        .ok()
        .filter(|s| s.is_finite() && (MIN_SCALE..=MAX_SCALE).contains(s))
}

/// Parses `<w>x<h>` relative to `output`, returning a scale whose
/// [`render_size`] matches `<w>x<h>` exactly within `MIN_SCALE..=MAX_SCALE`
/// and `MAX_RENDER`.
pub fn parse_render_size(spec: &str, output: (u32, u32)) -> Option<f32> {
    if output.0 == 0 || output.1 == 0 {
        return None;
    }
    let (w, h) = spec.trim().split_once(['x', 'X'])?;
    let size = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    if size.0 > MAX_RENDER.0 || size.1 > MAX_RENDER.1 {
        return None;
    }
    let first = size.0 as f32 / output.0 as f32;
    [first, first.next_up()]
        .into_iter()
        .find(|&s| render_size(output, s) == size)
        .filter(|&s| (MIN_SCALE..=MAX_SCALE).contains(&s) && within_max_render(output, s))
}

/// Nudges a float render scale downward by at most a few pixels when needed
/// so both truncated width and height are even (required by FSR 4 / Winograd
/// and half-resolution passes). Scales that already yield even dimensions
/// are returned unchanged.
pub fn align_even_scale(output: (u32, u32), scale: f32) -> f32 {
    if output.0 == 0 || output.1 == 0 {
        return scale;
    }
    let (rw, rh) = render_size(output, scale);
    if rw % 2 == 0 && rh % 2 == 0 {
        return scale;
    }
    let start_w = rw & !1;
    for step in 0..16u32 {
        let Some(cand_w) = start_w.checked_sub(step * 2) else { break };
        if cand_w < 2 {
            break;
        }
        let base = cand_w as f32 / output.0 as f32;
        for s in [base, base.next_up()] {
            if !(MIN_SCALE..=MAX_SCALE).contains(&s) {
                continue;
            }
            let (cw, ch) = render_size(output, s);
            if cw == cand_w && cw <= rw && ch <= rh && ch % 2 == 0 {
                return s;
            }
        }
    }
    scale
}

/// Resolves `WINMAC_RENDER_SIZE` and `WINMAC_RENDER_SCALE` into `(scale, render_size)`.
/// Returns `None` when neither switch is set.
pub fn wanted_render_scale(
    size_spec: Option<&str>,
    scale_spec: Option<&str>,
    output: Option<(u32, u32)>,
    series_s: bool,
) -> Option<Result<(f32, (u32, u32)), String>> {
    match (size_spec, scale_spec) {
        (Some(spec), _) => {
            let Some(out) = output else {
                return Some(Err(format!(
                    "{RENDER_SIZE_SWITCH}={spec}: requires WINMAC_OUTPUT (scale is computed relative to output)"
                )));
            };
            match parse_render_size(spec, out) {
                Some(scale) => Some(Ok((scale, render_size(out, scale)))),
                None => Some(Err(format!(
                    "{RENDER_SIZE_SWITCH}={spec}: expected <w>x<h> matching {}x{} aspect ratio at {MIN_SCALE}..={MAX_SCALE}, at most {}x{}",
                    out.0, out.1, MAX_RENDER.0, MAX_RENDER.1
                ))),
            }
        }
        (None, Some(spec)) => {
            let eff_out = output.unwrap_or(if series_s {
                DEFAULT_SERIES_S_OUTPUT
            } else {
                DEFAULT_SERIES_X_OUTPUT
            });
            match parse_render_scale(spec).filter(|&s| within_max_render(eff_out, s)) {
                Some(scale) => {
                    let scale = align_even_scale(eff_out, scale);
                    Some(Ok((scale, render_size(eff_out, scale))))
                }
                None => Some(Err(format!(
                    "{RENDER_SCALE_SWITCH}={spec}: expected {MIN_SCALE}..={MAX_SCALE} with render size at most {}x{} for output {}x{}",
                    MAX_RENDER.0, MAX_RENDER.1, eff_out.0, eff_out.1
                ))),
            }
        }
        (None, None) => None,
    }
}

/// Clamps `scale` for Series X FidelityFX (type `7`) so the resulting internal
/// render dimensions stay within [`MAX_SERIES_X_FFX_RENDER`] and are even.
/// Returns `(effective_scale, render_size, was_clamped)`.
pub fn clamp_series_x_ffx_scale(scale: f32, output: Option<(u32, u32)>) -> (f32, (u32, u32), bool) {
    let out = output.unwrap_or(DEFAULT_SERIES_X_OUTPUT);
    let (rw, rh) = render_size(out, scale);
    if rw <= MAX_SERIES_X_FFX_RENDER.0 && rh <= MAX_SERIES_X_FFX_RENDER.1 {
        let aligned = align_even_scale(out, scale);
        return (aligned, render_size(out, aligned), false);
    }
    let mut clamped = (MAX_SERIES_X_FFX_RENDER.0 as f32 / out.0 as f32)
        .min(MAX_SERIES_X_FFX_RENDER.1 as f32 / out.1 as f32)
        .clamp(MIN_SCALE, 1.0);
    while {
        let (cw, ch) = render_size(out, clamped);
        cw > MAX_SERIES_X_FFX_RENDER.0 || ch > MAX_SERIES_X_FFX_RENDER.1
    } {
        let next = clamped.next_down();
        if next < MIN_SCALE {
            break;
        }
        clamped = next;
    }
    let clamped = align_even_scale(out, clamped);
    (clamped, render_size(out, clamped), true)
}

/// Default FidelityFX render scale on Series X when `WINMAC_UPSCALER` forces
/// type `7` (`metalfx`/`fsr`/`ffx`/`fidelityfx`) and neither
/// `WINMAC_RENDER_SCALE` nor `WINMAC_RENDER_SIZE` is set.
///
/// Without a scale override, the title's Series X FidelityFX branch leaves
/// render scale at `1.0` (`3840x2160 -> 3840x2160`), which asserts during
/// init. Maps `WINMAC_UPSCALER_MODE` (`quality` -> `0.67`, `balanced` ->
/// `0.58`, `performance` -> `0.50`, or `<44..=99>%`), clamping to
/// [`MAX_SERIES_X_FFX_RENDER`] and defaulting to `0.67` when unset or
/// unrecognized.
pub fn series_x_ffx_default_scale(mode_spec: Option<&str>, output: Option<(u32, u32)>) -> (f32, (u32, u32)) {
    let lower = mode_spec.map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let scale = match lower.as_str() {
        "" | "quality" => 0.67,
        "balanced" => 0.58,
        "performance" => 0.50,
        other => other
            .strip_suffix('%')
            .and_then(|n| n.trim().parse::<u32>().ok())
            .filter(|&p| (44..=99).contains(&p))
            .map(|p| p as f32 / 100.0)
            .unwrap_or(0.67),
    };
    let (clamped, dims, capped) = clamp_series_x_ffx_scale(scale, output);
    // Rounded from the scale asked for, not from the even size it was already nudged down to.
    whole_tiles(output.unwrap_or(DEFAULT_SERIES_X_OUTPUT), if capped { clamped } else { scale }, clamped, dims)
}

/// Whether a render height fills whole rows of 64-pixel blocks. The two sizes at 2304x1440 known to go wrong do:
/// 1536x960 (Quality: skin next to hair black for a frame, 2 to 8% of frames) and 1332x832 (coloured blobs on water);
/// 1344x840, 1328x830, 1280x800 and 1728x972 do not and were fine (Apple family 10, M5 Pro). Why is not known.
fn whole_blocks(height: u32) -> bool {
    height % 64 == 0
}

/// The Series X profile's own choice of render size (a mode or a percentage), moved to the nearest width that is
/// a multiple of 16 with an even height: the title's 16-pixel grid, which the Series S path already rounds to
/// (`scaled_side`, `apps/winmac`). At 2304x1440 Balanced the size was 1332x832, and the water's reflection passes
/// left coloured blobs along the right edge of the screen (Apple family 10, M5 Pro, with `WINMAC_WATER_FIX` on):
/// the same scene at 1280x800, 1328x830 and 1344x840 had none. Other families are not measured. A size that is
/// already so, and one past [`MAX_SERIES_X_FFX_RENDER`], is left alone; an explicit `WINMAC_RENDER_SCALE` or
/// `WINMAC_RENDER_SIZE` does not pass through here.
///
/// A height that is a multiple of 64 is passed over as well ([`whole_blocks`]).
fn whole_tiles(output: (u32, u32), asked: f32, scale: f32, dims: (u32, u32)) -> (f32, (u32, u32)) {
    if output.0 == 0 || (dims.0 % 16 == 0 && dims.1 % 2 == 0 && !whole_blocks(dims.1)) {
        return (scale, dims);
    }
    let target = output.0 as f32 * asked;
    let below = (target as u32) / 16 * 16;
    let mut widths: Vec<u32> = (0..8u32).flat_map(|d| [below.saturating_sub(16 * d), below + 16 * (d + 1)]).collect();
    widths.sort_by(|a, b| (*a as f32 - target).abs().total_cmp(&(*b as f32 - target).abs()));
    for w in widths.into_iter().filter(|&w| w >= 16 && w <= MAX_SERIES_X_FFX_RENDER.0.min(output.0)) {
        let mut s = w as f32 / output.0 as f32;
        for _ in 0..4 {
            let (cw, ch) = render_size(output, s);
            if cw == w && ch % 2 == 0 && !whole_blocks(ch) && ch <= MAX_SERIES_X_FFX_RENDER.1 && (MIN_SCALE..=1.0).contains(&s) {
                return (s, (cw, ch));
            }
            s = s.next_up();
        }
    }
    (scale, dims)
}

/// `table` for an image the ultrawide and 16:10 patches (`winmac-ultrawide`)
/// are in. At any output but 1920x1080 they turn the picker's `cmovne eax, ecx`
/// into `nop`s, so that it always answers type `6`.
pub fn over_ultrawide(mut table: Table) -> Table {
    const CMOV: std::ops::Range<usize> = 0x36..0x39;
    if table.picker.1.get(CMOV).is_some_and(|code| code == [0x0f, 0x45, 0xc1]) {
        table.picker.1[CMOV].fill(0x90);
    }
    table
}

/// `mov eax, kind ; ret` (6 bytes).
fn picker_code(kind: u32) -> Vec<u8> {
    let mut c = Vec::with_capacity(6);
    c.push(0xb8);
    c.extend(kind.to_le_bytes());
    c.push(0xc3);
    c
}

/// Replaces the `f32` immediate in `mov dword [rcx+disp32], imm32`.
fn own_scale_code(old: &[u8], scale: f32) -> Vec<u8> {
    let mut c = old[..6].to_vec();
    c.extend(scale.to_bits().to_le_bytes());
    c
}

/// Turns `vmaxss xmm0, xmm0, [reg+disp32]` into `vmovss xmm0, [reg+disp32]`.
fn own_scale_max_code(old: &[u8]) -> Vec<u8> {
    let mut c = old.to_vec();
    c[2] = 0x10;
    c
}

/// Turns `vminss xmm1, xmm1, xmm0` into `vmovaps xmm1, xmm0` (lifts 1.0 cap).
fn own_scale_clamp_code() -> Vec<u8> {
    vec![0xc5, 0xf8, 0x28, 0xc8]
}

/// Loads `scale` into `xmm0` and jumps to the end of the 22-byte select block:
/// `mov eax, scale_bits ; vmovd xmm0, eax ; jmp +11 ; int3*11`.
fn ffx_scale_code(len: usize, scale: f32) -> Vec<u8> {
    let mut c = Vec::with_capacity(len);
    c.push(0xb8);
    c.extend(scale.to_bits().to_le_bytes());
    c.extend([0xc5, 0xf9, 0x6e, 0xc0]); // vmovd xmm0, eax
    let rest = len - (c.len() + 2);
    c.extend([0xeb, rest as u8]);
    c.resize(len, 0xcc);
    c
}

/// Builds the two sites for forcing the upscaler picker to `kind` (`6` or `7`).
pub fn upscaler_sites(table: &Table, kind: u32) -> Result<Vec<Site>, &'static str> {
    fits_upscaler(table)?;
    if !matches!(kind, 6 | 7) {
        return Err("upscaler kind must be 6 or 7");
    }
    let code = picker_code(kind);
    Ok(vec![
        (table.picker.0, table.picker.1.clone(), code.clone()),
        (table.picker_copy.0, table.picker_copy.1.clone(), code),
    ])
}

/// Builds the render-scale sites for `scale` (`MIN_SCALE..=MAX_SCALE`).
pub fn render_scale_sites(table: &Table, scale: f32) -> Result<Vec<Site>, &'static str> {
    fits_render_scale(table)?;
    if !(scale.is_finite() && (MIN_SCALE..=MAX_SCALE).contains(&scale)) {
        return Err("render scale out of range");
    }
    let mut out = vec![
        (
            table.own_scale.0,
            table.own_scale.1.clone(),
            own_scale_code(&table.own_scale.1, scale),
        ),
        (
            table.own_scale_max.0,
            table.own_scale_max.1.clone(),
            own_scale_max_code(&table.own_scale_max.1),
        ),
    ];
    if scale > 1.0 {
        out.push((
            table.own_scale_clamp.0,
            table.own_scale_clamp.1.clone(),
            own_scale_clamp_code(),
        ));
    } else {
        out.push((
            table.ffx_scale.0,
            table.ffx_scale.1.clone(),
            ffx_scale_code(table.ffx_scale.1.len(), scale),
        ));
    }
    Ok(out)
}

#[cfg(windows)]
fn apply_sites(base: u64, sites: &[Site]) -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let at = |rva: u32| (base + u64::from(rva)) as *mut u8;
    for (rva, old, new) in sites {
        if new.len() > old.len() {
            return Err(format!("replacement at {rva:#x} is longer than the bytes compared"));
        }
        // SAFETY: the image is mapped and the sites are in its code, checked
        // before any page is made writable.
        let now = unsafe { std::slice::from_raw_parts(at(*rva), old.len()) };
        if now != &old[..] {
            return Err(format!("not the build the profile names (the bytes at {rva:#x} differ)"));
        }
    }
    let mut prot = vec![0u32; sites.len()];
    for (i, (rva, _, new)) in sites.iter().enumerate() {
        // SAFETY: title code inside the mapped image; only protection changes.
        if unsafe { VirtualProtect(at(*rva) as *const _, new.len(), PAGE_EXECUTE_READWRITE, &mut prot[i]) } == 0 {
            for j in (0..i).rev() {
                // SAFETY: restore protection in reverse order.
                unsafe { VirtualProtect(at(sites[j].0) as *const _, sites[j].2.len(), prot[j], &mut prot[j]) };
            }
            return Err("the title's code could not be made writable".into());
        }
    }
    // SAFETY: all sites are writable and no title thread runs yet.
    unsafe {
        for (rva, _, new) in sites {
            std::ptr::copy_nonoverlapping(new.as_ptr(), at(*rva), new.len());
        }
        for (i, (rva, _, new)) in sites.iter().enumerate().rev() {
            VirtualProtect(at(*rva) as *const _, new.len(), prot[i], &mut prot[i]);
        }
        FlushInstructionCache(GetCurrentProcess(), std::ptr::null(), 0);
    }
    Ok(())
}

/// Patches both upscaler picker sites in the image mapped at `base` to return
/// `kind` (`6` or `7`), atomically, before any title thread starts.
#[cfg(windows)]
pub fn patch_upscaler(base: u64, kind: u32, table: &Table) -> Result<(), String> {
    let sites = upscaler_sites(table, kind)?;
    apply_sites(base, &sites)
}

/// Patches the render-scale sites in the image mapped at `base` to `scale`,
/// atomically, before any title thread starts.
#[cfg(windows)]
pub fn patch_render_scale(base: u64, scale: f32, table: &Table) -> Result<(), String> {
    let sites = render_scale_sites(table, scale)?;
    apply_sites(base, &sites)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_table_fits() {
        assert_eq!(fits(&built_in()), Ok(()));
    }

    #[test]
    fn over_ultrawide_expects_the_picker_those_patches_leave() {
        let (before, after) = (built_in(), over_ultrawide(built_in()));
        assert_eq!(before.picker.0 + 0x36, 0x007e_9426);
        assert_eq!(after.picker.1[0x36..0x39], [0x90; 3]);
        assert_eq!(after.picker.1[..0x36], before.picker.1[..0x36]);
        assert_eq!(after.picker.1[0x39..], before.picker.1[0x39..]);
        assert_eq!(after.picker_copy, before.picker_copy);
        assert_eq!(fits(&after), Ok(()));
        // A profile's shorter picker has no such place.
        let mut short = built_in();
        short.picker.1.truncate(6);
        assert_eq!(over_ultrawide(short.clone()), short);
    }

    #[test]
    fn upscaler_sites_encodes_mov_eax_kind_ret() {
        let t = built_in();
        for kind in [6u32, 7] {
            let s = upscaler_sites(&t, kind).unwrap();
            assert_eq!(s.len(), 2);
            let want = [0xb8, kind as u8, 0, 0, 0, 0xc3];
            assert_eq!(s[0].0, 0x007e_93f0);
            assert_eq!(s[0].2, want);
            assert_eq!(s[1].0, 0x0540_0190);
            assert_eq!(s[1].2, want);
            assert!(s[0].2.len() <= s[0].1.len());
            assert_eq!(s[1].2.len(), s[1].1.len());
        }
        assert!(upscaler_sites(&t, 5).is_err());
        assert!(upscaler_sites(&t, 8).is_err());
    }

    #[test]
    fn render_scale_sites_below_and_above_one() {
        let t = built_in();
        for scale in [0.5f32, 0.625, 1.0] {
            let s = render_scale_sites(&t, scale).unwrap();
            assert_eq!(s.len(), 3);
            assert_eq!(s[0].0, 0x028f_1e78);
            assert_eq!(&s[0].2[..6], &t.own_scale.1[..6]);
            assert_eq!(&s[0].2[6..10], &scale.to_bits().to_le_bytes());
            assert_eq!(s[1].0, 0x028f_1e87);
            assert_eq!(s[1].2[2], 0x10);
            assert_eq!(s[2].0, 0x028e_f6a4);
            assert_eq!(s[2].2.len(), 22);
            assert_eq!(s[2].2[0], 0xb8);
            assert_eq!(&s[2].2[1..5], &scale.to_bits().to_le_bytes());
            assert_eq!(&s[2].2[5..11], &[0xc5, 0xf9, 0x6e, 0xc0, 0xeb, 0x0b]);
            assert!(s[2].2[11..].iter().all(|&b| b == 0xcc));
        }

        let s = render_scale_sites(&t, 1.5).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s[2].0, 0x007e_9459);
        assert_eq!(s[2].2, [0xc5, 0xf8, 0x28, 0xc8]);
    }

    #[test]
    fn parse_render_scale_and_size() {
        assert_eq!(wanted_upscaler("6"), Ok(6));
        assert_eq!(wanted_upscaler(" 7 "), Ok(7));
        assert_eq!(wanted_upscaler("own"), Ok(6));
        assert_eq!(wanted_upscaler("TITLE"), Ok(6));
        assert_eq!(wanted_upscaler("fsr"), Ok(7));
        assert_eq!(wanted_upscaler("FFX"), Ok(7));
        assert_eq!(wanted_upscaler("FidelityFX"), Ok(7));
        assert_eq!(wanted_upscaler("metalfx"), Ok(7));
        assert!(wanted_upscaler("5").is_err());
        assert!(wanted_upscaler("dlss").is_err());
        assert!(wanted_upscaler("").is_err());

        let s1440 = parse_render_size("1600x900", (2560, 1440)).unwrap();
        assert_eq!(s1440, 0.625);
        assert_eq!(render_size((2560, 1440), s1440), (1600, 900));

        let s4k = parse_render_size("1920X1080", (3840, 2160)).unwrap();
        assert_eq!(s4k, 0.5);
        assert_eq!(render_size((3840, 2160), s4k), (1920, 1080));

        // 1280/1920 = 2/3 can truncate 1 short without next_up.
        let s1080 = parse_render_size("1280x720", (1920, 1080)).unwrap();
        assert_eq!(render_size((1920, 1080), s1080), (1280, 720));

        // Aspect mismatch and out-of-range rejected.
        assert_eq!(parse_render_size("1600x800", (2560, 1440)), None);
        assert_eq!(parse_render_size("5120x2880", (2560, 1440)), None);
        assert_eq!(parse_render_scale("0.19"), None);
        assert_eq!(parse_render_scale("2.01"), None);
        assert_eq!(parse_render_scale("NaN"), None);

        // WINMAC_RENDER_SIZE requires WINMAC_OUTPUT and wins over WINMAC_RENDER_SCALE.
        assert!(wanted_render_scale(Some("1600x900"), None, None, false).unwrap().is_err());
        let (scale, dims) = wanted_render_scale(Some("1600x900"), Some("0.5"), Some((2560, 1440)), false)
            .unwrap()
            .unwrap();
        assert_eq!((scale, dims), (0.625, (1600, 900)));

        // WINMAC_RENDER_SCALE without WINMAC_OUTPUT uses console default output.
        let (scale, dims) = wanted_render_scale(None, Some("0.5"), None, false).unwrap().unwrap();
        assert_eq!((scale, dims), (0.5, (1920, 1080)));
        assert!(wanted_render_scale(None, Some("1.5"), None, false).unwrap().is_err());
        let (scale, dims) = wanted_render_scale(None, Some("1.5"), None, true).unwrap().unwrap();
        assert_eq!((scale, dims), (1.5, (2880, 1620)));
    }

    #[test]
    fn series_x_ffx_default_scale_maps_upscaler_mode() {
        let (_, d_none) = series_x_ffx_default_scale(None, None);
        assert_eq!(d_none, (2560, 1440));
        let (_, d_qual) = series_x_ffx_default_scale(Some("quality"), None);
        assert_eq!(d_qual, (2560, 1440));
        let (_, (bw, bh)) = series_x_ffx_default_scale(Some("BALANCED"), None);
        assert_eq!((bw % 2, bh % 2), (0, 0));
        assert!(bw <= 2240 && bh <= 1260);
        assert_eq!(series_x_ffx_default_scale(Some("performance"), None), (0.50, (1920, 1080)));
        let (_, (w62, h62)) = series_x_ffx_default_scale(Some("62%"), Some((2560, 1440)));
        assert_eq!((w62 % 2, h62 % 2), (0, 0));
        assert_eq!(series_x_ffx_default_scale(Some("invalid"), None).1, (2560, 1440));
        assert_eq!(series_x_ffx_default_scale(Some("100%"), None).1, (2560, 1440));
        let (_, (w75_4k, h75_4k)) = series_x_ffx_default_scale(Some("75%"), None);
        assert_eq!((w75_4k, h75_4k), (2560, 1440));
        assert_eq!(series_x_ffx_default_scale(Some("75%"), Some((2560, 1440))), (0.75, (1920, 1080)));

        // 1080p Series X modes must not yield odd render dimensions (e.g. 1286x723 or 1113x626).
        let (_, (qw, qh)) = series_x_ffx_default_scale(Some("quality"), Some((1920, 1080)));
        assert_eq!((qw, qh), (1280, 720));
        let (_, (rw58, rh58)) = wanted_render_scale(None, Some("0.58"), Some((1920, 1080)), false).unwrap().unwrap();
        assert_eq!((rw58, rh58), (1110, 624));
        // Already-even scales stay exact.
        let (s625, d625) = wanted_render_scale(None, Some("0.625"), Some((2560, 1440)), false).unwrap().unwrap();
        assert_eq!((s625, d625), (0.625, (1600, 900)));
    }

    #[test]
    fn series_x_modes_render_sixteen_wide() {
        let at = |mode: &str, out| {
            let (scale, dims) = series_x_ffx_default_scale(Some(mode), Some(out));
            assert_eq!(render_size(out, scale), dims);
            dims
        };
        assert_eq!(at("balanced", (2304, 1440)), (1344, 840));
        // Not 1536x960: 960 is fifteen rows of 64.
        assert_eq!(at("quality", (2304, 1440)), (1552, 970));
        assert_eq!(at("quality", (2560, 1440)), (1728, 972));
        assert_eq!(at("quality", (1920, 1080)), (1280, 720));
        assert_eq!(at("44%", (2304, 1440)), (1008, 630));
        assert_eq!(series_x_ffx_default_scale(Some("43%"), Some((2304, 1440))), series_x_ffx_default_scale(Some("quality"), Some((2304, 1440))));
        assert_eq!(at("balanced", (2560, 1440)), (1472, 828));
        assert_eq!(at("balanced", (1728, 1080)), (1008, 630));
        assert_eq!(at("balanced", (1920, 1080)), (1120, 630));
        for out in [(1920, 1080), (1728, 1080), (2304, 1440), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for mode in ["quality", "balanced", "performance", "44%", "47%", "50%", "55%", "62%", "71%", "88%", "99%"] {
                let (w, h) = at(mode, out);
                assert_eq!((w % 16, h % 2), (0, 0), "{mode} at {out:?} gave {w}x{h}");
                assert_ne!(h % 64, 0, "{mode} at {out:?} gave {w}x{h}");
                assert!(w <= 2560 && h <= 1440);
            }
        }
    }

    #[test]
    fn clamp_series_x_ffx_scale_caps_4k_above_pool_limit() {
        let (_, (q_w, q_h), q_clamped) = clamp_series_x_ffx_scale(0.67, None);
        assert!(q_clamped, "0.67 at 4K (2572x1447) clamps cleanly to 2560x1440");
        assert_eq!((q_w, q_h), (2560, 1440));

        let exact_1440 = parse_render_size("2560x1440", (3840, 2160)).unwrap();
        assert_eq!(clamp_series_x_ffx_scale(exact_1440, Some((3840, 2160))), (exact_1440, (2560, 1440), false));

        let (clamped_scale, (rw, rh), clamped) = clamp_series_x_ffx_scale(0.75, Some((3840, 2160)));
        assert!(clamped, "0.75 at 4K exceeds Series X FidelityFX RT pool cap");
        assert!(clamped_scale < 0.75);
        assert_eq!((rw, rh), (2560, 1440));

        assert_eq!(clamp_series_x_ffx_scale(0.75, Some((2560, 1440))), (0.75, (1920, 1080), false));
        assert_eq!(clamp_series_x_ffx_scale(1.0, Some((2560, 1440))), (1.0, (2560, 1440), false));
    }

    #[test]
    fn mutated_table_is_refused() {
        let mut t = built_in();
        t.picker.1[0] = 0x90;
        assert!(fits_upscaler(&t).is_err());

        let mut t = built_in();
        t.picker_copy.1.truncate(5);
        assert!(fits_upscaler(&t).is_err());

        let mut t = built_in();
        t.own_scale.1[0] = 0x90;
        assert!(fits_render_scale(&t).is_err());

        let mut t = built_in();
        t.own_scale_max.1[2] = 0x10;
        assert!(fits_render_scale(&t).is_err());

        let mut t = built_in();
        t.own_scale_clamp.1[3] = 0xc9;
        assert!(fits_render_scale(&t).is_err());

        let mut t = built_in();
        t.ffx_scale.1[12] = 0x90;
        assert!(fits_render_scale(&t).is_err());
    }
}
