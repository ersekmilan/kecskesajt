// Opt-in wired diagnostic only. No game, exclusive device access, microphone,
// system volume changes, feature reports, or permanent controller settings.
#include "dualsense.m"
#include "dualsense-usb-mode.h"
#include <assert.h>

// Two identical 320 ms cues, left then right. Fade both ends and leave
// 320 ms of silence between grips. No samples go to the speaker pair.
static void cue(PadAudio *block, unsigned index)
{
    unsigned part = index / 60;
    for (unsigned i = 0; i < DS_FRAME; i++) {
        unsigned frame = index % 60 * DS_FRAME + i;
        double t = frame / 48000.;
        double fade = fmin(1., fmin(t, 0.32 - t) / 0.02);
        float value = 0.30 * fade * sin(2 * M_PI * 100 * t);
        block->left[i] = part == 0 ? value : 0;
        block->right[i] = part == 2 ? value : 0;
    }
}

static void pause_for(double seconds)
{
    NSDate *end = [NSDate dateWithTimeIntervalSinceNow:seconds];
    while (end.timeIntervalSinceNow > 0)
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:
            fmin(0.01, end.timeIntervalSinceNow)]];
}

static bool play_once(AudioDeviceID id)
{
    if (id != usb_find(false) || atomic_load(&usb_failed)) return false;
    PadAudio block = {.sample = {.op = 8, .connection = 1, .buttons = sizeof(PadAudio)}};
    os_unfair_lock_lock(&stream_lock);
    stream.stats = (AudioStats){0};
    os_unfair_lock_unlock(&stream_lock);
    double start = CACurrentMediaTime();
    for (unsigned i = 0; i < 192; ++i) {
        if (atomic_load(&usb_failed)) return false;
        cue(&block, i);
        wm_dualsense_call(&block);
        double remaining = start + (i + 1) * DS_FRAME / 48000. - CACurrentMediaTime();
        if (remaining > 0) [NSThread sleepForTimeInterval:remaining];
    }
    pause_for(.15);
    os_unfair_lock_lock(&stream_lock);
    AudioStats stats = stream.stats;
    os_unfair_lock_unlock(&stream_lock);
    printf("   rendered=%u peak=%.3f stale=%u dropped=%u\n", stats.rendered,
           stats.peak, stats.stale, stats.dropped);
    return stats.rendered && stats.nonzero && !atomic_load(&usb_failed);
}

static bool play_pair(AudioDeviceID id, const char *label)
{
    printf("\n=== %s ===\n", label);
    pause_for(1.6);
    for (unsigned repeat = 1; repeat <= 2; ++repeat) {
        printf("  %u/2   LEFT ... RIGHT\n", repeat);
        if (!play_once(id)) return false;
        pause_for(1.15);
    }
    return true;
}

// Some output devices expose only per-channel volume, some expose no
// controls at all. Absence is not evidence that a channel is unmuted.
static void describe_controls(AudioDeviceID id)
{
    const unsigned channels[] = {kAudioObjectPropertyElementMain, 3, 4};
    for (unsigned i = 0; i < 3; ++i) {
        AudioObjectPropertyAddress key = {kAudioDevicePropertyMute,
            kAudioDevicePropertyScopeOutput, channels[i]};
        UInt32 muted = 0, bytes = sizeof(muted);
        printf("Output %u (0 = main)", channels[i]);
        if (!AudioObjectGetPropertyData(id, &key, 0, NULL, &bytes, &muted))
            printf(" mute=%u", muted);
        else printf(" mute=unknown");
        key.mSelector = kAudioDevicePropertyVolumeScalar;
        Float32 volume = 0;
        bytes = sizeof(volume);
        if (!AudioObjectGetPropertyData(id, &key, 0, NULL, &bytes, &volume))
            printf(" volume=%.4f", volume);
        else printf(" volume=unknown");
        key.mSelector = kAudioDevicePropertyVolumeDecibels;
        bytes = sizeof(volume);
        if (!AudioObjectGetPropertyData(id, &key, 0, NULL, &bytes, &volume)) {
            printf(" (%.2f dB)", volume);
            key.mSelector = kAudioDevicePropertyVolumeRangeDecibels;
            AudioValueRange range;
            bytes = sizeof(range);
            if (!AudioObjectGetPropertyData(id, &key, 0, NULL, &bytes, &range) &&
                volume <= range.mMinimum)
                printf(" at minimum");
        }
        puts("");
    }
}

static bool compare(AudioDeviceID id)
{
    if (!play_pair(id, "A. USB audio alone")) return false;
    bool complete = select_audio(id, NULL, 0);
    if (complete) {
        pause_for(.2);
        if (!play_pair(id, "B. USB after clearing rumble flags")) return false;
    }
    BOOL old = GCController.shouldMonitorBackgroundEvents;
    GCController.shouldMonitorBackgroundEvents = YES;
    pause_for(.6);
    select_pad(GCController.controllers);
    if (controller && native_count == 1 && id == usb_find(false)) {
        puts("\n=== C. Apple grip vibration, both sides together ===");
        pause_for(1.6);
        for (unsigned repeat = 1; repeat <= 2; ++repeat) {
            printf("  %u/2   BOTH\n", repeat);
            double end = CACurrentMediaTime() + 1;
            while (!grips[0].low && CACurrentMediaTime() < end) {
                handles(19000, 0, CACurrentMediaTime());
                pause_for(.01);
            }
            printf("   Apple grip request submitted=%d\n", grips[0].low != 0);
            complete &= grips[0].low != 0;
            pause_for(.50);
            handles(0, 0, CACurrentMediaTime());
            pause_for(1.8);
        }
        bool ok = play_pair(id, "D. USB after stopping Apple vibration");
        stop_handles();
        pause_for(.55);
        if (ok && play_pair(id, "E. USB after closing the Apple engine") && select_audio(id, NULL, 0)) {
            pause_for(.2);
            complete &= play_pair(id, "F. USB after clearing rumble flags again");
        } else complete = false;
    } else {
        puts("Skipped Apple comparison: expected one GameController DualSense.");
        complete = false;
    }
    GCController.shouldMonitorBackgroundEvents = old;
    return complete;
}

static void fixtures(void)
{
    assert(pad_matches(0x054c, 0x0ce6, 1, 5, @"USB"));
    assert(pad_matches(0x054c, 0x0df2, 1, 5, @"USB"));
    assert(!pad_matches(0x054c, 0x0ce6, 1, 5, @"Bluetooth"));
    assert(!pad_matches(0x054c, 0x0ce6, 1, 6, @"USB"));
    assert(!pad_matches(0x054c, 0x0ce6, 2, 5, @"USB"));
    assert(!pad_matches(0x054c, 0x0001, 1, 5, @"USB"));
    assert(!pad_matches(0x1234, 0x0ce6, 1, 5, @"USB"));
    uint8_t r[48];
    neutral_report(r);
    assert(r[0] == 2);
    for (int i = 1; i < 48; ++i) assert(r[i] == 0);
    PadStream s = {.mode = 2, .connection = 1, .gain = 10};
    PadAudio block = {.sample.connection = 1};
    for (int i = 0; i < 192; ++i) {
        cue(&block, i);
        double now = 1. + i * DS_FRAME / 48000.;
        audio_push(&s, &block, now);
        float out[DS_FRAME * 4] = {0};
        audio_pull(&s, out, DS_FRAME, now + .001);
        for (int j = 0; j < DS_FRAME; ++j) {
            assert(!out[j*4] && !out[j*4+1]);
            if (i >= 60) assert(!out[j*4+2]);
            if (i < 120 || i >= 180) assert(!out[j*4+3]);
        }
    }
    assert(s.stats.channels[0] > 0 && s.stats.channels[0] == s.stats.channels[1]);
    assert(s.stats.peak <= .301 && !s.stats.dropped && !s.stats.stale);
    puts("Wired device filter, neutral report and stereo cues passed.");
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        setvbuf(stdout, NULL, _IOLBF, 0);
        if (argc == 1) { fixtures(); return 0; }
        if (argc != 2 || (strcmp(argv[1], "--inspect") && strcmp(argv[1], "--compare") &&
                          strcmp(argv[1], "--pair"))) return 2;
        AudioDeviceID id = usb_find(true);
        IOHIDDeviceRef pad = wired_pad();
        printf("Unique USB audio=%d Sony USB gamepad=%d\n", !!id, !!pad);
        if (id) describe_controls(id);
        if (!pad) return 1;
        CFRelease(pad);
        if (!id) return 1;
        if (!strcmp(argv[1], "--inspect")) return 0;
        usb_update(1, 2, 10, CACurrentMediaTime());
        if (!usb_io || usb_device != id) { usb_close(); return 1; }
        pause_for(.35);
        bool complete = !strcmp(argv[1], "--pair") ? play_pair(id, "Reference. USB audio alone") : compare(id);
        usb_close();
        puts(complete ? "All cues submitted. Record which ones you felt." : "Comparison incomplete.");
        return complete ? 0 : 1;
    }
}
