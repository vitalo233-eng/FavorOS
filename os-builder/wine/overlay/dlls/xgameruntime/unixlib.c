/*
 * Xbox Game runtime Library - unix side: xodus-service client
 *
 * Copyright 2026 FavorOS
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 *
 * This library is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 * Lesser General Public License for more details.
 *
 * You should have received a copy of the GNU Lesser General Public
 * License along with this library; if not, write to the Free Software
 * Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301, USA
 */

#if 0
#pragma makedep unix
#endif

#include "config.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/time.h>

#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winternl.h"
#include "wine/debug.h"

#include "unixlib.h"

WINE_DEFAULT_DEBUG_CHANNEL(gdkc);

#define XML_MAGIC 0x58445358u

static BOOL write_all( int fd, const void *buf, size_t len )
{
    const char *p = buf;
    while (len)
    {
        ssize_t n = send( fd, p, len, MSG_NOSIGNAL );
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return FALSE;
        p += n;
        len -= n;
    }
    return TRUE;
}

static BOOL read_all( int fd, void *buf, size_t len )
{
    char *p = buf;
    while (len)
    {
        ssize_t n = recv( fd, p, len, 0 );
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return FALSE;
        p += n;
        len -= n;
    }
    return TRUE;
}

static int connect_service(void)
{
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    struct timeval tv = { .tv_sec = 60 };
    const char *path = getenv( "XODUS_SOCKET" ), *dir;
    int fd;

    if (path && *path) snprintf( addr.sun_path, sizeof(addr.sun_path), "%s", path );
    else if ((dir = getenv( "XDG_RUNTIME_DIR" )) && *dir)
        snprintf( addr.sun_path, sizeof(addr.sun_path), "%s/xodus.sock", dir );
    else
        snprintf( addr.sun_path, sizeof(addr.sun_path), "/run/user/%u/xodus.sock", (unsigned)getuid() );

    if ((fd = socket( AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0 )) < 0) return -1;
    setsockopt( fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv) );
    setsockopt( fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv) );
    if (connect( fd, (struct sockaddr *)&addr, sizeof(addr) ) < 0)
    {
        WARN( "can't connect to %s: %s\n", addr.sun_path, strerror( errno ) );
        close( fd );
        return -1;
    }
    return fd;
}

static NTSTATUS xodus_call( void *args )
{
    struct xodus_call_params *params = args;
    unsigned char header[8];
    UINT32 magic = XML_MAGIC, len;
    UINT16 type, size;
    int fd;

    if (params->request_len > 0xffff || !params->response_size) return STATUS_INVALID_PARAMETER;
    if ((fd = connect_service()) < 0) return STATUS_PORT_DISCONNECTED;

    type = params->type;
    size = params->request_len;
    memcpy( header, &magic, 4 );
    memcpy( header + 4, &type, 2 );
    memcpy( header + 6, &size, 2 );
    if (!write_all( fd, header, 8 ) || !write_all( fd, params->request, params->request_len ) ||
        !read_all( fd, header, 8 ))
    {
        close( fd );
        return STATUS_PIPE_BROKEN;
    }
    memcpy( &size, header + 6, 2 );
    len = size;
    if (len + 1 > params->response_size)
    {
        close( fd );
        return STATUS_BUFFER_TOO_SMALL;
    }
    if (!read_all( fd, params->response, len ))
    {
        close( fd );
        return STATUS_PIPE_BROKEN;
    }
    close( fd );
    params->response[len] = 0;
    *params->response_len = len;
    return STATUS_SUCCESS;
}

const unixlib_entry_t __wine_unix_call_funcs[] =
{
    xodus_call,
};

C_ASSERT( ARRAYSIZE(__wine_unix_call_funcs) == unix_funcs_count );

#ifdef _WIN64

typedef ULONG PTR32;

static NTSTATUS wow64_xodus_call( void *args )
{
    struct
    {
        UINT32 type;
        PTR32 request;
        UINT32 request_len;
        PTR32 response;
        UINT32 response_size;
        PTR32 response_len;
    } const *params32 = args;

    struct xodus_call_params params =
    {
        params32->type,
        ULongToPtr( params32->request ),
        params32->request_len,
        ULongToPtr( params32->response ),
        params32->response_size,
        ULongToPtr( params32->response_len ),
    };

    return xodus_call( &params );
}

const unixlib_entry_t __wine_unix_call_wow64_funcs[] =
{
    wow64_xodus_call,
};

C_ASSERT( ARRAYSIZE(__wine_unix_call_wow64_funcs) == unix_funcs_count );

#endif /* _WIN64 */
