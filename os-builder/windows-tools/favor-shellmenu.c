/* The menu of files as the shell extensions of Windows programs (7-Zip, WinRAR, …) build it.
 *
 *   favor-shellmenu list             prints the entries
 *   favor-shellmenu run              carries one out
 *   favor-shellmenu registry         prints the registry as it is now, the parts that programs
 *                                    change, in the format of system.reg; "HKCU" in a line of
 *                                    its own begins the one of the user (the files on the disk
 *                                    are up to half a minute behind)
 *
 * The request comes on stdin, UTF-8, one item per line:
 *   B or I                           empty place of a folder, or files and folders
 *   H {clsid}                        a shell extension, any number
 *   R clsid path label               only for "run": path is 2/0/1, tab between the three
 *   F C:\folder\file                 a file, any number (the folder itself after B)
 * "list" answers, tab between the fields:
 *   H clsid                          what follows is of this extension
 *   E depth index flags label [picture]   flags: g grey, c checked, l line, m menu; the picture is
 *                                    WxH:hex of RGBA
 *   D clsid                          this extension is done
 * An extension that crashes ends the program: what it had printed stays, and the caller asks the
 * others again without it.
 */
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <shlobj.h>
#include <shellapi.h>
#include <shlguid.h>
#include <fcntl.h>
#include <io.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#define FIRST 1
#define LAST 0x7fff
#define DEEPEST 5
#define PUMP_MS 4000 /* an extension may go on in a thread after the call */

static HWND owner;
static IContextMenu2 *menu2;
static IContextMenu3 *menu3;

static WCHAR *wide(const char *s)
{
    int n = MultiByteToWideChar(CP_UTF8, 0, s, -1, NULL, 0);
    WCHAR *w = malloc(n * sizeof(WCHAR));
    MultiByteToWideChar(CP_UTF8, 0, s, -1, w, n);
    return w;
}

static void print_w(const WCHAR *w)
{
    int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, NULL, 0, NULL, NULL);
    char *s = malloc(n), *p;
    WideCharToMultiByte(CP_UTF8, 0, w, -1, s, n, NULL, NULL);
    for (p = s; *p; p++) if (*p == '\t' || *p == '\n' || *p == '\r') *p = ' ';
    fputs(s, stdout);
    free(s);
}

static void reg_text(const WCHAR *s, DWORD len, WCHAR also)
{
    for (; len; s++, len--)
    {
        if (*s < 32) printf("\\%03o", *s);
        else if (*s > 126) printf("\\x%04x", *s);
        else
        {
            if (*s == '\\' || *s == also || (also == ']' && *s == '[')) putchar('\\');
            putchar(*s);
        }
    }
}

static int reg_key(HKEY key, WCHAR *path, DWORD len)
{
    DWORD keys, values, size, i, j, n, type, bytes, most = 0;
    FILETIME t;
    WCHAR *name;
    BYTE *data;
    HKEY sub;
    if (RegQueryInfoKeyW(key, NULL, NULL, NULL, &keys, NULL, NULL, &values, NULL, &most, NULL, &t)) return 1;
    if (values || !keys)
    {
        name = malloc(16384 * sizeof(WCHAR));
        data = malloc(size = most + 64);
        printf("\n[");
        reg_text(path, len, ']');
        printf("] 1\n#time=%x%08x\n", (unsigned)t.dwHighDateTime, (unsigned)t.dwLowDateTime);
        for (i = 0; ; i++)
        {
            LSTATUS r;
            n = 16384;
            bytes = size;
            r = RegEnumValueW(key, i, name, &n, NULL, &type, data, &bytes);
            if (r == ERROR_MORE_DATA)
            {
                data = realloc(data, size = bytes + 64);
                i--;
                continue;
            }
            if (r == ERROR_NO_MORE_ITEMS) break;
            if (r) return 1;
            if (n) { putchar('"'); reg_text(name, n, '"'); printf("\"="); }
            else printf("@=");
            if ((type == REG_SZ || type == REG_EXPAND_SZ || type == REG_MULTI_SZ) && bytes >= 2 && !(bytes % 2) && !((WCHAR *)data)[bytes / 2 - 1])
            {
                if (type != REG_SZ) printf("str(%x):", (unsigned)type);
                putchar('"');
                reg_text((WCHAR *)data, bytes / 2 - 1, '"');
                printf("\"\n");
            }
            else if (type == REG_DWORD && bytes == 4) printf("dword:%08x\n", (unsigned)*(DWORD *)data);
            else
            {
                if (type == REG_BINARY) printf("hex:");
                else printf("hex(%x):", (unsigned)type);
                for (j = 0; j < bytes; j++) printf(j ? ",%02x" : "%02x", data[j]);
                putchar('\n');
            }
        }
        free(name);
        free(data);
    }
    for (i = 0; ; i++)
    {
        LSTATUS r;
        n = 256;
        if (len + n + 2 > 32768) return 1;
        r = RegEnumKeyExW(key, i, path + len + 1, &n, NULL, NULL, NULL, NULL);
        if (r == ERROR_NO_MORE_ITEMS) return 0;
        if (r) return 1;
        path[len] = '\\';
        /* Counters, not keys: Windows makes them up when asked. */
        if (!wcsicmp(path + len + 1, L"Perflib")) continue;
        /* A link leads to a key that is printed at its own place; one deleted just now is gone. */
        if (RegOpenKeyExW(key, path + len + 1, REG_OPTION_OPEN_LINK, KEY_READ | KEY_WOW64_64KEY, &sub)) continue;
        if (RegQueryValueExW(sub, L"SymbolicLinkValue", NULL, &type, NULL, NULL) || type != REG_LINK)
        {
            if (reg_key(sub, path, len + 1 + n)) return 1;
        }
        RegCloseKey(sub);
    }
}

static int registry(void)
{
    static const WCHAR *const parts[] = {L"Software", L"System\\CurrentControlSet\\Services", NULL, L"Software"};
    static WCHAR path[32768];
    HKEY key;
    int i;
    _setmode(_fileno(stdout), _O_BINARY);
    setvbuf(stdout, NULL, _IOFBF, 1 << 16);
    for (i = 0; i < 4; i++)
    {
        if (!parts[i]) { printf("\nHKCU\n"); continue; }
        wcscpy(path, parts[i]);
        if (RegOpenKeyExW(i < 2 ? HKEY_LOCAL_MACHINE : HKEY_CURRENT_USER, path, 0, KEY_READ | KEY_WOW64_64KEY, &key)) return 1;
        if (reg_key(key, path, wcslen(path))) return 1;
        RegCloseKey(key);
    }
    /* Without the last line the rest is missing. */
    printf("\nEND\n");
    return fflush(stdout) ? 1 : 0;
}

static LRESULT CALLBACK owner_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
    LRESULT r = 0;
    if (msg == WM_INITMENUPOPUP || msg == WM_DRAWITEM || msg == WM_MEASUREITEM || msg == WM_MENUCHAR)
    {
        if (menu3 && SUCCEEDED(IContextMenu3_HandleMenuMsg2(menu3, msg, wp, lp, &r))) return r;
        if (menu2 && SUCCEEDED(IContextMenu2_HandleMenuMsg(menu2, msg, wp, lp))) return 0;
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

/* ---- the request ---- */

struct request
{
    BOOL background;
    WCHAR **handlers, **files;
    int nhandlers, nfiles;
    WCHAR *clsid, *path, *label;
};

static void add(WCHAR ***list, int *n, const char *s)
{
    *list = realloc(*list, (*n + 1) * sizeof(WCHAR *));
    (*list)[(*n)++] = wide(s);
}

static void read_request(struct request *r)
{
    size_t cap = 65536, len = 0;
    char *buf = malloc(cap), *line, *next;
    DWORD got;
    HANDLE in = GetStdHandle(STD_INPUT_HANDLE);

    while (ReadFile(in, buf + len, cap - len - 1, &got, NULL) && got)
    {
        len += got;
        if (cap - len < 4096) buf = realloc(buf, cap *= 2);
    }
    buf[len] = 0;
    for (line = buf; line && *line; line = next)
    {
        char *a, *b;
        if ((next = strchr(line, '\n'))) *next++ = 0;
        if (line[0] == 'B') r->background = TRUE;
        else if (!strncmp(line, "H ", 2)) add(&r->handlers, &r->nhandlers, line + 2);
        else if (!strncmp(line, "F ", 2)) add(&r->files, &r->nfiles, line + 2);
        else if (!strncmp(line, "R ", 2) && (a = strchr(line, '\t')) && (b = strchr(a + 1, '\t')))
        {
            *a++ = 0;
            *b++ = 0;
            r->clsid = wide(line + 2);
            r->path = wide(a);
            r->label = wide(b);
        }
    }
    free(buf);
}

/* ---- the files as an object: a list of paths (CF_HDROP) and of shell names ---- */

struct data
{
    IDataObject iface;
    LONG ref;
    HGLOBAL drop, ids;
    CLIPFORMAT cf_ids;
};

static HRESULT WINAPI data_qi(IDataObject *iface, REFIID iid, void **out)
{
    if (IsEqualIID(iid, &IID_IUnknown) || IsEqualIID(iid, &IID_IDataObject))
    {
        *out = iface;
        IDataObject_AddRef(iface);
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI data_addref(IDataObject *iface) { return InterlockedIncrement(&((struct data *)iface)->ref); }
/* It lives as long as the program: some extensions release it once too often. */
static ULONG WINAPI data_release(IDataObject *iface) { return InterlockedDecrement(&((struct data *)iface)->ref); }

static HGLOBAL data_for(struct data *d, const FORMATETC *f)
{
    if (!(f->tymed & TYMED_HGLOBAL)) return NULL;
    if (f->cfFormat == CF_HDROP) return d->drop;
    if (f->cfFormat == d->cf_ids) return d->ids;
    return NULL;
}
static HRESULT WINAPI data_get(IDataObject *iface, FORMATETC *f, STGMEDIUM *m)
{
    HGLOBAL from = data_for((struct data *)iface, f), to;
    SIZE_T size;
    if (!from) return DV_E_FORMATETC;
    size = GlobalSize(from);
    if (!(to = GlobalAlloc(GMEM_MOVEABLE, size))) return E_OUTOFMEMORY;
    memcpy(GlobalLock(to), GlobalLock(from), size);
    GlobalUnlock(to);
    GlobalUnlock(from);
    m->tymed = TYMED_HGLOBAL;
    m->hGlobal = to;
    m->pUnkForRelease = NULL;
    return S_OK;
}
static HRESULT WINAPI data_gethere(IDataObject *iface, FORMATETC *f, STGMEDIUM *m) { return E_NOTIMPL; }
static HRESULT WINAPI data_query(IDataObject *iface, FORMATETC *f) { return data_for((struct data *)iface, f) ? S_OK : DV_E_FORMATETC; }
static HRESULT WINAPI data_canon(IDataObject *iface, FORMATETC *f, FORMATETC *out) { out->ptd = NULL; return DATA_S_SAMEFORMATETC; }
static HRESULT WINAPI data_set(IDataObject *iface, FORMATETC *f, STGMEDIUM *m, BOOL release) { return E_NOTIMPL; }
static HRESULT WINAPI data_enum(IDataObject *iface, DWORD dir, IEnumFORMATETC **out)
{
    struct data *d = (struct data *)iface;
    FORMATETC f[2] = {{CF_HDROP, NULL, DVASPECT_CONTENT, -1, TYMED_HGLOBAL}, {d->cf_ids, NULL, DVASPECT_CONTENT, -1, TYMED_HGLOBAL}};
    if (dir != DATADIR_GET) return E_NOTIMPL;
    return SHCreateStdEnumFmtEtc(d->ids ? 2 : 1, f, out);
}
static HRESULT WINAPI data_advise(IDataObject *iface, FORMATETC *f, DWORD a, IAdviseSink *s, DWORD *c) { return OLE_E_ADVISENOTSUPPORTED; }
static HRESULT WINAPI data_unadvise(IDataObject *iface, DWORD c) { return OLE_E_ADVISENOTSUPPORTED; }
static HRESULT WINAPI data_enumadvise(IDataObject *iface, IEnumSTATDATA **e) { return OLE_E_ADVISENOTSUPPORTED; }

static IDataObjectVtbl data_vtbl = {data_qi, data_addref, data_release, data_get, data_gethere, data_query, data_canon, data_set, data_enum, data_advise, data_unadvise, data_enumadvise};

static struct data *make_data(WCHAR **files, int n, LPITEMIDLIST folder, LPITEMIDLIST *items)
{
    struct data *d = calloc(1, sizeof(*d));
    SIZE_T size = sizeof(DROPFILES) + sizeof(WCHAR);
    DROPFILES *drop;
    WCHAR *p;
    int i;

    d->iface.lpVtbl = &data_vtbl;
    d->ref = 1;
    d->cf_ids = RegisterClipboardFormatW(L"Shell IDList Array");
    for (i = 0; i < n; i++) size += (wcslen(files[i]) + 1) * sizeof(WCHAR);
    d->drop = GlobalAlloc(GHND, size);
    drop = GlobalLock(d->drop);
    drop->pFiles = sizeof(*drop);
    drop->fWide = TRUE;
    for (p = (WCHAR *)(drop + 1), i = 0; i < n; i++)
    {
        wcscpy(p, files[i]);
        p += wcslen(p) + 1;
    }
    GlobalUnlock(d->drop);

    if (folder)
    {
        UINT head = sizeof(UINT) * (n + 2), at = head + ILGetSize(folder);
        CIDA *ida;
        size = at;
        for (i = 0; i < n; i++) size += ILGetSize(items[i]);
        d->ids = GlobalAlloc(GHND, size);
        ida = GlobalLock(d->ids);
        ida->cidl = n;
        ida->aoffset[0] = head;
        memcpy((char *)ida + head, folder, ILGetSize(folder));
        for (i = 0; i < n; i++)
        {
            ida->aoffset[i + 1] = at;
            memcpy((char *)ida + at, items[i], ILGetSize(items[i]));
            at += ILGetSize(items[i]);
        }
        GlobalUnlock(d->ids);
    }
    return d;
}

/* The key of the class, which extensions rarely look at. */
static HKEY class_key(const struct request *r)
{
    const WCHAR *name = L"*";
    HKEY key = NULL;
    if (r->background) name = L"Directory\\Background";
    else if (GetFileAttributesW(r->files[0]) & FILE_ATTRIBUTE_DIRECTORY) name = L"Directory";
    RegOpenKeyExW(HKEY_CLASSES_ROOT, name, 0, KEY_READ, &key);
    return key;
}

/* ---- one extension ---- */

static IContextMenu *open_handler(const WCHAR *clsid, LPITEMIDLIST folder, struct data *d, HKEY key, BOOL background)
{
    IShellExtInit *init;
    IContextMenu *menu = NULL;
    IUnknown *unk;
    CLSID id;

    if (FAILED(CLSIDFromString(clsid, &id))) return NULL;
    if (FAILED(CoCreateInstance(&id, NULL, CLSCTX_INPROC_SERVER, &IID_IUnknown, (void **)&unk))) return NULL;
    if (SUCCEEDED(IUnknown_QueryInterface(unk, &IID_IShellExtInit, (void **)&init)))
    {
        HRESULT hr = IShellExtInit_Initialize(init, folder, background ? NULL : &d->iface, key);
        IShellExtInit_Release(init);
        if (FAILED(hr))
        {
            IUnknown_Release(unk);
            return NULL;
        }
    }
    if (FAILED(IUnknown_QueryInterface(unk, &IID_IContextMenu, (void **)&menu))) menu = NULL;
    IUnknown_Release(unk);
    return menu;
}

static void take_menu(IContextMenu *menu)
{
    menu2 = NULL;
    menu3 = NULL;
    IContextMenu_QueryInterface(menu, &IID_IContextMenu3, (void **)&menu3);
    if (!menu3) IContextMenu_QueryInterface(menu, &IID_IContextMenu2, (void **)&menu2);
}

static void drop_menu(void)
{
    if (menu2) IContextMenu2_Release(menu2);
    if (menu3) IContextMenu3_Release(menu3);
    menu2 = NULL;
    menu3 = NULL;
}

/* The text of an entry, asked from the extension when it draws the entry itself. */
static void item_text(IContextMenu *menu, HMENU h, int i, MENUITEMINFOW *mi, WCHAR *text, int len)
{
    text[0] = 0;
    mi->cbSize = sizeof(*mi);
    mi->fMask = MIIM_STRING | MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_BITMAP | MIIM_CHECKMARKS;
    mi->dwTypeData = text;
    mi->cch = len;
    if (!GetMenuItemInfoW(h, i, TRUE, mi)) memset(mi, 0, sizeof(*mi));
    text[len - 1] = 0;
    if (!text[0] && !(mi->fType & MFT_SEPARATOR) && mi->wID >= FIRST && mi->wID <= LAST)
    {
        IContextMenu_GetCommandString(menu, mi->wID - FIRST, GCS_HELPTEXTW, NULL, (char *)text, len);
        text[len - 1] = 0;
    }
}

static void print_picture(HBITMAP bmp)
{
    BITMAPINFO info = {{sizeof(BITMAPINFOHEADER)}};
    BITMAP b;
    HDC dc;
    DWORD *px;
    int i, n;
    BOOL alpha = FALSE;

    if ((ULONG_PTR)bmp <= 12 || !GetObjectW(bmp, sizeof(b), &b)) return; /* none, or HBMMENU_* */
    if (b.bmWidth < 8 || b.bmHeight < 8 || b.bmWidth > 48 || b.bmHeight > 48) return;
    n = b.bmWidth * b.bmHeight;
    px = calloc(n, 4);
    info.bmiHeader.biWidth = b.bmWidth;
    info.bmiHeader.biHeight = -b.bmHeight;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    dc = GetDC(NULL);
    if (GetDIBits(dc, bmp, 0, b.bmHeight, px, &info, DIB_RGB_COLORS))
    {
        /* Without transparency of its own the colour of the first corner is the background. */
        DWORD back = px[0] & 0xffffff;
        for (i = 0; i < n; i++) if (px[i] >> 24) alpha = TRUE;
        printf("\t%dx%d:", (int)b.bmWidth, (int)b.bmHeight);
        for (i = 0; i < n; i++)
        {
            DWORD a = alpha ? px[i] >> 24 : (px[i] & 0xffffff) == back ? 0 : 255;
            DWORD c[3] = {(px[i] >> 16) & 255, (px[i] >> 8) & 255, px[i] & 255};
            int k;
            if (alpha && a) for (k = 0; k < 3; k++) c[k] = min(255, c[k] * 255 / a); /* premultiplied in menus */
            printf("%02x%02x%02x%02x", (unsigned)c[0], (unsigned)c[1], (unsigned)c[2], (unsigned)a);
        }
    }
    ReleaseDC(NULL, dc);
    free(px);
}

static void print_menu(IContextMenu *menu, HMENU h, int depth)
{
    int i, n = GetMenuItemCount(h);
    WCHAR text[1024];

    for (i = 0; i < n; i++)
    {
        MENUITEMINFOW mi;
        item_text(menu, h, i, &mi, text, ARRAYSIZE(text));
        printf("E\t%d\t%d\t%s%s%s%s\t", depth, i, mi.fState & (MFS_DISABLED | MFS_GRAYED) ? "g" : "", mi.fState & MFS_CHECKED ? "c" : "",
               mi.fType & MFT_SEPARATOR ? "l" : "", mi.hSubMenu ? "m" : "");
        print_w(text);
        print_picture(mi.hbmpItem ? mi.hbmpItem : mi.hbmpUnchecked);
        putchar('\n');
        if (mi.hSubMenu && depth < DEEPEST)
        {
            SendMessageW(owner, WM_INITMENUPOPUP, (WPARAM)mi.hSubMenu, MAKELPARAM(i, FALSE));
            print_menu(menu, mi.hSubMenu, depth + 1);
        }
    }
}

/* The command at 2/0/1, if it still reads as it did when the menu was shown. */
static int find_command(IContextMenu *menu, HMENU h, const WCHAR *path, const WCHAR *label)
{
    WCHAR text[1024];
    MENUITEMINFOW mi;

    for (;;)
    {
        WCHAR *end;
        int i = wcstol(path, &end, 10);
        if (end == path || i < 0 || i >= GetMenuItemCount(h)) return -1;
        item_text(menu, h, i, &mi, text, ARRAYSIZE(text));
        if (!*end) break;
        if (!mi.hSubMenu) return -1;
        SendMessageW(owner, WM_INITMENUPOPUP, (WPARAM)mi.hSubMenu, MAKELPARAM(i, FALSE));
        h = mi.hSubMenu;
        path = end + 1;
    }
    for (WCHAR *p = text; *p; p++) if (*p == '\t' || *p == '\n' || *p == '\r') *p = ' ';
    if (mi.hSubMenu || (mi.fType & MFT_SEPARATOR) || (mi.fState & (MFS_DISABLED | MFS_GRAYED)) || wcscmp(text, label)) return -1;
    if (mi.wID < FIRST || mi.wID > LAST) return -1;
    return mi.wID - FIRST;
}

static BOOL CALLBACK any_window(HWND hwnd, LPARAM found)
{
    DWORD pid;
    GetWindowThreadProcessId(hwnd, &pid);
    if (pid == GetCurrentProcessId() && IsWindowVisible(hwnd)) *(BOOL *)found = TRUE;
    return TRUE;
}

/* Windows of the extension live in this process. */
static void pump(void)
{
    ULONGLONG until = GetTickCount64() + PUMP_MS;
    for (;;)
    {
        MSG msg;
        BOOL found = FALSE;
        while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE))
        {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        EnumWindows(any_window, (LPARAM)&found);
        if (found) until = GetTickCount64() + PUMP_MS;
        else if (GetTickCount64() >= until) return;
        MsgWaitForMultipleObjects(0, NULL, FALSE, 100, QS_ALLINPUT);
    }
}

static int run_command(IContextMenu *menu, int command, const WCHAR *folder)
{
    CMINVOKECOMMANDINFOEX ci = {sizeof(ci)};
    char dir[MAX_PATH * 3] = "";
    HRESULT hr;

    WideCharToMultiByte(CP_ACP, 0, folder, -1, dir, sizeof(dir), NULL, NULL);
    ci.fMask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
    ci.hwnd = owner;
    ci.lpVerb = MAKEINTRESOURCEA(command);
    ci.lpVerbW = MAKEINTRESOURCEW(command);
    ci.lpDirectory = dir;
    ci.lpDirectoryW = folder;
    ci.nShow = SW_SHOWNORMAL;
    GetCursorPos(&ci.ptInvoke);
    hr = IContextMenu_InvokeCommand(menu, (CMINVOKECOMMANDINFO *)&ci);
    if (FAILED(hr)) fprintf(stderr, "InvokeCommand: %08lx\n", (unsigned long)hr);
    pump();
    return FAILED(hr) ? 3 : 0;
}

int wmain(int argc, WCHAR **argv)
{
    WNDCLASSW wc = {0};
    struct request r = {0};
    LPITEMIDLIST folder = NULL, *items;
    WCHAR dir[32768];
    struct data *d;
    HKEY key;
    int i, result = 0;
    BOOL run = argc > 1 && !wcscmp(argv[1], L"run");

    if (argc > 1 && !wcscmp(argv[1], L"registry")) return registry();
    if (!run && (argc < 2 || wcscmp(argv[1], L"list"))) return 1;
    read_request(&r);
    if (!r.nfiles || (run && !r.clsid)) return 1;
    if (FAILED(OleInitialize(NULL))) return 1;
    wc.lpfnWndProc = owner_proc;
    wc.hInstance = GetModuleHandleW(NULL);
    wc.lpszClassName = L"FavorShellMenu";
    RegisterClassW(&wc);
    owner = CreateWindowExW(WS_EX_TOOLWINDOW, wc.lpszClassName, L"", WS_POPUP, 0, 0, 1, 1, NULL, NULL, wc.hInstance, NULL);

    lstrcpynW(dir, r.files[0], ARRAYSIZE(dir));
    if (!r.background)
    {
        WCHAR *s = wcsrchr(dir, '\\');
        if (s) s[s > dir && s[-1] == ':' ? 1 : 0] = 0;
    }
    items = calloc(r.nfiles, sizeof(*items));
    if (SUCCEEDED(SHParseDisplayName(dir, NULL, &folder, 0, NULL)))
        for (i = 0; i < r.nfiles && !r.background; i++)
        {
            LPITEMIDLIST full;
            if (FAILED(SHParseDisplayName(r.files[i], NULL, &full, 0, NULL)))
            {
                folder = NULL; /* the list of paths is enough for most */
                break;
            }
            items[i] = ILFindLastID(full);
        }
    d = make_data(r.files, r.nfiles, r.background ? NULL : folder, items);
    key = class_key(&r);
    if (run) result = 2;

    for (i = 0; i < r.nhandlers; i++)
    {
        IContextMenu *menu;
        HMENU h;
        if (run && wcsicmp(r.handlers[i], r.clsid)) continue;
        if (!run)
        {
            printf("H\t");
            print_w(r.handlers[i]);
            putchar('\n');
            fflush(stdout);
        }
        if ((menu = open_handler(r.handlers[i], folder, d, key, r.background)))
        {
            h = CreatePopupMenu();
            take_menu(menu);
            if (SUCCEEDED(IContextMenu_QueryContextMenu(menu, h, 0, FIRST, LAST, CMF_NORMAL)))
            {
                SendMessageW(owner, WM_INITMENUPOPUP, (WPARAM)h, 0);
                if (!run) print_menu(menu, h, 0);
                else
                {
                    int command = find_command(menu, h, r.path, r.label);
                    result = command < 0 ? 2 : run_command(menu, command, dir);
                }
            }
            drop_menu();
            DestroyMenu(h);
            IContextMenu_Release(menu);
        }
        if (!run)
        {
            printf("D\t");
            print_w(r.handlers[i]);
            putchar('\n');
            fflush(stdout);
        }
    }
    fflush(stdout);
    /* Not through the libraries of the programs once more. */
    TerminateProcess(GetCurrentProcess(), result);
    return result;
}
