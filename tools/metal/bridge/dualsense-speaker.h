// The two mono groups arrive independently. Consume one sample from each
// per output frame, never serialize one group behind the other. Only the
// device queue owns device selection. The audio callbacks only try the lock.
#pragma once

enum { DS_SCANNER = 0, DS_PAD_VOICE = 1, DS_SOURCES = 2 };

typedef struct {
    unsigned head, count;
    double age[DS_RING];
    float data[DS_RING];
} SpeakerRing;

// Separate the interval counters from the compressor's persistent state.
typedef struct {
    unsigned rendered, limited, dropped, stale, invalid, cue_frames, completed, expired;
    unsigned frames[DS_SOURCES];
    float input_peak, peak, source_peak[DS_SOURCES];
    double input_energy, energy;
} SpeakerStats;

typedef struct {
    unsigned level, mode, cue_left;
    double cue_deadline, last_mix;
    float envelope;
    SpeakerStats stats;
    uint64_t connection;
    SpeakerRing sources[DS_SOURCES];
} SpeakerQueue;
static SpeakerQueue speaker;

// Keep the original default at 3. The two steps from 3 to 5 now span
// 7.1 dB. Above 5, smaller steps leave room for quiet speech at the top.
static float speaker_gain(unsigned level)
{
    static const float gain[] = {0, .030f, .047f, .075f, .115f, .170f, .220f, .290f, .380f, .480f, .600f};
    return level <= 10 ? gain[level] : 0;
}

// Instant peak attack and a 120 ms release at 48 kHz. Up to 4.1 dB of
// makeup on quiet radio, tapering to unity for full-scale input.
static float speaker_voice(SpeakerQueue *q, float value)
{
    q->envelope = fmaxf(fabsf(value), q->envelope * .9998264f);
    return value * (1.6f / (1.f + .6f * q->envelope));
}

// Unity slope up to .40, then smoothly flatten to a .50 digital ceiling.
// This is a sample bound, independent of the device's hardware volume.
static float speaker_limit(float value, SpeakerStats *stats)
{
    float magnitude = fabsf(value);
    if (magnitude <= .4f) return value;
    stats->limited++;
    float remaining = fmaxf(0, .6f - magnitude);
    return copysignf(.5f - 2.5f * remaining * remaining, value);
}

static void speaker_flush(SpeakerQueue *q)
{
    for (unsigned i = 0; i < DS_SOURCES; i++)
        q->sources[i].head = q->sources[i].count = 0;
    q->cue_left = 0;
    q->envelope = 0;
    q->last_mix = 0;
}

// Level zero includes master off. Scanner mode zero affects only the scanner.
static void configure_speaker(SpeakerQueue *q, uint64_t connection, unsigned level, unsigned mode)
{
    if (q->connection == connection && q->level == level && q->mode == mode) return;
    if (q->connection != connection || q->level != level) {
        speaker_flush(q);
    } else {
        // Dropping a scanner source mid-call must not clip the next word.
        q->sources[DS_SCANNER].count = 0;
        q->cue_left = 0;
    }
    q->mode = mode;
    q->connection = connection;
    q->level = level;
    q->stats = (SpeakerStats){0};
}

// A one-shot pair of notes, independent of the game mixer. Count samples
// on the device clock. Drop an interrupted cue rather than resume it later.
enum { DS_NOTE = 60 * DS_FRAME, DS_CUE = 3 * DS_NOTE };
static float speaker_note(unsigned frame)
{
    if (frame >= DS_CUE || (frame >= DS_NOTE && frame < 2 * DS_NOTE)) return 0;
    double t = (frame % DS_NOTE) / 48000.;
    double fade = fmin(1., fmin(t, .32 - t) / .02);
    double hz = frame < DS_NOTE ? 660 : 880;
    return .36 * fade * sin(2 * M_PI * hz * t);
}

static bool speaker_test(SpeakerQueue *q, uint64_t connection, double now)
{
    if (!connection || q->connection != connection || !speaker_gain(q->level) || q->cue_left) return false;
    speaker_flush(q);
    q->cue_left = DS_CUE;
    q->cue_deadline = now + 1.1;
    return true;
}

static void speaker_push(SpeakerQueue *q, unsigned source, const float *src, uint64_t connection, double now)
{
    if (!connection || connection != q->connection || !speaker_gain(q->level) || q->cue_left) return;
    if (source >= DS_SOURCES || (source == DS_SCANNER && !q->mode)) return;
    SpeakerRing *ring = &q->sources[source];
    if (ring->count + DS_FRAME > DS_RING) {
        ring->head = (ring->head + DS_FRAME) % DS_RING;
        ring->count -= DS_FRAME;
        q->stats.dropped += DS_FRAME;
    }
    for (unsigned i = 0; i < DS_FRAME; i++) {
        unsigned at = (ring->head + ring->count++) % DS_RING;
        float value = src[i];
        if (!isfinite(value)) {
            q->stats.invalid++;
            value = 0;
        }
        ring->data[at] = fmaxf(-1, fminf(1, value));
        ring->age[at] = now;
    }
}

// A stalled source may resume after the other. Drain its stale samples
// independently so a fresh sample in the other ring always plays on time.
static bool speaker_mix(SpeakerQueue *q, double now, float *mixed)
{
    bool have_sample = false;
    *mixed = 0;
    for (unsigned i = 0; i < DS_SOURCES; i++) {
        SpeakerRing *ring = &q->sources[i];
        while (ring->count) {
            unsigned at = ring->head;
            ring->head = (at + 1) % DS_RING;
            ring->count--;
            if (now < ring->age[at] || now - ring->age[at] > .045) {
                q->stats.stale++;
                continue;
            }
            float sample = ring->data[at];
            q->stats.frames[i]++;
            q->stats.source_peak[i] = fmaxf(q->stats.source_peak[i], fabsf(sample));
            *mixed += sample;
            have_sample = true;
            break;
        }
    }
    return have_sample;
}

// Only touch channels 1 and 2. A quiet speaker never takes grip ownership.
static void speaker_pull(SpeakerQueue *q, float *out, unsigned frames, double now)
{
    float gain = speaker_gain(q->level);
    if (!gain || !q->connection) { speaker_flush(q); return; }
    SpeakerStats *stats = &q->stats;
    if (q->cue_left && now > q->cue_deadline) {
        stats->expired++;
        q->cue_left = 0;
    }
    // A paused mixer supplies no silence for the follower to decay through.
    if (now < q->last_mix || now - q->last_mix > .25) q->envelope = 0;
    for (unsigned i = 0; i < frames; i++) {
        float value;
        bool cue = q->cue_left != 0;
        if (cue) {
            value = speaker_note(DS_CUE - q->cue_left);
            stats->cue_frames++;
            if (--q->cue_left == 0) stats->completed++;
        } else {
            if (!speaker_mix(q, now, &value)) break;
            q->last_mix = now;
        }
        // A calibration chime measures only the level curve and limiter.
        float output = speaker_limit((cue ? value : speaker_voice(q, value)) * gain, stats);
        out[4*i] = out[4*i+1] = output;
        stats->input_peak = fmaxf(stats->input_peak, fabsf(value));
        stats->input_energy += value * value;
        stats->peak = fmaxf(stats->peak, fabsf(output));
        stats->energy += output * output;
        stats->rendered++;
    }
}

#ifndef WM_SPEAKER_FIXTURE
static AudioDeviceID usb_find(bool describe);
#include "dualsense-usb-mode.h"
static IOHIDDeviceRef speaker_pad;
static double jack_time;
static bool jack_clear, speaker_routed, speaker_removed;

static void speaker_removal(void *context, IOReturn rc, void *sender)
{
    if (sender != speaker_pad) return;
    speaker_removed = true;
    jack_clear = false;
    os_unfair_lock_lock(&stream_lock);
    speaker.level = 0;
    speaker_flush(&speaker);
    os_unfair_lock_unlock(&stream_lock);
}

// GameController can announce a disconnect before the HID run loop does.
// Check the original service, never a replacement pad with the same name.
static bool speaker_attached(void)
{
    if (speaker_removed) return false;
    io_service_t service = IOHIDDeviceGetService(speaker_pad);
    return service && IORegistryEntryInPlane(service, kIOServicePlane);
}

// Use a modest hardware level. Never set motor, trigger, mic or LED flags.
static void speaker_report(uint8_t report[48], bool enable)
{
    neutral_report(report);
    report[1] = 0x80;
    if (enable) {
        report[1] |= 0x20;
        report[6] = 0x54;
        report[8] = 0x30;
    }
}

static bool speaker_select(bool on)
{
    if (!speaker_pad) return false;
    if (!speaker_attached()) return !on;
    uint8_t report[48];
    speaker_report(report, on);
    IOReturn rc = IOHIDDeviceSetReport(speaker_pad, kIOHIDReportTypeOutput,
                                       report[0], report, sizeof(report));
    // Unplug can also race the write. A live device's error still matters.
    if (!on && rc != kIOReturnSuccess && !speaker_attached()) return true;
    fprintf(stderr, "DualSense speaker path=%s result=0x%08x\n", on ? "speaker" : "jack", rc);
    if (rc == kIOReturnSuccess) speaker_routed = on;
    return rc == kIOReturnSuccess;
}

static void jack_status(void *context, IOReturn rc, void *sender, IOHIDReportType type,
                        uint32_t reportID, uint8_t *data, CFIndex size)
{
    if (sender != speaker_pad || speaker_removed || type != kIOHIDReportTypeInput || reportID != 1) return;
    jack_time = CACurrentMediaTime();
    jack_clear = !rc && no_headphones(data, size);
    if (!jack_clear && speaker_routed) {
        os_unfair_lock_lock(&stream_lock);
        speaker.level = 0;
        speaker_flush(&speaker);
        os_unfair_lock_unlock(&stream_lock);
        speaker_select(false);
    }
}

static bool speaker_open(void)
{
    if (speaker_pad) return false;
    speaker_pad = wired_pad();
    if (!speaker_pad) return false;
    if (IOHIDDeviceOpen(speaker_pad, kIOHIDOptionsTypeNone)) {
        CFRelease(speaker_pad);
        speaker_pad = NULL;
        return false;
    }
    jack_clear = false;
    jack_time = 0;
    speaker_removed = false;
    // Keep each input buffer alive until its last callback has returned.
    // A quick reconnect can open a new pad before the old cancel completes.
    IOHIDDeviceRef pad = speaker_pad;
    uint8_t *input = malloc(128);
    if (!input) {
        IOHIDDeviceClose(pad, kIOHIDOptionsTypeNone);
        CFRelease(pad);
        speaker_pad = NULL;
        return false;
    }
    IOHIDDeviceSetDispatchQueue(pad, usb_queue ?: dispatch_get_main_queue());
    IOHIDDeviceSetCancelHandler(pad, ^{
        free(input);
        CFRelease(pad);
    });
    IOHIDDeviceRegisterRemovalCallback(pad, speaker_removal, NULL);
    IOHIDDeviceRegisterInputReportCallback(pad, input, 128, jack_status, NULL);
    IOHIDDeviceActivate(pad);
    return true;
}

static bool speaker_close(void)
{
    os_unfair_lock_lock(&stream_lock);
    speaker = (SpeakerQueue){0};
    os_unfair_lock_unlock(&stream_lock);
    if (!speaker_pad) return true;
    bool ok = !speaker_routed || speaker_select(false);
    IOHIDDeviceCancel(speaker_pad);
    IOHIDDeviceClose(speaker_pad, kIOHIDOptionsTypeNone);
    speaker_pad = NULL;
    speaker_routed = jack_clear = false;
    return ok;
}
#endif
