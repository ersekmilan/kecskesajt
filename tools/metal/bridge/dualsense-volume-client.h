// The bridge only reads volume. The helper owns the saved level and restores
// it on pipe EOF, including TerminateProcess and crashes that skip shutdown.
#pragma once
#include <dlfcn.h>
#include "dualsense-volume-record.h"
#include <fcntl.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

// The bridge creates this serial queue lazily. Standalone tools without
// a controller timer still own their device state on the main queue.
static dispatch_queue_t usb_queue;
static bool usb_adjust_volume;
static int volume_writer = -1;
// Device queue only. Closing the pipe starts restoration, which can outlive
// the connection. Do not adopt the old temporary level as a new baseline.
static NSMutableSet<NSString *> *volume_guards;

static bool volume_restoring(AudioDeviceID device)
{
    if (!volume_guards.count) return false;
    NSString *uid = output_uid(device);
    return !uid.length || [volume_guards containsObject:uid];
}

static void release_volume(void)
{
    if (volume_writer >= 0) close(volume_writer);
    volume_writer = -1;
}

#ifndef WM_USB_MOCK
static void watch_volume_guard(pid_t pid, NSString *uid)
{
    if (!volume_guards) volume_guards = [NSMutableSet set];
    [volume_guards addObject:uid];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        while (waitpid(pid, NULL, 0) < 0 && errno == EINTR) {}
        dispatch_async(usb_queue ?: dispatch_get_main_queue(), ^{
            [volume_guards removeObject:uid];
        });
    });
}
#endif

// Keep state outside the checkout in the user's Wine prefix. The helper
// inherits an empty environment, so pass just this directory explicitly.
static inline NSString *volume_root(void)
{
    const char *prefix = getenv("WINEPREFIX");
    if (prefix && *prefix) return [NSString stringWithUTF8String:prefix];
    return [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Application Support"];
}

static bool volume_pending(NSString *uid)
{
#ifdef WM_USB_MOCK
    return false;
#else
    NSString *path = volume_record_path(volume_root(), uid);
    struct stat st;
    return path && !lstat(path.fileSystemRepresentation, &st) && S_ISREG(st.st_mode);
#endif
}

static int start_volume_guard(AudioDeviceID device, NSString *uid)
{
#ifdef WM_USB_MOCK
    return mock_volume_guard(device);
#else
    Dl_info info;
    if (!dladdr((void *)&start_volume_guard, &info) || !info.dli_fname || info.dli_fname[0] != '/') return -1;
    NSString *dir = [NSString stringWithUTF8String:info.dli_fname].stringByDeletingLastPathComponent;
    NSString *path = [dir stringByAppendingPathComponent:@"dualsense-volume"];
    NSString *root = volume_root();
    if (!uid.length || !path.length || !root.isAbsolutePath) return -1;
    char number[16];
    snprintf(number, sizeof(number), "%u", device);
    char *args[] = {(char *)path.fileSystemRepresentation, number, (char *)uid.UTF8String,
                    (char *)root.fileSystemRepresentation, NULL};
    char *env[] = {NULL};
    int fds[2];
    if (pipe(fds)) return -1;
    pid_t pid;
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attr;
    if (posix_spawn_file_actions_init(&actions)) goto failed;
    if (posix_spawnattr_init(&attr)) {
        posix_spawn_file_actions_destroy(&actions);
        goto failed;
    }
    int error = fcntl(fds[1], F_SETFD, FD_CLOEXEC) ||
        posix_spawnattr_setflags(&attr, POSIX_SPAWN_CLOEXEC_DEFAULT) ||
        posix_spawn_file_actions_adddup2(&actions, fds[0], STDIN_FILENO) ||
        posix_spawn_file_actions_addinherit_np(&actions, STDERR_FILENO) ||
        posix_spawn(&pid, args[0], &actions, &attr, args, env);
    posix_spawn_file_actions_destroy(&actions);
    posix_spawnattr_destroy(&attr);
    if (error) goto failed;
    close(fds[0]);
    watch_volume_guard(pid, uid);
    return fds[1];
failed:
    close(fds[0]);
    close(fds[1]);
    return -1;
#endif
}
