/*
 * favor-printbridge.exe — FavorOS: Linux programs print through a printer's Windows driver
 * (USB printers in Windows mode, task 58.6). Runs in Wine, started by the CUPS backend
 * `favor-windows` (as the session user) with the job already turned into page images.
 *
 *   favor-printbridge.exe list                         Windows printers: "name\tport" per line
 *   favor-printbridge.exe print PRINTER TITLE COPIES page1.png [page2.png ...]
 *
 * Each page image fills the printable area, keeping its aspect ratio.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#include <windows.h>
#include <winspool.h>
#include <gdiplus.h>
#include <stdio.h>

static int list_printers( void )
{
    DWORD need = 0, count = 0, i;
    PRINTER_INFO_2W *info;

    EnumPrintersW( PRINTER_ENUM_LOCAL, NULL, 2, NULL, 0, &need, &count );
    if (!need || !(info = malloc( need ))) return 0;
    if (EnumPrintersW( PRINTER_ENUM_LOCAL, NULL, 2, (BYTE *)info, need, &need, &count ))
        for (i = 0; i < count; i++)
            printf( "%ls\t%ls\n", info[i].pPrinterName, info[i].pPortName ? info[i].pPortName : L"" );
    fflush( stdout );
    free( info );
    return 0;
}

static int print_pages( WCHAR *printer, WCHAR *title, int copies, int count, WCHAR **pages )
{
    GdiplusStartupInput input = { 1, NULL, FALSE, FALSE };
    ULONG_PTR token;
    DOCINFOW doc = { sizeof(doc), title };
    HDC dc;
    int c, i, w, h, ok = 0;

    if (GdiplusStartup( &token, &input, NULL )) return 3;
    if (!(dc = CreateDCW( NULL, printer, NULL, NULL )))
    {
        fprintf( stderr, "cannot open printer %ls (error %lu)\n", printer, GetLastError() );
        return 4;
    }
    w = GetDeviceCaps( dc, HORZRES );
    h = GetDeviceCaps( dc, VERTRES );
    if (StartDocW( dc, &doc ) <= 0) return 5;
    for (c = 0; c < copies; c++)
        for (i = 0; i < count; i++)
        {
            GpImage *img = NULL;
            GpGraphics *g = NULL;
            UINT iw, ih;
            double scale;
            INT dw, dh;

            if (GdipLoadImageFromFile( pages[i], &img ) || !img) continue;
            GdipGetImageWidth( img, &iw );
            GdipGetImageHeight( img, &ih );
            scale = min( (double)w / iw, (double)h / ih );
            dw = (INT)(iw * scale);
            dh = (INT)(ih * scale);
            StartPage( dc );
            if (!GdipCreateFromHDC( dc, &g ))
            {
                GdipSetPageUnit( g, UnitPixel );
                GdipSetInterpolationMode( g, InterpolationModeHighQualityBicubic );
                GdipDrawImageRectI( g, img, (w - dw) / 2, (h - dh) / 2, dw, dh );
                GdipDeleteGraphics( g );
                ok++;
            }
            EndPage( dc );
            GdipDisposeImage( img );
        }
    EndDoc( dc );
    DeleteDC( dc );
    GdiplusShutdown( token );
    return ok ? 0 : 6;
}

int wmain( int argc, WCHAR **argv )
{
    if (argc >= 2 && !wcscmp( argv[1], L"list" )) return list_printers();
    if (argc >= 6 && !wcscmp( argv[1], L"print" ))
        return print_pages( argv[2], argv[3], max( 1, _wtoi( argv[4] ) ), argc - 5, argv + 5 );
    return 2;
}
