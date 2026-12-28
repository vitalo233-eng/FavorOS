/* Lightweight GamingServices / GamingServicesNet Windows service host for FavorOS.
 *
 * Responds to Service Control Manager lifecycle commands and reports SERVICE_RUNNING
 * so MSIX apps (such as Microsoft.GamingApp) pass GamingServices service verification.
 */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

static SERVICE_STATUS_HANDLE g_ssh;
static HANDLE g_stop_event;
static WCHAR g_svc_name[64] = L"GamingServices";

static DWORD WINAPI ctrl_handler(DWORD ctrl, DWORD event_type, LPVOID event_data, LPVOID ctx)
{
    if (ctrl == SERVICE_CONTROL_STOP || ctrl == SERVICE_CONTROL_SHUTDOWN)
    {
        SERVICE_STATUS st = { SERVICE_WIN32_OWN_PROCESS, SERVICE_STOP_PENDING, 0, 0, 0, 0, 0 };
        SetServiceStatus(g_ssh, &st);
        if (g_stop_event) SetEvent(g_stop_event);
        return NO_ERROR;
    }
    return NO_ERROR;
}

static void WINAPI svc_main(DWORD argc, LPWSTR *argv)
{
    SERVICE_STATUS st = { 0 };
    if (argc > 0 && argv && argv[0] && argv[0][0])
        lstrcpynW(g_svc_name, argv[0], 64);
    g_ssh = RegisterServiceCtrlHandlerExW(g_svc_name, ctrl_handler, NULL);
    if (!g_ssh) return;
    g_stop_event = CreateEventW(NULL, TRUE, FALSE, NULL);
    st.dwServiceType = SERVICE_WIN32_OWN_PROCESS;
    st.dwCurrentState = SERVICE_RUNNING;
    st.dwControlsAccepted = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN;
    SetServiceStatus(g_ssh, &st);
    WaitForSingleObject(g_stop_event, INFINITE);
    st.dwCurrentState = SERVICE_STOPPED;
    st.dwControlsAccepted = 0;
    SetServiceStatus(g_ssh, &st);
    CloseHandle(g_stop_event);
}

int WINAPI wWinMain(HINSTANCE hInst, HINSTANCE hPrev, LPWSTR cmd, int show)
{
    SERVICE_TABLE_ENTRYW tbl[] = {
        { L"GamingServices", svc_main },
        { L"GamingServicesNet", svc_main },
        { NULL, NULL }
    };
    StartServiceCtrlDispatcherW(tbl);
    return 0;
}
