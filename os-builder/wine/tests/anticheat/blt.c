#include <stdarg.h>
#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "wine/unixlib.h"
__declspec(dllexport) const char *who(void) { return "builtin"; }
/* a function of the Linux library is called without going through the dispatcher, as the bridge does */
__declspec(dllexport) long direct(void)
{
    long (__attribute__((sysv_abi)) *f)(void) = NULL;
    if (__wine_unix_call( __wine_unixlib_handle, 0, &f )) return -3;
    return f();
}
BOOL WINAPI DllMain( HINSTANCE inst, DWORD reason, void *r )
{
    if (reason == DLL_PROCESS_ATTACH) return !__wine_init_unix_call();
    return TRUE;
}
