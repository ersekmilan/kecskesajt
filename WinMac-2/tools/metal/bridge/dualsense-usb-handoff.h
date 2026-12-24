// Optional wired trial. Only the device queue changes routing. The HID write
// runs off both the input and audio threads, never while holding stream_lock.
// A route change invalidates outstanding work, including its completion.
#pragma once
#ifndef WM_USB_MOCK
#include "dualsense-usb-mode.h"
#endif

static atomic_uint usb_generation;
static bool usb_selected, usb_selecting, usb_blocked, usb_wait_for_signal;
static double usb_deadline;
static double usb_restore_at, usb_restore_limit;

// GameController writes (including mode off) can cancel the pad's audio
// selection. Let paired writes settle, but bound the delay during a ramp.
// Keep a pending change even if an older HID write is still in flight.
static void usb_trigger_changed(void)
{
    if (!usb_io || usb_blocked) return;
    double now = CACurrentMediaTime();
    if (!usb_restore_at) usb_restore_limit = now + 0.125;
    usb_restore_at = fmin(now + 0.050, usb_restore_limit);
}

static void cancel_selection(void)
{
    atomic_fetch_add(&usb_generation, 1);
    usb_selected = usb_selecting = false;
    usb_restore_at = 0;
}

static void selection_complete(unsigned generation, bool ok)
{
    if (generation != atomic_load(&usb_generation)) return;
    usb_selecting = false;
    usb_selected = ok;
    if (!ok) usb_blocked = true;
}

static void request_selection(AudioDeviceID device, unsigned generation)
{
#ifdef WM_USB_MOCK
    mock_selection(device, generation);
#else
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        @autoreleasepool {
            if (generation != atomic_load(&usb_generation)) return;
            bool ok = select_audio(device, &usb_generation, generation);
            dispatch_async(usb_queue ?: dispatch_get_main_queue(), ^{ selection_complete(generation, ok); });
        }
    });
#endif
}

// Prime at a quiet opening or after stopping standard feedback. The first
// standard vibration invalidates selection. Do not issue reports per frame.
static void handoff(bool standard, double now)
{
    if (!usb_io || usb_blocked) return;
    if (standard) {
        if (usb_selected || usb_selecting) cancel_selection();
        usb_wait_for_signal = true;
        return;
    }
    if (usb_wait_for_signal && !usb_owns_grips) return;
    usb_wait_for_signal = false;
    if (usb_selecting && now >= usb_deadline) {
        cancel_selection();
        usb_blocked = true;
    }
    if (usb_selecting || usb_blocked) return;
    if (usb_restore_at) {
        if (now < usb_restore_at) return;
        usb_restore_at = 0;
        usb_selected = false;
    }
    if (usb_selected) return;
    usb_selecting = true;
    usb_deadline = now + 0.25;
    request_selection(usb_device, atomic_load(&usb_generation));
}
