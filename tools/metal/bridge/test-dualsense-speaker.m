// Standalone wired speaker check. Default is offline, --inspect-jack is read only.
#import <IOKit/IOKitLib.h>
#import <IOKit/hid/IOHIDLib.h>
// Only the sentinel is simulated. Opt-in listening tests use the real HID APIs.
#include <assert.h>
#include <pthread.h>
#include <dispatch/dispatch.h>
static dispatch_semaphore_t writing, finish_write;
static unsigned writes;
static IOHIDDeviceRef const fake_pad = (IOHIDDeviceRef)&writes;
static bool attached, unplug_on_write;
static IOReturn result;
static IOReturn fake_write(void)
{
    if (writing) {
        assert(!pthread_main_np());
        dispatch_semaphore_signal(writing);
        assert(!dispatch_semaphore_wait(finish_write, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    }
    writes++;
    if (unplug_on_write) attached = false;
    return result;
}
#define IOHIDDeviceGetService(p) ((p) == fake_pad ? MACH_PORT_DEAD : IOHIDDeviceGetService(p))
#define IORegistryEntryInPlane(s, plane) ((s) == MACH_PORT_DEAD ? attached : IORegistryEntryInPlane(s, plane))
#define IOHIDDeviceSetReport(p, ...) ((p) == fake_pad ? fake_write() : IOHIDDeviceSetReport(p, __VA_ARGS__))
#define WM_USB_SPEAKER
#define WM_USB_AUDIO_TRIAL
#define main comparison_main
#include "test-dualsense-usb.m"
#undef main
#undef IOHIDDeviceGetService
#undef IORegistryEntryInPlane
#undef IOHIDDeviceSetReport
#include <signal.h>
static volatile sig_atomic_t cancelled;
static void cancel_test(int unused) { cancelled = 1; }
static NSTextField *stage, *hint;
static NSWindow *panel;
static void wait_ui(double duration)
{
    double end = CACurrentMediaTime() + duration;
    do {
        NSEvent *event = [NSApp
            nextEventMatchingMask:NSEventMaskAny
                        untilDate:[NSDate
                                      dateWithTimeIntervalSinceNow:fmin(
                                                                       .005,
                                                                       fmax(0, end - CACurrentMediaTime()))]
                           inMode:NSDefaultRunLoopMode
                          dequeue:YES];
        if (event)
            [NSApp sendEvent:event];
        [NSApp updateWindows];
    } while (!cancelled && CACurrentMediaTime() < end);
}
static bool ready(AudioDeviceID id)
{
    return !cancelled && NSApp.active && panel.visible && !atomic_load(&usb_failed) &&
           [GCController.controllers containsObject:controller] && usb_find(false) == id;
}

static bool chime(AudioDeviceID id, unsigned stage)
{
    const double start = CACurrentMediaTime();
    os_unfair_lock_lock(&stream_lock);
    bool started = speaker_test(&speaker, 1, start);
    os_unfair_lock_unlock(&stream_lock);
    if (!started) return false;
    for (unsigned n = 0; n < 192; n++) {
        if (cancelled || !NSApp.active || !jack_clear || CACurrentMediaTime() - jack_time > .25)
            return false;
        PadAudio block = {.sample.connection = 1};
        if (stage)
            cue(&block, n);
        double now = CACurrentMediaTime();
        os_unfair_lock_lock(&stream_lock);
        if (stage)
            audio_push(&stream, &block, now);
        os_unfair_lock_unlock(&stream_lock);
        wait_ui(fmax(0, start + (n + 1) * DS_FRAME / 48000. - CACurrentMediaTime()));
    }
    wait_ui(.25);
    os_unfair_lock_lock(&stream_lock);
    unsigned frames = speaker.stats.rendered, grips = stream.stats.rendered;
    speaker.stats = (SpeakerStats){0};
    stream.stats.rendered = 0;
    os_unfair_lock_unlock(&stream_lock);
    printf("Speaker frames=%u grip frames=%u jack clear=%d\n", frames, grips, jack_clear);
    return ready(id) && frames == DS_CUE && (!stage || grips);
}

static bool compare_speaker(AudioDeviceID id, GCDualSenseGamepad *p)
{
    NSArray *labels = @[ @"A   ·   Chimes only", @"B   ·   Add grip pulses", @"C   ·   Add L2 and R2" ];
    for (unsigned i = 0; i < 3; i++) {
        stage.stringValue = labels[i];
        hint.stringValue = i ? @"Two notes, with left then right vibration."
                             : @"Listen for a low note then a higher note.";
        if (i == 2) {
            left_trigger(p.leftTrigger, 0, 13107);
            right_trigger(p.rightTrigger, 0, 13107);
        }
        wait_ui(1.);
        if (!ready(id) || !jack_clear || CACurrentMediaTime() - jack_time > .25 || !speaker_select(true))
            return false;
        os_unfair_lock_lock(&stream_lock);
        configure_speaker(&speaker, 1, 10, 2);
        os_unfair_lock_unlock(&stream_lock);
        wait_ui(.4);
        for (unsigned j = 0; j < 2; j++) {
            printf("%c pass %u trigger modes=%ld,%ld\n", 'A' + i, j + 1, (long)p.leftTrigger.mode,
                   (long)p.rightTrigger.mode);
            if (!ready(id) || !chime(id, i))
                return false;
            wait_ui(1.2);
        }
    }
    return true;
}

// Use the same one-shot queue as F10, with no radio, grip or trigger cues.
static bool compare_levels(AudioDeviceID id)
{
    const unsigned levels[] = {3, 10, 5};
    if (!ready(id) || !jack_clear || CACurrentMediaTime() - jack_time > .25 || !speaker_select(true))
        return false;
    hint.stringValue = @"Which letter sounds loudest? Which is quietest?";
    for (unsigned pass = 1; pass <= 2; pass++) {
        for (unsigned i = 0; i < 3; i++) {
            stage.stringValue = [NSString stringWithFormat:@"%c    ·    Round %u of 2", 'A' + i, pass];
            wait_ui(.6);
            if (!ready(id) || !jack_clear || !speaker_routed || CACurrentMediaTime() - jack_time > .25)
                return false;
            os_unfair_lock_lock(&stream_lock);
            configure_speaker(&speaker, 1, levels[i], 2);
            bool started = speaker_test(&speaker, 1, CACurrentMediaTime());
            os_unfair_lock_unlock(&stream_lock);
            if (!started) return false;
            for (unsigned t = 0; t < 25; t++) {
                wait_ui(.05);
                if (!ready(id) || !jack_clear || !speaker_routed || CACurrentMediaTime() - jack_time > .25)
                    return false;
            }
            os_unfair_lock_lock(&stream_lock);
            unsigned frames = speaker.stats.rendered;
            float peak = speaker.stats.peak;
            os_unfair_lock_unlock(&stream_lock);
            printf("Round %u %c level=%u frames=%u peak=%.5f\n", pass, 'A' + i, levels[i], frames, peak);
            if (frames != DS_CUE || fabs(peak - .36 * speaker_gain(levels[i])) > .0001) return false;
            wait_ui(.65);
        }
    }
    return true;
}

static int test_device(bool levels)
{
    AudioDeviceID id = usb_find(false);
    if (!id)
        return 1;
    NSApplication *a = [NSApplication sharedApplication];
    [a setActivationPolicy:NSApplicationActivationPolicyRegular];

    panel = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 540, 205)
                                        styleMask:NSWindowStyleMaskTitled
                                          backing:NSBackingStoreBuffered
                                            defer:NO];
    panel.title = @"DualSense USB speaker trial";
    stage = [NSTextField labelWithString:@"Getting ready…"];
    stage.frame = NSMakeRect(24, 122, 492, 52);
    stage.font = [NSFont systemFontOfSize:35 weight:NSFontWeightSemibold];
    hint = [NSTextField labelWithString:@"Hold both grips gently. Leave L2 and R2 released."];
    hint.frame = NSMakeRect(24, 77, 492, 34);
    hint.font = [NSFont systemFontOfSize:17];
    NSTextField *sub =
        [NSTextField labelWithString:@"Keep this window in front. Switch away to stop the test."];
    sub.textColor = NSColor.secondaryLabelColor;
    sub.frame = NSMakeRect(24, 20, 492, 28);
    for (NSTextField *l in @[ stage, hint, sub ])
        [panel.contentView addSubview:l];
    [panel center];
    [panel makeKeyAndOrderFront:nil];
    [a activate];
    stage.stringValue = @"Click this window to begin";
    GCController.shouldMonitorBackgroundEvents = YES;
    for (int i = 0; i < 240 && !cancelled; i++) {
        wait_ui(.1);
        select_pad(GCController.controllers);
        if (controller && native_count == 1 && ready(id))
            break;
    }
    printf("Foreground=%d visible=%d controllers=%u\n", NSApp.active, panel.visible, native_count);
    if (!controller || native_count != 1 || !ready(id)) {
        puts("No foreground pad.");
        return 1;
    }
    GCDualSenseGamepad *p = (GCDualSenseGamepad *)controller.extendedGamepad;
    if (!p.leftTrigger || !p.rightTrigger)
        return 1;
    usb_update(1, 2, 10, CACurrentMediaTime());
    if (!usb_io || usb_device != id) {
        usb_close();
        return 1;
    }
    puts("READY FOR CUES");
    Float32 level = 0;
    for (int i = 0; i < 100; i++) {
        wait_ui(.1);
        if (!ready(id))
            break;
        if (audio_property(id, kAudioDevicePropertyVolumeDecibels, kAudioDevicePropertyScopeOutput, &level,
                           sizeof(level)) &&
            fabs(level + 12) < .1)
            break;
    }
    if (fabs(level + 12) > .1 || !ready(id)) {
        usb_close();
        return 1;
    }
    stage.stringValue = @"Starting in 6 seconds…";
    wait_ui(5);
    bool ok = false;
    @try {
        trace = true;
        [p.leftTrigger setModeOff];
        [p.rightTrigger setModeOff];
        wait_ui(1);
        ok = speaker_open();
        wait_ui(.45);
        if (ok)
            ok = levels ? compare_levels(id) : compare_speaker(id, p);
    } @finally {
        [p.leftTrigger setModeOff];
        [p.rightTrigger setModeOff];
        ok &= speaker_close();
        usb_close();
        stage.stringValue = ok ? @"Complete" : @"Stopped";
        hint.stringValue = @"Releasing triggers. Keep the cable connected.";
        wait_ui(.7);
        printf("Release L=%ld R=%ld\n", (long)p.leftTrigger.mode, (long)p.rightTrigger.mode);
    }
    return ok ? 0 : 1;
}
// These checks run wholly in memory, including the exact chime used by F10.
static void check_levels(void)
{
    SpeakerQueue q = {0};
    float out[4 * DS_FRAME] = {0};
    assert(!speaker_gain(0) && !speaker_gain(11) && !speaker_gain(UINT_MAX));
    assert(speaker_gain(5) > speaker_gain(3) * 2);
    for (unsigned level = 1; level <= 10; level++) {
        float gain = speaker_gain(level);
        assert(gain > speaker_gain(level - 1));
        configure_speaker(&q, 1, level, 2);
        assert(speaker_test(&q, 1, 1));
        for (unsigned i = 0; i < DS_CUE; i += DS_FRAME)
            speaker_pull(&q, out, DS_FRAME, 1 + i / 48000.);
        assert(q.stats.rendered == DS_CUE && q.stats.cue_frames == DS_CUE);
        assert(q.stats.completed == 1 && !q.stats.expired && !q.stats.limited && !q.envelope);
        assert(fabs(q.stats.peak - .36 * gain) < .0001);
        assert(fabs(q.stats.energy / q.stats.input_energy - gain * gain) < .00001);
        printf("Level %u chime peak=%.5f rms=%.5f\n", level, q.stats.peak,
               sqrt(q.stats.energy / DS_CUE));
    }
    assert(fabs(q.stats.peak - .216) < .0001);
}

static void check_voice(void)
{
    SpeakerQueue q = {0};
    SpeakerStats stats = {0};
    float previous = 0;
    for (unsigned i = 0; i <= 2000; i++) {
        float sample = i / 1000.f;
        float value = speaker_limit(sample, &stats);
        assert(isfinite(value) && value >= previous && value <= .5f);
        assert(speaker_limit(-sample, &stats) == -value);
        if (sample <= .4f) assert(value == sample);
        previous = value;
    }
    assert(previous == .5f);
    configure_speaker(&q, 1, 10, 2);
    float in[DS_FRAME], out[4 * DS_FRAME];
    for (unsigned i = 0; i < DS_FRAME; i++) {
        in[i] = .05f;
        out[4*i+2] = .125f;
        out[4*i+3] = -.25f;
    }
    speaker_push(&q, DS_SCANNER, in, 1, 1);
    speaker_pull(&q, out, DS_FRAME, 1);
    float quiet = out[0];
    assert(quiet > .045f && quiet < .048f && !q.stats.limited);
    assert(fabs(q.stats.input_peak - .05f) < .00001f && q.stats.energy > 0);
    in[0] = 1;
    in[1] = -1;
    in[2] = 0;
    speaker_push(&q, DS_SCANNER, in, 1, 1.01);
    speaker_pull(&q, out, DS_FRAME, 1.01);
    assert(out[0] == .5f && out[4] == -.5f && out[8] == 0 && q.stats.limited == 2);
    assert(out[12] >= .03f && out[12] < quiet);
    for (unsigned i = 0; i < DS_FRAME; i++) {
        assert(out[4*i] == out[4*i+1]);
        assert(out[4*i+2] == .125f && out[4*i+3] == -.25f);
    }
    // A stats snapshot must not reset gain. Let the follower decay through
    // 120 ms of silence, then ensure it resets after a pause in the mixer.
    q.stats = (SpeakerStats){0};
    for (unsigned i = 0; i < 5760; i++) assert(speaker_voice(&q, 0) == 0);
    assert(q.envelope > .34f && q.envelope < .37f);
    in[0] = in[1] = in[2] = .05f;
    for (unsigned i = 0; i <= DS_RING / DS_FRAME; i++) speaker_push(&q, DS_SCANNER, in, 1, 2);
    assert(q.stats.dropped == DS_FRAME);
    speaker_pull(&q, out, DS_FRAME, 2);
    assert(out[0] == quiet);
    configure_speaker(&q, 2, 10, 2);
    assert(!q.sources[DS_SCANNER].count && !q.envelope && !q.stats.rendered);
    speaker_push(&q, DS_SCANNER, in, 1, 3);
    assert(!q.sources[DS_SCANNER].count);
    configure_speaker(&q, 2, 0, 2);
    speaker_push(&q, DS_SCANNER, in, 2, 4);
    assert(!q.sources[DS_SCANNER].count && !speaker_test(&q, 2, 4));
}

static void check_sources(void)
{
    SpeakerQueue q = {0};
    float pad[DS_FRAME] = {.125f, 1, .5f};
    float scanner[DS_FRAME] = {.375f, 1, -.5f};
    float out[4 * DS_FRAME] = {0};
    out[2] = -.25f;
    out[3] = .25f;
    configure_speaker(&q, 1, 10, 2);
    speaker_push(&q, DS_SCANNER, scanner, 1, 1);
    speaker_push(&q, DS_PAD_VOICE, pad, 1, 1);
    speaker_pull(&q, out, DS_FRAME, 1);
    // Combine first, then compress once. Peaks are limited and opposite
    // samples cancel. No delayed duplicate block and no change to grips.
    assert(fabsf(out[0] - .5f * 1.6f / 1.3f * .6f) < .00001f);
    assert(out[1] == out[0] && out[2] == -.25f && out[3] == .25f);
    assert(out[4] == .5f && !out[8] && q.stats.input_peak == 2);
    assert(q.stats.rendered == DS_FRAME && q.stats.limited == 1);
    for (unsigned i = 0; i < DS_SOURCES; i++) {
        assert(!q.sources[i].count);
        assert(q.stats.frames[i] == DS_FRAME && q.stats.source_peak[i] == 1);
    }

    // A pause in either source must not delay or discard the other.
    for (unsigned stale = 0; stale < DS_SOURCES; stale++) {
        q.stats = (SpeakerStats){0};
        speaker_push(&q, DS_SCANNER, scanner, 1, stale == DS_SCANNER ? 1 : 2);
        speaker_push(&q, DS_PAD_VOICE, pad, 1, stale == DS_PAD_VOICE ? 1 : 2);
        speaker_pull(&q, out, DS_FRAME, 2);
        assert(q.stats.stale == DS_FRAME && !q.stats.frames[stale]);
        assert(q.stats.rendered == DS_FRAME && out[0] > 0);
        assert((out[8] < 0) == (stale == DS_PAD_VOICE));
    }
    speaker_push(&q, DS_PAD_VOICE, pad, 1, 3);
    speaker_push(&q, DS_SCANNER, scanner, 1, 3);
    configure_speaker(&q, 1, 10, 0);
    speaker_push(&q, DS_SCANNER, scanner, 1, 3);
    assert(q.sources[DS_PAD_VOICE].count == DS_FRAME && !q.sources[DS_SCANNER].count);
    speaker_pull(&q, out, DS_FRAME, 3);
    assert(out[8] > 0 && q.stats.frames[DS_PAD_VOICE] == DS_FRAME);
    assert(speaker_test(&q, 1, 3));
    speaker_push(&q, DS_PAD_VOICE, pad, 1, 3);
    assert(!q.sources[DS_PAD_VOICE].count);
    configure_speaker(&q, 1, 10, 1);
    assert(!q.cue_left);
    for (unsigned i = 0; i < DS_SOURCES; i++) speaker_push(&q, i, pad, 1, 4);
    configure_speaker(&q, 2, 10, 1);
    for (unsigned i = 0; i < DS_SOURCES; i++) {
        assert(!q.sources[i].count);
        speaker_push(&q, i, pad, 2, 5);
    }
    configure_speaker(&q, 2, 0, 1);
    for (unsigned i = 0; i < DS_SOURCES; i++) {
        speaker_push(&q, i, pad, 2, 5);
        assert(!q.sources[i].count);
    }
}

static void check_speaker_cleanup(void)
{
    speaker_pad = fake_pad;
    assert(!speaker_select(true) && speaker_select(false) && !writes);
    attached = true;
    assert(speaker_select(true) && speaker_routed && writes == 1);
    result = kIOReturnBadArgument;
    assert(!speaker_select(false) && speaker_routed && writes == 2);
    unplug_on_write = true;
    assert(speaker_select(false) && !attached && writes == 3);
    attached = true;
    speaker_removal(NULL, 0, NULL);
    assert(!speaker_removed);
    speaker_removal(NULL, 0, (void *)fake_pad);
    assert(speaker_removed && speaker_select(false) && writes == 3);
    speaker_pad = NULL;
    speaker_removed = speaker_routed = false;
    puts("Speaker cleanup before, during and after unplug passed.");
}

static void check_pending_speaker_disconnect(void)
{
    // No endpoint discovery. Hold a synthetic HID write open across a
    // disconnect and ensure the old cue cannot reach the audio thread.
    post_usb((UsbRequest){.connection = 1, .audio = 1, .pads = 1, .gain = 10});
    dispatch_sync(usb_queue, ^{});
    writing = dispatch_semaphore_create(0);
    finish_write = dispatch_semaphore_create(0);
    attached = true;
    unplug_on_write = false;
    result = kIOReturnSuccess;
    dispatch_async(usb_queue, ^{
        speaker_pad = fake_pad;
        assert(speaker_select(true));
        speaker_pad = NULL;
        speaker_routed = false;
    });
    assert(!dispatch_semaphore_wait(writing, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    configure_speaker(&speaker, 1, 5, 0);
    Sample cue = {.op = 12, .connection = 1};
    assert(!wm_dualsense_call(&cue) && speaker.cue_left);
    post_usb((UsbRequest){0});
    assert(!speaker.cue_left && usb_paused);
    cue.op = 12;
    assert(wm_dualsense_call(&cue) && !speaker.cue_left);
    dispatch_semaphore_signal(finish_write);
    dispatch_sync(usb_queue, ^{});
    writing = finish_write = nil;
    assert(!usb_io && !read_usb(CACurrentMediaTime()).speaker);
}

static void check_speaker_abi(void)
{
    assert(set_control(11, 0) && set_control(12, 5) && set_control(13, 1));
    assert(!set_control(13, 2) && wanted.speaker_enabled && !wanted.scanner);
    configure_speaker(&speaker, 1, wanted.speaker_level, wanted.scanner);
    PadAudio block = {.sample = {.op = 11, .connection = 1, .buttons = sizeof(PadAudio)}};
    assert(!wm_dualsense_call(&block) && !speaker.sources[DS_SCANNER].count);
    block.sample.packet = 1;
    assert(!wm_dualsense_call(&block) && speaker.sources[DS_PAD_VOICE].count == DS_FRAME);
    block.sample.packet = UINT64_MAX;
    assert(wm_dualsense_call(&block) == 1);
    block.sample.packet = 1;
    block.sample.buttons--;
    assert(wm_dualsense_call(&block) == 1);
    Sample cue = {.op = 12, .connection = 1};
    assert(!wm_dualsense_call(&cue) && !cue.op && speaker.cue_left);
    assert(set_control(13, 0) && !wanted.speaker_enabled && wanted.speaker_level == 5);
    configure_speaker(&speaker, 0, 0, 0);
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        setvbuf(stdout, NULL, _IOLBF, 0);

        if (argc == 1) {
            fixtures();
            check_levels();
            check_voice();
            check_sources();
            check_speaker_cleanup();
            check_speaker_abi();
            check_pending_speaker_disconnect();
            uint8_t r[48];
            speaker_report(r, true);
            assert(r[0] == 2 && r[1] == 0xa0 && r[6] == 0x54 && r[8] == 0x30);
            for (unsigned i = 2; i < 48; i++)
                if (i != 6 && i != 8)
                    assert(!r[i]);
            speaker_report(r, false);
            assert(r[1] == 0x80 && !r[8]);
            uint8_t input[64] = {1};
            assert(no_headphones(input, 64) && !no_headphones(input, 54));
            input[54] = 1;
            assert(!no_headphones(input, 64));
            SpeakerQueue q = {.level = 10, .mode = 2, .connection = 2};
            float a[DS_FRAME] = {1, -1, NAN, INFINITY}, out[DS_FRAME * 4] = {0};
            out[3] = .5;
            speaker_push(&q, DS_SCANNER, a, 1, 10);
            assert(!q.sources[DS_SCANNER].count);
            speaker_push(&q, DS_SCANNER, a, 2, 10);
            speaker_pull(&q, out, 4, 10.01);
            assert(out[0] == .5 && out[1] == .5 && out[3] == .5 && out[4] == -.5);
            assert(!out[8] && !out[12]);
            speaker_pull(&q, out, DS_FRAME, 10.05);
            assert(!q.sources[DS_SCANNER].count && q.stats.rendered == 4);
            assert(q.stats.invalid == 2 && q.stats.limited == 2 && q.stats.stale == DS_FRAME - 4);
            configure_speaker(&q, 2, 3, 2);
            assert(!speaker_test(&q, 1, 10));
            assert(speaker_test(&q, 2, 10) && !speaker_test(&q, 2, 10));
            for (unsigned n = 0; n < 180; n++) {
                speaker_push(&q, DS_SCANNER, a, 2, 10);
                assert(!q.sources[DS_SCANNER].count);
                speaker_pull(&q, out, DS_FRAME, 10 + n * DS_FRAME / 48000.);
                assert(out[3] == .5);
                float peak = 0;
                for (unsigned i = 0; i < DS_FRAME; i++) {
                    assert(out[4*i] == out[4*i+1]);
                    peak = fmaxf(peak, fabsf(out[4*i]));
                }
                assert(peak <= .0271 && ((peak > 0) == (n < 60 || n >= 120)));
            }
            assert(!q.cue_left && q.stats.rendered == DS_CUE);
            assert(q.stats.completed == 1 && q.stats.cue_frames == DS_CUE && !q.stats.limited);
            assert(speaker_test(&q, 2, 11));
            configure_speaker(&q, 2, 3, 3);
            assert(!q.cue_left && speaker_test(&q, 2, 11));
            speaker_pull(&q, out, DS_FRAME, 13);
            assert(!q.cue_left && !q.stats.rendered && q.stats.expired == 1);
            configure_speaker(&q, 2, 0, 3);
            assert(!speaker_test(&q, 2, 13));
            puts("Speaker checks passed.");
            return 0;
        }
        if (argc == 2 && !strcmp(argv[1], "--inspect-jack")) {
            if (!speaker_open())
                return 1;
            pause_for(.75);
            printf("Jack status available=%d clear=%d\n", jack_time > 0, jack_clear);
            bool clear = jack_clear;
            speaker_close();
            return !clear;
        }
        bool levels = argc == 2 && !strcmp(argv[1], "--volume-test");
        if (!levels && (argc != 2 || strcmp(argv[1], "--speaker-test")))
            return 2;
        signal(SIGINT, cancel_test);
        signal(SIGTERM, cancel_test);
        signal(SIGHUP, cancel_test);
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyRegular];
        [NSTimer scheduledTimerWithTimeInterval:.1
                                        repeats:NO
                                          block:^(NSTimer *t) {
                                              exit(test_device(levels));
                                          }];
        [app run];
        return 1;
    }
}
