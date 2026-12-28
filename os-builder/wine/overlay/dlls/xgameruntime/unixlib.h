/*
 * Xbox Game runtime Library - unix side interface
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

#ifndef __XGAMERUNTIME_UNIXLIB_H
#define __XGAMERUNTIME_UNIXLIB_H

#include "wine/unixlib.h"

/* xodus-service message types (xodus/proto/xodus/common.proto) */
#define XODUS_MSA_TOKEN_REQUEST           3
#define XODUS_XBL_USER_REQUEST            5
#define XODUS_XBL_TOKEN_REQUEST           7
#define XODUS_STORE_PRODUCT_QUERY_REQUEST 25

/* One request/response round trip over $XDG_RUNTIME_DIR/xodus.sock (XML framing). */
struct xodus_call_params
{
    UINT32 type;
    const char *request;
    UINT32 request_len;
    char *response;        /* NUL terminated on success */
    UINT32 response_size;
    UINT32 *response_len;
};

enum xgameruntime_funcs
{
    unix_xodus_call,
    unix_funcs_count,
};

#endif
