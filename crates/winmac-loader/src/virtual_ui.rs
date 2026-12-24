//! Virtual-4K UI and pause-map coordinate scaling (`WINMAC_VIRTUAL_4K_UI`)
//! when `WINMAC_OUTPUT` selects a non-4K display mode (such as `2560x1440` or
//! `1920x1080`). On by default on the Series X profile, whose UI is laid out for
//! `3840x2160`; off by default on Series S. `1` and `0` set it either way.
//!
//! When the title outputs below `3840x2160`, its Scaleform UI (`SM_NoScale` +
//! `Align_TopLeft` + hardcoded `Viewport::Scale = 1.0`) renders oversized
//! because layout coordinates are authored for `3840x2160`. This 14-site atomic
//! in-place x86-64 guest patch:
//!
//! 1. Keeps UI layout queries on the global UI resolution provider returning
//!    virtual `3840x2160` (`ui_res_w`, `ui_res_h`, `ui_res_wh`).
//! 2. Redirects the three non-layout callers (`ui_grc_vp`, `ui_map_check`,
//!    `ui_w2s_norm`) to the physical output-size vtable slots (`+0x08/+0x10/+0x18`).
//! 3. Hooks `Movie::SetViewport` (`sf_vp_call` -> `sf_vp_tramp`) to rescale
//!    `3840x2160` viewports into `width x height` with `Viewport::Scale = 3840.0 / width`.
//! 4. Rescales pause-map cursor, hit-testing, world-unproject, and GPU picking
//!    boundaries (`map_blip_hit_call` -> `map_hit_tramp`, `map_cursor_world`,
//!    `map_px_to_norm`, `map_set_cursor_px`, `map_hit_region_px`) between
//!    virtual `3840x2160` UI coordinates and physical `width x height` map
//!    coordinates.
//!
//! Because every site is pure in-place x86-64 guest code with no host detours,
//! it works identically under both Rosetta (`x86_64`) and native ARM64/ARM64EC
//! Wine. Offsets and pre-patch bytes come from the title profile's `[virtual_ui]`
//! (`winmac_game::profile::VirtualUi`), else from [`built_in`].

/// The switch, for a non-4K `WINMAC_OUTPUT`: `1` on, `0` off, unset follows the console profile (on for Series X).
pub const SWITCH: &str = "WINMAC_VIRTUAL_4K_UI";

/// Virtual layout dimensions authored by the title's UI.
pub const VIRTUAL_W: u32 = 3840;
pub const VIRTUAL_H: u32 = 2160;

const SF_VP_TRAMP_LEN: usize = 108;
const MAP_HIT_TRAMP_LEN: usize = 24;
const MAP_PX_TO_NORM_MIN: usize = 34;

/// A site to patch: image RVA, expected original bytes, and replacement bytes
/// (same length).
pub type Site = (u32, Vec<u8>, Vec<u8>);

/// Image offsets and expected pre-patch bytes for all 14 virtual-4K UI sites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub ui_res_w: (u32, Vec<u8>),
    pub ui_res_h: (u32, Vec<u8>),
    pub ui_res_wh: (u32, Vec<u8>),
    pub ui_grc_vp: (u32, Vec<u8>),
    pub ui_map_check: (u32, Vec<u8>),
    pub ui_w2s_norm: (u32, Vec<u8>),
    pub sf_vp_tramp: (u32, Vec<u8>),
    pub sf_vp_call: (u32, Vec<u8>),
    pub map_hit_tramp: (u32, Vec<u8>),
    pub map_blip_hit_call: (u32, Vec<u8>),
    pub map_cursor_world: (u32, Vec<u8>),
    pub map_px_to_norm: (u32, Vec<u8>),
    pub map_set_cursor_px: (u32, Vec<u8>),
    pub map_hit_region_px: (u32, Vec<u8>),
    pub map_norm_to_world: u32,
}

/// Built-in table for the supported title build, overridden by `[virtual_ui]`
/// in a title profile when present.
pub fn built_in() -> Table {
    Table {
        ui_res_w: (0x04f2_1f10, vec![0x8b, 0x05, 0x0e, 0x5a, 0x3b, 0x04, 0xc3]),
        ui_res_h: (0x04f2_1f00, vec![0x8b, 0x05, 0x22, 0x5a, 0x3b, 0x04, 0xc3]),
        ui_res_wh: (
            0x00ca_b820,
            vec![
                0x8b, 0x05, 0xfe, 0xc0, 0x62, 0x08, 0x89, 0x02, 0x8b, 0x05, 0xfa, 0xc0, 0x62, 0x08, 0x41, 0x89, 0x00,
                0xc3,
            ],
        ),
        ui_grc_vp: (
            0x00bb_b011,
            vec![
                0x48, 0x8b, 0x06, 0x48, 0x89, 0xf1, 0xff, 0x50, 0x28, 0x89, 0xc7, 0x48, 0x8b, 0x06, 0x48, 0x89, 0xf1,
                0xff, 0x50, 0x20,
            ],
        ),
        ui_map_check: (0x02a6_163e, vec![0x48, 0x8b, 0x01, 0xff, 0x50, 0x30]),
        ui_w2s_norm: (0x027f_3ae8, vec![0x4c, 0x8b, 0x08, 0x41, 0xff, 0x51, 0x30]),
        sf_vp_tramp: (0x05f4_0976, vec![0xcc; SF_VP_TRAMP_LEN]),
        sf_vp_call: (0x013c_bb31, vec![0x48, 0x8b, 0x07, 0xff, 0x50, 0x60]),
        map_hit_tramp: (0x05f4_09e8, vec![0xcc; MAP_HIT_TRAMP_LEN]),
        map_blip_hit_call: (0x0232_4441, vec![0xc5, 0xfb, 0x11, 0x46, 0x0c]),
        map_cursor_world: (
            0x0232_4f1d,
            vec![
                0xc5, 0xfb, 0x10, 0x87, 0x40, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x88, 0xc0, 0x01, 0x00, 0x00, 0x48, 0x8d,
                0x54, 0x24, 0x20, 0x49, 0x89, 0xf1, 0xc5, 0xf8, 0x29, 0x02, 0xe8, 0x23, 0x9c, 0x75, 0x00,
            ],
        ),
        map_px_to_norm: (
            0x0232_5cf0,
            vec![
                0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x4c, 0x89, 0xc6, 0x48, 0x89, 0xd7, 0xe8, 0xbe, 0xe6, 0xff,
                0xff, 0x48, 0x8d, 0x5c, 0x24, 0x28, 0x48, 0x89, 0xc1, 0x48, 0x89, 0xda, 0xe8, 0x2e, 0x4b, 0xfb, 0xff,
                0xc5, 0xfb, 0x10, 0x03, 0xc5, 0xfb, 0x10, 0x0e, 0xc5, 0xf0, 0x5e, 0xc0, 0xc5, 0xf8, 0x13, 0x07, 0x48,
                0x83, 0xc4, 0x30, 0x5b, 0x5f, 0x5e, 0xc3,
            ],
        ),
        map_set_cursor_px: (
            0x02a7_dc30,
            vec![
                0x48, 0x83, 0xec, 0x28, 0xc5, 0xfb, 0x10, 0x02, 0x48, 0x8d, 0x54, 0x24, 0x20, 0x48, 0x83, 0xc1, 0x10,
                0xc5, 0xfb, 0x11, 0x02, 0xe8, 0x06, 0x00, 0x00, 0x00, 0x90, 0x48, 0x83, 0xc4, 0x28, 0xc3,
            ],
        ),
        map_hit_region_px: (
            0x02a7_dbd0,
            vec![
                0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x28, 0x02, 0x48, 0x8d, 0x54, 0x24, 0x20, 0x48, 0x83, 0xc1, 0x10,
                0xc5, 0xf8, 0x29, 0x02, 0xe8, 0x06, 0x00, 0x00, 0x00, 0x90, 0x48, 0x83, 0xc4, 0x38, 0xc3,
            ],
        ),
        map_norm_to_world: 0x02a7_eb40,
    }
}

/// The `rel32` from the end of an instruction at image offset `next` to `to`.
fn rel(to: u32, next: u32) -> [u8; 4] {
    to.wrapping_sub(next).to_le_bytes()
}

/// Whether the virtual-4K UI is wanted at a non-4K `output`: `WINMAC_VIRTUAL_4K_UI` decides when it is `1` or
/// `0`; otherwise the Series X profile takes it, since its UI is laid out for `3840x2160` and is too large below.
pub fn wanted(switch_value: Option<&str>, output: (u32, u32), series_x: bool) -> bool {
    let on = match switch_value.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => series_x,
    };
    on && output != (VIRTUAL_W, VIRTUAL_H)
}

fn ranges_overlap(a: (u32, usize), b: (u32, usize)) -> bool {
    let a0 = u64::from(a.0);
    let a1 = a0 + a.1 as u64;
    let b0 = u64::from(b.0);
    let b1 = b0 + b.1 as u64;
    a0 < b1 && b0 < a1
}

/// Validates every site in `table`.
pub fn fits(table: &Table) -> Result<(), &'static str> {
    if !(table.ui_res_w.1.len() == 7 && table.ui_res_w.1[0..2] == [0x8b, 0x05] && table.ui_res_w.1[6] == 0xc3) {
        return Err("ui_res_w is not `mov eax, [rip+disp32] ; ret`");
    }
    if !(table.ui_res_h.1.len() == 7 && table.ui_res_h.1[0..2] == [0x8b, 0x05] && table.ui_res_h.1[6] == 0xc3) {
        return Err("ui_res_h is not `mov eax, [rip+disp32] ; ret`");
    }
    if !(table.ui_res_wh.1.len() == 18
        && table.ui_res_wh.1[0..2] == [0x8b, 0x05]
        && table.ui_res_wh.1[6..10] == [0x89, 0x02, 0x8b, 0x05]
        && table.ui_res_wh.1[14..18] == [0x41, 0x89, 0x00, 0xc3])
    {
        return Err("ui_res_wh is not the expected 18-byte width/height store");
    }
    if !(table.ui_grc_vp.1.len() == 20
        && table.ui_grc_vp.1[6..9] == [0xff, 0x50, 0x28]
        && table.ui_grc_vp.1[17..20] == [0xff, 0x50, 0x20])
    {
        return Err("ui_grc_vp does not call vtable slots +0x28 and +0x20");
    }
    if !(table.ui_map_check.1.len() == 6 && table.ui_map_check.1[3..6] == [0xff, 0x50, 0x30]) {
        return Err("ui_map_check does not call vtable slot +0x30");
    }
    if !(table.ui_w2s_norm.1.len() == 7 && table.ui_w2s_norm.1[3..7] == [0x41, 0xff, 0x51, 0x30]) {
        return Err("ui_w2s_norm does not call vtable slot +0x30");
    }
    if table.sf_vp_tramp.1.len() < SF_VP_TRAMP_LEN || table.sf_vp_tramp.1.iter().any(|&b| b != 0xcc) {
        return Err("sf_vp_tramp is not 108 or more int3 bytes");
    }
    if table.sf_vp_call.1 != [0x48, 0x8b, 0x07, 0xff, 0x50, 0x60] {
        return Err("sf_vp_call is not `mov rax, [rdi] ; call [rax+0x60]`");
    }
    if table.map_hit_tramp.1.len() < MAP_HIT_TRAMP_LEN || table.map_hit_tramp.1.iter().any(|&b| b != 0xcc) {
        return Err("map_hit_tramp is not 24 or more int3 bytes");
    }
    if ranges_overlap(
        (table.sf_vp_tramp.0, table.sf_vp_tramp.1.len()),
        (table.map_hit_tramp.0, table.map_hit_tramp.1.len()),
    ) {
        return Err("sf_vp_tramp and map_hit_tramp overlap");
    }
    if table.map_blip_hit_call.1 != [0xc5, 0xfb, 0x11, 0x46, 0x0c] {
        return Err("map_blip_hit_call is not `vmovsd [rsi+0xc], xmm0`");
    }
    if !(table.map_cursor_world.1.len() == 32
        && table.map_cursor_world.1[0..4] == [0xc5, 0xfb, 0x10, 0x87]
        && table.map_cursor_world.1[27] == 0xe8)
    {
        return Err("map_cursor_world is not the expected 32-byte cursor unproject sequence");
    }
    if table.map_px_to_norm.1.len() < MAP_PX_TO_NORM_MIN || table.map_px_to_norm.1.last() != Some(&0xc3) {
        return Err("map_px_to_norm is shorter than 34 bytes or does not end in ret");
    }
    if !(table.map_set_cursor_px.1.len() == 32
        && table.map_set_cursor_px.1[21] == 0xe8
        && table.map_set_cursor_px.1[31] == 0xc3)
    {
        return Err("map_set_cursor_px is not the expected 32-byte forwarding thunk");
    }
    if !(table.map_hit_region_px.1.len() == 32
        && table.map_hit_region_px.1[21] == 0xe8
        && table.map_hit_region_px.1[31] == 0xc3)
    {
        return Err("map_hit_region_px is not the expected 32-byte forwarding thunk");
    }
    Ok(())
}

fn sf_vp_tramp_code(width: u32, height: u32, len: usize) -> Vec<u8> {
    let down: f32 = width as f32 / VIRTUAL_W as f32;
    let up: f32 = VIRTUAL_W as f32 / width as f32;

    let mut body = Vec::with_capacity(85);
    body.extend([0xc7, 0x02]); // mov dword [rdx], width
    body.extend(width.to_le_bytes());
    body.extend([0xc7, 0x42, 0x04]); // mov dword [rdx+4], height
    body.extend(height.to_le_bytes());
    body.extend([0xc5, 0xfa, 0x6f, 0x42, 0x08]); // vmovdqu xmm0, [rdx+8]
    body.extend([0xc5, 0xf8, 0x5b, 0xc0]); // vcvtdq2ps xmm0, xmm0
    body.push(0xb8); // mov eax, down
    body.extend(down.to_bits().to_le_bytes());
    body.extend([0xc5, 0xf9, 0x6e, 0xc8]); // vmovd xmm1, eax
    body.extend([0xc5, 0xf0, 0xc6, 0xc9, 0x00]); // vshufps xmm1, xmm1, xmm1, 0
    body.extend([0xc5, 0xf8, 0x59, 0xc1]); // vmulps xmm0, xmm0, xmm1
    body.extend([0xc5, 0xf9, 0x5b, 0xc0]); // vcvtps2dq xmm0, xmm0
    body.extend([0xc5, 0xf9, 0xd6, 0x42, 0x08]); // vmovq [rdx+8], xmm0
    body.extend([0xc5, 0xf9, 0x70, 0xc0, 0x0e]); // vpshufd xmm0, xmm0, 0x0e
    body.extend([0xb8, 0x01, 0x00, 0x00, 0x00]); // mov eax, 1
    body.extend([0xc5, 0xf9, 0x6e, 0xc8]); // vmovd xmm1, eax
    body.extend([0xc5, 0xf9, 0x70, 0xc9, 0x00]); // vpshufd xmm1, xmm1, 0
    body.extend([0xc4, 0xe2, 0x79, 0x3d, 0xc1]); // vpmaxsd xmm0, xmm0, xmm1
    body.extend([0xc5, 0xf9, 0xd6, 0x42, 0x10]); // vmovq [rdx+0x10], xmm0
    body.extend([0xc7, 0x42, 0x2c]); // mov dword [rdx+0x2c], up
    body.extend(up.to_bits().to_le_bytes());

    let mut c = Vec::with_capacity(len);
    c.extend([0x81, 0x3a]); // cmp dword [rdx], 3840
    c.extend(VIRTUAL_W.to_le_bytes());
    c.extend([0x75, (9 + body.len()) as u8]); // jne .done
    c.extend([0x81, 0x7a, 0x04]); // cmp dword [rdx+4], 2160
    c.extend(VIRTUAL_H.to_le_bytes());
    c.extend([0x75, body.len() as u8]); // jne .done
    c.extend(body);
    c.extend([0x48, 0x8b, 0x07, 0xff, 0x60, 0x60]); // mov rax, [rdi] ; jmp [rax+0x60]
    c.resize(len, 0xcc);
    c
}

fn map_hit_tramp_code(width: u32, len: usize) -> Vec<u8> {
    let down: f32 = width as f32 / VIRTUAL_W as f32;
    let mut c = Vec::with_capacity(len);
    c.push(0xb8); // mov eax, down
    c.extend(down.to_bits().to_le_bytes());
    c.extend([0xc5, 0xf9, 0x6e, 0xc8]); // vmovd xmm1, eax
    c.extend([0xc5, 0xf0, 0xc6, 0xc9, 0x00]); // vshufps xmm1, xmm1, xmm1, 0
    c.extend([0xc5, 0xf8, 0x59, 0xc1]); // vmulps xmm0, xmm0, xmm1
    c.extend([0xc5, 0xfb, 0x11, 0x46, 0x0c]); // vmovsd [rsi+0xc], xmm0
    c.push(0xc3); // ret
    c.resize(len, 0xcc);
    c
}

fn map_px_to_norm_code(width: u32, height: u32, len: usize) -> Vec<u8> {
    let mut c = Vec::with_capacity(len);
    c.push(0xb8); // mov eax, width as f32
    c.extend((width as f32).to_bits().to_le_bytes());
    c.extend([0xc5, 0xf9, 0x6e, 0xc0]); // vmovd xmm0, eax
    c.push(0xb8); // mov eax, height as f32
    c.extend((height as f32).to_bits().to_le_bytes());
    c.extend([0xc4, 0xe3, 0x79, 0x22, 0xc0, 0x01]); // vpinsrd xmm0, xmm0, eax, 1
    c.extend([0xc4, 0xc1, 0x7b, 0x10, 0x08]); // vmovsd xmm1, [r8]
    c.extend([0xc5, 0xf0, 0x5e, 0xc0]); // vdivps xmm0, xmm1, xmm0
    c.extend([0xc5, 0xf8, 0x13, 0x02]); // vmovlps [rdx], xmm0
    c.push(0xc3); // ret
    c.resize(len, 0xcc);
    c
}

fn map_px_scale_thunk_code(width: u32) -> Vec<u8> {
    let down: f32 = width as f32 / VIRTUAL_W as f32;
    let mut c = Vec::with_capacity(32);
    c.push(0xb8); // mov eax, down
    c.extend(down.to_bits().to_le_bytes());
    c.extend([0xc5, 0xf9, 0x6e, 0xc8]); // vmovd xmm1, eax
    c.extend([0xc5, 0xf0, 0xc6, 0xc9, 0x00]); // vshufps xmm1, xmm1, xmm1, 0
    c.extend([0xc5, 0xfb, 0x10, 0x02]); // vmovsd xmm0, [rdx]
    c.extend([0xc5, 0xf8, 0x59, 0xc1]); // vmulps xmm0, xmm0, xmm1
    c.extend([0xc5, 0xf8, 0x13, 0x02]); // vmovlps [rdx], xmm0
    c.extend([0x48, 0x83, 0xc1, 0x10]); // add rcx, 0x10
    c.extend([0x90, 0x90]); // nop ; nop (falls through to +0x20)
    c
}

/// Builds all 14 sites with replacement bytes for physical `width` x `height`.
pub fn sites(table: &Table, width: u32, height: u32) -> Result<Vec<Site>, &'static str> {
    fits(table)?;
    if width == 0 || height == 0 || (width, height) == (VIRTUAL_W, VIRTUAL_H) {
        return Err("virtual 4K UI scaling applies only to non-4K output sizes");
    }

    let ui_res_w = vec![0xb8, 0x00, 0x0f, 0x00, 0x00, 0xc3, 0xcc];
    let ui_res_h = vec![0xb8, 0x70, 0x08, 0x00, 0x00, 0xc3, 0xcc];
    let ui_res_wh = vec![
        0xc7, 0x02, 0x00, 0x0f, 0x00, 0x00, 0x41, 0xc7, 0x00, 0x70, 0x08, 0x00, 0x00, 0xc3, 0xcc, 0xcc, 0xcc, 0xcc,
    ];

    let mut ui_grc_vp = table.ui_grc_vp.1.clone();
    ui_grc_vp[8] = 0x10;
    ui_grc_vp[19] = 0x08;

    let mut ui_map_check = table.ui_map_check.1.clone();
    ui_map_check[5] = 0x18;

    let mut ui_w2s_norm = table.ui_w2s_norm.1.clone();
    ui_w2s_norm[6] = 0x18;

    let sf_vp_tramp = sf_vp_tramp_code(width, height, table.sf_vp_tramp.1.len());
    let mut sf_vp_call = vec![0xe8];
    sf_vp_call.extend(rel(table.sf_vp_tramp.0, table.sf_vp_call.0 + 5));
    sf_vp_call.push(0x90);

    let map_hit_tramp = map_hit_tramp_code(width, table.map_hit_tramp.1.len());
    let mut map_blip_hit_call = vec![0xe8];
    map_blip_hit_call.extend(rel(table.map_hit_tramp.0, table.map_blip_hit_call.0 + 5));

    let mut map_cursor_world = table.map_cursor_world.1.clone();
    map_cursor_world[4..8].copy_from_slice(&0xa8u32.to_le_bytes());
    map_cursor_world[28..32].copy_from_slice(&rel(table.map_norm_to_world, table.map_cursor_world.0 + 32));

    let map_px_to_norm = map_px_to_norm_code(width, height, table.map_px_to_norm.1.len());
    let map_thunk = map_px_scale_thunk_code(width);

    Ok(vec![
        (table.ui_res_w.0, table.ui_res_w.1.clone(), ui_res_w),
        (table.ui_res_h.0, table.ui_res_h.1.clone(), ui_res_h),
        (table.ui_res_wh.0, table.ui_res_wh.1.clone(), ui_res_wh),
        (table.ui_grc_vp.0, table.ui_grc_vp.1.clone(), ui_grc_vp),
        (table.ui_map_check.0, table.ui_map_check.1.clone(), ui_map_check),
        (table.ui_w2s_norm.0, table.ui_w2s_norm.1.clone(), ui_w2s_norm),
        (table.sf_vp_tramp.0, table.sf_vp_tramp.1.clone(), sf_vp_tramp),
        (table.sf_vp_call.0, table.sf_vp_call.1.clone(), sf_vp_call),
        (table.map_hit_tramp.0, table.map_hit_tramp.1.clone(), map_hit_tramp),
        (table.map_blip_hit_call.0, table.map_blip_hit_call.1.clone(), map_blip_hit_call),
        (table.map_cursor_world.0, table.map_cursor_world.1.clone(), map_cursor_world),
        (table.map_px_to_norm.0, table.map_px_to_norm.1.clone(), map_px_to_norm),
        (table.map_set_cursor_px.0, table.map_set_cursor_px.1.clone(), map_thunk.clone()),
        (table.map_hit_region_px.0, table.map_hit_region_px.1.clone(), map_thunk),
    ])
}

/// Applies all 14 virtual-4K UI sites atomically to the mapped image at `base`,
/// before any title thread starts.
#[cfg(windows)]
pub fn patch(base: u64, width: u32, height: u32, table: &Table) -> Result<(), String> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let sites = sites(table, width, height)?;
    let at = |rva: u32| (base + u64::from(rva)) as *mut u8;
    for (rva, old, _) in &sites {
        // SAFETY: the image is mapped and the sites are in its code, checked
        // before any page is made writable.
        let now = unsafe { std::slice::from_raw_parts(at(*rva), old.len()) };
        if now != &old[..] {
            return Err(format!("not the build the profile names (the bytes at {rva:#x} differ)"));
        }
    }
    let mut prot = vec![0u32; sites.len()];
    for (i, (rva, old, _)) in sites.iter().enumerate() {
        // SAFETY: title code inside the mapped image; only protection changes.
        if unsafe { VirtualProtect(at(*rva) as *const _, old.len(), PAGE_EXECUTE_READWRITE, &mut prot[i]) } == 0 {
            for j in (0..i).rev() {
                // SAFETY: restore protection in reverse order.
                unsafe { VirtualProtect(at(sites[j].0) as *const _, sites[j].1.len(), prot[j], &mut prot[j]) };
            }
            return Err("the title's code could not be made writable".into());
        }
    }
    // SAFETY: all 14 sites are writable and no title thread runs yet.
    unsafe {
        for (rva, _, new) in &sites {
            std::ptr::copy_nonoverlapping(new.as_ptr(), at(*rva), new.len());
        }
        for (i, (rva, old, _)) in sites.iter().enumerate().rev() {
            VirtualProtect(at(*rva) as *const _, old.len(), prot[i], &mut prot[i]);
        }
        FlushInstructionCache(GetCurrentProcess(), std::ptr::null(), 0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(rva: u32, code: &[u8], end: usize) -> u32 {
        let disp = u32::from_le_bytes(code[end - 4..end].try_into().unwrap());
        rva.wrapping_add(end as u32).wrapping_add(disp)
    }

    #[test]
    fn the_built_in_table_fits() {
        assert_eq!(fits(&built_in()), Ok(()));
    }

    #[test]
    fn all_14_sites_have_exact_lengths_and_expected_targets() {
        let t = built_in();
        for (w, h) in [(2560u32, 1440u32), (1920, 1080)] {
            let s = sites(&t, w, h).unwrap();
            assert_eq!(s.len(), 14);
            for (rva, old, new) in &s {
                assert_eq!(old.len(), new.len(), "length mismatch at +{rva:#x}");
            }
            // sf_vp_tramp: exact 108 B with branch targets landing on the 6-byte tail.
            let sf = &s[6].2;
            assert_eq!(sf.len(), 108);
            assert_eq!(8 + sf[7] as usize, 102, "first jne lands at tail");
            assert_eq!(17 + sf[16] as usize, 102, "second jne lands at tail");
            assert_eq!(&sf[102..108], &[0x48, 0x8b, 0x07, 0xff, 0x60, 0x60]);
            let up = 3840.0f32 / w as f32;
            assert_eq!(&sf[98..102], &up.to_bits().to_le_bytes());

            // sf_vp_call targets sf_vp_tramp.
            assert_eq!(s[7].2[0], 0xe8);
            assert_eq!(target(t.sf_vp_call.0, &s[7].2, 5), t.sf_vp_tramp.0);
            assert_eq!(s[7].2[5], 0x90);

            // map_hit_tramp exact 24 B and map_blip_hit_call targets it.
            let mh = &s[8].2;
            assert_eq!(mh.len(), 24);
            let down = w as f32 / 3840.0f32;
            assert_eq!(&mh[1..5], &down.to_bits().to_le_bytes());
            assert_eq!(target(t.map_blip_hit_call.0, &s[9].2, 5), t.map_hit_tramp.0);

            // map_cursor_world reads +0xa8 and calls map_norm_to_world.
            let mcw = &s[10].2;
            assert_eq!(&mcw[4..8], &0xa8u32.to_le_bytes());
            assert_eq!(target(t.map_cursor_world.0, mcw, 32), t.map_norm_to_world);

            // map_px_to_norm exact 58 B and thunks exact 32 B.
            assert_eq!(s[11].2.len(), 58);
            assert_eq!(s[12].2.len(), 32);
            assert_eq!(s[13].2.len(), 32);
        }
        assert!(sites(&t, 3840, 2160).is_err());
    }

    #[test]
    fn trampolines_do_not_overlap_resolution_divide_guard() {
        let res = crate::resolution::built_in();
        let vui = built_in();
        let div = (res.padding.0, res.padding.1.len());
        let sf = (vui.sf_vp_tramp.0, vui.sf_vp_tramp.1.len());
        let mh = (vui.map_hit_tramp.0, vui.map_hit_tramp.1.len());
        assert!(!ranges_overlap(div, sf), "divide guard overlaps sf_vp_tramp");
        assert!(!ranges_overlap(div, mh), "divide guard overlaps map_hit_tramp");
        assert!(!ranges_overlap(sf, mh), "sf_vp_tramp overlaps map_hit_tramp");
    }

    #[test]
    fn wanted_follows_the_switch_else_the_console_and_never_at_4k() {
        assert!(!wanted(None, (2560, 1440), false));
        assert!(!wanted(Some("0"), (2560, 1440), false));
        assert!(!wanted(Some("1"), (3840, 2160), false));
        assert!(wanted(Some("1"), (2560, 1440), false));
        assert!(wanted(Some(" 1 "), (1920, 1080), false));
        // Series X: on by itself below 4K, and `0` still turns it off.
        assert!(wanted(None, (2560, 1440), true));
        assert!(wanted(Some(""), (1920, 1080), true));
        assert!(!wanted(Some("0"), (2560, 1440), true));
        assert!(!wanted(None, (3840, 2160), true));
    }

    #[test]
    fn mutated_site_is_refused() {
        let mut t = built_in();
        t.ui_res_w.1[6] = 0x90;
        assert!(fits(&t).is_err());

        let mut t = built_in();
        t.ui_grc_vp.1[8] = 0x10;
        assert!(fits(&t).is_err());

        let mut t = built_in();
        t.sf_vp_tramp.1.truncate(100);
        assert!(fits(&t).is_err());

        let mut t = built_in();
        t.map_hit_tramp.0 = t.sf_vp_tramp.0 + 16;
        assert!(fits(&t).is_err());
    }
}
