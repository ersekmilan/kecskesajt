// USB actuator prototype. No default-device selection or format changes.
// Only the serial device queue opens or closes the device. Neither the mixer nor
// the audio callback ever waits on a controller, disk, or the other thread.
#pragma once
#import <CoreAudio/CoreAudio.h>
#include <os/lock.h>
#include <stdatomic.h>

enum { DS_FRAME = 256, DS_RING = 2048 };
typedef struct {
    struct wm_dualsense sample;
    float left[DS_FRAME], right[DS_FRAME];
} PadAudio;
_Static_assert(sizeof(PadAudio) == 2160, "DualSense audio ABI");

typedef struct {
    double squares, channels[2], max_wait, output_squares;
    unsigned crossings[2];
    float peak, output_peak;
    unsigned blocks, nonzero, dropped, rendered, clipped, stale;
    unsigned waiting_blocks, waiting_active_blocks;
} AudioStats;

typedef struct {
    uint64_t connection;
    unsigned mode, gain, head, count;
    bool waiting_for_output;
    double written, last_output, last_effect, callback_at;
#ifdef WM_USB_AUDIO_TRIAL
    double rendered_at;
#endif
    unsigned detail;
    float envelope, previous[2];
    double queued[DS_RING];
    AudioStats stats;
    float samples[DS_RING][2];
} PadStream;
static PadStream stream;
static os_unfair_lock stream_lock = OS_UNFAIR_LOCK_INIT;
// The input timer silences a retired route immediately, even if the
// device queue is still inside a system call. Protected by stream_lock.
static bool usb_paused;
static AudioDeviceID usb_device;
static AudioDeviceIOProcID usb_io;
static atomic_bool usb_failed;
// If a driver call spans a route change, abandon the old open attempt.
static atomic_bool usb_retired;
static double usb_retry, usb_log_at;
static bool usb_sending, usb_owns_grips, usb_quiet;
static AudioDeviceID checked_device;
static double level_check_at, guard_poll_until;

// Optional stereo-linked expansion of quiet details. The peak follower
// attacks immediately and decays with a 40 ms time constant at 48 kHz.
// Both channels share the multiplier. The output is bounded by the USB
// strength even on a full-scale transient, with no look-ahead.
static unsigned usb_detail(const char *value)
{
    if (!value || !strcmp(value, "2")) return 2;
    return value && !strcmp(value, "1");
}

static float detail_gain(PadStream *s, float peak)
{
    s->envelope = fmaxf(peak, s->envelope * 0.9994793f);
    float gain = 2.5f / (1.f + 1.5f * s->envelope);
    if (s->detail == 2) {
        // A cubic taper joins the original curve with matching slope at
        // 25% peak. The output remains monotonic up to full scale.
        float quiet = fmaxf(0.f, 1.f - 4.f * s->envelope);
        gain += 3.5f * quiet * quiet * quiet;
    }
    return gain;
}

static void audio_flush(PadStream *s)
{
    s->count = 0;
    s->last_output = 0;
    s->last_effect = 0;
    s->envelope = 0;
    s->previous[0] = s->previous[1] = 0;
}

static void audio_push(PadStream *s, const PadAudio *block, double now)
{
    if (!s->mode || !s->connection || s->connection != block->sample.connection) return;
    if (now - s->written > 0.045) {
        s->stats.stale += s->count;
        audio_flush(s);
    }
    s->written = now;
    s->stats.blocks++;
    // Accumulate locally while the mixer owns the ring. Publish once per block.
    float peak = 0;
    float previous[2] = {s->previous[0], s->previous[1]};
    double energy[2] = {0};
    unsigned crossings[2] = {0}, clipped = 0;
    // Keep tracing input while ordinary rumble handles the grips. Never
    // build a backlog for a muted, missing or still opening endpoint.
    bool enqueue = s->mode == 2 && !s->waiting_for_output;
    if (enqueue && s->count + DS_FRAME > DS_RING) {
        s->head = (s->head + DS_FRAME) % DS_RING;
        s->count -= DS_FRAME;
        s->stats.dropped += DS_FRAME;
    }
    for (unsigned i = 0; i < DS_FRAME; i++) {
        unsigned pos = (s->head + s->count + i) % DS_RING;
        if (enqueue) s->queued[pos] = now;
        for (unsigned c = 0; c < 2; c++) {
            float v = c ? block->right[i] : block->left[i];
            if (!isfinite(v)) v = 0;
            clipped += fabsf(v) > 1;
            v = fmaxf(-1, fminf(1, v));
            energy[c] += (double)v * v;
            crossings[c] += previous[c] <= 0 && v > 0;
            previous[c] = v;
            peak = fmaxf(peak, fabsf(v));
            if (enqueue) s->samples[pos][c] = v;
        }
    }
    if (enqueue) s->count += DS_FRAME;
    for (unsigned c = 0; c < 2; c++) {
        s->previous[c] = previous[c];
        s->stats.channels[c] += energy[c];
        s->stats.crossings[c] += crossings[c];
    }
    s->stats.squares += energy[0] + energy[1];
    s->stats.clipped += clipped;
    s->stats.peak = fmaxf(s->stats.peak, peak);
    if (peak > 0) s->stats.nonzero++;
    if (s->mode == 2 && s->waiting_for_output) {
        s->stats.waiting_blocks++;
        if (peak > 0) s->stats.waiting_active_blocks++;
    }
}

// Expects a zeroed four-channel buffer. Keep channels 1 and 2 silent.
// A late callback must never replay old impacts.
static void audio_pull(PadStream *s, float *dst, unsigned frames, double now)
{
    if (s->mode != 2 || !s->connection || !s->gain || now < s->written || now - s->written > 0.045) {
        s->stats.stale += s->count;
        audio_flush(s);
        return;
    }
    // A fresh write does not make the older frames in front of it fresh.
    while (s->count && now - s->queued[s->head] > 0.045) {
        s->head = (s->head + 1) % DS_RING;
        s->count--;
        s->stats.stale++;
        s->envelope = 0;
    }
    if (s->count) s->stats.max_wait = fmax(s->stats.max_wait, now - s->queued[s->head]);
    float master = fminf(1, s->gain / 10.f);
    unsigned count = frames < s->count ? frames : s->count;
    float peak = 0;
    double energy = 0;
    for (unsigned i = 0; i < count; i++) {
        const float *pair = s->samples[(s->head + i) % DS_RING];
        float gain = master;
        if (s->detail) gain *= detail_gain(s, fmaxf(fabsf(pair[0]), fabsf(pair[1])));
        float l = pair[0] * gain, r = pair[1] * gain;
        dst[4*i+2] = l;
        dst[4*i+3] = r;
        peak = fmaxf(peak, fmaxf(fabsf(l), fabsf(r)));
        energy += (double)l * l + (double)r * r;
    }
    s->head = (s->head + count) % DS_RING;
    s->count -= count;
    s->stats.rendered += count;
    s->stats.output_squares += energy;
    s->stats.output_peak = fmaxf(s->stats.output_peak, peak);
#ifdef WM_USB_AUDIO_TRIAL
    if (count) s->rendered_at = now;
#endif
    // F10 reports delivery, independent of grip ownership. Very low
    // residual samples in the game's mix can persist even during idle.
    // Do not let those renew a mute. Never gate the USB samples themselves.
    if (peak > 0) s->last_output = now;
    if (peak >= 0.001f) s->last_effect = now; // -60 dBFS after gain
}

#include "dualsense-endpoint.h"
#include "dualsense-volume-client.h"

#ifdef WM_USB_SPEAKER
#include "dualsense-speaker.h"
#endif

static OSStatus actuator_output(AudioDeviceID device, const AudioTimeStamp *now,
                                const AudioBufferList *input, const AudioTimeStamp *inputTime,
                                AudioBufferList *output, const AudioTimeStamp *outputTime, void *context)
{
    if (!output) {
        atomic_store(&usb_failed, true);
        return noErr;
    }
    for (UInt32 i = 0; i < output->mNumberBuffers; i++) {
        AudioBuffer b = output->mBuffers[i];
        if (b.mData) memset(b.mData, 0, b.mDataByteSize);
    }
    if (atomic_load(&usb_failed)) return noErr;
    if (output->mNumberBuffers != 1 || output->mBuffers[0].mNumberChannels != 4 ||
        !output->mBuffers[0].mData || output->mBuffers[0].mDataByteSize % (4 * sizeof(float))) {
        atomic_store(&usb_failed, true);
        return noErr;
    }
    if (os_unfair_lock_trylock(&stream_lock)) {
        if (usb_paused) {
            os_unfair_lock_unlock(&stream_lock);
            return noErr;
        }
        AudioBuffer b = output->mBuffers[0];
        stream.callback_at = CACurrentMediaTime();
        audio_pull(&stream, b.mData, b.mDataByteSize / (4 * sizeof(float)), stream.callback_at);
#ifdef WM_USB_SPEAKER
        speaker_pull(&speaker, b.mData, b.mDataByteSize / (4 * sizeof(float)), stream.callback_at);
#endif
        os_unfair_lock_unlock(&stream_lock);
    }
    return noErr;
}

// The controller may expose its microphone on the same Core Audio
// device. Disable every input stream for this callback alone and verify
// that setting before starting. Leave other clients and the device alone.
static bool usb_output_only(AudioDeviceID device, AudioDeviceIOProcID io)
{
    AudioObjectPropertyAddress property = {kAudioDevicePropertyStreams, kAudioDevicePropertyScopeInput,
                                           kAudioObjectPropertyElementMain};
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(device, &property, 0, NULL, &size)) return false;
    if (!size) return true;
    UInt32 count = size / sizeof(AudioStreamID);
    if (size % sizeof(AudioStreamID) || count > 64) return false;
    UInt32 bytes = sizeof(AudioHardwareIOProcStreamUsage) + (count - 1) * sizeof(UInt32);
    AudioHardwareIOProcStreamUsage *usage = calloc(1, bytes);
    if (!usage) return false;
    usage->mIOProc = (void *)io;
    usage->mNumberStreams = count;
    property.mSelector = kAudioDevicePropertyIOProcStreamUsage;
    bool ok = !AudioObjectSetPropertyData(device, &property, 0, NULL, bytes, usage);
    if (ok) {
        memset(usage->mStreamIsOn, 0xff, count * sizeof(UInt32));
        size = bytes;
        ok = !AudioObjectGetPropertyData(device, &property, 0, NULL, &size, usage) &&
             size == bytes && usage->mNumberStreams == count;
        for (UInt32 i = 0; ok && i < count; i++) ok = !usage->mStreamIsOn[i];
    }
    free(usage);
    return ok;
}

#ifdef WM_USB_AUDIO_TRIAL
#include "dualsense-usb-handoff.h"
static double usb_opened_at;
#else
static inline void usb_trigger_changed(void) {}
#endif

static void usb_close(void)
{
#if defined(WM_USB_SPEAKER) && !defined(WM_SPEAKER_FIXTURE)
    if (speaker_pad) speaker_close();
#endif
#ifdef WM_USB_AUDIO_TRIAL
    cancel_selection();
    usb_wait_for_signal = false;
#endif
    if (usb_io) {
        AudioDeviceStop(usb_device, usb_io);
        AudioDeviceDestroyIOProcID(usb_device, usb_io);
    }
    usb_io = NULL;
    usb_device = 0;
    usb_sending = false;
    usb_owns_grips = false;
    os_unfair_lock_lock(&stream_lock);
    stream.waiting_for_output = stream.mode == 2;
    stream.callback_at = 0;
#ifdef WM_USB_AUDIO_TRIAL
    stream.rendered_at = 0;
#endif
    audio_flush(&stream);
    os_unfair_lock_unlock(&stream_lock);
}

// Allow ordinary rumble again when the game stops producing haptics.
// A device that opens but never requests buffers must also fall back.
static unsigned usb_mode(unsigned requested, unsigned gain, unsigned pads)
{
    // No reliable way to pair a USB endpoint with one of several pads.
    // Keep diagnostics and ordinary vibration when playback is ambiguous.
    return requested == 2 && (!gain || pads != 1) ? 1 : requested;
}

static bool usb_playing(const PadStream *s, double now)
{
    return s->mode == 2 && s->connection && s->gain &&
        s->last_output > 0 && now - s->last_output < 0.10;
}

// Poll-only status in motors[1]. No additional Wine calls or audio
// device discovery on the input thread. See dualsense::usb_status.
static unsigned usb_status(unsigned requested, unsigned gain, unsigned pads, bool opened, bool playing)
{
    if (requested != 2) return requested; // off or trace
    if (!gain) return 2;
    if (pads != 1) return 3;
    if (usb_quiet) return 7;
    if (!opened) return 4;
    return playing ? 6 : 5;
}

// Caller holds stream_lock. Flush pending impacts even for a gain-only
// edit, but only a route change requires reopening the output.
static bool audio_configure(PadStream *s, uint64_t connection, unsigned mode, unsigned gain)
{
    bool changed = s->mode != mode || s->connection != connection;
    if (changed || s->gain != gain) {
        audio_flush(s);
    }
    s->mode = mode;
    s->gain = gain;
    s->connection = connection;
    return changed;
}

// Device queue only. A muted device must not acquire the grips, even if
// Core Audio keeps accepting buffers. Only offer adjustment on initial
// selection, never fight a manual change during playback.
static bool audible_output(AudioDeviceID device, double now)
{
    if (checked_device && checked_device != device) {
        release_volume();
        checked_device = 0;
    }
    if (!checked_device && volume_restoring(device)) {
        level_check_at = now + .05;
        return false;
    }
    Float32 db = 0;
    enum OutputLevel level = output_level(device, &db);
    bool quiet = level != OutputAudible;
    if (quiet != usb_quiet) {
        fprintf(stderr, "DualSense USB output %s (state=%u), %s\n",
                quiet ? "muted or unreadable" : "available", level,
                quiet ? "using ordinary vibration" : "resuming USB");
    }
    usb_quiet = quiet;
    // A missing level or UID during enumeration is not a user decision.
    // A real mute or a later manual level change must still win.
    if (!checked_device && usb_adjust_volume && (level == OutputFloor || level == OutputAudible)) {
        NSString *uid = output_uid(device);
        if (!uid.length) {
            level_check_at = now + .5;
            return !quiet;
        }
        // An interrupted guard can leave an otherwise audible output.
        if (level == OutputFloor || volume_pending(uid)) {
            if (atomic_load(&usb_retired)) return false;
            volume_writer = start_volume_guard(device, uid);
            if (volume_writer >= 0) guard_poll_until = now + .5;
            if (volume_writer < 0) fprintf(stderr, "DualSense volume guard unavailable\n");
        }
    }
    if (level != OutputUnknown) checked_device = device;
    // Poll faster only during helper startup. Never restart it on a manual change.
    bool pending = level == OutputFloor && volume_writer >= 0 && now < guard_poll_until;
    level_check_at = now + (pending ? .05 : .5);
    return !quiet;
}

static void usb_update(uint64_t connection, unsigned mode, unsigned gain, double now)
{
    if (!connection) mode = 0;
    os_unfair_lock_lock(&stream_lock);
    unsigned previous_mode = stream.mode, previous_gain = stream.gain;
    bool changed = audio_configure(&stream, connection, mode, gain);
    if (changed) stream.waiting_for_output = stream.mode == 2;
    bool log = changed || previous_gain != gain || now >= usb_log_at;
    AudioStats stats = stream.stats;
    if (log) {
        usb_log_at = now + 1.0;
        stream.stats = (AudioStats){0};
    }
    usb_sending = usb_playing(&stream, now);
#ifdef WM_USB_AUDIO_TRIAL
    // Keep one owner across quiet passages. Only frames actually consumed
    // by Core Audio renew the grace period, never a callback on an empty ring.
    usb_owns_grips = usb_io && now - fmax(usb_opened_at, stream.rendered_at) < 0.25;
#else
    usb_owns_grips = usb_sending && stream.last_effect > 0 && now - stream.last_effect < 0.10;
#endif
    // Discovery repeats every two seconds. An unchanged device ID is
    // insufficient after a stall. A silent callback still counts as alive.
    bool responsive = stream.callback_at > 0 && now - stream.callback_at < 0.5;
    os_unfair_lock_unlock(&stream_lock);
    if (log && stats.blocks) {
        fprintf(stderr, "winmac_metal: DualSense PadHaptics time=%lld blocks=%u active=%u peak=%.5f rms=%.5f "
                "rendered=%u dropped=%u clipped=%u stale=%u mode=%s gain=%u detail=%u open=%d "
                "rms_lr=%.6f,%.6f rises_lr=%u,%u queue_max_ms=%.2f usb_peak=%.6f usb_rms=%.6f "
                "waiting_blocks=%u waiting_active_blocks=%u\n",
                (long long)time(NULL), stats.blocks,
                stats.nonzero, stats.peak, sqrt(stats.squares / (stats.blocks * 2.0 * DS_FRAME)),
                stats.rendered, stats.dropped, stats.clipped, stats.stale,
                previous_mode == 2 ? "USB" : "trace", previous_gain, stream.detail, usb_io != NULL,
                sqrt(stats.channels[0] / (stats.blocks * (double)DS_FRAME)),
                sqrt(stats.channels[1] / (stats.blocks * (double)DS_FRAME)),
                stats.crossings[0], stats.crossings[1], 1000 * stats.max_wait, stats.output_peak,
                stats.rendered ? sqrt(stats.output_squares / (2.0 * stats.rendered)) : 0.0,
                stats.waiting_blocks, stats.waiting_active_blocks);
    }
    bool failed = atomic_exchange(&usb_failed, false);
    if (changed || failed) {
        release_volume();
        usb_quiet = false;
        checked_device = 0;
    }
#ifdef WM_USB_AUDIO_TRIAL
    if (changed) usb_blocked = false;
    if (usb_blocked) {
        release_volume();
        if (usb_io) {
            fprintf(stderr, "winmac_metal: USB mode unavailable, returning to ordinary vibration until route changes\n");
            usb_close();
        }
        return;
    }
#endif
    if (changed || failed) {
        usb_close();
        usb_retry = failed ? now + 2.0 : now;
    }
    if (mode != 2 || atomic_load(&usb_retired)) return;
    if (usb_io && now >= level_check_at && !audible_output(usb_device, now)) {
        usb_close();
        release_volume();
        usb_retry = level_check_at;
        return;
    }
    if (now < usb_retry) return;
    usb_retry = now + 2.0;
    AudioDeviceID candidate = usb_find(false);
    if (candidate == usb_device && usb_io && responsive) return;
    usb_close();
    if (!candidate || atomic_load(&usb_retired)) {
        release_volume();
        usb_quiet = false;
        checked_device = 0;
        return;
    }
    if (!audible_output(candidate, now)) {
        usb_retry = level_check_at;
        return;
    }
    AudioDeviceIOProcID io = NULL;
    if (AudioDeviceCreateIOProcID(candidate, actuator_output, NULL, &io)) {
        release_volume();
        return;
    }
    if (!usb_output_only(candidate, io) || atomic_load(&usb_retired) || AudioDeviceStart(candidate, io)) {
        AudioDeviceDestroyIOProcID(candidate, io);
        release_volume();
        return;
    }
    usb_device = candidate;
    usb_io = io;
    os_unfair_lock_lock(&stream_lock);
    stream.waiting_for_output = false;
    os_unfair_lock_unlock(&stream_lock);
#ifdef WM_USB_AUDIO_TRIAL
    usb_opened_at = now;
    usb_owns_grips = true;
#endif
    fprintf(stderr, "winmac_metal: DualSense USB actuator stream started (48 kHz)\n");
}
