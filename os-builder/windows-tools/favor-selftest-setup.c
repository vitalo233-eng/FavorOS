/* An installer for trying the undo of an installation (favor-win undo-install): a folder, a
 * shortcut, a class with a menu entry, an entry for the start and one in the list of programs.
 * A part of it goes on after the first process has ended, as many installers do.
 *   x86_64-w64-mingw32-gcc -O2 -s -municode -mwindows -o setup.exe favor-selftest-setup.c -lole32 -lshell32 -luuid */
#define COBJMACROS
#include <windows.h>
#include <shlobj.h>
#include <wchar.h>

/* By this favor-pe knows an installer. */
__attribute__((used)) static const char kind[] = "NullsoftInst";

#define DIR L"C:\\Program Files\\Favor Selftest"
#define CLASS L"{5A1F0E52-7C0B-4E1B-9B0E-FA70F05E57E2}"

static void put(const WCHAR *name, const char *text)
{
    DWORD n;
    HANDLE f = CreateFileW(name, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL);
    WriteFile(f, text, strlen(text), &n, NULL);
    CloseHandle(f);
}

static void set(HKEY root, const WCHAR *key, const WCHAR *name, DWORD type, const void *data, DWORD size)
{
    RegSetKeyValueW(root, key, name, type, data, size);
}

static void text(HKEY root, const WCHAR *key, const WCHAR *name, const WCHAR *data)
{
    set(root, key, name, REG_SZ, data, (wcslen(data) + 1) * sizeof(WCHAR));
}

static void shortcut(void)
{
    WCHAR path[MAX_PATH];
    IShellLinkW *l;
    IPersistFile *f;
    CoInitialize(NULL);
    SHGetFolderPathW(NULL, CSIDL_COMMON_PROGRAMS, NULL, 0, path);
    wcscat(path, L"\\Favor Selftest");
    CreateDirectoryW(path, NULL);
    wcscat(path, L"\\Favor Selftest.lnk");
    CoCreateInstance(&CLSID_ShellLink, NULL, CLSCTX_INPROC_SERVER, &IID_IShellLinkW, (void **)&l);
    IShellLinkW_SetPath(l, DIR L"\\app.exe");
    IShellLinkW_QueryInterface(l, &IID_IPersistFile, (void **)&f);
    IPersistFile_Save(f, path, TRUE);
}

int WINAPI wWinMain(HINSTANCE inst, HINSTANCE prev, WCHAR *args, int show)
{
    WCHAR me[MAX_PATH], line[MAX_PATH + 16];
    STARTUPINFOW si = {sizeof(si)};
    PROCESS_INFORMATION pi;
    BYTE bytes[40];
    DWORD one = 1, i;
    GetModuleFileNameW(NULL, me, MAX_PATH);
    if (wcsstr(args, L"second"))
    {
        Sleep(3000);
        CopyFileW(me, DIR L"\\app.exe", FALSE);
        shortcut();
        text(HKEY_LOCAL_MACHINE, L"Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\FavorSelftest", L"DisplayName", L"Favor Selftest 1.0");
        text(HKEY_LOCAL_MACHINE, L"Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\FavorSelftest", L"UninstallString", DIR L"\\missing.exe");
        return 0;
    }
    CreateDirectoryW(DIR, NULL);
    CreateDirectoryW(DIR L"\\lib", NULL);
    CreateDirectoryW(DIR L"\\Пустая", NULL);
    put(DIR L"\\lib\\a.dll", "a");
    put(DIR L"\\settings.ini", "one");
    for (i = 0; i < sizeof(bytes); i++) bytes[i] = i;
    text(HKEY_LOCAL_MACHINE, L"Software\\Classes\\CLSID\\" CLASS L"\\InprocServer32", NULL, DIR L"\\lib\\a.dll");
    text(HKEY_LOCAL_MACHINE, L"Software\\Classes\\*\\shellex\\ContextMenuHandlers\\FavorSelftest", NULL, CLASS);
    text(HKEY_LOCAL_MACHINE, L"Software\\Microsoft\\Windows\\CurrentVersion\\Run", L"FavorSelftest", DIR L"\\app.exe");
    text(HKEY_CURRENT_USER, L"Software\\Favor Selftest [1]", L"Путь \"x\"", DIR);
    set(HKEY_CURRENT_USER, L"Software\\Favor Selftest [1]", L"expand", REG_EXPAND_SZ, L"%ProgramFiles%\\x", 17 * 2);
    set(HKEY_CURRENT_USER, L"Software\\Favor Selftest [1]", L"many", REG_MULTI_SZ, L"a\0b\0", 5 * 2);
    set(HKEY_CURRENT_USER, L"Software\\Favor Selftest [1]", L"bytes", REG_BINARY, bytes, sizeof(bytes));
    set(HKEY_CURRENT_USER, L"Software\\Favor Selftest [1]\\Настройки", L"n", REG_DWORD, &one, 4);
    swprintf(line, MAX_PATH + 16, L"\"%ls\" second", me);
    CreateProcessW(NULL, line, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi);
    return 0;
}
