//! `WINMAC_SHADER_SOURCE_HASH`: what the translator is built from (this
//! crate's sources, manifest and build script, the workspace's lock file
//! and the compiler's version), for caches of translations
//! (`winmac_shader::SOURCE_HASH`).
//!
//! The lock file is hashed without the version lines of the workspace's
//! own crates: a release that only raises the version number changes
//! those lines and nothing the translator is made of, and with them in
//! the hash every such release emptied the translation cache (all shaders
//! translated again, with the stutter of a first start). Their sources
//! are hashed themselves where they matter; the versions of the crates
//! from outside stay in.

use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};

fn main() {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let mut files = vec![
        dir.join("Cargo.toml"),
        dir.join("build.rs"),
        dir.join("../../Cargo.lock"),
    ];
    sources(&dir.join("src"), &mut files);
    files.sort();
    // SipHash with fixed keys: stable for one compiler, whose version is
    // hashed too.
    let mut h = DefaultHasher::new();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = std::process::Command::new(rustc).arg("-vV").output();
    h.write(&version.map(|o| o.stdout).unwrap_or_default());
    for f in &files {
        let name = f
            .strip_prefix(&dir)
            .unwrap_or(f)
            .to_string_lossy()
            .replace('\\', "/");
        h.write(name.as_bytes());
        let bytes = std::fs::read(f).unwrap_or_default();
        if f.file_name().is_some_and(|n| n == "Cargo.lock") {
            h.write(lock_without_own_versions(&String::from_utf8_lossy(&bytes)).as_bytes());
        } else {
            h.write(&bytes);
        }
    }
    for watched in ["src", "Cargo.toml", "build.rs", "../../Cargo.lock"] {
        println!("cargo:rerun-if-changed={watched}");
    }
    println!(
        "cargo:rustc-env=WINMAC_SHADER_SOURCE_HASH={:016x}",
        h.finish()
    );
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The lock file's text without the `version` line of each package that
/// has no `source` line (the workspace's own crates).
fn lock_without_own_versions(lock: &str) -> String {
    let mut out = String::with_capacity(lock.len());
    for (i, block) in lock.split("[[package]]").enumerate() {
        if i > 0 {
            out.push_str("[[package]]");
        }
        let own = i > 0 && !block.lines().any(|l| l.starts_with("source = "));
        for line in block.split_inclusive('\n') {
            if !(own && line.starts_with("version = ")) {
                out.push_str(line);
            }
        }
    }
    out
}
