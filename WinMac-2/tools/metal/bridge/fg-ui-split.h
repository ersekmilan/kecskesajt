#pragma once

// Single-plane Frame Generation UI composite pass recognition and tail safety.
// Included by tools/macos/metal-bridge.sh after command stream `enum` definitions.

// Only synchronization, readback, and pure buffer-to-buffer copies after the draw.
// A buffer-only K_COPY cannot write a private MTLTexture backbuffer (matching
// fg_tail_target_write_op for subsequent submissions).
static BOOL fg_read_only_tail(const u64 *w, u64 at, u64 count)
{
    while (at < count) {
        u64 kind = w[at] & 0xffff, len = (w[at] >> 16) & 0xffff;
        if (!len || len > count - at) return NO;
        if (!((kind == K_BARRIER && (len == 1 || len == 2)) || (kind == K_DRAIN && len == 2)
              || (kind == K_COPY && len == 6) || (kind == K_DOWNLOAD && len == 14))) return NO;
        at += len;
    }
    return YES;
}

// A conservative hint: one non-indexed, six-vertex triangle draw into a
// single loaded colour attachment. Never alter the pass or the real frame.
static u64 fg_composite_pipeline(const u64 *pass, const u64 *w, u64 at, u64 count)
{
    if (!pass[0] || pass[1] || pass[2] || pass[40] || pass[44] || pass[50] > 1 || pass[51] > 1)
        return 0;
    for (int i = 1; i < 8; ++i) if (pass[5 * i]) return 0;
    u64 pipe = 0;
    BOOL drew = NO;
    while (at < count) {
        u64 kind = w[at] & 0xffff, len = (w[at] >> 16) & 0xffff;
        if (!len || len > count - at) return 0;
        const u64 *o = w + at + 1;
        switch (kind) {
        case K_RENDER_PIPELINE:
            if (len != 3 || !o[0] || pipe) return 0;
            pipe = o[0];
            break;
        case K_DRAW:
            if (len != 6 || !pipe || drew || o[0] != MTLPrimitiveTypeTriangle
                || o[1] || o[2] != 6 || o[3] != 1 || o[4]) return 0;
            drew = YES;
            break;
        case K_END_PASS:
            return len == 1 && drew && fg_read_only_tail(w, at + len, count) ? pipe : 0;
        case K_RASTER: if (len != 8) return 0; break;
        case K_BLEND_COLOR: case K_STENCIL_REF: if (len != 3) return 0; break;
        case K_ARGS: if (len != 6) return 0; break;
        case K_VIEWPORTS: if (len != 5 || o[0] != 1) return 0; break;
        case K_SCISSORS: if (len != 4 || o[0] != 1) return 0; break;
        case K_VERTEX_BUFFERS: if (len < 2 || o[0] > 32 || len != 2 + 4 * o[0]) return 0; break;
        default: return 0;
        }
        at += len;
    }
    return 0;
}

// Returns 0 if the command stream [at, count) cannot write `target`,
// otherwise returns the first opcode kind that may modify `target`.
static unsigned fg_tail_target_write_op(id<MTLTexture> target, const u64 *w, u64 at, u64 count)
{
    __unsafe_unretained id<MTLTexture> tbase = target ? (target.parentTexture ?: target) : nil;
    while (at < count) {
        u64 kind = w[at] & 0xffff, len = (w[at] >> 16) & 0xffff;
        if (!len || len > count - at) return (unsigned)(kind ?: 0xffffu);
        const u64 *o = w + at + 1;
        switch (kind) {
        case K_BARRIER:
            if (len != 1 && len != 2) return (unsigned)kind;
            break;
        case K_DRAIN:
            if (len != 2) return (unsigned)kind;
            break;
        case K_DOWNLOAD:
            if (len != 14) return (unsigned)kind;
            break;
        // Pure buffer / acceleration-structure ops cannot modify a private MTLTexture.
        case K_COPY:
            if (len != 6) return (unsigned)kind;
            break;
        case K_FILL:
            if (len != 5) return (unsigned)kind;
            break;
        case K_RT_DECODE:
        case K_RT_POSITIONS:
        case K_RT_COPY:
        case K_RT_SIZE:
        case K_BUILD_BOTTOM:
        case K_BUILD_TOP:
            break;
        // Explicit texture writes: safe only when destination base texture != target base.
        case K_UPLOAD: {
            if (len != 14 || !o[4]) return (unsigned)kind;
            __unsafe_unretained id<MTLTexture> dt = OBJ(o[4]);
            if (!dt || (dt.parentTexture ?: dt) == tbase) return (unsigned)kind;
            break;
        }
        case K_COPY_TEXTURE: {
            if (len != 16 || !o[10]) return (unsigned)kind;
            __unsafe_unretained id<MTLTexture> dt = OBJ(o[10]);
            if (!dt || (dt.parentTexture ?: dt) == tbase) return (unsigned)kind;
            break;
        }
        case K_RESOLVE: {
            if (len != 7 || !o[3]) return (unsigned)kind;
            __unsafe_unretained id<MTLTexture> dt = OBJ(o[3]);
            if (!dt || (dt.parentTexture ?: dt) == tbase) return (unsigned)kind;
            break;
        }
        case K_CLEAR_RECT: {
            if (len != 10 || !o[0]) return (unsigned)kind;
            __unsafe_unretained id<MTLTexture> dt = OBJ(o[0]);
            if (!dt || (dt.parentTexture ?: dt) == tbase) return (unsigned)kind;
            break;
        }
        default:
            return (unsigned)kind;
        }
        at += len;
    }
    return 0;
}
