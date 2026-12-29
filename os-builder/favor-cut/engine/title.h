// Moving titles. The editor shows the same drawing in its gallery that ends up in the film.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QFont>
#include <QGlyphRun>
#include <QImage>
#include <QPainter>
#include <QPainterPath>
#include <QRawFont>
#include <QString>
#include <QTextLayout>
#include <QUrl>
#include <algorithm>
#include <cmath>
#include <vector>

namespace favor::title {

enum Look { Fade, Rise, Typing, Wide, Bar, Plate, Neon, Pop, Split, Glitch, Shine, Border, Fill, Wave, Impact, Credits, Glass, Looks };
inline const char *const lookNames[Looks] = {"fade", "rise", "typing", "wide", "bar", "plate", "neon", "pop", "split", "glitch", "shine", "border", "fill", "wave", "impact", "credits", "glass"};

struct Title
{
    int look = Rise;
    QString text;               // the first line is the main one
    QString font;               // of the program when empty
    int weight = 700;
    double size = 10;           // of the first line, in hundredths of the height
    QColor colour{255, 255, 255}, accent{56, 189, 248};
    double x = 50, y = 50;      // in hundredths of the picture
    int side = 1;               // 0 left, 1 middle, 2 right
    double speed = 1, shade = 40;
    bool operator==(const Title &) const = default;
};

inline QString write(const Title &t)
{
    const Title d;
    QStringList out{QStringLiteral("look:") + QLatin1String(lookNames[t.look])};
    const auto num = [&out](const char *name, double v, double was) {
        if (std::abs(v - was) > 1e-6) out << QLatin1String(name) + QLatin1Char(':') + QString::number(v, 'g', 7);
    };
    if (!t.font.isEmpty()) out << QStringLiteral("font:") + QString::fromLatin1(QUrl::toPercentEncoding(t.font));
    num("weight", t.weight, d.weight); num("size", t.size, d.size); num("x", t.x, d.x); num("y", t.y, d.y);
    num("side", t.side, d.side); num("speed", t.speed, d.speed); num("shade", t.shade, d.shade);
    if (t.colour != d.colour) out << QStringLiteral("colour:") + t.colour.name(QColor::HexArgb).mid(1);
    if (t.accent != d.accent) out << QStringLiteral("accent:") + t.accent.name(QColor::HexArgb).mid(1);
    out << QStringLiteral("text:") + QString::fromLatin1(QUrl::toPercentEncoding(t.text));
    return out.join(QLatin1Char(' '));
}

inline Title read(const QString &all)
{
    Title t;
    for (const QString &token : all.split(QLatin1Char(' '), Qt::SkipEmptyParts)) {
        const QString name = token.section(QLatin1Char(':'), 0, 0), value = token.section(QLatin1Char(':'), 1);
        const double v = value.toDouble();
        const double n = std::isfinite(v) ? v : 0;
        if (name == QLatin1String("look")) {
            for (int i = 0; i < Looks; ++i) if (value == QLatin1String(lookNames[i])) t.look = i;
        } else if (name == QLatin1String("text")) t.text = QUrl::fromPercentEncoding(value.toLatin1());
        else if (name == QLatin1String("font")) t.font = QUrl::fromPercentEncoding(value.toLatin1());
        else if (name == QLatin1String("weight")) t.weight = std::clamp(int(n), 100, 900);
        else if (name == QLatin1String("size")) t.size = std::clamp(n, 1., 100.);
        else if (name == QLatin1String("x")) t.x = std::clamp(n, -100., 200.);
        else if (name == QLatin1String("y")) t.y = std::clamp(n, -100., 200.);
        else if (name == QLatin1String("side")) t.side = std::clamp(int(n), 0, 2);
        else if (name == QLatin1String("speed")) t.speed = std::clamp(n, 0.1, 10.);
        else if (name == QLatin1String("shade")) t.shade = std::clamp(n, 0., 100.);
        else if (name == QLatin1String("colour")) t.colour = QColor(QLatin1Char('#') + value);
        else if (name == QLatin1String("accent")) t.accent = QColor(QLatin1Char('#') + value);
    }
    return t;
}

/// The letters where they rest.
struct Letters
{
    struct Glyph { QPainterPath path; QPointF at; int line, order; }; // the path lies around zero
    struct Line { QRectF box; int first = 0, count = 0; };
    std::vector<Glyph> glyphs;
    std::vector<Line> lines;
    QRectF box;
    double unit = 1; // height of the main letters

    Letters() = default;
    Letters(const Title &t, const QSizeF &size)
    {
        unit = size.height() * t.size / 100;
        double y = 0, wide = 0;
        const QStringList rows = t.text.split(QLatin1Char('\n'));
        std::vector<double> widths;
        for (int i = 0; i < rows.size(); ++i) {
            const bool main = i == 0 || t.look == Credits;
            QFont f;
            if (!t.font.isEmpty()) f.setFamily(t.font);
            f.setPixelSize(std::max(4, int(std::lround(unit * (main ? 1 : 0.5)))));
            f.setWeight(QFont::Weight(main ? t.weight : std::max(100, t.weight - 200)));
            f.setHintingPreference(QFont::PreferNoHinting);
            QTextLayout layout(rows.at(i), f);
            layout.beginLayout();
            QTextLine line = layout.createLine();
            Line l;
            l.first = int(glyphs.size());
            double w = 0, h = QFontMetricsF(f).height() * (main ? 1 : 1.05);
            if (line.isValid()) {
                line.setLineWidth(1e7);
                w = line.naturalTextWidth();
            }
            layout.endLayout();
            if (line.isValid()) {
                for (const QGlyphRun &run : layout.glyphRuns()) {
                    const QRawFont raw = run.rawFont();
                    const auto ids = run.glyphIndexes();
                    const auto places = run.positions();
                    for (int k = 0; k < ids.size(); ++k) {
                        QPainterPath path = raw.pathForGlyph(ids.at(k));
                        if (path.isEmpty()) continue;
                        path.translate(places.at(k).x(), places.at(k).y() + y);
                        const QPointF c = path.boundingRect().center();
                        path.translate(-c);
                        glyphs.push_back({path, c, i, 0});
                    }
                }
            }
            l.count = int(glyphs.size()) - l.first;
            std::sort(glyphs.begin() + l.first, glyphs.end(), [](const Glyph &a, const Glyph &b) { return a.at.x() < b.at.x(); });
            l.box = QRectF(0, y, w, h);
            lines.push_back(l);
            wide = std::max(wide, w);
            y += h;
        }
        const double left = t.side == 0 ? 0 : t.side == 1 ? -wide / 2 : -wide;
        for (size_t i = 0; i < lines.size(); ++i) {
            const double dx = left + (t.side == 0 ? 0 : t.side == 1 ? (wide - lines[i].box.width()) / 2 : wide - lines[i].box.width());
            lines[i].box.translate(dx, -y / 2);
            for (int k = 0; k < lines[i].count; ++k) {
                glyphs[lines[i].first + k].at += QPointF(dx, -y / 2);
                glyphs[lines[i].first + k].order = lines[i].first + k;
            }
        }
        box = QRectF(left, -y / 2, wide, y);
    }
};

inline double part(double v) { return std::clamp(v, 0., 1.); }
inline double outCubic(double v) { v = 1 - part(v); return 1 - v * v * v; }
inline double inCubic(double v) { v = part(v); return v * v * v; }
inline double both(double v) { v = part(v); return v < 0.5 ? 4 * v * v * v : 1 - std::pow(-2 * v + 2, 3) / 2; }
inline double outBack(double v) { v = part(v) - 1; return 1 + 2.4 * v * v * v + 1.4 * v * v; }
inline double chance(int n) { const double s = std::sin(n * 127.1 + 311.7) * 43758.5453; return s - std::floor(s); }
inline QColor pale(QColor c, double a) { c.setAlphaF(float(c.alphaF() * part(a))); return c; }
inline QColor blend(const QColor &a, const QColor &b, double ofA)
{
    return QColor::fromRgbF(float(a.redF() * ofA + b.redF() * (1 - ofA)), float(a.greenF() * ofA + b.greenF() * (1 - ofA)), float(a.blueF() * ofA + b.blueF() * (1 - ofA)), float(a.alphaF() * ofA + b.alphaF() * (1 - ofA)));
}

/// `t` seconds after the beginning of a title that is seen for `d` seconds.
inline void paint(QPainter &p, const QSizeF &size, const Title &n, const Letters &l, double t, double d)
{
    if (l.glyphs.empty()) return;
    p.save();
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(Qt::NoPen);
    p.translate(size.width() * n.x / 100, size.height() * n.y / 100);
    const double U = l.unit, W = size.width(), H = size.height();
    // A short title still comes and goes.
    const double pace = std::max(n.speed, 2.2 / std::max(0.2, d));
    const double since = t * pace, left = (d - t) * pace;
    const auto in = [&](double start, double take) { return part((since - start) / take); };
    const auto out = [&](double start, double take) { return 1 - part((left - start) / take); };
    const int N = int(l.glyphs.size());
    const double next = std::min(0.045, 0.8 / N);
    const auto colourOf = [&](int line) { return line == 0 || n.look == Credits ? n.colour : pale(n.colour, 0.84); };
    const auto shadow = [&](const QPainterPath &path, double a) {
        if (n.shade <= 0 || a <= 0) return;
        const double k = n.shade / 100 * a;
        p.save();
        p.translate(U * 0.02, U * 0.035);
        p.setBrush(QColor(0, 0, 0, int(120 * k)));
        p.setPen(QPen(QColor(0, 0, 0, int(38 * k)), U * 0.09, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.drawPath(path);
        p.restore();
    };
    const auto letter = [&](const Letters::Glyph &g, double dx, double dy, double scale, double turn, const QColor &c, bool shade = true) {
        if (c.alpha() == 0 || scale <= 0.001) return;
        p.save();
        p.translate(g.at + QPointF(dx, dy));
        if (turn != 0) p.rotate(turn);
        if (scale != 1) p.scale(scale, scale);
        if (shade) shadow(g.path, c.alphaF());
        p.setBrush(c);
        p.drawPath(g.path);
        p.restore();
    };
    const auto wholeLine = [&](int i) {
        QPainterPath all;
        all.setFillRule(Qt::WindingFill);
        for (int k = 0; k < l.lines[i].count; ++k) {
            const auto &g = l.glyphs[l.lines[i].first + k];
            all.addPath(g.path.translated(g.at));
        }
        return all;
    };
    switch (n.look) {
    case Fade:
        for (const auto &g : l.glyphs) letter(g, 0, 0, 1, 0, pale(colourOf(g.line), in(g.line * 0.25, 0.6) * (1 - out(0, 0.5))));
        break;
    case Rise:
        for (const auto &g : l.glyphs) {
            const QRectF b = l.lines[g.line].box;
            const double e = outCubic(in(g.order * next, 0.6)), o = inCubic(out((N - g.order) * next * 0.4, 0.45));
            if (e <= 0 || o >= 1) continue;
            p.save();
            p.setClipRect(QRectF(b.left() - U, b.top(), b.width() + 2 * U, b.height() * 1.02));
            letter(g, 0, (1 - e) * b.height() - o * b.height(), 1, 0, colourOf(g.line));
            p.restore();
        }
        break;
    case Typing: {
        const int shown = std::min(N, int(since / std::min(0.07, 2.0 / N)));
        const double a = 1 - out(0, 0.4);
        for (int i = 0; i < shown; ++i) letter(l.glyphs[i], 0, 0, 1, 0, pale(colourOf(l.glyphs[i].line), a));
        const auto &g = l.glyphs[std::max(0, shown - 1)];
        const QRectF b = l.lines[g.line].box;
        if (shown < N || std::fmod(since, 1.0) < 0.55) {
            const double x = shown ? g.at.x() + g.path.boundingRect().width() / 2 + b.height() * 0.08 : b.left();
            p.setBrush(pale(n.accent, a));
            p.drawRect(QRectF(x, b.top() + b.height() * 0.14, b.height() * 0.06, b.height() * 0.72));
        }
        break;
    }
    case Wide:
        for (const auto &g : l.glyphs) {
            const QRectF b = l.lines[g.line].box;
            const double e = outCubic(in(g.line * 0.2, 1.4)), o = inCubic(out(0, 0.7)), far = g.at.x() - b.center().x();
            letter(g, far * ((1 - e) * 0.55 - (g.line ? 0 : 0.05) + 0.1 * t / d + o * 0.35), 0, 1, 0, pale(colourOf(g.line), part(in(g.line * 0.2, 0.9)) * (1 - o)));
        }
        break;
    case Bar: {
        const double grow = both(in(0, 0.45)) * (1 - both(out(0, 0.35))), x = l.box.left() - U * 0.34, w = std::max(2.0, U * 0.085);
        p.setBrush(n.accent);
        p.drawRoundedRect(QRectF(x, l.box.center().y() - l.box.height() / 2 * grow, w, l.box.height() * grow), w / 2, w / 2);
        p.setClipRect(QRectF(x + w, l.box.top() - U, l.box.width() + U * 2, l.box.height() + 2 * U));
        for (const auto &g : l.glyphs) {
            const double e = outCubic(in(0.3 + g.line * 0.16, 0.7)), o = inCubic(out(0.25, 0.45));
            letter(g, -(1 - e + o) * (l.lines[g.line].box.width() + U * 0.6), 0, 1, 0, colourOf(g.line));
        }
        break;
    }
    case Plate:
        for (int i = 0; i < int(l.lines.size()); ++i) {
            if (!l.lines[i].count) continue;
            const QRectF b = l.lines[i].box.adjusted(-U * 0.3, U * (i ? 0.06 : 0), U * 0.3, U * (i ? 0.06 : 0));
            const double e = both(in(i * 0.18, 0.55)), o = both(out(int(l.lines.size() - 1 - i) * 0.12, 0.45));
            const QRectF now(b.left() + b.width() * o, b.top(), b.width() * std::max(0., e - o), b.height());
            if (now.width() <= 0) continue;
            p.setBrush(i ? QColor(12, 14, 20, 214) : n.accent);
            p.drawRoundedRect(now, U * 0.05, U * 0.05);
            p.save();
            p.setClipRect(now);
            const QColor ink = i ? n.colour : (n.accent.lightnessF() > 0.52 ? QColor(12, 14, 20) : QColor(Qt::white));
            for (int k = 0; k < l.lines[i].count; ++k) {
                const auto &g = l.glyphs[l.lines[i].first + k];
                p.setBrush(pale(ink, in(0.3 + i * 0.18, 0.35)));
                p.save();
                p.translate(g.at + QPointF((1 - outCubic(in(0.25 + i * 0.18, 0.6))) * -U * 0.6, U * (i ? 0.06 : 0)));
                p.drawPath(g.path);
                p.restore();
            }
            p.restore();
        }
        break;
    case Neon: {
        // It takes a few tries to light up.
        const double s = since;
        double lit = s < 0.08 ? 0 : s < 0.14 ? 0.8 : s < 0.3 ? 0.08 : s < 0.36 ? 1 : s < 0.5 ? 0.2 : s < 0.56 ? 0.9 : s < 0.64 ? 0.4 : 1;
        lit *= left < 0.08 ? 0 : left < 0.16 ? 0.7 : left < 0.26 ? 0.1 : 1;
        const double breath = 1 + 0.07 * std::sin(t * 2.6);
        for (int i = 0; i < int(l.lines.size()); ++i) {
            const QPainterPath path = wholeLine(i);
            const double u = i ? U * 0.55 : U;
            p.setBrush(Qt::NoBrush);
            p.setPen(QPen(pale(n.accent, 0.25), u * 0.02));
            p.drawPath(path);
            // The light around is soft, so it is painted small and made large.
            const double small = std::clamp(12 / u, 0.05, 1.);
            const QRectF b = path.boundingRect().adjusted(-u * 0.35, -u * 0.35, u * 0.35, u * 0.35);
            QImage glow(std::max(1, int(std::ceil(b.width() * small))), std::max(1, int(std::ceil(b.height() * small))), QImage::Format_ARGB32_Premultiplied);
            glow.fill(0);
            {
                QPainter q(&glow);
                q.setRenderHint(QPainter::Antialiasing);
                q.scale(glow.width() / b.width(), glow.height() / b.height());
                q.translate(-b.topLeft());
                for (const auto &[wide, a] : {std::pair{0.42, 0.05}, {0.3, 0.07}, {0.2, 0.1}, {0.12, 0.17}, {0.06, 0.4}}) {
                    q.setPen(QPen(pale(n.accent, a * lit), u * wide * breath, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                    q.drawPath(path);
                }
            }
            p.setRenderHint(QPainter::SmoothPixmapTransform);
            p.drawImage(b, glow);
            p.setPen(Qt::NoPen);
            p.setBrush(pale(blend(n.colour, n.accent, 0.78), 0.12 + 0.88 * lit));
            p.drawPath(path);
        }
        break;
    }
    case Pop:
        for (const auto &g : l.glyphs) {
            const double e = in(g.order * next, 0.55), o = out((N - 1 - g.order) * next * 0.5, 0.3);
            letter(g, 0, 0, outBack(e) * (1 - inCubic(o)), (1 - outCubic(e)) * (g.order % 2 ? 24 : -24), pale(g.order % 5 == 2 && g.line == 0 ? n.accent : colourOf(g.line), e * 4));
        }
        break;
    case Split:
        for (int half = 0; half < 2; ++half) {
            for (int i = 0; i < int(l.lines.size()); ++i) {
                const QRectF b = l.lines[i].box;
                const double e = outCubic(in(i * 0.15, 0.8)), o = inCubic(out(0, 0.5)), way = (half ? 1 : -1) * ((1 - e) - o) * W * 0.45;
                p.save();
                p.setClipRect(QRectF(-2 * W, half ? b.center().y() : b.top() - U * 0.3, 4 * W, b.height() / 2 + U * 0.3));
                for (int k = 0; k < l.lines[i].count; ++k) letter(l.glyphs[l.lines[i].first + k], way, 0, 1, 0, pale(colourOf(i), in(i * 0.15, 0.3) * (1 - out(0, 0.35))));
                p.restore();
            }
        }
        break;
    case Glitch: {
        const int tick = int(t * 18);
        const double burst = chance(tick / 5) > 0.82 ? chance(tick) : 0;
        const double k = std::max({1 - in(0.05, 0.6), out(0, 0.35), burst * 0.55});
        const double seen = (since < 0.06 || (k > 0.6 && chance(tick + 9) < 0.25)) ? 0.15 : 1 - out(0, 0.08);
        for (int i = 0; i < int(l.lines.size()); ++i) {
            const QPainterPath path = wholeLine(i);
            const QRectF b = l.lines[i].box;
            if (k < 0.02) {
                shadow(path, seen);
                p.setBrush(colourOf(i));
                p.drawPath(path);
                continue;
            }
            const int bands = 7;
            for (int s = 0; s < bands; ++s) {
                const double dx = (chance(tick * 7 + s + i * 31) - 0.5) * k * U * (chance(tick + s * 3) > 0.55 ? 1.6 : 0.15), apart = k * U * 0.11;
                p.save();
                p.setClipRect(QRectF(-2 * W, b.top() + b.height() * s / bands, 4 * W, b.height() / bands + 0.6));
                p.translate(dx, 0);
                p.setBrush(pale(QColor(255, 30, 90), 0.8 * seen));
                p.drawPath(path.translated(-apart, 0));
                p.setBrush(pale(QColor(20, 230, 255), 0.8 * seen));
                p.drawPath(path.translated(apart, 0));
                p.setBrush(pale(colourOf(i), seen));
                p.drawPath(path);
                p.restore();
            }
        }
        break;
    }
    case Shine:
        for (int i = 0; i < int(l.lines.size()); ++i) {
            const QPainterPath path = wholeLine(i);
            const QRectF b = l.lines[i].box;
            const double a = in(i * 0.2, 0.6) * (1 - out(0, 0.5)), way = std::fmod(std::max(0., since - 0.3 - i * 0.12), 3.2) / 1.3;
            shadow(path, a);
            QLinearGradient base(b.topLeft(), b.bottomLeft());
            base.setColorAt(0.15, pale(colourOf(i), a));
            base.setColorAt(0.95, pale(i ? colourOf(i) : blend(n.accent, n.colour, 0.75), a));
            p.setBrush(base);
            p.drawPath(path);
            const double x = b.left() - U + (b.width() + 2 * U) * way;
            QLinearGradient light(QPointF(x - U * 0.7, b.top()), QPointF(x + U * 0.7, b.top() + U * 0.5));
            const QColor hot = blend(QColor(Qt::white), n.accent, 0.8);
            light.setColorAt(0, pale(hot, 0));
            light.setColorAt(0.5, pale(hot, 0.95 * a));
            light.setColorAt(1, pale(hot, 0));
            p.setBrush(light);
            p.drawPath(path);
        }
        break;
    case Border: {
        const QRectF b = l.box.adjusted(-U * 0.55, -U * 0.3, U * 0.55, U * 0.3);
        const double e = both(in(0, 0.9)), o = both(out(0, 0.6)), w = std::max(1.5, U * 0.045);
        QPainterPath a, c; // from two corners to the other two
        a.moveTo(b.topLeft()); a.lineTo(b.topRight()); a.lineTo(b.bottomRight());
        c.moveTo(b.bottomRight()); c.lineTo(b.bottomLeft()); c.lineTo(b.topLeft());
        const double far = (b.width() + b.height()) / w;
        for (const auto &half : {a, c}) {
            QPen pen(n.accent, w, Qt::CustomDashLine, Qt::FlatCap, Qt::MiterJoin);
            const double long_ = far * std::max(0.0001, e - o);
            pen.setDashPattern({long_, far * 2});
            pen.setDashOffset(-far * o);
            if (e - o > 0.001) p.strokePath(half, pen);
        }
        for (const auto &g : l.glyphs) {
            const double k = outCubic(in(0.35 + g.line * 0.15 + (g.order % 7) * 0.035, 0.6));
            letter(g, 0, (1 - k) * U * 0.25, 1, 0, pale(colourOf(g.line), k * (1 - out(0.2, 0.4))));
        }
        break;
    }
    case Fill:
        for (int i = 0; i < int(l.lines.size()); ++i) {
            const QPainterPath path = wholeLine(i);
            const QRectF b = l.lines[i].box;
            const double a = 1 - out(0, 0.45), up = both(in(0.5 + i * 0.2, 1.1)), draw = both(in(i * 0.15, 0.9)), w = std::max(1., U * (i ? 0.012 : 0.022));
            QPen pen(pale(blend(n.accent, n.colour, 0.6), a * (1 - 0.85 * up)), w, Qt::CustomDashLine, Qt::RoundCap, Qt::RoundJoin);
            const double far = U * 5 / w; // longer than the way round any letter
            pen.setDashPattern({far * std::max(0.0002, draw), far * 2});
            p.strokePath(path, pen);
            if (up > 0) {
                QPainterPath water;
                const double top = b.bottom() - (b.height() * 1.15) * up;
                water.moveTo(b.right() + U, b.bottom() + U);
                water.lineTo(b.left() - U, b.bottom() + U);
                for (double x = b.left() - U; x <= b.right() + U; x += U * 0.12) water.lineTo(x, top + std::sin(x / U * 4 + t * 7) * U * 0.05 * (1 - up));
                water.closeSubpath();
                p.save();
                p.setClipPath(water);
                p.setBrush(pale(colourOf(i), a));
                p.drawPath(path);
                p.restore();
            }
        }
        break;
    case Wave:
        for (const auto &g : l.glyphs) {
            const double e = outCubic(in(g.order * next, 0.8)), o = inCubic(out((N - 1 - g.order) * next * 0.5, 0.5));
            letter(g, 0, (1 - e + o) * U * (g.line ? 0.5 : 0.9) + std::sin(t * 3.2 - g.order * 0.42) * U * 0.055 * e, 1, std::sin(t * 3.2 - g.order * 0.42 + 1) * 2.4 * e, pale(colourOf(g.line), e * (1 - o)));
        }
        break;
    case Impact: {
        const double e = in(0, 0.32), hit = part((since - 0.32) / 0.4), o = out(0, 0.35);
        const double scale = (1 + 3.4 * std::pow(1 - outCubic(e), 1.4)) * (1 + 0.045 * t / d) * (1 + 0.5 * inCubic(o));
        const double shake = since > 0.3 && hit < 1 ? (1 - hit) * U * 0.07 : 0;
        p.translate(std::sin(since * 91) * shake, std::cos(since * 77) * shake);
        p.scale(scale, scale);
        if (hit > 0 && hit < 1) {
            p.setBrush(Qt::NoBrush);
            p.setPen(QPen(pale(n.accent, (1 - hit) * 0.8), U * 0.1 * (1 - hit) + 0.5));
            const double r = outCubic(hit) * W * 0.3 + l.box.width() * 0.2;
            p.drawEllipse(l.box.center(), r, r * 0.42);
            p.setPen(Qt::NoPen);
        }
        for (const auto &g : l.glyphs) letter(g, 0, 0, 1, 0, pale(colourOf(g.line), part(e * 1.6) * (1 - o)));
        break;
    }
    case Credits: {
        // From under the picture to over it, evenly, whatever the height of the text.
        const double from = H * (1 - n.y / 100) + l.box.height() / 2, to = -H * n.y / 100 - l.box.height() / 2, y = from + (to - from) * part(t / d);
        for (const auto &g : l.glyphs) {
            const double at = y + g.at.y() + H * n.y / 100;
            if (at > -U && at < H + U) letter(g, 0, y, 1, 0, pale(colourOf(g.line), std::min(part(at / (H * 0.12)), part((H - at) / (H * 0.12)))));
        }
        break;
    }
    case Glass: {
        const double e = outCubic(in(0, 0.6)), o = inCubic(out(0, 0.4)), k = e * (1 - o);
        const QRectF full = l.box.adjusted(-U * 0.6, -U * 0.28, U * 0.6, U * 0.28);
        const double r = std::min(full.height() / 2, U * 0.75), w = std::max(full.height() * 0.6, full.width() * (0.3 + 0.7 * k));
        const QRectF b(full.center().x() - w / 2, full.top(), w, full.height());
        QLinearGradient glass(b.topLeft(), b.bottomLeft());
        glass.setColorAt(0, QColor(38, 42, 54, int(178 * k)));
        glass.setColorAt(1, QColor(14, 16, 22, int(196 * k)));
        p.setBrush(glass);
        QLinearGradient edge(b.topLeft(), b.bottomLeft());
        edge.setColorAt(0, QColor(255, 255, 255, int(120 * k)));
        edge.setColorAt(1, QColor(255, 255, 255, int(24 * k)));
        p.setPen(QPen(edge, std::max(1.0, U * 0.02)));
        p.drawRoundedRect(b, r, r);
        p.setPen(Qt::NoPen);
        for (const auto &g : l.glyphs) {
            const double a = outCubic(in(0.22 + g.order * next * 0.5, 0.45));
            letter(g, 0, (1 - a) * U * 0.18, 1, 0, pale(colourOf(g.line), a * (1 - out(0.1, 0.3))), false);
        }
        break;
    }
    default:
        break;
    }
    p.restore();
}

} // namespace favor::title
