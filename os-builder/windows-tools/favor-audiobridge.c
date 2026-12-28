/*
 * favor-audiobridge.exe — FavorOS: sound devices run by Windows drivers (USB audio in Windows
 * mode) as PipeWire devices (task 58.6). Runs in Wine over the driver's kernel streaming filter;
 * `favor-win device-bridge` connects it to `pw-cat` nodes.
 *
 *   favor-audiobridge.exe list               "path\tname\trender-pin\tcapture-pin" per line
 *   favor-audiobridge.exe play PATH PIN      stdin: s16le 48 kHz stereo -> device
 *   favor-audiobridge.exe record PATH PIN    device -> stdout: s16le 48 kHz stereo
 *
 * A pin is created the way ksuser.dll's KsCreatePin does it (Wine's ksuser is a stub): an open
 * relative to the filter named "{KSSTRING_Pin}\" followed by the KSPIN_CONNECT and data format.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#include <windows.h>
#include <winternl.h>
#include <setupapi.h>
#include <initguid.h>
#include <mmreg.h>
#include <ks.h>
#include <ksmedia.h>
#include <stdio.h>

#define RATE 48000
#define CHANNELS 2
#define BYTES_PER_FRAME (CHANNELS * 2)
#define CHUNK (RATE / 100 * BYTES_PER_FRAME) /* 10 ms */

static BOOL ks_property( HANDLE h, const GUID *set, ULONG id, ULONG flags, void *extra, ULONG extra_len,
                         void *out, ULONG out_len, ULONG *got )
{
    BYTE in[sizeof(KSP_PIN) + 64];
    KSPROPERTY *p = (KSPROPERTY *)in;
    OVERLAPPED ov = {0};
    DWORD ret = 0;
    BOOL ok;

    memset( in, 0, sizeof(in) );
    p->Set = *set;
    p->Id = id;
    p->Flags = flags;
    if (extra_len) memcpy( in + sizeof(KSPROPERTY), extra, extra_len );
    ov.hEvent = CreateEventW( NULL, TRUE, FALSE, NULL );
    ok = DeviceIoControl( h, IOCTL_KS_PROPERTY, in, sizeof(KSPROPERTY) + extra_len, out, out_len, &ret, &ov );
    if (!ok && GetLastError() == ERROR_IO_PENDING) ok = GetOverlappedResult( h, &ov, &ret, TRUE );
    CloseHandle( ov.hEvent );
    if (got) *got = ret;
    return ok;
}

static BOOL pin_value( HANDLE filter, ULONG id, ULONG pin, ULONG *value )
{
    ULONG extra[2] = { pin, 0 }; /* KSP_PIN: PinId, Reserved */
    return ks_property( filter, &KSPROPSETID_Pin, id, KSPROPERTY_TYPE_GET, extra, sizeof(extra), value, sizeof(*value), NULL );
}

static HANDLE open_filter( const WCHAR *path )
{
    return CreateFileW( path, GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING,
                        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, NULL );
}

/* Render pin: data flows in from a program (sink); capture pin: flows out to it. */
static void find_pins( HANDLE filter, int *render, int *capture )
{
    ULONG count = 0, i, flow, comm;
    *render = *capture = -1;
    if (!ks_property( filter, &KSPROPSETID_Pin, KSPROPERTY_PIN_CTYPES, KSPROPERTY_TYPE_GET, NULL, 0, &count, sizeof(count), NULL ))
        return;
    for (i = 0; i < count; i++)
    {
        if (!pin_value( filter, KSPROPERTY_PIN_DATAFLOW, i, &flow )) continue;
        if (!pin_value( filter, KSPROPERTY_PIN_COMMUNICATION, i, &comm )) continue;
        if (comm != KSPIN_COMMUNICATION_SINK && comm != KSPIN_COMMUNICATION_BOTH) continue;
        if (flow == KSPIN_DATAFLOW_IN && *render < 0) *render = i;
        if (flow == KSPIN_DATAFLOW_OUT && *capture < 0) *capture = i;
    }
}

static int list_devices( void )
{
    HDEVINFO set = SetupDiGetClassDevsW( &KSCATEGORY_AUDIO, NULL, NULL, DIGCF_DEVICEINTERFACE | DIGCF_PRESENT );
    SP_DEVICE_INTERFACE_DATA iface = { sizeof(iface) };
    DWORD i;

    if (set == INVALID_HANDLE_VALUE) return 0;
    for (i = 0; SetupDiEnumDeviceInterfaces( set, NULL, &KSCATEGORY_AUDIO, i, &iface ); i++)
    {
        BYTE buf[4096];
        SP_DEVICE_INTERFACE_DETAIL_DATA_W *detail = (void *)buf;
        SP_DEVINFO_DATA dev = { sizeof(dev) };
        WCHAR name[256] = L"";
        int render, capture;
        HANDLE filter;

        detail->cbSize = sizeof(*detail);
        if (!SetupDiGetDeviceInterfaceDetailW( set, &iface, detail, sizeof(buf), NULL, &dev )) continue;
        if (!SetupDiGetDeviceRegistryPropertyW( set, &dev, SPDRP_FRIENDLYNAME, NULL, (BYTE *)name, sizeof(name) - 2, NULL ))
            SetupDiGetDeviceRegistryPropertyW( set, &dev, SPDRP_DEVICEDESC, NULL, (BYTE *)name, sizeof(name) - 2, NULL );
        if ((filter = open_filter( detail->DevicePath )) == INVALID_HANDLE_VALUE) continue;
        find_pins( filter, &render, &capture );
        CloseHandle( filter );
        if (render >= 0 || capture >= 0)
            printf( "%ls\t%ls\t%d\t%d\n", detail->DevicePath, name[0] ? name : L"USB audio", render, capture );
    }
    SetupDiDestroyDeviceInfoList( set );
    fflush( stdout );
    return 0;
}

static HANDLE create_pin( HANDLE filter, ULONG pin_id )
{
    struct
    {
        KSPIN_CONNECT connect;
        KSDATAFORMAT_WAVEFORMATEX format;
    } c;
    BYTE name_buf[sizeof(KSSTRING_Pin) + sizeof(WCHAR) + sizeof(c)];
    UNICODE_STRING name;
    OBJECT_ATTRIBUTES attr;
    IO_STATUS_BLOCK io;
    HANDLE pin = NULL;
    NTSTATUS status;

    memset( &c, 0, sizeof(c) );
    c.connect.Interface.Set = KSINTERFACESETID_Standard;
    c.connect.Interface.Id = KSINTERFACE_STANDARD_STREAMING;
    c.connect.Medium.Set = KSMEDIUMSETID_Standard;
    c.connect.Medium.Id = KSMEDIUM_TYPE_ANYINSTANCE;
    c.connect.PinId = pin_id;
    c.connect.Priority.PriorityClass = KSPRIORITY_NORMAL;
    c.connect.Priority.PrioritySubClass = KSPRIORITY_NORMAL;
    c.format.DataFormat.FormatSize = sizeof(c.format);
    c.format.DataFormat.MajorFormat = KSDATAFORMAT_TYPE_AUDIO;
    c.format.DataFormat.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
    c.format.DataFormat.Specifier = KSDATAFORMAT_SPECIFIER_WAVEFORMATEX;
    c.format.DataFormat.SampleSize = BYTES_PER_FRAME;
    c.format.WaveFormatEx.wFormatTag = WAVE_FORMAT_PCM;
    c.format.WaveFormatEx.nChannels = CHANNELS;
    c.format.WaveFormatEx.nSamplesPerSec = RATE;
    c.format.WaveFormatEx.wBitsPerSample = 16;
    c.format.WaveFormatEx.nBlockAlign = BYTES_PER_FRAME;
    c.format.WaveFormatEx.nAvgBytesPerSec = RATE * BYTES_PER_FRAME;

    memcpy( name_buf, KSSTRING_Pin, sizeof(KSSTRING_Pin) - sizeof(WCHAR) );
    ((WCHAR *)name_buf)[ARRAYSIZE(KSSTRING_Pin) - 1] = '\\';
    memcpy( name_buf + sizeof(KSSTRING_Pin), &c, sizeof(c) );
    name.Buffer = (WCHAR *)name_buf;
    name.Length = name.MaximumLength = sizeof(name_buf);
    InitializeObjectAttributes( &attr, &name, OBJ_CASE_INSENSITIVE, filter, NULL );
    status = NtCreateFile( &pin, GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE, &attr, &io, NULL, 0, 0, FILE_OPEN, 0, NULL, 0 );
    if (status)
    {
        fprintf( stderr, "cannot create pin %lu: %#lx\n", pin_id, status );
        return NULL;
    }
    return pin;
}

static BOOL set_state( HANDLE pin, KSSTATE state )
{
    return ks_property( pin, &KSPROPSETID_Connection, KSPROPERTY_CONNECTION_STATE, KSPROPERTY_TYPE_SET,
                        NULL, 0, &state, sizeof(state), NULL );
}

static BOOL stream( HANDLE pin, ULONG ioctl, BYTE *data, ULONG len, ULONG *done )
{
    KSSTREAM_HEADER h = {0};
    DWORD ret;

    h.Size = sizeof(h);
    h.Data = data;
    h.FrameExtent = len;
    h.DataUsed = ioctl == IOCTL_KS_WRITE_STREAM ? len : 0;
    if (!DeviceIoControl( pin, ioctl, NULL, 0, &h, sizeof(h), &ret, NULL )) return FALSE;
    if (done) *done = h.DataUsed;
    return TRUE;
}

static int run( const WCHAR *path, ULONG pin_id, BOOL play )
{
    HANDLE filter, pin, in = GetStdHandle( STD_INPUT_HANDLE ), out = GetStdHandle( STD_OUTPUT_HANDLE );
    BYTE buf[CHUNK * 4];
    DWORD n;

    if ((filter = open_filter( path )) == INVALID_HANDLE_VALUE) return 1;
    if (!(pin = create_pin( filter, pin_id ))) return 1;
    set_state( pin, KSSTATE_ACQUIRE );
    set_state( pin, KSSTATE_PAUSE );
    set_state( pin, KSSTATE_RUN );
    for (;;)
    {
        if (play)
        {
            if (!ReadFile( in, buf, CHUNK, &n, NULL ) || !n) break;
            if (!stream( pin, IOCTL_KS_WRITE_STREAM, buf, n, NULL )) break;
        }
        else
        {
            ULONG got = 0;
            if (!stream( pin, IOCTL_KS_READ_STREAM, buf, CHUNK, &got )) break;
            if (got && (!WriteFile( out, buf, got, &n, NULL ) || !n)) break;
        }
    }
    set_state( pin, KSSTATE_STOP );
    CloseHandle( pin );
    CloseHandle( filter );
    return 0;
}

int wmain( int argc, WCHAR **argv )
{
    if (argc >= 2 && !wcscmp( argv[1], L"list" )) return list_devices();
    if (argc >= 4 && !wcscmp( argv[1], L"play" )) return run( argv[2], _wtoi( argv[3] ), TRUE );
    if (argc >= 4 && !wcscmp( argv[1], L"record" )) return run( argv[2], _wtoi( argv[3] ), FALSE );
    return 2;
}
