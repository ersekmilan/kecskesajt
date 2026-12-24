// Standalone native x86_64 macOS worker for parallel offline DXIL -> Metal IR
// conversions via Apple's libmetalirconverter.dylib.
//
// Apple's libmetalirconverter is not thread-safe across concurrent in-process
// IRCompilerAllocCompileAndLink calls. During offline prebuilds
// (WINMAC_PREBUILD=1 or WINMAC_MSC_WORKERS=<N>), winmac_metal.so fans cold
// conversions across isolated child processes over AF_UNIX socketpairs.
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

typedef struct IRCompiler IRCompiler;
typedef struct IRObject IRObject;
typedef struct IRError IRError;
typedef struct IRMetalLibBinary IRMetalLibBinary;
typedef struct IRShaderReflection IRShaderReflection;

static struct {
    IRCompiler *(*CompilerCreate)(void);
    void (*CompilerDestroy)(IRCompiler *);
    IRObject *(*ObjectCreateFromDXIL)(const uint8_t *, size_t, int);
    IRObject *(*CompileAndLink)(IRCompiler *, const char *, const IRObject *, IRError **);
    int (*ObjectStage)(const IRObject *);
    IRMetalLibBinary *(*LibCreate)(void);
    bool (*ObjectLib)(const IRObject *, int, IRMetalLibBinary *);
    size_t (*LibSize)(const IRMetalLibBinary *);
    size_t (*LibBytes)(const IRMetalLibBinary *, uint8_t *);
    void (*LibDestroy)(IRMetalLibBinary *);
    uint32_t (*ErrorCode)(const IRError *);
    void (*ErrorDestroy)(IRError *);
    IRShaderReflection *(*ReflCreate)(void);
    bool (*ObjectRefl)(const IRObject *, int, IRShaderReflection *);
    const char *(*ReflEntry)(const IRShaderReflection *);
    const char *(*ReflJSON)(const IRShaderReflection *);
    void (*ReflReleaseString)(const char *);
    void (*ReflDestroy)(IRShaderReflection *);
    void (*ObjectDestroy)(IRObject *);
    void (*EnableEmulation)(IRCompiler *, bool);
    void (*HasGeometryShader)(IRCompiler *, bool);
    void (*InputTopology)(IRCompiler *, int);
    void (*DualSource)(IRCompiler *, int);
    void (*CompatibilityFlags)(IRCompiler *, uint64_t);
    void (*MinimumFamily)(IRCompiler *, int);
    void (*Yield)(IRCompiler *, bool, int, uint16_t, uint16_t);
    void (*GloballyCoherent)(IRCompiler *, bool);
    void (*FP64Emulation)(IRCompiler *, bool);
    void (*FloatToUnorm)(IRCompiler *, bool);
    void (*PayloadReadWA)(IRCompiler *, bool);
    void (*ShaderDetection)(IRCompiler *, bool);
} w_ir;

#define MSC_READY_MAGIC 0x574D5343u /* "WMSC" */
#define MSC_REQ_MAGIC   0x574D5351u /* "WMSQ" */
#define MSC_RESP_MAGIC  0x574D5352u /* "WMSR" */
#define MSC_SOCK_FD     3
#define MSC_MAX_DXIL    (64u << 20)

enum { W_PLAIN = 0, W_EMULATED_VERTEX = 1, W_EMULATED_GEOMETRY = 2 };

struct msc_req_hdr {
    uint32_t magic;
    uint32_t mode;
    uint32_t dual;
    uint32_t gpu_family;
    uint32_t yield_on;
    uint32_t reserved;
    uint64_t compat_flags;
    uint64_t dxil_len;
};

struct msc_resp_hdr {
    uint32_t magic;
    uint32_t ok;
    uint32_t entry_len;
    uint32_t json_len;
    uint32_t lib_len;
    uint32_t err_len;
};

static int read_all(int fd, void *buf, size_t n)
{
    uint8_t *p = (uint8_t *)buf;
    size_t got = 0;
    while (got < n) {
        ssize_t r = read(fd, p + got, n - got);
        if (r < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (r == 0) return 0;
        got += (size_t)r;
    }
    return 1;
}

static int write_all(int fd, const void *buf, size_t n)
{
    const uint8_t *p = (const uint8_t *)buf;
    size_t sent = 0;
    while (sent < n) {
        ssize_t w = write(fd, p + sent, n - sent);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (w == 0) return -1;
        sent += (size_t)w;
    }
    return 1;
}

static int send_err(int fd, const char *msg)
{
    size_t len = msg ? strlen(msg) : 0;
    if (len > 255) len = 255;
    struct msc_resp_hdr resp = { MSC_RESP_MAGIC, 0, 0, 0, 0, (uint32_t)len };
    if (write_all(fd, &resp, sizeof(resp)) != 1) return -1;
    if (len > 0 && write_all(fd, msg, len) != 1) return -1;
    return 1;
}

static int load_lib(const char *path)
{
    void *h = path ? dlopen(path, RTLD_NOW | RTLD_LOCAL) : NULL;
    if (!h) {
        fprintf(stderr, "winmac-msc-worker: dlopen %s failed: %s\n", path ? path : "(null)", dlerror());
        return 0;
    }
#define WSYM(field, name) do { \
    *(void **)&w_ir.field = dlsym(h, name); \
    if (!w_ir.field) { fprintf(stderr, "winmac-msc-worker: missing %s\n", name); return 0; } \
} while (0)
    WSYM(CompilerCreate, "IRCompilerCreate");
    WSYM(CompilerDestroy, "IRCompilerDestroy");
    WSYM(ObjectCreateFromDXIL, "IRObjectCreateFromDXIL");
    WSYM(CompileAndLink, "IRCompilerAllocCompileAndLink");
    WSYM(ObjectStage, "IRObjectGetMetalIRShaderStage");
    WSYM(LibCreate, "IRMetalLibBinaryCreate");
    WSYM(ObjectLib, "IRObjectGetMetalLibBinary");
    WSYM(LibSize, "IRMetalLibGetBytecodeSize");
    WSYM(LibBytes, "IRMetalLibGetBytecode");
    WSYM(LibDestroy, "IRMetalLibBinaryDestroy");
    WSYM(ErrorCode, "IRErrorGetCode");
    WSYM(ErrorDestroy, "IRErrorDestroy");
    WSYM(ReflCreate, "IRShaderReflectionCreate");
    WSYM(ObjectRefl, "IRObjectGetReflection");
    WSYM(ReflEntry, "IRShaderReflectionGetEntryPointFunctionName");
    WSYM(ReflJSON, "IRShaderReflectionCopyJSONString");
    WSYM(ReflReleaseString, "IRShaderReflectionReleaseString");
    WSYM(ReflDestroy, "IRShaderReflectionDestroy");
    WSYM(ObjectDestroy, "IRObjectDestroy");
#undef WSYM
    *(void **)&w_ir.EnableEmulation = dlsym(h, "IRCompilerEnableGeometryAndTessellationEmulation");
    *(void **)&w_ir.HasGeometryShader = dlsym(h, "IRCompilerSetHasGeometryShader");
    *(void **)&w_ir.InputTopology = dlsym(h, "IRCompilerSetInputTopology");
    *(void **)&w_ir.DualSource = dlsym(h, "IRCompilerSetDualSourceBlendingConfiguration");
    *(void **)&w_ir.CompatibilityFlags = dlsym(h, "IRCompilerSetCompatibilityFlags");
    *(void **)&w_ir.MinimumFamily = dlsym(h, "IRCompilerSetMinimumGPUFamily");
    *(void **)&w_ir.Yield = dlsym(h, "_Z21IRCompilerEnableYieldP10IRCompilerb17DXIL2AIRYieldModett");
    *(void **)&w_ir.GloballyCoherent = dlsym(h, "_Z33IRCompilerSupportGloballyCoherentP10IRCompilerb");
    *(void **)&w_ir.FP64Emulation = dlsym(h, "_Z29IRCompilerEnableFP64EmulationP10IRCompilerb");
    *(void **)&w_ir.FloatToUnorm = dlsym(h, "_Z27IRCompilerPatchFloatToUnormP10IRCompilerb");
    *(void **)&w_ir.PayloadReadWA = dlsym(h, "_Z32IRCompilerEnableGOSPayloadReadWAP10IRCompilerb");
    *(void **)&w_ir.ShaderDetection = dlsym(h, "_Z31IRCompilerEnableShaderDetectionP10IRCompilerb");
    return 1;
}

static void *worker_loop(void *arg)
{
    int fd = *(int *)arg;
    uint8_t *dxil_buf = NULL;
    size_t dxil_cap = 0;

    for (;;) {
        struct msc_req_hdr req;
        int rr = read_all(fd, &req, sizeof(req));
        if (rr <= 0) break;
        if (req.magic != MSC_REQ_MAGIC || req.dxil_len == 0 || req.dxil_len > MSC_MAX_DXIL) {
            break;
        }
        if (req.dxil_len > dxil_cap) {
            uint8_t *nb = (uint8_t *)realloc(dxil_buf, (size_t)req.dxil_len);
            if (!nb) break;
            dxil_buf = nb;
            dxil_cap = (size_t)req.dxil_len;
        }
        if (read_all(fd, dxil_buf, (size_t)req.dxil_len) != 1) break;

        IRCompiler *compiler = w_ir.CompilerCreate();
        int family = (int)req.gpu_family;
        int yield = req.yield_on ? 1 : 0;
        if (w_ir.CompatibilityFlags) w_ir.CompatibilityFlags(compiler, req.compat_flags);
        if (w_ir.MinimumFamily) w_ir.MinimumFamily(compiler, family);
        if (w_ir.Yield) w_ir.Yield(compiler, yield, yield ? 3 : 0, yield ? 128 : 0, yield ? 2048 : 0);
        if (w_ir.GloballyCoherent) w_ir.GloballyCoherent(compiler, 1);
        if (w_ir.FP64Emulation) w_ir.FP64Emulation(compiler, 1);
        if (w_ir.FloatToUnorm) w_ir.FloatToUnorm(compiler, 1);
        if (w_ir.PayloadReadWA) w_ir.PayloadReadWA(compiler, 1);
        if (w_ir.ShaderDetection) w_ir.ShaderDetection(compiler, family >= 1008);

        if (req.dual) {
            if (!w_ir.DualSource) {
                w_ir.CompilerDestroy(compiler);
                if (send_err(fd, "this converter has no dual-source blending") != 1) break;
                continue;
            }
            w_ir.DualSource(compiler, 1);
        }
        if (req.mode != W_PLAIN) {
            if (!w_ir.EnableEmulation || !w_ir.HasGeometryShader || !w_ir.InputTopology) {
                w_ir.CompilerDestroy(compiler);
                if (send_err(fd, "this converter has no geometry emulation") != 1) break;
                continue;
            }
            w_ir.EnableEmulation(compiler, true);
            if (req.mode == W_EMULATED_VERTEX) {
                w_ir.HasGeometryShader(compiler, true);
                w_ir.InputTopology(compiler, 3);
            }
        }

        IRObject *in = w_ir.ObjectCreateFromDXIL(dxil_buf, (size_t)req.dxil_len, 0);
        IRError *e = NULL;
        IRObject *out = in ? w_ir.CompileAndLink(compiler, NULL, in, &e) : NULL;
        if (!out) {
            char emsg[128];
            snprintf(emsg, sizeof(emsg), "the converter refused it (error %u)", e ? w_ir.ErrorCode(e) : 0);
            if (e) w_ir.ErrorDestroy(e);
            if (in) w_ir.ObjectDestroy(in);
            w_ir.CompilerDestroy(compiler);
            if (send_err(fd, emsg) != 1) break;
            continue;
        }

        int stage = w_ir.ObjectStage(out);
        IRMetalLibBinary *lib = w_ir.LibCreate();
        uint8_t *lib_bytes = NULL;
        size_t lib_len = 0;
        if (w_ir.ObjectLib(out, stage, lib)) {
            lib_len = w_ir.LibSize(lib);
            if (lib_len > 0) {
                lib_bytes = (uint8_t *)malloc(lib_len);
                if (lib_bytes) w_ir.LibBytes(lib, lib_bytes);
            }
        }

        const char *entry = "main";
        char *entry_copy = NULL;
        char *json_copy = NULL;
        size_t entry_len = 4;
        size_t json_len = 0;
        IRShaderReflection *r = w_ir.ReflCreate();
        if (w_ir.ObjectRefl(out, stage, r)) {
            const char *en = w_ir.ReflEntry(r);
            if (en && en[0]) {
                entry_len = strlen(en);
                entry_copy = (char *)malloc(entry_len);
                if (entry_copy) memcpy(entry_copy, en, entry_len);
            }
            const char *js = w_ir.ReflJSON(r);
            if (js) {
                json_len = strlen(js);
                if (json_len > 0) {
                    json_copy = (char *)malloc(json_len);
                    if (json_copy) memcpy(json_copy, js, json_len);
                }
                w_ir.ReflReleaseString(js);
            }
        }
        w_ir.ReflDestroy(r);
        w_ir.LibDestroy(lib);
        w_ir.ObjectDestroy(out);
        w_ir.ObjectDestroy(in);
        w_ir.CompilerDestroy(compiler);

        if (!lib_bytes || lib_len == 0) {
            free(lib_bytes);
            free(entry_copy);
            free(json_copy);
            char emsg[64];
            snprintf(emsg, sizeof(emsg), "no metallib for stage %d", stage);
            if (send_err(fd, emsg) != 1) break;
            continue;
        }

        const char *ep = entry_copy ? entry_copy : entry;
        size_t el = entry_copy ? entry_len : 4;
        struct msc_resp_hdr resp = {
            MSC_RESP_MAGIC,
            1,
            (uint32_t)el,
            (uint32_t)(json_copy ? json_len : 0),
            (uint32_t)lib_len,
            0,
        };
        int ok = write_all(fd, &resp, sizeof(resp)) == 1
            && (el == 0 || write_all(fd, ep, el) == 1)
            && (resp.json_len == 0 || write_all(fd, json_copy, resp.json_len) == 1)
            && write_all(fd, lib_bytes, lib_len) == 1;
        free(lib_bytes);
        free(entry_copy);
        free(json_copy);
        if (!ok) break;
    }

    free(dxil_buf);
    return NULL;
}

int main(int argc, char **argv)
{
    if (argc < 2) {
        fprintf(stderr, "usage: %s /path/to/libmetalirconverter.dylib\n", argv[0]);
        return 2;
    }
    int fd = MSC_SOCK_FD;
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    if (!load_lib(argv[1])) return 1;

    uint32_t ready = MSC_READY_MAGIC;
    if (write_all(fd, &ready, sizeof(ready)) != 1) return 1;

    pthread_attr_t attr;
    pthread_t th;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, 16u << 20);
    if (pthread_create(&th, &attr, worker_loop, &fd) != 0) {
        pthread_attr_destroy(&attr);
        return 1;
    }
    pthread_attr_destroy(&attr);
    pthread_join(th, NULL);
    return 0;
}
