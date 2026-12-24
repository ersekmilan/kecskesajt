// One private record per audio UID. Store neither a hardware identifier nor
// any audio in the file. The helper holds the lock until restoration finishes.
#pragma once
#include <CommonCrypto/CommonDigest.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

static inline NSString *volume_record_path(NSString *root, NSString *uid)
{
    if (!root.isAbsolutePath || !uid.length) return nil;
    NSData *bytes = [uid dataUsingEncoding:NSUTF8StringEncoding];
    if (!bytes.length || bytes.length > UINT32_MAX) return nil;
    uint8_t hash[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(bytes.bytes, (CC_LONG)bytes.length, hash);
    NSMutableString *name = [NSMutableString stringWithString:@"v1-"];
    for (size_t i = 0; i < sizeof(hash); i++) [name appendFormat:@"%02x", hash[i]];
    return [[root stringByAppendingPathComponent:@".winmac-dualsense"] stringByAppendingPathComponent:name];
}
