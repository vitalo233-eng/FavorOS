/*
 * favor-netbridge.exe — FavorOS: a network adapter run by a Windows driver (USB Wi-Fi /
 * Ethernet adapters in Windows mode) as a Linux network interface (task 58.6). Runs in Wine
 * over ndisuio.sys (LiberNT, standard driver set); `favor-win device-bridge` holds the Linux
 * side, a tap interface.
 *
 *   favor-netbridge.exe list            adapters: "device\tdescription" per line
 *   favor-netbridge.exe bridge DEVICE   frames on stdin/stdout
 *
 * Frames: type (1 byte), length (2 bytes, little endian), payload.
 *   both ways: 0 Ethernet frame
 *   bridge -> host: 2 error text, 3 MAC address (6 bytes)
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#include <windows.h>
#include <winioctl.h>
#include <stdio.h>

#define FILE_DEVICE_NETWORK_ 0x12
#define IOCTL_NDISUIO_OPEN_DEVICE     CTL_CODE(FILE_DEVICE_NETWORK_, 0x200, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_NDISUIO_QUERY_OID_VALUE CTL_CODE(FILE_DEVICE_NETWORK_, 0x201, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_NDISUIO_QUERY_BINDING   CTL_CODE(FILE_DEVICE_NETWORK_, 0x203, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_NDISUIO_BIND_WAIT       CTL_CODE(FILE_DEVICE_NETWORK_, 0x204, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_NDISUIO_SET_OID_VALUE   CTL_CODE(FILE_DEVICE_NETWORK_, 0x205, METHOD_BUFFERED, FILE_ANY_ACCESS)

#define OID_802_3_CURRENT_ADDRESS     0x01010102
#define OID_GEN_CURRENT_PACKET_FILTER 0x0001010E

typedef struct { ULONG BindingIndex, DeviceNameOffset, DeviceNameLength, DeviceDescrOffset, DeviceDescrLength; } QUERY_BINDING;
typedef struct { ULONG Oid; UCHAR Data[16]; } OID_BUF;

static HANDLE in_h, out_h, dev;
static CRITICAL_SECTION out_lock;

static BOOL read_all( HANDLE h, void *buf, DWORD len )
{
    BYTE *p = buf;
    DWORD got;
    while (len)
    {
        if (!ReadFile( h, p, len, &got, NULL ) || !got) return FALSE;
        p += got;
        len -= got;
    }
    return TRUE;
}

static void send_frame( BYTE type, const void *data, WORD len )
{
    BYTE head[3] = { type, (BYTE)len, (BYTE)(len >> 8) };
    DWORD put;
    EnterCriticalSection( &out_lock );
    WriteFile( out_h, head, 3, &put, NULL );
    if (len) WriteFile( out_h, data, len, &put, NULL );
    LeaveCriticalSection( &out_lock );
}

static void fail( const char *what )
{
    char msg[256];
    snprintf( msg, sizeof(msg), "%s (error %lu)", what, GetLastError() );
    send_frame( 2, msg, (WORD)strlen( msg ) );
}

static HANDLE open_uio( void )
{
    DWORD ret;
    HANDLE h = CreateFileW( L"\\\\.\\Ndisuio", GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING,
                            FILE_ATTRIBUTE_NORMAL, NULL );
    if (h != INVALID_HANDLE_VALUE) DeviceIoControl( h, IOCTL_NDISUIO_BIND_WAIT, NULL, 0, NULL, 0, &ret, NULL );
    return h;
}

static int list_adapters( void )
{
    BYTE buf[2048];
    DWORD ret, i;
    HANDLE h = open_uio();

    if (h == INVALID_HANDLE_VALUE) return 1;
    for (i = 0; i < 64; i++)
    {
        QUERY_BINDING *q = (QUERY_BINDING *)buf;
        memset( buf, 0, sizeof(buf) );
        q->BindingIndex = i;
        if (!DeviceIoControl( h, IOCTL_NDISUIO_QUERY_BINDING, q, sizeof(*q), buf, sizeof(buf), &ret, NULL )) break;
        printf( "%.*ls\t%.*ls\n", (int)(q->DeviceNameLength / sizeof(WCHAR)), (WCHAR *)(buf + q->DeviceNameOffset),
                (int)(q->DeviceDescrLength / sizeof(WCHAR)), (WCHAR *)(buf + q->DeviceDescrOffset) );
    }
    fflush( stdout );
    CloseHandle( h );
    return 0;
}

/* adapter -> host */
static DWORD WINAPI adapter_reader( void *arg )
{
    BYTE buf[2048];
    DWORD got;
    for (;;)
    {
        if (!ReadFile( dev, buf, sizeof(buf), &got, NULL ))
        {
            fail( "receiving from the adapter failed" );
            ExitProcess( 1 );
        }
        if (got) send_frame( 0, buf, (WORD)got );
    }
    return 0;
}

int wmain( int argc, WCHAR **argv )
{
    OID_BUF oid;
    BYTE head[3], buf[65536];
    DWORD ret, put;

    if (argc >= 2 && !wcscmp( argv[1], L"list" )) return list_adapters();
    if (argc < 3 || wcscmp( argv[1], L"bridge" )) return 2;

    in_h = GetStdHandle( STD_INPUT_HANDLE );
    out_h = GetStdHandle( STD_OUTPUT_HANDLE );
    InitializeCriticalSection( &out_lock );

    if ((dev = open_uio()) == INVALID_HANDLE_VALUE)
    {
        fail( "ndisuio is not running" );
        return 1;
    }
    if (!DeviceIoControl( dev, IOCTL_NDISUIO_OPEN_DEVICE, argv[2], (DWORD)(wcslen( argv[2] ) * sizeof(WCHAR)), NULL, 0, &ret, NULL ))
    {
        fail( "cannot open the adapter" );
        return 1;
    }
    /* directed, multicast, all multicast, broadcast */
    memset( &oid, 0, sizeof(oid) );
    oid.Oid = OID_GEN_CURRENT_PACKET_FILTER;
    *(ULONG *)oid.Data = 0x0F;
    DeviceIoControl( dev, IOCTL_NDISUIO_SET_OID_VALUE, &oid, sizeof(ULONG) * 2, NULL, 0, &ret, NULL );

    memset( &oid, 0, sizeof(oid) );
    oid.Oid = OID_802_3_CURRENT_ADDRESS;
    if (DeviceIoControl( dev, IOCTL_NDISUIO_QUERY_OID_VALUE, &oid, sizeof(oid), &oid, sizeof(oid), &ret, NULL ))
        send_frame( 3, oid.Data, 6 );

    CreateThread( NULL, 0, adapter_reader, NULL, 0, NULL );

    /* host -> adapter */
    while (read_all( in_h, head, 3 ))
    {
        WORD len = head[1] | head[2] << 8;
        if (len && !read_all( in_h, buf, len )) break;
        if (head[0] == 0 && len >= 14 && !WriteFile( dev, buf, len, &put, NULL )) fail( "sending to the adapter failed" );
    }
    CloseHandle( dev );
    return 0;
}
