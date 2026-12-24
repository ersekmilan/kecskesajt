//! Windowed streaming discovery of shader containers (`DXBC` and `SGD5`).
//!
//! Scans large archives in 1 MiB windows and reads only coalesced candidate
//! spans, avoiding multi-gigabyte RAM spikes when prewarming or prebuilding
//! shaders. An archive can carry its `SGD5` signature after its records, and
//! packed records are emitted ahead of raw containers regardless of offset.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use memchr::memmem;
use winmac_game::{sgd5, shaderpack};
use winmac_shader::Container;

use crate::shader::MAX_FILE;

const BLOCK: usize = 1 << 20;
const MAX_DXBC_PARTS: usize = 256;

// Cover a marker at the last byte of a block, including the preceding kind and
// size in an SGD5 record or the rest of a raw DXBC header.
const BEFORE: usize = 6;
const AFTER: usize = 31;

fn reserve(buf: &mut Vec<u8>, size: usize) -> io::Result<()> {
    buf.try_reserve_exact(size)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))
}

fn cover(spans: &mut Vec<Range<usize>>, bytes: Range<usize>) {
    if let Some(last) = spans.last_mut()
        && (bytes.start < last.end || bytes.end - last.start <= BLOCK)
    {
        last.end = last.end.max(bytes.end);
    } else {
        spans.push(bytes);
    }
}

fn visit_slice(data: &[u8], packed: bool, emit: &mut impl FnMut(Cow<'_, [u8]>) -> bool) -> bool {
    if packed {
        return sgd5::unpacked(data).all(|bytes| emit(Cow::Owned(bytes)));
    }
    for at in memmem::find_iter(data, b"DXBC") {
        if Container::parse(&data[at..]).is_ok() {
            let size = data
                .get(at + 0x18..at + 0x1c)
                .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
            let slice = &data[at..(at + size).min(data.len())];
            if !emit(Cow::Borrowed(slice)) {
                return false;
            }
        }
    }
    true
}

/// Streams shader containers from `path` without reading multi-gigabyte
/// archives whole into memory. Calls `on_total` with the estimated container
/// count before emitting the first container so streaming progress reporters
/// can display determinate progress while workers run. Stops as soon as `emit`
/// returns `false`.
pub(crate) fn visit_with_total(
    path: &Path,
    mut on_total: impl FnMut(usize),
    mut emit: impl FnMut(Cow<'_, [u8]>) -> bool,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_FILE {
        return Ok(());
    }
    let len = len as usize;
    if len <= BLOCK {
        let mut data = Vec::new();
        reserve(&mut data, len)?;
        file.take(len as u64).read_to_end(&mut data)?;
        let is_sgd5 = sgd5::is_sgd5(&data);
        let packed_count = if is_sgd5 {
            sgd5::records(&data).len()
        } else {
            0
        };
        let raw_count = memmem::find_iter(&data, b"DXBC")
            .filter(|&at| Container::parse(&data[at..]).is_ok())
            .count();
        on_total(packed_count + raw_count);
        if is_sgd5 && !visit_slice(&data, true, &mut emit) {
            return Ok(());
        }
        visit_slice(&data, false, &mut emit);
        return Ok(());
    }
    scan(&mut file, len, on_total, emit)
}

/// Streams shader containers from `path` without reading multi-gigabyte
/// archives whole into memory. Stops as soon as `emit` returns `false`.
#[cfg(test)]
pub(crate) fn visit(path: &Path, emit: impl FnMut(Cow<'_, [u8]>) -> bool) -> io::Result<()> {
    visit_with_total(path, |_| {}, emit)
}

/// Windowed check for whether `path` starts with a shader pack or contains any
/// `SGD5` database or plausible `DXBC` header, avoiding full-file reads of
/// unrelated archives during pipeline prebuild.
pub(crate) fn has_shader_or_pack(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 || len > MAX_FILE {
        return Ok(false);
    }
    let mut len = len as usize;
    let mut buf = Vec::new();
    reserve(&mut buf, len.min(BLOCK + BEFORE + AFTER))?;
    let mut previous = 0usize;
    let mut start = 0usize;
    while start < len {
        let left = start.saturating_sub(BEFORE);
        let right = (start + BLOCK + AFTER).min(len);
        buf.drain(..left - previous);
        previous = left;
        let need = right - left - buf.len();
        if file.by_ref().take(need as u64).read_to_end(&mut buf)? < need {
            len = left + buf.len();
        }
        if start == 0 && buf.starts_with(shaderpack::MAGIC) {
            return Ok(true);
        }
        if sgd5::is_sgd5(&buf) {
            return Ok(true);
        }
        let until = (start + BLOCK).min(len);
        let from = start - left;
        let markers = &buf[from..(until - left + 3).min(buf.len())];
        for pos in memmem::find_iter(markers, b"DXBC") {
            let at = start + pos;
            if len - at >= 32 {
                let word = from + pos + 24;
                if word + 8 <= buf.len() {
                    let size = u32::from_le_bytes(buf[word..word + 4].try_into().unwrap()) as usize;
                    let parts =
                        u32::from_le_bytes(buf[word + 4..word + 8].try_into().unwrap()) as usize;
                    if (32..=len - at).contains(&size)
                        && parts <= MAX_DXBC_PARTS
                        && parts <= (size - 32) / 4
                    {
                        return Ok(true);
                    }
                }
            }
        }
        start = until;
    }
    Ok(false)
}

fn scan(
    input: &mut (impl Read + Seek),
    mut len: usize,
    mut on_total: impl FnMut(usize),
    mut emit: impl FnMut(Cow<'_, [u8]>) -> bool,
) -> io::Result<()> {
    let mut raw = Vec::new();
    let mut packed = Vec::new();
    let mut raw_est = 0usize;
    let mut packed_est = 0usize;
    let mut archive = false;
    let mut buf = Vec::new();
    reserve(&mut buf, len.min(BLOCK + BEFORE + AFTER))?;
    let mut previous = 0;
    let mut start = 0usize;
    while start < len {
        let left = start.saturating_sub(BEFORE);
        let right = (start + BLOCK + AFTER).min(len);
        buf.drain(..left - previous);
        previous = left;
        let need = right - left - buf.len();
        if input.by_ref().take(need as u64).read_to_end(&mut buf)? < need {
            len = left + buf.len();
        }
        let until = (start + BLOCK).min(len);
        let data = &buf[..];
        archive = archive || sgd5::is_sgd5(data);
        let from = start - left;
        let markers = &data[from..(until - left + 3).min(data.len())];
        for pos in memmem::find_iter(markers, b"DXBC") {
            let at = start + pos;
            if len - at >= 32 {
                let word = from + pos + 24;
                if word + 8 <= data.len() {
                    let size =
                        u32::from_le_bytes(data[word..word + 4].try_into().unwrap()) as usize;
                    let parts =
                        u32::from_le_bytes(data[word + 4..word + 8].try_into().unwrap()) as usize;
                    if (32..=len - at).contains(&size)
                        && parts <= MAX_DXBC_PARTS
                        && parts <= (size - 32) / 4
                    {
                        raw_est += 1;
                        cover(&mut raw, at..at + size);
                    }
                }
            }
        }
        for (offset, size) in sgd5::record_headers(data) {
            let at = left + offset;
            if (start..until).contains(&at) && size <= len - at {
                packed_est += 1;
                cover(&mut packed, at - BEFORE..at + size);
            }
        }
        start = until;
    }

    on_total(raw_est + if archive { packed_est } else { 0 });

    for (spans, is_packed) in [(&packed, true), (&raw, false)] {
        if is_packed && !archive {
            continue;
        }
        for range in spans {
            if range.start >= len {
                break;
            }
            input.seek(SeekFrom::Start(range.start as u64))?;
            let size = range.end.min(len) - range.start;
            buf.clear();
            reserve(&mut buf, size)?;
            if input.by_ref().take(size as u64).read_to_end(&mut buf)? < size {
                len = range.start + buf.len();
            }
            if !visit_slice(&buf, is_packed, &mut emit) {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::sources;
    use std::io::Cursor;

    fn scan_all(input: &mut (impl Read + Seek), len: usize) -> Vec<Vec<u8>> {
        let mut got = Vec::new();
        scan(
            input,
            len,
            |_| {},
            |bytes| {
                got.push(bytes.into_owned());
                true
            },
        )
        .unwrap();
        got
    }

    const PACKED: &[u8] =
        b"\x00\x32\x17\0\0\0\xe7\xdc\x0d\0\x17\0\0\0\x20\0\0\0\x73\x89\x70\x72\x66\xc0\x02\x14\xa0\x34\x00";

    fn raw(id: u8, size: usize) -> Vec<u8> {
        let mut data = vec![0; size];
        data[..4].copy_from_slice(b"DXBC");
        data[4] = id;
        data[24..28].copy_from_slice(&(size as u32).to_le_bytes());
        data
    }

    fn compare(data: &[u8]) -> Vec<Vec<u8>> {
        let expected: Vec<_> = sources(data)
            .into_iter()
            .filter_map(|source| {
                let bytes = source.bytes()?.into_owned();
                let size = bytes
                    .get(0x18..0x1c)
                    .map_or(bytes.len(), |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
                Some(bytes[..size.min(bytes.len())].to_vec())
            })
            .collect();
        let got = scan_all(&mut Cursor::new(data), data.len());
        assert_eq!(got, expected);
        got
    }

    #[test]
    fn packed_records_precede_raw_and_can_stop_both_scan_paths() -> io::Result<()> {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "winmac-discovery-mixed-{}-{nonce}",
            std::process::id()
        ));
        for padding in [0, BLOCK] {
            let mut data = raw(1, 32);
            data.extend_from_slice(PACKED);
            data.extend_from_slice(PACKED);
            data.resize(data.len() + padding, 0);
            data.extend_from_slice(b"SGD5");
            std::fs::write(&path, data)?;
            let mut ids = Vec::new();
            visit(&path, |bytes| {
                ids.push(bytes[4]);
                false
            })?;
            assert_eq!(ids, [0]);
            ids.clear();
            visit(&path, |bytes| {
                ids.push(bytes[4]);
                true
            })?;
            std::fs::remove_file(&path)?;
            assert_eq!(ids, [0, 0, 1]);
        }
        Ok(())
    }

    #[test]
    fn split_headers_and_late_archive_magic_keep_packed_then_raw_order() {
        for offset in [
            BLOCK - 31,
            BLOCK - 3,
            BLOCK - 1,
            BLOCK,
            BLOCK + 1,
            BLOCK + 5,
        ] {
            let mut data = vec![0; 3 * BLOCK + 2];
            data[..32].copy_from_slice(&raw(1, 32));
            data[offset..offset + 32].copy_from_slice(&raw(2, 32));
            let start = BLOCK + offset - BEFORE;
            data[start..start + PACKED.len()].copy_from_slice(PACKED);
            data[3 * BLOCK - 2..].copy_from_slice(b"SGD5");
            let got = compare(&data);
            assert_eq!(got, [raw(0, 32), raw(1, 32), raw(2, 32)]);
            data[3 * BLOCK - 2] = 0;
            assert_eq!(compare(&data).len(), 2);
        }
    }

    #[test]
    fn visit_with_total_reports_before_emit() -> io::Result<()> {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "winmac-discovery-total-{}-{nonce}",
            std::process::id()
        ));
        for padding in [0, BLOCK] {
            let mut data = raw(1, 32);
            data.extend_from_slice(PACKED);
            data.extend_from_slice(PACKED);
            data.resize(data.len() + padding, 0);
            data.extend_from_slice(b"SGD5");
            std::fs::write(&path, &data)?;
            let reported = std::cell::Cell::new(None);
            let emitted = std::cell::Cell::new(0usize);
            visit_with_total(
                &path,
                |est| {
                    assert_eq!(emitted.get(), 0, "on_total must fire before first emit");
                    reported.set(Some(est));
                },
                |_| {
                    assert!(reported.get().is_some(), "on_total must fire before emit");
                    emitted.set(emitted.get() + 1);
                    true
                },
            )?;
            std::fs::remove_file(&path)?;
            assert_eq!(reported.get(), Some(3));
            assert_eq!(emitted.get(), 3);
        }
        Ok(())
    }
}
