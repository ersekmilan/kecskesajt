// Only linked by test-dualsense.sh --wine. Drive the real mailbox with a
// deterministic clock in place of the GameController timer. No controller,
// audio endpoint, application window or game is opened by this fixture.
#import <QuartzCore/QuartzCore.h>
static double clock_s = 10;
#define CACurrentMediaTime() clock_s
#define WM_USB_SPEAKER
#define WM_SPEAKER_FIXTURE
#define wm_dualsense_call pad_entry
#include "dualsense.m"
#undef wm_dualsense_call
#undef CACurrentMediaTime

uint32_t wm_dualsense_call(void *args)
{
    static uint64_t packet;
    Sample *a = args;
    if (a->op == 8 || a->op == 11 || a->op == 12) return pad_entry(args); // the actual extended audio ABI
    if (a->op == 2) {
        exchange((Sample){0}, clock_s, false);
        stream = (PadStream){0};
        speaker = (SpeakerQueue){0};
        return 0;
    }
    if (a->op != UINT64_MAX) {
        submit(a, clock_s);
        return 0;
    }

    // The Rust test checks this reply before sending any output requests.
    uint64_t action = a->buttons;
    uint64_t connection = a->connection;
    clock_s += a->packet / 1000.;
    *a = (Sample){.op = 0x574d54455354};
    switch (action) {
    case 3: // Accelerator only, L2 at rest.
    case 0: { // One GameController tick and the outputs it would apply.
        Sample pad = {.packet = ++packet, .connection = connection,
                      .buttons = 4, .triggers = {0.25, 0.75}};
        if (action == 3) pad.triggers[0] = 0;
        if (!connection) pad = (Sample){0};
        else pad.motors[1] = usb_status(active_tuning.audio, active_tuning.gain, 1, true,
                                        usb_playing(&stream, clock_s));
        if (connection) {
            if (!active_tuning.speaker_enabled || !active_tuning.speaker_level) pad.motors[2] = 1;
            else pad.motors[2] = active_tuning.audio == 2 && active_tuning.gain ? 4 : 2;
        }
        Sample out = exchange(pad, clock_s, connection != 0);
        unsigned mode = connection ? usb_mode(active_tuning.audio, active_tuning.gain, 1) : 0;
        os_unfair_lock_lock(&stream_lock);
        audio_configure(&stream, connection, mode, active_tuning.gain);
        unsigned level = mode == 2 && active_tuning.speaker_enabled ? active_tuning.speaker_level : 0;
        configure_speaker(&speaker, connection, level, active_tuning.scanner);
        os_unfair_lock_unlock(&stream_lock);
        unsigned rgb = 0;
        if (light_rgb(active_tuning.light, effects[2], NULL, &rgb)) a->buttons = rgb;
        memcpy(a->motors, out.motors, sizeof(out.motors));
        a->triggers[0] = brake_level;
        a->triggers[1] = notch_level;
        // Include both parameter words of the right trigger effect.
        a->sticks[0] = effects[0].kind;
        a->sticks[1] = effects[1].kind;
        a->sticks[2] = effects[1].data[0];
        a->sticks[3] = effects[1].data[10];
        break;
    }
    case 1: // Simulate a lift, pan and pinch on the open map.
        if (!touch.menu && clock_s < touch.until && (active_tuning.touchpad & 1)) {
            map_touch(&touch, 0, 0, 0, 0, false);
            map_touch(&touch, .125, .25, 0, 0, false);
            map_touch(&touch, .375, .125, 0, 0, false);
            map_touch(&touch, -.125, .125, .125, .125, false);
            map_touch(&touch, -.25, .125, .25, .125, false);
        }
        break;
    case 2: { // Consume one block in memory. No Core Audio device.
        float output[4 * DS_FRAME] = {0};
        a->buttons = stream.count;
        AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{4, sizeof(output), output}}};
        if (actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL)) return 1;
        for (unsigned i = 0; i < 4; i++) a->sticks[i] = output[i];
        a->triggers[0] = output[4 * DS_FRAME - 2];
        a->triggers[1] = output[4 * DS_FRAME - 1];
        break;
    }
    default: return 1;
    }
    return 0;
}
