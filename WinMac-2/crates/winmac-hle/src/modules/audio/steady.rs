//! Wine can signal that spatial audio is ready before a full period fits.
//! Retry just that failure briefly so the title can keep its existing stream.
//! The Mac launcher sets WINMAC_AUDIO_STEADY. Diagnostics can also observe
//! the original behavior with retries disabled.

mod queued;

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, E_POINTER, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_BUFFER_TOO_LARGE, AudioObjectType, DEVICE_STATE, EDataFlow, ERole,
    IAudioFormatEnumerator, IMMDevice, IMMDevice_Impl, IMMDeviceCollection, IMMDeviceEnumerator,
    IMMDeviceEnumerator_Impl, IMMNotificationClient, ISpatialAudioClient, ISpatialAudioClient_Impl,
    ISpatialAudioObject, ISpatialAudioObjectRenderStream, ISpatialAudioObjectRenderStream_Impl,
    ISpatialAudioObjectRenderStreamBase_Impl, SpatialAudioObjectRenderStreamActivationParams,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX, STGM};
use windows::Win32::System::Threading::{GetCurrentProcess, ResetEvent};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, Interface, PCWSTR, PWSTR, Ref, Result, implement};

/// How long a full buffer is waited out before the title is told.
const RETRY_FOR: Duration = Duration::from_millis(40);

/// Calls that met a full buffer, and those that still failed after [`RETRY_FOR`].
static WAITED: AtomicU64 = AtomicU64::new(0);
static GAVE_UP: AtomicU64 = AtomicU64::new(0);

static STREAMS: AtomicU64 = AtomicU64::new(0);
static MAX_WAIT_US: AtomicU64 = AtomicU64::new(0);

pub(super) fn on() -> bool {
    queued::enabled() || super::super::apu::audio_diag_on() || retry() || output_marked()
}

/// The thread that writes the stream's periods is told apart for `WINMAC_SLEEP_DIRECT` and `WINMAC_AUDIO_OUTPUT_RT`.
fn output_marked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        super::super::sleep_direct::on() || std::env::var_os("WINMAC_AUDIO_OUTPUT_RT").is_some_and(|v| v == "1")
    })
}

fn retry() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WINMAC_AUDIO_STEADY").as_deref() == Ok("1"))
}

fn report() {
    tracing::info!(
        streams = STREAMS.load(Ordering::Relaxed),
        full = WAITED.load(Ordering::Relaxed),
        returned_full = GAVE_UP.load(Ordering::Relaxed),
        max_wait_us = MAX_WAIT_US.swap(0, Ordering::Relaxed),
        retry = retry(),
        "spatial audio diag"
    );
}

/// The host's enumerator, its default render device's spatial streams kept steady.
pub(super) fn wrap(host: IMMDeviceEnumerator) -> IMMDeviceEnumerator {
    SteadyEnumerator { host }.into()
}

#[implement(IMMDeviceEnumerator)]
struct SteadyEnumerator {
    host: IMMDeviceEnumerator,
}

impl IMMDeviceEnumerator_Impl for SteadyEnumerator_Impl {
    fn EnumAudioEndpoints(&self, flow: EDataFlow, mask: DEVICE_STATE) -> Result<IMMDeviceCollection> {
        // SAFETY: a plain call on the host's live enumerator.
        unsafe { self.host.EnumAudioEndpoints(flow, mask) }
    }
    fn GetDefaultAudioEndpoint(&self, flow: EDataFlow, role: ERole) -> Result<IMMDevice> {
        // SAFETY: as above.
        let device = unsafe { self.host.GetDefaultAudioEndpoint(flow, role) }?;
        Ok(SteadyDevice { host: device }.into())
    }
    fn GetDevice(&self, id: &PCWSTR) -> Result<IMMDevice> {
        // SAFETY: as above, with the title's id.
        let device = unsafe { self.host.GetDevice(*id) }?;
        Ok(SteadyDevice { host: device }.into())
    }
    fn RegisterEndpointNotificationCallback(&self, client: Ref<IMMNotificationClient>) -> Result<()> {
        // SAFETY: as above, with the title's callback.
        unsafe { self.host.RegisterEndpointNotificationCallback(client.as_ref()) }
    }
    fn UnregisterEndpointNotificationCallback(&self, client: Ref<IMMNotificationClient>) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.UnregisterEndpointNotificationCallback(client.as_ref()) }
    }
}

#[implement(IMMDevice)]
struct SteadyDevice {
    host: IMMDevice,
}

impl IMMDevice_Impl for SteadyDevice_Impl {
    fn Activate(&self, iid: *const GUID, context: CLSCTX, params: *const PROPVARIANT, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's GUID, out pointer and parameters, passed to the host's live device.
        unsafe {
            if *iid != ISpatialAudioClient::IID {
                return (Interface::vtable(&self.host).Activate)(Interface::as_raw(&self.host), iid, context, params, out).ok();
            }
            let client: ISpatialAudioClient = self.host.Activate(context, (!params.is_null()).then_some(params))?;
            let wrapped: ISpatialAudioClient = SteadyClient { host: client, device: self.host.clone() }.into();
            *out = wrapped.into_raw();
        }
        Ok(())
    }
    fn OpenPropertyStore(&self, access: STGM) -> Result<IPropertyStore> {
        // SAFETY: a plain call on the host's live device.
        unsafe { self.host.OpenPropertyStore(access) }
    }
    fn GetId(&self) -> Result<PWSTR> {
        // SAFETY: as above.
        unsafe { self.host.GetId() }
    }
    fn GetState(&self) -> Result<DEVICE_STATE> {
        // SAFETY: as above.
        unsafe { self.host.GetState() }
    }
}

/// Static speaker directions when the host has no positions. LFE is non-directional.
#[allow(non_upper_case_globals)]
pub(super) fn speaker_position(kind: AudioObjectType) -> Option<(f32, f32, f32)> {
    use windows::Win32::Media::Audio::*;
    // cos(30°) keeps the front and rear pairs on the unit circle.
    let a = 0.8660254;
    // 1 / sqrt(3) normalizes the diagonal height channels.
    let b = 0.57735026;
    Some(match kind {
        AudioObjectType_FrontLeft => (-0.5, 0., -a),
        AudioObjectType_FrontRight => (0.5, 0., -a),
        AudioObjectType_FrontCenter => (0., 0., -1.),
        AudioObjectType_LowFrequency => (0., 0., 0.),
        AudioObjectType_SideLeft => (-1., 0., 0.),
        AudioObjectType_SideRight => (1., 0., 0.),
        AudioObjectType_BackLeft => (-0.5, 0., a),
        AudioObjectType_BackRight => (0.5, 0., a),
        AudioObjectType_BackCenter => (0., 0., 1.),
        AudioObjectType_TopFrontLeft => (-b, b, -b),
        AudioObjectType_TopFrontRight => (b, b, -b),
        AudioObjectType_TopBackLeft => (-b, b, b),
        AudioObjectType_TopBackRight => (b, b, b),
        AudioObjectType_BottomFrontLeft => (-b, -b, -b),
        AudioObjectType_BottomFrontRight => (b, -b, -b),
        AudioObjectType_BottomBackLeft => (-b, -b, b),
        AudioObjectType_BottomBackRight => (b, -b, b),
        _ => return None,
    })
}

#[implement(ISpatialAudioClient)]
struct SteadyClient {
    device: IMMDevice,
    host: ISpatialAudioClient,
}

impl ISpatialAudioClient_Impl for SteadyClient_Impl {
    fn GetStaticObjectPosition(&self, kind: AudioObjectType, x: *mut f32, y: *mut f32, z: *mut f32) -> Result<()> {
        if queued::enabled() && (x.is_null() || y.is_null() || z.is_null()) {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's out pointers, passed to the host's live client.
        let result = unsafe { self.host.GetStaticObjectPosition(kind, x, y, z) };
        if queued::enabled()
            && matches!(&result, Err(e) if e.code() == windows::Win32::Foundation::E_NOTIMPL)
            && let Some(position) = speaker_position(kind)
        {
            // SAFETY: all three caller-provided outputs are non-null.
            unsafe { (*x, *y, *z) = position; }
            return Ok(());
        }
        result
    }
    fn GetNativeStaticObjectTypeMask(&self) -> Result<AudioObjectType> {
        // SAFETY: a plain call on the host's live client.
        unsafe { self.host.GetNativeStaticObjectTypeMask() }
    }
    fn GetMaxDynamicObjectCount(&self) -> Result<u32> {
        // SAFETY: as above.
        unsafe { self.host.GetMaxDynamicObjectCount() }
    }
    fn GetSupportedAudioObjectFormatEnumerator(&self) -> Result<IAudioFormatEnumerator> {
        // SAFETY: as above.
        unsafe { self.host.GetSupportedAudioObjectFormatEnumerator() }
    }
    fn GetMaxFrameCount(&self, format: *const WAVEFORMATEX) -> Result<u32> {
        // SAFETY: the title's format, passed on.
        unsafe {
            let native = self.host.GetMaxFrameCount(format)?;
            if queued::enabled() && queued::supports(format) {
                return Ok(queued::FRAMES);
            }
            Ok(native)
        }
    }
    fn IsAudioObjectFormatSupported(&self, format: *const WAVEFORMATEX) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.IsAudioObjectFormatSupported(format) }
    }
    fn IsSpatialAudioStreamAvailable(&self, stream: *const GUID, params: *const PROPVARIANT) -> Result<()> {
        // SAFETY: the title's GUID and parameters, passed on.
        unsafe { self.host.IsSpatialAudioStreamAvailable(stream, (!params.is_null()).then_some(params)) }
    }
    fn ActivateSpatialAudioStream(&self, params: *const PROPVARIANT, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the title's parameters go to the host's live client; the stream it makes is wrapped and
        // handed out as the interface the title asked for.
        unsafe {
            if *iid != ISpatialAudioObjectRenderStream::IID {
                return (Interface::vtable(&self.host).ActivateSpatialAudioStream)(
                    Interface::as_raw(&self.host), params, iid, out,
                ).ok();
            }
            *out = std::ptr::null_mut();
            if queued::enabled() && let Some(stream) = queued::open(&self.device, params)? {
                *out = stream.into_raw();
                return Ok(());
            }
            let stream: ISpatialAudioObjectRenderStream = self.host.ActivateSpatialAudioStream(params)?;
            let streams = STREAMS.fetch_add(1, Ordering::Relaxed) + 1;
            if super::super::apu::audio_diag_on() && streams.is_power_of_two() {
                tracing::info!(streams, retry = retry(), "spatial audio stream opened");
            }
            let wrapped: ISpatialAudioObjectRenderStream = SteadyStream {
                host: stream,
                event: dup_stream_event(params),
                retried: AtomicBool::new(false),
            }
            .into();
            *out = wrapped.into_raw();
            Ok(())
        }
    }
}

/// Duplicate the caller's spatial-audio event handle from `ActivateSpatialAudioStream`'s
/// `PROPVARIANT` blob so `SteadyStream` can clear a stale timer wake after a full-buffer retry.
// SAFETY: `params` is the caller's activation parameter pointer for the duration of this call.
unsafe fn dup_stream_event(params: *const PROPVARIANT) -> Option<OwnedHandle> {
    if params.is_null() {
        return None;
    }
    // SAFETY: inspect the variant tag and blob size before reading the packed struct.
    let raw = unsafe {
        let v = &(*params).Anonymous.Anonymous;
        if v.vt != VT_BLOB {
            return None;
        }
        let b = v.Anonymous.blob;
        if b.pBlobData.is_null()
            || (b.cbSize as usize) < size_of::<SpatialAudioObjectRenderStreamActivationParams>()
        {
            return None;
        }
        b.pBlobData
            .cast::<SpatialAudioObjectRenderStreamActivationParams>()
            .read_unaligned()
            .EventHandle
    };
    if raw.is_invalid() {
        return None;
    }
    let mut dup = HANDLE::default();
    // SAFETY: `raw` is a live event handle passed by the caller; DuplicateHandle creates an
    // independent reference to the same kernel event object owned by `SteadyStream`.
    unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(me, raw, me, &mut dup, 0, false, DUPLICATE_SAME_ACCESS).ok()?;
        Some(OwnedHandle::from_raw_handle(dup.0))
    }
}

fn reset_stale_event(event: Option<&OwnedHandle>) {
    let Some(h) = event else { return };
    // SAFETY: `h` is an OwnedHandle duplicated from the stream's live EventHandle.
    let _ = unsafe { ResetEvent(HANDLE(h.as_raw_handle())) };
}

#[implement(ISpatialAudioObjectRenderStream)]
struct SteadyStream {
    host: ISpatialAudioObjectRenderStream,
    event: Option<OwnedHandle>,
    retried: AtomicBool,
}

impl ISpatialAudioObjectRenderStreamBase_Impl for SteadyStream_Impl {
    fn GetAvailableDynamicObjectCount(&self) -> Result<u32> {
        // SAFETY: a plain call on the host's live stream.
        unsafe { self.host.GetAvailableDynamicObjectCount() }
    }
    fn GetService(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        // SAFETY: the title's GUID and out pointer, passed on.
        unsafe {
            let base: windows::Win32::Media::Audio::ISpatialAudioObjectRenderStreamBase = self.host.cast()?;
            (Interface::vtable(&base).GetService)(Interface::as_raw(&base), iid, out).ok()
        }
    }
    fn Start(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Start() }
    }
    fn Stop(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Stop() }
    }
    fn Reset(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.host.Reset() }
    }
    fn BeginUpdatingAudioObjects(&self, available: *mut u32, frames: *mut u32) -> Result<()> {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        if super::super::apu::audio_diag_on() && CALLS.fetch_add(1, Ordering::Relaxed) % 256 == 0 {
            report();
        }
        if output_marked() {
            super::super::apu::promote_audio_thread("audio-output");
        }
        let (result, retried) = retry_full(retry(), RETRY_FOR, || {
            // SAFETY: the title's output pointers remain live for the synchronous call.
            unsafe { self.host.BeginUpdatingAudioObjects(available, frames) }
        });
        self.retried.store(retried && result.is_ok(), Ordering::Relaxed);
        result
    }
    fn EndUpdatingAudioObjects(&self) -> Result<()> {
        // SAFETY: a plain call on the host's live stream.
        let result = unsafe { self.host.EndUpdatingAudioObjects() };
        if self.retried.swap(false, Ordering::Relaxed) {
            // Wine 12's wall-clock audio timer can signal the stream's event while
            // `retry_full` waits for CoreAudio to drain a full buffer. Clear that
            // stale wake so the next WaitForSingleObject waits for the following
            // period instead of looping immediately back into a 100%-full buffer.
            reset_stale_event(self.event.as_ref());
        }
        result
    }
}

impl ISpatialAudioObjectRenderStream_Impl for SteadyStream_Impl {
    fn ActivateSpatialAudioObject(&self, kind: AudioObjectType) -> Result<ISpatialAudioObject> {
        // SAFETY: a plain call on the host's live stream.
        unsafe { self.host.ActivateSpatialAudioObject(kind) }
    }
}

fn retry_full(enabled: bool, budget: Duration, mut begin: impl FnMut() -> Result<()>) -> (Result<()>, bool) {
    let mut result = begin();
    if !matches!(&result, Err(e) if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE) {
        return (result, false);
    }
    WAITED.fetch_add(1, Ordering::Relaxed);
    let start = Instant::now();
    while enabled && start.elapsed() < budget {
        // Use `sleep_direct::sleep` when enabled so Wine's `Sleep(1)` yield does not
        // stretch the 1 ms retry to a full scheduler quantum on macOS.
        super::super::sleep_direct::sleep(1);
        result = begin();
        if !matches!(&result, Err(e) if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE) {
            MAX_WAIT_US.fetch_max(start.elapsed().as_micros() as u64, Ordering::Relaxed);
            let ok = result.is_ok();
            return (result, ok);
        }
    }
    GAVE_UP.fetch_add(1, Ordering::Relaxed);
    MAX_WAIT_US.fetch_max(start.elapsed().as_micros() as u64, Ordering::Relaxed);
    (result, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_try_success_does_not_mark_retried() {
        let mut calls = 0;
        let (res, retried) = retry_full(true, RETRY_FOR, || {
            calls += 1;
            Ok(())
        });
        res.unwrap();
        assert!(!retried);
        assert_eq!(calls, 1);
    }

    #[test]
    fn transient_full_buffer_recovers() {
        let mut calls = 0;
        let (res, retried) = retry_full(true, RETRY_FOR, || {
            calls += 1;
            if calls == 1 { Err(AUDCLNT_E_BUFFER_TOO_LARGE.into()) } else { Ok(()) }
        });
        res.unwrap();
        assert!(retried);
        assert_eq!(calls, 2);
    }

    #[test]
    fn full_buffer_respects_disabled_and_expired_limits() {
        for (enabled, budget) in [(false, RETRY_FOR), (true, Duration::ZERO)] {
            let mut calls = 0;
            let (res, retried) = retry_full(enabled, budget, || {
                calls += 1;
                Err(AUDCLNT_E_BUFFER_TOO_LARGE.into())
            });
            let error = res.unwrap_err();
            assert_eq!(error.code(), AUDCLNT_E_BUFFER_TOO_LARGE);
            assert!(!retried);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn other_errors_are_returned_immediately() {
        let mut calls = 0;
        let (res, retried) = retry_full(true, RETRY_FOR, || {
            calls += 1;
            Err(E_POINTER.into())
        });
        let error = res.unwrap_err();
        assert_eq!(error.code(), E_POINTER);
        assert!(!retried);
        assert_eq!(calls, 1);
    }

    #[test]
    fn retried_full_buffer_clears_stale_auto_reset_event() {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

        // SAFETY: create a local auto-reset event and wrap it in an OwnedHandle for cleanup.
        let raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!raw.is_null());
        // SAFETY: `raw` is a newly created valid handle owned exclusively by this test.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw) };

        // Simulate Wine 12's timer firing SetEvent while retry_full sleeps on a full buffer.
        let mut calls = 0;
        let (res, retried) = retry_full(true, RETRY_FOR, || {
            calls += 1;
            if calls == 1 {
                Err(AUDCLNT_E_BUFFER_TOO_LARGE.into())
            } else {
                // SAFETY: `owned` is live for the duration of this test.
                unsafe { SetEvent(owned.as_raw_handle()) };
                Ok(())
            }
        });
        res.unwrap();
        assert!(retried);
        reset_stale_event(Some(&owned));
        // SAFETY: poll the live event with zero timeout.
        assert_eq!(unsafe { WaitForSingleObject(owned.as_raw_handle(), 0) }, WAIT_TIMEOUT);

        // When no retry occurred, the event is not cleared.
        // SAFETY: signal and poll our live event.
        unsafe { SetEvent(owned.as_raw_handle()) };
        let (res2, retried2) = retry_full(true, RETRY_FOR, || Ok(()));
        res2.unwrap();
        assert!(!retried2);
        if retried2 {
            reset_stale_event(Some(&owned));
        }
        // SAFETY: poll the live event with zero timeout.
        assert_eq!(unsafe { WaitForSingleObject(owned.as_raw_handle(), 0) }, WAIT_OBJECT_0);
    }
}
