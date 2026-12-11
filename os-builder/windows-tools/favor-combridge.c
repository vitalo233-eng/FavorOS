/*
 * favor-combridge.exe — FavorOS: a COM port made by a Windows driver (USB-serial adapters in
 * Windows mode) as a Linux terminal. Runs in Wine, started by `favor-win serial-bridge`, which
 * holds the Linux side (a pty linked as /dev/ttyFavorN).
 *
 *   favor-combridge.exe list      COM ports of Windows drivers, one per line ("COM3")
 *   favor-combridge.exe COM3      bridge: frames on stdin/stdout
 *
 * Frames: type (1 byte), length (2 bytes, little endian), payload.
 *   host -> bridge: 0 data, 1 settings (baud u32, data bits u8, parity u8 0 none 1 odd 2 even,
 *                   stop bits u8 1 or 2)
 *   bridge -> host: 0 data, 2 error text
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#include <windows.h>
#include <stdio.h>
#include <string.h>

static HANDLE in_h, out_h, port;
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

static BOOL write_all( HANDLE h, const void *buf, DWORD len, OVERLAPPED *ov )
{
    const BYTE *p = buf;
    DWORD put;
    while (len)
    {
        if (!WriteFile( h, p, len, &put, ov ))
        {
            if (!ov || GetLastError() != ERROR_IO_PENDING || !GetOverlappedResult( h, ov, &put, TRUE ))
                return FALSE;
        }
        p += put;
        len -= put;
    }
    return TRUE;
}

static void send_frame( BYTE type, const void *data, WORD len )
{
    BYTE head[3] = { type, (BYTE)len, (BYTE)(len >> 8) };
    EnterCriticalSection( &out_lock );
    write_all( out_h, head, 3, NULL );
    if (len) write_all( out_h, data, len, NULL );
    LeaveCriticalSection( &out_lock );
}

static void fail( const char *what )
{
    char msg[256];
    snprintf( msg, sizeof(msg), "%s (error %lu)", what, GetLastError() );
    send_frame( 2, msg, (WORD)strlen( msg ) );
}

/* COM port -> host */
static DWORD WINAPI port_reader( void *arg )
{
    OVERLAPPED ov = {0};
    BYTE buf[4096];
    DWORD got, mask;

    ov.hEvent = CreateEventW( NULL, TRUE, FALSE, NULL );
    SetCommMask( port, EV_RXCHAR );
    for (;;)
    {
        ResetEvent( ov.hEvent );
        if (!ReadFile( port, buf, sizeof(buf), &got, &ov ))
        {
            if (GetLastError() != ERROR_IO_PENDING || !GetOverlappedResult( port, &ov, &got, TRUE ))
            {
                fail( "read from the port failed" );
                ExitProcess( 1 );
            }
        }
        if (got) send_frame( 0, buf, (WORD)got );
        else
        {
            /* no data within the timeouts: wait for some */
            ResetEvent( ov.hEvent );
            if (!WaitCommEvent( port, &mask, &ov ) && GetLastError() == ERROR_IO_PENDING)
                GetOverlappedResult( port, &ov, &got, TRUE );
        }
    }
    return 0;
}

static void apply_settings( const BYTE *p, WORD len )
{
    DCB dcb = { .DCBlength = sizeof(dcb) };
    if (len < 7 || !GetCommState( port, &dcb )) return;
    dcb.BaudRate = p[0] | p[1] << 8 | p[2] << 16 | (DWORD)p[3] << 24;
    dcb.ByteSize = p[4];
    dcb.Parity = p[5] == 1 ? ODDPARITY : p[5] == 2 ? EVENPARITY : NOPARITY;
    dcb.fParity = p[5] != 0;
    dcb.StopBits = p[6] == 2 ? TWOSTOPBITS : ONESTOPBIT;
    dcb.fBinary = TRUE;
    dcb.fOutxCtsFlow = FALSE;
    dcb.fRtsControl = RTS_CONTROL_ENABLE;
    dcb.fDtrControl = DTR_CONTROL_ENABLE;
    dcb.fOutX = dcb.fInX = FALSE;
    if (!SetCommState( port, &dcb )) fail( "the port refused the settings" );
}

static int list_ports( void )
{
    HKEY key;
    WCHAR name[256], value[64];
    DWORD i, nlen, vlen, type;

    if (RegOpenKeyExW( HKEY_LOCAL_MACHINE, L"HARDWARE\\DEVICEMAP\\SERIALCOMM", 0, KEY_READ, &key )) return 0;
    for (i = 0;; i++)
    {
        nlen = ARRAYSIZE(name);
        vlen = sizeof(value) - sizeof(WCHAR);
        if (RegEnumValueW( key, i, name, &nlen, NULL, &type, (BYTE *)value, &vlen )) break;
        if (type != REG_SZ) continue;
        value[vlen / sizeof(WCHAR)] = 0;
        printf( "%ls\n", value );
    }
    RegCloseKey( key );
    fflush( stdout );
    return 0;
}

int wmain( int argc, WCHAR **argv )
{
    WCHAR path[64];
    COMMTIMEOUTS to = { .ReadIntervalTimeout = MAXDWORD, .ReadTotalTimeoutMultiplier = MAXDWORD,
                        .ReadTotalTimeoutConstant = 100 };
    OVERLAPPED wov = {0};
    BYTE head[3], *buf;

    if (argc < 2) return 2;
    if (!wcscmp( argv[1], L"list" )) return list_ports();

    in_h = GetStdHandle( STD_INPUT_HANDLE );
    out_h = GetStdHandle( STD_OUTPUT_HANDLE );
    InitializeCriticalSection( &out_lock );

    swprintf( path, ARRAYSIZE(path), L"\\\\.\\%ls", argv[1] );
    port = CreateFileW( path, GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, NULL );
    if (port == INVALID_HANDLE_VALUE)
    {
        fail( "cannot open the port" );
        return 1;
    }
    SetCommTimeouts( port, &to );
    wov.hEvent = CreateEventW( NULL, TRUE, FALSE, NULL );
    if (!(buf = malloc( 65536 ))) return 1;
    CreateThread( NULL, 0, port_reader, NULL, 0, NULL );

    /* host -> COM port */
    while (read_all( in_h, head, 3 ))
    {
        WORD len = head[1] | head[2] << 8;
        if (len && !read_all( in_h, buf, len )) break;
        if (head[0] == 0 && len)
        {
            ResetEvent( wov.hEvent );
            if (!write_all( port, buf, len, &wov )) fail( "write to the port failed" );
        }
        else if (head[0] == 1) apply_settings( buf, len );
    }
    CloseHandle( port );
    return 0;
}
