#!/bin/sh
# A spatial audio stream released before its objects must stop its audio
# client and timer thread under Wine.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." && pwd)
wine=${WINE:-"$root/target/wine-cx/bin/wine"}
[ -x "$wine" ] || { echo "Set WINE to the CrossOver wine executable." >&2; exit 1; }
wineserver="$(dirname -- "$wine")/wineserver"
[ -x "$wineserver" ] || { echo "Cannot find wineserver next to wine." >&2; exit 1; }
cc=${MINGW_CC:-x86_64-w64-mingw32-gcc}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/winmac-spatial.XXXXXX")
export WINEPREFIX="$tmp/prefix"
export WINESERVER="$wineserver"
cleanup() {
    if [ -d "$WINEPREFIX" ]; then
        "$wineserver" -w
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT

"$cc" -std=gnu11 -Wall -Wextra -Werror -O2 -x c - -lole32 -luuid -o "$tmp/probe.exe" <<'PROBE'
// Spatial audio regression probe. It plays silence on the default device.
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#define _WIN32_WINNT 0x0a00
#include <windows.h>
#include <initguid.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <spatialaudioclient.h>
#include <propidl.h>
#include <tlhelp32.h>
#include <stdio.h>
#include <wchar.h>

#define WAIT_MS 5000

static BOOL checked(const char *operation, HRESULT result)
{
    if (FAILED(result)) {
        fprintf(stderr, "%s failed: HRESULT 0x%08lx\n", operation, (unsigned long)result);
        return FALSE;
    }
    return TRUE;
}

static int count_audio_timers(void)
{
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
    if (snapshot == INVALID_HANDLE_VALUE) return -1;
    THREADENTRY32 entry = {.dwSize = sizeof(entry)};
    if (!Thread32First(snapshot, &entry)) {
        CloseHandle(snapshot);
        return -1;
    }
    DWORD pid = GetCurrentProcessId();
    int count = 0;
    do {
        if (entry.th32OwnerProcessID != pid) continue;
        HANDLE thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, FALSE, entry.th32ThreadID);
        if (!thread) continue;
        PWSTR name = NULL;
        if (SUCCEEDED(GetThreadDescription(thread, &name)) && name) {
            if (wcscmp(name, L"audio_client_timer") == 0) ++count;
            LocalFree(name);
        }
        CloseHandle(thread);
    } while (Thread32Next(snapshot, &entry));
    CloseHandle(snapshot);
    return count;
}

static BOOL expect_timers(const char *stage, int expected)
{
    int actual;
    ULONGLONG deadline = GetTickCount64() + WAIT_MS;
    do {
        actual = count_audio_timers();
        if (actual == expected) break;
        Sleep(20);
    } while (actual >= 0 && GetTickCount64() < deadline);

    printf("%s: %d audio_client_timer threads (expected %d)\n", stage, actual, expected);
    return actual == expected;
}

int main(void)
{
    IMMDeviceEnumerator *enumerator = NULL;
    IMMDevice *device = NULL;
    ISpatialAudioClient *client = NULL;
    IAudioFormatEnumerator *formats = NULL;
    WAVEFORMATEX *format = NULL;
    ISpatialAudioObjectRenderStream *stream = NULL;
    ISpatialAudioObject *objects[2] = {NULL, NULL};
    HANDLE event = NULL;
    BYTE *buffer = NULL;
    UINT32 bytes = 0;
    HRESULT result;
    int status = 1;

    if (!checked("CoInitializeEx", CoInitializeEx(NULL, COINIT_MULTITHREADED))) return status;
    if (!checked("CoCreateInstance(MMDeviceEnumerator)",
                 CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_INPROC_SERVER,
                                  &IID_IMMDeviceEnumerator, (void **)&enumerator)) ||
        !checked("IMMDeviceEnumerator::GetDefaultAudioEndpoint",
                 IMMDeviceEnumerator_GetDefaultAudioEndpoint(enumerator, eRender, eConsole, &device)) ||
        !checked("IMMDevice::Activate(ISpatialAudioClient)",
                 IMMDevice_Activate(device, &IID_ISpatialAudioClient, CLSCTX_INPROC_SERVER, NULL,
                                    (void **)&client)) ||
        !checked("ISpatialAudioClient::GetSupportedAudioObjectFormatEnumerator",
                 ISpatialAudioClient_GetSupportedAudioObjectFormatEnumerator(client, &formats)) ||
        !checked("IAudioFormatEnumerator::GetFormat", IAudioFormatEnumerator_GetFormat(formats, 0, &format))) {
        goto cleanup;
    }

    event = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!event) {
        fprintf(stderr, "CreateEventW failed: %lu\n", GetLastError());
        goto cleanup;
    }
    SpatialAudioObjectRenderStreamActivationParams params = {
        .ObjectFormat = format,
        .StaticObjectTypeMask = AudioObjectType_FrontLeft | AudioObjectType_FrontRight,
        .Category = AudioCategory_GameEffects,
        .EventHandle = event,
    };
    PROPVARIANT activation;
    PropVariantInit(&activation);
    activation.vt = VT_BLOB;
    activation.blob.cbSize = sizeof(params);
    activation.blob.pBlobData = (BYTE *)&params;
    if (!checked("ISpatialAudioClient::ActivateSpatialAudioStream",
                 ISpatialAudioClient_ActivateSpatialAudioStream(client, &activation,
                     &IID_ISpatialAudioObjectRenderStream, (void **)&stream)) ||
        !checked("ActivateSpatialAudioObject(FrontLeft)",
                 ISpatialAudioObjectRenderStream_ActivateSpatialAudioObject(stream,
                     AudioObjectType_FrontLeft, &objects[0])) ||
        !checked("ActivateSpatialAudioObject(FrontRight)",
                 ISpatialAudioObjectRenderStream_ActivateSpatialAudioObject(stream,
                     AudioObjectType_FrontRight, &objects[1])) ||
        !checked("ISpatialAudioObjectRenderStream::Start", ISpatialAudioObjectRenderStream_Start(stream)) ||
        !expect_timers("After starting the stream", 1)) {
        goto cleanup;
    }
    if (WaitForSingleObject(event, WAIT_MS) != WAIT_OBJECT_0) {
        fprintf(stderr, "The stream's event was not signaled\n");
        goto cleanup;
    }

    // A title stops and releases the stream, and keeps its objects.
    if (!checked("ISpatialAudioObjectRenderStream::Stop", ISpatialAudioObjectRenderStream_Stop(stream))) {
        goto cleanup;
    }
    ISpatialAudioObjectRenderStream_Release(stream);
    stream = NULL;
    if (!expect_timers("After releasing the stream before its objects", 0)) goto cleanup;

    result = ISpatialAudioObject_GetBuffer(objects[0], &buffer, &bytes);
    if (result != SPTLAUDCLNT_E_RESOURCES_INVALIDATED) {
        fprintf(stderr, "GetBuffer on an object of a released stream returned 0x%08lx\n", (unsigned long)result);
        goto cleanup;
    }
    puts("Objects of the released stream report it invalidated");
    status = 0;

cleanup:
    for (int i = 0; i < 2; ++i) {
        if (objects[i]) ISpatialAudioObject_Release(objects[i]);
    }
    if (stream) ISpatialAudioObjectRenderStream_Release(stream);
    if (event) CloseHandle(event);
    if (formats) IAudioFormatEnumerator_Release(formats);
    if (client) ISpatialAudioClient_Release(client);
    if (device) IMMDevice_Release(device);
    if (enumerator) IMMDeviceEnumerator_Release(enumerator);
    CoUninitialize();
    if (!status) puts("PASS: spatial audio stream release probe");
    return status;
}
PROBE

# An isolated prefix leaves the installed runtime and user prefixes alone.
WINEDEBUG=-all WINEMSYNC=1 \
    WINEDLLOVERRIDES='mscoree,mshtml=;winedbg.exe=d;winemenubuilder.exe=d' \
    "$wine" "$tmp/probe.exe"
