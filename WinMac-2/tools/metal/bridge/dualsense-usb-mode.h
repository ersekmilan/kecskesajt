// Nonexclusive access to one wired gamepad for USB playback.
#pragma once
#import <IOKit/hid/IOHIDLib.h>

// Require one USB gamepad in the Sony DualSense family. Never match by
// name alone, or send raw reports to a Bluetooth or composite sibling.
static bool pad_matches(int vendor, int product, int page, int usage, NSString *transport)
{
    return vendor == 0x054c && (product == 0x0ce6 || product == 0x0df2) &&
        page == 1 && usage == 5 && [transport isEqualToString:@"USB"];
}

static IOHIDDeviceRef wired_pad(void)
{
    io_iterator_t devices = 0;
    if (IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOHIDDevice"),
                                     &devices) != KERN_SUCCESS) return NULL;
    IOHIDDeviceRef pad = NULL;
    unsigned count = 0;
    io_service_t entry;
    while ((entry = IOIteratorNext(devices))) {
        CFMutableDictionaryRef props = NULL;
        if (IORegistryEntryCreateCFProperties(entry, &props, NULL, 0) == KERN_SUCCESS && props) {
            NSDictionary *p = CFBridgingRelease(props);
            if (pad_matches([p[@"VendorID"] intValue], [p[@"ProductID"] intValue],
                            [p[@"PrimaryUsagePage"] intValue], [p[@"PrimaryUsage"] intValue],
                            p[@"Transport"])) {
                if (++count == 1) pad = IOHIDDeviceCreate(NULL, entry);
            }
        }
        IOObjectRelease(entry);
    }
    IOObjectRelease(devices);
    if (count > 1 && pad) { CFRelease(pad); pad = NULL; }
    return pad;
}

static inline bool no_headphones(const uint8_t *data, CFIndex size)
{
    return size >= 55 && data[0] == 1 && !(data[54] & 1);
}

// The neutral USB output report has no rumble-selection flags set.
// No valid bits for triggers, LEDs, speaker, mic or power controls.
// Compare SDL HIDAPI_DriverPS5_UpdateEffects.
static void neutral_report(uint8_t report[48])
{
    memset(report, 0, 48);
    report[0] = 0x02;
}

static bool select_audio(AudioDeviceID id, const atomic_uint *generation, unsigned expected)
{
    if (!id || id != usb_find(false)) return false;
    IOHIDDeviceRef pad = wired_pad();
    if (!pad) { puts("Skipped mode request: no unique wired HID gamepad."); return false; }
    IOReturn rc = IOHIDDeviceOpen(pad, kIOHIDOptionsTypeNone);
    if (rc == kIOReturnSuccess) {
        uint8_t report[48];
        neutral_report(report);
        if (generation && atomic_load(generation) != expected) rc = kIOReturnAborted;
        else rc = IOHIDDeviceSetReport(pad, kIOHIDReportTypeOutput, report[0], report, sizeof(report));
        IOHIDDeviceClose(pad, kIOHIDOptionsTypeNone);
    }
    CFRelease(pad);
    fprintf(stderr, "winmac_metal: DualSense USB audio mode request: 0x%08x\n", rc);
    return rc == kIOReturnSuccess;
}
