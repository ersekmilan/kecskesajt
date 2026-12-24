// The requested minimum is relative to presentation scheduling. The display
// can show a shorter gap, so correct it using the two actual presentation times.
#pragma once
#include <math.h>

typedef struct {
    double correction;
    unsigned long long epoch, last;
} FGSpacing;

// At higher rates a small adjustment can move a pair across a display
// refresh boundary. Keep stock pacing there, with hysteresis around 22 FPS.
static int spacing_active(int active, double interval)
{
    return interval >= (active ? 0.042 : 0.046);
}

static void spacing_sample(FGSpacing *s, unsigned long long epoch, unsigned long long frame,
                           double target, double generated, double real)
{
    double gap = real - generated;
    if (epoch != s->epoch || frame <= s->last || !(generated > 0 && gap > 0 && gap < 2 * target)) return;
    s->last = frame;
    // Limit changes to one millisecond per pair, and never add more
    // than half the desired gap or 10 ms. Ignore sub-millisecond jitter.
    double error = target - gap;
    if (fabs(error) < 0.0005) return;
    double step = fmax(-0.001, fmin(0.001, error * 0.2));
    s->correction = fmax(-0.004, fmin(fmin(0.010, target * 0.5), s->correction + step));
}

static double spacing_delay(FGSpacing *s, double target, int reset)
{
    if (reset) *s = (FGSpacing){ .epoch = s->epoch + 1 };
    return fmax(0.004, fmin(0.035, target + s->correction));
}
