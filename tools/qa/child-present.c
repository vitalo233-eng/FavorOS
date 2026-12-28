/* A child window drawn with Direct3D 11 only when something changes, as Electron and Chromium
 * programs do. Each step presents one frame of a new colour and prints it; child-present.py
 * compares it with what the X server really shows. */
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <d3d11.h>
#include <stdio.h>

static void pump(DWORD ms)
{
    DWORD end = GetTickCount() + ms;
    MSG msg;

    while ((LONG)(end - GetTickCount()) > 0)
    {
        while (PeekMessageW(&msg, 0, 0, 0, PM_REMOVE)) DispatchMessageW(&msg);
        Sleep(5);
    }
}

int main(void)
{
    static const unsigned int colors[] = {0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0x00ffff, 0xff00ff, 0xffffff, 0x000000};
    WNDCLASSW wc = {.lpfnWndProc = DefWindowProcW, .hInstance = GetModuleHandleW(NULL), .lpszClassName = L"child-present"};
    DXGI_SWAP_CHAIN_DESC desc = {.BufferCount = 2, .SampleDesc = {1, 0}, .Windowed = TRUE, .SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD};
    ID3D11DeviceContext *context;
    IDXGISwapChain *swapchain;
    ID3D11Device *device;
    HWND top, child;
    HRESULT hr;

    RegisterClassW(&wc);
    top = CreateWindowW(wc.lpszClassName, L"child-present", WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
                        100, 100, 500, 400, 0, 0, wc.hInstance, NULL);
    child = CreateWindowW(wc.lpszClassName, NULL, WS_CHILD | WS_VISIBLE, 0, 0, 400, 300, top, 0, wc.hInstance, NULL);
    pump(1500);

    desc.BufferDesc.Width = 400;
    desc.BufferDesc.Height = 300;
    desc.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.OutputWindow = child;
    if (FAILED(hr = D3D11CreateDeviceAndSwapChain(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, NULL, 0, D3D11_SDK_VERSION,
                                                  &desc, &swapchain, &device, NULL, &context)))
    {
        printf("error %#lx\n", hr);
        return 1;
    }
    printf("window %lu\n", (unsigned long)(ULONG_PTR)GetPropA(top, "__wine_x11_whole_window"));
    fflush(stdout);

    for (int i = 0; i < 24; i++)
    {
        unsigned int c = colors[i % ARRAYSIZE(colors)];
        float rgba[4] = {(c >> 16) / 255.f, (c >> 8 & 255) / 255.f, (c & 255) / 255.f, 1};
        ID3D11RenderTargetView *view;
        ID3D11Texture2D *buffer;

        IDXGISwapChain_GetBuffer(swapchain, 0, &IID_ID3D11Texture2D, (void **)&buffer);
        ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)buffer, NULL, &view);
        ID3D11DeviceContext_ClearRenderTargetView(context, view, rgba);
        IDXGISwapChain_Present(swapchain, 1, 0);
        ID3D11RenderTargetView_Release(view);
        ID3D11Texture2D_Release(buffer);
        printf("shown %06x\n", c);
        fflush(stdout);
        pump(600);
    }
    return 0;
}
