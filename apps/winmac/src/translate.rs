//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
#[cfg(windows)]
use winmac_shader::emit::host::{self, Host};
#[cfg(windows)]
use winmac_shader::emit::{self, validator::Validator};
#[cfg(windows)]
use winmac_shader::structure::{self, Atom, LaneExit};
use winmac_shader::HwStage;
#[cfg(windows)]
use winmac_shader::{Container, FourCC, NativeProgram, RootType, ShaderError, ir, native_programs};
#[cfg(windows)]
use winmac_shader::{io, resource};

#[cfg(windows)]
use crate::shader::Source;
use crate::shader::{MAX_FILE, sources};

#[cfg(windows)]
#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// Programs that ask a writable image for its size: from its
    /// descriptor's dwords only, by a query only, both ways (mac,
    /// `emit::uav_size_queries`).
    uav_sizes: [usize; 3],
    /// Reason → programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

#[cfg(windows)]
impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let e = example();
            self.lines.push(format!("{e}  {reason}"));
            self.failed.entry(reason).or_insert((0, e)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, other: Tally) {
        self.containers += other.containers;
        self.duplicates += other.duplicates;
        self.programs += other.programs;
        self.translated += other.translated;
        self.instructions += other.instructions;
        self.structured += other.structured;
        self.vector += other.vector;
        self.guarded += other.guarded;
        self.opaque += other.opaque;
        self.lane_branches += other.lane_branches;
        self.uniform_branches += other.uniform_branches;
        self.tracked += other.tracked;
        self.loaded += other.loaded;
        self.built += other.built;
        self.constant += other.constant;
        self.dynamic += other.dynamic;
        self.scalar += other.scalar;
        self.used += other.used;
        for (k, n) in other.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += other.unlisted;
        self.io_programs += other.io_programs;
        self.io_raised += other.io_raised;
        self.interpolated += other.interpolated;
        self.vertex_values += other.vertex_values;
        self.compressed += other.compressed;
        self.emit_programs += other.emit_programs;
        self.emitted += other.emitted;
        self.validated += other.validated;
        self.pipelines += other.pipelines;
        self.cs_programs += other.cs_programs;
        self.cs_emitted += other.cs_emitted;
        self.cs_validated += other.cs_validated;
        self.cs_pipelines += other.cs_pipelines;
        self.ms_programs += other.ms_programs;
        self.ms_emitted += other.ms_emitted;
        self.ms_validated += other.ms_validated;
        self.ms_pipelines += other.ms_pipelines;
        for (k, n) in other.exports {
            *self.exports.entry(k).or_default() += n;
        }
        for (a, b) in self.uav_sizes.iter_mut().zip(other.uav_sizes) {
            *a += b;
        }
        self.lines.extend(other.lines);
        for (reason, (n, example)) in other.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// Emitted shaders by label, shared between threads.
#[cfg(windows)]
type Kept = std::sync::Arc<Mutex<Vec<(String, emit::HostShader)>>>;

/// The optional checks after emission, one set per thread.
#[cfg(windows)]
struct Checks {
    /// Shaders named in `WINMAC_PAIRS` (`vs+ps,...`, label substrings),
    /// kept to build those pipelines after the walk.
    keep: Option<Kept>,
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
    /// Translate for a host of 32-lane waves (`--wave32`, or the GPU
    /// `--pipelines` makes them on).
    wave32: bool,
    /// With `wave32`: programs that read across the halves are translated
    /// with each half as its own wave (`WINMAC_HALVES_LOCAL=1`, as `run`),
    /// and one-wave groups share LDS between the halves without sync
    /// (`WINMAC_HALVES_SHARED_LDS=1`).
    halves_local: [bool; 2],
    /// One-wave groups that share LDS get its exact order where there is
    /// one (`WINMAC_HALVES_LDS_ORDER=1`, as `run`).
    lds_order: bool,
    /// Lane reads across the halves are handed over through group-shared
    /// memory where every lane runs (`WINMAC_HALVES_EXCHANGE=1`, as `run`).
    exchange: bool,
    /// With `exchange`: every lane walks the skips around a hand-over
    /// (`WINMAC_HALVES_WALK=1`, as `run`).
    walk: bool,
    /// With half-local reads: the Mac port's hand-over across the halves
    /// comes before them (`WINMAC_HALVES_ACROSS=1`, as `run`).
    across: bool,
    /// The dwords of one console load are read four a call
    /// (`WINMAC_SHADER_OPT=64`, as `run`; mac).
    wide: bool,
    /// One-wave groups that share LDS across loop rounds get barriers where
    /// every thread that has not ended meets (`WINMAC_HALVES_LDS_ROUNDS=1`,
    /// as `run`).
    lds_rounds: bool,
    /// With `walk`: regions with whole-wave code are walked too, and a
    /// first-lane read under a narrowed EXEC is handed over
    /// (`WINMAC_HALVES_WHOLE_WAVE=1`, as `run`).
    whole_wave: bool,
}

#[cfg(windows)]
pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    jobs: Option<usize>,
    wave32: bool,
) -> Result<()> {
    // Dumped shaders and validator reports are game-derived (rule #1).
    if let Some(dir) = std::env::var_os("WINMAC_EMIT_DUMP") {
        winmac_core::ensure_outside_repo(Path::new(&dir))?;
    }
    let paths = crate::default_paths(paths)?;
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            dll.as_ref()
                .map_or("dxil.dll".into(), |p| p.display().to_string())
        );
    }
    let wave32 = if pipelines {
        let host = Host::new(false).map_err(anyhow::Error::msg)?;
        // As `run` translates for this GPU.
        wave32 || host.wave32().map_err(anyhow::Error::msg)?
    } else {
        wave32
    };
    if wave32 {
        println!("waves        of 32 lanes at most (wave64 programs in halves)");
    }
    let halves_local = [
        winmac_gpu::shader_cache::halves_local(),
        winmac_gpu::shader_cache::halves_shared_lds(),
    ];
    if halves_local[0] {
        println!("halves       answer reads across them on their own (WINMAC_HALVES_LOCAL=1)");
    }
    if halves_local[1] {
        println!("halves       share one-wave LDS without sync (WINMAC_HALVES_SHARED_LDS=1)");
    }
    let lds_order = winmac_gpu::shader_cache::halves_lds_order();
    if lds_order {
        println!("LDS          of one-wave groups ordered exactly where it can be (WINMAC_HALVES_LDS_ORDER=1)");
    }
    let exchange = winmac_gpu::shader_cache::halves_exchange();
    if exchange {
        println!("halves       hand lane reads over through shared memory where every lane runs (WINMAC_HALVES_EXCHANGE=1)");
    }
    let walk = winmac_gpu::shader_cache::halves_walk();
    if walk {
        println!("halves       walk the skips around a hand-over, where that is exact (WINMAC_HALVES_WALK=1)");
    }
    let across = winmac_gpu::shader_cache::halves_across();
    if across {
        println!("halves       hand reads over across halves, before half-local reads (WINMAC_HALVES_ACROSS=1)");
    }
    let wide = winmac_gpu::shader_cache::wide_loads();
    if wide {
        println!("loads        the dwords of one console load four a call (WINMAC_SHADER_OPT=64)");
    }
    let lds_rounds = winmac_gpu::shader_cache::halves_lds_rounds();
    if lds_rounds {
        println!("LDS          of one-wave groups ordered across loop rounds where it can be (WINMAC_HALVES_LDS_ROUNDS=1)");
    }
    let whole_wave = winmac_gpu::shader_cache::halves_whole_wave();
    if whole_wave {
        println!("halves       walk whole-wave code and hand first lanes over under a narrowed EXEC, where exact (WINMAC_HALVES_WHOLE_WAVE=1)");
    }
    if winmac_gpu::shader_cache::descriptor_as_data() {
        println!(
            "descriptors  dwords a program only reads as numbers come from their source (WINMAC_DESCRIPTOR_AS_DATA=1)"
        );
    }
    let pairs: Vec<(String, String)> = std::env::var("WINMAC_PAIRS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('+'))
        .map(|(v, p)| (v.trim().to_owned(), p.trim().to_owned()))
        .collect();
    let kept = std::sync::Arc::new(Mutex::new(Vec::new()));
    let threads = thread_count(jobs);
    let seen = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    let started = std::time::Instant::now();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                let workers: Vec<_> = (0..threads.min(jobs.len()))
                    .map(|_| {
                        s.spawn(|| {
                            let mut t = Tally {
                                list,
                                ..Tally::default()
                            };
                            let mut checks = Checks {
                                keep: (!pairs.is_empty()).then(|| kept.clone()),
                                validator: validate
                                    .then(|| Validator::load(dll.as_deref()).ok())
                                    .flatten(),
                                host: pipelines
                                    .then(|| Host::new(false).ok().map(|h| (h, host::stub_ps())))
                                    .flatten(),
                                wave32,
                                halves_local,
                                lds_order,
                                exchange,
                                walk,
                                across,
                                wide,
                                lds_rounds,
                                whole_wave,
                            };
                            while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                                translate(job, entry.path(), &seen, &mut t, &mut checks);
                            }
                            lock(&total).merge(t);
                        })
                    })
                    .collect();
                report(
                    entry.path(),
                    jobs.len(),
                    "containers",
                    &next,
                    started,
                    &workers,
                    String::new,
                );
            });
        }
    }
    let t = total.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        t.containers, t.duplicates
    );
    println!(
        "programs     {} translated of {} ({} IR instructions)",
        t.translated, t.programs, t.instructions
    );
    println!(
        "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
         branches {} per lane, {} uniform)",
        t.structured,
        t.translated,
        t.vector,
        t.guarded,
        t.opaque,
        t.lane_branches,
        t.uniform_branches
    );
    println!(
        "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
         {} scalar accesses; {} with a computed term)",
        t.tracked, t.translated, t.loaded, t.built, t.constant, t.scalar, t.dynamic
    );
    println!(
        "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
        t.used,
        t.untraced_used.values().sum::<usize>(),
        t.untraced_used,
        t.unlisted
    );
    println!(
        "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
         {} vertex values; exports {:?}, {} still f16 pairs)",
        t.io_raised, t.io_programs, t.interpolated, t.vertex_values, t.exports, t.compressed
    );
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        t.emitted, t.emit_programs, t.validated, t.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        t.cs_emitted, t.cs_programs, t.cs_validated, t.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        t.ms_emitted, t.ms_programs, t.ms_validated, t.ms_pipelines
    );
    if t.uav_sizes != [0; 3] {
        let [descriptor, query, both] = t.uav_sizes;
        println!(
            "sizes        of writable images asked by {} programs: {descriptor} from descriptors, \
             {query} by query, {both} both ways (--list names them)",
            descriptor + query + both
        );
    }
    if !pairs.is_empty() {
        let host = Host::new(false).map_err(anyhow::Error::msg)?;
        let kept = lock(&kept);
        let find = |name: &str| kept.iter().find(|(l, _)| l.contains(name));
        for (v, p) in &pairs {
            let made = match (find(v), find(p)) {
                (Some((_, vs)), Some((_, ps))) => if vs.stage == HwStage::Ms {
                    host.mesh_pipeline(vs, ps)
                } else {
                    host.pipeline(vs, ps)
                }
                .map(|_| "pipeline created".to_owned())
                .unwrap_or_else(|e| e),
                _ => "not emitted".to_owned(),
            };
            println!("pair {v} + {p}: {made}");
        }
    }
    let mut lines = t.lines;
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    let mut failed: Vec<_> = t.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    Ok(())
}

/// What a completion marker holds. Up to v0.1.16 it was `ok`, also where no Metal device was made and every pipeline had
/// failed (#664): those markers count no more.
#[cfg(any(windows, target_os = "macos"))]
const WARM_DONE: &[u8] = b"ok 2";

/// Whether the Metal stage of a warm-up did anything: with failures only (no device, a library of another version) the
/// pack is not done, and the next start tries again. Single programs that fail do so every time and do not count.
fn metal_stage_ran(done: usize, failed: usize) -> bool {
    done > 0 || failed == 0
}

/// The cache folder already identifies the translator. Include the pack
/// revision and runtime variants so switching settings can warm another set.
#[cfg(any(windows, target_os = "macos"))]
fn warm_stamp(dir: &Path, pack: &Path) -> Option<PathBuf> {
    let meta = pack.metadata().ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let mut key = blake3::Hasher::new();
    key.update(winmac_gpu::shader_warmup_key());
    let pack_key = winmac_gpu::pipeline::canonical_path_for_hash(&pack.to_string_lossy());
    key.update(pack_key.as_bytes());
    key.update(&meta.len().to_le_bytes());
    key.update(&modified.as_nanos().to_le_bytes());
    for name in [
        "WINMAC_SHADER_REPLACE",
        "WINMAC_SHADER_REPLACE_DIR",
        "WINMAC_TITLE_PROFILE",
        "WINMAC_OUTPUT",
        "WINMAC_CONSOLE",
        "WINMAC_CONSERVATIVE_HIZ",
        "WINMAC_GPU",
        "WINMAC_PREWARM_METAL",
        "WINMAC_METAL_MTL4_COMPILER",
        "WINMAC_METAL_IR_FLAGS",
        "WINMAC_METAL_BOUNDS",
        "WINMAC_METAL_NATIVE_SAMPLES",
        "WINMAC_METAL_F16_RNE",
        "WINMAC_METAL_REQ_TPG",
        "WINMAC_DEPTH_OF_FIELD",
        "WINMAC_VIGNETTE",
        "WINMAC_DARK_EDGES",
        "WINMAC_HEAT_HAZE",
    ] {
        key.update(&[0]);
        if let Some(value) = std::env::var_os(name) {
            if matches!(name, "WINMAC_SHADER_REPLACE_DIR" | "WINMAC_TITLE_PROFILE") {
                let norm = winmac_gpu::pipeline::canonical_path_for_hash(&value.to_string_lossy());
                key.update(norm.as_bytes());
            } else {
                key.update(value.as_encoded_bytes());
            }
        }
    }
    if let Some(m) = winmac_gpu::pipeline::msc_lib_metadata() {
        key.update(&m.len().to_le_bytes());
        if let Ok(mod_t) = m.modified()
            && let Ok(since) = mod_t.duration_since(std::time::UNIX_EPOCH)
        {
            key.update(&since.as_nanos().to_le_bytes());
        }
    }
    Some(dir.join(format!("warm-{}.done", key.finalize().to_hex())))
}

/// The warm-up (`--cache`): every distinct container found goes through
/// the shader cache `run` reads (`<cache>/shaders`, decision 0003), by the
/// same code, so a run finds it translated or refused. With `pipelines`,
/// then the shader pack's pipelines go into the pipeline library
/// (`prebuild`).
pub fn warm(paths: Vec<PathBuf>, jobs: Option<usize>, pipelines: bool) -> Result<()> {
    let paths: Vec<PathBuf> = crate::default_paths(paths)?
        .into_iter()
        .map(winmac_core::normalize_host_path)
        .collect();
    let config = winmac_core::Config::load()?;
    let shaders = config.cache_subdir("shaders")?;
    let metal = std::env::var("WINMAC_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("metal"));
    // Match d3d12x::use_shader_cache before any worker can open the Metal device.
    if metal {
        winmac_gpu::use_metal_cache(config.cache_subdir("metal")?);
        winmac_gpu::pipeline::use_pipeline_cache(config.cache_subdir("pipelines")?);
    }
    let Some(dir) = winmac_gpu::shader_cache::use_shader_cache(shaders.clone()) else {
        anyhow::bail!("no shader cache in {}", shaders.display());
    };
    let mode = std::env::var("WINMAC_PREWARM").unwrap_or_default();
    let stamp = match paths.as_slice() {
        [pack] if !pipelines && pack.is_file() && matches!(mode.as_str(), "auto" | "1" | "only") => {
            warm_stamp(&dir, pack)
        }
        _ => None,
    };
    if mode == "auto" && stamp.as_ref().is_some_and(|p| std::fs::read(p).as_deref().ok() == Some(WARM_DONE)) {
        println!("Shader pack scan skipped (previously processed). Metal pipelines are built during play.");
        return Ok(());
    }
    let threads = thread_count(jobs);
    // Recent pipelines fetch their own shaders on demand. Leave the full
    // shader pack completion marker alone, even on a cold cache.
    if pipelines && mode == "recent" {
        anyhow::ensure!(metal, "recent pipelines require Metal");
        return crate::prebuild::run(&paths, threads, true);
    }
    // The pre-build's key listing (diagnostics) translates nothing.
    if pipelines && std::env::var_os("WINMAC_PREBUILD_KEYS").is_some() {
        return crate::prebuild::run(&paths, threads, false);
    }
    // On native Metal, also warm Stage-2 Metal IR (`.ir` cache) for standalone
    // VS/MS/PS shaders and compile standalone compute PSOs into the Metal archive
    // right alongside Stage-1 DXIL translation (opt-out via WINMAC_PREWARM_METAL=0).
    let warm_metal = metal
        && !pipelines
        && std::env::var("WINMAC_PREWARM_METAL").as_deref() != Ok("0")
        && std::env::var_os("WINMAC_METAL_NO_CACHE").is_none()
        && std::env::var("WINMAC_METAL_CACHE").as_deref() != Ok("0");
    if warm_metal {
        winmac_gpu::pipeline::enable_prebuild_mode();
    }
    let started = std::time::Instant::now();
    let seen = Mutex::new(HashSet::new());
    let skipped: Mutex<BTreeMap<String, (usize, String)>> = Mutex::new(BTreeMap::new());
    // Usable cache hits, new translations, and refusals (including cached errors).
    let counts = [const { AtomicUsize::new(0) }; 3];
    // Metal Stage-2 IR warmed, compute PSOs built, compute PSOs already cached, Metal failures.
    let metal_counts = [const { AtomicUsize::new(0) }; 4];
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(threads.max(1) * 4);
            let rx = Mutex::new(rx);
            let taken = AtomicUsize::new(0);
            let total = AtomicUsize::new(0);
            let discovered = AtomicUsize::new(0);
            let path = entry.path();
            std::thread::scope(|s| {
                let workers: Vec<_> = (0..threads.max(1))
                    .map(|_| {
                        s.spawn(|| {
                            loop {
                                let bytes = match lock(&rx).recv() {
                                    Ok(bytes) => bytes,
                                    Err(_) => break,
                                };
                                taken.fetch_add(1, Ordering::Relaxed);
                                // As the title passes it: the container's own size
                                // (a raw source runs on to the end of the file).
                                let size = bytes.get(0x18..0x1c).map_or(0, |b| {
                                    u32::from_le_bytes(b.try_into().expect("4")) as usize
                                });
                                let container = &bytes[..size.min(bytes.len())];
                                let hash = blake3::hash(container);
                                if !lock(&seen).insert(hash) {
                                    continue;
                                }
                                let one = std::time::Instant::now();
                                let (done, cached) =
                                    winmac_gpu::shader_cache::host_shader(container);
                                let k = match (&done, cached) {
                                    (Err(reason), _) => {
                                        let short = hash.to_hex()[..16].to_string();
                                        lock(&skipped)
                                            .entry(reason.to_string())
                                            .and_modify(|(n, _)| *n += 1)
                                            .or_insert((1, short));
                                        2
                                    }
                                    (Ok(_), true) => 0,
                                    (Ok(_), false) => 1,
                                };
                                counts[k].fetch_add(1, Ordering::Relaxed);
                                if warm_metal
                                    && let Ok(ref host) = done
                                {
                                    match host.stage {
                                        HwStage::Cs => {
                                            let p = winmac_gpu::pipeline::Prebuild::compute(container);
                                            if winmac_gpu::pipeline::prebuilt(&p.key()) {
                                                metal_counts[2].fetch_add(1, Ordering::Relaxed);
                                            } else if p.make().is_ok() {
                                                metal_counts[1].fetch_add(1, Ordering::Relaxed);
                                            } else {
                                                metal_counts[3].fetch_add(1, Ordering::Relaxed);
                                            }
                                        }
                                        HwStage::Vs | HwStage::Ms | HwStage::Ps => {
                                            let stage = match host.stage {
                                                HwStage::Vs => "vertex",
                                                HwStage::Ms => "mesh",
                                                HwStage::Ps => "pixel",
                                                _ => unreachable!(),
                                            };
                                            if winmac_gpu::pipeline::Prebuild::warm_shader_ir(stage, container).is_ok() {
                                                metal_counts[0].fetch_add(1, Ordering::Relaxed);
                                            } else {
                                                metal_counts[3].fetch_add(1, Ordering::Relaxed);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                tracing::debug!(
                                    hash = %&hash.to_hex()[..16],
                                    ms = one.elapsed().as_millis() as u64,
                                    cached,
                                    ok = done.is_ok(),
                                    "warm-up"
                                );
                            }
                        })
                    })
                    .collect();
                let producer = s.spawn(|| {
                    let _ = crate::discovery::visit_with_total(
                        path,
                        |est| total.store(est, Ordering::Release),
                        |bytes| {
                            discovered.fetch_add(1, Ordering::Relaxed);
                            tx.send(bytes.into_owned()).is_ok()
                        },
                    );
                    drop(tx);
                });
                let [c, t, r] = &counts;
                report_streaming(
                    path,
                    &total,
                    &discovered,
                    "containers",
                    &taken,
                    started,
                    &producer,
                    &workers,
                    || {
                        let n = |a: &AtomicUsize| a.load(Ordering::Relaxed);
                        let mut text = format!(
                            "; all files so far: {} cached, {} translated, {} refused",
                            n(c),
                            n(t),
                            n(r)
                        );
                        if warm_metal {
                            text.push_str(&format!(
                                "; metal: {} IR, {} compute",
                                n(&metal_counts[0]),
                                n(&metal_counts[1])
                            ));
                        }
                        text
                    },
                );
            });
        }
    }
    let [cached, translated, refused] = counts.map(AtomicUsize::into_inner);
    let skipped = skipped.into_inner().unwrap_or_else(|e| e.into_inner());
    let bytes: u64 = walkdir::WalkDir::new(&dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    println!("cache        {} ({} MB)", dir.display(), bytes >> 20);
    println!(
        "containers   {} in {:.1} s: {cached} already cached, {translated} translated, {refused} refused",
        cached + translated + refused,
        started.elapsed().as_secs_f64()
    );
    if !skipped.is_empty() {
        let mut by_count: Vec<_> = skipped.into_iter().collect();
        by_count.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
        for (reason, (count, sample)) in by_count {
            println!("  skipped    {count:>5}  {reason} (e.g. {sample})");
        }
    }
    let mut metal_ran = true;
    if warm_metal {
        winmac_gpu::pipeline::save_pipeline_cache();
        let [ir_warmed, cs_built, cs_cached, metal_failed] = metal_counts.map(AtomicUsize::into_inner);
        println!(
            "metal        {ir_warmed} graphics IR warmed, {cs_built} compute PSOs built, {cs_cached} compute cached, {metal_failed} failed"
        );
        metal_ran = metal_stage_ran(ir_warmed + cs_built + cs_cached, metal_failed);
        if let Some(summary) = winmac_gpu::pipeline::metal_archive_summary() {
            println!("metal_archive {summary}");
        }
    }
    if let Some(path) = stamp.filter(|_| cached + translated > 0 && bytes > 0 && metal_ran) {
        std::fs::write(path, WARM_DONE)?;
    }
    if pipelines {
        crate::prebuild::run(&paths, threads, false)?;
    }
    Ok(())
}

/// Shows on stderr how far `workers` are through `file`'s `jobs` (`next`
/// hands them out) until they finish: on a terminal one line rewritten
/// every second, else a line every 10 s; then the file's last line.
pub(crate) fn report<T>(
    file: &Path,
    jobs: usize,
    what: &str,
    next: &AtomicUsize,
    started: std::time::Instant,
    workers: &[std::thread::ScopedJoinHandle<'_, T>],
    extra: impl Fn() -> String,
) {
    use std::io::IsTerminal;
    if workers.is_empty() {
        return;
    }
    let terminal = std::io::stderr().is_terminal();
    let live = terminal || std::env::var_os("WINMAC_PREWARM").is_some();
    let every = std::time::Duration::from_secs(if live { 1 } else { 10 });
    let line = || {
        // `next` counts jobs handed out; a worker still running holds one.
        let busy = workers.iter().filter(|w| !w.is_finished()).count();
        let taken = next.load(Ordering::Relaxed).min(jobs);
        let done = taken.saturating_sub(busy);
        format!(
            "{}: {done} of {jobs} {what} ({}%), {:.0} s{}",
            file.display(),
            done * 100 / jobs.max(1),
            started.elapsed().as_secs_f64(),
            extra()
        )
    };
    let mut shown = std::time::Instant::now();
    while !workers.iter().all(|w| w.is_finished()) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if shown.elapsed() >= every {
            shown = std::time::Instant::now();
            if terminal {
                eprint!("\r{}", line());
            } else {
                eprintln!("{}", line());
            }
        }
    }
    eprintln!("{}{}", if terminal { "\r" } else { "" }, line());
}

/// Like [`report`], but runs concurrently with a streaming discovery producer
/// so progress lines (and the macOS prewarm progress window) update while the
/// bounded channel is still being fed.
fn report_streaming<P, T>(
    file: &Path,
    total: &AtomicUsize,
    discovered: &AtomicUsize,
    what: &str,
    next: &AtomicUsize,
    started: std::time::Instant,
    producer: &std::thread::ScopedJoinHandle<'_, P>,
    workers: &[std::thread::ScopedJoinHandle<'_, T>],
    extra: impl Fn() -> String,
) {
    use std::io::IsTerminal;
    if workers.is_empty() {
        return;
    }
    let terminal = std::io::stderr().is_terminal();
    let live = terminal || std::env::var_os("WINMAC_PREWARM").is_some();
    let every = std::time::Duration::from_secs(if live { 1 } else { 10 });
    let format_line = |final_line: bool| -> Option<String> {
        let jobs = if final_line {
            discovered.load(Ordering::Acquire)
        } else {
            total
                .load(Ordering::Acquire)
                .max(discovered.load(Ordering::Acquire))
        };
        if jobs == 0 {
            return None;
        }
        let busy = if final_line {
            0
        } else {
            workers.iter().filter(|w| !w.is_finished()).count()
        };
        let taken = next.load(Ordering::Relaxed).min(jobs);
        let done = if final_line {
            jobs
        } else {
            taken.saturating_sub(busy)
        };
        let pct = if final_line {
            100
        } else {
            (done * 100 / jobs.max(1)).min(99)
        };
        Some(format!(
            "{}: {done} of {jobs} {what} ({pct}%), {:.0} s{}",
            file.display(),
            started.elapsed().as_secs_f64(),
            extra()
        ))
    };
    let mut shown = std::time::Instant::now();
    while !producer.is_finished() || !workers.iter().all(|w| w.is_finished()) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if shown.elapsed() >= every {
            shown = std::time::Instant::now();
            if let Some(line) = format_line(false) {
                if terminal {
                    eprint!("\r{line}");
                } else {
                    eprintln!("{line}");
                }
            }
        }
    }
    if let Some(line) = format_line(true) {
        eprintln!("{}{line}", if terminal { "\r" } else { "" });
    }
}

#[cfg(windows)]
fn translate(
    source: &Source,
    path: &Path,
    seen: &Mutex<HashSet<blake3::Hash>>,
    t: &mut Tally,
    checks: &mut Checks,
) {
    let example = || format!("{}{}", path.display(), source.label());
    let Some(bytes) = source.bytes() else {
        return t.fail("corrupt record".into(), example);
    };
    t.containers += 1;
    let Ok(container) = Container::parse(&bytes) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    let Some(dxil) = container
        .part(FourCC::DXIL)
        .or(container.part(FourCC::ACCC))
        .map(|p| p.data)
    else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    if !lock(seen).insert(blake3::hash(dxil)) {
        t.duplicates += 1;
        return;
    }
    let programs = match native_programs(dxil) {
        Ok(p) => p,
        Err(e) => return t.fail(e.to_string(), example),
    };
    for p in programs {
        t.programs += 1;
        match winmac_shader::range::build(&p.patched_code(), p.wave64, p.vgprs) {
            Ok((program, structured)) => {
                t.translated += 1;
                t.instructions += program.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
                // Per-lane descriptors are traced on the per-lane form; its
                // failure is listed after the resources' and I/O's.
                let lanes = structured.as_ref().ok();
                let res = match resource::track(&program, &p.layout, p.stage, lanes) {
                    Ok(r) => {
                        tally_resources(&p, &r, t);
                        Some(r)
                    }
                    Err(ShaderError::Unsupported { offset, what }) => {
                        t.fail(format!("resources: {what}"), || {
                            format!("{} {:?} at {offset:#x}", example(), p.stage)
                        });
                        None
                    }
                    Err(e) => {
                        t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                let graphics = matches!(p.stage, HwStage::Vs | HwStage::Ps);
                let compute = p.stage == HwStage::Cs;
                let mut raised = None;
                if graphics || compute || p.stage == HwStage::Ms {
                    t.io_programs += usize::from(graphics);
                    match io::raise(&program, &p) {
                        Ok(r) => {
                            if graphics {
                                tally_io(&r, t);
                            }
                            raised = Some(r);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("I/O: {what}"), || {
                                format!("{} {:?} at {offset:#x}", example(), p.stage)
                            }),
                        Err(e) => t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage)),
                    }
                }
                let structured = match structured {
                    Ok(s) => {
                        tally_structured(&program, &s, t);
                        Some(s)
                    }
                    Err(e) => {
                        let reason = match e {
                            ShaderError::Unsupported { what, .. } => format!("structure: {what}"),
                            ShaderError::Isa { reason, .. } => format!("structure: {reason}"),
                            e => e.to_string(),
                        };
                        t.fail(reason, || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                if let (Some(r), Some(i), Some(s)) = (res, raised, structured) {
                    let label = || format!("{} {:?}", example(), p.stage);
                    *counter(t, p.stage, 0) += 1;
                    let marks = emit::Options {
                        view_marks: true,
                        host_wave32: checks.wave32,
                        halves_local: checks.halves_local[0],
                        halves_shared_lds: checks.halves_local[1],
                        lds_order: checks.lds_order,
                        halves_exchange: checks.exchange,
                        halves_walk: checks.walk,
                        halves_across: checks.across,
                        wide_loads: checks.wide,
                        lds_rounds: checks.lds_rounds,
                        halves_whole_wave: checks.whole_wave,
                        descriptor_as_data: winmac_gpu::shader_cache::descriptor_as_data(),
                        code_table_loads: winmac_gpu::shader_cache::code_table_loads(),
                        ..Default::default()
                    };
                    let _ = (emit::uav_size_queries(), emit::code_table_loads());
                    let emitted = emit::emit_with(&container, &p, &program, &s, &i, &r, marks);
                    let sizes = emit::uav_size_queries();
                    if t.list && emit::code_table_loads() > 0 {
                        t.lines.push(format!(
                            "{}  buffer loads of the code's constant table ({})",
                            label(),
                            if marks.code_table_loads { "read" } else { "missing values" }
                        ));
                    }
                    match emitted {
                        Ok(shader) => {
                            *counter(t, p.stage, 1) += 1;
                            // The other source of sizes: descriptors the
                            // program reads only as numbers, which the host
                            // fills in (`HostShader::view_addresses`).
                            if t.list && shader.view_addresses {
                                t.lines.push(format!(
                                    "{}  descriptors read only as numbers (the host's view table)",
                                    label()
                                ));
                            }
                            if sizes != [0; 2] {
                                let k = usize::from(sizes[1] != 0) * (1 + usize::from(sizes[0] != 0));
                                t.uav_sizes[k] += 1;
                                if t.list {
                                    t.lines.push(format!(
                                        "{}  sizes of writable images: {} from descriptors, {} by query",
                                        label(),
                                        sizes[0],
                                        sizes[1]
                                    ));
                                }
                            }
                            check(shader, t, checks, label);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("emit: {what}"), || {
                                format!("{} at {offset:#x}", label())
                            }),
                        Err(e) => t.fail(format!("emit: {e}"), label),
                    }
                }
            }
            Err(e) => {
                let reason = match e {
                    ShaderError::Unsupported { what, .. } => format!("unsupported: {what}"),
                    e => e.to_string(),
                };
                t.fail(reason, || format!("{} {:?}", example(), p.stage));
            }
        }
    }
}

/// Validates an emitted shader if asked to.
#[cfg(windows)]
fn check(
    mut shader: emit::HostShader,
    t: &mut Tally,
    checks: &mut Checks,
    label: impl Fn() -> String,
) {
    if let Some(keep) = &checks.keep {
        lock(keep).push((label(), shader.clone()));
    }
    // `WINMAC_EMIT_DUMP` with `--list`: every emitted shader as a file.
    if t.list
        && let Ok(dir) = std::env::var("WINMAC_EMIT_DUMP")
    {
        let name: String = label()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::write(
            format!("{dir}/{}.dxil", &name[name.len().saturating_sub(100)..]),
            &shader.dxil,
        );
    }
    if let Some((h, stub_ps)) = &checks.host {
        let made = match shader.stage {
            HwStage::Vs => h.pipeline(&shader, stub_ps).map(drop),
            HwStage::Cs => h.compute_pipeline(&shader).map(drop),
            HwStage::Ms => h.mesh_pipeline(&shader, stub_ps).map(drop),
            _ => host::stub_vs(&shader).and_then(|vs| h.pipeline(&vs, &shader).map(drop)),
        };
        match made {
            Ok(()) => {
                *counter(t, shader.stage, 3) += 1;
                if t.list {
                    t.lines.push(format!("{}  pipeline created", label()));
                }
            }
            Err(e) => t.fail(format!("pipeline: {e}"), &label),
        }
    }
    let Some(v) = checks.validator.as_mut() else {
        if t.list && checks.host.is_none() {
            t.lines.push(format!("{}  emitted", label()));
        }
        return;
    };
    match v.validate(&mut shader.dxil) {
        Ok(()) => {
            *counter(t, shader.stage, 2) += 1;
            if t.list {
                t.lines.push(format!("{}  validated", label()));
            }
        }
        Err(text) => {
            let first = text
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or(text.lines().next().unwrap_or(""))
                .to_owned();
            if let Ok(dir) = std::env::var("WINMAC_EMIT_DUMP") {
                let n = t
                    .failed
                    .get(&format!("validator: {first}"))
                    .map_or(0, |f| f.0);
                if n < 3 {
                    let name = format!(
                        "{dir}/{}_{n}",
                        first
                            .chars()
                            .filter(char::is_ascii_alphanumeric)
                            .take(40)
                            .collect::<String>()
                    );
                    let _ = std::fs::write(format!("{name}.dxil"), &shader.dxil);
                    let _ = std::fs::write(format!("{name}.txt"), format!("{}\n{text}", label()));
                }
            }
            t.fail(format!("validator: {first}"), label);
        }
    }
}

/// Emission counts of `stage`'s kind: 0 programs, 1 emitted, 2 validated,
/// 3 pipelines.
#[cfg(windows)]
fn counter(t: &mut Tally, stage: HwStage, k: usize) -> &mut usize {
    let [a, b, c, d] = match stage {
        HwStage::Cs => [
            &mut t.cs_programs,
            &mut t.cs_emitted,
            &mut t.cs_validated,
            &mut t.cs_pipelines,
        ],
        HwStage::Ms => [
            &mut t.ms_programs,
            &mut t.ms_emitted,
            &mut t.ms_validated,
            &mut t.ms_pipelines,
        ],
        _ => [
            &mut t.emit_programs,
            &mut t.emitted,
            &mut t.validated,
            &mut t.pipelines,
        ],
    };
    [a, b, c, d].into_iter().nth(k).expect("0 to 3")
}

#[cfg(windows)]
fn tally_io(r: &io::Io, t: &mut Tally) {
    t.io_raised += 1;
    for (_, i) in &r.interps {
        match i {
            io::Interp::Interpolated { .. } => t.interpolated += 1,
            io::Interp::Vertex { .. } => t.vertex_values += 1,
        }
    }
    for e in &r.exports {
        let kind = match e.target {
            io::Target::Color(_) => "color",
            io::Target::Depth => "depth",
            io::Target::Null => "null",
            io::Target::Position(_) => "position",
            io::Target::Param { .. } => "param",
            io::Target::Unread => "unread param",
            io::Target::Primitive => "primitive",
            io::Target::PrimitiveParam { .. } => "primitive param",
        };
        *t.exports.entry(kind).or_default() += 1;
        t.compressed += usize::from(e.compressed);
    }
}

#[cfg(windows)]
fn tally_resources(p: &NativeProgram, r: &resource::Resources, t: &mut Tally) {
    t.tracked += 1;
    t.scalar += r.scalar.len();
    t.dynamic += r.scalar.iter().filter(|s| s.1.dynamic.is_some()).count();
    let address = |load| r.scalar.iter().find(|s| s.0 == load).map(|s| s.1);
    let mut traced = HashSet::new();
    for leaf in r.descriptors.iter().flat_map(|d| d.source.leaves()) {
        let a = match *leaf {
            resource::Source::Loaded { load, .. } | resource::Source::Fetched { load, .. } => {
                t.loaded += 1;
                address(load)
            }
            resource::Source::Built { address, .. } => {
                t.built += 1;
                t.dynamic += usize::from(address.dynamic.is_some());
                Some(address)
            }
            resource::Source::Constant(_) => {
                t.constant += 1;
                None
            }
            resource::Source::Phi { .. }
            | resource::Source::Select { .. }
            | resource::Source::Lanes { .. }
            | resource::Source::LanePhi { .. } => {
                unreachable!("leaves are no phis, selects or per-lane choices")
            }
        };
        // Heaps hold dynamic resources, which no used entry lists; code
        // tables and title memory are no root parameter.
        if let Some(a) = a
            && a.param < p.layout.len()
            && !matches!(
                p.layout[a.param].root,
                RootType::ResourceHeap | RootType::SamplerHeap
            )
        {
            traced.insert(p.layout[a.param].user_data);
        }
    }
    // Root constants are listed as a CBV, read straight from the SGPRs.
    traced.extend(
        r.params
            .iter()
            .map(|&(_, param, _)| &p.layout[param])
            .filter(|l| l.root == RootType::Constants)
            .map(|l| l.user_data),
    );
    let listed: HashSet<u8> = p.used.iter().map(|u| u.user_data).collect();
    t.used += p.used.len();
    // Immediate samplers are literals in the code: the distinct sampler
    // values (decoded) are matched against the listed entries, which do not
    // say which value is whose.
    let mut values: Vec<emit::StaticSampler> = Vec::new();
    for d in r
        .descriptors
        .iter()
        .filter(|d| d.role == resource::Role::Sampler)
    {
        for leaf in d.source.leaves() {
            if let resource::Source::Constant(words) = leaf
                && let Ok(w) = <[u32; 4]>::try_from(&words[..words.len().min(4)])
            {
                let s = emit::StaticSampler::from_words(w);
                if !values.contains(&s) {
                    values.push(s);
                }
            }
        }
    }
    // Engines often declare equal samplers at several registers, so equal
    // values may stand for several entries, but never more values than
    // entries.
    let immediate = p
        .used
        .iter()
        .filter(|u| u.root == RootType::ImmediateSampler)
        .count();
    let samplers_match = !values.is_empty() && values.len() <= immediate;
    let matched = |u: &&winmac_shader::UsedResource| {
        if u.root == RootType::ImmediateSampler {
            samplers_match
        } else {
            traced.contains(&u.user_data)
        }
    };
    for u in p.used.iter().filter(|u| !matched(u)) {
        *t.untraced_used
            .entry(format!("{:?} via {:?}", u.kind, u.root))
            .or_default() += 1;
    }
    t.unlisted += traced.difference(&listed).count();
}

#[cfg(windows)]
fn tally_structured(program: &ir::Program, s: &structure::Structured, t: &mut Tally) {
    t.structured += 1;
    for (block, guards) in program.blocks.iter().zip(&s.guards) {
        t.vector += block
            .insts
            .iter()
            .filter(|i| i.read(ir::Reg::S(ir::EXEC)).is_some())
            .count();
        for &g in guards.iter().flatten() {
            t.guarded += 1;
            let support = s.bools.support(g);
            t.opaque += usize::from(support.iter().any(|a| matches!(a, Atom::Opaque(_))));
        }
    }
    for exit in &s.exits {
        if let LaneExit::Branch { when, .. } = *exit {
            if s.bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
            {
                t.uniform_branches += 1;
            } else {
                t.lane_branches += 1;
            }
        }
    }
}

/// The worker threads to use: `--jobs`, else one per core.
fn thread_count(jobs: Option<usize>) -> usize {
    jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()))
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod warm_tests {
    #[test]
    fn a_metal_stage_of_failures_only_is_not_done() {
        assert!(!super::metal_stage_ran(0, 25_693));
        assert!(super::metal_stage_ran(23_012, 3));
        assert!(super::metal_stage_ran(0, 0));
    }
}

#[cfg(all(test, windows))]
mod tests {
    /// Shader dumps are game-derived, so a dump directory in the repo is refused.
    #[test]
    fn emit_dump_inside_repo_is_refused() {
        // SAFETY: no other test in this binary touches the environment.
        unsafe { std::env::set_var("WINMAC_EMIT_DUMP", env!("CARGO_MANIFEST_DIR")) };
        let missing = std::env::temp_dir().join("winmac-translate-no-such-dir");
        let err = super::run(vec![missing], false, false, false, Some(1), false).unwrap_err();
        // SAFETY: as above; unset so a later test's `run` is not refused.
        unsafe { std::env::remove_var("WINMAC_EMIT_DUMP") };
        assert!(
            matches!(
                err.downcast_ref(),
                Some(winmac_core::PolicyError::InsideRepo { .. })
            ),
            "{err}"
        );
    }
}
