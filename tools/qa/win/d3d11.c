#define COBJMACROS
#include <windows.h>
#include <d3d11.h>
#include <d3dcompiler.h>
#include <stdio.h>
#include <math.h>
static const char *hl="struct V{float4 p:SV_Position;float4 c:COLOR;};cbuffer B:register(b0){float4 a;};"
"V vs(uint i:SV_VertexID){V o;float t=a.x+i*2.0944;o.p=float4(sin(t)*.6,cos(t)*.8,0,1);o.c=float4(i==0,i==1,i==2,1);return o;}float4 ps(V v):SV_Target{return v.c;}";
static LRESULT CALLBACK wp(HWND h,UINT m,WPARAM w,LPARAM l){if(m==WM_DESTROY)PostQuitMessage(0);return DefWindowProcA(h,m,w,l);}
#define CK(x) do{HRESULT r=(x);if(FAILED(r)){printf("FAIL line %d hr=%08lx\n",__LINE__,(long)r);fflush(stdout);return 1;}}while(0)
int main(void){
 char title[64];sprintf(title,"x86 %d-bit Direct3D 11",(int)sizeof(void*)*8);
 WNDCLASSA c={0};c.lpfnWndProc=wp;c.lpszClassName="g";c.hCursor=LoadCursor(0,IDC_ARROW);RegisterClassA(&c);
 HWND h=CreateWindowA("g",title,WS_OVERLAPPEDWINDOW|WS_VISIBLE,sizeof(void*)==8?120:820,180,640,480,0,0,0,0);printf("window %p\n",h);fflush(stdout);
 DXGI_SWAP_CHAIN_DESC d={0};d.BufferCount=2;d.BufferDesc.Format=DXGI_FORMAT_R8G8B8A8_UNORM;d.BufferUsage=DXGI_USAGE_RENDER_TARGET_OUTPUT;d.OutputWindow=h;d.SampleDesc.Count=1;d.Windowed=1;
 IDXGISwapChain*s;ID3D11Device*v;ID3D11DeviceContext*x;D3D_FEATURE_LEVEL f;
 CK(D3D11CreateDeviceAndSwapChain(0,D3D_DRIVER_TYPE_HARDWARE,0,0,0,0,D3D11_SDK_VERSION,&d,&s,&v,&f,&x));
 IDXGIDevice*gd;IDXGIAdapter*ga;DXGI_ADAPTER_DESC ad;ID3D11Device_QueryInterface(v,&IID_IDXGIDevice,(void**)&gd);IDXGIDevice_GetAdapter(gd,&ga);IDXGIAdapter_GetDesc(ga,&ad);printf("level %x gpu %ls\n",f,ad.Description);fflush(stdout);
 ID3D11Texture2D*b;ID3D11RenderTargetView*rt;CK(IDXGISwapChain_GetBuffer(s,0,&IID_ID3D11Texture2D,(void**)&b));CK(ID3D11Device_CreateRenderTargetView(v,(ID3D11Resource*)b,0,&rt));
 ID3DBlob*vb,*pb,*e=0;CK(D3DCompile(hl,strlen(hl),0,0,0,"vs","vs_4_0",0,0,&vb,&e));CK(D3DCompile(hl,strlen(hl),0,0,0,"ps","ps_4_0",0,0,&pb,&e));
 ID3D11VertexShader*vs;ID3D11PixelShader*ps;CK(ID3D11Device_CreateVertexShader(v,ID3D10Blob_GetBufferPointer(vb),ID3D10Blob_GetBufferSize(vb),0,&vs));CK(ID3D11Device_CreatePixelShader(v,ID3D10Blob_GetBufferPointer(pb),ID3D10Blob_GetBufferSize(pb),0,&ps));
 D3D11_BUFFER_DESC bd={16,D3D11_USAGE_DEFAULT,D3D11_BIND_CONSTANT_BUFFER};ID3D11Buffer*cb;CK(ID3D11Device_CreateBuffer(v,&bd,0,&cb));
 RECT r;GetClientRect(h,&r);D3D11_VIEWPORT vp={0,0,r.right,r.bottom,0,1};float bg[4]={.05f,.1f,.25f,1};
 DWORD t0=GetTickCount(),n=0;MSG m;for(;;){while(PeekMessageA(&m,0,0,0,PM_REMOVE)){if(m.message==WM_QUIT)return 0;TranslateMessage(&m);DispatchMessageA(&m);}
  float a[4]={(GetTickCount()-t0)/1000.f};ID3D11DeviceContext_UpdateSubresource(x,(ID3D11Resource*)cb,0,0,a,0,0);ID3D11DeviceContext_OMSetRenderTargets(x,1,&rt,0);ID3D11DeviceContext_ClearRenderTargetView(x,rt,bg);
  ID3D11DeviceContext_RSSetViewports(x,1,&vp);ID3D11DeviceContext_VSSetShader(x,vs,0,0);ID3D11DeviceContext_PSSetShader(x,ps,0,0);ID3D11DeviceContext_VSSetConstantBuffers(x,0,1,&cb);ID3D11DeviceContext_IASetPrimitiveTopology(x,D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);ID3D11DeviceContext_Draw(x,3,0);
  CK(IDXGISwapChain_Present(s,1,0));n++;if(n%50==0){printf("frames %lu fps %.1f\n",n,n*1000.0/(GetTickCount()-t0));fflush(stdout);}}
}
