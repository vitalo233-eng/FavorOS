#include <windows.h>
int main(int argc, char **argv)
{
    STARTUPINFOA si = {sizeof(si)}; PROCESS_INFORMATION pi;
    if (!CreateProcessA(NULL, argv[1], NULL, NULL, TRUE, 0, NULL, NULL, &si, &pi)) return 1;
    WaitForSingleObject(pi.hProcess, 20000); return 0;
}
