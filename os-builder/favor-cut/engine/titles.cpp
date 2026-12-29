// Draws every kind of title at several moments into one picture: titles OUT.png [WIDTH]
// SPDX-License-Identifier: GPL-3.0-or-later
#include "title.h"
#include <QGuiApplication>
#include <QElapsedTimer>
#include <QImage>
#include <cstdio>
using namespace favor::title;
int main(int argc, char **argv)
{
    QGuiApplication app(argc, argv);
    if (argc < 2) return 2;
    const int w = argc > 2 ? atoi(argv[2]) : 320, h = w * 9 / 16;
    const double times[] = {0.15, 0.45, 0.9, 2.2, 3.6, 3.85};
    QImage all(w * 6, h * Looks, QImage::Format_RGBA8888_Premultiplied);
    bool ok = true;
    for (int i = 0; i < Looks; ++i) {
        Title t;
        t.look = i;
        t.text = QStringLiteral("Favor Cut\nДвижущиеся титры");
        t.size = 16;
        const Title again = read(write(t));
        if (!(again == t)) { printf("FAIL %s is not read as it was written\n", lookNames[i]); ok = false; }
        QElapsedTimer clock;
        clock.start();
        const Letters l(t, QSizeF(w, h));
        for (int k = 0; k < 6; ++k) {
            QImage one(w, h, QImage::Format_RGBA8888_Premultiplied);
            QPainter p(&one);
            QLinearGradient g(0, 0, w, h);
            g.setColorAt(0, QColor(34, 52, 84));
            g.setColorAt(1, QColor(96, 62, 78));
            p.fillRect(one.rect(), g);
            const QImage before = one.copy();
            paint(p, QSizeF(w, h), t, l, times[k], 4);
            p.end();
            if (k == 3 && one == before) { printf("FAIL %s draws nothing in its middle\n", lookNames[i]); ok = false; }
            QPainter(&all).drawImage(k * w, i * h, one);
        }
        printf("%s %.1f ms a frame\n", lookNames[i], clock.nsecsElapsed() / 6e6);
    }
    all.save(QString::fromLocal8Bit(argv[1]));
    puts(ok ? "ok titles" : "FAIL titles");
    return !ok;
}
