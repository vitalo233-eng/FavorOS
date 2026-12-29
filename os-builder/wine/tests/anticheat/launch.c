#include <stdio.h>
#include <windows.h>
int main(int argc, char **argv)
{
    char v[64] = "-"; STARTUPINFOA si = {sizeof(si)}; PROCESS_INFORMATION pi; HMODULE m; const char *(*who)(void);
    char cmd[] = "game.exe from-launcher";
    GetEnvironmentVariableA("PROTON_EAC_LAUNCHER_PROCESS", v, sizeof(v));
    m = LoadLibraryA(".\\easyanticheat_x64.dll"); who = m ? (void *)GetProcAddress(m, "who") : NULL;
    printf("launcher itself: eac=%s mark=%s\n", who ? who() : "none", v); fflush(stdout);
    if (!CreateProcessA(NULL, cmd, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi)) return 1;
    WaitForSingleObject(pi.hProcess, 10000); return 0;
}
