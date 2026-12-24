// Synthetic Core Audio transport. All discovery and device operations
// are replaced before the bridge is compiled. Never open an endpoint.
#import <CoreAudio/CoreAudio.h>
#import <QuartzCore/QuartzCore.h>
#import <Foundation/Foundation.h>
#include <assert.h>
#include <unistd.h>

static double seconds = 10;
static uint64_t input_connection = 1;
static AudioDeviceID first_device = 8;
static unsigned endpoints, created, started, stopped_io, destroyed, disabled;
static bool fail_start, reject_mute;
static Float32 level_db = -12;
static bool hard_mute, read_failed, uid_missing;
static unsigned guards;
static int reader;
#define WM_USB_MOCK
static int mock_volume_guard(AudioDeviceID id)
{
    assert(id == first_device);
    int fds[2];
    assert(!pipe(fds));
    reader = fds[0];
    guards++;
    return fds[1];
}
static AudioDeviceIOProc callback;

static OSStatus fake_property(AudioObjectID id, const AudioObjectPropertyAddress *key,
                         UInt32 *size, void *ptr)
{
    switch (key->mSelector) {
    case kAudioDevicePropertyDeviceUID:
        if (uid_missing) return -1;
        *(CFStringRef *)ptr = CFRetain(CFSTR("one"));
        return noErr;
    case kAudioDevicePropertyVolumeDecibels:
        if (read_failed) return -1;
        *(Float32 *)ptr = level_db;
        return noErr;
    case kAudioDevicePropertyMute:
        *(UInt32 *)ptr = hard_mute;
        return noErr;
    case kAudioHardwarePropertyDevices:
        assert(*size >= endpoints * sizeof(AudioDeviceID));
        *size = endpoints * sizeof(AudioDeviceID);
        for (unsigned i = 0; i < endpoints; i++) ((AudioDeviceID *)ptr)[i] = first_device + i;
        return noErr;
    case kAudioDevicePropertyTransportType:
        *(UInt32 *)ptr = kAudioDeviceTransportTypeUSB;
        return noErr;
    case kAudioObjectPropertyName:
        *(CFStringRef *)ptr = CFRetain(CFSTR("DualSense Wireless Controller"));
        return noErr;
    case kAudioDevicePropertyStreamFormat:
        *(AudioStreamBasicDescription *)ptr = (AudioStreamBasicDescription){
            .mSampleRate = 48000, .mFormatID = kAudioFormatLinearPCM,
            .mFormatFlags = kAudioFormatFlagIsFloat, .mBytesPerFrame = 16,
            .mChannelsPerFrame = 4, .mBitsPerChannel = 32};
        return noErr;
    case kAudioDevicePropertyIOProcStreamUsage:
        ((AudioHardwareIOProcStreamUsage *)ptr)->mStreamIsOn[0] = reject_mute;
        return noErr;
    default:
        assert(false);
        return -1;
    }
}

static OSStatus set_usage(AudioHardwareIOProcStreamUsage *usage)
{
    assert(usage->mNumberStreams == 1 && !usage->mStreamIsOn[0]);
    disabled++;
    return noErr;
}

static OSStatus create_io(AudioDeviceIOProc fn, AudioDeviceIOProcID *io)
{
    assert(!callback);
    *io = callback = fn;
    created++;
    return noErr;
}

static OSStatus start_io(void)
{
    assert(callback && disabled == created && !reject_mute);
    if (fail_start) return -1;
    started++;
    return noErr;
}

static OSStatus destroy_io(void)
{
    assert(callback);
    callback = NULL;
    destroyed++;
    return noErr;
}

#define CACurrentMediaTime() seconds
#define AudioObjectHasProperty(id,k) true
#define AudioObjectGetPropertyData(id,k,n,q,s,p) fake_property(id,k,s,p)
#define AudioObjectGetPropertyDataSize(id,k,n,q,s) (*(s) = sizeof(AudioStreamID), noErr)
#define AudioObjectSetPropertyData(id,k,n,q,s,p) set_usage(p)
#define AudioDeviceCreateIOProcID(id,fn,ctx,io) create_io(fn,io)
#define AudioDeviceStart(id,io) start_io()
#define AudioDeviceStop(id,io) ((void)++stopped_io)
#define AudioDeviceDestroyIOProcID(id,io) destroy_io()
#ifdef WM_USB_AUDIO_TRIAL
static unsigned reports, request_generation;
static void mock_selection(AudioDeviceID id, unsigned generation)
{
    assert(id == first_device);
    reports++;
    request_generation = generation;
}
#endif
#include "dualsense.m"

#ifdef WM_USB_AUDIO_TRIAL
static const bool trial = true;
#else
static const bool trial = false;
#endif

static void update(unsigned mode, double dt)
{
    seconds += dt;
    usb_update(input_connection, mode, 2, seconds);
}

static void render(unsigned channels)
{
    float frames[DS_FRAME * 4] = {0};
    AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{channels, sizeof(frames), frames}}};
    assert(callback);
    AudioTimeStamp time = {0};
    AudioBufferList input = {0};
    callback(8, &time, &input, &time, &list, &time, NULL);
    for (unsigned i = 0; i < DS_FRAME; i++) assert(!frames[4*i] && !frames[4*i+1]);
}

static void test_silent_output(void)
{
    endpoints = 1;
    level_db = -100;
    update(2, 1);
    assert(!usb_io && !usb_owns_grips && !guards && usb_status(2, 2, 1, false, false) == 7);
    level_db = -12;
    update(2, .51);
    assert(usb_io && !usb_quiet);
    hard_mute = true;
    update(2, .51);
    assert(!usb_io && !usb_owns_grips && usb_quiet);
    update(1, .01);
    usb_adjust_volume = true;
    update(2, .01);
    assert(!guards && usb_quiet); // never undo an explicit mute
    hard_mute = false;
    read_failed = true;
    update(2, .51);
    assert(!guards && !usb_io);
    read_failed = false;
    update(1, .01);
    level_db = -100;
    update(2, .01);
    update(2, .51);
    assert(guards == 1 && !usb_io && !usb_owns_grips);
    level_db = -12;
    update(2, .51);
    assert(usb_io && !usb_quiet && volume_writer >= 0);
    level_db = -100;
    update(2, .51);
    update(2, 1);
    assert(!usb_io && !usb_owns_grips && guards == 1); // respect later manual changes
    char b;
    assert(read(reader, &b, 1) == 0);
    close(reader);
    update(1, .01);
    update(2, .01);
    assert(guards == 2);
    level_db = -12;
    update(2, .51);
    assert(usb_io);
    usb_update(0, 0, 0, seconds);
    assert(!usb_io && read(reader, &b, 1) == 0);
    close(reader);
    // Reconnecting before the old helper exits must not claim its -12 dB.
    volume_guards = [NSMutableSet setWithObject:@"one"];
    input_connection = 2;
    endpoints = 0; // Bluetooth has input but no wired speaker or audio haptics.
    update(2, .01);
    assert(!usb_io && !usb_owns_grips && guards == 2);
    input_connection = 3;
    endpoints = 1;
    update(2, .01);
    assert(!usb_io && !checked_device && guards == 2);
    level_db = -100;
    [volume_guards removeAllObjects];
    read_failed = true;
    update(2, .06);
    assert(!usb_io && !checked_device && guards == 2);
    read_failed = false;
    uid_missing = true;
    update(2, .51);
    assert(!usb_io && !checked_device && guards == 2);
    uid_missing = false;
    update(2, .51);
    assert(!usb_io && checked_device == 8 && guards == 3);
    // A new endpoint may appear between polls without an input disconnect.
    int old_reader = reader;
    first_device = 9;
    update(2, .06);
    assert(read(old_reader, &b, 1) == 0);
    close(old_reader);
    assert(!usb_io && checked_device == 9 && guards == 4);
    level_db = -12;
    update(2, .06);
    assert(usb_io && volume_writer >= 0);
    usb_update(0, 0, 0, seconds);
    assert(!usb_io && read(reader, &b, 1) == 0);
    close(reader);
    first_device = 8;
    input_connection = 1;
    usb_adjust_volume = false;
    puts("Silent, muted, unavailable and restored DualSense output checks passed");
}

// Simulate a focus return while the volume helper starts. Keep ordinary
// vibration available and trace silence separately from real impacts.
static void test_resume_queue(void)
{
    endpoints = 1;
    unsigned initial = guards;
    usb_adjust_volume = true;
    level_db = -100;
    update(2, 1);
    PadAudio block = {.sample.connection = 1};
    for (unsigned i = 0; i < 96; i++) {
        if (i % 3 == 0) update(2, 0);
        block.left[0] = i % 2 ? .25f : 0;
        audio_push(&stream, &block, seconds);
        assert(!usb_io && !usb_owns_grips && !stream.count);
        seconds += DS_FRAME / 48000.;
    }
    assert(stream.stats.waiting_blocks == 96 && stream.stats.waiting_active_blocks == 48);
    assert(stream.stats.blocks == 96 && stream.stats.nonzero == 48 && !stream.stats.dropped);
    update(2, .06);
    assert(guards == initial + 1 && usb_retry - seconds > .49); // slow polling again
    usb_update(0, 0, 0, seconds);
    close(reader);

    // The helper finishes in 27 ms. On a 16 ms tick we can open at 64 ms.
    update(2, 1);
    for (unsigned i = 0; i < 12; i++) {
        if (i == 5) level_db = -12;
        if (i % 3 == 0) update(2, 0);
        audio_push(&stream, &block, seconds);
        assert(!usb_io && !usb_owns_grips && !stream.count);
        seconds += DS_FRAME / 48000.;
    }
    update(2, 0);
    assert(usb_io && !usb_quiet && guards == initial + 2);
    render(4);
    assert(!stream.stats.rendered && stream.stats.waiting_blocks == 12);
    for (unsigned i = 0; i < 64; i++) {
        audio_push(&stream, &block, seconds);
        render(4);
        seconds += DS_FRAME / 48000.;
    }
    assert(stream.stats.rendered == 64 * DS_FRAME && !stream.stats.dropped && !stream.stats.stale);
    // An actual overflow after playback starts must still count as a drop.
    for (unsigned i = 0; i <= DS_RING / DS_FRAME; i++) {
        audio_push(&stream, &block, seconds);
        seconds += DS_FRAME / 48000.;
    }
    assert(stream.stats.dropped == DS_FRAME && stream.stats.waiting_blocks == 12);
    usb_update(0, 0, 0, seconds);
    assert(!stream.count && volume_writer < 0);
    close(reader);
    usb_adjust_volume = false;
    puts("DualSense USB resume, fallback and overflow accounting passed");
}

static void test_device_recovery(void)
{
    update(2, 0); // Bluetooth only, no audio endpoint
    assert(!usb_io && !usb_owns_grips);
    endpoints = 2;
    update(2, 2);
    assert(!created);
    endpoints = 1;
    reject_mute = true;
    update(2, 2);
    assert(!started && destroyed == 1 && !usb_io);
    reject_mute = false;
    fail_start = true;
    update(2, 2);
    assert(!started && destroyed == 2 && !usb_io);
    fail_start = false;
    update(2, 2);
    assert(started == 1 && usb_io && usb_owns_grips == trial);
    PadAudio block = {.sample.connection = 1, .left = {.2f}};
    // Only the trial keeps the grips reserved during quiet passages.
    block.left[0] = .004f; // .0008 at strength 2
    audio_push(&stream, &block, seconds);
    render(4);
    update(2, .01);
    assert(usb_sending && usb_owns_grips == trial);
    block.left[0] = 0;
    block.right[0] = -.2f;
    audio_push(&stream, &block, seconds);
    render(4);
    update(2, .01);
    assert(usb_sending && usb_owns_grips);
    block.right[0] = .00003f;
    for (unsigned i = 0; i < 12; ++i) {
        audio_push(&stream, &block, seconds);
        render(4);
        update(2, .01);
        assert(usb_sending);
        if (i < 7) assert(usb_owns_grips);
    }
    assert(usb_owns_grips == trial);
    update(2, .26);
    assert(!usb_sending && !usb_owns_grips);
    update(2, 2); // no more callbacks, same ID
    assert(started == 2 && stopped_io == 1);
    seconds += 2;
    render(4); // silent but healthy
    update(2, .01);
    assert(started == 2 && !usb_owns_grips);
    render(2); // layout changed
    update(2, .01);
    assert(!usb_io && stopped_io == 2);
    update(2, 1);
    assert(!usb_io);
    update(2, 1.1);
    assert(usb_io && started == 3);
    endpoints = 0;
    update(2, 2);
    assert(!usb_io && !usb_owns_grips);
    endpoints = 1;
    update(2, 2);
    assert(usb_io);
    update(usb_mode(2, 2, 2), .01); // second native pad
    assert(!usb_io && stream.mode == 1);
    update(2, .01);
    assert(usb_io);
    update(0, .01);
    // Cycle the stream through trace, USB and mute without discovery.
    // The callback must never consume a block from the previous route.
    for (unsigned i = 1; i <= 1024; i++) {
        block.sample.connection = i;
        audio_configure(&stream, i, 2, 2);
        audio_push(&stream, &block, seconds);
        assert(stream.count == DS_FRAME);
        assert(audio_configure(&stream, i, usb_mode(2, i % 2 ? 2 : 0, i % 2 ? 2 : 1), 2));
        assert(stream.mode == 1 && !stream.count && !stream.last_output);
        audio_push(&stream, &block, seconds);
        assert(!stream.count);
        audio_configure(&stream, i, 0, 0);
    }
    assert(!usb_io && !callback && started == stopped_io && created == destroyed);
}

#ifdef WM_USB_AUDIO_TRIAL
static void test_mode_selection(void)
{
    endpoints = 1;
    update(1, 1);
    handoff(false, seconds);
    assert(!reports); // trace
    endpoints = 0;
    update(2, 1);
    handoff(false, seconds);
    assert(!reports); // Bluetooth
    endpoints = 1;
    update(2, 3);
    handoff(false, seconds);
    assert(reports == 1 && usb_selecting);
    selection_complete(request_generation, true);
    for (int i = 0; i < 100; i++) handoff(false, seconds);
    assert(usb_selected && reports == 1);
    update(2, .26);
    assert(!usb_owns_grips);
    handoff(true, seconds);
    handoff(false, seconds);
    assert(!usb_selected && reports == 1); // ordinary vibration, no new USB effect
    PadAudio block = {.sample.connection = 1, .left = {.3f}};
    audio_push(&stream, &block, seconds);
    render(4);
    update(2, .01);
    handoff(false, seconds);
    assert(reports == 2 && usb_selecting);
    unsigned stale = request_generation;
    update(1, .01);
    selection_complete(stale, true);
    assert(!usb_selected && !usb_io && !usb_owns_grips);
    update(2, .01);
    handoff(false, seconds);
    selection_complete(request_generation, false);
    update(2, .01);
    assert(!usb_io && !usb_owns_grips && usb_blocked);
    update(2, 3);
    handoff(false, seconds);
    assert(!usb_io && reports == 3); // no retry storm
    update(0, .01);
    update(2, .01);
    handoff(false, seconds);
    assert(usb_io && reports == 4);
    handoff(false, seconds + .26);
    selection_complete(request_generation, true);
    update(2, .27);
    assert(usb_blocked && !usb_selected && !usb_io && !usb_owns_grips);
    update(0, .01);
    assert(!usb_blocked);
}

static void test_trigger_restore(void)
{
    unsigned initial = reports;
    update(2, 1);
    handoff(false, seconds);
    selection_complete(request_generation, true);
    assert(usb_selected && reports == initial + 1);
    // Continuous quiet audio, including digital silence, retains ownership.
    PadAudio block = {.sample.connection = 1};
    for (unsigned i = 0; i < 300; i++) {
        block.left[0] = i % 120 == 30 ? .3f : 0;
        audio_push(&stream, &block, seconds);
        render(4);
        update(2, .005);
        assert(usb_owns_grips);
        handoff(false, seconds);
    }
    assert(reports == initial + 1);
    right_trigger(nil, 0, 13107);
    update(2, .03);
    handoff(false, seconds);
    assert(reports == initial + 1);
    left_trigger(nil, 0, 13107);
    update(2, .03);
    handoff(false, seconds);
    assert(reports == initial + 1); // allow both commands to settle
    update(2, .03);
    handoff(false, seconds);
    assert(usb_selecting && reports == initial + 2);
    left_trigger(nil, 0, 0); // release during an in-flight selection
    right_trigger(nil, 0, 0);
    selection_complete(request_generation, true);
    update(2, .06);
    handoff(false, seconds);
    assert(usb_selecting && reports == initial + 3);
    selection_complete(request_generation, true);
    right_trigger(nil, 0, 0); // unchanged
    assert(!usb_restore_at);
    active_tuning.trigger = 10;
    for (unsigned i = 1; i <= 16; i++) {
        right_trigger(nil, i, 0);
        update(2, .01);
        handoff(false, seconds);
        if (usb_selecting) selection_complete(request_generation, true);
    }
    assert(reports == initial + 4); // ramp cannot defer forever
    assert(!usb_owns_grips); // empty ring
    right_trigger(nil, 0, 0);
    update(1, .01);
    assert(!usb_restore_at && !usb_io);
    usb_trigger_changed();
    assert(!usb_restore_at); // no HID requests in trace mode
    update(0, .01);
    puts("DualSense USB quiet stream, trigger changes, coalescing and release passed");
}
#endif

// Overlap real operation 8, callbacks and F10 changes without opening a
// device. A contested callback may output silence, never a torn stereo pair.
static void test_audio_contention(void)
{
    stream = (PadStream){.connection = 1, .mode = 2, .gain = 2, .detail = true};
    dispatch_group_t tasks = dispatch_group_create();
    dispatch_queue_t queue = dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0);
    dispatch_group_async(tasks, queue, ^{
        PadAudio packet = {.sample = {.op = 8, .buttons = sizeof(PadAudio), .connection = 1}};
        for (unsigned i = 0; i < DS_FRAME; i++) {
            packet.left[i] = i / (float)DS_FRAME;
            packet.right[i] = -packet.left[i];
        }
        for (unsigned n = 0; n < 4096; n++) assert(!wm_dualsense_call(&packet));
    });
    dispatch_group_async(tasks, queue, ^{
        float output[4 * 96];
        AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{4, sizeof(output), output}}};
        for (unsigned n = 0; n < 4096; n++) {
            memset(output, 0xff, sizeof(output));
            actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL);
            for (unsigned i = 0; i < 96; i++) {
                assert(!output[4*i] && !output[4*i+1]);
                assert(output[4*i+2] == -output[4*i+3] && fabsf(output[4*i+2]) <= 1);
            }
        }
    });
    for (unsigned i = 0; i < 2048; i++) {
        os_unfair_lock_lock(&stream_lock);
        audio_configure(&stream, 1, i % 3, i % 11);
        assert(!stream.count && !stream.last_output);
        os_unfair_lock_unlock(&stream_lock);
    }
    assert(!dispatch_group_wait(tasks, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)));
    assert(!atomic_load(&usb_failed) && stream.count <= DS_RING);
    usb_close();
    assert(!stream.count && !stream.last_output && !stream.envelope);
}

int main(void)
{
    @autoreleasepool {
        test_device_recovery();
#ifdef WM_USB_AUDIO_TRIAL
        test_mode_selection();
        test_trigger_restore();
#endif
        test_silent_output();
        test_resume_queue();
        test_audio_contention();
        puts("DualSense simulated audio device loss, stall, failure and recovery passed");
    }
    return 0;
}
