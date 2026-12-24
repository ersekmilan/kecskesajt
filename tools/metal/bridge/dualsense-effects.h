// The Series effect numbers are shared with vehicle_brake.rs. The two
// APIs use different units. Translate positions and strengths separately.
// GameController exposes normalized frequency, without a Hz guarantee.
static bool send_effect(GCDualSenseAdaptiveTrigger *button, PadEffect e, float gain)
{
    const uint8_t *v = e.data;
    if (gain <= 0 || gain > 1) return false;
    switch (e.kind) {
    case 3:
        if (v[0] > 9 || !v[1] || v[1] > 8) return false;
        [button setModeFeedbackWithStartPosition:v[0] / 10.f resistiveStrength:gain * v[1] / 8.f];
        return true;
    case 4:
        if (v[0] < 2 || v[1] > 8 || v[0] >= v[1] || !v[2] || v[2] > 8) return false;
        [button setModeWeaponWithStartPosition:v[0] / 10.f endPosition:v[1] / 10.f
            resistiveStrength:gain * v[2] / 8.f];
        return true;
    case 5:
        if (v[0] > 9 || !v[1] || v[1] > 8 || !v[2]) return false;
        [button setModeVibrationWithStartPosition:v[0] / 10.f amplitude:gain * v[1] / 8.f
            frequency:v[2] / 255.f];
        return true;
    case 7: {
        GCDualSenseAdaptiveTriggerPositionalResistiveStrengths curve = {0};
        bool any = false;
        for (unsigned i = 0; i < 10; i++) {
            if (v[i] > 8) return false;
            any |= v[i] != 0;
            curve.values[i] = gain * v[i] / 8.f;
        }
        if (!any) return false;
        [button setModeFeedbackWithResistiveStrengths:curve];
        return true;
    }
    case 8:
        if (v[0] >= v[1] || v[1] > 9 || v[2] > 8 || v[3] > 8 || !(v[2] || v[3])) return false;
        [button setModeSlopeFeedbackWithStartPosition:v[0] / 10.f endPosition:v[1] / 10.f
            startStrength:gain * v[2] / 8.f endStrength:gain * v[3] / 8.f];
        return true;
    case 9: {
        GCDualSenseAdaptiveTriggerPositionalAmplitudes curve = {0};
        bool any = false;
        for (unsigned i = 0; i < 10; i++) {
            if (v[i + 1] > 8) return false;
            any |= v[i + 1] != 0;
            curve.values[i] = gain * v[i + 1] / 8.f;
        }
        if (!any || !v[0]) return false;
        [button setModeVibrationWithAmplitudes:curve frequency:v[0] / 255.f];
        return true;
    }
    default:
        return false;
    }
}

// One mode per side. A vehicle stop wins, followed by a live title
// effect, then the scalar fallback. Restore a held level on the same tick.
static bool game_trigger(GCDualSenseAdaptiveTrigger *button, unsigned side, uint64_t stop)
{
    PadEffect e = effects[side];
    unsigned gain = e.kind == 5 || e.kind == 9 ? active_tuning.trigger : active_tuning.adaptive;
    if (!stop && e.kind && gain) {
        if (applied_gain[side] == gain && !memcmp(&e, &applied[side], sizeof(e))) return true;
        if (send_effect(button, e, gain / 10.f)) {
            trigger_changed();
            applied[side] = e;
            applied_gain[side] = gain;
            if (side) right_notch = right_effect = 0;
            else left_notch = left_effect = 0;
            return true;
        }
    }
    if (applied[side].kind) {
        [button setModeOff];
        trigger_changed();
        applied[side] = (PadEffect){0};
    }
    return false;
}

static bool light_rgb(unsigned mode, PadEffect event, const char *hex, unsigned *rgb)
{
    static const unsigned fixed[] = {0, 0x2864ff, 0xff2020, 0xff8600, 0xffffff};
    if (mode == 1 && event.kind == 1) {
        *rgb = (unsigned)event.data[0] << 16 | (unsigned)event.data[1] << 8 | event.data[2];
    } else if (mode == 2 && hex && strlen(hex) == 6 && strspn(hex, "0123456789abcdefABCDEF") == 6) {
        *rgb = (unsigned)strtoul(hex, NULL, 16);
    } else if (mode >= 3 && mode <= 7) {
        *rgb = fixed[mode - 3];
    } else {
        return false;
    }
    return true;
}

static void light(void)
{
    if (!controller.light) return;
    unsigned rgb;
    const char *hex = active_tuning.light == 2 ? getenv("WINMAC_DUALSENSE_LIGHT") : NULL;
    if (!light_rgb(active_tuning.light, effects[2], hex, &rgb)) {
        if (colored && old_color) controller.light.color = old_color;
        old_color = nil;
        colored = false;
        return;
    }
    if (colored && last_color == rgb) return;
    if (!colored) old_color = controller.light.color;
    controller.light.color = [[GCColor alloc] initWithRed:(rgb >> 16) / 255.f
        green:((rgb >> 8) & 255) / 255.f blue:(rgb & 255) / 255.f];
    last_color = rgb;
    colored = true;
}
