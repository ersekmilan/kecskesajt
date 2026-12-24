// The private textures alive now, by shape (WINMAC_METAL_MEMLOG, which the launch scripts set): a line a minute with
// the groups holding the most bytes and the groups that grew most since the last line. `say_memory`'s "by kind" line
// has the heaps' sums; this one says what is in them, so a pool that only grows can be traced to what it holds.
// A texture is counted when the bridge makes it and uncounted when Metal frees it (a note object tied to it).
#define TEX_CENSUS_MAX 4096
struct tex_census_group { uint32_t w, h, depth, layers, levels, format, usage, pooled; long long count, bytes, made, last; };
static struct tex_census_group tex_census[TEX_CENSUS_MAX];
static int tex_census_n;
static os_unfair_lock tex_census_lock = OS_UNFAIR_LOCK_INIT;

@interface WinmacTexNote : NSObject
@property (nonatomic) int group;
@property (nonatomic) long long bytes;
@end
@implementation WinmacTexNote
- (void)dealloc
{
    os_unfair_lock_lock(&tex_census_lock);
    tex_census[_group].count -= 1;
    tex_census[_group].bytes -= _bytes;
    os_unfair_lock_unlock(&tex_census_lock);
}
@end

static int tex_census_on(void)
{
    static int v = -1;
    if (v < 0) v = getenv("WINMAC_METAL_MEMLOG") != NULL;
    return v;
}

// `pooled`: out of the bridge's heaps (render-target usage picks the "rt" pool, anything else the "tex" pool).
static void tex_census_note(id<MTLTexture> t, int pooled)
{
    static char key;
    if (!t || !tex_census_on()) return;
    struct tex_census_group g = { (uint32_t)t.width, (uint32_t)t.height, (uint32_t)t.depth, (uint32_t)t.arrayLength, (uint32_t)t.mipmapLevelCount,
                                  (uint32_t)t.pixelFormat, (uint32_t)t.usage, (uint32_t)(pooled != 0), 0, 0, 0, 0 };
    long long bytes = (long long)t.allocatedSize;
    WinmacTexNote *note = [WinmacTexNote new];
    os_unfair_lock_lock(&tex_census_lock);
    int i = 0;
    for (; i < tex_census_n && i < TEX_CENSUS_MAX - 1; i++) if (memcmp(&tex_census[i], &g, 8 * sizeof(uint32_t)) == 0) break;
    // Shapes past the table's end share its last group.
    if (i == tex_census_n) { if (tex_census_n < TEX_CENSUS_MAX - 1) tex_census[tex_census_n++] = g; else { i = TEX_CENSUS_MAX - 1; tex_census_n = TEX_CENSUS_MAX; } }
    tex_census[i].count += 1;
    tex_census[i].bytes += bytes;
    tex_census[i].made += 1;
    os_unfair_lock_unlock(&tex_census_lock);
    note.group = i;
    note.bytes = bytes;
    objc_setAssociatedObject(t, &key, note, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}

static void tex_census_line(const char *what, const struct tex_census_group *g, int overflow)
{
    if (overflow) {
        fprintf(stderr, "winmac_metal: texture census %s: every shape past the table's %d: alive %lld (%+lld), %.1f MiB, made %lld\n",
                what, TEX_CENSUS_MAX - 1, g->count, g->count - g->last, g->bytes / 1048576.0, g->made);
        return;
    }
    fprintf(stderr, "winmac_metal: texture census %s: %ux%u depth %u layers %u levels %u format %u usage 0x%x %s: alive %lld (%+lld), %.1f MiB, made %lld\n",
            what, g->w, g->h, g->depth, g->layers, g->levels, g->format, g->usage,
            !g->pooled ? "own" : (g->usage & MTLTextureUsageRenderTarget) ? "rt heap" : "tex heap",
            g->count, g->count - g->last, g->bytes / 1048576.0, g->made);
}

// Called every few seconds; says its lines once a minute.
static void tex_census_say(void)
{
    static u64 last;
    static struct tex_census_group copy[TEX_CENSUS_MAX];
    u64 now = now_ns();
    if (!tex_census_on() || now - last < 60000000000ull) return;
    last = now;
    os_unfair_lock_lock(&tex_census_lock);
    int n = tex_census_n;
    memcpy(copy, tex_census, sizeof(copy[0]) * (size_t)n);
    for (int i = 0; i < n; i++) tex_census[i].last = tex_census[i].count;
    os_unfair_lock_unlock(&tex_census_lock);
    // The last slot mixes heap and standalone textures, so its zeroed shape has no pool identity.
    int named = n == TEX_CENSUS_MAX ? n - 1 : n;
    long long count[3] = {0}, bytes[3] = {0};
    for (int i = 0; i < named; i++) {
        int k = !copy[i].pooled ? 2 : (copy[i].usage & MTLTextureUsageRenderTarget) ? 1 : 0;
        count[k] += copy[i].count;
        bytes[k] += copy[i].bytes;
    }
    fprintf(stderr, "winmac_metal: texture census: %d shapes; tex heap %lld textures %.2f GiB, rt heap %lld textures %.2f GiB, own %lld textures %.2f GiB\n",
            named, count[0], bytes[0] / 1073741824.0, count[1], bytes[1] / 1073741824.0, count[2], bytes[2] / 1073741824.0);
    if (named < n) {
        fprintf(stderr, "winmac_metal: texture census: overflow %lld textures %.2f GiB across all pools\n",
                copy[named].count, copy[named].bytes / 1073741824.0);
    }
    // The eight groups with the most bytes, then the six that grew most since the last line.
    for (int pass = 0; pass < 2; pass++) {
        for (int k = 0; k < (pass ? 6 : 8); k++) {
            int best = -1;
            for (int i = 0; i < n; i++) {
                long long v = pass ? copy[i].count - copy[i].last : copy[i].bytes;
                long long b = best < 0 ? 0 : pass ? copy[best].count - copy[best].last : copy[best].bytes;
                if (v > b) best = i;
            }
            if (best < 0) break;
            tex_census_line(pass ? "grew" : "most", &copy[best], best == named);
            if (pass) copy[best].last = copy[best].count; else copy[best].bytes = -copy[best].bytes;
        }
        if (!pass) for (int i = 0; i < n; i++) if (copy[i].bytes < 0) copy[i].bytes = -copy[i].bytes;
    }
}
