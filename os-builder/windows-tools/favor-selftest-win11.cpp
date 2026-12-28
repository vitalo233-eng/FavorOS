/*
 * favor-selftest-win11.exe - does the system behave like Windows 11?
 *
 * Same output as favor-selftest.exe: "PASS|FAIL|INFO <group>.<name>: details". The program also runs
 * on real Windows, whose output is the reference: nothing in it names the user, the computer or
 * their files. Build: x86_64-w64-mingw32-g++ -municode -O2 -static (see selftest-build.sh).
 * Argument: only the groups starting with it.
 */
#define _WIN32_WINNT 0x0A00
#define NTDDI_VERSION 0x0A00000C
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <windows.h>
#include <winioctl.h>
#include <initguid.h>
#include <winternl.h>
#include <shlobj.h>
#include <shobjidl.h>
#include <shellapi.h>
#include <shlwapi.h>
#include <objbase.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <mferror.h>
#include <wincodec.h>
#include <winspool.h>
#include <taskschd.h>
#include <netfw.h>
#include <bits.h>
#include <sapi.h>
#include <spellcheck.h>
#include <uiautomation.h>
#include <wbemidl.h>
#include <dwmapi.h>
#include <roapi.h>
#include <winstring.h>
#include <winevt.h>
#include <stdio.h>
#include <string>
#include <functional>

static int passes, fails;
static const char *only;

static void line(const char *status, const char *name, const char *fmt, va_list ap)
{
    char buf[1024];
    vsnprintf(buf, sizeof(buf), fmt, ap);
    printf("%s %s: %s\n", status, name, buf);
    fflush(stdout);
}
static void check(bool ok, const char *name, const char *fmt, ...)
{ va_list ap; va_start(ap, fmt); line(ok ? "PASS" : "FAIL", name, fmt, ap); va_end(ap); ok ? passes++ : fails++; }
static void info(const char *name, const char *fmt, ...)
{ va_list ap; va_start(ap, fmt); line("INFO", name, fmt, ap); va_end(ap); }

static std::string u8(const WCHAR *w)
{
    char b[600] = "";
    if (w) WideCharToMultiByte(CP_UTF8, 0, w, -1, b, sizeof(b) - 1, NULL, NULL);
    return b;
}
template <class T> struct Com
{
    T *p = nullptr;
    ~Com() { if (p) p->Release(); }
    T **operator&() { return &p; }
    T *operator->() { return p; }
    operator T *() { return p; }
};
static std::wstring temp_dir()
{
    static std::wstring d;
    if (d.empty())
    {
        WCHAR t[MAX_PATH];
        GetTempPathW(MAX_PATH, t);
        d = std::wstring(t) + L"favor-win11-" + std::to_wstring(GetCurrentProcessId());
        CreateDirectoryW(d.c_str(), NULL);
    }
    return d;
}
template <class F> static F proc(const char *dll, const char *name)
{
    HMODULE m = LoadLibraryA(dll);
    return m ? (F)(void *)GetProcAddress(m, name) : (F) nullptr;
}
static std::string reg_text(HKEY root, const WCHAR *key, const WCHAR *value)
{
    WCHAR b[256] = L"";
    DWORD n = sizeof(b), type = 0;
    if (RegGetValueW(root, key, value, RRF_RT_ANY, &type, b, &n)) return "(absent)";
    if (type == REG_DWORD) return std::to_string(*(DWORD *)b);
    return u8(b);
}
static bool run(std::wstring cmd, std::string *out, DWORD ms)
{
    SECURITY_ATTRIBUTES sa = { sizeof(sa), NULL, TRUE };
    STARTUPINFOW si = { sizeof(si) };
    PROCESS_INFORMATION pi;
    HANDLE rd, wr;
    if (!CreatePipe(&rd, &wr, &sa, 1 << 16)) return false;
    SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdOutput = si.hStdError = wr;
    if (!CreateProcessW(NULL, &cmd[0], NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi))
    { CloseHandle(rd); CloseHandle(wr); return false; }
    CloseHandle(wr);
    bool done = WaitForSingleObject(pi.hProcess, ms) == WAIT_OBJECT_0;
    if (!done) TerminateProcess(pi.hProcess, 1);
    DWORD got; char b[512];
    while (PeekNamedPipe(rd, NULL, 0, NULL, &got, NULL) && got && ReadFile(rd, b, sizeof(b), &got, NULL) && got) out->append(b, got);
    CloseHandle(rd); CloseHandle(pi.hProcess); CloseHandle(pi.hThread);
    return done;
}

/* ------------------------------------------------------- which Windows do programs see */
static void test_version()
{
    const WCHAR *cv = L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    RTL_OSVERSIONINFOW r = { sizeof(r) };
    if (auto f = proc<LONG(WINAPI *)(RTL_OSVERSIONINFOW *)>("ntdll.dll", "RtlGetVersion")) f(&r);
    DWORD shared = *(volatile DWORD *)0x7ffe0260 & 0xffff;
    DWORD vmajor = *(volatile DWORD *)0x7ffe026c;
    std::string reg = reg_text(HKEY_LOCAL_MACHINE, cv, L"CurrentBuild");
    std::string regn = reg_text(HKEY_LOCAL_MACHINE, cv, L"CurrentBuildNumber");
    DWORD file = 0, h;
    WCHAR k[MAX_PATH]; GetSystemDirectoryW(k, MAX_PATH); wcscat(k, L"\\ntdll.dll");
    if (DWORD n = GetFileVersionInfoSizeW(k, &h))
    {
        std::string b(n, 0); VS_FIXEDFILEINFO *fi; UINT l;
        if (GetFileVersionInfoW(k, 0, n, &b[0]) && VerQueryValueW(&b[0], L"\\", (void **)&fi, &l)) file = fi->dwFileVersionLS >> 16;
    }
    std::string ver; run(L"cmd.exe /c ver", &ver, 20000);
    while (!ver.empty() && strchr("\r\n ", ver.back())) ver.pop_back();
    if (size_t p = ver.find_first_not_of("\r\n")) ver.erase(0, p);
    info("ver.api", "RtlGetVersion %lu.%lu.%lu, shared data %lu (major %lu), ntdll.dll file build %lu", r.dwMajorVersion, r.dwMinorVersion, r.dwBuildNumber, shared, vmajor, file);
    info("ver.registry", "ProductName '%s', CurrentBuild %s, DisplayVersion %s, UBR %s, EditionID %s, InstallationType %s, BuildLabEx %s",
         reg_text(HKEY_LOCAL_MACHINE, cv, L"ProductName").c_str(), reg.c_str(), reg_text(HKEY_LOCAL_MACHINE, cv, L"DisplayVersion").c_str(),
         reg_text(HKEY_LOCAL_MACHINE, cv, L"UBR").c_str(), reg_text(HKEY_LOCAL_MACHINE, cv, L"EditionID").c_str(),
         reg_text(HKEY_LOCAL_MACHINE, cv, L"InstallationType").c_str(), reg_text(HKEY_LOCAL_MACHINE, cv, L"BuildLabEx").substr(0, 24).c_str());
    info("ver.cmd", "%s", ver.c_str());
    check(r.dwBuildNumber >= 22000, "ver.windows11", "build %lu (Windows 11 starts at 22000)", r.dwBuildNumber);
    std::string b = std::to_string(r.dwBuildNumber);
    // 25H2 is 24H2 with a switch turned on: the system says 26200, its files stay 26100
    bool same_file = file == r.dwBuildNumber || (r.dwBuildNumber == 26200 && file == 26100);
    check(reg == b && regn == b && shared == r.dwBuildNumber && same_file && ver.find(b) != std::string::npos,
          "ver.consistent", "api %s, registry %s/%s, shared data %lu, file %lu, cmd %s", b.c_str(), reg.c_str(), regn.c_str(), shared, file, ver.find(b) != std::string::npos ? "same" : "differs");
    OSVERSIONINFOEXW x = { sizeof(x) }; x.dwBuildNumber = 22000;
    info("ver.verifyversioninfo", "build >= 22000: %d", VerifyVersionInfoW(&x, VER_BUILDNUMBER, VerSetConditionMask(0, VER_BUILDNUMBER, VER_GREATER_EQUAL)));
    Com<IWbemLocator> loc; Com<IWbemServices> svc; Com<IEnumWbemClassObject> en; Com<IWbemClassObject> o; ULONG got = 0;
    std::string wmi = "(no answer)";
    BSTR ns = SysAllocString(L"ROOT\\CIMV2"), wql = SysAllocString(L"WQL"), q = SysAllocString(L"SELECT Caption, BuildNumber FROM Win32_OperatingSystem");
    if (SUCCEEDED(CoCreateInstance(CLSID_WbemLocator, NULL, CLSCTX_INPROC_SERVER, IID_IWbemLocator, (void **)&loc))
        && SUCCEEDED(loc->ConnectServer(ns, NULL, NULL, NULL, 0, NULL, NULL, &svc)) && SUCCEEDED(svc->ExecQuery(wql, q, WBEM_FLAG_FORWARD_ONLY, NULL, &en))
        && en->Next(10000, 1, &o, &got) == S_OK && got)
    {
        VARIANT a, c; VariantInit(&a); VariantInit(&c);
        o->Get(L"Caption", 0, &a, NULL, NULL); o->Get(L"BuildNumber", 0, &c, NULL, NULL);
        wmi = u8(V_VT(&a) == VT_BSTR ? V_BSTR(&a) : L"?") + " " + u8(V_VT(&c) == VT_BSTR ? V_BSTR(&c) : L"?");
        VariantClear(&a); VariantClear(&c);
    }
    check(wmi.find(b) != std::string::npos, "ver.wmi", "Win32_OperatingSystem: %s", wmi.c_str());
}

/* ------------------------------------------------------- newer Win32 functions */
static void test_functions()
{
    static const struct { const char *dll, *name; } f[] = {
        { "kernelbase.dll", "VirtualAlloc2" }, { "kernelbase.dll", "MapViewOfFile3" }, { "kernel32.dll", "CreatePseudoConsole" },
        { "kernel32.dll", "SetThreadDescription" }, { "kernel32.dll", "GetTempPath2W" }, { "kernel32.dll", "GetMachineTypeAttributes" },
        { "kernel32.dll", "SetThreadpoolTimerEx" }, { "kernel32.dll", "SetThreadpoolWaitEx" }, { "kernel32.dll", "CreateFile2" },
        { "kernel32.dll", "GetSystemCpuSetInformation" }, { "kernel32.dll", "SetThreadSelectedCpuSets" }, { "kernel32.dll", "SetThreadSelectedCpuSetMasks" },
        { "kernel32.dll", "GetFileInformationByName" }, { "kernel32.dll", "CopyFile2" }, { "kernel32.dll", "IsWow64Process2" },
        { "kernelbase.dll", "CreateIoRing" }, { "kernelbase.dll", "QueryIoRingCapabilities" }, { "kernelbase.dll", "BuildIoRingReadFile" },
        { "kernelbase.dll", "ReleasePseudoConsole" }, { "kernelbase.dll", "OpenProcessToken" }, { "kernelbase.dll", "DeriveCapabilitySidsFromName" },
        { "ntdll.dll", "NtCreateWaitCompletionPacket" }, { "ntdll.dll", "NtAssociateWaitCompletionPacket" }, { "ntdll.dll", "RtlWaitOnAddress" },
        { "ntdll.dll", "RtlSubscribeWnfStateChangeNotification" }, { "ntdll.dll", "NtQueryWnfStateData" }, { "ntdll.dll", "NtAlpcCreatePort" },
        { "user32.dll", "SetProcessDpiAwarenessContext" }, { "user32.dll", "GetPointerDevices" }, { "user32.dll", "GetPointerInputTransform" },
        { "user32.dll", "CreateSyntheticPointerDevice" }, { "user32.dll", "SetDisplayConfig" }, { "user32.dll", "SetAdditionalForegroundBoostProcesses" },
        { "combase.dll", "RoTransformError" }, { "combase.dll", "RoRevokeActivationFactories" }, { "combase.dll", "RoOriginateLanguageException" },
        { "combase.dll", "GetRestrictedErrorInfo" }, { "dcomp.dll", "DCompositionCreateDevice3" }, { "dcomp.dll", "DCompositionCreateSurfaceHandle" },
        { "d3d11.dll", "CreateDirect3D11DeviceFromDXGIDevice" }, { "d3d11.dll", "CreateDirect3D11SurfaceFromDXGISurface" },
        { "userenv.dll", "CreateAppContainerProfile" }, { "userenv.dll", "DeriveAppContainerSidFromAppContainerName" },
        { "powrprof.dll", "PowerRegisterForEffectivePowerModeNotifications" }, { "mfplat.dll", "MFCreateMediaBufferWrapper" },
        { "wlanapi.dll", "WlanGetAvailableNetworkList" }, { "virtdisk.dll", "AttachVirtualDisk" }, { "cldapi.dll", "CfRegisterSyncRoot" },
        { "projectedfslib.dll", "PrjStartVirtualizing" }, { "winhvplatform.dll", "WHvCreatePartition" }, { "computecore.dll", "HcsCreateComputeSystem" },
        { "directml.dll", "DMLCreateDevice1" }, { "windows.ai.machinelearning.dll", "WinMLCreateRuntime" }, { "icu.dll", "ubrk_open" },
        { "winhttp.dll", "WinHttpWebSocketCompleteUpgrade" }, { "ws2_32.dll", "ProcessSocketNotifications" }, { "bcrypt.dll", "BCryptEncapsulate" },
        { "fwpuclnt.dll", "FwpmFilterAdd0" }, { "ncrypt.dll", "NCryptCreateClaim" }, { "tbs.dll", "Tbsi_Context_Create" },
        { "wevtapi.dll", "EvtOpenPublisherMetadata" }, { "dxcore.dll", "DXCoreCreateAdapterFactory" }, { "mscoree.dll", "CLRCreateInstance" } };
    std::string miss; unsigned n = 0;
    for (auto &x : f)
        if (HMODULE m = LoadLibraryA(x.dll); m && GetProcAddress(m, x.name)) n++;
        else { miss += x.name; miss += m ? " " : "(no library) "; }
    check(miss.empty(), "api.present", "%u of %u; missing: %s", n, (unsigned)ARRAYSIZE(f), miss.empty() ? "none" : miss.c_str());
}

struct Dummy : IUnknown
{
    LONG refs = 1;
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID r, void **o) override
    { if (r == IID_IUnknown) { *o = this; AddRef(); return S_OK; } *o = nullptr; return E_NOINTERFACE; }
    ULONG STDMETHODCALLTYPE AddRef() override { return InterlockedIncrement(&refs); }
    ULONG STDMETHODCALLTYPE Release() override { return InterlockedDecrement(&refs); }
};
static HRESULT WINAPI fake_factory(HSTRING, IActivationFactory **f) { *f = nullptr; return 0x80041234; }
static void CALLBACK wait_done(PTP_CALLBACK_INSTANCE, void *e, PTP_WAIT, TP_WAIT_RESULT) { SetEvent((HANDLE)e); }
static LONG mode_told = -1;
static void WINAPI mode_changed(int mode, void *e) { mode_told = mode; SetEvent((HANDLE)e); }

// Functions of Windows 8.1..11 by what they do, not only by their presence.
static void test_function_results()
{
    // the numbers of this package are the same on every Windows
    auto derive = proc<HRESULT (WINAPI *)(PCWSTR, PSID *)>("userenv.dll", "DeriveAppContainerSidFromAppContainerName");
    PSID sid = nullptr; LPWSTR str = nullptr; HRESULT hr = derive ? derive(L"Microsoft.WindowsCalculator_8wekyb3d8bbwe", &sid) : E_NOTIMPL;
    if (SUCCEEDED(hr)) { auto conv = proc<BOOL (WINAPI *)(PSID, LPWSTR *)>("advapi32.dll", "ConvertSidToStringSidW"); conv(sid, &str); }
    std::string s = u8(str);
    check(s == "S-1-15-2-466767348-3739614953-2700836392-1801644223-4227750657-1087833535-2488631167", "func.appcontainer-sid", "0x%08lx %s", hr, s.c_str());

    auto family = proc<LONG (WINAPI *)(PCWSTR, UINT32 *, PWSTR)>("kernel32.dll", "PackageFamilyNameFromFullName");
    auto verify = proc<LONG (WINAPI *)(PCWSTR)>("kernelbase.dll", "VerifyPackageFullName");
    WCHAR fam[128] = L""; UINT32 len = 0;
    LONG r0 = family ? family(L"Contoso.App_1.2.3.4_x64__8wekyb3d8bbwe", &len, nullptr) : -1; UINT32 need = len; len = 128;
    LONG r1 = family ? family(L"Contoso.App_1.2.3.4_x64__8wekyb3d8bbwe", &len, fam) : -1;
    LONG v0 = verify ? verify(L"Contoso.App_1.2.3.4_x64__8wekyb3d8bbwe") : -1, v1 = verify ? verify(L"Contoso.App_1.2.3_x64__8wekyb3d8bbwe") : -1;
    check(r0 == ERROR_INSUFFICIENT_BUFFER && need == 26 && !r1 && !wcscmp(fam, L"Contoso.App_8wekyb3d8bbwe") && !v0 && v1 == ERROR_INVALID_PARAMETER,
          "func.package-names", "size %ld/%u, family %ld '%s', verify %ld/%ld", r0, need, r1, u8(fam).c_str(), v0, v1);

    // an error of the Windows Runtime carries its text to the one who asks
    auto originate = proc<BOOL (WINAPI *)(HRESULT, UINT, PCWSTR)>("combase.dll", "RoOriginateErrorW");
    auto transform = proc<BOOL (WINAPI *)(HRESULT, HRESULT, UINT, PCWSTR)>("combase.dll", "RoTransformErrorW");
    auto getinfo = proc<HRESULT (WINAPI *)(IUnknown **)>("combase.dll", "GetRestrictedErrorInfo");
    BOOL o1 = originate && originate(E_ACCESSDENIED, 0, L"no way in"), o2 = originate && originate(S_OK, 0, L"fine");
    BSTR text = nullptr; Com<IErrorInfo> ei; HRESULT g = E_NOTIMPL, again = E_NOTIMPL; Com<IUnknown> re, none;
    if (getinfo) { g = getinfo(&re); again = getinfo(&none); }
    // IRestrictedErrorInfo::GetErrorDetails
    HRESULT code = 0; BSTR d1 = nullptr, d2 = nullptr, cap = nullptr;
    if (g == S_OK && re.p)
        (*(HRESULT (STDMETHODCALLTYPE ***)(IUnknown *, BSTR *, HRESULT *, BSTR *, BSTR *))re.p)[3](re.p, &d1, &code, &d2, &cap);
    check(o1 && !o2 && g == S_OK && again == S_FALSE && code == E_ACCESSDENIED && d2 && !wcscmp(d2, L"no way in"),
          "func.winrt-error", "originate %d/%d, info 0x%08lx then 0x%08lx, code 0x%08lx, text '%s'", o1, o2, g, again, code, u8(d2).c_str());
    BOOL t1 = transform && transform(E_FAIL, E_FAIL, 0, L"x"), t2 = transform && transform(E_FAIL, E_INVALIDARG, 0, L"x");
    check(transform && !t1 && t2, "func.winrt-transform", "same code %d, another code %d", t1, t2);
    SetErrorInfo(0, nullptr);

    auto reg = proc<HRESULT (WINAPI *)(HSTRING *, HRESULT (WINAPI **)(HSTRING, IActivationFactory **), UINT32, void **)>("combase.dll", "RoRegisterActivationFactories");
    auto revoke = proc<void (WINAPI *)(void *)>("combase.dll", "RoRevokeActivationFactories");
    void *cookie = nullptr; HRESULT rr = reg ? reg(nullptr, nullptr, 0, &cookie) : E_NOTIMPL;
    check(revoke && rr == E_INVALIDARG && !cookie, "func.winrt-factories", "empty list 0x%08lx, revoke %s", rr, revoke ? "present" : "absent");

    // the standard marshaler inside another object
    auto getstd = proc<HRESULT (WINAPI *)(IUnknown *, DWORD, IUnknown **)>("ole32.dll", "CoGetStdMarshalEx");
    Dummy outer; Com<IUnknown> inner; void *m = nullptr; HRESULT sm = getstd ? getstd(&outer, 1, &inner) : E_NOTIMPL, qi = E_FAIL; CLSID clsid = {};
    if (inner.p && SUCCEEDED(qi = inner->QueryInterface(IID_IMarshal, &m)))
    { ((IMarshal *)m)->GetUnmarshalClass(IID_IUnknown, &outer, MSHCTX_INPROC, nullptr, MSHLFLAGS_NORMAL, &clsid); ((IMarshal *)m)->Release(); }
    check(sm == S_OK && qi == S_OK && clsid.Data1 == 0x17, "func.std-marshal", "0x%08lx, IMarshal 0x%08lx, class %08lx", sm, qi, clsid.Data1);

    auto setwait = proc<BOOL (WINAPI *)(PTP_WAIT, HANDLE, PFILETIME, void *)>("kernel32.dll", "SetThreadpoolWaitEx");
    HANDLE sig = CreateEventW(0, 0, 0, 0), done = CreateEventW(0, 0, 0, 0); PTP_WAIT w = CreateThreadpoolWait(wait_done, done, nullptr);
    BOOL w1 = setwait ? setwait(w, sig, nullptr, nullptr) : -1, w2 = setwait ? setwait(w, sig, nullptr, nullptr) : -1;
    SetEvent(sig); DWORD ran = WaitForSingleObject(done, 3000);
    check(w1 == 0 && w2 != 0 && w2 != -1 && !ran, "func.threadpool-wait", "first %d, second %d, callback %s", w1, w2, ran ? "did not run" : "ran");
    CloseThreadpoolWait(w); CloseHandle(sig); CloseHandle(done);

    auto offer = proc<DWORD (WINAPI *)(void *, SIZE_T, int)>("kernel32.dll", "OfferVirtualMemory");
    auto reclaim = proc<DWORD (WINAPI *)(const void *, SIZE_T)>("kernel32.dll", "ReclaimVirtualMemory");
    char *mem = (char *)VirtualAlloc(0, 65536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); mem[0] = 1;
    DWORD of = offer ? offer(mem, 65536, 2) : -1; MEMORY_BASIC_INFORMATION mbi = {}; VirtualQuery(mem, &mbi, sizeof(mbi));
    DWORD rc = reclaim ? reclaim(mem, 65536) : -1; bool usable = false; if (!rc || rc == ERROR_BUSY) { mem[0] = 2; usable = true; }
    check(!of && mbi.Protect == PAGE_NOACCESS && usable, "func.offer-memory", "offer %lu, protection %#lx, reclaim %lu", of, mbi.Protect, rc);
    VirtualFree(mem, 0, MEM_RELEASE);

    auto wrap = proc<HRESULT (WINAPI *)(IMFMediaBuffer *, DWORD, DWORD, IMFMediaBuffer **)>("mfplat.dll", "MFCreateMediaBufferWrapper");
    Com<IMFMediaBuffer> buf, part; BYTE *whole = nullptr, *piece = nullptr; DWORD max = 0; HRESULT wr = E_NOTIMPL;
    if (wrap && SUCCEEDED(MFCreateMemoryBuffer(1000, &buf)) && SUCCEEDED(wr = wrap(buf, 100, 200, &part)))
    { buf->Lock(&whole, 0, 0); part->Lock(&piece, &max, 0); part->Unlock(); buf->Unlock(); }
    check(wr == S_OK && piece == whole + 100 && max == 200, "func.media-buffer-window", "0x%08lx, offset %d, size %lu", wr, (int)(piece - whole), max);

    auto preg = proc<HRESULT (WINAPI *)(ULONG, void (WINAPI *)(int, void *), void *, void **)>("powrprof.dll", "PowerRegisterForEffectivePowerModeNotifications");
    auto punreg = proc<HRESULT (WINAPI *)(void *)>("powrprof.dll", "PowerUnregisterFromEffectivePowerModeNotifications");
    HANDLE told = CreateEventW(0, 0, 0, 0); void *h = nullptr; HRESULT pr = preg ? preg(2, mode_changed, told, &h) : E_NOTIMPL;
    DWORD waited = pr ? 1 : WaitForSingleObject(told, 5000); HRESULT pu = h && punreg ? punreg(h) : E_NOTIMPL;
    check(!pr && !waited && !pu && mode_told >= 0, "func.power-mode", "register 0x%08lx, mode %ld, unregister 0x%08lx", pr, mode_told, pu);

    auto popup = proc<BOOL (WINAPI *)(const POINT *, const SIZE *, UINT, RECT *, RECT *)>("user32.dll", "CalculatePopupWindowPosition");
    POINT at = { 200, 100 }; SIZE sz = { 50, 40 }; RECT ex = { 180, 90, 260, 110 }, a = {}, b = {};
    BOOL p1 = popup && popup(&at, &sz, 0, nullptr, &a), p2 = popup && popup(&at, &sz, TPM_VERTICAL, &ex, &b);
    check(p1 && a.left == 200 && a.top == 100 && a.right == 250 && a.bottom == 140 && p2 && b.top == 110, "func.popup-position", "%d (%ld,%ld), below the excluded part %d (%ld,%ld)", p1, a.left, a.top, p2, b.left, b.top);

    // objects behind a boundary: seen under their alias, not under the plain name
    auto cbd = proc<HANDLE (WINAPI *)(PCWSTR, ULONG)>("kernel32.dll", "CreateBoundaryDescriptorW");
    auto addsid = proc<BOOL (WINAPI *)(HANDLE *, PSID)>("kernel32.dll", "AddSIDToBoundaryDescriptor");
    auto cns = proc<HANDLE (WINAPI *)(void *, void *, PCWSTR)>("kernel32.dll", "CreatePrivateNamespaceW");
    auto ons = proc<HANDLE (WINAPI *)(void *, PCWSTR)>("kernel32.dll", "OpenPrivateNamespaceW");
    auto clns = proc<BOOLEAN (WINAPI *)(HANDLE, ULONG)>("kernel32.dll", "ClosePrivateNamespace");
    if (cbd && addsid && cns && ons && clns)
    {
        BYTE world[SECURITY_MAX_SID_SIZE], stranger[SECURITY_MAX_SID_SIZE]; DWORD sl = sizeof(world), sl2 = sizeof(stranger);
        CreateWellKnownSid(WinWorldSid, nullptr, world, &sl); CreateWellKnownSid(WinLocalSystemSid, nullptr, stranger, &sl2);
        HANDLE bd = cbd(L"FavorSelftest", 0), bd2 = cbd(L"FavorSelftest", 0), bd3 = cbd(L"FavorSelftest", 0);
        addsid(&bd, world); addsid(&bd2, world); addsid(&bd3, stranger);
        HANDLE none = ons(bd, L"fav0"); DWORD e0 = GetLastError();
        HANDLE n1 = cns(nullptr, bd, L"fav1"), again = cns(nullptr, bd2, L"fav2"); DWORD e1 = GetLastError();
        HANDLE denied = cns(nullptr, bd3, L"fav3"); DWORD e2 = GetLastError(); HANDLE n2 = ons(bd2, L"fav4");
        HANDLE ev = CreateEventW(nullptr, 1, 0, L"fav1\\thing"), same = OpenEventW(EVENT_ALL_ACCESS, 0, L"fav4\\thing"), plain = OpenEventW(EVENT_ALL_ACCESS, 0, L"thing");
        check(!none && n1 && !again && e1 == ERROR_ALREADY_EXISTS && !denied && e2 == ERROR_ACCESS_DENIED && n2 && ev && same && !plain, "func.private-namespace",
              "open before it exists %lu, second create %lu, foreign SID %lu, object by alias %s, by plain name %s", e0, e1, e2, same ? "found" : "not found", plain ? "found" : "not found");
        if (ev) CloseHandle(ev); if (same) CloseHandle(same); if (n1) clns(n1, 1); if (n2) clns(n2, 0);
    }
    else check(false, "func.private-namespace", "functions are missing");

    auto control = proc<BOOL (WINAPI *)(SC_HANDLE, DWORD, DWORD, void *)>("advapi32.dll", "ControlServiceExW");
    struct { DWORD reason; LPWSTR comment; SERVICE_STATUS_PROCESS st; } rp = {};
    BOOL c0 = control && control(nullptr, SERVICE_CONTROL_STOP, 7, &rp); DWORD ce0 = GetLastError();
    BOOL cc1 = control && control(nullptr, SERVICE_CONTROL_STOP, 1, &rp); DWORD ce1 = GetLastError();
    check(control && !c0 && ce0 == ERROR_INVALID_LEVEL && !cc1 && ce1 == ERROR_INVALID_HANDLE, "func.control-service", "level 7: %lu, no service: %lu", ce0, ce1);

    // proxies made by the IDL compiler import these; the same code from ole32 and combase
    auto s3 = proc<void *>("ole32.dll", "ObjectStublessClient3"), s4 = proc<void *>("ole32.dll", "ObjectStublessClient4"), c3s = proc<void *>("combase.dll", "ObjectStublessClient3");
    check(s3 && s4 && s3 != s4 && s3 == c3s, "func.stubless-client", "ole32 %s, combase %s", s3 ? "present" : "absent", c3s == s3 ? "same" : "differs");

    auto open = proc<HANDLE (WINAPI *)(HWND, PCWSTR)>("uxtheme.dll", "OpenThemeData"); auto closet = proc<HRESULT (WINAPI *)(HANDLE)>("uxtheme.dll", "CloseThemeData");
    auto timing = proc<HRESULT (WINAPI *)(HANDLE, int, void *, DWORD, DWORD *)>("uxtheme.dll", "GetThemeTimingFunction");
    auto anim = proc<HRESULT (WINAPI *)(HANDLE, int, int, int, void *, DWORD, DWORD *)>("uxtheme.dll", "GetThemeAnimationProperty");
    HANDLE tt = open(nullptr, L"TimingFunction"), ta = open(nullptr, L"Animations"); struct { int type; float x0, y0, x1, y1; } bez = {}; DWORD got = 0, cnt = 0;
    HRESULT t3 = timing && tt ? timing(tt, 1, &bez, sizeof(bez), &got) : E_NOTIMPL, t4 = anim && ta ? anim(ta, 1, 1, 1, &cnt, sizeof(cnt), &got) : E_NOTIMPL;
    if (!tt && proc<BOOL (WINAPI *)()>("uxtheme.dll", "IsThemeActive")() == 0) info("func.theme-animation", "no visual style is active");
    else check(!t3 && bez.type == 1 && !t4 && cnt >= 1, "func.theme-animation", "curve 0x%08lx (%.2f %.2f %.2f %.2f), storyboard 0x%08lx with %lu transforms", t3, bez.x0, bez.y0, bez.x1, bez.y1, t4, cnt);
    if (tt) closet(tt); if (ta) closet(ta);

    // screen capture and video import give Direct3D objects to the Windows Runtime this way
    typedef HRESULT (WINAPI *create_dev)(void *, int, HMODULE, UINT, const void *, UINT, UINT, IUnknown **, void *, IUnknown **);
    auto mk = proc<create_dev>("d3d11.dll", "D3D11CreateDevice"); auto wrapdev = proc<HRESULT (WINAPI *)(IUnknown *, IInspectable **)>("d3d11.dll", "CreateDirect3D11DeviceFromDXGIDevice");
    static const GUID iid_dxgidev = {0x54ec77fa,0x1377,0x44e6,{0x8c,0x32,0x88,0xfd,0x5f,0x44,0xc8,0x4c}}, iid_access = {0xa9b3d012,0x3df2,0x4ee3,{0xb8,0xd1,0x86,0x95,0xf4,0x57,0xd3,0xc1}};
    Com<IUnknown> dev, dxgi, acc, back; Com<IInspectable> insp; HRESULT dh = mk ? mk(nullptr, 1, nullptr, 0x20, nullptr, 0, 7, &dev, nullptr, nullptr) : E_NOTIMPL, w0 = E_NOTIMPL, w3 = E_NOTIMPL;
    if (FAILED(dh)) { if (wrapdev) info("func.d3d11-winrt", "no Direct3D 11 device here: 0x%08lx", dh); else check(false, "func.d3d11-winrt", "functions are missing"); }
    else
    {
        dev->QueryInterface(iid_dxgidev, (void **)&dxgi);
        if (wrapdev && SUCCEEDED(w0 = wrapdev(dxgi, &insp)) && SUCCEEDED(insp->QueryInterface(iid_access, (void **)&acc)))
            w3 = (*(HRESULT (STDMETHODCALLTYPE ***)(IUnknown *, REFIID, void **))acc.p)[3](acc.p, iid_dxgidev, (void **)&back);
        check(!w0 && !w3 && back.p == dxgi.p, "func.d3d11-winrt", "wrap 0x%08lx, unwrap 0x%08lx, %s device", w0, w3, back.p == dxgi.p ? "the same" : "another");
    }

    auto create = proc<HRESULT (WINAPI *)(void **)>("ninput.dll", "CreateInteractionContext");
    auto reset = proc<HRESULT (WINAPI *)(void *)>("ninput.dll", "ResetInteractionContext");
    auto inertia = proc<HRESULT (WINAPI *)(void *, int, float)>("ninput.dll", "SetInertiaParameterInteractionContext");
    auto destroy = proc<HRESULT (WINAPI *)(void *)>("ninput.dll", "DestroyInteractionContext");
    void *ic = nullptr; HRESULT c1 = create ? create(&ic) : E_NOTIMPL, c2 = ic && inertia ? inertia(ic, 1, 0.001f) : E_NOTIMPL, c3 = ic && reset ? reset(ic) : E_NOTIMPL;
    if (ic && destroy) destroy(ic);
    check(!c1 && !c2 && !c3, "func.gestures", "create 0x%08lx, inertia 0x%08lx, reset 0x%08lx", c1, c2, c3);
}

static void test_kernel()
{
    /* placeholders: how .NET, Chromium and emulators reserve memory */
    auto va2 = proc<PVOID(WINAPI *)(HANDLE, PVOID, SIZE_T, ULONG, ULONG, MEM_EXTENDED_PARAMETER *, ULONG)>("kernelbase.dll", "VirtualAlloc2");
    auto map3 = proc<PVOID(WINAPI *)(HANDLE, HANDLE, PVOID, ULONG64, SIZE_T, ULONG, ULONG, MEM_EXTENDED_PARAMETER *, ULONG)>("kernelbase.dll", "MapViewOfFile3");
    char *p = va2 ? (char *)va2(NULL, NULL, 0x20000, MEM_RESERVE | 0x40000, PAGE_NOACCESS, NULL, 0) : NULL;
    bool split = p && VirtualFree(p, 0x10000, MEM_RELEASE | 2);
    HANDLE sec = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 0x10000, NULL);
    char *a = split && map3 ? (char *)map3(sec, NULL, p, 0, 0x10000, 0x4000, PAGE_READWRITE, NULL, 0) : NULL;
    char *c = split && map3 ? (char *)map3(sec, NULL, p + 0x10000, 0, 0x10000, 0x4000, PAGE_READWRITE, NULL, 0) : NULL;
    if (a && c) a[5] = 42;
    check(a && c && c[5] == 42, "kernel.placeholders", "reserve %d split %d views %d %d", !!p, split, !!a, !!c);

    /* WaitOnAddress */
    static volatile LONG v = 0;
    auto wait = proc<BOOL(WINAPI *)(volatile void *, void *, SIZE_T, DWORD)>("kernelbase.dll", "WaitOnAddress");
    auto wake = proc<void(WINAPI *)(void *)>("kernelbase.dll", "WakeByAddressSingle");
    if (wait && wake)
    {
        HANDLE t = CreateThread(NULL, 0, [](void *w) WINAPI -> DWORD { Sleep(30); v = 1; ((void(WINAPI *)(void *))w)((void *)&v); return 0; }, (void *)wake, 0, NULL);
        LONG old = 0; BOOL ok = wait(&v, &old, 4, 3000);
        check(ok && v == 1, "kernel.waitonaddress", "woken %d", ok);
        WaitForSingleObject(t, 1000); CloseHandle(t);
    }

    /* jobs: how launchers and browsers know that a tree of processes has ended */
    HANDLE job = CreateJobObjectW(NULL, NULL), port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, NULL, 0, 1);
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT ap = { job, port };
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION lim = {}; lim.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    bool set = SetInformationJobObject(job, JobObjectAssociateCompletionPortInformation, &ap, sizeof(ap)) && SetInformationJobObject(job, JobObjectExtendedLimitInformation, &lim, sizeof(lim));
    STARTUPINFOW si = { sizeof(si) }; PROCESS_INFORMATION pi = {};
    WCHAR cmd[] = L"cmd.exe /c exit 7";
    CreateProcessW(NULL, cmd, NULL, NULL, FALSE, CREATE_SUSPENDED | CREATE_NO_WINDOW, NULL, NULL, &si, &pi);
    bool in = AssignProcessToJobObject(job, pi.hProcess); ResumeThread(pi.hThread);
    bool zero = false; DWORD code; ULONG_PTR key; OVERLAPPED *ov;
    while (GetQueuedCompletionStatus(port, &code, &key, &ov, 10000)) if (code == JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO) { zero = true; break; }
    check(set && in && zero, "kernel.job", "limits %d assigned %d 'no processes left' message %d", set, in, zero);
    CloseHandle(pi.hProcess); CloseHandle(pi.hThread); CloseHandle(job); CloseHandle(port);

    /* symbolic link, hard link, alternate stream, sparse file, POSIX delete, long file id */
    std::wstring d = temp_dir(), f = d + L"\\a.txt", l = d + L"\\l.txt", hl = d + L"\\h.txt"; DWORD n;
    HANDLE h = CreateFileW(f.c_str(), GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL); WriteFile(h, "abc", 3, &n, NULL); CloseHandle(h);
    bool sym = CreateSymbolicLinkW(l.c_str(), L"a.txt", 2);
    check(sym && (GetFileAttributesW(l.c_str()) & FILE_ATTRIBUTE_REPARSE_POINT), "fs.symlink", "created %d (error %lu)", sym, sym ? 0 : GetLastError());
    check(CreateHardLinkW(hl.c_str(), f.c_str(), NULL), "fs.hardlink", "error %lu", GetLastError());
    h = CreateFileW((f + L":Zone.Identifier").c_str(), GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL);
    bool ads = h != INVALID_HANDLE_VALUE && WriteFile(h, "[ZoneTransfer]", 14, &n, NULL); if (h != INVALID_HANDLE_VALUE) CloseHandle(h);
    WIN32_FIND_STREAM_DATA sd; HANDLE fs = FindFirstStreamW(f.c_str(), FindStreamInfoStandard, &sd, 0); bool second = fs != INVALID_HANDLE_VALUE && FindNextStreamW(fs, &sd);
    check(ads && second, "fs.alternate-streams", "write %d list %d", ads, second);
    if (fs != INVALID_HANDLE_VALUE) FindClose(fs);
    h = CreateFileW(f.c_str(), GENERIC_READ | GENERIC_WRITE | DELETE, 7, NULL, OPEN_EXISTING, 0, NULL);
    bool sparse = DeviceIoControl(h, FSCTL_SET_SPARSE, NULL, 0, NULL, 0, &n, NULL);
    FILE_ID_INFO id; bool ids = GetFileInformationByHandleEx(h, FileIdInfo, &id, sizeof(id));
    DWORD posix = 3; bool del = SetFileInformationByHandle(h, (FILE_INFO_BY_HANDLE_CLASS)21, &posix, sizeof(posix));
    bool gone = GetFileAttributesW(f.c_str()) == INVALID_FILE_ATTRIBUTES;
    check(sparse, "fs.sparse", "error %lu", sparse ? 0 : GetLastError());
    check(ids, "fs.file-id", "128-bit id %d", ids);
    check(del && gone, "fs.posix-delete", "set %d, name gone while open %d", del, gone);
    CloseHandle(h); DeleteFileW(l.c_str()); DeleteFileW(hl.c_str());

    /* pseudo console: terminals, Git for Windows, VS Code */
    auto cpc = proc<HRESULT(WINAPI *)(COORD, HANDLE, HANDLE, DWORD, void **)>("kernel32.dll", "CreatePseudoConsole");
    auto cl = proc<void(WINAPI *)(void *)>("kernel32.dll", "ClosePseudoConsole");
    HANDLE ir, iw, orr, ow; CreatePipe(&ir, &iw, NULL, 0); CreatePipe(&orr, &ow, NULL, 0); void *pc = NULL; std::string text;
    if (cpc && cl && SUCCEEDED(cpc(COORD{ 80, 25 }, ir, ow, 0, &pc)))
    {
        SIZE_T sz = 0; InitializeProcThreadAttributeList(NULL, 1, 0, &sz); std::string buf(sz, 0);
        STARTUPINFOEXW sx = {}; sx.StartupInfo.cb = sizeof(sx); sx.lpAttributeList = (LPPROC_THREAD_ATTRIBUTE_LIST)&buf[0]; sx.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        InitializeProcThreadAttributeList(sx.lpAttributeList, 1, 0, &sz); UpdateProcThreadAttribute(sx.lpAttributeList, 0, 0x20016, pc, sizeof(pc), NULL, NULL);
        WCHAR c2[] = L"cmd.exe /c echo pseudo-%OS%"; PROCESS_INFORMATION p2 = {};
        if (CreateProcessW(NULL, c2, NULL, NULL, FALSE, EXTENDED_STARTUPINFO_PRESENT, NULL, NULL, &sx.StartupInfo, &p2))
        { WaitForSingleObject(p2.hProcess, 10000); Sleep(300); CloseHandle(p2.hProcess); CloseHandle(p2.hThread); }
        DWORD got; char b[512];
        while (PeekNamedPipe(orr, NULL, 0, NULL, &got, NULL) && got && ReadFile(orr, b, sizeof(b), &got, NULL)) text.append(b, got);
        HANDLE t = CreateThread(NULL, 0, [](void *x) WINAPI -> DWORD { char q[256]; DWORD g; while (ReadFile((HANDLE)x, q, 256, &g, NULL) && g); return 0; }, orr, 0, NULL);
        CloseHandle(ow); cl(pc); WaitForSingleObject(t, 1000);
    }
    check(text.find("pseudo-Windows_NT") != std::string::npos, "kernel.pseudoconsole", "created %d, %u bytes of output", !!pc, (unsigned)text.size());

    /* AF_UNIX sockets */
    WSADATA wd; WSAStartup(0x202, &wd);
    SOCKET s = socket(AF_UNIX, SOCK_STREAM, 0); struct { unsigned short fam; char path[108]; } un = { AF_UNIX, "" };
    WideCharToMultiByte(CP_UTF8, 0, (d + L"\\s").c_str(), -1, un.path, 108, NULL, NULL);
    bool ux = s != INVALID_SOCKET && !bind(s, (sockaddr *)&un, sizeof(un)) && !listen(s, 1);
    check(ux, "net.unix-socket", "error %d", ux ? 0 : WSAGetLastError()); if (s != INVALID_SOCKET) closesocket(s);
    DeleteFileW((d + L"\\s").c_str());
}

/* ------------------------------------------------------- services, tasks, log, firewall */
static SERVICE_STATUS_HANDLE ssh; static HANDLE stop_ev;
static void WINAPI svc_ctl(DWORD c) { if (c == SERVICE_CONTROL_STOP) SetEvent(stop_ev); }
static void WINAPI svc_main(DWORD, LPWSTR *)
{
    SERVICE_STATUS st = { SERVICE_WIN32_OWN_PROCESS, SERVICE_RUNNING, SERVICE_ACCEPT_STOP };
    stop_ev = CreateEventW(NULL, TRUE, FALSE, NULL); ssh = RegisterServiceCtrlHandlerW(L"FavorSelftest", svc_ctl); SetServiceStatus(ssh, &st);
    WaitForSingleObject(stop_ev, 60000); st.dwCurrentState = SERVICE_STOPPED; SetServiceStatus(ssh, &st);
}
static bool wait_state(SC_HANDLE s, DWORD want)
{ SERVICE_STATUS st; for (int i = 0; i < 100; i++, Sleep(100)) if (QueryServiceStatus(s, &st) && st.dwCurrentState == want) return true; return false; }

static void test_services()
{
    WCHAR me[MAX_PATH + 16]; GetModuleFileNameW(NULL, me, MAX_PATH); wcscat(me, L" --service");
    SC_HANDLE m = OpenSCManagerW(NULL, NULL, SC_MANAGER_ALL_ACCESS), s = NULL; bool st = false, sp = false;
    if (m) s = CreateServiceW(m, L"FavorSelftest", L"FavorOS self-test", SERVICE_ALL_ACCESS, SERVICE_WIN32_OWN_PROCESS, SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL, me, NULL, NULL, NULL, NULL, NULL);
    DWORD e = GetLastError();
    if (s) { st = StartServiceW(s, 0, NULL) && wait_state(s, SERVICE_RUNNING); SERVICE_STATUS x; ControlService(s, SERVICE_CONTROL_STOP, &x); sp = wait_state(s, SERVICE_STOPPED); DeleteService(s); CloseServiceHandle(s); }
    check(st && sp, "svc.own", "manager %d create %d started %d stopped %d (error %lu)", !!m, !!s, st, sp, s ? 0 : e);
    std::string miss; static const WCHAR *std_svc[] = { L"RpcSs", L"EventLog", L"Schedule", L"Winmgmt", L"BITS", L"wuauserv", L"Spooler", L"CryptSvc", L"Themes", L"Dhcp", L"Dnscache", L"BFE", L"MpsSvc", L"W32Time", L"AudioSrv", L"LanmanWorkstation", L"LanmanServer", L"ProfSvc", L"TermService", L"VSS", L"SCardSvr", L"TrustedInstaller", L"DcomLaunch", L"PlugPlay" };
    for (auto n : std_svc) { SC_HANDLE q = m ? OpenServiceW(m, n, SERVICE_QUERY_STATUS) : NULL; if (q) CloseServiceHandle(q); else miss += u8(n) + " "; }
    check(miss.empty(), "svc.standard", "absent: %s", miss.empty() ? "none" : miss.c_str());
    if (m) CloseServiceHandle(m);

    /* a scheduled task that really runs */
    Com<ITaskService> ts; Com<ITaskFolder> root; Com<ITaskDefinition> def; Com<IRegisteredTask> rt; Com<IRunningTask> rn;
    HRESULT hr = CoCreateInstance(CLSID_TaskScheduler, NULL, CLSCTX_INPROC_SERVER, IID_ITaskService, (void **)&ts); VARIANT no; VariantInit(&no);
    if (SUCCEEDED(hr)) hr = ts->Connect(no, no, no, no);
    BSTR sl = SysAllocString(L"\\"), nm = SysAllocString(L"FavorSelftest"); std::wstring mark = temp_dir() + L"\\task.txt";
    std::wstring xml = L"<?xml version=\"1.0\"?><Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\"><Settings><AllowStartOnDemand>true</AllowStartOnDemand></Settings><Actions><Exec><Command>cmd.exe</Command><Arguments>/c echo x&gt;\"" + mark + L"\"</Arguments></Exec></Actions></Task>";
    if (SUCCEEDED(hr)) hr = ts->GetFolder(sl, &root);
    BSTR bx = SysAllocString(xml.c_str());
    if (SUCCEEDED(hr)) hr = root->RegisterTask(nm, bx, TASK_CREATE_OR_UPDATE, no, no, TASK_LOGON_INTERACTIVE_TOKEN, no, &rt);
    HRESULT reg = hr; if (SUCCEEDED(hr)) hr = rt->Run(no, &rn);
    bool ran = false; for (int i = 0; SUCCEEDED(hr) && i < 50 && !ran; i++, Sleep(100)) ran = GetFileAttributesW(mark.c_str()) != INVALID_FILE_ATTRIBUTES;
    check(ran, "svc.task-scheduler", "register %#lx run %#lx, command ran %d", reg, hr, ran);
    if (root) root->DeleteTask(nm, 0); DeleteFileW(mark.c_str());

    HANDLE ev = RegisterEventSourceW(NULL, L"FavorSelftest"); const WCHAR *msg = L"self-test";
    bool wr = ev && ReportEventW(ev, EVENTLOG_INFORMATION_TYPE, 0, 1, NULL, 1, 0, &msg, NULL); if (ev) DeregisterEventSource(ev);
    EVT_HANDLE q = EvtQuery(NULL, L"Application", L"*[System/Provider[@Name='FavorSelftest']]", EvtQueryChannelPath | EvtQueryReverseDirection), eh; DWORD got = 0;
    bool rd = q && EvtNext(q, 1, &eh, 3000, 0, &got) && got;
    check(wr && rd, "svc.event-log", "write %d read back %d", wr, rd);

    Com<INetFwPolicy2> fw; Com<INetFwRules> rules; long cnt = 0;
    hr = CoCreateInstance(CLSID_NetFwPolicy2, NULL, CLSCTX_INPROC_SERVER, IID_INetFwPolicy2, (void **)&fw); if (SUCCEEDED(hr)) hr = fw->get_Rules(&rules); if (SUCCEEDED(hr)) hr = rules->get_Count(&cnt);
    check(SUCCEEDED(hr), "svc.firewall", "rules %#lx", hr);
    Com<IBackgroundCopyManager> bm; Com<IBackgroundCopyJob> bj; GUID g;
    hr = CoCreateInstance(CLSID_BackgroundCopyManager, NULL, CLSCTX_LOCAL_SERVER, IID_IBackgroundCopyManager, (void **)&bm); if (SUCCEEDED(hr)) hr = bm->CreateJob(L"favor", BG_JOB_TYPE_DOWNLOAD, &g, &bj);
    check(SUCCEEDED(hr), "svc.bits", "%#lx", hr); if (bj) bj->Cancel();
}

/* ------------------------------------------------------- shell, clipboard, OLE, printing */
static void test_shell()
{
    HWND w = CreateWindowExW(0, L"STATIC", L"favor", WS_POPUP, 0, 0, 10, 10, NULL, NULL, NULL, NULL);
    static const WCHAR t[] = L"Привіт, 世界 🎉"; bool cb = false, html = false; UINT hf = RegisterClipboardFormatW(L"HTML Format");
    info("shell.clipboard", "not touched: it belongs to the person (run with 'clip' in a separate session)");
    if (only && !strncmp(only, "clip", 4) && OpenClipboard(w))
    {
        EmptyClipboard(); HGLOBAL g = GlobalAlloc(GMEM_MOVEABLE, sizeof(t)); memcpy(GlobalLock(g), t, sizeof(t)); GlobalUnlock(g); SetClipboardData(CF_UNICODETEXT, g);
        g = GlobalAlloc(GMEM_MOVEABLE, 32); strcpy((char *)GlobalLock(g), "<b>x</b>"); GlobalUnlock(g); SetClipboardData(hf, g); CloseClipboard();
        if (OpenClipboard(w)) { HANDLE x = GetClipboardData(CF_UNICODETEXT); cb = x && !wcscmp((WCHAR *)GlobalLock(x), t); html = GetClipboardData(hf) != NULL; CloseClipboard(); }
        check(cb && html, "clip.text-and-html", "text %d html %d", cb, html);
    }
    /* shortcut, file operation, dialogs, link property store */
    std::wstring d = temp_dir(), f = d + L"\\src.txt", lnk = d + L"\\x.lnk"; DWORD n;
    HANDLE h = CreateFileW(f.c_str(), GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL); WriteFile(h, "abc", 3, &n, NULL); CloseHandle(h);
    Com<IShellLinkW> sl; Com<IPersistFile> pf; WCHAR back[MAX_PATH] = L"";
    HRESULT hr = CoCreateInstance(CLSID_ShellLink, NULL, CLSCTX_INPROC_SERVER, IID_IShellLinkW, (void **)&sl);
    if (SUCCEEDED(hr)) { sl->SetPath(f.c_str()); sl->QueryInterface(IID_IPersistFile, (void **)&pf); hr = pf->Save(lnk.c_str(), TRUE); pf->Load(lnk.c_str(), 0); sl->GetPath(back, MAX_PATH, NULL, 0); }
    check(SUCCEEDED(hr) && !lstrcmpiW(PathFindFileNameW(back), L"src.txt"), "shell.shortcut", "%#lx", hr);
    Com<IFileOperation> fo; Com<IShellItem> si, di; hr = CoCreateInstance(CLSID_FileOperation, NULL, CLSCTX_ALL, IID_IFileOperation, (void **)&fo);
    if (SUCCEEDED(hr)) { fo->SetOperationFlags(FOF_NO_UI); SHCreateItemFromParsingName(f.c_str(), NULL, IID_IShellItem, (void **)&si); SHCreateItemFromParsingName(d.c_str(), NULL, IID_IShellItem, (void **)&di); hr = fo->CopyItem(si, di, L"copy.txt", NULL); if (SUCCEEDED(hr)) hr = fo->PerformOperations(); }
    check(GetFileAttributesW((d + L"\\copy.txt").c_str()) != INVALID_FILE_ATTRIBUTES, "shell.file-operation", "IFileOperation copy %#lx", hr);
    DeleteFileW((d + L"\\copy.txt").c_str()); DeleteFileW(lnk.c_str()); DeleteFileW(f.c_str());
    Com<IFileOpenDialog> fd; Com<IFileDialogCustomize> fc; hr = CoCreateInstance(CLSID_FileOpenDialog, NULL, CLSCTX_INPROC_SERVER, IID_IFileOpenDialog, (void **)&fd);
    check(SUCCEEDED(hr) && SUCCEEDED(fd->QueryInterface(IID_IFileDialogCustomize, (void **)&fc)), "shell.file-dialog", "%#lx", hr);
    Com<ITaskbarList3> tb; hr = CoCreateInstance(CLSID_TaskbarList, NULL, CLSCTX_INPROC_SERVER, IID_ITaskbarList3, (void **)&tb); if (SUCCEEDED(hr)) hr = tb->SetProgressValue(w, 1, 2);
    check(SUCCEEDED(hr), "shell.taskbar-progress", "%#lx", hr);
    Com<ICustomDestinationList> jl; Com<IObjectArray> rem; UINT slots = 0; hr = CoCreateInstance(CLSID_DestinationList, NULL, CLSCTX_INPROC_SERVER, IID_ICustomDestinationList, (void **)&jl); if (SUCCEEDED(hr)) hr = jl->BeginList(&slots, IID_IObjectArray, (void **)&rem);
    check(SUCCEEDED(hr) && slots, "shell.jump-list", "%#lx, %u slots", hr, slots);
    Com<IUIAutomation> ua; Com<IUIAutomationElement> el; hr = CoCreateInstance(CLSID_CUIAutomation, NULL, CLSCTX_INPROC_SERVER, IID_IUIAutomation, (void **)&ua); if (SUCCEEDED(hr)) hr = ua->ElementFromHandle(w, &el);
    check(SUCCEEDED(hr), "shell.ui-automation", "%#lx", hr);
    DWORD need = 0, cnt = 0; EnumPrintersW(PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS, NULL, 4, NULL, 0, &need, &cnt); std::string buf(need + 8, 0);
    EnumPrintersW(PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS, NULL, 4, (BYTE *)&buf[0], need, &need, &cnt); bool pdf = false;
    for (DWORD i = 0; i < cnt; i++) pdf |= !lstrcmpiW(((PRINTER_INFO_4W *)&buf[0])[i].pPrinterName, L"Microsoft Print to PDF");
    check(cnt > 0, "print.printers", "%s", cnt ? "at least one" : "none");
    check(pdf, "print.to-pdf", "'Microsoft Print to PDF' %s", pdf ? "present" : "absent");
    Com<IDropTarget> dt; HRESULT dd = OleInitialize(NULL); info("shell.ole", "OleInitialize %#lx, dark mode title bar %#lx, rounded corners %#lx", dd, [&] { BOOL on = TRUE; return DwmSetWindowAttribute(w, 20, &on, 4); }(), [&] { DWORD r = 2; return DwmSetWindowAttribute(w, 33, &r, 4); }());
    DestroyWindow(w);
}

static void test_language()
{
    Com<ISpellCheckerFactory> sf; BOOL en = FALSE; HRESULT hr = CoCreateInstance(CLSID_SpellCheckerFactory, NULL, CLSCTX_INPROC_SERVER, IID_ISpellCheckerFactory, (void **)&sf); if (SUCCEEDED(hr)) sf->IsSupported(L"en-US", &en);
    check(SUCCEEDED(hr) && en, "lang.spell-check", "%#lx, en-US %d", hr, en);
    static const GUID spcat = { 0xa910187f, 0x0c7a, 0x45ac, { 0x92, 0xcc, 0x59, 0xed, 0xaf, 0xb7, 0x7b, 0x53 } };
    Com<ISpObjectTokenCategory> cat; Com<IEnumSpObjectTokens> tk; ULONG n = 0; hr = CoCreateInstance(spcat, NULL, CLSCTX_INPROC_SERVER, __uuidof(ISpObjectTokenCategory), (void **)&cat);
    if (SUCCEEDED(hr)) hr = cat->SetId(L"HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\Voices", FALSE); if (SUCCEEDED(hr)) hr = cat->EnumTokens(NULL, NULL, &tk); if (SUCCEEDED(hr) && tk) tk->GetCount(&n);
    check(n > 0, "lang.voices", "%#lx, %s", hr, n ? "at least one voice" : "no voices");
}

/* ------------------------------------------------------- pictures and video */
static void test_media()
{
    Com<IWICImagingFactory> wf; CoCreateInstance(CLSID_WICImagingFactory, NULL, CLSCTX_INPROC_SERVER, IID_IWICImagingFactory, (void **)&wf);
    static const struct { const char *n; GUID g; } c[] = { { "png", GUID_ContainerFormatPng }, { "jpeg", GUID_ContainerFormatJpeg }, { "gif", GUID_ContainerFormatGif }, { "tiff", GUID_ContainerFormatTiff }, { "bmp", GUID_ContainerFormatBmp }, { "ico", GUID_ContainerFormatIco }, { "wmp", GUID_ContainerFormatWmp }, { "dds", GUID_ContainerFormatDds }, { "webp", { 0xe094b0e2, 0x67f2, 0x45b3, { 0xb0, 0xea, 0x11, 0x53, 0x37, 0xca, 0x7c, 0xf3 } } }, { "heif", { 0xe1e62521, 0x6787, 0x405b, { 0xa3, 0x39, 0x50, 0x07, 0x15, 0xb5, 0x76, 0x3f } } } };
    std::string miss; for (auto &x : c) { Com<IWICBitmapDecoder> d; if (!wf || FAILED(wf->CreateDecoder(x.g, NULL, &d))) miss += std::string(x.n) + " "; }
    check(miss.empty(), "media.picture-decoders", "missing: %s", miss.empty() ? "none" : miss.c_str());

    /* make a short H.264 film and read it back */
    MFStartup(MF_VERSION, 0); std::wstring f = temp_dir() + L"\\v.mp4"; const UINT W = 320, H = 240; HRESULT hr, step = 0; const char *at = "writer"; DWORD si = 0; UINT frames = 0;
    {
        Com<IMFSinkWriter> sw; Com<IMFMediaType> o, i; hr = MFCreateSinkWriterFromURL(f.c_str(), NULL, NULL, &sw);
        MFCreateMediaType(&o); o->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video); o->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264); o->SetUINT32(MF_MT_AVG_BITRATE, 800000); o->SetUINT32(MF_MT_INTERLACE_MODE, 2); MFSetAttributeSize(o, MF_MT_FRAME_SIZE, W, H); MFSetAttributeRatio(o, MF_MT_FRAME_RATE, 30, 1); MFSetAttributeRatio(o, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
        MFCreateMediaType(&i); i->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video); i->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12); i->SetUINT32(MF_MT_INTERLACE_MODE, 2); MFSetAttributeSize(i, MF_MT_FRAME_SIZE, W, H); MFSetAttributeRatio(i, MF_MT_FRAME_RATE, 30, 1); MFSetAttributeRatio(i, MF_MT_PIXEL_ASPECT_RATIO, 1, 1);
        if (SUCCEEDED(hr)) { at = "stream"; hr = sw->AddStream(o, &si); } if (SUCCEEDED(hr)) { at = "input type"; hr = sw->SetInputMediaType(si, i, NULL); } if (SUCCEEDED(hr)) { at = "begin"; hr = sw->BeginWriting(); }
        for (UINT k = 0; SUCCEEDED(hr) && k < 30; k++) { at = "sample"; Com<IMFSample> s; Com<IMFMediaBuffer> b; BYTE *p; MFCreateMemoryBuffer(W * H * 3 / 2, &b); b->Lock(&p, NULL, NULL); memset(p, 40 + k * 5, W * H); memset(p + W * H, 128, W * H / 2); b->Unlock(); b->SetCurrentLength(W * H * 3 / 2); MFCreateSample(&s); s->AddBuffer(b); s->SetSampleTime(k * 333333LL); s->SetSampleDuration(333333); hr = sw->WriteSample(si, s); }
        if (SUCCEEDED(hr)) { at = "finalize"; hr = sw->Finalize(); }
    }
    step = hr; check(SUCCEEDED(hr), "media.h264-encode", "%s %#lx", at, hr);
    if (SUCCEEDED(step))
    {
        Com<IMFSourceReader> r; Com<IMFMediaType> t; hr = MFCreateSourceReaderFromURL(f.c_str(), NULL, &r); MFCreateMediaType(&t); t->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video); t->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
        if (SUCCEEDED(hr)) hr = r->SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, NULL, t);
        for (int k = 0; SUCCEEDED(hr) && k < 200; k++) { Com<IMFSample> s; DWORD fl = 0; hr = r->ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM, 0, NULL, &fl, NULL, &s); if (s) frames++; if (fl & MF_SOURCE_READERF_ENDOFSTREAM) break; }
        check(frames >= 28, "media.h264-decode", "%u of 30 frames, %#lx", frames, hr);
    }
    DeleteFileW(f.c_str()); Com<IMFAttributes> at2; IMFActivate **dv = NULL; UINT32 nd = 0; MFCreateAttributes(&at2, 1); at2->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID); hr = MFEnumDeviceSources(at2, &dv, &nd);
    info("media.cameras", "%#lx, %s", hr, nd ? "at least one" : "none"); MFShutdown();
}

/* ------------------------------------------------------- Windows Runtime */
static void test_winrt()
{
    RoInitialize(RO_INIT_MULTITHREADED);
    static const WCHAR *k[] = { L"Windows.Foundation.Metadata.ApiInformation", L"Windows.System.Launcher", L"Windows.System.DispatcherQueueController", L"Windows.Storage.ApplicationData", L"Windows.Storage.StorageFile", L"Windows.Storage.KnownFolders",
        L"Windows.Storage.Pickers.FileOpenPicker", L"Windows.Storage.Streams.InMemoryRandomAccessStream", L"Windows.UI.Notifications.ToastNotificationManager", L"Windows.UI.ViewManagement.UISettings", L"Windows.UI.ViewManagement.AccessibilitySettings", L"Windows.UI.Composition.Compositor",
        L"Windows.UI.Core.CoreWindow", L"Windows.UI.Xaml.Application", L"Windows.UI.Xaml.Hosting.WindowsXamlManager", L"Windows.Data.Json.JsonObject", L"Windows.Data.Xml.Dom.XmlDocument", L"Windows.Data.Pdf.PdfDocument", L"Windows.Globalization.Language", L"Windows.Globalization.DateTimeFormatting.DateTimeFormatter", L"Windows.Globalization.Calendar",
        L"Windows.Graphics.Capture.GraphicsCaptureSession", L"Windows.Graphics.Capture.Direct3D11CaptureFramePool", L"Windows.Graphics.Imaging.BitmapDecoder", L"Windows.Graphics.Imaging.SoftwareBitmap", L"Windows.Graphics.Display.DisplayInformation", L"Windows.Graphics.Display.DisplayServices",
        L"Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager", L"Windows.Media.SystemMediaTransportControls", L"Windows.Media.Playback.MediaPlayer", L"Windows.Media.Ocr.OcrEngine", L"Windows.Media.SpeechSynthesis.SpeechSynthesizer", L"Windows.Media.SpeechRecognition.SpeechRecognizer", L"Windows.Media.Capture.MediaCapture", L"Windows.Media.Audio.AudioGraph", L"Windows.Media.Devices.MediaDevice",
        L"Windows.Devices.Enumeration.DeviceInformation", L"Windows.Devices.Bluetooth.BluetoothLEDevice", L"Windows.Devices.Bluetooth.Advertisement.BluetoothLEAdvertisementWatcher", L"Windows.Devices.Radios.Radio", L"Windows.Devices.Geolocation.Geolocator", L"Windows.Devices.Power.Battery", L"Windows.Devices.Sensors.Accelerometer", L"Windows.Devices.WiFi.WiFiAdapter", L"Windows.Devices.Usb.UsbDevice", L"Windows.Devices.HumanInterfaceDevice.HidDevice", L"Windows.Devices.SerialCommunication.SerialDevice",
        L"Windows.Gaming.Input.Gamepad", L"Windows.Gaming.Input.RawGameController", L"Windows.Networking.Connectivity.NetworkInformation", L"Windows.Networking.BackgroundTransfer.BackgroundDownloader", L"Windows.Networking.Sockets.StreamSocket", L"Windows.Networking.Sockets.MessageWebSocket", L"Windows.Web.Http.HttpClient",
        L"Windows.Security.Credentials.PasswordVault", L"Windows.Security.Credentials.KeyCredentialManager", L"Windows.Security.Credentials.UI.UserConsentVerifier", L"Windows.Security.Cryptography.CryptographicBuffer", L"Windows.Security.Cryptography.Core.HashAlgorithmProvider", L"Windows.Security.Authentication.Web.WebAuthenticationBroker", L"Windows.Security.Authentication.OnlineId.OnlineIdSystemAuthenticator",
        L"Windows.ApplicationModel.Package", L"Windows.ApplicationModel.DataTransfer.DataTransferManager", L"Windows.ApplicationModel.DataTransfer.Clipboard", L"Windows.ApplicationModel.StartupTask", L"Windows.ApplicationModel.Background.BackgroundTaskBuilder", L"Windows.ApplicationModel.AppService.AppServiceConnection", L"Windows.ApplicationModel.Resources.ResourceLoader", L"Windows.Services.Store.StoreContext", L"Windows.Management.Deployment.PackageManager",
        L"Windows.System.Profile.AnalyticsInfo", L"Windows.System.UserProfile.GlobalizationPreferences", L"Windows.System.UserProfile.LockScreen", L"Windows.System.Power.PowerManager", L"Windows.System.Threading.ThreadPool", L"Windows.System.User", L"Windows.AI.MachineLearning.LearningModel", L"Windows.Perception.Spatial.SpatialLocator", L"Windows.UI.Input.Inking.InkManager", L"Windows.UI.Text.Core.CoreTextServicesManager", L"Windows.UI.StartScreen.JumpList", L"Windows.UI.Shell.TaskbarManager" };
    std::string miss; unsigned n = 0;
    for (auto c : k) { HSTRING h; IInspectable *f = NULL; WindowsCreateString(c, wcslen(c), &h); if (SUCCEEDED(RoGetActivationFactory(h, IID_IActivationFactory, (void **)&f)) && f) n++; else miss += u8(wcsrchr(c, '.') + 1) + " "; WindowsDeleteString(h); }
    check(miss.empty(), "winrt.classes", "%u of %u; missing: %s", n, (unsigned)ARRAYSIZE(k), miss.empty() ? "none" : miss.c_str());
}

int wmain(int argc, WCHAR **argv)
{
    static char f[64];
    if (argc > 1 && !wcscmp(argv[1], L"--service")) { WCHAR n[] = L"FavorSelftest"; SERVICE_TABLE_ENTRYW t[] = { { n, svc_main }, { NULL, NULL } }; return !StartServiceCtrlDispatcherW(t); }
    if (argc > 1) { snprintf(f, sizeof(f), "%s", u8(argv[1]).c_str()); only = f; }
    SetConsoleOutputCP(CP_UTF8); CoInitializeEx(NULL, COINIT_APARTMENTTHREADED); CoInitializeSecurity(NULL, -1, NULL, NULL, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE, NULL, EOAC_NONE, NULL);
    static const struct { const char *g; void (*t)(); } all[] = { { "ver", test_version }, { "api", test_functions }, { "func", test_function_results }, { "kernel", test_kernel }, { "svc", test_services }, { "shell", test_shell }, { "lang", test_language }, { "media", test_media }, { "winrt", test_winrt } };
    for (auto &x : all) if (!only || !strncmp(x.g, only, strlen(only)) || (!strcmp(only, "clip") && !strcmp(x.g, "shell"))) x.t();
    RemoveDirectoryW(temp_dir().c_str());
    info("selftest.result", "%d passed, %d failed", passes, fails);
    return fails;
}
