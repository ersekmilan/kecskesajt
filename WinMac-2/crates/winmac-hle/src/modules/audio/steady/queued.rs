//! Optional WinMac spatial output for 48 kHz static float objects.
//! The title owns each plane between Begin and End. Only interleaved,
//! owned packets cross the thread boundary. The worker opens and releases
//! every WASAPI interface on its own COM thread. Wine stays unmodified.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, HANDLE,
};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, StructuredStorage::PROPVARIANT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{BOOL, GUID, PCWSTR, Result, implement};

mod reserve;
use reserve::Reserve;

pub(super) const FRAMES: u32 = 256;
const LIMIT: usize = 8;
const STEP: Duration = Duration::from_nanos(5_333_333);
const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
type Packet = Box<[f32]>;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("WINMAC_SPATIAL_QUEUE").as_deref() == Ok("1"))
}

// SAFETY: caller supplies a valid object format for the duration of this call.
pub(super) unsafe fn supports(fmt: *const WAVEFORMATEX) -> bool {
    if fmt.is_null() {
        return false;
    }
    // SAFETY: read the common packed header before inspecting the extension.
    let f = unsafe { fmt.read_unaligned() };
    f.nSamplesPerSec == 48000
        && f.nChannels == 1
        && f.nBlockAlign == 4
        && f.wBitsPerSample == 32
        && (f.wFormatTag == 3
            || (f.wFormatTag == 0xfffe && f.cbSize >= 22
            // SAFETY: cbSize covers the complete extensible format.
            && unsafe { fmt.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned().SubFormat } == FLOAT))
}

// Ascending WAVEFORMATEXTENSIBLE speaker bits, irrespective of spatial enum order.
const SPEAKERS: [(AudioObjectType, u32); 13] = [
    (AudioObjectType_FrontLeft, 1),
    (AudioObjectType_FrontRight, 2),
    (AudioObjectType_FrontCenter, 4),
    (AudioObjectType_LowFrequency, 8),
    (AudioObjectType_BackLeft, 16),
    (AudioObjectType_BackRight, 32),
    (AudioObjectType_BackCenter, 256),
    (AudioObjectType_SideLeft, 512),
    (AudioObjectType_SideRight, 1024),
    (AudioObjectType_TopFrontLeft, 4096),
    (AudioObjectType_TopFrontRight, 16384),
    (AudioObjectType_TopBackLeft, 32768),
    (AudioObjectType_TopBackRight, 131072),
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Msg {
    Data(Packet),
    Control(Action, mpsc::SyncSender<Result<()>>),
    Quit,
}
#[derive(Clone, Copy)]
enum Action {
    Start,
    Stop,
    Reset,
}

struct Mix {
    planes: Box<[[f32; FRAMES as usize]]>,
    active: u32,
    packet: Option<Packet>,
    free: mpsc::Receiver<Packet>,
}

#[implement(ISpatialAudioObjectRenderStream)]
struct Stream {
    kinds: Vec<AudioObjectType>,
    mix: Arc<Mutex<Mix>>,
    tx: mpsc::SyncSender<Msg>,
    worker: Option<JoinHandle<()>>,
}

impl Stream {
    fn control(&self, action: Action) -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx.send(Msg::Control(action, tx)).map_err(|_| E_FAIL)?;
        rx.recv().map_err(|_| E_FAIL)?
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

// SAFETY: params comes from ActivateSpatialAudioStream. Copy everything
// borrowed before returning, including a duplicate of the caller's event.
pub(super) unsafe fn open(
    device: &IMMDevice,
    params: *const PROPVARIANT,
) -> Result<Option<ISpatialAudioObjectRenderStream>> {
    if params.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: inspect the discriminant and length before reading the packed blob.
    let p = unsafe {
        let v = &(*params).Anonymous.Anonymous;
        if v.vt != VT_BLOB {
            return Err(E_INVALIDARG.into());
        }
        let b = v.Anonymous.blob;
        if b.pBlobData.is_null()
            || b.cbSize as usize != size_of::<SpatialAudioObjectRenderStreamActivationParams>()
        {
            return Err(E_INVALIDARG.into());
        }
        b.pBlobData
            .cast::<SpatialAudioObjectRenderStreamActivationParams>()
            .read_unaligned()
    };
    // SAFETY: the format is part of the caller's activation request.
    if !unsafe { supports(p.ObjectFormat) } {
        return Ok(None);
    }
    let mask = p.StaticObjectTypeMask.0;
    let mut speaker_mask = 0;
    let mut kinds = Vec::new();
    for (kind, speaker) in SPEAKERS {
        if mask & kind.0 != 0 {
            kinds.push(kind);
            speaker_mask |= speaker;
        }
    }
    if kinds.is_empty() || mask.count_ones() as usize != kinds.len() || p.MinDynamicObjectCount != 0
    {
        return Err(SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE.into());
    }
    // SAFETY: GetId allocates with CoTaskMemAlloc. DuplicateHandle creates
    // an independent event reference valid until the worker exits.
    let (id, event) = unsafe {
        let sid = device.GetId()?;
        let mut id = sid.as_wide().to_vec();
        id.push(0);
        CoTaskMemFree(Some(sid.0.cast()));
        let mut dup = HANDLE::default();
        let source_event = p.EventHandle;
        if source_event.is_invalid() {
            return Err(E_INVALIDARG.into());
        }
        DuplicateHandle(
            GetCurrentProcess(),
            p.EventHandle,
            GetCurrentProcess(),
            &mut dup,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )?;
        (id, OwnedHandle::from_raw_handle(dup.0))
    };
    let (tx, rx) = mpsc::sync_channel(LIMIT + 2);
    let (free_tx, free) = mpsc::sync_channel(LIMIT);
    for _ in 0..LIMIT {
        free_tx
            .send(vec![0.0; kinds.len() * FRAMES as usize].into_boxed_slice())
            .map_err(|_| E_FAIL)?;
    }
    let mix = Arc::new(Mutex::new(Mix {
        planes: vec![[0.; FRAMES as usize]; kinds.len()].into_boxed_slice(),
        active: 0,
        packet: None,
        free,
    }));
    let (ready, started) = mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("WinMac PCM".into())
        .spawn(move || {
            // SAFETY: the worker owns its COM apartment and only changes its own priority.
            let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if init.is_err() {
                let _ = ready.send(Err(init.into()));
                return;
            }
            // SAFETY: The pseudo-handle refers to this worker thread.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            let result = pump(&id, speaker_mask, &event, rx, free_tx, ready.clone());
            if let Err(err) = result {
                tracing::error!(?err, "WinMac PCM output failed");
                let _ = ready.try_send(Err(err));
                // A device failure must wake a waiting mixer so it sees the
                // disconnected queue and can release or reopen its stream.
                // SAFETY: the event duplicate remains owned here.
                unsafe {
                    let _ = SetEvent(HANDLE(event.as_raw_handle()));
                }
            }
            // SAFETY: all COM interfaces were dropped on return from pump.
            unsafe { CoUninitialize() };
        })
        .map_err(|_| E_FAIL)?;
    started.recv().map_err(|_| E_FAIL)??;
    Ok(Some(
        Stream {
            kinds,
            mix,
            tx,
            worker: Some(worker),
        }
        .into(),
    ))
}

fn pump(
    id: &[u16],
    mask: u32,
    event: &OwnedHandle,
    rx: mpsc::Receiver<Msg>,
    free: mpsc::SyncSender<Packet>,
    ready: mpsc::SyncSender<Result<()>>,
) -> Result<()> {
    let channels = mask.count_ones() as u16;
    let format = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 0xfffe,
            nChannels: channels,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * 4 * channels as u32,
            nBlockAlign: 4 * channels,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: mask,
        SubFormat: FLOAT,
    };
    // SAFETY: id is NUL terminated. COM and all client calls stay on this thread.
    let (client, render, capacity) = unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDevice(PCWSTR(id.as_ptr()))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_NOPERSIST,
            1_000_000,
            0,
            &raw const format.Format,
            None,
        )?;
        let render: IAudioRenderClient = client.GetService()?;
        let capacity = client.GetBufferSize()?;
        (client, render, capacity)
    };
    let mut reserve = Reserve::new(capacity, FRAMES, Instant::now());
    let mut limit = reserve.limit();
    if limit < FRAMES * 2 {
        return Err(AUDCLNT_E_BUFFER_TOO_LARGE.into());
    }
    tracing::info!(
        channels,
        mask,
        capacity,
        limit,
        "WinMac PCM ready (256 frames)"
    );
    ready.send(Ok(())).map_err(|_| E_FAIL)?;
    let mut waiting = VecDeque::<Packet>::with_capacity(LIMIT);
    let mut running = false;
    let mut playing = false;
    let mut next = Instant::now();
    let mut report = next;
    let mut sent = 0u64;
    let mut dry = 0u64;
    let mut peak = 0usize;
    let mut low_water = capacity;
    let mut starts = 0u64;
    loop {
        let msg = if !running {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            }
        };
        match msg {
            Some(Msg::Quit) => break,
            Some(Msg::Control(action, done)) => {
                // SAFETY: serialized with all sample writes, no outstanding WASAPI buffer.
                let result = unsafe {
                    match action {
                        Action::Start if running => Err(AUDCLNT_E_NOT_STOPPED.into()),
                        Action::Start => {
                            running = true;
                            next = Instant::now();
                            Ok(())
                        }
                        Action::Stop => {
                            let r = if playing { client.Stop() } else { Ok(()) };
                            if r.is_ok() {
                                playing = false;
                                running = false;
                            }
                            r
                        }
                        Action::Reset if running => Err(SPTLAUDCLNT_E_STREAM_NOT_STOPPED.into()),
                        Action::Reset => client.Reset().map(|_| {
                            reserve = Reserve::new(capacity, FRAMES, Instant::now());
                            limit = reserve.limit();
                            low_water = capacity;
                            for packet in waiting.drain(..) {
                                let _ = free.try_send(packet);
                            }
                        }),
                    }
                };
                let _ = done.send(result);
            }
            Some(Msg::Data(packet)) => {
                waiting.push_back(packet);
                peak = peak.max(waiting.len());
            }
            None => {}
        }
        if !running {
            continue;
        }
        // SAFETY: the only writer owns client and render. Each successful
        // GetBuffer receives one fully initialized packet and a ReleaseBuffer.
        let mut pad = unsafe { client.GetCurrentPadding()? };
        if playing {
            low_water = low_water.min(pad);
            if reserve.observe(pad, Instant::now()) {
                dry += 1;
            }
            // Let the endpoint keep consuming. The existing half-step requests
            // restore the reserve without a Stop/Start cycle on a short gap.
            limit = reserve.limit();
        }
        while pad + FRAMES <= limit && !waiting.is_empty() {
            // SAFETY: The worker holds no outstanding buffer on this client.
            let out = match unsafe { render.GetBuffer(FRAMES) } {
                Ok(out) => out,
                Err(err) if err.code() == AUDCLNT_E_BUFFER_TOO_LARGE => break,
                Err(err) => return Err(err),
            };
            let packet = waiting.pop_front().unwrap();
            // SAFETY: The packet holds FRAMES of the negotiated channel count.
            // The endpoint owns a separate buffer of exactly that size.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    packet.as_ptr().cast::<u8>(),
                    out,
                    size_of_val(&*packet),
                );
                render.ReleaseBuffer(FRAMES, 0)?;
            }
            free.try_send(packet).map_err(|_| E_FAIL)?;
            pad += FRAMES;
            sent += 1;
        }
        if !playing && pad >= limit - FRAMES {
            // SAFETY: This worker owns the primed, stopped client.
            unsafe {
                client.Start()?;
            }
            starts += 1;
            playing = true;
        }
        let now = Instant::now();
        if now >= next {
            if waiting.is_empty() {
                // SAFETY: the duplicated title event belongs to this worker.
                unsafe {
                    SetEvent(HANDLE(event.as_raw_handle()))?;
                }
            }
            if pad < limit - FRAMES && waiting.is_empty() {
                next = now + STEP / 2;
            } else {
                next += STEP;
                if next <= now {
                    next = now + STEP;
                }
            }
        }
        if now >= report {
            tracing::info!(
                sent,
                pad,
                peak,
                dry,
                playing,
                limit,
                low_water,
                starts,
                "WinMac PCM queue"
            );
            low_water = capacity;
            report = now + Duration::from_secs(5);
        }
    }
    tracing::info!(sent, peak, dry, starts, limit, "WinMac PCM closed");
    if playing {
        // SAFETY: The client is running and has no outstanding writes.
        unsafe {
            client.Stop()?;
        }
    }
    Ok(())
}

#[implement(ISpatialAudioObject)]
struct Plane {
    mix: Arc<Mutex<Mix>>,
    index: usize,
    kind: AudioObjectType,
}
impl Drop for Plane {
    fn drop(&mut self) {
        lock(&self.mix).active &= !(1 << self.index);
    }
}
impl ISpatialAudioObjectBase_Impl for Plane_Impl {
    fn GetBuffer(&self, out: *mut *mut u8, len: *mut u32) -> Result<()> {
        if out.is_null() || len.is_null() {
            return Err(E_POINTER.into());
        }
        let mut mix = lock(&self.mix);
        if mix.packet.is_none() {
            return Err(SPTLAUDCLNT_E_OUT_OF_ORDER.into());
        }
        // SAFETY: planes have stable addresses. Only the title writes the
        // samples until EndUpdatingAudioObjects. The worker never reads them.
        unsafe {
            *out = mix.planes[self.index].as_mut_ptr().cast();
            *len = FRAMES * 4;
        }
        Ok(())
    }
    fn SetEndOfStream(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn IsActive(&self) -> Result<BOOL> {
        Ok(true.into())
    }
    fn GetAudioObjectType(&self) -> Result<AudioObjectType> {
        Ok(self.kind)
    }
}
impl ISpatialAudioObject_Impl for Plane_Impl {
    fn SetPosition(&self, _: f32, _: f32, _: f32) -> Result<()> {
        Ok(())
    }
    fn SetVolume(&self, _: f32) -> Result<()> {
        Ok(())
    }
}
impl ISpatialAudioObjectRenderStream_Impl for Stream_Impl {
    fn ActivateSpatialAudioObject(&self, kind: AudioObjectType) -> Result<ISpatialAudioObject> {
        if kind == AudioObjectType_Dynamic {
            return Err(SPTLAUDCLNT_E_NO_MORE_OBJECTS.into());
        }
        let index = self
            .kinds
            .iter()
            .position(|k| *k == kind)
            .ok_or(SPTLAUDCLNT_E_STATIC_OBJECT_NOT_AVAILABLE)?;
        let mut mix = lock(&self.mix);
        if mix.active & (1 << index) != 0 {
            return Err(SPTLAUDCLNT_E_OBJECT_ALREADY_ACTIVE.into());
        }
        mix.active |= 1 << index;
        Ok(Plane {
            mix: self.mix.clone(),
            index,
            kind,
        }
        .into())
    }
}
impl ISpatialAudioObjectRenderStreamBase_Impl for Stream_Impl {
    fn GetAvailableDynamicObjectCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetService(&self, _: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if !out.is_null() {
            // SAFETY: this optional out parameter is writable when supplied.
            unsafe {
                *out = std::ptr::null_mut();
            }
        }
        Err(E_NOINTERFACE.into())
    }
    fn Start(&self) -> Result<()> {
        self.control(Action::Start)
    }
    fn Stop(&self) -> Result<()> {
        self.control(Action::Stop)
    }
    fn Reset(&self) -> Result<()> {
        let mix = lock(&self.mix);
        if mix.packet.is_some() {
            return Err(AUDCLNT_E_BUFFER_OPERATION_PENDING.into());
        }
        self.control(Action::Reset)
    }
    fn BeginUpdatingAudioObjects(&self, available: *mut u32, frames: *mut u32) -> Result<()> {
        if available.is_null() || frames.is_null() {
            return Err(E_POINTER.into());
        }
        let mut mix = lock(&self.mix);
        if mix.packet.is_some() {
            return Err(SPTLAUDCLNT_E_OUT_OF_ORDER.into());
        }
        let packet = mix
            .free
            .recv_timeout(Duration::from_millis(25))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => AUDCLNT_E_BUFFER_TOO_LARGE,
                mpsc::RecvTimeoutError::Disconnected => E_FAIL,
            })?;
        mix.packet = Some(packet);
        for plane in &mut mix.planes {
            plane.fill(0.);
        }
        // SAFETY: both caller-owned output pointers are non-null.
        unsafe {
            *available = 0;
            *frames = FRAMES;
        }
        Ok(())
    }
    fn EndUpdatingAudioObjects(&self) -> Result<()> {
        let mut mix = lock(&self.mix);
        let mut packet = mix.packet.take().ok_or(SPTLAUDCLNT_E_OUT_OF_ORDER)?;
        for (i, frame) in packet.chunks_exact_mut(mix.planes.len()).enumerate() {
            for (sample, plane) in frame.iter_mut().zip(mix.planes.iter()) {
                *sample = plane[i];
            }
        }
        self.tx.send(Msg::Data(packet)).map_err(|_| E_FAIL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_mono_float_objects_at_48_khz() {
        let mono = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 1,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // SAFETY: all non-null pointers refer to complete format headers.
        unsafe {
            assert!(supports(&mono));
            assert!(!supports(std::ptr::null()));
            assert!(!supports(&WAVEFORMATEX {
                wFormatTag: 1,
                ..mono
            }));
            assert!(!supports(&WAVEFORMATEX {
                nSamplesPerSec: 44100,
                ..mono
            }));
            assert!(!supports(&WAVEFORMATEX {
                nChannels: 2,
                ..mono
            }));
            assert!(!supports(&WAVEFORMATEX {
                wFormatTag: 0xfffe,
                ..mono
            }));
            let mut ext = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: 0xfffe,
                    cbSize: 22,
                    ..mono
                },
                SubFormat: FLOAT,
                ..Default::default()
            };
            assert!(supports(&raw const ext.Format));
            ext.SubFormat = GUID::zeroed();
            assert!(!supports(&raw const ext.Format));
        }
    }

    #[test]
    fn static_objects_have_distinct_ordered_channels_and_known_positions() {
        let mut objects = 0;
        let mut last = 0;
        for (kind, bit) in SPEAKERS {
            assert!(bit.is_power_of_two() && bit > last);
            last = bit;
            assert_eq!(objects & kind.0, 0);
            objects |= kind.0;
            let (x, y, z) = super::super::speaker_position(kind).unwrap();
            let expected = if kind == AudioObjectType_LowFrequency {
                0.0
            } else {
                1.0
            };
            assert!((x * x + y * y + z * z - expected).abs() < 1e-6);
        }
        assert!(super::super::speaker_position(AudioObjectType_Dynamic).is_none());
    }
}
