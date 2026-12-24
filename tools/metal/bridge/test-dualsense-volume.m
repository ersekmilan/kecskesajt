// No live I/O. Replace every Core Audio property operation before compiling
// the guard and feed a synthetic jack report instead of opening a HID device.
#import <CoreAudio/CoreAudio.h>
#import <Foundation/Foundation.h>
#include <assert.h>
#include <unistd.h>

static Float32 db = -100;
static UInt32 mute, writes, endpoint = 8, system_id = 1;
static bool allow_write = true, change_manually, unplug, read_error;
static bool stale_restore;
static unsigned discovery_misses;
static NSString *identity = @"one";

static OSStatus property(AudioObjectID id, const AudioObjectPropertyAddress *key, UInt32 *size, void *p)
{
    switch (key->mSelector) {
    case kAudioHardwarePropertyDevices:
        if (discovery_misses) {
            discovery_misses--;
            *size = 0;
            return noErr;
        }
        *(UInt32 *)p = endpoint;
        *size = sizeof(endpoint);
        return noErr;
    case kAudioHardwarePropertyDefaultOutputDevice:
    case kAudioHardwarePropertyDefaultSystemOutputDevice:
        *(UInt32 *)p = system_id;
        return noErr;
    case kAudioDevicePropertyDeviceUID:
        if (id != endpoint) return -1;
        *(CFStringRef *)p = CFBridgingRetain(identity);
        return noErr;
    case kAudioDevicePropertyDeviceIsAlive:
        *(UInt32 *)p = id == endpoint;
        return noErr;
    case kAudioDevicePropertyTransportType:
        *(UInt32 *)p = kAudioDeviceTransportTypeUSB;
        return noErr;
    case kAudioObjectPropertyName:
        *(CFStringRef *)p = CFRetain(CFSTR("DualSense Wireless Controller"));
        return noErr;
    case kAudioDevicePropertyStreamFormat:
        *(AudioStreamBasicDescription *)p = (AudioStreamBasicDescription){
            .mChannelsPerFrame=4, .mSampleRate=48000, .mFormatID=kAudioFormatLinearPCM,
            .mFormatFlags=kAudioFormatFlagIsFloat, .mBitsPerChannel=32, .mBytesPerFrame=16};
        return noErr;
    case kAudioDevicePropertyVolumeDecibels:
        *(Float32 *)p = db;
        return read_error ? -1 : noErr;
    case kAudioDevicePropertyMute:
        *(UInt32 *)p = mute;
        return noErr;
    default: assert(false);
    }
}

static OSStatus set_property(AudioObjectID id, const AudioObjectPropertyAddress *key, Float32 *v)
{
    assert(id == endpoint && id != system_id && key->mSelector == kAudioDevicePropertyVolumeDecibels);
    assert(key->mScope == kAudioDevicePropertyScopeOutput && key->mElement == kAudioObjectPropertyElementMain);
    writes++;
    db = *v;
    if (change_manually) db = -27;
    if (unplug) endpoint = 9;
    return noErr;
}

static bool wired_gamepad_present(void)
{
    if (!stale_restore) return true;
    // Core Audio still reads -100 from the unplugged endpoint. The pad
    // reappears with the same UID but a new ID and the temporary level.
    assert(db == -100);
    stale_restore = false;
    endpoint++;
    db = -12;
    return false;
}

#define AudioObjectHasProperty(id,key) true
#define AudioObjectGetPropertyData(id,key,n,q,s,p) property(id,key,s,p)
#define AudioObjectIsPropertySettable(id,key,p) (*(p) = allow_write, noErr)
#define AudioObjectSetPropertyData(id,key,n,q,s,p) set_property(id,key,p)
#define WM_VOLUME_TEST
#include "dualsense-volume.m"
#include "dualsense-volume-client.h"

static void jack(bool clear)
{
    uint8_t b[64] = {1};
    b[54] = !clear;
    input_report(NULL, 0, NULL, kIOHIDReportTypeInput, 1, b, sizeof(b));
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        jack(true);
        // Also exercise real process spawning and restoration on pipe EOF.
        if (argc == 4) {
            assert(atoi(argv[1]) == 8 && !strcmp(argv[2], "one"));
            // The game still has ID 8. The helper sees the same UID later as 9.
            endpoint = 9;
            discovery_misses = 2;
            AudioDeviceID local = resolve_output(identity, CACurrentMediaTime() + 1);
            assert(local == 9 && !guard_volume(local, identity, [NSString stringWithUTF8String:argv[3]]));
            assert(db == -100 && writes == 2);
            fprintf(stderr, "Mock DualSense guard restored on EOF\n");
            return 0;
        }
        char temp[] = "/private/tmp/WinMac-volume.XXXXXXXX";
        assert(mkdtemp(temp) && !setenv("WINEPREFIX", temp, 1));
        NSString *root = volume_root();
        NSString *path = volume_record_path(root, identity);
        int fds[2];
        assert(!pipe(fds) && dup2(fds[0], 0) == 0);
        close(fds[0]);
        assert(!resolve_output(@"other", CACurrentMediaTime() + .04));
        assert(guard_volume(8, @"other", root));
        jack(false);
        assert(guard_volume(8, identity, root));
        jack(true);
        mute = 1;
        assert(guard_volume(8, identity, root));
        mute = 0;
        system_id = 8;
        assert(guard_volume(8, identity, root));
        system_id = 1;
        allow_write = false;
        assert(guard_volume(8, identity, root));
        assert(!volume_pending(identity));
        allow_write = true;
        read_error = true;
        assert(guard_volume(8, identity, root));
        read_error = false;
        db = -32;
        assert(guard_volume(8, identity, root));
        assert(!writes);
        db = -100;
        change_manually = true;
        assert(guard_volume(8, identity, root) && db == -27 && writes == 1);
        change_manually = false;
        db = -96;
        unplug = true;
        jack(true);
        // Unplug during verification fails startup but still restores by UID.
        assert(guard_volume(8, identity, root) && endpoint == 9 && db == -96 && writes == 3);
        unplug = false;
        endpoint = 8;
        db = -100;
        stale_restore = true;
        jack(true);
        assert(!guard_volume(8, identity, root) && endpoint == 9 && db == -100 && writes == 6);
        endpoint = 8;
        assert(!volume_pending(identity));

        // A killed guard leaves its durable record but releases the lock.
        // Exclude a second session, a different pad and a system output.
        int fd = open_record(path);
        assert(fd >= 0 && !save_record(fd, -12) && save_record(fd, -96));
        assert(open_record(path) == -1);
        assert(volume_pending(identity) && !volume_pending(@"other"));
        close(fd);
        db = -12;
        jack(true);
        system_id = 8;
        assert(guard_volume(8, identity, root) && volume_pending(identity));
        system_id = 1;
        jack(false);
        assert(guard_volume(8, identity, root) && volume_pending(identity));
        jack(true);
        mute = 1;
        assert(guard_volume(8, identity, root) && volume_pending(identity));
        mute = 0;
        identity = @"other";
        assert(guard_volume(8, identity, root) && !volume_pending(identity));
        identity = @"one";
        assert(db == -12 && writes == 6);
        // Same UID with a new device ID. Restore, apply for this session,
        // then restore again on exit.
        endpoint = 11;
        jack(true);
        assert(!guard_volume(11, identity, root) && db == -96 && writes == 9);
        assert(!volume_pending(identity));
        fd = open_record(path);
        assert(fd >= 0 && save_record(fd, -100));
        close(fd);
        db = -31;
        jack(true);
        assert(guard_volume(11, identity, root) && db == -31 && writes == 9);
        assert(!volume_pending(identity));
        // A damaged file must never authorize a write.
        fd = open_record(path);
        Float32 invalid = NAN;
        assert(fd >= 0 && write(fd, &invalid, sizeof(invalid)) == sizeof(invalid));
        close(fd);
        db = -12;
        assert(guard_volume(11, identity, root) && db == -12 && writes == 9);
        assert(!unlink(path.fileSystemRepresentation));
        endpoint = 8;
        close(fds[1]);
        assert(!parent_active());
        volume_writer = start_volume_guard(8, output_uid(8));
        assert(volume_writer >= 0);
        usleep(175000);
        release_volume();
        assert(volume_restoring(8));
        identity = @"other";
        assert(!volume_restoring(8));
        identity = @"one";
        for (int i = 0; i < 60 && volume_restoring(8); ++i)
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, .05, false);
        assert(!volume_restoring(8));
        assert(!volume_pending(identity));
        assert(!rmdir(path.stringByDeletingLastPathComponent.fileSystemRepresentation));
        assert(!rmdir(temp));
        puts("DualSense volume guard safety and reconnect checks passed");
    }
    return 0;
}
