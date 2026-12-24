// Entry 25 in metal-bridge.sh. Same layout as winmac_gpu::MetalDualSense.
// Only values cross the bridge. An output belongs to one connection.
#pragma once
#include <stdint.h>

struct wm_dualsense {
    // 0 poll returns USB status in motors[1] (off, trace, muted, multiple
    // pads, unavailable, opened, sending or silent output). No motor request is implied.
    // 1 rumble, 2 shutdown, 3 foreground poll. 4 and 5 use the
    // connection and packet from 3. 4 refreshes R2 in motors[3] with
    // the brake vehicle token in buttons (0 disables L2). 5 echoes the
    // token from 3's motors[0] in buttons and updates L2 in motors[2]
    // on a changed title effect. Zero strength releases. With zero strength,
    // motors[0] == 1 allows a short preparation during throttle handoff.
    // With early braking and retry: 2 prepares the alternate profile, 3 can confirm
    // only a pending pull on that same profile. Both carry zero strength.
    // 6 sets one output control. buttons = slot (grip, boost, pulses,
    // split, trigger vibration, vehicle resistance, adaptive, light).
    // motors[0] is the setting value.
    // 7 sends a title effect to buttons = 2 (L2), 3 (R2) or 4 (light).
    // motors = kind, two little-endian parameter words, vehicle token.
    // 6 also accepts slot 8 (audio mode) and 9 (USB gain).
    // 8 uses an extended PadAudio with buttons = sizeof(PadAudio) and
    // 256 left then 256 right Float32 samples following this prefix.
    // A recognized setting clears op. No controller or vehicle is required.
    // 9 consumes map drag/zoom in sticks[0..2]. 10 marks F10 active
    // in buttons. Control slot 10 selects map (1) and/or swipes (2).
    // Speaker trial only: slots 11 (scanner mode), 12 (volume), 13 (master enable).
    // Scanner mode 0 leaves the general pad route and the test chime available.
    // Op 12 plays one chime on the current ready connection and clears op on success.
    // Op 11 has the PadAudio size, mono in left. Packet 0 carries the
    // scanner and packet 1 the game's controller voices. Poll motors[2] reports
    // 0 unsupported, 1 disabled, 2 no USB, 3 waiting, 4 ready.
    uint64_t op, connection, packet, buttons;
    double sticks[4], triggers[2];
    uint64_t motors[4]; // low, high, left trigger, right trigger, each 0..65535
};
_Static_assert(sizeof(struct wm_dualsense) == 112, "DualSense ABI");
uint32_t wm_dualsense_call(void *args);
