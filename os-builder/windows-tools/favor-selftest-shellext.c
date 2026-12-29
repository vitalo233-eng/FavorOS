/* A shell extension for trying favor-shellmenu: a menu with a submenu filled when it opens, a
 * picture, a grey entry and one the extension draws itself. The command writes the names of the
 * files into the file named by FAVOR_SELFTEST_OUT.
 *   x86_64-w64-mingw32-gcc -shared -O2 -s -o shellext.dll favor-selftest-shellext.c -lole32 -lshell32 -luuid -lgdi32
 * Registered by hand as {5A1F0E52-7C0B-4E1B-9B0E-FA70F05E57E1}; with FAVOR_SELFTEST_CRASH set it
 * crashes instead of answering. */
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <shlobj.h>
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

static const CLSID clsid = {0x5A1F0E52, 0x7C0B, 0x4E1B, {0x9B, 0x0E, 0xFA, 0x70, 0xF0, 0x5E, 0x57, 0xE1}};
static WCHAR files[16][1024];
static UINT count, first;
static BOOL background;
static HMENU sub;

static HRESULT query(REFIID iid, void **out);
static HRESULT WINAPI m_qi(IContextMenu3 *t, REFIID iid, void **out) { return query(iid, out); }
static HRESULT WINAPI i_qi(IShellExtInit *t, REFIID iid, void **out) { return query(iid, out); }
static HRESULT WINAPI f_qi(IClassFactory *t, REFIID iid, void **out) { return query(iid, out); }
static ULONG WINAPI ref(void *t) { return 2; }

static HRESULT WINAPI i_init(IShellExtInit *t, LPCITEMIDLIST folder, IDataObject *data, HKEY key)
{
    FORMATETC f = {CF_HDROP, NULL, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
    STGMEDIUM m;
    UINT i;
    if (!data)
    {
        background = TRUE;
        return SHGetPathFromIDListW(folder, files[0]) ? S_OK : E_INVALIDARG;
    }
    if (FAILED(IDataObject_GetData(data, &f, &m))) return E_INVALIDARG;
    count = min(16, DragQueryFileW(m.hGlobal, ~0u, NULL, 0));
    for (i = 0; i < count; i++) DragQueryFileW(m.hGlobal, i, files[i], 1024);
    ReleaseStgMedium(&m);
    return S_OK;
}

static HRESULT WINAPI m_query(IContextMenu3 *t, HMENU h, UINT at, UINT id, UINT last, UINT flags)
{
    static DWORD px[16 * 16];
    MENUITEMINFOW mi = {sizeof(mi)};
    int i;
    if (GetEnvironmentVariableW(L"FAVOR_SELFTEST_CRASH", NULL, 0)) *(volatile int *)0 = 0;
    first = id;
    for (i = 0; i < 256; i++) px[i] = i < 128 ? 0xff0080ff : 0x80800000;
    sub = CreatePopupMenu();
    mi.fMask = MIIM_STRING | MIIM_SUBMENU | MIIM_BITMAP | MIIM_ID;
    mi.wID = id + 9;
    mi.hSubMenu = sub;
    mi.hbmpItem = CreateBitmap(16, 16, 1, 32, px);
    mi.dwTypeData = background ? (WCHAR *)L"Test &here" : (WCHAR *)L"Test-&Zip";
    InsertMenuItemW(h, at++, TRUE, &mi);
    InsertMenuW(h, at++, MF_BYPOSITION | MF_SEPARATOR, 0, NULL);
    InsertMenuW(h, at++, MF_BYPOSITION | MF_STRING | MF_GRAYED, id + 1, L"Not now");
    InsertMenuW(h, at++, MF_BYPOSITION | MF_OWNERDRAW, id + 2, L"x");
    return MAKE_HRESULT(SEVERITY_SUCCESS, 0, 10);
}

static HRESULT WINAPI m_msg2(IContextMenu3 *t, UINT msg, WPARAM wp, LPARAM lp, LRESULT *r)
{
    if (r) *r = 0;
    if (msg == WM_INITMENUPOPUP && (HMENU)wp == sub && !GetMenuItemCount(sub))
    {
        WCHAR text[1100], *name = wcsrchr(files[0], '\\');
        AppendMenuW(sub, MF_STRING, first, L"Add to archive…\tCtrl+A");
        swprintf(text, 1100, L"Compress to \"%ls.zip\"", name ? name + 1 : files[0]);
        AppendMenuW(sub, MF_STRING | MF_CHECKED, first + 3, text);
    }
    return S_OK;
}
static HRESULT WINAPI m_msg(IContextMenu3 *t, UINT msg, WPARAM wp, LPARAM lp) { return m_msg2(t, msg, wp, lp, NULL); }

static HRESULT WINAPI m_string(IContextMenu3 *t, UINT_PTR cmd, UINT type, UINT *res, char *name, UINT len)
{
    if (type != GCS_HELPTEXTW || cmd != 2) return E_INVALIDARG;
    lstrcpynW((WCHAR *)name, L"Drawn by the program", len);
    return S_OK;
}

static HRESULT WINAPI m_invoke(IContextMenu3 *t, CMINVOKECOMMANDINFO *ci)
{
    WCHAR out[1024];
    FILE *f;
    UINT i;
    if (HIWORD(ci->lpVerb)) return E_INVALIDARG;
    if (!GetEnvironmentVariableW(L"FAVOR_SELFTEST_OUT", out, 1024) || !(f = _wfopen(out, L"wb"))) return E_FAIL;
    fprintf(f, "%d\n", LOWORD(ci->lpVerb));
    for (i = 0; i < max(count, background); i++)
    {
        char u[4096];
        WideCharToMultiByte(CP_UTF8, 0, files[i], -1, u, sizeof(u), NULL, NULL);
        fprintf(f, "%s\n", u);
    }
    fclose(f);
    return S_OK;
}

static HRESULT WINAPI f_create(IClassFactory *t, IUnknown *outer, REFIID iid, void **out) { return query(iid, out); }
static HRESULT WINAPI f_lock(IClassFactory *t, BOOL lock) { return S_OK; }

static IContextMenu3Vtbl m_vtbl = {m_qi, (void *)ref, (void *)ref, m_query, (void *)m_invoke, m_string, m_msg, m_msg2};
static IShellExtInitVtbl i_vtbl = {i_qi, (void *)ref, (void *)ref, i_init};
static IClassFactoryVtbl f_vtbl = {f_qi, (void *)ref, (void *)ref, f_create, f_lock};
static IContextMenu3 menu = {&m_vtbl};
static IShellExtInit init = {&i_vtbl};
static IClassFactory factory = {&f_vtbl};

static HRESULT query(REFIID iid, void **out)
{
    *out = NULL;
    if (IsEqualIID(iid, &IID_IClassFactory)) *out = &factory;
    else if (IsEqualIID(iid, &IID_IShellExtInit)) *out = &init;
    else if (IsEqualIID(iid, &IID_IUnknown) || IsEqualIID(iid, &IID_IContextMenu) || IsEqualIID(iid, &IID_IContextMenu2) || IsEqualIID(iid, &IID_IContextMenu3)) *out = &menu;
    return *out ? S_OK : E_NOINTERFACE;
}

__declspec(dllexport) HRESULT WINAPI DllGetClassObject(REFCLSID id, REFIID iid, void **out)
{
    return IsEqualCLSID(id, &clsid) ? query(iid, out) : CLASS_E_CLASSNOTAVAILABLE;
}
__declspec(dllexport) HRESULT WINAPI DllCanUnloadNow(void) { return S_FALSE; }
