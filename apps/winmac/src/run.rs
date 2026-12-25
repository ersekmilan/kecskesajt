use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[cfg(any(windows, test))]
#[path = "vehicle_notch.rs"]
mod vehicle_notch;
#[cfg(any(windows, test))]
#[path = "pad_audio.rs"]
mod pad_audio;
#[cfg(any(windows, test))]
#[path = "pad_map.rs"]
mod pad_map;

// Resolve the default at launch so switching back to Wine also restores
// the normal layout defaults. An explicit style always takes precedence.
#[cfg(any(windows, test))]
fn prompt_mode(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(style) = get("WINMAC_PROMPTS") {
        return Some(match style.trim().to_ascii_lowercase().as_str() {
            "0" => "keyboard".to_owned(), // explicit legacy fallback, even with native input
            "switch" => "nintendo".to_owned(),
            other => other.to_owned(),
        });
    }
    (get("WINMAC_DUALSENSE").as_deref() == Some("1")
        && get("WINMAC_HOST_PADS").as_deref() != Some("0")
        && get("WINMAC_GPU").is_some_and(|v| v.eq_ignore_ascii_case("metal"))
        && !get("WINMAC_KEYMAP").is_some_and(|v| v.trim().eq_ignore_ascii_case("xbox")))
    .then(|| "auto".to_owned())
}

#[test]
fn native_pad_defaults_to_follow_input_without_overriding_a_choice() {
    let mode = |overrides: &[(&str, &str)]| {
        let mut env = std::collections::HashMap::from([("WINMAC_DUALSENSE", "1"), ("WINMAC_GPU", "metal")]);
        env.extend(overrides.iter().copied());
        prompt_mode(|key| env.get(key).map(|v| (*v).to_owned()))
    };
    assert_eq!(mode(&[]).as_deref(), Some("auto"));
    assert_eq!(mode(&[("WINMAC_DUALSENSE_FEEDBACK", "0")]).as_deref(), Some("auto"));
    for key in ["WINMAC_DUALSENSE", "WINMAC_HOST_PADS", "WINMAC_GPU"] {
        assert_eq!(mode(&[(key, "0")]), None);
    }
    assert_eq!(mode(&[("WINMAC_KEYMAP", "xbox")]), None);
    assert_eq!(mode(&[("WINMAC_PROMPTS", "0")]).as_deref(), Some("keyboard"));
    assert_eq!(mode(&[("WINMAC_PROMPTS", " Switch ")]).as_deref(), Some("nintendo"));
    for choice in ["keyboard", "xbox", "playstation", "nintendo", "auto"] {
        assert_eq!(mode(&[("WINMAC_PROMPTS", choice)]).as_deref(), Some(choice));
    }
}

#[cfg(any(windows, test))]
fn playstation_prompts(request: Option<&str>) -> bool {
    matches!(request, Some("playstation" | "auto"))
}

#[test]
fn playstation_icons_require_a_supported_mode() {
    assert!(playstation_prompts(Some("playstation")));
    assert!(playstation_prompts(Some("auto")));
    assert!(!playstation_prompts(None));
    assert!(!playstation_prompts(Some("xbox")));
}

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "WINMAC_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<u32> {
    use std::sync::Arc;
    use winmac_hle::{HleResolver, HostPolicy};
    use winmac_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    winmac_hle::modules::lifecycle::wait_for_previous();
    if execute {
        // Before the host's own memory (the image read below, the GPU
        // device, the caches) takes the space the title's 32-bit memory needs.
        // macOS port: off under Rosetta unless WINMAC_LOW_GUARDS=1. With the guards in
        // place, a later address-limited allocation has made Wine search for free space
        // for minutes while it held its virtual-memory lock (three stalled runs on
        // 26 November, the title's watchdog); the start-up failure the guards fix on
        // Windows has not been seen here.
        let low_guards = match std::env::var("WINMAC_LOW_GUARDS").as_deref() {
            Ok("1") => true,
            Ok("0") => false,
            _ => !winmac_gpu::wine_darwin(),
        };
        if low_guards {
            winmac_hle::modules::xmem::low_guards::install();
        }
    }
    let cfg = winmac_core::Config::load()?;
    // Before the import registry is first used: it holds the module only
    // when the host's FidelityFX serves.
    winmac_hle::modules::fidelityfx::use_host_dir(cfg.fidelityfx_dir.as_deref());
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = winmac_loader::prepare(&original)?;
    let prompt_mode = prompt_mode(|key| std::env::var(key).ok());
    let prompts = playstation_prompts(prompt_mode.as_deref());
    // The user's title profile, checked against this executable before the
    // image is mapped and any hook placed (winmac_core::profile). Nothing
    // reads it yet.
    title_profile(&cfg, &prepared);
    // The defaults of the switches that name the title's shader programs:
    // the profile's, else built in; before any shader is translated.
    match crate::tables::shaders(None) {
        Ok((defaults, origin)) => {
            println!("shader names   the switches' defaults for the title's programs are {origin}");
            winmac_gpu::title_defaults::give(defaults);
        }
        Err(why) => println!("shader names   {why}: the switches that name programs have no default"),
    }
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    if execute {
        check_startup_archive(&title_dir.join(crate::tables::startup_archive(None).0))?;
    }
    if winmac_gpu::native_arm64_wine() {
        println!(
            "wine host      native arm64 ({})",
            if winmac_gpu::crossarch() { "CrossArch" } else { "FEX" }
        );
    }
    // Rosetta cannot resume these when they fault partway.
    let masked = winmac_loader::masked::masked_stores(&prepared.info, &original);
    println!("masked stores  {}", winmac_loader::masked::summary(&masked));
    // Under Rosetta, tracking is off unless asked for, and the stores it
    // cannot resume are patched when it is on (`winmac_gpu::fault_tracking`).
    println!(
        "fault tracking {}",
        if winmac_gpu::fault_tracking() {
            "on"
        } else if winmac_gpu::rosetta() {
            "off (title memory copied whole; WINMAC_FAULT_TRACKING=1 turns it on, which also patches the stores Rosetta cannot resume)"
        } else {
            "off (title memory copied whole)"
        }
    );
    // The file's bytes (the exe's size, 114 MB) are kept only to patch the
    // masked stores after the mapping.
    let needs_patch = winmac_gpu::stores_need_patching();
    let requested = std::env::var("WINMAC_PATCH_MASKED").ok();
    let patching = winmac_loader::masked::choice(requested, needs_patch);
    let original = patching.is_some().then_some(original);

    let images = cfg.cache_subdir("images")?;
    winmac_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = winmac_loader::load(&prepared, &images)?;
    // Mapped: the patched bytes (the exe's size, 114 MB) are not needed.
    drop(prepared);
    winmac_hle::runtime::set_main_image(image.base());
    winmac_hle::runtime::set_image_path(image.base(), exe);
    // Driving keys and direct mouse look (supported build only). No title thread runs yet.
    let xbox = winmac_hle::modules::gameinput::xbox_layout();
    if !xbox {
        // SAFETY: `image` is the mapped title.
        unsafe { winmac_hle::modules::title_controls::install(image.base()) };
    }
    // mac, diagnostics: every thread's stack while a frame is overdue
    // (`WINMAC_METAL_HITCH_STACKS` with `WINMAC_METAL_HITCH_MS`; off unless set).
    winmac_gpu::watch_hitches(winmac_loader::dump_stacks_now);
    // More recording threads than the title's five (`crate::subrender`;
    // off unless `WINMAC_SUBRENDER_WORKERS` asks). Before any other
    // patch of the title's code: it aims the title's instructions at moved
    // arrays, and a patch's or a detour's copy of one would not follow.
    crate::subrender::recording_threads(image.base());
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    // clwb faults under Rosetta and CrossArchitecture.framework, an exception
    // per write-back loop. `WINMAC_NOP_CLWB=0` turns it off and `1` turns it on
    // elsewhere.
    #[cfg(windows)]
    if match std::env::var("WINMAC_NOP_CLWB").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => winmac_gpu::rosetta() || winmac_gpu::crossarch(),
    } {
        println!(
            "clwb loops     {} made NOPs",
            winmac_loader::nop_clwb_loops(image.base() as u64, image.info())
        );
    } else {
        println!("clwb loops     left as they are");
    }
    // The AMD-only instructions Rosetta cannot run, found in the image and translated before the title
    // starts (winmac_loader::amd_sites); any left are emulated by the crash handler where they trap.
    #[cfg(windows)]
    if std::env::var("WINMAC_NATIVE_CLEAR_LOOPS").as_deref() == Ok("1") {
        let (count, found) = winmac_loader::amd_sites::translate_clear_loops_found(image.base() as usize, image.info());
        println!("clzero loops   {count} of {} found translated to ordinary stores {}", found.len(), sites(&found));
    }
    #[cfg(windows)]
    if std::env::var("WINMAC_NATIVE_SSE4A").as_deref() == Ok("1") {
        let (count, found) = winmac_loader::amd_sites::translate_insertq_found(image.base() as usize, image.info());
        println!("insertq        {count} of {} found translated to SSE2 {}", found.len(), sites(&found));
    }
    // The title's hang watchdog off, for world loads from slow storage.
    #[cfg(windows)]
    if std::env::var_os("WINMAC_NO_HANG_WATCHDOG").is_some_and(|v| v != "0") {
        // All of them or none: every site is compared before the first is written.
        let (patches, origin) = crate::tables::hang_watchdog(None);
        let size = image.info().size_of_image as usize;
        let differs = patches.iter().find(|(rva, old, new)| {
            old.is_empty()
                || old.len() != new.len()
                || (*rva as usize).checked_add(old.len()).is_none_or(|end| end > size)
                // SAFETY: inside the mapped image (checked just before); only read.
                || unsafe { std::slice::from_raw_parts((image.base() + *rva as usize) as *const u8, old.len()) } != &old[..]
        });
        match (patches.is_empty(), differs) {
            (true, _) => println!("hang watchdog  left on: no patch in the table ({origin})"),
            (false, Some((rva, ..))) => println!("hang watchdog  left on: unexpected bytes at +{rva:#x} ({origin})"),
            (false, None) => {
                for (rva, old, new) in &patches {
                    if !winmac_loader::patch_code(image.base() as u64, *rva, old, new) {
                        println!("hang watchdog  partly off: +{rva:#x} could not be written ({origin})");
                    }
                }
                println!("hang watchdog  off at {} sites ({origin})", patches.len());
            }
        }
    }
    // Masked stores redone as plain stores Rosetta can resume, so fault
    // tracking (`WINMAC_FAULT_TRACKING=1`) can run under Rosetta.
    if let (Some(which), Some(original)) = (patching, original) {
        let wanted = winmac_loader::masked::wanted_from(Some(&which));
        let n =
            winmac_loader::masked::patch(image.base() as u64, image.info(), &original, &wanted);
        println!("masked stores  {n} patched to plain stores");
    }
    // Every other 256-bit store of the title split into 128-bit halves, from
    // a list made offline (`cargo xtask wide-stores`): Rosetta cannot resume
    // one that faults in its second page.
    #[cfg(windows)]
    if let Some(list) = std::env::var_os("WINMAC_PATCH_WIDE").filter(|v| !v.is_empty() && v != "0")
    {
        let (n, refused) =
            winmac_loader::wide::patch(image.base() as u64, std::path::Path::new(&list));
        println!("wide stores    {n} split into 128-bit halves ({refused} refused)");
    }
    // macOS port: the title's stores of descriptor records tell the layer
    // the slots they write (winmac_loader::descriptor_sites,
    // winmac_gpu::heap_reports); off unless asked for.
    #[cfg(windows)]
    if winmac_gpu::heap_reports::wanted() {
        use winmac_loader::descriptor_sites::{MARKS_LEN, SWITCH, Site, apply};
        const _: () = assert!(MARKS_LEN == winmac_gpu::heap_reports::MARKS_LEN);
        let form = match winmac_gpu::heap_reports::mode() {
            winmac_gpu::heap_reports::Mode::Check => "check",
            _ => "1",
        };
        let size = image.info().size_of_image as usize;
        let (done, wanted) = match crate::tables::descriptor_sites(None) {
            Ok((owned, origin)) => {
                let sites: Vec<Site<'_>> = owned
                    .iter()
                    .map(|s| Site { window: s.window as usize, store: s.store, len: s.len, bytes: &s.bytes })
                    .collect();
                // SAFETY: the image stays mapped, nothing of it has run yet, and
                // the cells are a static.
                let done = unsafe { apply(image.base(), size, winmac_gpu::heap_reports::marks_address(), &sites) };
                match done {
                    Ok(n) => println!(
                        "heap reports   on ({SWITCH}={form}): {n} of {} descriptor record stores of the title tell the layer their slots ({origin}); its memcpy and memmove are bound to tell too",
                        sites.len()
                    ),
                    Err(why) => println!(
                        "heap reports   on ({SWITCH}={form}), but the title's descriptor record stores are not patched: {why} ({origin}); heap syncs look at the written pages as before"
                    ),
                }
                (done.unwrap_or(0), sites.len())
            }
            Err(why) => {
                println!(
                    "heap reports   on ({SWITCH}={form}), but the title's descriptor record stores are not patched: {why}; heap syncs look at the written pages as before"
                );
                (0, 0)
            }
        };
        winmac_gpu::heap_reports::hooked(image.base(), size, done, wanted);
    }
    // macOS port: a way out of a title lookup that can loop forever
    // (winmac_loader::probe_guard); off unless asked for.
    let guard_lookup = std::env::var("WINMAC_GUARD_LOOKUP").as_deref() == Ok("1");
    if guard_lookup {
        match crate::tables::probe_guard(None) {
            Ok((table, origin)) => match winmac_loader::probe_guard::patch(image.base() as u64, &table) {
                Ok(()) => println!(
                    "lookup guard   on: the lookup whose probe loop ends at +{:#x} gives up when its key is absent ({origin})",
                    table.site.0
                ),
                Err(why) => println!("lookup guard   not applied: {why} ({origin})"),
            },
            Err(why) => println!("lookup guard   not applied: {why}"),
        }
    }
    // macOS port: the title's time budget for placing map pieces, made
    // larger (winmac_loader::map_budget); off unless asked for.
    if let Some(k) = winmac_loader::map_budget::wanted(std::env::var(winmac_loader::map_budget::SWITCH).ok().as_deref())
    {
        match crate::tables::map_budget(None) {
            Ok((table, origin)) => match winmac_loader::map_budget::patch(image.base() as u64, k, &table) {
                Ok(()) => println!(
                    "map budget     on: {} to {} us a frame for placing map pieces (the title's limits times {k}; {origin})",
                    table.lower * k,
                    table.upper * k
                ),
                Err(why) => println!("map budget     not applied: {why} ({origin})"),
            },
            Err(why) => println!("map budget     not applied: {why}"),
        }
    }
    // macOS port: the title's mip streaming replaced, streamed texture levels on the card only, under
    // handles (crate::mips, winmac_gpu::mips); off unless WINMAC_MIPS_ON_CARD asks, and with the native Metal
    // backend only (the card side is written for it).
    #[cfg(windows)]
    if let Some(stage) = std::env::var(crate::mips::SWITCH).ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|&s| s > 0) {
        if std::env::var("WINMAC_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("metal")) {
            match crate::tables::mips(None) {
                Ok((table, origin)) => match crate::mips::install(image.base(), stage, table) {
                    Ok(()) => println!(
                        "mips on card   on: the title's mip streaming is replaced, streamed levels live on the GPU only ({origin})"
                    ),
                    Err(why) => println!("mips on card   not applied: {why} ({origin})"),
                },
                Err(why) => println!("mips on card   not applied: {why}"),
            }
        } else {
            println!("mips on card   not applied: it needs WINMAC_GPU=metal");
        }
    }
    // macOS port: the layer's allocator in the title's pager's place, an arena and no pool
    // (crate::pager, winmac_gpu::pager); off unless WINMAC_PAGER_ARENA asks, and only with the mip streaming
    // replaced above. With it the stream budget's own detour of the pager's init below is not placed: the
    // allocator lowers the budgets itself.
    #[cfg(windows)]
    let arena = crate::pager::asked() && {
        let budget = winmac_loader::stream_budget::wanted(std::env::var(winmac_loader::stream_budget::SWITCH).ok().as_deref());
        match crate::tables::pager(None).and_then(|(table, origin)| {
            crate::pager::install(image.base(), budget, table).map(|()| origin).map_err(|why| format!("{why} ({origin})"))
        }) {
            Ok(origin) => {
                println!("pager arena    on: the title's stream pool is not made; its pager hands out an arena committed in steps of 32 MiB ({origin})");
                // The arena changes the Metal residency set while the game is played (steps come and go), and macOS
                // then takes the set's memory out for seconds, the picture black meanwhile, unless residency is asked
                // for again: the bridge does so every so many ms with WINMAC_METAL_RESIDENCY_KEEP (it reads it itself).
                if !std::env::var("WINMAC_METAL_RESIDENCY_KEEP").is_ok_and(|v| v.trim().parse::<u32>().is_ok_and(|ms| ms > 1)) {
                    println!("pager arena    WARNING: set WINMAC_METAL_RESIDENCY_KEEP=250 with it; without, the picture goes black for seconds at a time");
                }
                true
            }
            Err(why) => {
                println!("pager arena    not applied: {why}");
                false
            }
        }
    };
    #[cfg(not(windows))]
    let arena = false;
    // macOS port: the title's budget for streamed memory, made smaller
    // (winmac_loader::stream_budget); off unless asked for.
    if let Some(bytes) =
        winmac_loader::stream_budget::wanted(std::env::var(winmac_loader::stream_budget::SWITCH).ok().as_deref()).filter(|_| !arena)
    {
        // With WINMAC_STREAM_POOL=1 the title's pager makes its pool for the lowered budget too.
        let smaller_pool = std::env::var_os(winmac_loader::stream_budget::POOL_SWITCH).is_some_and(|v| v != "0");
        match crate::tables::stream_budget(None) {
            Ok((table, origin)) => match winmac_loader::stream_budget::patch(image.base() as u64, bytes, smaller_pool, &table) {
                Ok(()) => println!(
                    "stream budget  on: the title's budget for streamed textures and geometry becomes {} MB where its own is higher, set when its graphics start{} ({origin})",
                    bytes >> 20,
                    if smaller_pool { "; its pager's pool is made for that budget (WINMAC_STREAM_POOL)" } else { "" }
                ),
                Err(why) => println!("stream budget  not applied: {why} ({origin})"),
            },
            Err(why) => println!("stream budget  not applied: {why}"),
        }
    }
    // macOS port: the longest step the title's clamped timers take in a
    // frame, made longer (winmac_loader::time_step); off unless asked for.
    if let Ok(asked) = std::env::var(winmac_loader::time_step::SWITCH) {
        match crate::tables::time_step(None) {
            Ok((table, origin)) => {
                if let Some(seconds) = winmac_loader::time_step::wanted(Some(&asked), &table) {
                    match winmac_loader::time_step::patch(image.base() as u64, seconds, &table) {
                        Ok(step) => println!(
                            "time step      on: the title's clamped timers step up to {step} s a frame (the title's 1/15 s; asked for {seconds}; {origin})"
                        ),
                        Err(why) => println!("time step      not applied: {why} ({origin})"),
                    }
                }
            }
            Err(why) => println!("time step      not applied: {why}"),
        }
    }
    // The title's output size: standard 16:9 display modes use winmac_loader::resolution
    // (unless WINMAC_ULTRAWIDE is set); arbitrary 16:10 / ultrawide / non-standard sizes
    // (or WINMAC_ULTRAWIDE=1) use winmac_ultrawide instead so their code caves at 0x05F4_0966
    // never collide.
    let ultrawide_env = std::env::var("WINMAC_ULTRAWIDE")
        .is_ok_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no"));
    let output_env = std::env::var(winmac_loader::resolution::SWITCH).ok();
    let series_s = matches!(console, Console::SeriesS);
    let mut output_size: Option<(u32, u32)> = None;
    // The ultrawide and 16:10 patches are in, at a size they change the upscaler for.
    let mut over_ultrawide = false;
    if let Some(asked) = output_env {
        let standard = if ultrawide_env {
            None
        } else {
            crate::tables::resolution(None).ok().and_then(|(table, origin)| {
                winmac_loader::resolution::wanted(&asked, &table, series_s).ok().map(|size| (table, origin, size))
            })
        };
        if let Some((table, origin, (w, h))) = standard {
            match winmac_loader::resolution::patch(image.base() as u64, w, h, &table) {
                Ok(()) => {
                    output_size = Some((w, h));
                    println!(
                        "resolution     on: the title's output is {w}x{h} ({}, {origin})",
                        winmac_loader::resolution::SWITCH
                    );
                    if winmac_loader::virtual_ui::wanted(
                        std::env::var(winmac_loader::virtual_ui::SWITCH).ok().as_deref(),
                        (w, h),
                        !series_s,
                    ) {
                        match crate::tables::virtual_ui(None) {
                            Ok((vui_table, vui_origin)) => {
                                match winmac_loader::virtual_ui::patch(image.base() as u64, w, h, &vui_table) {
                                    Ok(()) => println!(
                                        "virtual ui     on: virtual {}x{} UI scaled to {w}x{h} ({}, {vui_origin})",
                                        winmac_loader::virtual_ui::VIRTUAL_W,
                                        winmac_loader::virtual_ui::VIRTUAL_H,
                                        winmac_loader::virtual_ui::SWITCH
                                    ),
                                    Err(why) => println!("virtual ui     not applied: {why} ({vui_origin})"),
                                }
                            }
                            Err(why) => println!("virtual ui     not applied: {why}"),
                        }
                    }
                }
                Err(why) => println!("resolution     not applied: {why} ({origin})"),
            }
        } else if let Some((w, h)) = winmac_ultrawide::parse_res(&asked) {
            match winmac_ultrawide::apply_to_image(
                image.base() as usize,
                cfg.data_dir.clone(),
                Some(title_dir.to_path_buf()),
                Some((w, h)),
            ) {
                Ok(applied) => {
                    output_size = Some((w, h));
                    over_ultrawide = (w, h) != (1920, 1080);
                    println!(
                        "resolution     on: the title's output is {w}x{h} via ultrawide/16:10 ({} patches, {})",
                        applied.patch_count,
                        winmac_loader::resolution::SWITCH
                    );
                }
                Err(why) => println!("resolution     not applied: {why}"),
            }
        } else {
            match crate::tables::resolution(None) {
                Ok((table, origin)) => match winmac_loader::resolution::wanted(&asked, &table, series_s) {
                    Ok(_) => unreachable!(),
                    Err(why) => println!("resolution     not applied: {why} ({origin})"),
                },
                Err(why) => println!("resolution     not applied: {why}"),
            }
        }
    } else if ultrawide_env {
        match winmac_ultrawide::apply_to_image(
            image.base() as usize,
            cfg.data_dir.clone(),
            Some(title_dir.to_path_buf()),
            None,
        ) {
            Ok(applied) => {
                over_ultrawide = applied.res.is_some_and(|res| res != (1920, 1080));
                println!(
                    "ultrawide      on: {:?} ({} patches, {})",
                    applied.res,
                    applied.patch_count,
                    applied.ini.display()
                )
            }
            Err(why) => println!("ultrawide      not applied: {why}"),
        }
    }
    // Opt-in upscaler routing (`WINMAC_UPSCALER`) and flexible render scale
    // (`WINMAC_RENDER_SCALE`, `WINMAC_RENDER_SIZE`); off unless asked for.
    let mut forced_upscaler_kind: Option<u32> = None;
    if let Ok(asked) = std::env::var(winmac_loader::upscaler::UPSCALER_SWITCH) {
        match winmac_loader::upscaler::wanted_upscaler(&asked) {
            Ok(kind) => match crate::tables::upscaler(None) {
                Ok((table, origin)) => match winmac_loader::upscaler::patch_upscaler(
                    image.base() as u64,
                    kind,
                    &if over_ultrawide { winmac_loader::upscaler::over_ultrawide(table) } else { table },
                ) {
                    Ok(()) => {
                        forced_upscaler_kind = Some(kind);
                        let label = if kind == 7 { "FidelityFX" } else { "title's own" };
                        println!(
                            "upscaler       on: forced type {kind} ({label}; {}, {origin})",
                            winmac_loader::upscaler::UPSCALER_SWITCH
                        );
                    }
                    Err(why) => println!("upscaler       not applied: {why} ({origin})"),
                },
                Err(why) => println!("upscaler       not applied: {why}"),
            },
            Err(why) => println!("upscaler       not applied: {why}"),
        }
    }
    let mut custom_render_scale = false;
    {
        let size_env = std::env::var(winmac_loader::upscaler::RENDER_SIZE_SWITCH).ok();
        let scale_env = std::env::var(winmac_loader::upscaler::RENDER_SCALE_SWITCH).ok();
        if size_env.is_some() && scale_env.is_some() {
            println!(
                "render scale   both {} and {} set; {} wins",
                winmac_loader::upscaler::RENDER_SIZE_SWITCH,
                winmac_loader::upscaler::RENDER_SCALE_SWITCH,
                winmac_loader::upscaler::RENDER_SIZE_SWITCH
            );
        }
        if let Some(res) = winmac_loader::upscaler::wanted_render_scale(
            size_env.as_deref(),
            scale_env.as_deref(),
            output_size,
            series_s,
        ) {
            match res {
                Ok((mut scale, (mut rw, mut rh))) => {
                    if !series_s && forced_upscaler_kind == Some(7) {
                        let (clamped_scale, (crw, crh), clamped) =
                            winmac_loader::upscaler::clamp_series_x_ffx_scale(scale, output_size);
                        if clamped {
                            println!(
                                "render scale   clamped {scale:.4} ({rw}x{rh}) -> {clamped_scale:.4} ({crw}x{crh}) for Series X FidelityFX render-target pool limit ({}x{})",
                                winmac_loader::upscaler::MAX_SERIES_X_FFX_RENDER.0,
                                winmac_loader::upscaler::MAX_SERIES_X_FFX_RENDER.1,
                            );
                            scale = clamped_scale;
                            rw = crw;
                            rh = crh;
                        }
                    }
                    match crate::tables::upscaler(None) {
                        Ok((table, origin)) => {
                            match winmac_loader::upscaler::patch_render_scale(image.base() as u64, scale, &table) {
                                Ok(()) => {
                                    custom_render_scale = true;
                                    println!("render scale   on: {scale:.4} ({rw}x{rh}; {origin})");
                                }
                                Err(why) => println!("render scale   not applied: {why} ({origin})"),
                            }
                        }
                        Err(why) => println!("render scale   not applied: {why}"),
                    }
                }
                Err(why) => println!("render scale   not applied: {why}"),
            }
        }
        if !custom_render_scale && !series_s && forced_upscaler_kind == Some(7) {
            let mode_env = std::env::var("WINMAC_UPSCALER_MODE").ok();
            let (scale, (rw, rh)) =
                winmac_loader::upscaler::series_x_ffx_default_scale(mode_env.as_deref(), output_size);
            match crate::tables::upscaler(None) {
                Ok((table, origin)) => {
                    match winmac_loader::upscaler::patch_render_scale(image.base() as u64, scale, &table) {
                        Ok(()) => {
                            custom_render_scale = true;
                            println!(
                                "render scale   on: {scale:.4} ({rw}x{rh}; Series X FidelityFX default from WINMAC_UPSCALER_MODE, {origin})"
                            );
                        }
                        Err(why) => println!("render scale   not applied: {why} ({origin})"),
                    }
                }
                Err(why) => println!("render scale   not applied: {why}"),
            }
        }
    }
    if (forced_upscaler_kind.is_some() || custom_render_scale) && (output_size.is_none() || over_ultrawide) {
        match crate::tables::resolution(None) {
            Ok((res_table, origin)) => {
                let res_table =
                    if over_ultrawide { winmac_loader::resolution::over_ultrawide(res_table) } else { res_table };
                if let Err(why) = winmac_loader::resolution::patch_divide_guard(image.base() as u64, &res_table) {
                    println!("divide guard   not applied: {why} ({origin})");
                }
            }
            Err(why) => println!("divide guard   not applied: {why}"),
        }
    }
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = winmac_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    winmac_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    winmac_hle::modules::files::mount_at('T', &temp);
    winmac_hle::runtime::set_title(winmac_hle::runtime::Title { storage, ..title });
    // The layer's settings and the menu over the game (F10; `winmac_hle::settings`), off unless
    // `WINMAC_SETTINGS_MENU` asks.
    if std::env::var("WINMAC_SETTINGS_MENU").is_ok_and(|v| !v.is_empty() && v != "0") {
        // The native Metal backend draws the menu; on the D3D12 host the file alone sets the options.
        let metal = std::env::var("WINMAC_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("metal"));
        if !metal {
            println!("settings       no menu in this run (it is drawn by WINMAC_GPU=metal): the settings file is read");
        }
        winmac_hle::settings::load(winmac_hle::runtime::title().settings_file(), metal);
    }
    winmac_hle::console::set(match console {
        Console::SeriesX => winmac_hle::console::Console::SeriesX,
        Console::SeriesS => winmac_hle::console::Console::SeriesS,
    });
    println!("console        {}", winmac_hle::console::current().name());
    let dlls = winmac_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        winmac_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
        winmac_gpu::pipeline::note_title_dll(name, dll.base(), dll.info().size_of_image as usize);
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor WinMac provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (the title, during
        // System Init) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "The title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    // SAFETY: bound, before any title thread starts. The vehicle observer
    // checks the code locations and the call before installing.
    unsafe { vehicle_notch::install(&image) };
    if pad_audio::requested() {
        // SAFETY: bound image, no title threads running yet; the entry bytes are compared first.
        match unsafe { pad_audio::install(&image) } {
            Ok(()) => println!("DualSense      PadHaptics observer installed"),
            Err(e) => println!("DualSense      PadHaptics unavailable ({e})"),
        }
    }
    if std::env::var("WINMAC_DUALSENSE_MAP").as_deref() == Ok("1")
        && std::env::var("WINMAC_DUALSENSE").as_deref() == Ok("1")
        && std::env::var("WINMAC_HOST_PADS").as_deref() != Ok("0")
    {
        // SAFETY: installation phase as above; every routine's bytes are compared first.
        match unsafe { pad_map::install(&image) } {
            Ok(()) => println!("DualSense      map gestures installed"),
            Err(e) => println!("DualSense      map gestures unavailable ({e})"),
        }
    }
    // Install the shared renderer once. Explicit Xbox layout keeps its original icons.
    if !xbox {
        use winmac_game::prompts::{self, Style, hook};
        use winmac_hle::modules::gameinput as input;
        let mode = prompt_mode.unwrap_or_default();
        let renderer: Option<(Vec<Style>, hook::Pick)> = if prompts && mode == "auto" {
            input::prompts::enable();
            Some((vec![Style::PlayStation, Style::KeyCaps, Style::MenuKeys], Box::new(input::prompts::current)))
        } else {
            let style = match mode.as_str() {
                "xbox" => None,
                "ps5" | "ps4" | "playstation" => Some(Style::PlayStation),
                "nintendo" => Some(Style::Nintendo),
                _ => input::bound_keys().map(|(keys, menu)| {
                    prompts::use_bound_keys(keys, menu);
                    if let Some(spin) = input::spin_key() {
                        prompts::use_spin_key(spin);
                    }
                    Style::KeyCaps
                }),
            };
            style.map(|style| {
                let mut styles = vec![style];
                if style == Style::KeyCaps {
                    styles.push(Style::MenuKeys);
                }
                let pick = move || Some(if style == Style::KeyCaps && input::menu_prompts() {
                    Style::MenuKeys
                } else {
                    style
                });
                (styles, Box::new(pick) as hook::Pick)
            })
        };
        if let Some((styles, pick)) = renderer {
            // The supported build's, from prex-xo's WinMac prompt port (a16f0bf).
            let offsets = prompts::HookOffsets {
                movie_address_builder: prompts::PointerOffset(0x62f_3388),
                string_assign: prompts::CodeOffset(0xeb_ba60),
                class_lookup: prompts::CodeOffset(0x58f_2b90),
                class_lookup_entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
            };
            // SAFETY: the image is bound before title startup; the lookup's entry bytes are compared first.
            match unsafe { hook::install(&image, offsets, styles, pick) } {
                Ok(()) if mode == "auto" => println!("prompts        live keyboard / PlayStation / Xbox"),
                Ok(()) if prompts => println!("prompts        PlayStation symbols enabled"),
                Ok(()) => println!("prompts        hook placed"),
                Err(why) => println!("prompts        symbols unavailable ({why})"),
            }
        }
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(0);
    }
    // The supported build's range allocator and rain height range races
    // (`WINMAC_RANGE_FIX`, `WINMAC_RAIN_RANGE_FIX`), plus opt-in dynamic
    // weather progression (`WINMAC_WEATHER_FIX=1`) and free-roam rain
    // (`WINMAC_RAIN_FIX=1`).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::title_fixes::install(image.base()) };
    // Four rewrites of hot title code (`WINMAC_HOT_CODE`).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { winmac_loader::hot_code::install(image.base(), image.info().size_of_image as usize) };
    // The title's sound output stays open over a short stall (`WINMAC_AUDIO_PATIENCE_MS`).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { winmac_hle::modules::audio::patience::install(image.base(), image.info().size_of_image as usize) };
    // Opt-in supported-build instance handle-table guard & lookup fix (`WINMAC_HANDLE_FIX=1`).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::handle_table::install(image.base()) };
    crate::weather::install(image.base());
    crate::rain::install(
        image.base(),
        image.info().size_of_image as usize,
        crate::weather::installed(),
    );
    // mac (`WINMAC_METAL_RT=1`): the title's calls into its ray-tracing structure
    // builder are observed.
    if winmac_hle::bvh::wanted() {
        bvh_builder(&image)?;
        crate::hooks::bvh_failures(image.base());
        // mac (`WINMAC_METAL_RT_FREE=1`): the title's frees of structure memory are observed.
        if winmac_hle::bvh::frees_wanted() {
            crate::hooks::bvh_memory(image.base());
        }
    }
    if !custom_render_scale {
        crate::hooks::render_mode(image.base(), image.info().size_of_image as usize);
    }
    // `WINMAC_CROWD_DENSITY`, `WINMAC_TRAFFIC_DENSITY`, `WINMAC_DRAW_SCALE`: nothing is placed with none set.
    crate::hooks::population(image.base());
    crate::hooks::draw_scale(image.base());
    // PS5 single-strength rumble split curve (stands by until a PlayStation pad is active).
    // SAFETY: mapped title image, no title thread runs yet.
    unsafe {
        winmac_loader::ps5_rumble::install(
            image.base(),
            image.info().size_of_image as usize,
            false,
        );
    }
    crate::hooks::first_person(image.base());
    crate::hooks::aim_vignette(image.base());
    crate::hooks::title_settings(image.base());
    crate::gi_ultra::install(image.base(), image.info().size_of_image as usize);
    crate::hooks::install_instance_list_guard(
        image.base(),
        image.info().size_of_image as usize,
    );
    if std::env::var("WINMAC_PARACHUTE_GUARD").as_deref() == Ok("1") {
        if winmac_loader::enable_parachute_guard(image.base()) {
            println!("parachute guard on (WINMAC_PARACHUTE_GUARD=1)");
        } else {
            println!("parachute guard not applied (unexpected build or bytes)");
        }
    }
    crate::mods::load_mods();
    winmac_loader::report_crashes();
    winmac_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    winmac_hle::runtime::use_console_timers();
    if guard_lookup {
        winmac_loader::probe_guard::watch();
    }
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    winmac_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // macOS port: a sampling profile of the process's threads
    // (winmac_gpu::profile); off unless WINMAC_TITLE_PROFILE names a file.
    let titled = std::iter::once((exe_name.as_ref(), image.base(), image.info().size_of_image as usize)).chain(
        dlls.iter().map(|(name, dll)| (name.as_str(), dll.base(), dll.info().size_of_image as usize)),
    );
    if let Some(line) = winmac_gpu::profile::start(titled) {
        println!("profile        {line}");
    }
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let joined = main.join();
    winmac_hle::modules::gameinput::stop_dualsense();
    let code = joined
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(code)
}

#[cfg(windows)]
fn check_startup_archive(path: &Path) -> Result<()> {
    use std::io::Read;

    // Another title has no such archive: nothing to check.
    if !path.exists() && nested_package(path).is_none() {
        return Ok(());
    }
    // Some copies keep each package in a folder of its own name
    // (`appdata0/appdata0.rpf`); the title finds nothing there.
    if !path.exists()
        && let Some(nested) = nested_package(path)
    {
        anyhow::bail!(
            "Cannot find startup archive {}, but {} exists. The archives must sit directly in the game folder, not one per subfolder. Move every package's files up into {}.",
            path.display(),
            nested.display(),
            path.parent().unwrap_or(Path::new(".")).display()
        );
    }
    let mut magic = [0; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .with_context(|| {
            format!(
                "Cannot read startup archive {}. Check that the file from your package is present and readable.",
                path.display()
            )
        })?;
    anyhow::ensure!(
        magic == *b"9FPR",
        "Invalid RPF9 header in {}. Restore the startup archive from your package.",
        path.display()
    );
    Ok(())
}

/// Finds the user's title profile for this executable, checks it, keeps it
/// for the run (`winmac_core::profile::get`) and says what came of it. A
/// profile that cannot be used leaves the title without hooks of its code;
/// it never stops the run.
#[cfg(windows)]
fn title_profile(cfg: &winmac_core::Config, prepared: &winmac_loader::PreparedImage) {
    use winmac_core::profile::{self, ImageLayout, Outcome, SECTION_EXECUTE, SectionSpan};
    let layout = ImageLayout {
        size_of_image: prepared.info.size_of_image,
        sections: prepared
            .info
            .sections
            .iter()
            .map(|s| SectionSpan {
                rva: s.rva,
                size: s.virtual_size.max(s.file_size),
                executable: s.characteristics & SECTION_EXECUTE != 0,
            })
            .collect(),
    };
    let switch = std::env::var_os(profile::SWITCH);
    let source = profile::source(switch, cfg.title_profile.as_deref(), &cfg.data_dir);
    let outcome = profile::find(&source, prepared.original_hash.to_hex().as_str(), &layout);
    println!("title profile  {outcome}");
    if let Outcome::Loaded(found) = outcome {
        profile::install(found);
    }
}

/// `dir/<stem>/<name>` for `dir/<name>`, where a copy that keeps each
/// package in a folder of its own name has it.
#[cfg(windows)]
fn nested_package(path: &Path) -> Option<std::path::PathBuf> {
    let nested = path
        .parent()?
        .join(path.file_stem()?)
        .join(path.file_name()?);
    nested.is_file().then_some(nested)
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &winmac_loader::LoadedImage, cfg: &winmac_core::Config) {
    winmac_loader::dump_stacks_on_schedule();
    winmac_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `WINMAC_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("WINMAC_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    winmac_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `WINMAC_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("WINMAC_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva + 4 <= size)
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("WinMac: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `WINMAC_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the title: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("WINMAC_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &winmac_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !winmac_hle::registry().iter().any(|m| m.serves(dll))
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: winmac_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: winmac_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, winmac_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, winmac_loader::BindReport),
    ) -> Result<Option<usize>> {
        use winmac_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = winmac_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = winmac_hle::HleResolver::new(self.host.clone());
                let old = winmac_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = winmac_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                    winmac_gpu::pipeline::note_title_dll(
                        name,
                        dll.base(),
                        dll.info().size_of_image as usize,
                    );
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// mac (`WINMAC_METAL_RT=1`): the title's calls into the console's
/// ray-tracing structure builder (`XboxBvhBuilder.dll`) go through `winmac_gpu::bvh`, which
/// calls the DLL's own function and reads the same description for a Metal structure. The
/// DLL's functions still run, and the title's structure memory's two functions
/// are not detoured. Only if all four imports are there and bound; else no import is touched.
#[cfg(windows)]
fn bvh_builder(image: &winmac_loader::LoadedImage) -> Result<()> {
    use winmac_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    let imports = [
        ("?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@", bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (every hook calls on), leaves every
    // slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    let mut console = [0usize; 4];
    for (slot, (symbol, entry)) in console.iter_mut().zip(imports) {
        *slot = image.hook_import(DLL, symbol, entry)?.unwrap_or(0);
        tracing::debug!("hook: {symbol} (Metal structures beside the console's)");
    }
    bvh::now_hooked(console);
    println!("metal rt       the structure builder's four calls are observed (WINMAC_METAL_RT=1)");
    Ok(())
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (the four DLLs beside the executable, when missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::{Arc, Mutex};

    #[test]
    fn nested_packages_are_found() {
        let dir = std::env::temp_dir().join(format!("winmac-nested-{}", std::process::id()));
        let flat = dir.join("appdata0.rpf");
        assert_eq!(super::nested_package(&flat), None);
        std::fs::create_dir_all(dir.join("appdata0")).unwrap();
        let nested = dir.join("appdata0").join("appdata0.rpf");
        std::fs::write(&nested, b"9FPR").unwrap();
        assert_eq!(super::nested_package(&flat), Some(nested));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<u32> {
    anyhow::bail!("running titles requires Windows")
}

/// RVAs for the log, as `[+0x..., ...]`.
#[cfg(windows)]
fn sites(rvas: &[u32]) -> String {
    let list: Vec<String> = rvas.iter().map(|r| format!("+{r:#x}")).collect();
    format!("[{}]", list.join(", "))
}
