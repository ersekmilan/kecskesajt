#include <assert.h>
#include <signal.h>
#include "dualsense.m"

// A minimal test double for the GameController properties we use. nil
// siblings act like the optional buttons absent from a controller.
@interface WMTestPad : NSObject
@property bool isPressed, nativeProfile;
@property GCDeviceHaptics *haptics;
@property float value, effect;
@property unsigned notch_updates;
@property float notch;
@property float start, strength;
@property bool allow_curve;
@property GCDualSenseAdaptiveTriggerMode mode;
@property GCDualSenseAdaptiveTriggerStatus status;
@property float armPosition;
@property WMTestPad *buttonA, *buttonB, *buttonX, *buttonY, *buttonMenu, *buttonOptions;
@property WMTestPad *leftThumbstickButton, *rightThumbstickButton, *touchpadButton;
@property WMTestPad *leftShoulder, *rightShoulder, *leftTrigger, *rightTrigger;
@property WMTestPad *leftThumbstick, *rightThumbstick, *xAxis, *yAxis;
@property WMTestPad *dpad, *up, *down, *left, *right;
@property WMTestPad *light, *extendedGamepad;
@property GCColor *color;
@end

@implementation WMTestPad
- (BOOL)isKindOfClass:(Class)class
{
    return (self.nativeProfile && class == GCDualSenseGamepad.class) || [super isKindOfClass:class];
}
- (void)setModeOff { self.effect = self.notch = self.strength = 0; }
- (void)setModeFeedbackWithStartPosition:(float)start resistiveStrength:(float)strength
{
    self.start = start;
    self.strength = strength;
    self.notch = self.effect = 0;
}
- (void)setModeFeedbackWithResistiveStrengths:(GCDualSenseAdaptiveTriggerPositionalResistiveStrengths)curve
{
    for (unsigned i = 0; i < GCDualSenseAdaptiveTriggerDiscretePositionCount; i++)
        if (!self.allow_curve && i != 7) assert(curve.values[i] == 0);
    self.notch_updates++;
    self.notch = curve.values[7];
    self.effect = 0;
}
- (void)setModeSlopeFeedbackWithStartPosition:(float)start endPosition:(float)end
    startStrength:(float)first endStrength:(float)last
{
    assert(start < end && first >= 0 && last <= 1);
    self.strength = last;
}
- (void)setModeWeaponWithStartPosition:(float)start endPosition:(float)end resistiveStrength:(float)strength
{
    assert(start < end && strength > 0 && strength <= 1);
    self.strength = strength;
}
- (void)setModeVibrationWithAmplitudes:(GCDualSenseAdaptiveTriggerPositionalAmplitudes)a frequency:(float)hz
{
    assert(hz > 0 && hz <= 1);
    self.effect = a.values[9];
}
- (void)setModeVibrationWithStartPosition:(float)start amplitude:(float)amount frequency:(float)hz
{
    assert(start >= 0 && start <= 1 && hz >= 0 && hz <= 1);
    self.effect = amount;
}
@end

// Hold Core Haptics' asynchronous completion until after the pad reconnects.
static CHHapticCompletionHandler finish_stop;
static unsigned pattern_stops;
@interface WMTestHaptics : NSObject
@property unsigned starts, updates, stops;
@property float volume, tone;
@property (copy) void (^resetHandler)(void);
@property (copy) void (^stoppedHandler)(CHHapticEngineStoppedReason);
@property (copy) CHHapticCompletionHandler startReply;
@end
@implementation WMTestHaptics
- (id)createEngineWithLocality:(GCHapticsLocality)locality { return self; }
- (void)startWithCompletionHandler:(CHHapticCompletionHandler)reply { self.startReply = reply; }
- (id)createPlayerWithPattern:(CHHapticPattern *)pattern error:(NSError **)error { return self; }
- (BOOL)sendParameters:(NSArray<CHHapticDynamicParameter *> *)params atTime:(NSTimeInterval)time error:(NSError **)error
{
    assert(params.count == 2);
    self.volume = params[0].value;
    self.tone = params[1].value;
    self.updates++;
    return YES;
}
- (BOOL)startAtTime:(NSTimeInterval)time error:(NSError **)error
{
    self.starts++;
    return YES;
}
- (BOOL)stopAtTime:(NSTimeInterval)time error:(NSError **)error
{
    assert(time == CHHapticTimeImmediate);
    pattern_stops++;
    self.stops++;
    return YES;
}
- (void)stopWithCompletionHandler:(CHHapticCompletionHandler)completion
{
    assert(completion && !finish_stop);
    finish_stop = [completion copy];
}
@end

static void test_stop_handles(void)
{
    __weak id old_engine, old_player;
    @autoreleasepool {
        grips[0].engine = (id)[WMTestHaptics new];
        grips[0].player = (id)[WMTestHaptics new];
        old_engine = grips[0].engine;
        old_player = grips[0].player;
        grips[0].low = 1;
        stop_handles();
        stop_handles();
        assert(!grips[0].engine && !grips[0].player && !grips[0].low && !grips[0].high && pattern_stops == 1);
    }
    @autoreleasepool {
        assert(old_engine && old_player && finish_stop);
        assert(dispatch_group_wait(pending_stops, DISPATCH_TIME_NOW) != 0);
        grips[0].engine = (id)[WMTestHaptics new];
        grips[0].player = (id)[WMTestHaptics new];
        grips[0].high = 10;
        finish_stop(nil);
        finish_stop = nil;
        assert(dispatch_group_wait(pending_stops, DISPATCH_TIME_NOW) == 0);
        assert(grips[0].engine && grips[0].player && grips[0].high == 10);
        clear_grip(&grips[0]);
    }
    assert(!old_engine && !old_player);
}

static void test_grips(void)
{
    NSSet *both = [NSSet setWithObjects:GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle, nil];
    assert(!separate_grips(both));
    prefer_split = true;
    assert(!separate_grips(nil));
    assert(!separate_grips([NSSet setWithObject:GCHapticsLocalityLeftHandle]));
    assert(!separate_grips([NSSet setWithObject:GCHapticsLocalityHandles]));
    assert(separate_grips(both));
    WMTestHaptics *left = [WMTestHaptics new], *right = [WMTestHaptics new];
    grips[0].engine = (id)left;
    grips[0].player = (id)left;
    grips[1].engine = (id)right;
    grips[1].player = (id)right;
    split = true;
    handles(32768, 0, 1);
    assert(left.starts == 1 && left.tone == 0 && right.starts == 0 && right.updates == 0);
    handles(32768, 65535, 1.01);
    assert(left.updates == 1 && fabs(left.volume - 0.5) < 0.001);
    assert(right.starts == 1 && right.tone == 1 && right.volume == 1);
    handles(0, 4096, 1.02);
    assert(left.stops == 1 && right.starts == 1 && right.updates == 2);
    handles(0, 0, 1.03);
    assert(right.stops == 1);
    prefer_split = split = false;
    clear_grip(&grips[1]);
    handles(65535, 65535, 1.04);
    assert(left.starts == 2 && left.volume == 1 && left.tone == 0.5 && right.updates == 2);
    handles(0, 0, 1.05);
    clear_grip(&grips[0]);
}

// Move each short request across a 120 Hz poll in 100 equal steps.
// Check the mock player, including the stop, without sleeping or a pad.
static void test_pulse_timing(void)
{
    const double period = 1.0 / 120;
    Sample pad = {.connection = 8};
    Sample on = {.op = 1, .connection = 8, .motors = {12000, 4000, 5000, 0}};
    Sample off = {.op = 1, .connection = 8, .motors = {0, 0, 0, 7000}};
    WMTestHaptics *player = [WMTestHaptics new];
    grips[0].engine = (id)player;
    grips[0].player = (id)player;
    double t = 1;
    for (unsigned mode = 0; mode < 2; mode++) {
        keep_pulses = mode;
        trace = !mode; // tracing alone must never change output
        for (unsigned ms = 1; ms <= 8; ms++) {
            unsigned before = player.starts;
            stats = (FeedbackStats){0};
            for (unsigned phase = 0; phase < 100; phase++, t += 0.1) {
                exchange(pad, t, true);
                double start = t + period * (phase + 0.5) / 100;
                double stop = start + ms * 0.001;
                bool between = stop < t + period;
                submit(&on, start);
                if (between) submit(&off, stop);
                Sample out = exchange(pad, t + period, true);
                handles(out.motors[0], out.motors[1], t + period);
                Sample latest_rumble = between ? off : on;
                assert(out.motors[2] == latest_rumble.motors[2] && out.motors[3] == latest_rumble.motors[3]);
                assert(grips[0].low == (between && !mode ? 0 : 12000));
                assert(grips[0].high == (between && !mode ? 0 : 4000));
                if (!between) submit(&off, stop);
                out = exchange(pad, t + 2 * period, true);
                handles(out.motors[0], out.motors[1], t + 2 * period);
                assert(!out.motors[0] && !out.motors[1] && player.starts == player.stops);
            }
            assert(player.starts - before == (mode ? 100 : 12 * ms));
            if (trace) assert(stats.short_pulses == 100 - 12 * ms);
        }
    }
    trace = keep_pulses = false;
    clear_grip(&grips[0]);
    exchange((Sample){0}, t, false);
}

static void test_pulse_lifetime(void)
{
    Sample pad = {.connection = 9};
    Sample low = {.op = 1, .connection = 9, .motors = {16000}};
    Sample high = {.op = 1, .connection = 9, .motors = {0, 700}};
    Sample off = {.op = 1, .connection = 9};
    keep_pulses = true;
    exchange(pad, 1, true);
    submit(&low, 1.001);
    submit(&high, 1.002);
    submit(&off, 1.003);
    Sample out = exchange(pad, 1.008, true);
    assert(out.motors[0] == 0 && out.motors[1] == 700); // one actual pair
    WMTestHaptics *player = [WMTestHaptics new];
    grips[0].engine = (id)player;
    handles(out.motors[0], out.motors[1], 1.008);
    assert(grips[0].starting.high == 700);
    grips[0].player = (id)player;
    out = exchange(pad, 1.016, true);
    handles(out.motors[0], out.motors[1], 1.016);
    assert(player.starts == 1 && grips[0].high == 700);
    handles(0, 0, 1.024);
    assert(player.stops == 1);
    clear_grip(&grips[0]);

    // The startup allowance runs from the request, not the first poll.
    grips[0].engine = (id)player;
    submit(&low, 1.1);
    submit(&off, 1.101);
    out = exchange(pad, 1.108, true);
    handles(out.motors[0], out.motors[1], 1.108);
    grips[0].player = (id)player;
    handles(0, 0, 1.136);
    assert(player.starts == 1 && !grips[0].starting.until);
    clear_grip(&grips[0]);

    submit(&low, 2);
    out = exchange(pad, 2.008, true);
    assert(out.motors[0] == 16000);
    submit(&low, 2.009);
    submit(&off, 2.010);
    assert(!exchange(pad, 2.016, true).motors[0]); // sustained rumble stops
    submit(&low, 3);
    submit(&off, 3.001);
    assert(!exchange(pad, 3.04, true).motors[0]); // stalled main queue
    submit(&low, 4);
    submit(&off, 4.001);
    exchange(pad, 4.002, false);
    assert(!exchange(pad, 4.004, true).motors[0]);
    submit(&low, 5);
    submit(&off, 5.001);
    pad.connection++;
    assert(!exchange(pad, 5.002, true).motors[0]);
    submit(&low, 5.003); // late old connection
    assert(!exchange(pad, 5.004, true).motors[0]);
    exchange((Sample){0}, 6, false);
    keep_pulses = false;
}

static void test_split_startup(void)
{
    WMTestHaptics *left = [WMTestHaptics new], *right = [WMTestHaptics new];
    grips[0].engine = (id)left;
    grips[1].engine = (id)right;
    grips[1].player = (id)right;
    keep_pulses = split = true;
    grip_until = 1.033;
    handles(400, 900, 1.008);
    assert(!left.starts && right.starts == 1 && grips[0].starting.low == 400);
    grips[0].player = (id)left;
    handles(0, 0, 1.016);
    assert(left.starts == 1 && right.stops == 1 && right.starts == 1);
    handles(0, 0, 1.024);
    assert(left.stops == 1);

    grips[0].player = nil;
    grip_until = 2.033;
    handles(400, 0, 2.008);
    handles(0, 700, 2.016);
    grips[0].player = (id)left;
    handles(0, 0, 2.024);
    assert(left.starts == 1 && right.starts == 2 && right.stops == 2);
    grips[0].player = nil;
    grip_until = 3.033;
    handles(400, 0, 3.008);
    clear_grip(&grips[0]);
    assert(!grips[0].starting.until);
    clear_grip(&grips[1]);
    keep_pulses = split = false;
}

static void test_feedback_stats(void)
{
    Sample s = {.connection = 7};
    Sample a = {.op = 1, .connection = 7, .motors = {0, 200, 0, 300}};
    Sample b = {.op = 1, .connection = 7, .motors = {500, 0, 400, 100}};
    trace = true;
    exchange(s, 1, true);
    submit(&a, 1.01);
    submit(&b, 1.02);
    Sample out = exchange(s, 1.03, true);
    assert(!memcmp(out.motors, b.motors, sizeof(b.motors)));
    assert(stats.calls == 2 && stats.replaced == 1);
    assert(stats.nonzero[0] == 1 && stats.nonzero[1] == 1 && stats.nonzero[2] == 1 && stats.nonzero[3] == 2);
    assert(stats.requested[0] == 500 && stats.requested[1] == 200);
    assert(stats.requested[2] == 400 && stats.requested[3] == 300);
    grips[0].low = 123;
    grips[0].high = 234;
    left_effect = 0.5;
    right_effect = 1;
    report_feedback(1.04, false);
    assert(stats.applied[0] == 123 && stats.applied[1] == 234);
    assert(stats.applied[2] == 32768 && stats.applied[3] == 65535);
    left_effect = right_effect = 0;
    clear_grip(&grips[0]);
    exchange(s, 1.05, false);
    submit(&a, 1.06);
    assert(stats.calls == 2);
    stats = (FeedbackStats){0};
    report_feedback(1.07, true);
    trace = false;
    exchange((Sample){0}, 1.08, false);
}

// A connection and a stream of idle packets alone do not verify input.
struct observations {
    uint64_t buttons;
    double peak[2];
};

static bool observe(struct observations *seen, Sample s)
{
    seen->buttons |= s.buttons;
    for (unsigned i = 0; i < 2; i++) seen->peak[i] = fmax(seen->peak[i], s.triggers[i]);
    return (seen->buttons & ~1ULL) || seen->peak[0] > 0.05 || seen->peak[1] > 0.05;
}

static void print_buttons(uint64_t buttons)
{
    static const char *const names[] = {
        "Options", "Touchpad/Create", "Cross", "Circle", "Square", "Triangle",
        "Up", "Down", "Left", "Right", "L1", "R1", "L3", "R3"
    };
    for (unsigned i = 0; i < sizeof(names) / sizeof(names[0]); i++)
        if (buttons & (1ULL << i)) printf(" %s", names[i]);
    putchar('\n');
}

// Match NOTCH_STRENGTH in apps/winmac/src/vehicle_notch.rs.
static const uint16_t vehicle_strength = UINT16_MAX / 5;

static void tune(uint64_t slot, uint64_t value)
{
    Sample option = {.op = 6, .buttons = slot, .motors = {value}};
    submit(&option, 0);
    assert(option.op == 0);
}

static void test_live_feedback(void)
{
    for (unsigned boost = 0; boost < 4; boost++) {
        Tuning t = {.grip = 10, .boost = boost};
        float prev = 0;
        assert(grip_volume(0, 0, t) == 0);
        for (unsigned n = 1; n <= UINT16_MAX; n++) {
            float v = grip_volume(n, 0, t);
            assert(v >= prev && v <= 1);
            prev = v;
        }
        assert(prev == 1 && grip_volume(UINT16_MAX, UINT16_MAX, t) == 1);
    }

    WMTestPad *l2 = [WMTestPad new], *r2 = [WMTestPad new];
    WMTestHaptics *player = [WMTestHaptics new];
    grips[0].engine = (id)player;
    grips[0].player = (id)player;
    Sample pad = {.connection = 20, .packet = 5};
    Sample rumble = {.op = 1, .connection = 20, .motors = {6554, 0, 65535, 65535}};
    exchange(pad, 1, true);
    submit(&rumble, 1.001);
    Sample out = exchange(pad, 1.01, true);
    handles(out.motors[0], out.motors[1], 1.01);
    assert(fabs(player.volume - 0.1) < 0.001);
    tune(1, 2); // medium boost on an unchanged request
    tune(2, 1);
    tune(4, 4);
    assert(active_tuning.boost == 0 && !keep_pulses);
    out = exchange(pad, 1.02, true);
    handles(out.motors[0], out.motors[1], 1.02);
    left_trigger((id)l2, out.motors[2], brake_level);
    assert(player.starts == 1 && player.updates == 2 && keep_pulses);
    assert(fabs(player.volume - 0.181) < 0.001 && fabs(l2.effect - 0.4) < 0.001);
    tune(0, 5);
    out = exchange(pad, 1.03, true);
    handles(out.motors[0], out.motors[1], 1.03);
    assert(fabs(player.volume - 0.0905) < 0.001);
    tune(0, 0);
    tune(2, 0);
    tune(3, 1);
    out = exchange(pad, 1.04, true);
    handles(out.motors[0], out.motors[1], 1.04);
    assert(player.stops == 1 && !keep_pulses && prefer_split && !split);
    assert(!memcmp(out.motors, rumble.motors, sizeof(out.motors)));
    clear_grip(&grips[0]);

    Sample car = {.op = 4, .connection = 20, .packet = 5, .buttons = 1,
                  .motors = {0, 0, 0, vehicle_strength}};
    Sample brake = {.op = 5, .connection = 20, .packet = 5, .buttons = 1,
                    .motors = {0, 0, vehicle_strength, 0}};
    submit(&car, 1.05);
    submit(&brake, 1.05);
    tune(5, 15);
    out = exchange(pad, 1.06, true);
    left_trigger((id)l2, out.motors[2], brake_level);
    right_trigger((id)r2, out.motors[3], notch_level);
    assert(fabs(l2.notch - 0.15) < 0.001 && l2.notch == r2.notch && !l2.effect);
    tune(5, 0);
    out = exchange(pad, 1.07, true);
    left_trigger((id)l2, out.motors[2], brake_level);
    right_trigger((id)r2, out.motors[3], notch_level);
    assert(!l2.notch && !r2.notch && fabs(l2.effect - 0.4) < 0.001);
    tune(4, 0);
    tune(5, 20);
    exchange(pad, 1.08, true);
    assert(brake_level == vehicle_strength && notch_level == vehicle_strength);
    out = exchange(pad, 1.31, true);
    left_trigger((id)l2, out.motors[2], brake_level);
    right_trigger((id)r2, out.motors[3], notch_level);
    assert(!brake_level && !notch_level && !l2.effect && !r2.effect);
    unsigned invalid[] = {11, 4, 2, 2, 11, 41, 11, 8, 3, 11, 4, 0};
    for (unsigned i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        Sample bad = {.op = 6, .buttons = i, .motors = {invalid[i]}};
        submit(&bad, 1.32);
        assert(bad.op == 6 && !tuning_changed);
    }
    tune(0, 10);
    tune(1, 0);
    tune(3, 0);
    tune(4, 10);
    assert(!exchange(pad, 1.36, true).connection); // settings never renew rumble
    assert(!prefer_split && !brake_level && !notch_level);
    exchange((Sample){0}, 1.37, false);
}

static void test_map_touch(void)
{
    Sample p = {.connection = 56, .packet = 77};
    Sample q = {.op = 9, .connection = 56};
    tune(10, 3);
    exchange(p, 2, true);
    submit(&q, 2.01);
    assert(q.op == 0 && !q.sticks[0] && !q.sticks[2]);
    map_touch(&touch, .4, .4, 0, 0, false); // opened while touching
    assert(!touch.dx && !touch.dy);
    map_touch(&touch, 0, 0, 0, 0, false);
    map_touch(&touch, .1, .1, 0, 0, false);
    map_touch(&touch, .105, .1, 0, 0, false);
    assert(!touch.dx);
    map_touch(&touch, .3, -.1, 0, 0, false);
    q.op = 9;
    submit(&q, 2.02);
    assert(fabs(q.sticks[0] - 0.1) < 1e-5 && fabs(q.sticks[1] - 0.1) < 1e-5);
    assert(!touch.dx && !touch.dy && !q.sticks[2]);
    map_touch(&touch, -.2, .1, .2, .1, false);
    map_touch(&touch, -.35, .1, .35, .1, false);
    assert(!touch.dx && !touch.dy && touch.zoom > 0);
    map_touch(&touch, .3, .1, 0, 0, false);
    assert(!touch.dx);
    Sample menu = {.op = 10, .buttons = 1};
    submit(&menu, 2.03);
    q.op = 9;
    submit(&q, 2.04);
    assert(q.op == 9 && !touch.zoom && !touch.until);
    menu.buttons = 0;
    submit(&menu, 2.05);
    submit(&q, 2.06);
    assert(q.op == 0 && !q.sticks[2]);
    map_touch(&touch, 0, 0, 0, 0, false);
    map_touch(&touch, -.5, .1, .5, .1, false);
    map_touch(&touch, -.2, .1, .2, .1, false);
    assert(touch.zoom < 0);
    q.op = 9;
    submit(&q, 2.4); // stale
    assert(!q.sticks[2]);
    exchange(p, 2.5, false);
    assert(!touch.until);
    tune(10, 0);
    exchange((Sample){0}, 2.6, false);
}

static void test_usb_detail(unsigned detail)
{
    PadStream s = {.connection = 1, .mode = 2, .gain = 2, .detail = detail};
    PadAudio a = {.sample.connection = 1};
    float out[4 * DS_FRAME] = {0};
    // A quiet pair and a full-scale impact on just one side.
    a.left[0] = .00842f;
    a.right[0] = -.00421f;
    a.left[1] = .125f;
    a.right[1] = 1.f;
    a.left[2] = .00842f;
    audio_push(&s, &a, 1);
    audio_pull(&s, out, DS_FRAME, 1.006);
    float lift = out[2] / (.00842f * .2f);
    if (detail == 2) assert(lift > 5.6f && lift < 5.7f);
    else assert(lift > 2.4f && lift < 2.5f);
    assert(s.stats.output_peak == .2f);
    double energy = 0;
    for (unsigned i = 0; i < 4 * DS_FRAME; i++) energy += (double)out[i] * out[i];
    assert(fabs(energy - s.stats.output_squares) < 1.e-10);
    assert(out[3] == -.5f * out[2] && out[6] == .025f && out[7] == .2f);
    assert(out[10] < .5f * out[2] && !out[11]);
    assert(fabs(s.stats.max_wait - .006) < 1.e-6);
    assert(s.stats.channels[0] < s.stats.channels[1] && !s.stats.clipped);
    assert(!audio_configure(&s, 1, 2, 10) && !s.envelope && !s.last_output);

    // 187.5 and 375 Hz, exact cycles per mixer block.
    for (unsigned i = 0; i < DS_FRAME; i++) {
        a.left[i] = .8 * sin((i + .25) * 2 * M_PI / DS_FRAME);
        a.right[i] = .4 * sin((i + .25) * 4 * M_PI / DS_FRAME);
    }
    s.stats = (AudioStats){0};
    for (unsigned n = 0; n < 128; n++) {
        double now = 2 + n * (DS_FRAME / 48000.);
        audio_push(&s, &a, now);
        audio_pull(&s, out, 17, now);
        audio_pull(&s, out + 68, DS_FRAME - 17, now);
        for (unsigned i = 0; i < DS_FRAME; i++) {
            float l = out[4*i+2], r = out[4*i+3];
            assert(!out[4*i] && !out[4*i+1] && fabsf(l) <= 1 && fabsf(r) <= 1);
            assert(l * a.left[i] > 0 && r * a.right[i] > 0);
            assert(fabsf(l * a.right[i] - r * a.left[i]) < 1.e-6f);
        }
    }
    assert(s.stats.crossings[0] == 128 && s.stats.crossings[1] == 256);
    assert(s.stats.rendered == 128 * DS_FRAME && !s.stats.dropped);

    // A new block behind a delayed impact must play without the old one.
    a.left[0] = 1;
    audio_push(&s, &a, 3);
    a.left[0] = 0;
    audio_push(&s, &a, 3.04);
    audio_pull(&s, out, DS_FRAME, 3.05);
    assert(!out[2] && !s.count && s.stats.stale == DS_FRAME);
    assert(audio_configure(&s, 2, 1, 2) && !s.envelope);
}

static void test_usb_curves(void)
{
    assert(usb_detail(NULL) == 2 && !usb_detail("") && !usb_detail("0"));
    assert(!usb_detail("3") && !usb_detail("2x") && !usb_detail("-1"));
    assert(usb_detail("1") == 1 && usb_detail("2") == 2);
    PadStream normal = {.detail = 1}, strong = {.detail = 2};
    float last = 0;
    for (unsigned i = 0; i <= 65536; ++i) {
        float x = i / 65536.f;
        float a = x * detail_gain(&normal, x);
        float b = x * detail_gain(&strong, x);
        assert(b >= a && b <= 1 && (!i || b > last));
        if (!i || x >= .25f) assert(a == b);
        if (i == 1024) assert(b > 2 * a);
        last = b;
    }
    assert(last == 1);
    for (unsigned i = 0; i < 19200; i++) detail_gain(&strong, 0);
    assert(detail_gain(&strong, .001f) > 5.9f);
    test_usb_detail(1);
    test_usb_detail(2);
}

static void test_usb_audio(void)
{
    PadStream s = {.connection = 5, .mode = 1, .gain = 2};
    PadAudio a = {.sample = {.op = 8, .connection = 5, .buttons = sizeof(PadAudio)},
                  .left = {-1, NAN, 5}, .right = {0.5, INFINITY, -5}};
    audio_push(&s, &a, 1);
    assert(!s.count && s.stats.blocks == 1 && s.stats.nonzero == 1 && s.stats.peak == 1);
    assert(s.stats.squares == 3.25 && s.stats.clipped == 2);
    s.mode = 2;
    audio_push(&s, &a, 1.01);
    float out[4 * (DS_FRAME + 1)] = {0};
    audio_pull(&s, out, DS_FRAME + 1, 1.02);
    assert(out[2] == -0.2f && out[3] == 0.1f && out[10] == 0.2f && out[11] == -0.2f);
    for (unsigned i = 0; i < DS_FRAME + 1; i++) {
        assert(!out[4*i] && !out[4*i+1]);
        if (i != 0 && i != 2) assert(!out[4*i+2] && !out[4*i+3]);
    }
    assert(!s.count && s.stats.rendered == DS_FRAME);
    assert(s.last_output == 1.02);
    assert(usb_mode(2, 2, 1) == 2 && usb_mode(0, 2, 1) == 0 && usb_mode(1, 2, 1) == 1);
    assert(usb_mode(2, 0, 1) == 1 && usb_mode(2, 2, 2) == 1 && usb_mode(2, 2, 0) == 1);
    assert(usb_playing(&s, 1.03) && !usb_playing(&s, 1.2));
    s.gain = 0;
    assert(!usb_playing(&s, 1.03));
    s.gain = 2;
    s.last_output = 0;
    assert(!usb_playing(&s, 1.03));
    assert(usb_status(0, 2, 1, false, false) == 0);
    assert(usb_status(1, 2, 1, false, false) == 1);
    assert(usb_status(2, 0, 1, false, false) == 2);
    assert(usb_status(2, 2, 2, true, false) == 3);
    assert(usb_status(2, 2, 1, false, false) == 4);
    assert(usb_status(2, 2, 1, true, false) == 5);
    assert(usb_status(2, 2, 1, true, true) == 6);
    // A new impact queued behind a silent block cannot mute rumble yet.
    PadAudio silence = {.sample = a.sample};
    audio_push(&s, &silence, 1.025);
    audio_push(&s, &a, 1.026);
    audio_pull(&s, out, DS_FRAME, 1.027);
    assert(!usb_playing(&s, 1.027));
    audio_pull(&s, out, DS_FRAME, 1.028);
    assert(usb_playing(&s, 1.028));
    for (unsigned i = 0; i < 9; i++) audio_push(&s, &a, 1.03 + i * 0.005);
    assert(s.count == DS_RING && s.stats.dropped == DS_FRAME);
    audio_pull(&s, out, 1, 1.2);
    assert(!s.count && s.stats.stale == DS_RING);
    s.connection++;
    audio_push(&s, &a, 1.21);
    assert(!s.count);
    AudioStreamBasicDescription format = {.mFormatID = kAudioFormatLinearPCM,
        .mSampleRate = 48000, .mBitsPerChannel = 32, .mChannelsPerFrame = 4,
        .mBytesPerFrame = 16, .mFormatFlags = kAudioFormatFlagIsFloat};
    assert(usb_format(format));
    format.mChannelsPerFrame = 2;
    assert(!usb_format(format));
    // The real callback must zero all samples on underrun.
    AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{4, sizeof(out), out}}};
    actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL);
    for (unsigned i = 0; i < sizeof(out)/sizeof(out[0]); i++) assert(!out[i]);
    assert(!usb_io);

    // Exercise the actual op 8 entry and callback on in-memory buffers only.
    stream = (PadStream){.connection = 5, .mode = 2, .gain = 2};
    a.sample.buttons--;
    assert(wm_dualsense_call(&a) != 0 && !stream.count);
    a.sample.buttons++;
    assert(!wm_dualsense_call(&a) && stream.count == DS_FRAME);
    assert(!stream.last_output);
    actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL);
    assert(stream.last_output && !stream.count && stream.stats.rendered == DS_FRAME);
    assert(out[0] == 0 && out[1] == 0 && out[2] == -0.2f && out[3] == 0.1f);
    assert(!wm_dualsense_call(&a) && stream.count);
    usb_close();
    assert(!stream.count && !stream.last_output && !usb_owns_grips);
    stream = (PadStream){0};
}

static void test_game_effects(void)
{
    WMTestPad *l = [WMTestPad new], *r = [WMTestPad new];
    l.allow_curve = true;
    assert(send_effect((id)l, (PadEffect){4, {2, 6, 4}}, 1) && l.strength == 0.5f);
    assert(send_effect((id)l, (PadEffect){8, {0, 8, 2, 8}}, 1) && l.strength == 1);
    assert(send_effect((id)l, (PadEffect){9, {10, 0,0,0,0,0,0,0,0,0,8}}, 0.5) && l.effect == 0.5f);
    assert(send_effect((id)l, (PadEffect){7, {0,0,0,0,0,0,2,3,2,2}}, 1) && l.notch == 3 / 8.f);
    assert(!send_effect((id)l, (PadEffect){7, {9}}, 1));
    assert(!send_effect((id)l, (PadEffect){5, {0, 3, 0}}, 1));
    assert(!send_effect((id)l, (PadEffect){4, {6, 2, 4}}, 1));
    assert(!send_effect((id)l, (PadEffect){8, {2, 2, 1, 1}}, 1));
    assert(!send_effect((id)l, (PadEffect){9, {10}}, 1));

    Sample pad = {.connection = 72, .packet = 5};
    tune(6, 5);
    tune(7, 1);
    exchange(pad, 2, true);
    Sample left = {.op = 7, .connection = 72, .packet = 5, .buttons = 2, .motors = {3, 0x0804}};
    Sample right = {.op = 7, .connection = 72, .packet = 5, .buttons = 3, .motors = {5, 0x200400}};
    Sample color = {.op = 7, .connection = 72, .packet = 5, .buttons = 4, .motors = {1, 0x3412ff}};
    submit(&left, 2.01);
    submit(&right, 2.01);
    submit(&color, 2.01);
    exchange(pad, 2.02, true);
    assert(game_trigger((id)l, 0, 0) && l.strength == 0.5f);
    assert(game_trigger((id)r, 1, 0) && r.effect == 0.5f);
    unsigned rgb;
    assert(light_rgb(active_tuning.light, effects[2], NULL, &rgb) && rgb == 0xff1234);
    assert(light_rgb(2, effects[2], "AA0033", &rgb) && rgb == 0xaa0033);
    assert(!light_rgb(2, effects[2], "xx1122", &rgb));
    assert(light_rgb(3, effects[2], NULL, &rgb) && !rgb);
    assert(!light_rgb(0, effects[2], NULL, &rgb));
    tune(6, 0);
    exchange(pad, 2.03, true);
    assert(!game_trigger((id)l, 0, 0) && !l.strength);
    assert(game_trigger((id)r, 1, 0));
    assert(!game_trigger((id)r, 1, 1) && !r.effect);
    assert(game_trigger((id)r, 1, 0) && r.effect);
    color.motors[0] = 2;
    submit(&color, 2.04);
    exchange(pad, 2.05, true);
    assert(!light_rgb(1, effects[2], NULL, &rgb));
    exchange(pad, 4.1, true);
    assert(!game_trigger((id)r, 1, 0) && !r.effect);
    Sample car = {.op = 4, .connection = 72, .packet = 5, .buttons = 42};
    submit(&car, 4.11);
    left.motors[3] = 42;
    submit(&left, 4.12);
    submit(&right, 4.12); // previous token
    exchange(pad, 4.13, true);
    assert(!effects[0].kind && !effects[1].kind);
    right.motors[3] = 42;
    submit(&right, 4.14);
    exchange(pad, 4.15, true);
    assert(effects[1].kind == 5);
    car.buttons = 43;
    submit(&car, 4.16);
    exchange(pad, 4.17, true);
    assert(!effects[1].kind);
    color.motors[0] = 1;
    submit(&color, 4.18);
    exchange(pad, 4.19, false);
    assert(!effects[2].kind);
    tune(7, 0);
    exchange((Sample){0}, 4.20, false);
}

static void test_live_light(void)
{
    // Exercise color writes and restoration on the real main-queue path
    // without acquiring a hardware controller.
    WMTestPad *pad = [WMTestPad new];
    pad.light = [WMTestPad new];
    GCColor *original = [[GCColor alloc] initWithRed:0 green:0 blue:1];
    pad.light.color = original;
    assert(!controller);
    controller = (id)pad;
    Sample input = {.connection = 140, .packet = 11};
    Sample event = {.op = 7, .connection = 140, .packet = 11, .buttons = 4,
                    .motors = {1, 0x0000ff}};
    tune(7, 1);
    exchange(input, 5, true);
    submit(&event, 5.01);
    exchange(input, 5.02, true);
    light();
    GCColor *red = pad.light.color;
    assert(red.red == 1 && !red.green && !red.blue);
    light();
    assert(pad.light.color == red); // unchanged colors cause no extra write
    event.motors[1] = 0x00ff00;
    submit(&event, 5.03);
    exchange(input, 5.04, true);
    light();
    assert(pad.light.color.green == 1 && !pad.light.color.red);
    tune(7, 3);
    exchange(input, 5.05, true);
    light();
    assert(!pad.light.color.red && !pad.light.color.green && !pad.light.color.blue);
    tune(7, 1);
    exchange(input, 5.06, true);
    light();
    assert(pad.light.color.green == 1);
    event.motors[0] = 2;
    submit(&event, 5.07);
    exchange(input, 5.08, true);
    light();
    assert(pad.light.color == original && !colored && !old_color);
    tune(7, 5);
    exchange(input, 5.09, true);
    light();
    assert(pad.light.color != original && colored);
    release_pad();
    assert(pad.light.color == original && !colored && !old_color);
    controller = nil;
    tune(7, 0);
    exchange((Sample){0}, 5.1, false);
}

static void test_vehicle_notch(void)
{
    WMTestPad *r2 = [WMTestPad new];
    Sample s = {.connection = 10, .packet = 12, .triggers = {0, 0.7}};
    exchange(s, 1, true);
    Sample poll = {.op = 3};
    submit(&poll, 1);
    assert(poll.packet == 12 && poll.connection == 10 && poll.triggers[1] == 0.7);
    Sample vibration = {.op = 1, .connection = 10, .motors = {1, 2, 3, 65535}};
    submit(&vibration, 1);
    right_trigger((id)r2, 65535, 0);
    assert(r2.effect == 1);
    Sample v = {.op = 4, .connection = 10, .packet = 12, .motors = {0, 0, 0, vehicle_strength}};
    submit(&v, 1.01);
    Sample out = exchange(s, 1.02, true);
    assert(!memcmp(out.motors, vibration.motors, sizeof(out.motors)));
    right_trigger((id)r2, out.motors[3], notch_level);
    right_trigger((id)r2, out.motors[3], notch_level);
    assert(r2.notch_updates == 1 && fabs(r2.notch - 0.20) < 0.001 && !r2.effect);
    out = exchange(s, 1.27, true);
    assert(notch_level == 0);
    right_trigger((id)r2, out.motors[3], notch_level);
    assert(!r2.notch && r2.effect == 1);
    submit(&v, 1.32);
    out = exchange(s, 1.38, true);
    assert(!out.connection && notch_level); // a refresh cannot extend rumble
    right_trigger((id)r2, 0, notch_level);
    assert(r2.notch && !r2.effect);
    v.motors[3] = 0;
    submit(&v, 1.39);
    exchange(s, 1.40, true);
    right_trigger((id)r2, 0, notch_level);
    assert(!r2.notch && !r2.effect);
    v.motors[3] = vehicle_strength;
    submit(&v, 1.41);
    exchange(s, 1.42, false);
    assert(!notch_level);
    poll = (Sample){.op = 3};
    submit(&poll, 1.43);
    assert(!poll.connection);
    s.packet++;
    exchange(s, 1.44, true);
    submit(&v, 1.45); // old focus
    exchange(s, 1.46, true);
    assert(!notch_level);
    v.packet = s.packet;
    submit(&v, 1.47);
    exchange(s, 1.48, true);
    assert(notch_level);
    s.connection++;
    exchange(s, 1.49, true);
    submit(&v, 1.50); // old controller
    exchange(s, 1.51, true);
    assert(!notch_level);
    exchange((Sample){0}, 1.52, false);
}

static void test_early_brake(void)
{
    WMTestPad *l2 = [WMTestPad new];
    Sample pad = {.connection = 23, .packet = 100, .triggers = {0, 0}};
    Sample car = {.op = 4, .connection = 23, .packet = 100, .buttons = 3,
                  .motors = {0, 0, 0, vehicle_strength}};
    Sample light = {.op = 5, .connection = 23, .packet = 100, .buttons = 3, .motors = {1}};
    Sample off = light, brake = light;
    off.motors[0] = brake.motors[0] = 0;
    brake.motors[2] = vehicle_strength;
    exchange(pad, 5, true);
    submit(&car, 5);
    submit(&light, 5);
    exchange(pad, 5.01, true);
    assert(!brake_level);
    pad.triggers[0] = 1;
    exchange(pad, 5.02, true);
    assert(!brake_level); // reverse from rest
    pad.triggers[1] = 0.8;
    exchange(pad, 5.03, true);
    assert(!brake_level); // do not arm against an already held L2
    pad.triggers[0] = 0;
    exchange(pad, 5.04, true);
    left_trigger((id)l2, 0, brake_level);
    assert(l2.notch_updates == 1 && fabs(l2.notch - 0.20) < 0.001);
    pad.triggers[1] = 0;
    pad.triggers[0] = 0.94;
    exchange(pad, 5.10, true);
    assert(brake_level == vehicle_strength && latest.triggers[0] == 0.94);
    submit(&car, 5.18);
    submit(&brake, 5.21);
    exchange(pad, 5.22, true);
    left_trigger((id)l2, 0, brake_level);
    assert(brake_level == vehicle_strength && l2.notch_updates == 1);
    submit(&light, 5.23);
    exchange(pad, 5.24, true);
    left_trigger((id)l2, 0, brake_level);
    assert(!brake_level && !l2.notch); // brake through zero into reverse
    pad.triggers[0] = 0;
    pad.triggers[1] = 1;
    submit(&car, 5.25);
    exchange(pad, 5.26, true);
    assert(brake_level);
    pad.triggers[1] = 0;
    pad.triggers[0] = 0.3;
    exchange(pad, 5.27, true);
    submit(&car, 5.45);
    submit(&car, 5.65);
    exchange(pad, 5.769, true);
    assert(brake_level == vehicle_strength); // 499 ms, still waiting for confirmation
    exchange(pad, 5.771, true);
    assert(!brake_level && notch_level); // no confirmed brake after handoff
    pad.triggers[0] = 0;
    pad.triggers[1] = 1;
    exchange(pad, 5.78, true);
    assert(brake_level);
    submit(&off, 5.79);
    exchange(pad, 5.80, true);
    assert(!brake_level);
    submit(&light, 5.81);
    exchange(pad, 5.82, true);
    assert(brake_level);
    car.buttons++;
    submit(&car, 5.83);
    submit(&light, 5.84);
    exchange(pad, 5.85, true);
    assert(!brake_level && !light_brake && !prepare_until);
    light.buttons = car.buttons;
    submit(&light, 5.86);
    exchange(pad, 5.87, true);
    pad.triggers[1] = 0;
    // A two-second coast within the same light profile still prepares
    // the first pull. It must time out before a later reverse from rest.
    for (int i = 1; i <= 12; i++) {
        double now = 5.87 + i * 0.2;
        submit(&car, now);
        exchange(pad, now, true);
        assert(!!brake_level == (i <= 11));
    }
    pad.triggers[0] = 1;
    exchange(pad, 8.28, true);
    assert(!brake_level);
    // A late brake confirmation should keep the same stop, without a gap.
    pad.triggers[0] = 0;
    pad.triggers[1] = 0.8;
    exchange(pad, 8.29, true);
    left_trigger((id)l2, 0, brake_level);
    unsigned before = l2.notch_updates;
    pad.triggers[0] = 0.8;
    pad.triggers[1] = 0;
    exchange(pad, 8.30, true);
    submit(&car, 8.46);
    submit(&car, 8.66);
    exchange(pad, 8.72, true);
    assert(brake_level == vehicle_strength);
    brake.buttons = car.buttons;
    submit(&brake, 8.75);
    exchange(pad, 8.82, true);
    left_trigger((id)l2, 0, brake_level);
    assert(brake_level == vehicle_strength && l2.notch_updates == before);
    exchange((Sample){0}, 8.83, false);
    left_trigger((id)l2, 0, brake_level);
    assert(!l2.notch);
}

// A synthetic 120 Hz controller with 30 Hz vehicle updates. The bridge
// receives only changes of effect. No title, timers or physical controller.
static void test_brake_retry(void)
{
    assert(!brake_retry_enabled(NULL, NULL));
    assert(!brake_retry_enabled(NULL, "1"));
    assert(!brake_retry_enabled("0", "1"));
    assert(!brake_retry_enabled("1", "0"));
    assert(!brake_retry_enabled("1", "invalid"));
    assert(brake_retry_enabled("1", NULL));
    assert(brake_retry_enabled("1", "1"));

    enum { ConfirmedStop = 4 }; // Other nonnegative values are zero-strength op 5 hints.
    WMTestPad *l2 = [WMTestPad new];
    // Exercise the entire driving sequence with opt-out, default and explicit on.
    const char *overrides[] = {"0", NULL, "1"};
    for (unsigned i = 0; i < 3; ++i) {
        bool enabled = i != 0;
        brake_retry = brake_retry_enabled("1", overrides[i]);
        __block Sample pad = {.connection = 27, .packet = 100};
        __block Sample car = {.op = 4, .connection = 27, .buttons = 3,
                              .motors = {0, 0, 0, vehicle_strength}};
        __block int tick = 0;
        exchange(pad, 20, true);
        void (^step)(int, double, double, int) = ^(int count, double left, double right, int effect) {
            for (int i = 0; i < count; ++i) {
                double now = 20 + ++tick / 120.;
                car.packet = pad.packet;
                if (tick % 4 == 1 || effect >= 0) submit(&car, now);
                if (effect >= 0 && !i) {
                    Sample signal = {.op = 5, .connection = pad.connection, .packet = pad.packet,
                                     .buttons = car.buttons,
                                     .motors = {effect == ConfirmedStop ? 0 : effect, 0,
                                                effect == ConfirmedStop ? vehicle_strength : 0, 0}};
                    submit(&signal, now);
                }
                pad.packet++;
                pad.triggers[0] = left;
                pad.triggers[1] = right;
                exchange(pad, now, true);
                assert(latest.triggers[0] == left && latest.triggers[1] == right);
                left_trigger((id)l2, 0, brake_level);
                assert(l2.notch == 0 || fabs(l2.notch - 0.20) < 0.001);
            }
        };

        // Reverse from rest, including a light effect and a simultaneous R2 press.
        step(600, 0, 0, 1);
        step(600, 1, 0, -1);
        assert(!brake_level);
        step(80, 1, 0.8, -1);
        step(80, 0, 0, -1);
        assert(!brake_level);
        // A throttle blip retains only the original short coast.
        step(30, 0, 0.8, -1);
        step(285, 0, 0, -1);
        step(1, 1, 0, -1);
        assert(!brake_level);

        // Long coast followed by a brake confirmation 21 samples after crossing.
        step(120, 0, 0.7, -1);
        step(349, 0, 0, -1);
        step(1, 0.74, 0, -1);
        assert(!!brake_level == enabled);
        unsigned updates = l2.notch_updates;
        step(20, 1, 0, -1);
        step(1, 1, 0, ConfirmedStop);
        assert(brake_level == vehicle_strength && l2.notch_updates == updates + !enabled);
        // Confirmed brake returning to light must release even with L2 held.
        step(1, 1, 0, 1);
        assert(!brake_level && !l2.notch);
        step(12, 0, 0, -1);
        step(24, 1, 0, -1);
        assert(!brake_level);

        // Three short taps spaced 97 and 68 samples apart, no new throttle.
        step(120, 0, 0.7, -1);
        step(20, 0, 0, -1);
        step(20, 0.8, 0, -1);
        assert(brake_level == vehicle_strength);
        step(77, 0, 0, -1);
        step(20, 0.8, 0, -1);
        assert(!!brake_level == enabled);
        step(48, 0, 0, -1);
        step(60, 0.8, 0, -1);
        assert(!!brake_level == enabled);
        step(2, 0.8, 0, -1);
        assert(!brake_level);
        step(10, 0, 0, -1);
        step(1, 1, 0, -1);
        assert(!brake_level); // cannot rearm an expired held pull

        // Repeated taps cannot move the absolute deadline.
        step(120, 0, 0.7, -1);
        for (int i = 0; i < 7; i++) {
            step(20, 0.8, 0, -1);
            step(40, 0, 0, -1);
        }
        step(29, 0.8, 0, -1);
        assert(!!brake_level == enabled);
        step(2, 0.8, 0, -1);
        assert(!brake_level);
        step(30, 0, 0, -1);
        step(120, 1, 0, -1);
        assert(!brake_level);

        // Recorded alternate sequence at 120 Hz. Five seconds on R2,
        // coast, brake, confirmation 43 packets later, then reverse from rest.
        step(600, 0, 1, AlternatePrepare);
        step(120, 0, 0, -1);
        step(43, 1, 0, -1);
        assert(!!brake_level == enabled);
        step(86, 1, 0, AlternateConfirm);
        assert(!!brake_level == enabled);
        step(49, 1, 0, AlternatePrepare);
        assert(!brake_level);
        step(624, 0, 0, BrakePrepare);
        step(660, 1, 0, -1);
        assert(!brake_level);

        // The same confirmation occurred during a coast with both pedals up.
        step(120, 0, 1, AlternatePrepare);
        step(44, 0, 0, -1);
        step(8, 0, 0, AlternateConfirm);
        assert(!brake_level);
        step(1, 0, 0, AlternatePrepare);
        step(1, 1, 0, AlternateConfirm);
        assert(!brake_level);

        // A delayed, mismatched or repeated confirmation must not create
        // or prolong resistance. A release cancels even without a game event.
        step(120, 0, 1, AlternatePrepare);
        step(65, 1, 0, -1);
        step(1, 1, 0, AlternateConfirm);
        assert(!brake_level);
        step(120, 0, 1, BrakePrepare);
        step(10, 1, 0, -1);
        step(1, 1, 0, AlternateConfirm);
        assert(!brake_level);
        step(120, 0, 1, AlternatePrepare);
        step(10, 1, 0, -1);
        step(20, 1, 0, AlternateConfirm);
        assert(!!brake_level == enabled);
        step(1, 0, 0, -1);
        step(1, 1, 0, -1);
        assert(!brake_level);
        step(120, 0, 1, AlternatePrepare);
        step(10, 1, 0, -1);
        step(70, 1, 0, AlternateConfirm);
        step(60, 1, 0, AlternateConfirm);
        assert(!brake_level);

        // Leaving the profile or changing vehicle discards even a qualified coast.
        step(1, 0, 0, BrakePrepare);
        step(120, 0, 0.7, -1);
        step(1, 0, 0, 0);
        step(1, 0, 0, 1);
        assert(!brake_level);
        step(120, 0, 0.7, -1);
        car.buttons++;
        step(1, 0, 0, 1);
        assert(!brake_level);
        step(120, 0, 0.7, -1);
        exchange((Sample){0}, 20 + (tick + 1) / 120., false);
        left_trigger((id)l2, 0, brake_level);
        assert(!brake_level && !brake_window.coast_until);
    }
    brake_retry = false;
}

static void test_vehicle_brake(void)
{
    WMTestPad *l2 = [WMTestPad new], *r2 = [WMTestPad new];
    Sample pad = {.connection = 12, .packet = 50, .triggers = {1, 0}};
    Sample frame = {.op = 4, .connection = 12, .packet = 50, .buttons = 1,
                    .motors = {0, 0, 0, vehicle_strength}};
    Sample effect = {.op = 5, .connection = 12, .packet = 50, .buttons = 1,
                     .motors = {0, 0, vehicle_strength, 0}};
    exchange(pad, 2, true);
    submit(&effect, 2);
    submit(&frame, 2);
    exchange(pad, 2.01, true);
    assert(!brake_level && notch_level == vehicle_strength); // L2 held without a brake signal
    Sample query = {.op = 3};
    submit(&query, 2.01);
    assert(query.motors[0] == frame.buttons && query.buttons == pad.buttons);
    Sample vibration = {.op = 1, .connection = 12, .motors = {0, 0, 65535, 0}};
    submit(&vibration, 2.02);
    submit(&effect, 2.02);
    Sample out = exchange(pad, 2.03, true);
    left_trigger((id)l2, out.motors[2], brake_level);
    right_trigger((id)r2, 0, notch_level);
    assert(fabs(l2.notch - 0.20) < 0.001 && l2.notch == r2.notch && !l2.effect);
    frame.motors[3] = 0;
    submit(&frame, 2.20);
    exchange(pad, 2.30, true);
    assert(brake_level == vehicle_strength && !notch_level); // independent, held across frames
    right_trigger((id)r2, 0, notch_level);
    effect.motors[2] = 0;
    submit(&effect, 2.31);
    out = exchange(pad, 2.32, true);
    left_trigger((id)l2, out.motors[2], brake_level);
    assert(!l2.notch && !r2.notch && l2.effect == 1); // Off restores current L2 vibration
    left_trigger((id)l2, 0, 0);
    effect.motors[2] = vehicle_strength;
    submit(&effect, 2.33);
    frame.buttons++;
    submit(&frame, 2.34);
    submit(&effect, 2.35); // delayed effect for the previous vehicle
    exchange(pad, 2.36, true);
    assert(!brake_level);
    effect.buttons = frame.buttons;
    submit(&effect, 2.37);
    exchange(pad, 2.38, true);
    assert(brake_level);
    submit(&effect, 2.58);
    exchange(pad, 2.60, true);
    assert(!brake_level && !brake_vehicle); // effects cannot renew vehicle presence
    submit(&frame, 2.61);
    submit(&effect, 2.62);
    exchange(pad, 2.63, false);
    assert(!brake_level && !brake_vehicle);
    pad.packet++;
    frame.packet++;
    exchange(pad, 2.64, true);
    submit(&frame, 2.65);
    submit(&effect, 2.66); // earlier focus
    exchange(pad, 2.67, true);
    assert(!brake_level);
    effect.packet++;
    submit(&effect, 2.68);
    exchange(pad, 2.69, true);
    assert(brake_level);
    frame.buttons = 0; // exit
    submit(&frame, 2.70);
    exchange(pad, 2.71, true);
    assert(!brake_level && !brake_vehicle);
    frame.buttons = effect.buttons;
    submit(&frame, 2.72);
    submit(&effect, 2.73);
    pad.connection++;
    exchange(pad, 2.74, true);
    assert(!brake_level && !brake_vehicle);
    exchange((Sample){0}, 2.75, false);
}

// The wide profile is only available in the standalone test. Cross uses
// the same positional feedback writer as the vehicle observer.
enum profile { Free, Cross, Circle, Profiles };
static const char *const profile_names[] = {"free", "Cross", "Circle"};
static enum profile profile_for(uint64_t buttons)
{
    switch (buttons & 12) {
        case 4: return Cross;
        case 8: return Circle;
        default: return Free; // both released, or both pressed
    }
}

static void set_profile(GCDualSenseAdaptiveTrigger *r2, enum profile profile)
{
    if (right_notch) right_trigger(r2, 0, 0);
    else [r2 setModeOff];
    if (profile == Cross) right_trigger(r2, 0, vehicle_strength);
    if (profile == Circle) [r2 setModeFeedbackWithStartPosition:0.4f resistiveStrength:1];
}

struct r2_probe {
    enum profile profile;
    double since, last_pull, peak[Profiles];
    NSInteger mode, status;
    float arm;
    bool feedback[Profiles], loaded[Profiles];
};

// Mode and status are asynchronous responses. Keep the transition in
// the log but don't credit the previous profile's load to the new one.
static bool sample_r2(struct r2_probe *p, GCDualSenseAdaptiveTrigger *r2, double pull, double now)
{
    NSInteger mode = r2.mode, status = r2.status;
    float arm = r2.armPosition;
    enum profile which = p->profile;
    bool changed = mode != p->mode || status != p->status || fabs(pull - p->last_pull) >= 0.04 ||
                   fabs(arm - p->arm) >= 0.04 || (!pull && p->last_pull);
    if (now - p->since >= 0.15) {
        p->peak[which] = fmax(p->peak[which], pull);
        if (mode == GCDualSenseAdaptiveTriggerModeFeedback) {
            p->feedback[which] = true;
            if (status == GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied) p->loaded[which] = true;
        }
    }
    if (changed) {
        p->mode = mode;
        p->status = status;
        p->last_pull = pull;
        p->arm = arm;
    }
    return changed;
}

static void test_r2_probe(void)
{
    WMTestPad *pad = [WMTestPad new];
    GCDualSenseAdaptiveTrigger *r2 = (id)pad;
    assert(profile_for(0) == Free && profile_for(4) == Cross && profile_for(8) == Circle && profile_for(12) == Free);
    set_profile(r2, Cross);
    assert(fabs(pad.notch - 0.20) < 0.001);
    set_profile(r2, Circle);
    assert(!pad.notch && pad.strength == 1 && pad.start == 0.4f);
    struct r2_probe p = {.profile = Circle, .since = 1};
    pad.mode = GCDualSenseAdaptiveTriggerModeFeedback;
    pad.status = GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied;
    assert(sample_r2(&p, r2, 0.8, 1.01) && !p.loaded[Circle]);
    pad.status = GCDualSenseAdaptiveTriggerStatusFeedbackNoLoad;
    assert(sample_r2(&p, r2, 0.1, 1.2) && p.feedback[Circle] && !p.loaded[Circle]);
    pad.status = GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied;
    assert(sample_r2(&p, r2, 0.75, 1.3) && p.loaded[Circle] && !p.loaded[Cross]);
    set_profile(r2, Cross);
    assert(!pad.strength && fabs(pad.notch - 0.20) < 0.001);
    set_profile(r2, Free);
    assert(!pad.notch && !right_notch);
    set_profile(r2, Circle);
    set_profile(r2, Free);
    assert(!pad.strength && !pad.notch && !right_notch);
}

// Run only the simulated engine callbacks. No timer or discovery is started.
static void drain_replies(void)
{
    __block bool done = false;
    dispatch_async(dispatch_get_main_queue(), ^{ done = true; });
    for (int i = 0; i < 100 && !done; i++)
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, .01, true);
    assert(done && !timer);
}

static void test_engine_recovery(void)
{
    WMTestHaptics *late = [WMTestHaptics new];
    start_grip(&grips[0], (id)late, GCHapticsLocalityHandles);
    stop_handles();
    WMTestHaptics *current = [WMTestHaptics new];
    start_grip(&grips[0], (id)current, GCHapticsLocalityHandles);
    late.startReply(nil);
    late.resetHandler();
    late.stoppedHandler(CHHapticEngineStoppedReasonIdleTimeout);
    finish_stop(nil);
    finish_stop = nil;
    drain_replies();
    assert(grips[0].engine == (id)current && !grips[0].player);
    current.startReply(nil);
    drain_replies();
    assert(grips[0].player == (id)current);
    current.resetHandler();
    drain_replies();
    assert(!grips[0].engine && !grips[0].player);
    split = true;
    start_grip(&grips[0], (id)current, GCHapticsLocalityLeftHandle);
    current.startReply([NSError errorWithDomain:@"Simulated startup failure" code:1 userInfo:nil]);
    drain_replies();
    assert(!split && !grips[0].engine && finish_stop);
    finish_stop(nil);
    finish_stop = nil;
    assert(!dispatch_group_wait(pending_stops, DISPATCH_TIME_NOW));
    for (unsigned i = 0; i < 256; i++) {
        @autoreleasepool {
            __weak WMTestHaptics *released;
            @autoreleasepool {
                WMTestHaptics *engine = [WMTestHaptics new];
                released = engine;
                start_grip(&grips[0], (id)engine, GCHapticsLocalityHandles);
                stop_handles();
                finish_stop(nil);
                finish_stop = nil;
            }
            assert(!released && !grips[0].engine);
        }
    }
}

static void test_suspend_and_switch(void)
{
    WMTestPad *a = [WMTestPad new], *b = [WMTestPad new], *other = [WMTestPad new];
    a.extendedGamepad = [WMTestPad new];
    b.extendedGamepad = [WMTestPad new];
    a.extendedGamepad.nativeProfile = b.extendedGamepad.nativeProfile = true;
    a.extendedGamepad.leftTrigger = [WMTestPad new];
    a.extendedGamepad.rightTrigger = [WMTestPad new];
    select_pad((id)@[other, a, b]);
    assert(controller == (id)a && native_count == 2);
    select_pad((id)@[b, a]);
    assert(controller == (id)a);
    Sample pad = {.connection = generation, .packet = 100};
    exchange(pad, 1, true);
    Sample car = {.op = 4, .connection = generation, .packet = 100, .buttons = 1,
                  .motors = {0, 0, 0, vehicle_strength}};
    submit(&car, 1);
    exchange(pad, 1.01, true);
    right_trigger((id)a.extendedGamepad.rightTrigger, 0, notch_level);
    assert(a.extendedGamepad.rightTrigger.notch > 0);
    suspend_pad();
    tick(); // must not discover devices
    assert(!controller && !accepting && !a.extendedGamepad.rightTrigger.notch);
    sleeping = false;
    select_pad((id)@[a]);
    assert(generation != pad.connection && controller == (id)a);
    pad.connection = generation;
    exchange(pad, 2, true);
    submit(&car, 2);
    exchange(pad, 2.01, true);
    assert(!notch_level && !brake_level && !effects[2].kind);
    select_pad((id)@[other, b]);
    assert(generation != pad.connection && controller == (id)b && native_count == 1);
    b.extendedGamepad.nativeProfile = false;
    select_pad((id)@[other, b]);
    assert(!controller && !native_count);
    exchange((Sample){0}, 3, false);
}

static void test_concurrent_mailbox(void)
{
    // Run the same mailbox operations as the mixer, pad poll and input
    // writers. Only the main queue exchanges state or consumes outputs.
    dispatch_group_t group = dispatch_group_create();
    dispatch_queue_t queue = dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0);
    for (int writer = 0; writer < 4; writer++) {
        dispatch_group_async(group, queue, ^{
            for (unsigned n = 0; n < 4096; n++) {
                Sample poll = {0};
                submit(&poll, 100);
                uint64_t v = (writer + 1) * 4000 + n;
                Sample feedback = {.op = 1, .connection = poll.connection, .motors = {v, v, v, v}};
                submit(&feedback, 100);
            }
        });
    }
    for (unsigned n = 1; n <= 4096; n++) {
        Sample pad = {.connection = n / 8 + 1, .packet = n};
        bool active = n % 16 != 0;
        Sample out = exchange(pad, 100, active);
        assert(!out.connection || (active && out.connection == pad.connection));
        assert(out.motors[0] == out.motors[1] && out.motors[2] == out.motors[3]);
    }
    assert(!dispatch_group_wait(group, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    exchange((Sample){0}, 101, false);
    assert(!accepting && !request.connection);
}

// Keep discovery disabled (trace only). Simulate a driver that is blocked
// for an entire release/reconnect cycle while the main timer keeps posting.
static void test_usb_worker(void)
{
    UsbRequest r = {.connection = 1, .audio = 1, .gain = 8, .pads = 1};
    post_usb(r);
    dispatch_sync(usb_queue, ^{});
    assert(read_usb(CACurrentMediaTime()).status == 1 && !usb_io);
    dispatch_semaphore_t resume = dispatch_semaphore_create(0);
    dispatch_async(usb_queue, ^{
        assert(!NSThread.isMainThread);
        assert(!dispatch_semaphore_wait(resume, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    });
    post_usb((UsbRequest){0});
    assert(!read_usb(CACurrentMediaTime()).status && usb_paused);
    r.triggers = true;
    post_usb(r);
    r.triggers = false;
    for (int i = 0; i < 1000; ++i) post_usb(r);
    assert(usb_pending && usb_request.triggers && usb_request.route >= 3);
    PadAudio a = {.sample = {.op = 8, .buttons = sizeof(PadAudio), .connection = 1}};
    assert(!wm_dualsense_call(&a) && !stream.stats.blocks);
    dispatch_semaphore_signal(resume);
    dispatch_sync(usb_queue, ^{});
    assert(!usb_paused && !usb_pending && !usb_request.triggers && !usb_io);
    assert(read_usb(CACurrentMediaTime()).status == 1);
    assert(!read_usb(CACurrentMediaTime() + 1).status);
    assert(!wm_dualsense_call(&a) && stream.stats.blocks == 1);
    post_usb((UsbRequest){0});
    dispatch_sync(usb_queue, ^{});
    assert(!stream.connection && usb_paused);
}

static void tests(void)
{
    Sample unknown = {.op = UINT64_MAX};
    assert(wm_dualsense_call(&unknown) != 0 && !timer);
    test_stop_handles();
    test_grips();
    test_pulse_timing();
    test_pulse_lifetime();
    test_split_startup();
    test_feedback_stats();
    test_live_feedback();
    test_map_touch();
    test_usb_audio();
    test_usb_curves();
    test_game_effects();
    test_live_light();
    test_vehicle_notch();
    test_vehicle_brake();
    test_early_brake();
    test_brake_retry();
    test_r2_probe();
    test_engine_recovery();
    test_suspend_and_switch();
    test_concurrent_mailbox();
    test_usb_worker();
    struct observations seen = {0};
    assert(!observe(&seen, (Sample){.connection = 1}));
    assert(!observe(&seen, (Sample){.buttons = 1})); // Options only exits
    assert(observe(&seen, (Sample){.triggers = {0.75, 0}}));
    assert(observe(&seen, (Sample){.triggers = {0, 1.0}}));
    assert(observe(&seen, (Sample){0}));
    assert(seen.peak[0] == 0.75 && seen.peak[1] == 1);
    seen = (struct observations){0};
    assert(observe(&seen, (Sample){.buttons = 4}));
    assert(observe(&seen, (Sample){.buttons = 8}));
    assert(seen.buttons == 12);

    struct swipe g = {0};
    assert(!swipe(&g, -0.5, 0.1, false, 1));
    assert(swipe(&g, 0.4, 0.2, false, 1.12) == 512);
    assert(swipe(&g, 0, 0, false, 1.15) == 512);
    assert(!swipe(&g, 0, 0, false, 1.25));
    assert(!swipe(&g, 0.1, -0.5, false, 2));
    assert(!swipe(&g, 0.1, 0.9, false, 2.5)); // slow drag
    assert(!swipe(&g, 0, 0, false, 3));
    assert(!swipe(&g, 0.1, -0.5, false, 3.1));
    assert(!swipe(&g, 0.1, 0.9, true, 3.2)); // click or second finger

    WMTestPad *p = [WMTestPad new], *key = [WMTestPad new];
    key.isPressed = true;
    p.dpad = [WMTestPad new];
    p.leftThumbstick = [WMTestPad new];
    p.leftThumbstick.yAxis = [WMTestPad new];
    p.leftThumbstick.yAxis.value = -0.5;
    p.rightTrigger = [WMTestPad new];
    p.rightTrigger.value = 0.75;
    p.buttonA = p.touchpadButton = p.dpad.up = p.dpad.right = p.rightThumbstickButton = key;
    Sample s = read_pad((id)p);
    assert(s.buttons == (4 | 2 | 64 | 512 | 8192));
    assert(s.sticks[1] == -0.5 && s.triggers[1] == 0.75 && !s.triggers[0]);
    p.touchpadButton = nil;
    p.buttonOptions = p.buttonMenu = key;
    assert((read_pad((id)p).buttons & 3) == 3);
    s.connection = 1;
    exchange(s, 1, true);
    Sample poll = {0};
    submit(&poll, 1);
    assert(poll.connection == 1 && poll.buttons == s.buttons);
    Sample out = {.op = 1, .connection = 1, .motors = {123, 456, 789, 32768}};
    submit(&out, 1);
    Sample sent = exchange(s, 1.01, true);
    assert(!memcmp(sent.motors, out.motors, sizeof(out.motors)));
    float last = 0;
    trigger((id)p.rightTrigger, sent.motors[3], &last);
    assert(fabs(p.rightTrigger.effect - 0.5) < 0.001);
    trigger((id)p.rightTrigger, 0, &last);
    assert(!p.rightTrigger.effect);
    assert(!exchange(s, 1.4, true).connection); // no refresh
    submit(&out, 2);
    assert(!exchange(s, 2.01, false).connection); // focus lost
    submit(&out, 2.02);
    assert(!exchange(s, 2.03, true).connection); // no replay on return
    submit(&out, 2.04);
    assert(exchange(s, 2.05, true).motors[3] == 32768);
    submit(&out, 3);
    s.connection = 2;
    assert(!exchange(s, 3.01, true).connection); // reconnected
    submit(&out, 3.02);
    assert(!exchange(s, 3.03, true).connection); // late write
    shutdown_pad();
    poll = (Sample){0};
    submit(&poll, 4);
    assert(!poll.connection);
    puts("DualSense input, map, USB routing, feedback, adaptive effects, light, focus and reconnect checks passed");
}

// Finish on the main thread so the test can release the trigger on Ctrl-C.
static volatile sig_atomic_t interrupted;
static void stop_comparison(int signum) { interrupted = 1; }

// The command-line test can read background input, but the DualSense on
// macOS only reported feedback mode when the sender was the front app.
@interface WMR2Window : NSObject <NSApplicationDelegate, NSWindowDelegate> {
    NSWindow *window;
    NSTextField *summary, *timerLabel, *stateLabel, *instructions[Profiles];
    NSProgressIndicator *travel;
    NSButton *button;
    GCDualSenseAdaptiveTrigger *r2;
    struct r2_probe probe;
    double elapsed, last, scan;
    bool running, foreground, done;
}
@end

@implementation WMR2Window
- (NSTextField *)line:(NSString *)text y:(int)y size:(int)size bold:(BOOL)bold
{
    NSTextField *label = [NSTextField labelWithString:text];
    label.frame = NSMakeRect(26, y, 488, size + 10);
    label.font = [NSFont systemFontOfSize:size weight:bold ? NSFontWeightSemibold : NSFontWeightRegular];
    [window.contentView addSubview:label];
    return label;
}

- (void)applicationDidFinishLaunching:(NSNotification *)note
{
    window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 540, 340)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable backing:NSBackingStoreBuffered defer:NO];
    window.title = @"DualSense  ·  R2 comparison";
    window.releasedWhenClosed = NO;
    window.delegate = self;
    [self line:@"Trigger resistance" y:279 size:22 bold:YES];
    timerLabel = [self line:@"60 s" y:281 size:16 bold:YES];
    timerLabel.alignment = NSTextAlignmentRight;
    summary = [self line:@"Looking for a DualSense…" y:252 size:14 bold:NO];
    travel = [[NSProgressIndicator alloc] initWithFrame:NSMakeRect(26, 225, 488, 16)];
    travel.indeterminate = NO;
    travel.maxValue = 1;
    [window.contentView addSubview:travel];
    stateLabel = [self line:@"Keep this window in front while testing." y:194 size:13 bold:NO];
    stateLabel.textColor = NSColor.secondaryLabelColor;
    instructions[Free] = [self line:@"1    R2 alone       Pull slowly, then release fully." y:154 size:14 bold:NO];
    NSString *cross = [NSString stringWithFormat:@"2    Hold ×          %.1f%% strength near 70%% travel.", 100.0 * vehicle_strength / 65535];
    instructions[Cross] = [self line:cross y:125 size:14 bold:NO];
    instructions[Circle] = [self line:@"3    Hold ○          Try R2 gently with a strong stop near 40%." y:96 size:14 bold:NO];
    [self line:@"Release both between pulls. Options ends the test." y:64 size:13 bold:NO];
    button = [NSButton buttonWithTitle:@"Start test" target:self action:@selector(toggle:)];
    button.frame = NSMakeRect(375, 16, 144, 36);
    button.enabled = NO;
    button.keyEquivalent = @"\r";
    [window.contentView addSubview:button];
    [window center];
    [window makeKeyAndOrderFront:nil];
    [NSApp activate];
    [NSTimer scheduledTimerWithTimeInterval:0.008 target:self selector:@selector(update:) userInfo:nil repeats:YES];
    puts("R2 window ready. Waiting for Start test.");
    printf("Cross strength=%.1f%% zone=7  Circle strength=100%% start=40%%\n", 100.0 * vehicle_strength / 65535);
}

- (void)toggle:(id)sender
{
    if (running) { [NSApp terminate:nil]; return; }
    if (!NSApp.active || !controller) return;
    running = true;
    last = CACurrentMediaTime();
    button.title = @"Finish";
    button.keyEquivalent = @"";
    puts("R2 comparison started");
}

- (void)releaseTrigger
{
    if (r2) set_profile(r2, Free);
    r2 = nil;
    probe.profile = Profiles;
}

- (void)applicationWillResignActive:(NSNotification *)note
{
    [self releaseTrigger];
    foreground = false;
    puts("R2 paused. Released trigger on focus loss.");
}

- (void)update:(NSTimer *)timer
{
    if (done) return;
    if (interrupted) { [NSApp terminate:nil]; return; }
    double now = CACurrentMediaTime();
    if (now >= scan) { select_pad(GCController.controllers); scan = now + 0.1; }
    GCDualSenseGamepad *pad = (id)controller.extendedGamepad;
    if (r2 && r2 != pad.rightTrigger) [self releaseTrigger];
    bool ready = NSApp.active && pad.rightTrigger != nil;
    button.enabled = running || ready;
    if (running && foreground && ready) elapsed += now - last;
    last = now;
    if (ready != foreground) printf("foreground=%d controller=%d\n", NSApp.active, !!pad);
    foreground = ready;
    if (elapsed >= 60) { [NSApp terminate:nil]; return; }
    if (!running || !ready) {
        if (r2) [self releaseTrigger];
        summary.stringValue = !pad ? @"Connect a DualSense to continue." :
            !NSApp.active ? @"Click this window to activate the test." : @"DualSense connected. Click Start test when ready.";
        stateLabel.stringValue = @"Keep this window in front while testing.";
        travel.doubleValue = 0;
        return;
    }
    if (!r2) { r2 = pad.rightTrigger; probe.profile = Profiles; }
    Sample a = read_pad(pad);
    if (a.buttons & 1) { [NSApp terminate:nil]; return; }
    enum profile next = profile_for(a.buttons);
    if (next != probe.profile) {
        probe.profile = next;
        probe.since = elapsed;
        probe.mode = -1;
        set_profile(r2, next);
        printf("%5.2fs request=%s active=%d\n", elapsed, profile_names[next], NSApp.active);
        for (int i = 0; i < Profiles; i++)
            instructions[i].textColor = i == next ? NSColor.controlAccentColor : NSColor.labelColor;
    }
    if (sample_r2(&probe, r2, a.triggers[1], elapsed)) {
        const char *load = "unknown";
        if (probe.mode == GCDualSenseAdaptiveTriggerModeFeedback) {
            if (probe.status == GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied) load = "applied";
            if (probe.status == GCDualSenseAdaptiveTriggerStatusFeedbackNoLoad) load = "idle";
        }
        printf("%5.2fs %-6s R2=%.2f mode=%ld status=%ld load=%s arm=%.2f\n",
               elapsed, profile_names[next], probe.last_pull, (long)probe.mode, (long)probe.status, load, probe.arm);
    }
    timerLabel.stringValue = [NSString stringWithFormat:@"%.0f s", ceil(60 - elapsed)];
    travel.doubleValue = a.triggers[1];
    summary.stringValue = [NSString stringWithFormat:@"R2 travel    %.0f%%     ·     %s", 100 * a.triggers[1], profile_names[next]];
    bool feedback = probe.mode == GCDualSenseAdaptiveTriggerModeFeedback;
    stateLabel.stringValue = !feedback ? @"Feedback off" :
        probe.status == GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied ? @"Feedback on   ·   Resistance engaged" :
        @"Feedback on   ·   Ready";
}

- (void)windowWillClose:(NSNotification *)note { [NSApp terminate:nil]; }

- (void)applicationWillTerminate:(NSNotification *)note
{
    done = true;
    [self releaseTrigger];
    shutdown_pad();
    for (int i = 0; i < Profiles; i++)
        printf("%-6s peak R2 %.2f  feedback mode seen %s  load reported %s\n",
               profile_names[i], probe.peak[i], probe.feedback[i] ? "yes" : "no", probe.loaded[i] ? "yes" : "no");
    puts("R2 comparison ended.");
}
@end

static int compare_r2(void)
{
    signal(SIGINT, stop_comparison);
    signal(SIGTERM, stop_comparison);
    setvbuf(stdout, NULL, _IOLBF, 0);
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    __attribute__((objc_precise_lifetime)) WMR2Window *ui = [WMR2Window new];
    NSApp.delegate = ui;
    [NSApp run];
    return 0;
}

static int live(void)
{
    // Terminal owns the foreground window. Opt in before the first controller
    // lookup, only in the standalone probe. Leave the game's focus policy alone.
    BOOL previous = GCController.shouldMonitorBackgroundEvents;
    GCController.shouldMonitorBackgroundEvents = YES;
    if (!GCController.shouldMonitorBackgroundEvents) {
        fputs("GameController event delivery unavailable.\n", stderr);
        return 1;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    puts("Controller events enabled for this test process.");
    puts("Connect one DualSense. Options exits. Stops after 60 seconds.");
    puts("L2/R2 test light feedback.");
    double start = CACurrentMediaTime();
    struct observations seen = {0};
    bool connected = false, input = false;
    Sample prev = {0};
    while (CACurrentMediaTime() - start < 60) {
        @autoreleasepool {
            Sample a = {0};
            wm_dualsense_call(&a);
            if (a.connection) {
                connected = true;
                input = observe(&seen, a);
                if (a.buttons != prev.buttons || a.connection != prev.connection ||
                    (a.triggers[0] == 0) != (prev.triggers[0] == 0) ||
                    (a.triggers[1] == 0) != (prev.triggers[1] == 0) ||
                    fabs(a.triggers[0] - prev.triggers[0]) + fabs(a.triggers[1] - prev.triggers[1]) > 0.05) {
                    printf("%5.2fs  buttons %04llx  L2 %.2f  R2 %.2f", CACurrentMediaTime() - start,
                           a.buttons, a.triggers[0], a.triggers[1]);
                    print_buttons(a.buttons);
                    prev = a;
                }
                if (a.buttons & 1) break;
                a.op = 1;
                a.motors[0] = a.motors[2] = a.triggers[0] * 16000;
                a.motors[1] = a.motors[3] = a.triggers[1] * 16000;
                wm_dualsense_call(&a);
            } else if (prev.connection) {
                printf("%5.2fs  disconnected\n", CACurrentMediaTime() - start);
                prev = (Sample){0};
            }
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.016]];
        }
    }
    shutdown_pad();
    GCController.shouldMonitorBackgroundEvents = previous;
    printf("Peak L2 %.2f  R2 %.2f  |  Buttons seen", seen.peak[0], seen.peak[1]);
    print_buttons(seen.buttons);
    if (!connected) puts("No DualSense detected.");
    else if (!input) puts("Controller detected, but no button or trigger input beyond Options.");
    return input ? 0 : 1;
}

// Optional wired preflight. Use the actual output path without starting
// GameController or a title. The only queued samples are zeros.
static int silent_usb_probe(void)
{
    AudioDeviceID candidate = usb_find(true);
    if (!candidate) {
        puts("No unique compatible USB endpoint");
        return 1;
    }
    usb_update(1, 2, 2, CACurrentMediaTime());
    if (!usb_io || usb_device != candidate) {
        usb_close();
        puts("Cannot start a verified output-only DualSense stream");
        return 1;
    }
    PadAudio silence = {.sample = {.op = 8, .connection = 1, .buttons = sizeof(PadAudio)}};
    for (unsigned i = 0; i < 40 && !atomic_load(&usb_failed); i++) {
        wm_dualsense_call(&silence);
        [NSThread sleepForTimeInterval:0.005];
    }
    os_unfair_lock_lock(&stream_lock);
    AudioStats stats = stream.stats;
    bool silent = !stats.nonzero && !stream.last_output;
    os_unfair_lock_unlock(&stream_lock);
    usb_close();
    bool ok = silent && stats.rendered && !atomic_load(&usb_failed);
    printf("USB output only, %u silent frames rendered, %u active blocks, %s\n",
           stats.rendered, stats.nonzero, ok ? "passed" : "failed");
    return ok ? 0 : 1;
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        if (argc == 2 && !strcmp(argv[1], "--probe-usb-output")) return silent_usb_probe();
        if (argc == 2 && !strcmp(argv[1], "--probe-usb")) {
            bool found = usb_find(true) != 0;
            puts(found ? "One compatible USB endpoint" : "No unique compatible USB endpoint");
            return found ? 0 : 1;
        }
        if (argc == 2 && !strcmp(argv[1], "--live")) return live();
        if (argc >= 2 && !strcmp(argv[1], "--live-notch")) {
            if (argc >= 3) printf("DualSense transport at launch = %s\n", argv[2]);
            return compare_r2();
        }
        tests();
        return 0;
    }
}
