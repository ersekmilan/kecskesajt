// Shared read-only checks for the bridge and the temporary volume helper.
#pragma once
#import <CoreAudio/CoreAudio.h>

static bool audio_property(AudioObjectID id, AudioObjectPropertySelector selector,
                           AudioObjectPropertyScope scope, void *out, UInt32 bytes)
{
    AudioObjectPropertyAddress address = {selector, scope, kAudioObjectPropertyElementMain};
    UInt32 size = bytes;
    return AudioObjectGetPropertyData(id, &address, 0, NULL, &size, out) == noErr && size == bytes;
}

static bool usb_format(AudioStreamBasicDescription f)
{
    return f.mChannelsPerFrame == 4 && f.mSampleRate == 48000 &&
        f.mFormatID == kAudioFormatLinearPCM && f.mBitsPerChannel == 32 &&
        (f.mFormatFlags & kAudioFormatFlagIsFloat) &&
        !(f.mFormatFlags & (kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsBigEndian)) &&
        f.mBytesPerFrame == 4 * sizeof(float);
}

static bool usb_matches(AudioDeviceID id, bool describe)
{
    UInt32 type = 0;
    const UInt32 global = kAudioObjectPropertyScopeGlobal;
    if (!audio_property(id, kAudioDevicePropertyTransportType, global, &type, sizeof(type)) ||
        type != kAudioDeviceTransportTypeUSB) return false;
    CFStringRef value = NULL;
    if (!audio_property(id, kAudioObjectPropertyName, global, &value, sizeof(value)) || !value) return false;
    NSString *name = CFBridgingRelease(value);
    if (![name isEqualToString:@"DualSense Wireless Controller"] &&
        ![name isEqualToString:@"DualSense Edge Wireless Controller"]) return false;
    AudioStreamBasicDescription f = {0};
    if (!audio_property(id, kAudioDevicePropertyStreamFormat, kAudioDevicePropertyScopeOutput, &f, sizeof(f))) return false;
    if (describe) printf("DualSense USB: channels=%u rate=%.0f bits=%u bytes/frame=%u flags=%u supported=%d\n",
                         f.mChannelsPerFrame, f.mSampleRate, f.mBitsPerChannel, f.mBytesPerFrame,
                         f.mFormatFlags, usb_format(f));
    return usb_format(f);
}

static AudioDeviceID usb_find(bool describe)
{
    AudioObjectPropertyAddress query = {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
                                        kAudioObjectPropertyElementMain};
    AudioDeviceID devices[128];
    UInt32 bytes = sizeof(devices);
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &query, 0, NULL, &bytes, devices)) return 0;
    AudioDeviceID found = 0;
    for (unsigned i = 0; i < bytes / sizeof(devices[0]); i++) {
        if (!usb_matches(devices[i], describe)) continue;
        if (found) return 0; // ambiguous pad
        found = devices[i];
    }
    return found;
}

enum OutputLevel { OutputUnknown, OutputMuted, OutputFloor, OutputAudible };

static enum OutputLevel output_level(AudioDeviceID device, Float32 *db)
{
    AudioObjectPropertyAddress mute = { kAudioDevicePropertyMute, kAudioDevicePropertyScopeOutput,
                                        kAudioObjectPropertyElementMain };
    if (AudioObjectHasProperty(device, &mute)) {
        UInt32 value;
        if (!audio_property(device, mute.mSelector, mute.mScope, &value, sizeof(value))) return OutputUnknown;
        if (value) return OutputMuted;
    }
    if (!audio_property(device, kAudioDevicePropertyVolumeDecibels, kAudioDevicePropertyScopeOutput,
                        db, sizeof(*db)) || !isfinite(*db)) return OutputUnknown;
    // A silent controller on this path reports -100 dB even with Mute clear.
    return *db <= -90.f ? OutputFloor : OutputAudible;
}

static inline NSString *output_uid(AudioDeviceID device)
{
    CFStringRef uid = NULL;
    if (!audio_property(device, kAudioDevicePropertyDeviceUID, kAudioObjectPropertyScopeGlobal,
                        &uid, sizeof(uid)) || !uid) return nil;
    return CFBridgingRelease(uid);
}
