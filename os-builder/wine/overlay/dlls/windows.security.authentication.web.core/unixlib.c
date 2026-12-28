/*
 * FavorOS WAM unix side: xodus-service AF_UNIX client
 *
 * Copyright 2026 FavorOS Contributors
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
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
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/time.h>

#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winternl.h"
#include "wine/debug.h"

#include "unixlib.h"

WINE_DEFAULT_DEBUG_CHANNEL(webauthcore);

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

static int connect_service( void )
{
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    struct timeval tv = { .tv_sec = 30 };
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
        TRACE( "xodus-service unavailable at %s: %s\n", addr.sun_path, strerror( errno ) );
        close( fd );
        return -1;
    }
    return fd;
}

static NTSTATUS wam_xodus_call( void *args )
{
    struct wam_xodus_params *params = args;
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

static NTSTATUS wam_read_file( void *args )
{
    struct wam_read_file_params *params = args;
    char expected_prefix[256];
    const char *dir;
    struct stat st;
    int fd;
    size_t total = 0;

    if (!params->path || !params->bytes_read) return STATUS_INVALID_PARAMETER;
    dir = getenv( "XDG_RUNTIME_DIR" );
    if (dir && *dir)
        snprintf( expected_prefix, sizeof(expected_prefix), "%s/xodus-", dir );
    else
        snprintf( expected_prefix, sizeof(expected_prefix), "/run/user/%u/xodus-", (unsigned)getuid() );
    if (strncmp( params->path, expected_prefix, strlen(expected_prefix) ) != 0 ||
        strstr( params->path, ".." ) != NULL)
        return STATUS_ACCESS_DENIED;

    fd = open( params->path, O_RDONLY | O_CLOEXEC );
    if (fd < 0) return STATUS_OBJECT_NAME_NOT_FOUND;
    if (fstat( fd, &st ) < 0 || st.st_size <= 0 || st.st_size > 16 * 1024 * 1024)
    {
        close( fd );
        return STATUS_UNSUCCESSFUL;
    }
    *params->bytes_read = (UINT32)st.st_size;
    if (!params->buffer || params->buffer_size < (UINT32)st.st_size)
    {
        close( fd );
        return STATUS_BUFFER_TOO_SMALL;
    }
    while (total < (size_t)st.st_size)
    {
        ssize_t n = read( fd, params->buffer + total, (size_t)st.st_size - total );
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { close( fd ); return STATUS_UNSUCCESSFUL; }
        total += (size_t)n;
    }
    close( fd );
    *params->bytes_read = (UINT32)total;
    return STATUS_SUCCESS;
}

const unixlib_entry_t __wine_unix_call_funcs[] =
{
    wam_xodus_call,
    wam_read_file,
};

C_ASSERT( ARRAYSIZE(__wine_unix_call_funcs) == wam_unix_funcs_count );

#ifdef _WIN64

typedef ULONG PTR32;

static NTSTATUS wow64_wam_xodus_call( void *args )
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

    struct wam_xodus_params params =
    {
        params32->type,
        ULongToPtr( params32->request ),
        params32->request_len,
        ULongToPtr( params32->response ),
        params32->response_size,
        ULongToPtr( params32->response_len ),
    };

    return wam_xodus_call( &params );
}

static NTSTATUS wow64_wam_read_file( void *args )
{
    struct
    {
        PTR32 path;
        PTR32 buffer;
        UINT32 buffer_size;
        PTR32 bytes_read;
    } const *params32 = args;

    struct wam_read_file_params params =
    {
        ULongToPtr( params32->path ),
        ULongToPtr( params32->buffer ),
        params32->buffer_size,
        ULongToPtr( params32->bytes_read ),
    };

    return wam_read_file( &params );
}

const unixlib_entry_t __wine_unix_call_wow64_funcs[] =
{
    wow64_wam_xodus_call,
    wow64_wam_read_file,
};

C_ASSERT( ARRAYSIZE(__wine_unix_call_wow64_funcs) == wam_unix_funcs_count );

#endif
