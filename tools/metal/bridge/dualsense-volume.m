// Single-use USB volume guard. Only the parent holds the write end of stdin.
// A controller with a hard mute, headphones, ambiguous identity, or a system
// output role must never be raised. Never override a subsequent user change.
#import <Foundation/Foundation.h>
#import <QuartzCore/QuartzCore.h>
#include <poll.h>
#include <stdatomic.h>
#include <signal.h>
#include <sys/stat.h>
#include <unistd.h>
#include "dualsense-endpoint.h"
#include "dualsense-usb-mode.h"
#include "dualsense-volume-record.h"

static const Float32 temporary_db = -12.f;
static volatile sig_atomic_t stop;
static bool clear_jack;
static double last_report;

static void finish(int sig) { stop = 1; }

static void input_report(void *ctx, IOReturn result, void *sender, IOHIDReportType type,
                         uint32_t report, uint8_t *bytes, CFIndex length)
{
    if (type != kIOHIDReportTypeInput || report != 1) return;
    clear_jack = !result && no_headphones(bytes, length);
    last_report = CACurrentMediaTime();
}

static bool parent_active(void)
{
    struct pollfd owner = { STDIN_FILENO, POLLIN, 0 };
    return !stop && getppid() != 1 && poll(&owner, 1, 0) == 0;
}

static bool isolated(AudioDeviceID id)
{
    AudioDeviceID other;
    for (NSNumber *key in @[@(kAudioHardwarePropertyDefaultOutputDevice),
                             @(kAudioHardwarePropertyDefaultSystemOutputDevice)]) {
        if (!audio_property(kAudioObjectSystemObject, key.unsignedIntValue, kAudioObjectPropertyScopeGlobal,
                            &other, sizeof(other)) || !other || other == id) return false;
    }
    return true;
}

static bool same_pad(AudioDeviceID id, NSString *uid)
{
    return id && uid.length && [uid isEqualToString:output_uid(id)] && usb_matches(id, false);
}

static bool set_db(AudioDeviceID id, Float32 db)
{
    AudioObjectPropertyAddress property = { kAudioDevicePropertyVolumeDecibels, kAudioDevicePropertyScopeOutput,
                                            kAudioObjectPropertyElementMain };
    Boolean writable = false;
    return !AudioObjectIsPropertySettable(id, &property, &writable) && writable &&
        !AudioObjectSetPropertyData(id, &property, 0, NULL, sizeof(db), &db);
}

static bool read_db(AudioDeviceID id, Float32 *db)
{
    return audio_property(id, kAudioDevicePropertyVolumeDecibels, kAudioDevicePropertyScopeOutput,
                          db, sizeof(*db)) && isfinite(*db);
}

static bool ready(AudioDeviceID id, NSString *uid)
{
    return clear_jack && CACurrentMediaTime() - last_report < .25 &&
        usb_find(false) == id && same_pad(id, uid) && isolated(id);
}

static bool live_output(AudioDeviceID id, NSString *uid, Float32 *level)
{
    UInt32 alive = 0;
    return same_pad(id, uid) &&
        audio_property(id, kAudioDevicePropertyDeviceIsAlive, kAudioObjectPropertyScopeGlobal,
                       &alive, sizeof(alive)) && alive && read_db(id, level);
}

// Core Audio can briefly retain the old device after the USB cable comes
// out. Confirm that the wired gamepad is still enumerated as well.
#ifndef WM_VOLUME_TEST
static bool wired_gamepad_present(void)
{
    IOHIDDeviceRef hid = wired_pad();
    if (!hid) return false;
    CFRelease(hid);
    return true;
}
#endif

// On unplug, give the same UID a bounded opportunity to return. Core Audio
// may assign it a new numeric ID. Never transfer a saved level by name.
static bool restore(NSString *uid, Float32 original)
{
    double deadline = CACurrentMediaTime() + 90;
    do {
        @autoreleasepool {
            AudioDeviceID id = usb_find(false);
            Float32 current;
            if (live_output(id, uid, &current)) {
                bool restored = fabsf(current - original) < .1f;
                if (!restored && fabsf(current - temporary_db) >= .1f) {
                    fprintf(stderr, "DualSense volume changed externally, leaving it alone\n");
                    return true;
                }
                if (restored || (isolated(id) && set_db(id, original))) {
                    // An unplugging endpoint can acknowledge a write from its
                    // cache. Let device removal settle before accepting it.
                    usleep(250000);
                    if (wired_gamepad_present() && usb_find(false) == id && live_output(id, uid, &current) &&
                        fabsf(current - original) < .1f) {
                        fprintf(stderr, "DualSense USB output restored to %.2f dB\n", original);
                        return true;
                    }
                }
            }
        }
        usleep(250000);
    } while (CACurrentMediaTime() < deadline);
    fprintf(stderr, "DualSense USB output restoration unverified, original %.2f dB\n", original);
    return false;
}

// A reconnected device may have different Core Audio IDs in the game
// and this newly spawned process. Only the UID crosses that boundary.
// Wait here, off the game's main queue, for both USB interfaces to settle.
static AudioDeviceID resolve_output(NSString *uid, double deadline)
{
    while (parent_active() && CACurrentMediaTime() < deadline) {
        @autoreleasepool {
            AudioDeviceID id = usb_find(false);
            Float32 db;
            if (last_report && !clear_jack) break;
            if (last_report && CACurrentMediaTime() - last_report < .25 &&
                live_output(id, uid, &db) && isolated(id)) return id;
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, .025, false);
        }
    }
    return 0;
}

// Open and lock before inspecting a previous run or making any change.
// Never raise a level without a durable record, even on a read-only prefix.
static int open_record(NSString *path)
{
    if (!path) return -1;
    NSString *directory = path.stringByDeletingLastPathComponent;
    const char *dir = directory.fileSystemRepresentation;
    if (mkdir(dir, 0700) && errno != EEXIST) return -1;
    struct stat st;
    if (lstat(dir, &st) || !S_ISDIR(st.st_mode) || st.st_uid != geteuid() || (st.st_mode & 077)) return -1;
    int flags = O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_EXLOCK | O_NONBLOCK;
    int fd = open(path.fileSystemRepresentation, flags, 0600);
    if (fd < 0) return -1;
    if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_uid != geteuid() || st.st_nlink != 1 ||
        (st.st_mode & 077) || (st.st_size && st.st_size != sizeof(Float32))) {
        close(fd);
        return -1;
    }
    return fd;
}

static bool save_record(int fd, Float32 db)
{
    return isfinite(db) && db <= -90 && db >= -160 &&
        pwrite(fd, &db, sizeof(db), 0) == sizeof(db) && !fsync(fd);
}

// Recover a previous interrupted adjustment before the next opt-in session.
// The UID, live endpoint, empty jack and both default outputs are rechecked.
// A user's different level supersedes the old record without a hardware write.
static bool prepare_volume(int fd, AudioDeviceID id, NSString *uid, Float32 *original, bool *discard)
{
    Float32 saved, current;
    ssize_t size = pread(fd, &saved, sizeof(saved), 0);
    if (size < 0 || (size && (size != sizeof(saved) || !isfinite(saved) || saved > -90 || saved < -160)))
        return false;
    if (!ready(id, uid) || !live_output(id, uid, &current) || !parent_active()) return false;
    enum OutputLevel level = output_level(id, &current);
    if (level != OutputFloor && level != OutputAudible) return false;
    if (size && fabsf(current - temporary_db) < .1f) {
        if (!set_db(id, saved)) return false;
        for (int n = 0; n < 20; ++n) {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, .01, false);
            if (!ready(id, uid) || !live_output(id, uid, &current)) return false;
            if (fabsf(current - temporary_db) >= .1f) break;
        }
        if (fabsf(current - saved) >= .1f) return false;
        fprintf(stderr, "DualSense recovered interrupted USB output at %.2f dB\n", saved);
    } else if (level != OutputFloor || (size && fabsf(current - saved) >= .1f)) {
        *discard = true;
        return false;
    }
    // The device is back at its original level. A failed write must not
    // leave a marker claiming a later, user-selected -12 dB as our own.
    *discard = true;
    *original = current;
    if (!size && !save_record(fd, current)) return false;
    // Recheck after disk I/O, before raising the level.
    return parent_active() && ready(id, uid) && output_level(id, &current) == OutputFloor &&
        fabsf(current - *original) < .1f && set_db(id, temporary_db);
}

static int guard_volume(AudioDeviceID id, NSString *uid, NSString *root)
{
    NSString *path = volume_record_path(root, uid);
    int fd = open_record(path);
    Float32 original, current;
    bool discard = false;
    if (fd < 0 || !prepare_volume(fd, id, uid, &original, &discard)) {
        if (fd >= 0) {
            if (discard || lseek(fd, 0, SEEK_END) == 0) unlink(path.fileSystemRepresentation);
            close(fd);
        }
        fprintf(stderr, "DualSense temporary USB volume skipped, safety check or level change failed\n");
        return 1;
    }
    bool applied = false;
    for (int n = 0; n < 20; ++n) {
        usleep(10000);
        if (live_output(id, uid, &current) && fabsf(current - temporary_db) < .1f) {
            applied = true;
            fprintf(stderr, "DualSense temporary USB output verified at %.2f dB\n", current);
            break;
        }
    }
    if (!applied) fprintf(stderr, "DualSense temporary USB volume could not be verified\n");
    while (applied && parent_active()) {
        @autoreleasepool {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, .1, false);
            if (!ready(id, uid) || output_level(id, &current) != OutputAudible ||
                fabsf(current - temporary_db) >= .1f) break;
        }
    }
    bool restored = restore(uid, original);
    if (restored) unlink(path.fileSystemRepresentation);
    close(fd);
    return restored && applied ? 0 : 1;
}

#ifndef WM_VOLUME_TEST
int main(int argc, char **argv)
{
    @autoreleasepool {
        struct stat st;
        if (argc != 4 || fstat(STDIN_FILENO, &st) || !S_ISFIFO(st.st_mode)) return 1;
        signal(SIGTERM, finish);
        signal(SIGINT, finish);
        signal(SIGHUP, finish);
        AudioDeviceID requested = (AudioDeviceID)strtoul(argv[1], NULL, 10);
        NSString *uid = [NSString stringWithUTF8String:argv[2]];
        if (!requested || !uid.length) return 1;
        double deadline = CACurrentMediaTime() + 2;
        IOHIDDeviceRef hid = NULL;
        while (parent_active() && CACurrentMediaTime() < deadline) {
            hid = wired_pad();
            if (hid && !IOHIDDeviceOpen(hid, kIOHIDOptionsTypeNone)) break;
            if (hid) CFRelease(hid);
            hid = NULL;
            usleep(50000);
        }
        if (!hid) {
            fprintf(stderr, "DualSense temporary USB volume skipped, no unique wired gamepad available\n");
            return 1;
        }
        uint8_t bytes[128];
        IOHIDDeviceRegisterInputReportCallback(hid, bytes, sizeof(bytes), input_report, NULL);
        IOHIDDeviceScheduleWithRunLoop(hid, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);
        AudioDeviceID id = resolve_output(uid, deadline);
        if (!id) fprintf(stderr, "DualSense temporary USB volume skipped, no verified isolated output or clear jack\n");
        else if (id != requested) fprintf(stderr, "DualSense USB output reacquired by UID after device ID change\n");
        int rc = id ? guard_volume(id, uid, [NSString stringWithUTF8String:argv[3]]) : 1;
        IOHIDDeviceUnscheduleFromRunLoop(hid, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);
        IOHIDDeviceClose(hid, kIOHIDOptionsTypeNone);
        CFRelease(hid);
        return rc;
    }
}
#endif
