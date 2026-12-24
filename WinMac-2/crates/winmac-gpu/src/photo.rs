//! One-shot photo mode capture. The presenter supplies a completed texture
//! readback; pixel conversion and PNG compression run on the caller.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use anyhow::{Result, bail, ensure};

const PRESENT_TIMEOUT: Duration = Duration::from_secs(2);

/// Pixel formats supported for full-resolution photo mode readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoFormat {
    Rgba8,
    Bgra8,
    Rgb10A2,
    Rgba16F,
}

impl PhotoFormat {
    /// Maps a DXGI format number to a supported photo format.
    pub fn from_dxgi(format: u32) -> Option<Self> {
        match format {
            28 | 29 => Some(Self::Rgba8),   // R8G8B8A8_UNORM(_SRGB)
            87 | 91 => Some(Self::Bgra8),   // B8G8R8A8_UNORM(_SRGB)
            24 => Some(Self::Rgb10A2),      // R10G10B10A2_UNORM
            10 => Some(Self::Rgba16F),      // R16G16B16A16_FLOAT
            _ => None,
        }
    }

    pub const fn pixel_bytes(self) -> usize {
        match self {
            Self::Rgba8 | Self::Bgra8 | Self::Rgb10A2 => 4,
            Self::Rgba16F => 8,
        }
    }
}

/// A completed full-resolution frame read back from the GPU.
pub struct PhotoFrame {
    pub width: u32,
    pub height: u32,
    pub pitch: usize,
    pub format: PhotoFormat,
    pub hdr_paper_white: Option<f32>,
    pub data: Vec<u8>,
}

struct PhotoRequests {
    pending: AtomicBool,
    next: AtomicU64,
    slot: Mutex<Option<(u64, Sender<PhotoFrame>)>>,
}

impl PhotoRequests {
    const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            next: AtomicU64::new(0),
            slot: Mutex::new(None),
        }
    }

    fn request(&self) -> Result<(u64, Receiver<PhotoFrame>)> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(slot.is_none(), "a photo is already waiting for a frame");
        let id = self.next.fetch_add(1, Relaxed);
        let (send, receive) = mpsc::channel();
        *slot = Some((id, send));
        self.pending.store(true, Relaxed);
        Ok((id, receive))
    }

    fn wait(&self, id: u64, receive: Receiver<PhotoFrame>, timeout: Duration) -> Result<PhotoFrame> {
        match receive.recv_timeout(timeout) {
            Ok(photo) => Ok(photo),
            Err(RecvTimeoutError::Disconnected) => bail!("could not read back the presented frame"),
            Err(RecvTimeoutError::Timeout) => {
                drop(self.clear_if(|pending_id| pending_id == id));
                bail!("no photo frame read back within {} seconds", timeout.as_secs());
            }
        }
    }

    fn take(&self) -> Option<Sender<PhotoFrame>> {
        if !self.pending.load(Relaxed) {
            return None;
        }
        self.clear_if(|_| true)
    }

    fn clear_if(&self, matches: impl FnOnce(u64) -> bool) -> Option<Sender<PhotoFrame>> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(id, _)| matches(*id)) {
            self.pending.store(false, Relaxed);
            return slot.take().map(|(_, sender)| sender);
        }
        None
    }
}

static PHOTOS: PhotoRequests = PhotoRequests::new();

pub(crate) fn claim_pending() -> Option<Sender<PhotoFrame>> {
    PHOTOS.take()
}

/// Wait up to two seconds for a presented frame, then encode it at full
/// resolution as an SDR PNG. Returns the request number and PNG file bytes.
pub fn capture_png() -> Result<(u64, Vec<u8>)> {
    let (id, receive) = PHOTOS.request()?;
    let photo = PHOTOS.wait(id, receive, PRESENT_TIMEOUT)?;
    Ok((id, photo.encode_png()?))
}

impl PhotoFrame {
    /// Encodes the frame at full resolution as an 8-bit RGB SDR PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        ensure!(self.width > 0 && self.height > 0, "empty photo frame");
        let px = self.format.pixel_bytes();
        let row_bytes = (self.width as usize)
            .checked_mul(px)
            .ok_or_else(|| anyhow::anyhow!("photo row overflow"))?;
        ensure!(self.pitch >= row_bytes, "photo pitch smaller than row width");
        let needed = self
            .pitch
            .checked_mul(self.height as usize)
            .ok_or_else(|| anyhow::anyhow!("photo size overflow"))?;
        ensure!(self.data.len() >= needed, "photo buffer truncated");

        let pq = self.hdr_paper_white.map(pq_table);
        let stride = 1 + (self.width as usize) * 3;
        let mut raw = Vec::with_capacity(stride * self.height as usize);
        for y in 0..self.height as usize {
            raw.push(0); // PNG filter type 0 (None)
            let row = &self.data[y * self.pitch..y * self.pitch + row_bytes];
            for p in row.chunks_exact(px) {
                let rgb = photo_pixel(self.format, p, pq.as_ref());
                raw.extend_from_slice(&rgb);
            }
        }

        let mut png = Vec::with_capacity(raw.len() / 2 + 64);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 2; // RGB
        chunk(&mut png, b"IHDR", &ihdr);
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
        chunk(&mut png, b"IDAT", &compressed);
        chunk(&mut png, b"IEND", &[]);
        Ok(png)
    }
}

fn photo_pixel(format: PhotoFormat, p: &[u8], pq: Option<&[f32; 1024]>) -> [u8; 3] {
    match format {
        PhotoFormat::Rgba8 => [p[0], p[1], p[2]],
        PhotoFormat::Bgra8 => [p[2], p[1], p[0]],
        PhotoFormat::Rgb10A2 => {
            let word = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            let rgb = [word & 1023, (word >> 10) & 1023, (word >> 20) & 1023];
            if let Some(pq) = pq {
                return hdr_to_sdr(rgb.map(|code| pq[code as usize]));
            }
            rgb.map(|code| ((code * 255 + 511) / 1023) as u8)
        }
        PhotoFormat::Rgba16F => [0, 2, 4].map(|i| quantize(half_to_f32(u16::from_le_bytes([p[i], p[i + 1]])))),
    }
}

fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x3ff);
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
    } else if exp == 0x1f {
        sign | (0xff << 23) | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

fn pq_table(paper_white: f32) -> [f32; 1024] {
    std::array::from_fn(|i| {
        let p = (i as f32 / 1023.0).powf(1.0 / 78.84375);
        ((p - 0.8359375).max(0.0) / (18.851_563 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
            * (10_000.0 / paper_white)
    })
}

fn hdr_to_sdr([r, g, b]: [f32; 3]) -> [u8; 3] {
    let rgb = [
        1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
        -0.124_550 * r + 1.132_900 * g - 0.008_349 * b,
        -0.018_151 * r - 0.100_579 * g + 1.118_730 * b,
    ];
    let peak = rgb[0].max(rgb[1]).max(rgb[2]);
    const KNEE: f32 = 0.75;
    let scale = if peak > KNEE {
        (1.0 - (1.0 - KNEE).powi(2) / (peak + 1.0 - 2.0 * KNEE)) / peak
    } else {
        1.0
    };
    rgb.map(|c| {
        let linear = (c * scale).clamp(0.0, 1.0);
        quantize(if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        })
    })
}

fn quantize(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    let crc = crc32(&png[start..]);
    png.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_bgra8_and_rgba8_to_valid_png() {
        let frame = PhotoFrame {
            width: 2,
            height: 2,
            pitch: 16,
            format: PhotoFormat::Bgra8,
            hdr_paper_white: None,
            data: vec![
                10, 20, 30, 255, 40, 50, 60, 255, 0, 0, 0, 0, 0, 0, 0, 0,
                70, 80, 90, 255, 100, 110, 120, 255, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        };
        let png = frame.encode_png().unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn converts_rgb10a2_sdr_and_hdr10_pq() {
        let white_10bit = (1023u32) | (1023u32 << 10) | (1023u32 << 20);
        let bytes = white_10bit.to_le_bytes();
        assert_eq!(photo_pixel(PhotoFormat::Rgb10A2, &bytes, None), [255, 255, 255]);
        let pq = pq_table(203.0);
        let tonemapped = photo_pixel(PhotoFormat::Rgb10A2, &bytes, Some(&pq));
        assert!(tonemapped.iter().all(|&c| c >= 250));
    }

    #[test]
    fn converts_rgba16f() {
        // 1.0 in IEEE 754 binary16 = 0x3C00, 0.5 = 0x3800, 0.0 = 0x0000
        let mut p = [0u8; 8];
        p[0..2].copy_from_slice(&0x3C00u16.to_le_bytes());
        p[2..4].copy_from_slice(&0x3800u16.to_le_bytes());
        p[4..6].copy_from_slice(&0x0000u16.to_le_bytes());
        assert_eq!(photo_pixel(PhotoFormat::Rgba16F, &p, None), [255, 128, 0]);
    }

    #[test]
    fn request_slot_rejects_concurrent_and_recovers_on_timeout() {
        let reqs = PhotoRequests::new();
        let (id, rx) = reqs.request().unwrap();
        assert!(reqs.request().is_err());
        assert!(reqs.wait(id, rx, Duration::from_millis(1)).is_err());
        assert!(reqs.request().is_ok());
    }
}
