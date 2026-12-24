// Simulated GameController and in-memory audio only. No timer or real device.
#define main fixture_main
#include "test-dualsense.m"
#undef main
#include <malloc/malloc.h>
#include <sys/resource.h>

static double cpu_ns(void)
{
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return (r.ru_utime.tv_sec + r.ru_stime.tv_sec) * 1e9 +
        (r.ru_utime.tv_usec + r.ru_stime.tv_usec) * 1e3;
}

static void measure(const char *name, int count, void (^body)(int))
{
    for (int i = 0; i < 128; i++) body(i);
    malloc_statistics_t a, b;
    malloc_zone_statistics(NULL, &a);
    double cpu = cpu_ns(), start = CACurrentMediaTime();
    for (int i = 0; i < count; i++) body(i);
    double wall = CACurrentMediaTime() - start;
    cpu = cpu_ns() - cpu;
    malloc_zone_statistics(NULL, &b);
    printf("%s %.2f %.2f %lld %d\n", name, wall * 1e9 / count, cpu / count,
        (long long)b.size_in_use - a.size_in_use, (int)b.blocks_in_use - (int)a.blocks_in_use);
}

static int compare_time(const void *a, const void *b)
{
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

// Time just the device callback. Hash every sample separately, outside the
// timer, to compare optimized builds against a reference with identical input.
static void callback_cost(PadAudio *audio, const float *levels, unsigned n, bool detail)
{
    enum { rounds = 4096 };
    double times[rounds];
    uint64_t hash = 14695981039346656037ull;
    stream = (PadStream){.connection = 1, .mode = 2, .gain = 2, .detail = detail};
    for (int i = 0; i < rounds; i++) {
        audio->left[0] = levels[i % n];
        wm_dualsense_call(audio);
        float samples[DS_FRAME * 4];
        AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{4, sizeof(samples), samples}}};
        double start = CACurrentMediaTime();
        actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL);
        times[i] = (CACurrentMediaTime() - start) * 1e9;
        for (size_t j = 0; j < sizeof(samples); j++)
            hash = (hash ^ ((unsigned char *)samples)[j]) * 1099511628211ull;
    }
    assert(!stream.count && !stream.stats.stale && !stream.stats.dropped);
    assert(stream.stats.rendered == rounds * DS_FRAME);
    qsort(times, rounds, sizeof(double), compare_time);
    printf("callback%s %.2f %.2f %.2f %016llx\n", detail ? "_detail" : "",
           times[rounds / 2], times[rounds * 95 / 100], times[rounds * 99 / 100], (unsigned long long)hash);
}

int main(void)
{
    @autoreleasepool {
        WMTestPad *pad = [WMTestPad new];
        pad.extendedGamepad = [WMTestPad new];
        pad.extendedGamepad.nativeProfile = true;
        WMTestPad *button = [WMTestPad new];
        pad.extendedGamepad.rightTrigger = button;
        NSArray *pads = @[pad];
        select_pad(pads);
        Sample input = {.connection = 1, .packet = 1, .triggers = {0, .7}};
        exchange(input, 1, true);
        measure("poll", 100000, ^(int i) {
            Sample poll = {0};
            submit(&poll, 1);
            assert(poll.packet);
        });
        measure("read", 40000, ^(int i) {
            Sample value = read_pad((id)pad.extendedGamepad);
            __asm__ volatile("" : : "r"(&value) : "memory");
        });
        measure("discovery", 40000, ^(int i) { select_pad(pads); });
        measure("handoff", 40000, ^(int i) {
            Sample p = input;
            p.connection = 1 + i % 2;
            exchange(p, 1, true);
        });
        exchange(input, 1, true);
        measure("trigger", 50000, ^(int i) { right_trigger((id)button, 0, i % 2 ? 13107 : 0); });
        for (int t = 0; t <= 1; t++) {
            trace = t;
            measure(t ? "feedback_trace" : "feedback", 40000, ^(int i) {
                Sample request = {.op = 1, .connection = 1, .motors = {i, 2, 3, 4}};
                submit(&request, 1);
                exchange(input, 1, true);
                report_feedback(1, false);
            });
        }
        measure("trace_flush", 500, ^(int i) {
            Sample r = {.op = 1, .connection = 1, .motors = {1}};
            submit(&r, 1);
            report_feedback(1, true);
        });
        trace = false;
        // Optional newline-separated scalar peaks from local trace summaries.
        float peaks[4096] = {.008f, .24f, 1.f};
        const float *levels = peaks; unsigned n = 0;
        while (n < 4096 && scanf("%f", &peaks[n]) == 1) n++;
        if (!n) n = 3;
        __block PadAudio audio = {.sample = {.op = 8, .buttons = sizeof(PadAudio), .connection = 1}};
        for (int i = 0; i < DS_FRAME; i++) {
            audio.left[i] = sin(i * M_PI / 128.) * .01;
            audio.right[i] = -audio.left[i];
        }
        for (int mode = 0; mode <= 3; mode++) {
            stream = (PadStream){.connection = 1, .mode = mode > 1 ? 2 : mode, .gain = 2, .detail = mode == 3};
            const char *names[] = {"audio_off", "audio_trace", "usb", "usb_detail"};
            measure(names[mode], 10000, ^(int i) {
                audio.left[0] = levels[i % n];
                wm_dualsense_call(&audio);
                if (mode >= 2) {
                    float samples[DS_FRAME * 4];
                    AudioBufferList list = {.mNumberBuffers = 1, .mBuffers = {{4, sizeof(samples), samples}}};
                    actuator_output(0, NULL, NULL, NULL, &list, NULL, NULL);
                    assert(samples[2] >= 0 && !samples[0]);
                }
            });
            if (mode >= 2) assert(stream.stats.rendered == (10000 + 128) * DS_FRAME);
        }
        callback_cost(&audio, levels, n, false);
        callback_cost(&audio, levels, n, true);
        double start = CACurrentMediaTime();
        test_concurrent_mailbox();
        printf("contention %.2f 0 0 0\n", (CACurrentMediaTime() - start) * 1e9);
    }
}
