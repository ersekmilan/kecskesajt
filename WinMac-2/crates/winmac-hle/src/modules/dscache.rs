//! Opt-in sharded in-memory LRU cache for DirectStorage file decompression
//! (`WINMAC_DSTORAGE_MEMCACHE=1` for BCPack / zlib+BCPack requests,
//! `WINMAC_DSTORAGE_MEMCACHE_ZLIB=1` for an isolated zlib-only pool).
//!
//! Both switches default to off so low-RAM Macs incur zero extra memory or
//! metadata overhead unless opted in. Budgets default to 256 MiB per enabled
//! pool (`WINMAC_DSTORAGE_MEMCACHE_MB`, `WINMAC_DSTORAGE_MEMCACHE_ZLIB_MB`,
//! clamped to 32..=4096 MiB) and are split evenly across 16 independent shards.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, UNIX_EPOCH};

/// Independent LRU shards per cache pool.
pub(crate) const SHARDS: usize = 16;
const DEFAULT_MB: u64 = 256;
const MIN_MB: u64 = 32;
const MAX_MB: u64 = 4096;

/// `WINMAC_DSTORAGE_MEMCACHE=1` (off by default): cache decoded file-backed
/// BCPack (and zlib+BCPack) DirectStorage results.
pub(crate) fn bcpack_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("WINMAC_DSTORAGE_MEMCACHE").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                mb = bcpack_budget_bytes() >> 20,
                "WINMAC_DSTORAGE_MEMCACHE=1: DirectStorage BCPack decompression cache enabled"
            );
        }
        on
    })
}

/// `WINMAC_DSTORAGE_MEMCACHE_ZLIB=1` (off by default): cache decoded
/// file-backed zlib-only DirectStorage results in an isolated pool so
/// high-volume zlib reads do not evict BCPack entries.
pub(crate) fn zlib_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("WINMAC_DSTORAGE_MEMCACHE_ZLIB").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                mb = zlib_budget_bytes() >> 20,
                "WINMAC_DSTORAGE_MEMCACHE_ZLIB=1: DirectStorage zlib decompression cache enabled"
            );
        }
        on
    })
}

pub(crate) fn any_on() -> bool {
    bcpack_on() || zlib_on()
}

/// `WINMAC_DSTORAGE_MEMCACHE_CHECK=1` (off by default): decode cache hits
/// anyway, verify the cached bytes match, and drop mismatches.
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WINMAC_DSTORAGE_MEMCACHE_CHECK").is_some_and(|v| v == "1"))
}

fn parse_budget_bytes(var: &str) -> u64 {
    let mb = std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MB)
        .clamp(MIN_MB, MAX_MB);
    mb << 20
}

fn bcpack_budget_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| parse_budget_bytes("WINMAC_DSTORAGE_MEMCACHE_MB"))
}

fn zlib_budget_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| parse_budget_bytes("WINMAC_DSTORAGE_MEMCACHE_ZLIB_MB"))
}

/// Identity of an opened file for cache keying: normalized path, byte size,
/// and modification timestamp in nanoseconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileId {
    name: Arc<str>,
    size: u64,
    modified: u64,
}

impl FileId {
    pub(crate) fn new(name: &str, size: u64, modified: u64) -> Self {
        Self {
            name: name.replace('/', "\\").to_ascii_lowercase().into(),
            size,
            modified,
        }
    }

    pub(crate) fn from_file(name: &str, file: &std::fs::File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64);
        Some(Self::new(name, meta.len(), modified))
    }

    pub(crate) fn hash_into(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&(self.name.len() as u64).to_le_bytes());
        hasher.update(self.name.as_bytes());
        hasher.update(&self.size.to_le_bytes());
        hasher.update(&self.modified.to_le_bytes());
    }
}

/// Everything that determines a cached DirectStorage decode output.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    file: FileId,
    offset: u64,
    /// `[source_size, intermediate_size, destination_size]`.
    sizes: [u32; 3],
    options: u64,
}

impl Key {
    pub(crate) fn new(file: &FileId, offset: u64, sizes: [u32; 3], options: u64) -> Self {
        Self {
            file: file.clone(),
            offset,
            sizes,
            options,
        }
    }

    #[inline]
    fn shard(&self) -> usize {
        let mix = self.offset ^ self.file.size.rotate_left(17) ^ self.file.modified.rotate_left(31);
        ((mix.wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 60) as usize % SHARDS
    }
}

#[derive(Default)]
struct Shard {
    map: HashMap<Key, (Arc<[u8]>, u64)>,
    order: BTreeMap<u64, Key>,
    tick: u64,
    bytes: u64,
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    hit_bytes: AtomicU64,
    kept: AtomicU64,
    evicted: AtomicU64,
    mismatches: AtomicU64,
}

/// Sharded LRU byte cache pool.
pub(crate) struct Pool {
    shards: Box<[Mutex<Shard>]>,
    share: u64,
    counters: Counters,
    last_log: Mutex<Instant>,
}

impl Pool {
    pub(crate) fn new(budget_bytes: u64) -> Self {
        let shards = (0..SHARDS)
            .map(|_| Mutex::new(Shard::default()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            shards,
            share: (budget_bytes / SHARDS as u64).max(1),
            counters: Counters::default(),
            last_log: Mutex::new(Instant::now()),
        }
    }

    pub(crate) fn get(&self, key: &Key) -> Option<Arc<[u8]>> {
        let mut shard = self.shards[key.shard()]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (bytes, old_tick) = match shard.map.get(key) {
            Some((b, t)) => (Arc::clone(b), *t),
            None => {
                self.counters.misses.fetch_add(1, Relaxed);
                return None;
            }
        };
        shard.tick = shard.tick.wrapping_add(1);
        let new_tick = shard.tick;
        shard.order.remove(&old_tick);
        shard.order.insert(new_tick, key.clone());
        if let Some(entry) = shard.map.get_mut(key) {
            entry.1 = new_tick;
        }
        self.counters.hits.fetch_add(1, Relaxed);
        self.counters
            .hit_bytes
            .fetch_add(bytes.len() as u64, Relaxed);
        Some(bytes)
    }

    pub(crate) fn insert(&self, key: Key, bytes: &[u8]) {
        let len = bytes.len() as u64;
        if len == 0 || len > self.share {
            return;
        }
        let payload: Arc<[u8]> = Arc::from(bytes);
        let mut evicted_payloads: Vec<Arc<[u8]>> = Vec::new();
        let mut delta_kept: i64 = 0;
        let mut evicted_count: u64 = 0;

        {
            let mut shard = self.shards[key.shard()]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((old, old_tick)) = shard.map.remove(&key) {
                shard.order.remove(&old_tick);
                let old_len = old.len() as u64;
                shard.bytes = shard.bytes.saturating_sub(old_len);
                delta_kept -= old_len as i64;
                evicted_payloads.push(old);
            }
            while shard.bytes + len > self.share {
                let Some((&oldest_tick, oldest_key)) = shard.order.iter().next() else {
                    break;
                };
                let oldest_key = oldest_key.clone();
                shard.order.remove(&oldest_tick);
                if let Some((old, _)) = shard.map.remove(&oldest_key) {
                    let old_len = old.len() as u64;
                    shard.bytes = shard.bytes.saturating_sub(old_len);
                    delta_kept -= old_len as i64;
                    evicted_count += 1;
                    evicted_payloads.push(old);
                }
            }
            shard.tick = shard.tick.wrapping_add(1);
            let tick = shard.tick;
            shard.order.insert(tick, key.clone());
            shard.map.insert(key, (payload, tick));
            shard.bytes += len;
            delta_kept += len as i64;
        }

        drop(evicted_payloads);
        if delta_kept >= 0 {
            self.counters.kept.fetch_add(delta_kept as u64, Relaxed);
        } else {
            self.counters.kept.fetch_sub((-delta_kept) as u64, Relaxed);
        }
        if evicted_count > 0 {
            self.counters.evicted.fetch_add(evicted_count, Relaxed);
        }
    }

    pub(crate) fn remove(&self, key: &Key) {
        let removed = {
            let mut shard = self.shards[key.shard()]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            shard.map.remove(key).map(|(old, old_tick)| {
                shard.order.remove(&old_tick);
                let old_len = old.len() as u64;
                shard.bytes = shard.bytes.saturating_sub(old_len);
                (old, old_len)
            })
        };
        if let Some((old, old_len)) = removed {
            drop(old);
            self.counters.kept.fetch_sub(old_len, Relaxed);
        }
    }

    pub(crate) fn note_mismatch(&self) {
        self.counters.mismatches.fetch_add(1, Relaxed);
    }

    pub(crate) fn maybe_log(&self, label: &str) {
        let Ok(mut last) = self.last_log.try_lock() else {
            return;
        };
        if last.elapsed().as_secs() < 60 {
            return;
        }
        *last = Instant::now();
        drop(last);
        let hits = self.counters.hits.load(Relaxed);
        let misses = self.counters.misses.load(Relaxed);
        if hits == 0 && misses == 0 {
            return;
        }
        let hit_mb = self.counters.hit_bytes.load(Relaxed) as f64 / (1024.0 * 1024.0);
        let kept_mb = self.counters.kept.load(Relaxed) as f64 / (1024.0 * 1024.0);
        let evicted = self.counters.evicted.load(Relaxed);
        let mismatches = self.counters.mismatches.load(Relaxed);
        tracing::info!(
            pool = label,
            hits,
            misses,
            hit_mb = format_args!("{hit_mb:.1}"),
            kept_mb = format_args!("{kept_mb:.1}"),
            evicted,
            mismatches,
            "dstorage memcache"
        );
    }
}

pub(crate) fn bcpack_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(bcpack_budget_bytes()))
}

pub(crate) fn zlib_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(zlib_budget_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_miss_and_file_metadata_invalidation() {
        let pool = Pool::new(64 * 1024);
        let f1 = FileId::new("C:/Data/Pack.rpf", 1000, 42);
        let f1_norm = FileId::new("c:\\data\\pack.rpf", 1000, 42);
        let f1_changed = FileId::new("C:/Data/Pack.rpf", 1000, 43);

        let k1 = Key::new(&f1, 0x1000, [64, 0, 128], 0x2);
        let k1_norm = Key::new(&f1_norm, 0x1000, [64, 0, 128], 0x2);
        let k1_changed = Key::new(&f1_changed, 0x1000, [64, 0, 128], 0x2);

        assert!(pool.get(&k1).is_none());
        pool.insert(k1.clone(), &[0x5a; 128]);
        assert_eq!(pool.get(&k1_norm).as_deref(), Some(&[0x5a; 128][..]));
        assert!(pool.get(&k1_changed).is_none());
        assert_eq!(pool.counters.hits.load(Relaxed), 1);
        assert_eq!(pool.counters.misses.load(Relaxed), 2);
        assert_eq!(pool.counters.hit_bytes.load(Relaxed), 128);

        pool.remove(&k1);
        assert!(pool.get(&k1).is_none());
        assert_eq!(pool.counters.kept.load(Relaxed), 0);
    }

    #[test]
    fn lru_eviction_and_oversized_skip() {
        // 16 shards * 64 bytes/shard = 1024 bytes total.
        let pool = Pool::new(1024);
        let file = FileId::new("pack.bin", 2048, 1);

        // Oversized entry (> 64 B share) is skipped without evicting.
        let big = Key::new(&file, 0, [10, 0, 100], 1);
        pool.insert(big.clone(), &[7u8; 100]);
        assert!(pool.get(&big).is_none());

        // Find three keys that hash to the same shard.
        let mut same_shard = Vec::new();
        for n in 0..1024u64 {
            let k = Key::new(&file, n * 64, [16, 0, 32], 2);
            if k.shard() == 0 {
                same_shard.push(k);
                if same_shard.len() == 3 {
                    break;
                }
            }
        }
        assert_eq!(same_shard.len(), 3);

        pool.insert(same_shard[0].clone(), &[1u8; 32]);
        pool.insert(same_shard[1].clone(), &[2u8; 32]);
        // Touch key 0 so key 1 becomes least recently used.
        assert_eq!(pool.get(&same_shard[0]).as_deref(), Some(&[1u8; 32][..]));
        // Inserting key 2 (32 B) must evict key 1 and keep keys 0 and 2.
        pool.insert(same_shard[2].clone(), &[3u8; 32]);
        assert_eq!(pool.get(&same_shard[0]).as_deref(), Some(&[1u8; 32][..]));
        assert!(pool.get(&same_shard[1]).is_none());
        assert_eq!(pool.get(&same_shard[2]).as_deref(), Some(&[3u8; 32][..]));
        assert_eq!(pool.counters.evicted.load(Relaxed), 1);
        assert_eq!(pool.counters.kept.load(Relaxed), 64);
    }
}
