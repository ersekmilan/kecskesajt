//! Persistent on-disk DirectStorage decode store (`WINMAC_DSTORAGE_STORE=1`,
//! off by default).
//!
//! Caches decoded BCPack (including zlib+BCPack) and plain-ZLIB file-backed
//! payloads in `<cache_dir>/dstorage-store/` (`data.bin` + `index.bin`) so
//! repeat runs skip Rosetta 2 CPU decompression. Uses a 16-shard `RwLock`
//! in-memory index, BLAKE3 keys, CRC32 payload verification, batched background
//! writes (`WRITE_BATCH_MAX = 32` or `16 MiB`), and per-kind byte caps (default
//! 4 GiB each, configurable via `WINMAC_DSTORAGE_STORE_BCPACK_MB` and
//! `WINMAC_DSTORAGE_STORE_ZLIB_MB`).
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;

use super::dscache::FileId;

const SHARDS: usize = 16;
const INDEX_MAGIC: &[u8; 8] = b"WMDS0001";
const RECORD_BYTES: usize = 56;
const WRITE_QUEUE_CAP: usize = 128;
const WRITE_BATCH_MAX: usize = 32;
const WRITE_BATCH_BYTES: usize = 16 << 20;
const DEFAULT_CAP_MB: u64 = 4096;
const MIN_CAP_MB: u64 = 64;
const MAX_CAP_MB: u64 = 32768;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    BcPack = 1,
    Zlib = 2,
}

impl Kind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::BcPack),
            2 => Some(Self::Zlib),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    len: u32,
    crc32: u32,
}

struct WriteJob {
    key: [u8; 32],
    kind: Kind,
    crc32: u32,
    payload: Vec<u8>,
}

struct Shared {
    shards: [RwLock<HashMap<[u8; 32], Entry>>; SHARDS],
    data_reader: File,
    bcpack_bytes: AtomicU64,
    zlib_bytes: AtomicU64,
    bcpack_cap: u64,
    zlib_cap: u64,
    hits: AtomicU64,
    misses: AtomicU64,
    corrupt: AtomicU64,
}

impl Shared {
    fn shard_of(key: &[u8; 32]) -> usize {
        usize::from(key[0]) & (SHARDS - 1)
    }

    fn over_cap(&self, kind: Kind, extra: u64) -> bool {
        match kind {
            Kind::BcPack => self.bcpack_bytes.load(Relaxed).saturating_add(extra) > self.bcpack_cap,
            Kind::Zlib => self.zlib_bytes.load(Relaxed).saturating_add(extra) > self.zlib_cap,
        }
    }

    fn note_stored(&self, kind: Kind, bytes: u64) {
        match kind {
            Kind::BcPack => {
                self.bcpack_bytes.fetch_add(bytes, Relaxed);
            }
            Kind::Zlib => {
                self.zlib_bytes.fetch_add(bytes, Relaxed);
            }
        }
    }
}

pub(crate) struct Store {
    shared: Arc<Shared>,
    tx: SyncSender<WriteJob>,
}

impl Store {
    fn open(dir: &Path, bcpack_cap: u64, zlib_cap: u64) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let data_path = dir.join("data.bin");
        let index_path = dir.join("index.bin");

        let mut data_writer = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&data_path)?;
        let data_len = data_writer.metadata()?.len();
        data_writer.seek(SeekFrom::End(0))?;

        let data_reader = OpenOptions::new().read(true).open(&data_path)?;

        let mut index_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&index_path)?;

        let shards: [RwLock<HashMap<[u8; 32], Entry>>; SHARDS] =
            std::array::from_fn(|_| RwLock::new(HashMap::new()));
        let mut bcpack_bytes = 0u64;
        let mut zlib_bytes = 0u64;

        let index_len = index_file.metadata()?.len();
        if index_len == 0 {
            index_file.write_all(INDEX_MAGIC)?;
            index_file.flush()?;
        } else {
            let mut raw = Vec::new();
            index_file.read_to_end(&mut raw)?;
            if raw.len() >= INDEX_MAGIC.len() && &raw[..INDEX_MAGIC.len()] == INDEX_MAGIC {
                let body = &raw[INDEX_MAGIC.len()..];
                let valid_records = body.len() / RECORD_BYTES;
                for chunk in body[..valid_records * RECORD_BYTES].chunks_exact(RECORD_BYTES) {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(&chunk[0..32]);
                    let offset = u64::from_le_bytes(chunk[32..40].try_into().unwrap());
                    let len = u32::from_le_bytes(chunk[40..44].try_into().unwrap());
                    let crc32 = u32::from_le_bytes(chunk[44..48].try_into().unwrap());
                    let Some(kind) = Kind::from_u8(chunk[48]) else {
                        continue;
                    };
                    if offset.saturating_add(u64::from(len)) > data_len {
                        continue;
                    }
                    let shard = Shared::shard_of(&key);
                    let inserted = shards[shard]
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, Entry { offset, len, crc32 })
                        .is_none();
                    if inserted {
                        match kind {
                            Kind::BcPack => bcpack_bytes += u64::from(len),
                            Kind::Zlib => zlib_bytes += u64::from(len),
                        }
                    }
                }
                let valid_end = (INDEX_MAGIC.len() + valid_records * RECORD_BYTES) as u64;
                if valid_end < index_len {
                    index_file.set_len(valid_end)?;
                }
                index_file.seek(SeekFrom::End(0))?;
            } else {
                // Unrecognized or truncated header: reset both files cleanly.
                data_writer.set_len(0)?;
                data_writer.seek(SeekFrom::Start(0))?;
                index_file.set_len(0)?;
                index_file.seek(SeekFrom::Start(0))?;
                index_file.write_all(INDEX_MAGIC)?;
                index_file.flush()?;
            }
        }

        let shared = Arc::new(Shared {
            shards,
            data_reader,
            bcpack_bytes: AtomicU64::new(bcpack_bytes),
            zlib_bytes: AtomicU64::new(zlib_bytes),
            bcpack_cap,
            zlib_cap,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            corrupt: AtomicU64::new(0),
        });

        let (tx, rx) = mpsc::sync_channel(WRITE_QUEUE_CAP);
        let worker_shared = shared.clone();
        let initial_offset = data_writer.metadata()?.len();
        let _ = thread::Builder::new()
            .name("winmac-dsstore".into())
            .spawn(move || {
                writer_loop(rx, worker_shared, data_writer, index_file, initial_offset);
            });

        Ok(Self { shared, tx })
    }

    pub(crate) fn contains(&self, key: &[u8; 32]) -> bool {
        let shard = Shared::shard_of(key);
        self.shared.shards[shard]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    pub(crate) fn read_into(&self, key: &[u8; 32], out: &mut [u8]) -> Option<usize> {
        let shard = Shared::shard_of(key);
        let entry = {
            let guard = self.shared.shards[shard]
                .read()
                .unwrap_or_else(|e| e.into_inner());
            *guard.get(key)?
        };
        let len = entry.len as usize;
        if len > out.len() {
            return None;
        }
        if read_exact_at(&self.shared.data_reader, entry.offset, &mut out[..len]).is_err() {
            self.shared.misses.fetch_add(1, Relaxed);
            return None;
        }
        if crc32(&out[..len]) != entry.crc32 {
            self.shared.corrupt.fetch_add(1, Relaxed);
            self.shared.shards[shard]
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key);
            return None;
        }
        self.shared.hits.fetch_add(1, Relaxed);
        Some(len)
    }

    pub(crate) fn put(&self, key: [u8; 32], kind: Kind, payload: &[u8]) {
        let Ok(len) = u32::try_from(payload.len()) else {
            return;
        };
        if len == 0 || self.shared.over_cap(kind, u64::from(len)) {
            return;
        }
        let shard = Shared::shard_of(&key);
        if self.shared.shards[shard]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key)
        {
            return;
        }
        let job = WriteJob {
            key,
            kind,
            crc32: crc32(payload),
            payload: payload.to_vec(),
        };
        let _ = self.tx.try_send(job);
    }
}

fn writer_loop(
    rx: Receiver<WriteJob>,
    shared: Arc<Shared>,
    mut data_file: File,
    mut index_file: File,
    mut data_offset: u64,
) {
    let mut batch: Vec<WriteJob> = Vec::with_capacity(WRITE_BATCH_MAX);
    let mut index_buf: Vec<u8> = Vec::with_capacity(WRITE_BATCH_MAX * RECORD_BYTES);
    loop {
        let Ok(first) = rx.recv() else {
            return;
        };
        batch.clear();
        let mut batch_bytes = first.payload.len();
        batch.push(first);
        while batch.len() < WRITE_BATCH_MAX && batch_bytes < WRITE_BATCH_BYTES {
            match rx.try_recv() {
                Ok(job) => {
                    batch_bytes += job.payload.len();
                    batch.push(job);
                }
                Err(_) => break,
            }
        }
        index_buf.clear();
        let mut published: Vec<([u8; 32], Kind, Entry)> = Vec::with_capacity(batch.len());
        let mut io_failed = false;
        for job in batch.drain(..) {
            let len = job.payload.len() as u64;
            if shared.over_cap(job.kind, len) {
                continue;
            }
            let offset = data_offset;
            if data_file.write_all(&job.payload).is_err() {
                io_failed = true;
                break;
            }
            data_offset = data_offset.saturating_add(len);
            let mut rec = [0u8; RECORD_BYTES];
            rec[0..32].copy_from_slice(&job.key);
            rec[32..40].copy_from_slice(&offset.to_le_bytes());
            rec[40..44].copy_from_slice(&(job.payload.len() as u32).to_le_bytes());
            rec[44..48].copy_from_slice(&job.crc32.to_le_bytes());
            rec[48] = job.kind as u8;
            index_buf.extend_from_slice(&rec);
            published.push((
                job.key,
                job.kind,
                Entry {
                    offset,
                    len: job.payload.len() as u32,
                    crc32: job.crc32,
                },
            ));
        }
        if io_failed || published.is_empty() {
            continue;
        }
        if data_file.flush().is_err()
            || index_file.write_all(&index_buf).is_err()
            || index_file.flush().is_err()
        {
            continue;
        }
        for (key, kind, entry) in published {
            let shard = Shared::shard_of(&key);
            let inserted = shared.shards[shard]
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, entry)
                .is_none();
            if inserted {
                shared.note_stored(kind, u64::from(entry.len));
            }
        }
    }
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

#[cfg(unix)]
fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for &b in bytes {
        c = table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

pub(crate) fn make_key(
    kind: Kind,
    file: &FileId,
    offset: u64,
    sizes: [u32; 3],
    flags: u64,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[kind as u8]);
    file.hash_into(&mut h);
    h.update(&offset.to_le_bytes());
    for s in sizes {
        h.update(&s.to_le_bytes());
    }
    h.update(&flags.to_le_bytes());
    *h.finalize().as_bytes()
}

fn parse_cap(var: &str) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_MB)
        .clamp(MIN_CAP_MB, MAX_CAP_MB)
        << 20
}

fn store_dir() -> Option<PathBuf> {
    winmac_core::Config::load()
        .ok()?
        .cache_subdir("dstorage-store")
        .ok()
}

/// `WINMAC_DSTORAGE_STORE=1` (off by default): persistent on-disk decode store
/// for BCPack and plain-ZLIB DirectStorage payloads.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WINMAC_DSTORAGE_STORE").is_some_and(|v| v == "1"))
}

pub(crate) fn global() -> Option<&'static Store> {
    if !on() {
        return None;
    }
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let dir = store_dir()?;
            let bcpack_cap = parse_cap("WINMAC_DSTORAGE_STORE_BCPACK_MB");
            let zlib_cap = parse_cap("WINMAC_DSTORAGE_STORE_ZLIB_MB");
            match Store::open(&dir, bcpack_cap, zlib_cap) {
                Ok(store) => {
                    tracing::info!(
                        dir = %dir.display(),
                        bcpack_mb = bcpack_cap >> 20,
                        zlib_mb = zlib_cap >> 20,
                        "WINMAC_DSTORAGE_STORE=1: persistent DirectStorage decode store enabled"
                    );
                    Some(store)
                }
                Err(error) => {
                    tracing::warn!(%error, "dstorage store: failed to open; continuing without disk cache");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for_key(store: &Store, key: &[u8; 32], out: &mut [u8]) -> Option<usize> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(n) = store.read_into(key, out) {
                return Some(n);
            }
            thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn round_trip_persists_across_reopen_and_detects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let file_id = FileId::new("G:\\data\\chunk.rpf", 12345, 99);
        let key = make_key(Kind::Zlib, &file_id, 4096, [100, 0, 12], 1);
        let payload = b"hello world!";
        {
            let store = Store::open(dir.path(), 1 << 20, 1 << 20).unwrap();
            store.put(key, Kind::Zlib, payload);
            let mut buf = vec![0u8; payload.len()];
            assert_eq!(wait_for_key(&store, &key, &mut buf), Some(payload.len()));
            assert_eq!(&buf, payload);
        }
        // Reopen and verify persistence from index.bin + data.bin.
        {
            let store = Store::open(dir.path(), 1 << 20, 1 << 20).unwrap();
            let mut buf = vec![0u8; payload.len()];
            assert_eq!(store.read_into(&key, &mut buf), Some(payload.len()));
            assert_eq!(&buf, payload);
        }
        // Corrupt a byte in data.bin and verify CRC32 rejection.
        {
            let mut raw = std::fs::read(dir.path().join("data.bin")).unwrap();
            raw[0] ^= 0xFF;
            std::fs::write(dir.path().join("data.bin"), raw).unwrap();
            let store = Store::open(dir.path(), 1 << 20, 1 << 20).unwrap();
            let mut buf = vec![0u8; payload.len()];
            assert_eq!(store.read_into(&key, &mut buf), None);
        }
    }

    #[test]
    fn over_cap_skips_storage() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), 8, 8).unwrap();
        let file_id = FileId::new("G:\\data\\big.rpf", 999, 1);
        let key = make_key(Kind::BcPack, &file_id, 0, [16, 0, 16], 2);
        store.put(key, Kind::BcPack, &[0x55u8; 16]);
        thread::sleep(Duration::from_millis(30));
        let mut buf = [0u8; 16];
        assert_eq!(store.read_into(&key, &mut buf), None);
    }
}
