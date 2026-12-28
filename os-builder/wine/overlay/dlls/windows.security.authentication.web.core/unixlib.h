/*
 * FavorOS WAM unixlib interface for xodus-service
 */

#ifndef __WAM_UNIXLIB_H__
#define __WAM_UNIXLIB_H__

#include <stdarg.h>
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "wine/unixlib.h"

struct wam_xodus_params
{
    UINT32 type;
    const char *request;
    UINT32 request_len;
    char *response;
    UINT32 response_size;
    UINT32 *response_len;
};

struct wam_read_file_params
{
    const char *path;
    BYTE *buffer;
    UINT32 buffer_size;
    UINT32 *bytes_read;
};

enum wam_unix_funcs
{
    unix_wam_xodus_call,
    unix_wam_read_file,
    wam_unix_funcs_count
};

#endif
