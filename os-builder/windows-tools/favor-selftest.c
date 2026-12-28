/*
 * favor-selftest.exe — Windows compatibility self-test of FavorOS.
 *
 * One line per check: "PASS|FAIL|INFO <group>.<name>: details". Exit code = number of FAILs.
 * Built for x86_64 and i686 (llvm-mingw / MinGW, UCRT). Run by `favor-win selftest`.
 * Every check is independent and never shows a window.
 */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <initguid.h>
#include <d3d9.h>
#include <d3d11.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <dsound.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mftransform.h>
#include <winhttp.h>
#include <iphlpapi.h>
#include <icmpapi.h>
#include <bcrypt.h>
#include <shlobj.h>
#include <wbemidl.h>
#include <dwrite.h>
#include <mmsystem.h>
#include <stdio.h>
#include <stdarg.h>

static int fails, passes;
static const char *only; /* run only groups starting with this prefix */

static void report(const char *status, const char *name, const char *fmt, va_list ap)
{
    char buf[1024];
    vsnprintf(buf, sizeof(buf), fmt, ap);
    printf("%s %s: %s\n", status, name, buf);
    fflush(stdout);
}
static void pass(const char *name, const char *fmt, ...)
{ va_list ap; va_start(ap, fmt); report("PASS", name, fmt, ap); va_end(ap); passes++; }
static void fail(const char *name, const char *fmt, ...)
{ va_list ap; va_start(ap, fmt); report("FAIL", name, fmt, ap); va_end(ap); fails++; }
static void info(const char *name, const char *fmt, ...)
{ va_list ap; va_start(ap, fmt); report("INFO", name, fmt, ap); va_end(ap); }

static const char *narrow(const WCHAR *w)
{
    static char bufs[4][512];
    static int i;
    char *b = bufs[i++ & 3];
    WideCharToMultiByte(CP_UTF8, 0, w, -1, b, 512, NULL, NULL);
    return b;
}

static BOOL is_software_adapter(const DXGI_ADAPTER_DESC1 *d)
{
    return (d->Flags & DXGI_ADAPTER_FLAG_SOFTWARE) || wcsstr(d->Description, L"llvmpipe")
        || wcsstr(d->Description, L"Basic Render") || wcsstr(d->Description, L"SwiftShader");
}

/* ---------------------------------------------------------------- graphics */

static void test_dxgi(void)
{
    IDXGIFactory1 *factory;
    IDXGIAdapter1 *adapter;
    DXGI_ADAPTER_DESC1 desc;
    BOOL have_hw = FALSE, first_is_sw = FALSE;
    UINT i;
    HRESULT hr = CreateDXGIFactory1(&IID_IDXGIFactory1, (void **)&factory);

    if (FAILED(hr)) { fail("gfx.dxgi", "CreateDXGIFactory1 %#lx", hr); return; }
    for (i = 0; IDXGIFactory1_EnumAdapters1(factory, i, &adapter) == S_OK; i++)
    {
        IDXGIAdapter1_GetDesc1(adapter, &desc);
        info("gfx.dxgi.adapter", "#%u %s vendor %04x device %04x vram %lu MiB%s", i, narrow(desc.Description),
             desc.VendorId, desc.DeviceId, (unsigned long)(desc.DedicatedVideoMemory >> 20),
             is_software_adapter(&desc) ? " (software)" : "");
        if (is_software_adapter(&desc)) { if (!i) first_is_sw = TRUE; }
        else have_hw = TRUE;
        IDXGIAdapter1_Release(adapter);
    }
    IDXGIFactory1_Release(factory);
    if (!i) fail("gfx.dxgi", "no adapters");
    else if (first_is_sw && have_hw) fail("gfx.dxgi.order", "adapter 0 is software while a hardware adapter exists");
    else pass("gfx.dxgi", "%u adapter(s), adapter 0 is %s", i, first_is_sw ? "software (no hardware GPU)" : "hardware");
}

static void test_d3d11(void)
{
    static const D3D_FEATURE_LEVEL levels[] = { D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0 };
    D3D_FEATURE_LEVEL got = 0;
    ID3D11Device *dev = NULL;
    ID3D11DeviceContext *ctx = NULL;
    IDXGIDevice *dxgi_dev;
    IDXGIAdapter *adapter;
    DXGI_ADAPTER_DESC desc = {0};
    HRESULT hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, levels, 3, D3D11_SDK_VERSION, &dev, &got, &ctx);

    if (FAILED(hr)) { fail("gfx.d3d11", "D3D11CreateDevice %#lx", hr); return; }
    if (SUCCEEDED(ID3D11Device_QueryInterface(dev, &IID_IDXGIDevice, (void **)&dxgi_dev)))
    {
        if (SUCCEEDED(IDXGIDevice_GetAdapter(dxgi_dev, &adapter)))
        {
            IDXGIAdapter_GetDesc(adapter, &desc);
            IDXGIAdapter_Release(adapter);
        }
        IDXGIDevice_Release(dxgi_dev);
    }
    /* Render one triangle-less frame into an offscreen target: proves the device really works. */
    {
        D3D11_TEXTURE2D_DESC td = { 256, 256, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, {1, 0}, D3D11_USAGE_DEFAULT,
                                    D3D11_BIND_RENDER_TARGET, 0, 0 };
        D3D11_TEXTURE2D_DESC sd = td;
        ID3D11Texture2D *tex = NULL, *staging = NULL;
        ID3D11RenderTargetView *rtv = NULL;
        D3D11_MAPPED_SUBRESOURCE map;
        static const float color[4] = { 0.25f, 0.5f, 0.75f, 1.0f };
        BOOL ok = FALSE;

        sd.Usage = D3D11_USAGE_STAGING; sd.BindFlags = 0; sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        if (SUCCEEDED(ID3D11Device_CreateTexture2D(dev, &td, NULL, &tex))
            && SUCCEEDED(ID3D11Device_CreateTexture2D(dev, &sd, NULL, &staging))
            && SUCCEEDED(ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)tex, NULL, &rtv)))
        {
            ID3D11DeviceContext_ClearRenderTargetView(ctx, rtv, color);
            ID3D11DeviceContext_CopyResource(ctx, (ID3D11Resource *)staging, (ID3D11Resource *)tex);
            if (SUCCEEDED(ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &map)))
            {
                const BYTE *p = map.pData;
                ok = p[0] >= 62 && p[0] <= 66 && p[1] >= 126 && p[1] <= 130 && p[2] >= 189 && p[2] <= 193;
                ID3D11DeviceContext_Unmap(ctx, (ID3D11Resource *)staging, 0);
            }
        }
        if (rtv) ID3D11RenderTargetView_Release(rtv);
        if (staging) ID3D11Texture2D_Release(staging);
        if (tex) ID3D11Texture2D_Release(tex);
        if (ok) pass("gfx.d3d11", "feature level %x on %s, clear+readback ok", got, narrow(desc.Description));
        else fail("gfx.d3d11", "device on %s created (level %x) but clear+readback gave a wrong pixel", narrow(desc.Description), got);
    }
    if (wcsstr(desc.Description, L"llvmpipe")) info("gfx.d3d11.software", "default device is software");
    ID3D11DeviceContext_Release(ctx);
    ID3D11Device_Release(dev);
}

/* One compute shader built at run time: the shader compiler, a root signature and a pipeline. */
static void test_d3d12_pipeline(ID3D12Device *dev, HMODULE d3d12)
{
    static const char src[] = "RWByteAddressBuffer b : register(u0); [numthreads(8,1,1)] void main(uint3 i : SV_DispatchThreadID) { b.Store(i.x * 4, i.x * 3); }";
    HMODULE comp = LoadLibraryA("d3dcompiler_47.dll");
    HRESULT (WINAPI *compile)(const void *, SIZE_T, const char *, const void *, void *, const char *, const char *, UINT, UINT, ID3DBlob **, ID3DBlob **)
        = (void *)GetProcAddress(comp, "D3DCompile");
    HRESULT (WINAPI *serialize)(const D3D12_ROOT_SIGNATURE_DESC *, D3D_ROOT_SIGNATURE_VERSION, ID3DBlob **, ID3DBlob **)
        = (void *)GetProcAddress(d3d12, "D3D12SerializeRootSignature");
    D3D12_ROOT_PARAMETER par = { D3D12_ROOT_PARAMETER_TYPE_UAV };
    D3D12_ROOT_SIGNATURE_DESC rd = { 1, &par };
    D3D12_COMPUTE_PIPELINE_STATE_DESC pd = {0};
    ID3DBlob *code = NULL, *sig = NULL;
    ID3D12PipelineState *pso = NULL;
    HRESULT hr;

    if (!compile || !serialize) { fail("gfx.d3d12.pipeline", "d3dcompiler_47 or D3D12SerializeRootSignature is missing"); return; }
    hr = compile(src, sizeof(src) - 1, NULL, NULL, NULL, "main", "cs_5_0", 0, 0, &code, NULL);
    if (FAILED(hr)) { fail("gfx.d3d12.pipeline", "D3DCompile %#lx", hr); return; }
    hr = serialize(&rd, D3D_ROOT_SIGNATURE_VERSION_1, &sig, NULL);
    if (SUCCEEDED(hr)) hr = ID3D12Device_CreateRootSignature(dev, 0, ID3D10Blob_GetBufferPointer(sig), ID3D10Blob_GetBufferSize(sig),
                                                             &IID_ID3D12RootSignature, (void **)&pd.pRootSignature);
    if (SUCCEEDED(hr))
    {
        pd.CS.pShaderBytecode = ID3D10Blob_GetBufferPointer(code);
        pd.CS.BytecodeLength = ID3D10Blob_GetBufferSize(code);
        hr = ID3D12Device_CreateComputePipelineState(dev, &pd, &IID_ID3D12PipelineState, (void **)&pso);
    }
    if (SUCCEEDED(hr)) pass("gfx.d3d12.pipeline", "compute pipeline from HLSL ok");
    else fail("gfx.d3d12.pipeline", "%#lx", hr);
    if (pso) ID3D12PipelineState_Release(pso);
    if (pd.pRootSignature) ID3D12RootSignature_Release(pd.pRootSignature);
    if (sig) ID3D10Blob_Release(sig);
    ID3D10Blob_Release(code);
}

static void test_d3d12(void)
{
    HMODULE mod = LoadLibraryA("d3d12.dll");
    HRESULT (WINAPI *create)(IUnknown *, D3D_FEATURE_LEVEL, REFIID, void **);
    ID3D12Device *dev = NULL;
    D3D12_FEATURE_DATA_D3D12_OPTIONS5 o5 = {0};
    D3D12_COMMAND_QUEUE_DESC qd = {0};
    ID3D12CommandQueue *queue = NULL;
    HRESULT hr;

    if (!mod) { fail("gfx.d3d12", "d3d12.dll does not load (%lu)", GetLastError()); return; }
    create = (void *)GetProcAddress(mod, "D3D12CreateDevice");
    hr = create(NULL, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&dev);
    if (FAILED(hr)) { fail("gfx.d3d12", "D3D12CreateDevice %#lx", hr); return; }
    hr = ID3D12Device_CreateCommandQueue(dev, &qd, &IID_ID3D12CommandQueue, (void **)&queue);
    ID3D12Device_CheckFeatureSupport(dev, D3D12_FEATURE_D3D12_OPTIONS5, &o5, sizeof(o5));
    if (SUCCEEDED(hr)) pass("gfx.d3d12", "device and command queue ok, raytracing tier %d", o5.RaytracingTier);
    else fail("gfx.d3d12", "CreateCommandQueue %#lx", hr);
    if (queue) ID3D12CommandQueue_Release(queue);
    test_d3d12_pipeline(dev, mod);
    ID3D12Device_Release(dev);
}

static void test_d3d9(void)
{
    IDirect3D9 *d3d = Direct3DCreate9(D3D_SDK_VERSION);
    D3DADAPTER_IDENTIFIER9 id;
    D3DCAPS9 caps;

    if (!d3d) { fail("gfx.d3d9", "Direct3DCreate9 failed"); return; }
    if (SUCCEEDED(IDirect3D9_GetAdapterIdentifier(d3d, 0, 0, &id))
        && SUCCEEDED(IDirect3D9_GetDeviceCaps(d3d, 0, D3DDEVTYPE_HAL, &caps)))
        pass("gfx.d3d9", "%s, pixel shader %lu.%lu", id.Description,
             (caps.PixelShaderVersion >> 8) & 0xff, caps.PixelShaderVersion & 0xff);
    else fail("gfx.d3d9", "no HAL device on adapter 0");
    IDirect3D9_Release(d3d);
}

static void test_vulkan(void)
{
    /* Minimal hand-written Vulkan prototypes: no SDK headers needed. */
    typedef struct { int sType; const void *pNext; const char *name; unsigned appv; const char *ename; unsigned ev; unsigned api; } app_info;
    typedef struct { int sType; const void *pNext; unsigned flags; const app_info *app; unsigned lc; const char *const *l; unsigned ec; const char *const *e; } inst_info;
    HMODULE mod = LoadLibraryA("vulkan-1.dll");
    int (WINAPI *create)(const inst_info *, const void *, void **);
    int (WINAPI *enum_dev)(void *, unsigned *, void **);
    void (WINAPI *destroy)(void *, const void *);
    app_info app = { 0, NULL, "favor-selftest", 1, "none", 1, (1u << 22) | (1u << 12) };
    inst_info ii = { 1, NULL, 0, &app, 0, NULL, 0, NULL };
    void *inst = NULL;
    unsigned count = 0;
    int r;

    if (!mod) { fail("gfx.vulkan", "vulkan-1.dll does not load (%lu)", GetLastError()); return; }
    create = (void *)GetProcAddress(mod, "vkCreateInstance");
    enum_dev = (void *)GetProcAddress(mod, "vkEnumeratePhysicalDevices");
    destroy = (void *)GetProcAddress(mod, "vkDestroyInstance");
    if ((r = create(&ii, NULL, &inst))) { fail("gfx.vulkan", "vkCreateInstance %d", r); return; }
    enum_dev(inst, &count, NULL);
    if (count) pass("gfx.vulkan", "%u physical device(s)", count);
    else fail("gfx.vulkan", "no physical devices");
    destroy(inst, NULL);
}

static void test_opengl(void)
{
    static const PIXELFORMATDESCRIPTOR pfd = { sizeof(pfd), 1, PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
                                               PFD_TYPE_RGBA, 32, 0,0,0,0,0,0,0,0,0,0,0,0,0, 24, 8 };
    HMODULE gl = LoadLibraryA("opengl32.dll");
    HWND wnd = CreateWindowA("static", "favor-selftest", WS_POPUP, 0, 0, 16, 16, NULL, NULL, NULL, NULL);
    HDC dc = wnd ? GetDC(wnd) : NULL;
    HGLRC (WINAPI *create)(HDC) = (void *)GetProcAddress(gl, "wglCreateContext");
    BOOL (WINAPI *current)(HDC, HGLRC) = (void *)GetProcAddress(gl, "wglMakeCurrent");
    BOOL (WINAPI *del)(HGLRC) = (void *)GetProcAddress(gl, "wglDeleteContext");
    const char *(WINAPI *get_string)(unsigned) = (void *)GetProcAddress(gl, "glGetString");
    HGLRC rc;
    int fmt;

    if (!dc || !(fmt = ChoosePixelFormat(dc, &pfd)) || !SetPixelFormat(dc, fmt, &pfd) || !(rc = create(dc)))
    { fail("gfx.opengl", "no WGL context (%lu)", GetLastError()); goto done; }
    current(dc, rc);
    {
        const char *renderer = get_string(0x1F01), *version = get_string(0x1F02);
        if (renderer && version) pass("gfx.opengl", "%s, %s", renderer, version);
        else fail("gfx.opengl", "glGetString returned nothing");
        if (renderer && strstr(renderer, "llvmpipe")) info("gfx.opengl.software", "renderer is software");
    }
    current(NULL, NULL);
    del(rc);
done:
    if (dc) ReleaseDC(wnd, dc);
    if (wnd) DestroyWindow(wnd);
}

/* ------------------------------------------------------------------- sound */

static void test_wasapi(void)
{
    IMMDeviceEnumerator *devenum = NULL;
    IMMDevice *dev = NULL;
    IAudioClient *client = NULL;
    WAVEFORMATEX *fmt = NULL;
    HRESULT hr = CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &IID_IMMDeviceEnumerator, (void **)&devenum);

    if (FAILED(hr)) { fail("snd.wasapi", "MMDeviceEnumerator %#lx", hr); return; }
    hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(devenum, eRender, eConsole, &dev);
    if (FAILED(hr)) { fail("snd.wasapi", "no default playback device %#lx", hr); goto done; }
    hr = IMMDevice_Activate(dev, &IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&client);
    if (SUCCEEDED(hr)) hr = IAudioClient_GetMixFormat(client, &fmt);
    if (SUCCEEDED(hr)) hr = IAudioClient_Initialize(client, AUDCLNT_SHAREMODE_SHARED, 0, 1000000, 0, fmt, NULL);
    if (SUCCEEDED(hr))
    {
        REFERENCE_TIME def = 0, min = 0;
        IAudioClient_GetDevicePeriod(client, &def, &min);
        pass("snd.wasapi", "%lu Hz, %u ch, %u bit, period %.1f ms (min %.1f)", fmt->nSamplesPerSec, fmt->nChannels,
             fmt->wBitsPerSample, def / 10000.0, min / 10000.0);
    }
    else fail("snd.wasapi", "shared stream %#lx", hr);
    hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(devenum, eCapture, eConsole, &dev);
    info("snd.wasapi.capture", SUCCEEDED(hr) ? "default microphone present" : "no default microphone");
done:
    if (fmt) CoTaskMemFree(fmt);
    if (client) IAudioClient_Release(client);
    if (devenum) IMMDeviceEnumerator_Release(devenum);
}

static void test_dsound(void)
{
    IDirectSound8 *ds = NULL;
    HRESULT hr = DirectSoundCreate8(NULL, &ds, NULL);
    if (SUCCEEDED(hr)) { pass("snd.dsound", "DirectSoundCreate8 ok"); IDirectSound8_Release(ds); }
    else fail("snd.dsound", "DirectSoundCreate8 %#lx", hr);
}

static void test_xaudio2(void)
{
    static const char *dlls[] = { "xaudio2_9.dll", "xaudio2_8.dll", "xaudio2_7.dll", "x3daudio1_7.dll", "xapofx1_5.dll" };
    char found[256] = "";
    unsigned i, n = 0;
    for (i = 0; i < 5; i++)
        if (LoadLibraryA(dlls[i])) { n++; strcat(found, dlls[i]); strcat(found, " "); }
    if (n == 5) pass("snd.xaudio2", "%s", found);
    else fail("snd.xaudio2", "only %u of 5 load: %s", n, found);
}

/* ------------------------------------------------------------------- input */

static void test_input(void)
{
    static const char *dlls[] = { "xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll", "dinput8.dll", "dinput.dll",
                                  "hid.dll", "gameinput.dll", "windows.gaming.input.dll" };
    char missing[256] = "";
    unsigned i, n = 0;
    HMODULE xi;
    UINT count = 0;

    for (i = 0; i < 8; i++)
        if (LoadLibraryA(dlls[i])) n++;
        else { strcat(missing, dlls[i]); strcat(missing, " "); }
    if (n == 8) pass("in.libraries", "XInput, DirectInput, HID, GameInput, Windows.Gaming.Input load");
    else fail("in.libraries", "missing: %s", missing);

    if ((xi = GetModuleHandleA("xinput1_4.dll")))
    {
        DWORD (WINAPI *get_state)(DWORD, void *) = (void *)GetProcAddress(xi, "XInputGetState");
        BYTE state[32];
        unsigned pads = 0;
        for (i = 0; i < 4; i++) if (!get_state(i, state)) pads++;
        info("in.xinput", "%u controller(s) connected", pads);
    }
    GetRawInputDeviceList(NULL, &count, sizeof(RAWINPUTDEVICELIST));
    if (count) pass("in.rawinput", "%u raw input device(s)", count);
    else fail("in.rawinput", "no raw input devices (keyboard and mouse expected)");
}

/* ------------------------------------------------------------------- media */

static unsigned count_mfts(GUID category, GUID major, GUID subtype)
{
    MFT_REGISTER_TYPE_INFO in = { major, subtype };
    IMFActivate **acts = NULL;
    UINT32 n = 0, i;
    if (FAILED(MFTEnumEx(category, MFT_ENUM_FLAG_ALL, &in, NULL, &acts, &n))) return 0;
    for (i = 0; i < n; i++) IMFActivate_Release(acts[i]);
    CoTaskMemFree(acts);
    return n;
}

static void test_media(void)
{
    static const struct { const char *name; BOOL video; DWORD fourcc; } codecs[] = {
        { "h264", TRUE, MAKEFOURCC('H','2','6','4') }, { "hevc", TRUE, MAKEFOURCC('H','E','V','C') },
        { "wmv3", TRUE, MAKEFOURCC('W','M','V','3') }, { "vc1", TRUE, MAKEFOURCC('W','V','C','1') },
        { "mpeg4", TRUE, MAKEFOURCC('M','P','4','V') }, { "vp9", TRUE, MAKEFOURCC('V','P','9','0') },
        { "av1", TRUE, MAKEFOURCC('A','V','0','1') },
        { "aac", FALSE, 0x1610 }, { "mp3", FALSE, 0x0055 }, { "wma", FALSE, 0x0161 }, { "wma-pro", FALSE, 0x0162 },
        { "ac3", FALSE, 0x2000 },
    };
    char have[256] = "", miss[256] = "";
    unsigned i;
    HRESULT hr = MFStartup(MF_VERSION, MFSTARTUP_FULL);

    if (FAILED(hr)) { fail("media.mf", "MFStartup %#lx", hr); return; }
    for (i = 0; i < sizeof(codecs) / sizeof(codecs[0]); i++)
    {
        GUID sub = MFVideoFormat_Base; /* {fourcc-0000-0010-8000-00AA00389B71}, same base for audio */
        sub.Data1 = codecs[i].fourcc;
        if (count_mfts(codecs[i].video ? MFT_CATEGORY_VIDEO_DECODER : MFT_CATEGORY_AUDIO_DECODER,
                       codecs[i].video ? MFMediaType_Video : MFMediaType_Audio, sub))
        { strcat(have, codecs[i].name); strcat(have, " "); }
        else { strcat(miss, codecs[i].name); strcat(miss, " "); }
    }
    if (strstr(have, "h264") && strstr(have, "aac")) pass("media.mf.decoders", "%s", have);
    else fail("media.mf.decoders", "H.264 and AAC decoders are the minimum games need; have: %s", have);
    if (*miss) info("media.mf.missing", "%s", miss);
    {
        IMFSourceResolver *resolver = NULL;
        hr = MFCreateSourceResolver(&resolver);
        if (SUCCEEDED(hr)) { pass("media.mf.resolver", "source resolver ok"); IMFSourceResolver_Release(resolver); }
        else fail("media.mf.resolver", "MFCreateSourceResolver %#lx", hr);
    }
    MFShutdown();
    if (LoadLibraryA("quartz.dll") && LoadLibraryA("wmvcore.dll") && LoadLibraryA("mfreadwrite.dll") && LoadLibraryA("mfmediaengine.dll"))
        pass("media.libraries", "DirectShow, WMV core, MF read/write, media engine load");
    else fail("media.libraries", "one of quartz/wmvcore/mfreadwrite/mfmediaengine does not load");
}

/* ----------------------------------------------------------------- network */

static void test_network(const WCHAR *host)
{
    WSADATA wsa;
    HANDLE icmp;
    HINTERNET session, conn = NULL, req = NULL;
    struct addrinfo *ai = NULL;

    WSAStartup(MAKEWORD(2, 2), &wsa);
    icmp = IcmpCreateFile();
    if (icmp != INVALID_HANDLE_VALUE)
    {
        char data[8] = "favoros", reply[sizeof(ICMP_ECHO_REPLY) + 16];
        DWORD n = IcmpSendEcho(icmp, htonl(INADDR_LOOPBACK), data, sizeof(data), NULL, reply, sizeof(reply), 1000);
        if (n) pass("net.icmp", "ping 127.0.0.1 ok");
        else fail("net.icmp", "ping 127.0.0.1 failed (%lu): programs will think there is no network", GetLastError());
        IcmpCloseHandle(icmp);
    }
    else fail("net.icmp", "IcmpCreateFile failed (%lu)", GetLastError());

    if (!host) { info("net.online", "skipped (no host given)"); goto done; }
    if (!getaddrinfo(narrow(host), "443", NULL, &ai)) { pass("net.dns", "%s resolves", narrow(host)); freeaddrinfo(ai); }
    else { fail("net.dns", "%s does not resolve (%d)", narrow(host), WSAGetLastError()); goto done; }

    session = WinHttpOpen(L"favor-selftest", WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, NULL, NULL, 0);
    if (session) conn = WinHttpConnect(session, host, INTERNET_DEFAULT_HTTPS_PORT, 0);
    if (conn) req = WinHttpOpenRequest(conn, L"HEAD", L"/", NULL, NULL, NULL, WINHTTP_FLAG_SECURE);
    if (req && WinHttpSendRequest(req, NULL, 0, NULL, 0, 0, 0) && WinHttpReceiveResponse(req, NULL))
    {
        DWORD status = 0, size = sizeof(status);
        WinHttpQueryHeaders(req, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, NULL, &status, &size, NULL);
        pass("net.https", "TLS handshake and certificate check ok, HTTP %lu", status);
    }
    else fail("net.https", "HTTPS request failed (%lu)", GetLastError());
    if (req) WinHttpCloseHandle(req);
    if (conn) WinHttpCloseHandle(conn);
    if (session) WinHttpCloseHandle(session);
done:
    WSACleanup();
}

/* ------------------------------------------------------------------ system */

static void test_crypto(void)
{
    BCRYPT_ALG_HANDLE alg;
    static const WCHAR *algs[] = { BCRYPT_SHA256_ALGORITHM, BCRYPT_AES_ALGORITHM, BCRYPT_RSA_ALGORITHM,
                                   BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDH_P256_ALGORITHM, L"CHACHA20_POLY1305" };
    char miss[128] = "";
    unsigned i, n = 0;
    BYTE rnd[16];

    for (i = 0; i < 6; i++)
        if (!BCryptOpenAlgorithmProvider(&alg, algs[i], NULL, 0)) { n++; BCryptCloseAlgorithmProvider(alg, 0); }
        else { strcat(miss, narrow(algs[i])); strcat(miss, " "); }
    if (n >= 5 && !BCryptGenRandom(NULL, rnd, sizeof(rnd), BCRYPT_USE_SYSTEM_PREFERRED_RNG))
        pass("sys.crypto", "%u of 6 algorithms%s%s", n, *miss ? ", missing: " : "", miss);
    else fail("sys.crypto", "missing: %s", miss);
}

static void test_wmi(void)
{
    IWbemLocator *loc = NULL;
    IWbemServices *svc = NULL;
    IEnumWbemClassObject *en = NULL;
    IWbemClassObject *obj = NULL;
    BSTR ns = SysAllocString(L"ROOT\\CIMV2"), wql = SysAllocString(L"WQL");
    BSTR q = SysAllocString(L"SELECT Name, AdapterRAM FROM Win32_VideoController");
    ULONG got = 0;
    unsigned n = 0;
    BOOL first_sw = FALSE, have_hw = FALSE;
    HRESULT hr = CoCreateInstance(&CLSID_WbemLocator, NULL, CLSCTX_INPROC_SERVER, &IID_IWbemLocator, (void **)&loc);

    if (SUCCEEDED(hr)) hr = IWbemLocator_ConnectServer(loc, ns, NULL, NULL, NULL, 0, NULL, NULL, &svc);
    if (SUCCEEDED(hr)) hr = IWbemServices_ExecQuery(svc, wql, q, WBEM_FLAG_FORWARD_ONLY, NULL, &en);
    if (FAILED(hr)) { fail("sys.wmi", "Win32_VideoController query %#lx", hr); goto done; }
    while (IEnumWbemClassObject_Next(en, 5000, 1, &obj, &got) == S_OK && got)
    {
        VARIANT v;
        VariantInit(&v);
        if (SUCCEEDED(IWbemClassObject_Get(obj, L"Name", 0, &v, NULL, NULL)) && V_VT(&v) == VT_BSTR)
        {
            BOOL sw = wcsstr(V_BSTR(&v), L"llvmpipe") != NULL;
            info("sys.wmi.gpu", "#%u %s", n, narrow(V_BSTR(&v)));
            if (sw) { if (!n) first_sw = TRUE; } else have_hw = TRUE;
        }
        VariantClear(&v);
        IWbemClassObject_Release(obj);
        n++;
    }
    if (!n) fail("sys.wmi", "no video controllers");
    else if (first_sw && have_hw) fail("sys.wmi.order", "first video controller is software while a hardware one exists");
    else pass("sys.wmi", "%u video controller(s)", n);
done:
    if (en) IEnumWbemClassObject_Release(en);
    if (svc) IWbemServices_Release(svc);
    if (loc) IWbemLocator_Release(loc);
    SysFreeString(ns); SysFreeString(wql); SysFreeString(q);
}

static BOOL run_capture(const char *cmdline, char *out, DWORD out_size, DWORD timeout_ms)
{
    SECURITY_ATTRIBUTES sa = { sizeof(sa), NULL, TRUE };
    STARTUPINFOA si = { sizeof(si) };
    PROCESS_INFORMATION pi;
    HANDLE rd, wr;
    char cmd[512];
    DWORD got = 0, total = 0;

    *out = 0;
    if (!CreatePipe(&rd, &wr, &sa, 0)) return FALSE;
    SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0);
    si.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    si.hStdOutput = si.hStdError = wr;
    si.hStdInput = INVALID_HANDLE_VALUE;
    si.wShowWindow = SW_HIDE;
    lstrcpynA(cmd, cmdline, sizeof(cmd));
    if (!CreateProcessA(NULL, cmd, NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi)) { CloseHandle(rd); CloseHandle(wr); return FALSE; }
    CloseHandle(wr);
    if (WaitForSingleObject(pi.hProcess, timeout_ms) == WAIT_TIMEOUT) TerminateProcess(pi.hProcess, 1);
    while (total < out_size - 1 && PeekNamedPipe(rd, NULL, 0, NULL, &got, NULL) && got
           && ReadFile(rd, out + total, out_size - 1 - total, &got, NULL) && got) total += got;
    out[total] = 0;
    CloseHandle(rd); CloseHandle(pi.hProcess); CloseHandle(pi.hThread);
    return TRUE;
}

static void test_tools(void)
{
    static const char *tools[] = { "cmd.exe", "powershell.exe", "reg.exe", "regsvr32.exe", "rundll32.exe", "msiexec.exe",
        "sc.exe", "schtasks.exe", "taskkill.exe", "tasklist.exe", "wmic.exe", "netsh.exe", "certutil.exe", "robocopy.exe",
        "xcopy.exe", "where.exe", "icacls.exe", "attrib.exe", "expand.exe", "cscript.exe", "wscript.exe", "mshta.exe",
        "curl.exe", "tar.exe", "bitsadmin.exe", "wevtutil.exe", "dism.exe", "pnputil.exe", "winget.exe", "ping.exe",
        "ipconfig.exe", "whoami.exe", "timeout.exe", "findstr.exe", "choice.exe", "setx.exe", "net.exe", "wusa.exe",
        "clip.exe", "comp.exe", "driverquery.exe", "find.exe", "fc.exe", "forfiles.exe", "getmac.exe", "label.exe", "mode.com",
        "more.com", "nslookup.exe", "sort.exe", "takeown.exe", "tree.com", "tzutil.exe" };
    char miss[512] = "", path[MAX_PATH], out[256];
    unsigned i, n = 0;

    for (i = 0; i < sizeof(tools) / sizeof(tools[0]); i++)
        if (SearchPathA(NULL, tools[i], NULL, MAX_PATH, path, NULL)) n++;
        else { strcat(miss, tools[i]); strcat(miss, " "); }
    if (!*miss) pass("sys.tools", "all %u command-line tools present", n);
    else fail("sys.tools", "missing: %s", miss);

    if (run_capture("powershell.exe -NoProfile -NonInteractive -Command \"Write-Output (6*7)\"", out, sizeof(out), 60000) && strstr(out, "42"))
        pass("sys.powershell", "runs scripts");
    else fail("sys.powershell", "does not run scripts (installers and launchers use it); output: '%.60s'", out);
    if (run_capture("cmd.exe /c echo %OS%", out, sizeof(out), 20000) && strstr(out, "Windows_NT")) pass("sys.cmd", "ok");
    else fail("sys.cmd", "output: '%.60s'", out);
    if (run_capture("cmd.exe /c \"(echo zz& echo ab1)| findstr /r /n [a-c][0-9]\"", out, sizeof(out), 20000) && strstr(out, "2:ab1") && !strstr(out, "zz")
        && run_capture("cmd.exe /v:on /c \"choice /c abc /t 1 /d c <nul >nul & echo rc=!errorlevel!\"", out, sizeof(out), 20000) && strstr(out, "rc=3")
        && run_capture("cmd.exe /v:on /c \"robocopy C:\\no-such-folder C:\\no-such-copy >nul & echo rc=!errorlevel!\"", out, sizeof(out), 20000) && strstr(out, "rc=16"))
        pass("sys.console", "findstr, choice and robocopy answer as in Windows");
    else fail("sys.console", "output: '%.60s'", out);
    if (run_capture("cscript.exe //nologo //e:jscript nul", out, sizeof(out), 20000)) info("sys.cscript", "starts");
}

static void test_files(void)
{
    WCHAR tmp[MAX_PATH], dir[MAX_PATH], a[MAX_PATH], b[1024];
    HANDLE h, h2;
    DWORD n;
    unsigned i;

    GetTempPathW(MAX_PATH, tmp);
    swprintf(dir, MAX_PATH, L"%sfavor-selftest-%lu", tmp, GetCurrentProcessId());
    if (!CreateDirectoryW(dir, NULL)) { fail("fs.temp", "cannot create %s (%lu)", narrow(dir), GetLastError()); return; }

    swprintf(a, MAX_PATH, L"%s\\MixedCase.TXT", dir);
    h = CreateFileW(a, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL);
    WriteFile(h, "x", 1, &n, NULL);
    CloseHandle(h);
    swprintf(b, 1024, L"%s\\mixedcase.txt", dir);
    if (GetFileAttributesW(b) != INVALID_FILE_ATTRIBUTES) pass("fs.case", "names are case-insensitive");
    else fail("fs.case", "file created as MixedCase.TXT is not found as mixedcase.txt");

    /* Sharing: a second open without FILE_SHARE_READ on an exclusively opened file must fail. */
    h = CreateFileW(a, GENERIC_READ, 0, NULL, OPEN_EXISTING, 0, NULL);
    h2 = CreateFileW(a, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (h != INVALID_HANDLE_VALUE && h2 == INVALID_HANDLE_VALUE && GetLastError() == ERROR_SHARING_VIOLATION)
        pass("fs.sharing", "sharing violations are enforced");
    else fail("fs.sharing", "second open of an exclusively opened file did not fail with a sharing violation");
    if (h2 != INVALID_HANDLE_VALUE) CloseHandle(h2);
    CloseHandle(h);

    /* Delete on close. */
    h = CreateFileW(a, GENERIC_READ | DELETE, FILE_SHARE_READ | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, FILE_FLAG_DELETE_ON_CLOSE, NULL);
    CloseHandle(h);
    if (GetFileAttributesW(a) == INVALID_FILE_ATTRIBUTES) pass("fs.delete-on-close", "ok");
    else { fail("fs.delete-on-close", "file still exists"); DeleteFileW(a); }

    /* Long path (over MAX_PATH) with the \\?\ prefix. */
    swprintf(b, 1024, L"\\\\?\\%s", dir);
    for (i = 0; i < 6; i++)
    {
        wcscat(b, L"\\long-directory-name-0123456789-0123456789-0123456789");
        if (!CreateDirectoryW(b, NULL)) break;
    }
    if (i == 6 && wcslen(b) > 300) pass("fs.long-path", "%u characters", (unsigned)wcslen(b));
    else fail("fs.long-path", "failed at depth %u (%lu)", i, GetLastError());
    for (; i > 0; i--) { RemoveDirectoryW(b); *wcsrchr(b, L'\\') = 0; }

    /* Directory change notifications. */
    h = FindFirstChangeNotificationW(dir, FALSE, FILE_NOTIFY_CHANGE_FILE_NAME);
    swprintf(a, MAX_PATH, L"%s\\notify.tmp", dir);
    h2 = CreateFileW(a, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_FLAG_DELETE_ON_CLOSE, NULL);
    if (h != INVALID_HANDLE_VALUE && WaitForSingleObject(h, 3000) == WAIT_OBJECT_0) pass("fs.notify", "directory change notification arrives");
    else fail("fs.notify", "no change notification within 3 s");
    CloseHandle(h2);
    if (h != INVALID_HANDLE_VALUE) FindCloseChangeNotification(h);
    RemoveDirectoryW(dir);

    {
        static const int folders[] = { CSIDL_PERSONAL, CSIDL_DESKTOPDIRECTORY, CSIDL_APPDATA, CSIDL_LOCAL_APPDATA,
                                       CSIDL_MYPICTURES, CSIDL_MYMUSIC, CSIDL_MYVIDEO, CSIDL_COMMON_APPDATA, CSIDL_PROGRAM_FILES };
        unsigned ok = 0;
        for (i = 0; i < 9; i++)
            if (SUCCEEDED(SHGetFolderPathW(NULL, folders[i], NULL, 0, a)) && GetFileAttributesW(a) != INVALID_FILE_ATTRIBUTES) ok++;
        if (ok == 9) pass("fs.known-folders", "Documents, Desktop, AppData, Pictures, Music, Videos exist");
        else fail("fs.known-folders", "%u of 9 known folders exist", ok);
    }
}

static void test_memory_and_timing(void)
{
    SYSTEM_INFO si;
    MEMORYSTATUSEX ms = { sizeof(ms) };
    LARGE_INTEGER freq, t0, t1;
    void *p;
    ULONG_PTR count = 16;
    void *addrs[16];
    DWORD gran;
    double ms_slept;

    GetNativeSystemInfo(&si);
    GlobalMemoryStatusEx(&ms);
    info("sys.hardware", "%lu logical processors, %llu MiB RAM, page %lu", si.dwNumberOfProcessors,
         (unsigned long long)(ms.ullTotalPhys >> 20), si.dwPageSize);

    p = VirtualAlloc(NULL, 1 << 20, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
    if (p)
    {
        ((char *)p)[0x3000] = 1;
        if (!GetWriteWatch(0, p, 1 << 20, addrs, &count, &gran) && count == 1 && addrs[0] == (char *)p + 0x3000)
            pass("mem.write-watch", "ok");
        else fail("mem.write-watch", "GetWriteWatch gave %lu pages", (unsigned long)count);
        VirtualFree(p, 0, MEM_RELEASE);
    }
    else fail("mem.write-watch", "VirtualAlloc(MEM_WRITE_WATCH) failed (%lu)", GetLastError());

#ifdef _WIN64
    p = VirtualAlloc(NULL, (SIZE_T)8 << 30, MEM_RESERVE, PAGE_NOACCESS);
    if (p) { pass("mem.reserve", "8 GiB reservation ok"); VirtualFree(p, 0, MEM_RELEASE); }
    else fail("mem.reserve", "8 GiB reservation failed (%lu)", GetLastError());
#else
    p = VirtualAlloc(NULL, 0x60000000, MEM_RESERVE, PAGE_NOACCESS);
    if (p) { pass("mem.reserve", "1.5 GiB reservation ok (32-bit)"); VirtualFree(p, 0, MEM_RELEASE); }
    else info("mem.reserve", "1.5 GiB reservation failed in a 32-bit process (%lu)", GetLastError());
#endif

    QueryPerformanceFrequency(&freq);
    timeBeginPeriod(1);
    QueryPerformanceCounter(&t0);
    Sleep(1); Sleep(1); Sleep(1); Sleep(1); Sleep(1);
    QueryPerformanceCounter(&t1);
    timeEndPeriod(1);
    ms_slept = (t1.QuadPart - t0.QuadPart) * 1000.0 / freq.QuadPart / 5;
    if (ms_slept < 2.5) pass("time.sleep", "Sleep(1) takes %.2f ms", ms_slept);
    else fail("time.sleep", "Sleep(1) takes %.2f ms: frame pacing of games suffers", ms_slept);
}

static int CALLBACK font_cb(const LOGFONTW *lf, const TEXTMETRICW *tm, DWORD type, LPARAM lp)
{ *(int *)lp = 1; return 0; }

static BOOL font_installed(HDC dc, const WCHAR *face, BOOL *substituted)
{
    LOGFONTW lf = {0};
    WCHAR real[LF_FACESIZE] = L"";
    HFONT font, old;
    int found = 0;

    lstrcpynW(lf.lfFaceName, face, LF_FACESIZE);
    lf.lfCharSet = DEFAULT_CHARSET;
    EnumFontFamiliesExW(dc, &lf, font_cb, (LPARAM)&found, 0);
    lf.lfHeight = -16;
    font = CreateFontIndirectW(&lf);
    old = SelectObject(dc, font);
    GetTextFaceW(dc, LF_FACESIZE, real);
    SelectObject(dc, old);
    DeleteObject(font);
    *substituted = !found && lstrcmpiW(real, face);
    return found;
}

static BOOL glyph_present(HDC dc, const WCHAR *face, WCHAR ch)
{
    LOGFONTW lf = {0};
    HFONT font, old;
    WORD idx = 0xffff;
    lstrcpynW(lf.lfFaceName, face, LF_FACESIZE);
    lf.lfHeight = -16;
    lf.lfCharSet = DEFAULT_CHARSET;
    font = CreateFontIndirectW(&lf);
    old = SelectObject(dc, font);
    GetGlyphIndicesW(dc, &ch, 1, &idx, GGI_MARK_NONEXISTING_GLYPHS);
    SelectObject(dc, old);
    DeleteObject(font);
    return idx != 0xffff;
}

static void test_fonts(void)
{
    static const WCHAR *faces[] = { L"Arial", L"Times New Roman", L"Courier New", L"Tahoma", L"Verdana", L"Segoe UI",
        L"Segoe UI Symbol", L"Segoe UI Emoji", L"Segoe MDL2 Assets", L"Calibri", L"Cambria", L"Consolas", L"Georgia",
        L"Trebuchet MS", L"Impact", L"Comic Sans MS", L"Lucida Console", L"Microsoft Sans Serif", L"MS Shell Dlg 2",
        L"Marlett", L"Symbol", L"Webdings", L"Wingdings", L"SimSun", L"Microsoft YaHei", L"MS Gothic", L"Meiryo",
        L"Yu Gothic", L"Malgun Gothic", L"Microsoft JhengHei" };
    static const struct { const char *name; WCHAR ch; } scripts[] = {
        { "cyrillic", 0x0416 }, { "greek", 0x03A9 }, { "chinese", 0x4E2D }, { "japanese", 0x3042 }, { "korean", 0xD55C },
        { "arabic", 0x0639 }, { "hebrew", 0x05D0 }, { "thai", 0x0E01 }, { "devanagari", 0x0915 } };
    HDC dc = CreateCompatibleDC(NULL);
    char miss[1024] = "", nogl[256] = "";
    unsigned i, n = 0;
    IDWriteFactory *dw = NULL;

    for (i = 0; i < sizeof(faces) / sizeof(faces[0]); i++)
    {
        BOOL subst;
        if (font_installed(dc, faces[i], &subst)) n++;
        else { strcat(miss, narrow(faces[i])); strcat(miss, ", "); }
    }
    if (!*miss) pass("font.faces", "all %u standard Windows faces resolve", n);
    else fail("font.faces", "%u of %u; missing: %s", n, (unsigned)(sizeof(faces) / sizeof(faces[0])), miss);

    /* What a dialog (Tahoma/Segoe UI through font linking) can actually draw. */
    for (i = 0; i < sizeof(scripts) / sizeof(scripts[0]); i++)
        if (!glyph_present(dc, L"Segoe UI", scripts[i].ch) && !glyph_present(dc, L"Tahoma", scripts[i].ch)
            && !glyph_present(dc, L"MS Shell Dlg", scripts[i].ch))
        { strcat(nogl, scripts[i].name); strcat(nogl, " "); }
    if (!*nogl) pass("font.scripts", "UI font draws Cyrillic, Greek, CJK, Arabic, Hebrew, Thai, Devanagari");
    else info("font.scripts", "no glyph in the UI face itself for: %s(font linking may still draw them)", nogl);
    DeleteDC(dc);

    if (SUCCEEDED(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, &IID_IDWriteFactory, (IUnknown **)&dw)))
    {
        IDWriteFontCollection *coll = NULL;
        if (SUCCEEDED(IDWriteFactory_GetSystemFontCollection(dw, &coll, FALSE)))
        {
            pass("font.dwrite", "%u font families", IDWriteFontCollection_GetFontFamilyCount(coll));
            IDWriteFontCollection_Release(coll);
        }
        else fail("font.dwrite", "no system font collection");
        IDWriteFactory_Release(dw);
    }
    else fail("font.dwrite", "DWriteCreateFactory failed");
}

static void test_runtimes(void)
{
    static const struct { const char *name, *dll; } libs[] = {
        { "VC++ 2015-2022", "vcruntime140.dll" }, { "VC++ 2015-2022 (msvcp)", "msvcp140.dll" },
#ifdef _WIN64
        { "VC++ 2019 (vcruntime140_1)", "vcruntime140_1.dll" },
#endif
        { "VC++ 2013", "msvcr120.dll" }, { "VC++ 2012", "msvcr110.dll" }, { "VC++ 2010", "msvcr100.dll" },
        { "VC++ 2008", "msvcr90.dll" }, { "VC++ 2005", "msvcr80.dll" }, { "UCRT", "ucrtbase.dll" },
        { ".NET (mscoree)", "mscoree.dll" }, { "d3dx9_43", "d3dx9_43.dll" }, { "d3dcompiler_47", "d3dcompiler_47.dll" },
        { "d3dcompiler_43", "d3dcompiler_43.dll" }, { "d3dx11_43", "d3dx11_43.dll" }, { "OpenAL", "openal32.dll" },
        { "MSXML6", "msxml6.dll" }, { "MSXML3", "msxml3.dll" }, { "GDI+", "gdiplus.dll" }, { "WebView (mshtml)", "mshtml.dll" },
        { "WinRT (combase)", "combase.dll" }, { "DirectPlay", "dplayx.dll" }, { "DirectMusic", "dmusic.dll" },
        { "WIC", "windowscodecs.dll" }, { "DirectML", "directml.dll" }, { "WinML/ONNX", "onnxruntime.dll" },
        { "NVAPI", sizeof(void *) == 8 ? "nvapi64.dll" : "nvapi.dll" }, { "AMD AGS", "amd_ags_x64.dll" },
        { "Steam API helper (not expected)", "steam_api64.dll" } };
    char miss[512] = "";
    unsigned i, n = 0, total = sizeof(libs) / sizeof(libs[0]) - 1;

    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);
    for (i = 0; i < total; i++)
    {
        HMODULE m = LoadLibraryExA(libs[i].dll, NULL, LOAD_LIBRARY_AS_DATAFILE);
        if (m) { n++; FreeLibrary(m); }
        else { strcat(miss, libs[i].name); strcat(miss, ", "); }
    }
    if (!*miss) pass("rt.libraries", "all %u runtime libraries present", n);
    else info("rt.libraries", "%u of %u present; absent (installed on demand or missing): %s", n, total, miss);
}

static void test_registry_and_version(void)
{
    OSVERSIONINFOEXW vi = { sizeof(vi) };
    LONG (WINAPI *rtl_get_version)(void *) = (void *)GetProcAddress(GetModuleHandleA("ntdll.dll"), "RtlGetVersion");
    HKEY key;
    DWORD val = 0x12345678, out = 0, size = sizeof(out);
    WCHAR locale[32] = L"", tz[64] = L"";
    DYNAMIC_TIME_ZONE_INFORMATION dtz;

    rtl_get_version(&vi);
    GetUserDefaultLocaleName(locale, 32);
    if (GetDynamicTimeZoneInformation(&dtz) != TIME_ZONE_ID_INVALID) lstrcpynW(tz, dtz.TimeZoneKeyName, 64);
    info("sys.version", "Windows %lu.%lu build %lu, locale %s, time zone %s, ACP %u", vi.dwMajorVersion, vi.dwMinorVersion,
         vi.dwBuildNumber, narrow(locale), narrow(tz), GetACP());
    if (!RegCreateKeyExA(HKEY_CURRENT_USER, "Software\\FavorOS\\Selftest", 0, NULL, 0, KEY_ALL_ACCESS, NULL, &key, NULL))
    {
        RegSetValueExA(key, "probe", 0, REG_DWORD, (BYTE *)&val, sizeof(val));
        RegQueryValueExA(key, "probe", NULL, NULL, (BYTE *)&out, &size);
        RegCloseKey(key);
        RegDeleteKeyA(HKEY_CURRENT_USER, "Software\\FavorOS\\Selftest");
        if (out == val) pass("sys.registry", "write and read back ok");
        else fail("sys.registry", "read back %#lx", out);
    }
    else fail("sys.registry", "cannot create a key under HKCU");
    if (*tz) pass("sys.timezone", "%s", narrow(tz));
    else fail("sys.timezone", "no time zone key name");
}

/* --only gfx runs a group, --only gfx.d3d12 one check of it. */
static BOOL want(const char *group)
{
    size_t n = strlen(group);
    return !only || !strncmp(group, only, strlen(only)) || (!strncmp(only, group, n) && only[n] == '.');
}
static BOOL sub(const char *name)
{
    const char *dot = only ? strchr(only, '.') : NULL;
    return !dot || !strcmp(dot + 1, name);
}

int wmain(int argc, WCHAR **argv)
{
    const WCHAR *host = NULL;
    static char only_buf[32];
    int i;

    for (i = 1; i < argc; i++)
    {
        if (!wcscmp(argv[i], L"--host") && i + 1 < argc) host = argv[++i];
        else if (!wcscmp(argv[i], L"--only") && i + 1 < argc) { lstrcpynA(only_buf, narrow(argv[++i]), sizeof(only_buf)); only = only_buf; }
    }
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    CoInitializeSecurity(NULL, -1, NULL, NULL, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE, NULL, EOAC_NONE, NULL);
    printf("INFO selftest: %u-bit\n", (unsigned)sizeof(void *) * 8);

    if (want("sys")) { test_registry_and_version(); test_crypto(); test_wmi(); test_tools(); }
    if (want("mem") || want("time")) test_memory_and_timing();
    if (want("fs")) test_files();
    if (want("font")) test_fonts();
    if (want("rt")) test_runtimes();
    if (want("gfx"))
    {
        if (sub("dxgi")) test_dxgi();
        if (sub("d3d9")) test_d3d9();
        if (sub("d3d11")) test_d3d11();
        if (sub("d3d12")) test_d3d12();
        if (sub("vulkan")) test_vulkan();
        if (sub("opengl")) test_opengl();
    }
    if (want("snd")) { test_wasapi(); test_dsound(); test_xaudio2(); }
    if (want("in")) test_input();
    if (want("media")) test_media();
    if (want("net")) test_network(host);

    printf("INFO selftest.result: %d passed, %d failed\n", passes, fails);
    fflush(stdout);
    /* Some graphics libraries keep threads alive: leave without waiting for them. */
    TerminateProcess(GetCurrentProcess(), fails);
    return fails;
}
