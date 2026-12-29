#include <windows.h>
__declspec(dllexport) const char *who(void) { return "native"; }
__declspec(dllexport) long direct(void) { return -2; }
