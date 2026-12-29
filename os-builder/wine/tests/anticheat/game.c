#include <stdio.h>
#include <windows.h>
int main(void)
{
    char v[64] = "-"; HMODULE m; const char *(*who)(void); long (*direct)(void);
    GetEnvironmentVariableA("PROTON_EAC_LAUNCHER_PROCESS", v, sizeof(v));
    m = LoadLibraryA(".\\easyanticheat_x64.dll");
    who = m ? (void *)GetProcAddress(m, "who") : NULL; direct = m ? (void *)GetProcAddress(m, "direct") : NULL;
    { FILE *f = fopen("ran.txt", "w"); if (f) { fprintf(f, "%s\n", GetCommandLineA()); fclose(f); } }
    printf("game: %s | eac=%s launcher=%s", GetCommandLineA(), who ? who() : "none", v);
    if (who && who()[0] == 'b') { long a = direct(), b = direct(); printf(" direct=%d", a > 0 && a == b); }
    printf(" delay=%d\n", (Sleep(1), 1)); fflush(stdout);
    return 0;
}
