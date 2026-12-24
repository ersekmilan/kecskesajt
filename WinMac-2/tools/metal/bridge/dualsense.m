// One DualSense, read through GameController on the main queue. No Apple objects
// on Wine threads. A slow device write cannot hold up a game input read.
#import <AppKit/AppKit.h>
#import <GameController/GameController.h>
#import <CoreHaptics/CoreHaptics.h>
#import <QuartzCore/QuartzCore.h>
#include <os/lock.h>
#include <time.h>
#include "dualsense.h"
#include "dualsense-usb.h"

typedef struct wm_dualsense Sample;
#include "dualsense-touch.h"
static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
static Sample latest, request;
static double written;
static bool accepting;
static bool stopped, sleeping;
static id sleep_token, wake_token;
static uint64_t first_packet, resistance;
static uint64_t brake_vehicle, brake_request;
// Zero or the preparation hint from op 5. Never carry a window between profiles.
enum { BrakePrepare = 1, AlternatePrepare = 2, AlternateConfirm = 3 };
static uint64_t light_brake;
static double alternate_until;
static double prepare_until;
static bool brake_retry;
static struct {
    double throttle_since, coast_until, confirm_until;
} brake_window;
static double notch_until;
// Set by exchange on the main queue, consumed only there.
static uint64_t notch_level, brake_level;

// The producer updates only changed targets. The main queue snapshots
// them while holding the same lock used for input and ordinary rumble.
typedef struct {
    uint8_t kind, data[16];
} PadEffect;
static PadEffect mailbox[3], effects[3];
static double effect_until[2];

// Keep one real low/high pair, never a mix of maxima from different requests.
// The same deadline covers both the mailbox and an engine starting up.
typedef struct {
    uint64_t low, high;
    double until;
} GripPulse;
static const double pulse_window = 4.0 / 120.0;
static bool keep_pulses, grip_requested;
static GripPulse pending_pulse;
static double grip_until; // main queue only

typedef struct {
    unsigned grip, boost, trigger, resistance, adaptive, light, audio, gain, touchpad;
    bool pulses, split;
#ifdef WM_USB_SPEAKER
    unsigned scanner, speaker_level;
    bool speaker_enabled;
#endif
} Tuning;
static Tuning wanted = {.grip = 10, .trigger = 10, .resistance = 20};
static Tuning active_tuning = {.grip = 10, .trigger = 10, .resistance = 20};
static bool tuning_changed;
static void apply_tuning(Tuning next);

// Called under the mailbox lock. Only exchange touches live output.
static bool set_control(uint64_t slot, uint64_t value)
{
    switch (slot) {
    case 0: if (value > 10) return false; wanted.grip = (unsigned)value; break;
    case 1: if (value > 3) return false; wanted.boost = (unsigned)value; break;
    case 2: if (value > 1) return false; wanted.pulses = value; break;
    case 3: if (value > 1) return false; wanted.split = value; break;
    case 4: if (value > 10) return false; wanted.trigger = (unsigned)value; break;
    case 5:
        if (value && (value < 10 || value > 40 || value % 5)) return false;
        wanted.resistance = (unsigned)value;
        break;
    case 6: if (value > 10) return false; wanted.adaptive = (unsigned)value; break;
    case 7: if (value > 7) return false; wanted.light = (unsigned)value; break;
    case 8: if (value > 2) return false; wanted.audio = (unsigned)value; break;
    case 9: if (value > 10) return false; wanted.gain = (unsigned)value; break;
#ifdef WM_USB_SPEAKER
    case 11: if (value > 3) return false; wanted.scanner = (unsigned)value; break;
    case 12: if (value > 10) return false; wanted.speaker_level = (unsigned)value; break;
    case 13: if (value > 1) return false; wanted.speaker_enabled = value; break;
#endif
    case 10:
        if (value > 3) return false;
        wanted.touchpad = (unsigned)value;
        reset_touch(&touch, true);
        break;
    default: return false;
    }
    tuning_changed = true;
    return true;
}

// Count every request on the Wine thread. Polling only the last value
// each second misses short effects. Never log button or stick input here.
typedef struct {
    unsigned calls, nonzero[4], replaced, short_pulses;
    uint64_t requested[4], applied[4];
} FeedbackStats;
static FeedbackStats stats;
static bool trace, unread;

static void count_request(FeedbackStats *s, const Sample *a)
{
    s->calls++;
    for (unsigned i = 0; i < 4; i++) {
        uint64_t n = a->motors[i];
        if (n) s->nonzero[i]++;
        if (n > s->requested[i]) s->requested[i] = n;
    }
}

// GameInput bit order, matching gameinput.rs. Create and touchpad click both
// mean View. The OS keeps the PS button. Up on the thumbsticks is positive.
static Sample read_pad(GCDualSenseGamepad *p)
{
    GCControllerButtonInput *buttons[] = {
        p.buttonMenu, p.buttonOptions, p.buttonA, p.buttonB, p.buttonX, p.buttonY,
        p.dpad.up, p.dpad.down, p.dpad.left, p.dpad.right,
        p.leftShoulder, p.rightShoulder, p.leftThumbstickButton, p.rightThumbstickButton
    };
    Sample s = {
        .sticks = {p.leftThumbstick.xAxis.value, p.leftThumbstick.yAxis.value,
                   p.rightThumbstick.xAxis.value, p.rightThumbstick.yAxis.value},
        .triggers = {p.leftTrigger.value, p.rightTrigger.value}
    };
    for (unsigned i = 0; i < sizeof(buttons) / sizeof(buttons[0]); i++)
        if (buttons[i].isPressed) s.buttons |= 1ULL << i;
    if (p.touchpadButton.isPressed) s.buttons |= 2;
    return s;
}

// Under the mailbox lock. Do not carry a handoff through a change of
// effect, vehicle, connection or focus, even between two controller ticks.
static void set_brake(uint64_t strength, uint64_t light)
{
    alternate_until = 0;
    if (!light || light != light_brake) {
        prepare_until = 0;
        memset(&brake_window, 0, sizeof(brake_window));
    }
    light_brake = light;
    brake_request = strength;
}

// The alternate confirmation also occurs with both triggers up. Require
// an actual pull inside its own preparation window. A repeated event
// cannot renew the hold, even if the game misses the release.
static void update_brake(uint64_t strength, uint64_t hint, double now)
{
    if (!strength && brake_retry && hint == AlternateConfirm) {
        if (now < alternate_until) return;
        bool timely = now < prepare_until ||
            (now < brake_window.coast_until && now < brake_window.confirm_until);
        bool confirm = light_brake == AlternatePrepare && latest.triggers[0] > 0.05 && timely;
        set_brake(0, 0);
        if (confirm) alternate_until = now + 1.0;
        return;
    }
    bool prepare = hint == BrakePrepare || (brake_retry && hint == AlternatePrepare);
    set_brake(strength, !strength && prepare ? hint : 0);
}

// Retry follows the early braking opt-in. The title sends preparation
// hints only when vehicle braking and game effects are also active.
static bool brake_retry_enabled(const char *early, const char *retry_value)
{
    return early && !strcmp(early, "1") && (!retry_value || !strcmp(retry_value, "1"));
}

// Extra time only after sustained throttle on the same light curve.
// Releasing a short tap gives the next pull its own confirmation deadline.
// A held pull that timed out cannot rearm on release, nor can tapping L2
// extend the coast. There is no signed speed in this controller signal.
static bool retry_brake(double now, bool driving, double l2)
{
    if (!light_brake || !notch_level) {
        memset(&brake_window, 0, sizeof(brake_window));
        return false;
    }
    if (driving) {
        if (!brake_window.throttle_since) brake_window.throttle_since = now;
        if (now - brake_window.throttle_since >= 0.50) brake_window.coast_until = now + 3.75;
    } else {
        brake_window.throttle_since = 0;
    }
    if (brake_window.confirm_until && now >= brake_window.confirm_until) brake_window.coast_until = 0;
    if (l2 <= 0.05) brake_window.confirm_until = 0;
    else if (!brake_window.confirm_until) brake_window.confirm_until = now + 0.50;
    return now < brake_window.coast_until;
}

// The lock covers just copies. Drop a late request from an old pad. Expire
// feedback if the game stops refreshing it, including during a load.
static Sample exchange(Sample input, double now, bool focused)
{
    os_unfair_lock_lock(&lock);
    bool reset = input.connection != latest.connection || !focused || !accepting;
    if (reset) {
        reset_touch(&touch, true);
        memset(mailbox, 0, sizeof(mailbox));
        first_packet = input.packet;
        resistance = 0;
    }
    if (reset || now >= notch_until) {
        if (brake_vehicle) memset(mailbox, 0, 2 * sizeof(PadEffect));
        brake_vehicle = 0;
        set_brake(0, false);
    }
    for (unsigned i = 0; i < 2; i++)
        if (now >= effect_until[i]) mailbox[i] = (PadEffect){0};
    memcpy(effects, mailbox, sizeof(effects));
    notch_level = now < notch_until ? resistance : 0;
    brake_level = brake_request;
    // The light profile can also follow a stop. Never arm from L2 alone.
    // Allow a short coast. Once L2 starts moving, give the title only
    // 500 ms to confirm braking. A held L2 cannot extend either deadline.
    bool driving = light_brake && notch_level && input.triggers[0] <= 0.05 && input.triggers[1] >= 0.15;
    if (driving) prepare_until = now + 2.25;
    if (light_brake && input.triggers[0] > 0.05)
        prepare_until = fmin(prepare_until, now + 0.50);
    bool extended = brake_retry && retry_brake(now, driving, input.triggers[0]);
    bool prepared = (light_brake && now < prepare_until) || extended;
    bool in_vehicle = brake_vehicle != 0;
    if (input.triggers[0] <= 0.05) alternate_until = 0;
    if (prepared || now < alternate_until) brake_level = UINT16_MAX / 5;
    if (input.connection != latest.connection || !focused || now - written > 0.35)
        request = (Sample){0};
    accepting = focused && input.connection != 0;
    unread = false;
    latest = input;
    Sample out = request;
    bool changed = tuning_changed;
    Tuning next = wanted;
    tuning_changed = false;
    if (changed && (keep_pulses != next.pulses || !next.grip || !active_tuning.grip)) {
        pending_pulse = (GripPulse){0};
        keep_pulses = next.pulses;
    }
    if (keep_pulses || trace) {
        bool active = request.motors[0] || request.motors[1];
        grip_until = written + pulse_window;
        // Only bridge silence to silence. A stop after sustained rumble
        // must still take effect immediately, even after a repeated write.
        if (!reset && !active && !grip_requested && now < pending_pulse.until) {
            if (trace) stats.short_pulses++;
            if (keep_pulses) {
                out.motors[0] = pending_pulse.low;
                out.motors[1] = pending_pulse.high;
                grip_until = pending_pulse.until;
            }
        }
        pending_pulse = (GripPulse){0};
        grip_requested = active;
    }
    os_unfair_lock_unlock(&lock);
    if (changed) apply_tuning(next);
    // Re-evaluate held effects without rearming them or changing input.
    if (notch_level) notch_level = UINT16_MAX * active_tuning.resistance / 100;
    if (brake_level) brake_level = UINT16_MAX * active_tuning.resistance / 100;
    if (trace) {
        static bool prior, crossed;
        if (prepared != prior) {
            fprintf(stderr, "winmac_metal: DualSense L2 preparation %s packet=%llu L2=%.2f R2=%.2f brake=%s\n",
                    prepared ? "on" : "off", (unsigned long long)input.packet, input.triggers[0],
                    input.triggers[1], brake_level ? "on" : "off");
            prior = prepared;
        }
        if (!in_vehicle || input.triggers[0] <= 0.05) crossed = false;
        if (in_vehicle && !crossed && input.triggers[0] >= 0.70) {
            crossed = true;
            fprintf(stderr, "winmac_metal: DualSense L2 crossed 70%% packet=%llu stop=%s\n",
                    (unsigned long long)input.packet, !brake_level ? "off" :
                    extended && now >= prepare_until ? "retry" : prepared ? "early" : "brake");
        }
    }
    return out;
}

static void submit(Sample *a, double now)
{
    os_unfair_lock_lock(&lock);
    if (a->op == 0) *a = latest;
    else if (a->op == 9) {
        bool current = accepting && latest.connection == a->connection;
        if (current && map_request(&touch, a, now) && (wanted.touchpad & 1)) a->op = 0;
    }
    else if (a->op == 10) {
        touch.menu = a->buttons != 0;
        reset_touch(&touch, true);
    }
    else if (a->op == 6) {
        if (set_control(a->buttons, a->motors[0])) a->op = 0;
    }
    else if (a->op == 3) {
        *a = accepting ? latest : (Sample){0};
        a->motors[0] = accepting && now < notch_until ? brake_vehicle : 0;
    }
    else if ((a->op == 4 || a->op == 5 || a->op == 7) && accepting && a->connection == latest.connection &&
             a->packet >= first_packet && a->packet <= latest.packet && latest.packet - a->packet < 30) {
        if (a->op == 7) {
            if (a->buttons >= 2 && a->buttons <= 4) {
                unsigned i = (unsigned)a->buttons - 2;
                if (i == 2 || a->motors[3] == brake_vehicle) {
                    PadEffect effect = {0};
                    if (a->motors[0] <= 9 && a->motors[0] != 2) {
                        effect.kind = (uint8_t)a->motors[0];
                        memcpy(effect.data, &a->motors[1], sizeof(effect.data));
                    }
                    // Only the named brake profiles may resist L2 in a car.
                    // Vibration still passes through when a stop is disabled.
                    if (i != 2 && brake_vehicle && effect.kind != 5 && effect.kind != 9)
                        effect = (PadEffect){0};
                    mailbox[i] = effect;
                    // Hard expiry for missing release events. Light is latched.
                    if (i < 2) effect_until[i] = now + 2.0;
                }
            }
        } else if (a->op == 4) {
            if (a->buttons != brake_vehicle) memset(mailbox, 0, 2 * sizeof(PadEffect));
            // Only the frame producer can establish or renew a vehicle.
            if (now >= notch_until || brake_vehicle != a->buttons) set_brake(0, false);
            brake_vehicle = a->buttons;
            resistance = a->motors[3];
            notch_until = now + 0.25;
        } else if (brake_vehicle && brake_vehicle == a->buttons && now < notch_until) {
            // The title sends changes, not a fresh effect every frame.
            update_brake(a->motors[2], a->motors[0], now);
        }
    }
    else if (a->op == 1 && accepting && a->connection == latest.connection) {
        if (trace) {
            count_request(&stats, a);
            if (unread) stats.replaced++;
            unread = true;
        }
        if ((keep_pulses || trace) && (a->motors[0] || a->motors[1]))
            pending_pulse = (GripPulse){a->motors[0], a->motors[1], now + pulse_window};
        request = *a;
        written = now;
    }
    os_unfair_lock_unlock(&lock);
}

// Controller state stays on the main queue. A handle engine can be absent,
// even when the pad has adaptive triggers. Keep input and L2/R2 independent.
static GCController *controller;
static uint64_t generation;
// Stable addresses for delayed callbacks. The first slot also serves the
// single-player fallback for controllers without per-handle engines.
typedef struct {
    CHHapticEngine *engine;
    id<CHHapticPatternPlayer> player;
    uint64_t low, high;
    GripPulse starting;
    bool refresh;
} Grip;
static Grip grips[2];
static bool split, prefer_split;
static dispatch_group_t pending_stops;
static double retry;
static dispatch_source_t timer;
static float left_effect, right_effect;
static uint64_t left_notch, right_notch;
static GCColor *old_color;
static bool colored;
static unsigned last_color;
static PadEffect applied[2];
static unsigned applied_gain[2];

// An optional cardinal swipe pulses the corresponding D-pad direction.
// GameController reports (0,0) when no finger is on the surface. Ignore slow
// movement, a held click and two-finger contact. Require lift before rearming.
struct swipe {
    double began, until;
    float x, y;
    uint64_t bit;
    bool tracking, blocked;
};
static struct swipe gesture;


// The engine's applied levels say what was submitted to Apple's APIs.
// A physical effect still needs checking on the device. Never print under
// the mailbox lock or from the game's input thread.
static void report_feedback(double now, bool flush)
{
    static double next;
    if (!trace) return;
    uint64_t applied[] = {grips[0].low, grips[split ? 1 : 0].high,
        lroundf(left_effect * 65535), lroundf(right_effect * 65535)};
    os_unfair_lock_lock(&lock);
    for (unsigned i = 0; i < 4; i++)
        if (applied[i] > stats.applied[i]) stats.applied[i] = applied[i];
    if (next == 0) next = now + 1;
    if (!flush && now < next) {
        os_unfair_lock_unlock(&lock);
        return;
    }
    FeedbackStats s = stats;
    stats = (FeedbackStats){0};
    next = flush ? 0 : now + 1;
    os_unfair_lock_unlock(&lock);
    if (!s.calls && !s.short_pulses && !(s.applied[0] | s.applied[1] | s.applied[2] | s.applied[3])) return;
    fprintf(stderr, "winmac_metal: DualSense feedback time=%lld connection=%llu grips=%s calls=%u replaced=%u "
            "nonzero=[%u,%u,%u,%u] request_peak=[%llu,%llu,%llu,%llu] output_peak=[%llu,%llu,%llu,%llu] "
            "short_pulses=%u preserve=%d\n",
            (long long)time(NULL), generation, split ? "separate" : "combined", s.calls, s.replaced,
            s.nonzero[0], s.nonzero[1], s.nonzero[2], s.nonzero[3],
            s.requested[0], s.requested[1], s.requested[2], s.requested[3],
            s.applied[0], s.applied[1], s.applied[2], s.applied[3], s.short_pulses, keep_pulses);
}

static uint64_t swipe(struct swipe *g, float x, float y, bool cancel, double now)
{
    if (cancel) {
        *g = (struct swipe){.blocked = true};
    } else if (x == 0 && y == 0) {
        g->tracking = g->blocked = false;
    } else if (!g->blocked) {
        if (!g->tracking) {
            g->x = x;
            g->y = y;
            g->began = now;
            g->tracking = true;
        }
        float dx = x - g->x, dy = y - g->y;
        if (now - g->began > 0.4) g->blocked = true;
        else if (fmaxf(fabsf(dx), fabsf(dy)) > 0.55f) {
            if (fabsf(dx) > fabsf(dy)) g->bit = dx > 0 ? 512 : 256;
            else g->bit = dy > 0 ? 64 : 128;
            g->blocked = true;
            g->until = now + 0.08;
        }
    }
    return now < g->until ? g->bit : 0;
}

static void clear_grip(Grip *g)
{
    g->player = nil;
    g->engine = nil;
    g->low = g->high = 0;
    g->starting = (GripPulse){0};
    g->refresh = false;
}

static void stop_grip(Grip *g)
{
    if (!g->engine) return;
    CHHapticEngine *closing = g->engine;
    id<CHHapticPatternPlayer> pattern = g->player;
    if (g->low || g->high) [pattern stopAtTime:CHHapticTimeImmediate error:nil];
    clear_grip(g);

    // Core Haptics finishes its stop on a private queue. Releasing the
    // engine first can leave its callback without a player (-4810).
    if (!pending_stops) pending_stops = dispatch_group_create();
    dispatch_group_t stops = pending_stops;
    dispatch_group_enter(stops);
    [closing stopWithCompletionHandler:^(NSError *error) {
        // Keep this pair alive without touching a newly connected pad.
        (void)closing;
        (void)pattern;
        if (error) fprintf(stderr, "winmac_metal: DualSense grip stop failed (%ld)\n", (long)error.code);
        dispatch_group_leave(stops);
    }];
}

static void stop_handles(void)
{
    stop_grip(&grips[0]);
    stop_grip(&grips[1]);
}

static void handles_failed(NSError *error)
{
    fprintf(stderr, "winmac_metal: DualSense %s (%s)\n",
            split ? "separate grips unavailable, using combined output" : "grip feedback unavailable",
            error.localizedDescription.UTF8String ?: "no player");
    stop_handles();
    retry = split ? 0 : CACurrentMediaTime() + 5;
    split = false;
}

static bool separate_grips(NSSet<GCHapticsLocality> *locations)
{
    return prefer_split && [locations containsObject:GCHapticsLocalityLeftHandle]
                        && [locations containsObject:GCHapticsLocalityRightHandle];
}

static void apply_tuning(Tuning next)
{
    if (prefer_split != next.split) {
        prefer_split = next.split;
        bool separate = separate_grips(controller.haptics.supportedLocalities);
        if (split != separate) {
            stop_handles();
            split = separate;
            retry = 0;
        }
    }
    for (unsigned i = 0; i < 2; i++) {
        Grip *g = &grips[i];
        if (!next.grip || !next.pulses) g->starting = (GripPulse){0};
        if ((g->low || g->high) && (active_tuning.grip != next.grip || active_tuning.boost != next.boost))
            g->refresh = true;
    }
    active_tuning = next;
}

// Lift quiet requests smoothly. The slope stays positive even at high
// boost. Zero and full strength stay fixed before the master grip level.
static float grip_volume(uint64_t low, uint64_t high, Tuning t)
{
    static const float lift[] = {0, 0.5f, 1, 2};
    float x = fminf(1, hypotf(low, high) / 65535.f);
    return x * (1 + lift[t.boost] * (1 - x) * (1 - x)) * (t.grip / 10.f);
}

static void start_grip(Grip *g, GCDeviceHaptics *h, GCHapticsLocality where)
{
    CHHapticEngine *engine = g->engine = [h createEngineWithLocality:where];
    if (!engine) { handles_failed(nil); return; }
    __weak CHHapticEngine *owner = engine;
    void (^lost)(void) = ^{
        dispatch_async(dispatch_get_main_queue(), ^{
            if (owner && g->engine == owner) clear_grip(g);
        });
    };
    engine.resetHandler = lost;
    engine.stoppedHandler = ^(CHHapticEngineStoppedReason reason) { lost(); };
    [engine startWithCompletionHandler:^(NSError *error) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!owner || g->engine != owner) return;
            if (error) { handles_failed(error); return; }
            CHHapticEventParameter *intensity = [[CHHapticEventParameter alloc]
                initWithParameterID:CHHapticEventParameterIDHapticIntensity value:1];
            CHHapticEventParameter *sharpness = [[CHHapticEventParameter alloc]
                initWithParameterID:CHHapticEventParameterIDHapticSharpness value:0];
            CHHapticEvent *event = [[CHHapticEvent alloc] initWithEventType:CHHapticEventTypeHapticContinuous
                parameters:@[intensity, sharpness] relativeTime:0 duration:GCHapticDurationInfinite];
            NSError *err = nil;
            CHHapticPattern *pattern = [[CHHapticPattern alloc] initWithEvents:@[event] parameters:@[] error:&err];
            if (pattern) g->player = [g->engine createPlayerWithPattern:pattern error:&err];
            if (!g->player) handles_failed(err);
        });
    }];
}

// Keep a continuous player per locality. Low is soft and high is sharp.
static void update_grip(Grip *g, uint64_t low, uint64_t high, double now)
{
    if (g->starting.until && g->player) {
        if (!low && !high && now < g->starting.until) {
            low = g->starting.low;
            high = g->starting.high;
        }
        g->starting = (GripPulse){0};
    }
    if (!g->refresh && low == g->low && high == g->high) return;
    g->refresh = false;
    id<CHHapticPatternPlayer> player = g->player;
    if (!player) {
        if (keep_pulses && g->engine && (low || high))
            g->starting = (GripPulse){low, high, grip_until};
        return;
    }
    NSError *error = nil;
    if (!low && !high) {
        [player stopAtTime:CHHapticTimeImmediate error:&error];
    } else {
        CHHapticDynamicParameter *volume = [[CHHapticDynamicParameter alloc]
            initWithParameterID:CHHapticDynamicParameterIDHapticIntensityControl
            value:grip_volume(low, high, active_tuning) relativeTime:0];
        CHHapticDynamicParameter *tone = [[CHHapticDynamicParameter alloc]
            initWithParameterID:CHHapticDynamicParameterIDHapticSharpnessControl
            value:(float)high / (low + high) relativeTime:0];
        [player sendParameters:@[volume, tone] atTime:CHHapticTimeImmediate error:&error];
        if (!error && !g->low && !g->high)
            [player startAtTime:CHHapticTimeImmediate error:&error];
    }
    if (error) { handles_failed(error); return; }
    g->low = low;
    g->high = high;
}

static void handles(uint64_t low, uint64_t high, double now)
{
    if (!active_tuning.grip) low = high = 0;
    if ((low || high) && (!grips[0].engine || (split && !grips[1].engine))) {
        GCDeviceHaptics *h = controller.haptics;
        if (!h.supportedLocalities.count || CACurrentMediaTime() < retry) return;
        if (split) {
            if (!grips[0].engine) start_grip(&grips[0], h, GCHapticsLocalityLeftHandle);
            if (split && !grips[1].engine) start_grip(&grips[1], h, GCHapticsLocalityRightHandle);
        } else {
            GCHapticsLocality where = [h.supportedLocalities containsObject:GCHapticsLocalityHandles]
                ? GCHapticsLocalityHandles : GCHapticsLocalityDefault;
            start_grip(&grips[0], h, where);
        }
    }
    if (split) {
        // A newer pair supersedes both halves, even if one engine is late.
        if (low || high) grips[0].starting = grips[1].starting = (GripPulse){0};
        update_grip(&grips[0], low, 0, now);
        if (split) update_grip(&grips[1], 0, high, now);
    } else {
        update_grip(&grips[0], low, high, now);
    }
}

// Consumed by the next USB request, after both trigger writes.
static bool trigger_dirty;
static void trigger_changed(void)
{
    if (usb_queue) trigger_dirty = true;
    else usb_trigger_changed(); // standalone checks drive USB synchronously
}

static void trigger(GCDualSenseAdaptiveTrigger *button, uint64_t level, float *last)
{
    // The game supplies an amplitude per trigger, not the position of a stop.
    float amount = fminf(1, level / 65535.f) * (active_tuning.trigger / 10.f);
    if (amount == *last) return;
    if (amount == 0) [button setModeOff];
    else [button setModeVibrationWithStartPosition:0.05f amplitude:amount frequency:0.35f];
    trigger_changed();
    *last = amount;
}

// GameController chooses one mode per trigger. The brake and throttle
// use the same position but resume their own vibration independently.
static void vehicle_trigger(GCDualSenseAdaptiveTrigger *button, uint64_t level, uint64_t notch,
                            uint64_t *previous, float *vibration, const char *name)
{
    if (*previous != notch) {
        *previous = notch;
        if (trace) fprintf(stderr, "winmac_metal: DualSense vehicle %s %s\n", name, notch ? "on" : "off");
        if (notch) {
            GCDualSenseAdaptiveTriggerPositionalResistiveStrengths curve = {0};
            curve.values[7] = fminf(1, notch / 65535.f);
            [button setModeFeedbackWithResistiveStrengths:curve];
            *vibration = 0;
        } else {
            [button setModeOff];
        }
        trigger_changed();
    }
    if (!notch) trigger(button, level, vibration);
}

static void right_trigger(GCDualSenseAdaptiveTrigger *button, uint64_t level, uint64_t notch)
{
    vehicle_trigger(button, level, notch, &right_notch, &right_effect, "R2");
}

static void left_trigger(GCDualSenseAdaptiveTrigger *button, uint64_t level, uint64_t notch)
{
    static bool saw_mode, saw_load;
    vehicle_trigger(button, level, notch, &left_notch, &left_effect, "L2");
    if (!trace || !notch) {
        saw_mode = saw_load = false;
        return;
    }
    // The controller replies asynchronously. Report each milestone at
    // most once per braking effect, independently of the request log.
    if (!saw_load && button.mode == GCDualSenseAdaptiveTriggerModeFeedback) {
        if (!saw_mode) fprintf(stderr, "winmac_metal: DualSense L2 brake feedback mode confirmed\n");
        saw_mode = true;
        if (button.status == GCDualSenseAdaptiveTriggerStatusFeedbackLoadApplied) {
            saw_load = true;
            fprintf(stderr, "winmac_metal: DualSense L2 brake load reported\n");
        }
    }
}

#include "dualsense-effects.h"

// The main timer owns GameController. The serial queue owns Core Audio
// discovery, start/stop, HID callbacks and speaker routing. Coalesce ticks
// while macOS is busy, keeping trigger changes and disconnects as edges.
// Only the mailbox and rings need stream_lock. Never call a driver under it.
typedef struct {
    uint64_t connection, route, revision;
    unsigned audio, gain, pads, level, scanner;
    bool triggers, standard;
} UsbRequest;
static void post_usb(UsbRequest next);

static void release_pad(void)
{
    post_usb((UsbRequest){0});
    report_feedback(CACurrentMediaTime(), true);
    GCDualSenseGamepad *p = (id)controller.extendedGamepad;
    if (applied[0].kind) [p.leftTrigger setModeOff];
    if (applied[1].kind) [p.rightTrigger setModeOff];
    memset(applied, 0, sizeof(applied));
    left_trigger(p.leftTrigger, 0, 0);
    right_trigger(p.rightTrigger, 0, 0);
    trigger_dirty = false;
    stop_handles();
    if (colored && old_color) controller.light.color = old_color;
    colored = false;
    old_color = nil;
    retry = 0;
    gesture = (struct swipe){0};
}

static unsigned native_count;

static void select_pad(NSArray<GCController *> *pads)
{
    native_count = 0;
    for (GCController *c in pads)
        if ([c.extendedGamepad isKindOfClass:GCDualSenseGamepad.class]) native_count++;
    if ([controller.extendedGamepad isKindOfClass:GCDualSenseGamepad.class] &&
        [pads containsObject:controller]) return;
    if (controller) {
        release_pad();
        controller = nil;
        fprintf(stderr, "winmac_metal: DualSense disconnected\n");
    }
    for (GCController *c in pads) {
        if (![c.extendedGamepad isKindOfClass:GCDualSenseGamepad.class]) continue;
        controller = c;
        generation++;
        split = separate_grips(c.haptics.supportedLocalities);
        fprintf(stderr, "winmac_metal: native DualSense connected (grips %s, light %s)\n",
                !c.haptics.supportedLocalities.count ? "unavailable" : split ? "separate" : "combined",
                c.light ? "yes" : "no");
        break;
    }
}

// A sleeping Mac can resume with the same controller object and clock.
// Invalidate the connection before sleeping so the old pad's queued
// effects cannot be accepted after wake. Only the main queue owns this.
static void suspend_pad(void)
{
    sleeping = true;
    release_pad();
    controller = nil;
    exchange((Sample){0}, CACurrentMediaTime(), false);
}

#if defined(WM_USB_SPEAKER) && !defined(WM_SPEAKER_FIXTURE)
// Only on the device queue. Leave ordinary output untouched if the HID
// interface is unavailable. Retry failed discovery at most every 2 s.
static unsigned update_speaker(uint64_t connection, unsigned level, unsigned scanner, double now)
{
    static double retry_after;
    if (!level || !connection || !usb_io || usb_blocked) {
        if (speaker_pad) speaker_close();
        retry_after = 0;
        return level ? 2 : 1;
    }
    if (!speaker_pad) {
        if (now < retry_after) return 3;
        retry_after = now + 2;
        if (usb_find(false) != usb_device || atomic_load(&usb_retired) || !speaker_open()) return 3;
        return 3;
    }
    if (speaker_removed || !jack_clear || now - jack_time > .25) {
        if (speaker_removed || speaker_routed) speaker_close();
        return 3;
    }
    if (!speaker_routed && !speaker_select(true)) {
        speaker_close();
        retry_after = now + 2;
        return 3;
    }
    os_unfair_lock_lock(&stream_lock);
    static double next_report;
    // Flush the old level's counters before a live change. Never print
    // from the callback or while holding the stream lock.
    unsigned previous = speaker.level, mode = speaker.mode;
    bool changed = previous != level || mode != scanner || connection != speaker.connection;
    bool interrupted = changed && speaker.cue_left;
    bool log = trace && (changed || now >= next_report || speaker.stats.completed || speaker.stats.expired);
    SpeakerStats stats = {0};
    if (log) {
        next_report = now + 1;
        stats = speaker.stats;
        speaker.stats = (SpeakerStats){0};
    }
    configure_speaker(&speaker, connection, level, scanner);
    os_unfair_lock_unlock(&stream_lock);
    if (log && (stats.rendered || stats.stale || stats.dropped || stats.expired || stats.invalid || interrupted)) {
        double frames = stats.rendered ? stats.rendered : 1;
        fprintf(stderr, "DualSense speaker time=%lld rendered=%u peak=%.5f rms=%.5f input_peak=%.5f "
                        "input_rms=%.5f volume=%u mode=%u gain=%.3f limited=%u dropped=%u stale=%u "
                        "invalid=%u chime_frames=%u completed=%u expired=%u interrupted=%d "
                        "pad_frames=%u pad_peak=%.5f scanner_frames=%u scanner_peak=%.5f\n",
                (long long)time(NULL), stats.rendered, stats.peak, sqrt(stats.energy / frames),
                stats.input_peak, sqrt(stats.input_energy / frames), previous, mode, speaker_gain(previous),
                stats.limited, stats.dropped, stats.stale, stats.invalid, stats.cue_frames, stats.completed,
                stats.expired, interrupted, stats.frames[DS_PAD_VOICE], stats.source_peak[DS_PAD_VOICE],
                stats.frames[DS_SCANNER], stats.source_peak[DS_SCANNER]);
    }
    return 4;
}
#endif

typedef struct {
    unsigned status, speaker;
    bool owns;
    double time;
} UsbReply;
static UsbRequest usb_request;
static UsbReply usb_reply;
static bool usb_pending;

static void run_usb(void)
{
    static uint64_t route;
    os_unfair_lock_lock(&stream_lock);
    UsbRequest r = usb_request;
    atomic_store(&usb_retired, false);
    usb_request.triggers = usb_request.standard = false;
    usb_pending = false;
    os_unfair_lock_unlock(&stream_lock);

    // A release followed by a reconnect can collapse into one request,
    // even with the same pad and mode (for example a rapid focus change).
    if (route != r.route) {
        if (route) usb_update(0, 0, 0, CACurrentMediaTime());
        route = r.route;
    }
    double now = CACurrentMediaTime();
    usb_update(r.connection, usb_mode(r.audio, r.gain, r.pads), r.gain, now);
    os_unfair_lock_lock(&stream_lock);
    bool retired = r.revision != usb_request.revision;
    os_unfair_lock_unlock(&stream_lock);
    if (r.triggers) usb_trigger_changed();
    if (retired) return;
#ifdef WM_USB_AUDIO_TRIAL
    handoff(r.standard, CACurrentMediaTime());
#endif
    UsbReply reply = {
        .status = usb_status(r.audio, r.gain, r.pads, usb_io != NULL, usb_sending),
        .owns = usb_io && usb_owns_grips,
        .time = CACurrentMediaTime(),
    };
#if defined(WM_USB_SPEAKER) && !defined(WM_SPEAKER_FIXTURE)
    unsigned state = update_speaker(r.connection, r.level, r.scanner, reply.time);
    static unsigned last_state, last_mode, last_level;
    if (trace && (state != last_state || last_mode != r.scanner || last_level != r.level))
        fprintf(stderr, "DualSense speaker status=%u volume=%u mode=%u gain=%.3f\n",
                state, r.level, r.scanner, speaker_gain(r.level));
    last_level = r.level;
    last_mode = r.scanner;
    last_state = state;
    reply.speaker = state;
#endif
    os_unfair_lock_lock(&stream_lock);
    if (r.revision == usb_request.revision) {
        usb_reply = r.connection ? reply : (UsbReply){0};
        usb_paused = !r.connection;
    }
    os_unfair_lock_unlock(&stream_lock);
}

// Send an immutable snapshot to the device queue. A stale reply cannot
// suppress ordinary vibration, advertise a speaker or re-enable delivery.
static void post_usb(UsbRequest next)
{
    if (!usb_queue) {
        if (!next.audio) return;
        usb_queue = dispatch_queue_create("winmac.dualsense.usb", DISPATCH_QUEUE_SERIAL);
    }
    os_unfair_lock_lock(&stream_lock);
    UsbRequest old = usb_request;
    bool route = old.connection != next.connection ||
        usb_mode(old.audio, old.gain, old.pads) != usb_mode(next.audio, next.gain, next.pads);
    bool changed = route || old.gain != next.gain || old.audio != next.audio || old.pads != next.pads ||
        old.level != next.level || old.scanner != next.scanner;
    if (changed) {
        usb_reply = (UsbReply){0};
        usb_paused = true;
        if (route) atomic_store(&usb_retired, true);
        audio_flush(&stream);
#ifdef WM_USB_SPEAKER
        speaker_flush(&speaker);
#endif
#ifdef WM_USB_AUDIO_TRIAL
        if (route) atomic_fetch_add(&usb_generation, 1);
#endif
    }
    next.revision = old.revision + changed;
    next.route = old.route + route;
    if (!route) {
        next.triggers |= old.triggers;
        next.standard |= old.standard;
    }
    usb_request = next;
    bool schedule = !usb_pending;
    usb_pending = true;
    os_unfair_lock_unlock(&stream_lock);
    if (schedule) dispatch_async(usb_queue, ^{ @autoreleasepool { run_usb(); } });
}

static UsbReply read_usb(double now)
{
    os_unfair_lock_lock(&stream_lock);
    UsbReply reply = usb_reply;
    os_unfair_lock_unlock(&stream_lock);
    return now - reply.time < .25 ? reply : (UsbReply){0};
}

static void tick(void)
{
    if (stopped || sleeping) return;
    static double scan;
    static uint64_t packet;
    static bool was_focused;
    double now = CACurrentMediaTime();
    if (now >= scan) { select_pad(GCController.controllers); scan = now + 0.10; }
    bool focused = controller && (!NSApp || NSApp.isActive);
    if (!focused && was_focused) release_pad();
    was_focused = focused;
    GCDualSenseGamepad *p = (id)controller.extendedGamepad;
    Sample s = focused ? read_pad(p) : (Sample){0};
    if (focused && active_tuning.touchpad) {
        GCControllerDirectionPad *one = p.touchpadPrimary, *two = p.touchpadSecondary;
        float x = one.xAxis.value, y = one.yAxis.value, u = two.xAxis.value, v = two.yAxis.value;
        bool click = p.touchpadButton.isPressed;
        os_unfair_lock_lock(&lock);
        bool map = now < touch.until;
        bool suppress = map || touch.menu || !(active_tuning.touchpad & 2);
        if (map && (active_tuning.touchpad & 1)) map_touch(&touch, x, y, u, v, click);
        os_unfair_lock_unlock(&lock);
        if (suppress) gesture = (struct swipe){.blocked = true};
        else s.buttons |= swipe(&gesture, x, y, click || u != 0 || v != 0, now);
    } else {
        gesture = (struct swipe){0};
    }
    s.connection = controller ? generation : 0;
    UsbReply usb = focused && active_tuning.audio ? read_usb(now) : (UsbReply){0};
    s.motors[1] = usb.status;
#if defined(WM_USB_SPEAKER) && !defined(WM_SPEAKER_FIXTURE)
    if (focused) s.motors[2] = active_tuning.audio ? usb.speaker :
        (active_tuning.speaker_enabled && active_tuning.speaker_level ? 2 : 1);
#endif
    s.packet = ++packet;
    Sample out = exchange(s, now, focused);
    if (!focused) return;
    light();
    // The experimental actuator stream owns the grips while playing.
    // Keep GameController vibration available when the endpoint is absent.
    if (usb.owns && usb_mode(active_tuning.audio, active_tuning.gain, native_count) == 2) {
        // A Core Haptics player may finish starting during this USB block.
        // Discard its deferred pulse so it cannot double the same impact.
        grips[0].starting = grips[1].starting = (GripPulse){0};
        handles(0, 0, now);
    } else {
        handles(out.motors[0], out.motors[1], now);
    }
    if (!game_trigger(p.leftTrigger, 0, brake_level))
        left_trigger(p.leftTrigger, out.motors[2], brake_level);
    if (!game_trigger(p.rightTrigger, 1, notch_level))
        right_trigger(p.rightTrigger, out.motors[3], notch_level);
    static bool audio_active;
    if (active_tuning.audio || audio_active) {
        audio_active = active_tuning.audio != 0;
        post_usb((UsbRequest){
            .connection = s.connection, .audio = active_tuning.audio,
            .gain = active_tuning.gain, .pads = native_count, .triggers = trigger_dirty,
            .standard = grips[0].low || grips[0].high || grips[1].low || grips[1].high,
#ifdef WM_USB_SPEAKER
            .level = active_tuning.speaker_enabled ? active_tuning.speaker_level : 0,
            .scanner = active_tuning.scanner,
#endif
        });
    }
    trigger_dirty = false;
    report_feedback(now, false);
}

static void shutdown_pad(void)
{
    stopped = true;
    if (sleep_token || wake_token) {
        NSNotificationCenter *center = NSWorkspace.sharedWorkspace.notificationCenter;
        if (sleep_token) [center removeObserver:sleep_token];
        if (wake_token) [center removeObserver:wake_token];
        sleep_token = wake_token = nil;
    }
    if (timer) { dispatch_source_cancel(timer); timer = nil; }
    release_pad();
    controller = nil;
    exchange((Sample){0}, 0, false);
    // Only process exit waits. Focus changes and reconnects stay asynchronous.
    // Stay within the Wine suspension thread's 100 ms deadline.
    dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 75 * NSEC_PER_MSEC);
    if (usb_queue) {
        dispatch_semaphore_t drained = dispatch_semaphore_create(0);
        dispatch_async(usb_queue, ^{ dispatch_semaphore_signal(drained); });
        if (dispatch_semaphore_wait(drained, deadline))
            fprintf(stderr, "winmac_metal: DualSense USB stop timed out\n");
    }
    if (pending_stops && dispatch_group_wait(pending_stops, deadline))
        fprintf(stderr, "winmac_metal: DualSense grip stop timed out\n");
}

uint32_t wm_dualsense_call(void *args)
{
    Sample *a = args;
    // Reject unknown operations before scheduling GameController discovery.
#ifdef WM_USB_SPEAKER
    if (a->op == 12) {
        os_unfair_lock_lock(&stream_lock);
        unsigned level = speaker.level;
        bool ok = !usb_paused && speaker_test(&speaker, a->connection, CACurrentMediaTime());
        os_unfair_lock_unlock(&stream_lock);
        if (ok) a->op = 0;
        if (trace) fprintf(stderr, "DualSense speaker chime accepted=%d volume=%u gain=%.3f\n",
                           ok, level, speaker_gain(level));
        return ok ? 0 : 1;
    }
    if (a->op == 11) {
        if (a->buttons != sizeof(PadAudio) || a->packet >= DS_SOURCES) return 1;
        if (os_unfair_lock_trylock(&stream_lock)) {
            if (!usb_paused) speaker_push(&speaker, (unsigned)a->packet, ((PadAudio *)args)->left,
                         a->connection, CACurrentMediaTime());
            os_unfair_lock_unlock(&stream_lock);
        }
        return 0;
    }
#endif
    if (a->op > 10) return 1;
    if (a->op == 8) {
        if (a->buttons != sizeof(PadAudio)) return 1;
        if (os_unfair_lock_trylock(&stream_lock)) {
            if (!usb_paused) audio_push(&stream, args, CACurrentMediaTime());
            os_unfair_lock_unlock(&stream_lock);
        }
        return 0;
    }
    if (a->op == 2) {
        // The Wine suspension thread asks early, before TerminateProcess.
        if (NSThread.isMainThread) {
            shutdown_pad();
        } else {
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                shutdown_pad();
                dispatch_semaphore_signal(done);
            });
            // A closing window may already have stopped its run loop.
            dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC));
        }
        return 0;
    }
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const char *log = getenv("WINMAC_DUALSENSE_TRACE");
        trace = log && !strcmp(log, "1");
        brake_retry = brake_retry_enabled(getenv("WINMAC_DUALSENSE_EARLY_BRAKE"),
                                          getenv("WINMAC_DUALSENSE_BRAKE_RETRY"));
        if (trace && brake_retry) fprintf(stderr, "winmac_metal: DualSense L2 brake retry enabled\n");
        const char *pulses = getenv("WINMAC_DUALSENSE_PULSES");
        wanted.pulses = keep_pulses = pulses && !strcmp(pulses, "1");
        wanted.light = getenv("WINMAC_DUALSENSE_LIGHT") ? 2 : 0;
        tuning_changed = true;
        const char *routing = getenv("WINMAC_DUALSENSE_SPLIT");
        wanted.split = prefer_split = routing && !strcmp(routing, "1");
        const char *env = getenv("WINMAC_DUALSENSE_SWIPES");
        wanted.touchpad = env && !strcmp(env, "1") ? 2 : 0;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (stopped) return;
            const char *volume = getenv("WINMAC_DUALSENSE_USB_VOLUME");
            usb_adjust_volume = volume && !strcmp(volume, "1");
            stream.detail = usb_detail(getenv("WINMAC_DUALSENSE_USB_DETAIL"));
            NSNotificationCenter *center = NSWorkspace.sharedWorkspace.notificationCenter;
            sleep_token = [center addObserverForName:NSWorkspaceWillSleepNotification object:nil
                queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *n) { suspend_pad(); }];
            wake_token = [center addObserverForName:NSWorkspaceDidWakeNotification object:nil
                queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *n) { sleeping = false; }];
            timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
            dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, NSEC_PER_SEC / 120, NSEC_PER_MSEC);
            dispatch_source_set_event_handler(timer, ^{ @autoreleasepool { tick(); } });
            dispatch_resume(timer);
        });
    });
    submit(a, CACurrentMediaTime());
    return 0;
}
