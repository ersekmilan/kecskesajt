// Accessed under the mailbox lock. Only the live map callback requests
// deltas. Never turn a pan or a pinch into stick or trigger input.
typedef struct {
    double until;
    float x, y, span;
    float dx, dy, zoom;
    unsigned fingers;
    bool menu, blocked;
} MapTouch;
static MapTouch touch;

static void reset_touch(MapTouch *t, bool block)
{
    *t = (MapTouch){.menu = t->menu, .blocked = block};
}

static bool map_request(MapTouch *t, Sample *s, double now)
{
    if (t->menu) return false;
    if (now >= t->until) reset_touch(t, true);
    t->until = now + 0.25;
    s->sticks[0] = t->dx;
    s->sticks[1] = t->dy;
    s->sticks[2] = t->zoom;
    t->dx = t->dy = t->zoom = 0;
    return true;
}

static float limited_delta(float value)
{
    return fmaxf(-0.25f, fminf(0.25f, value));
}

// Apple reports normalized axes centered at zero, with Y positive up.
// Re-anchor when the contact count changes. Never pan across a pinch.
static void map_touch(MapTouch *t, float x, float y, float u, float v, bool click)
{
    if (!isfinite(x) || !isfinite(y) || !isfinite(u) || !isfinite(v) || click || t->menu) {
        t->blocked = true;
        t->dx = t->dy = t->zoom = 0;
        return;
    }
    if (!x && !y && !u && !v) {
        t->blocked = false;
        t->fingers = 0;
        return;
    }
    if (t->blocked) return;
    unsigned fingers = (u || v) ? 2 : 1;
    float span = hypotf(u - x, v - y);
    if (t->fingers != fingers) {
        t->fingers = fingers;
        t->x = x;
        t->y = y;
        t->span = span;
        return;
    }
    if (fingers == 2) {
        if (fabsf(span - t->span) >= 0.04f) {
            t->zoom = limited_delta(t->zoom + (span - t->span) * 0.5f);
            t->span = span;
        }
    } else if (hypotf(x - t->x, y - t->y) >= 0.024f) {
        t->dx = limited_delta(t->dx + (x - t->x) * 0.5f);
        t->dy = limited_delta(t->dy - (y - t->y) * 0.5f);
        t->x = x;
        t->y = y;
    }
}
