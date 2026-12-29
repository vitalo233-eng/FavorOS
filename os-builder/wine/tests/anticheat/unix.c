#include "config.h"
#include <stdarg.h>
#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winternl.h"
#include "wine/unixlib.h"
static long native(void)
{
    long ret;   /* getppid, in this library and not in libc */
    __asm__ volatile( "syscall" : "=a" (ret) : "0" (110L) : "rcx", "r11", "memory" );
    return ret;
}
static NTSTATUS get( void *args ) { *(void **)args = native; return 0; }
const unixlib_entry_t __wine_unix_call_funcs[] = { get };
