#include <windows.h>
#include <stdio.h>
#include <math.h>
#include <emmintrin.h>
int main(void){ SYSTEM_INFO s; GetNativeSystemInfo(&s); char e[64]=""; GetEnvironmentVariableA("PROCESSOR_ARCHITECTURE",e,64);
 __m128d a=_mm_set_pd(2,9); a=_mm_sqrt_pd(a); double d[2]; _mm_storeu_pd(d,a);
 unsigned ax,bx,cx,dx; __asm__("cpuid":"=a"(ax),"=b"(bx),"=c"(cx),"=d"(dx):"a"(0)); char v[13]={0}; memcpy(v,&bx,4);memcpy(v+4,&dx,4);memcpy(v+8,&cx,4);
 LARGE_INTEGER f,t0,t1; QueryPerformanceFrequency(&f); QueryPerformanceCounter(&t0); volatile unsigned h=1; for(unsigned i=0;i<100000000u;i++) h=h*31+i; QueryPerformanceCounter(&t1);
 printf("RESULT bits=%d native=%d env=%s sqrt9=%.0f cpuid=%s loop=%.2fs\n",(int)sizeof(void*)*8,s.wProcessorArchitecture,e,d[0],v,(double)(t1.QuadPart-t0.QuadPart)/f.QuadPart); return 0; }
