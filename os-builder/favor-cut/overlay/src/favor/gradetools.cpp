// SPDX-License-Identifier: GPL-3.0-or-later
#include "gradetools.h"
#include "core.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "monitor/videowidget.h"

#include <KLocalizedString>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QPointer>
#include <QtMath>

namespace fg = favor::grade;
#define FIELD(name, k) [](const Node &n) { return double(n.name) * k; }, [](Node &n, double v) { n.name = float(v / k); }

static const QColor CHANNELS[4] = {QColor(0xE6E8EE), QColor(0xF05B5B), QColor(0x4CC977), QColor(0x4F8DF7)};

static QColor hueColour(double h, double s = 0.8, double v = 0.9)
{
    return QColor::fromHsvF(float(h - std::floor(h)), float(s), float(v));
}

static QGradientStops hueStops(double s = 0.8, double v = 0.9)
{
    QGradientStops out;
    for (int k = 0; k <= 12; ++k) {
        out << QGradientStop{k / 12.0, QColor::fromHsvF(float(k == 12 ? 0 : k / 12.0), float(s), float(v))};
    }
    return out;
}

// --- Curves ---------------------------------------------------------------------------------------

static constexpr int SAMPLES = 96;

CurvesPalette::CurvesPalette(QWidget *parent)
    : Palette(parent)
{
    connect(GradeStack::self(), &GradeStack::pictureChanged, this, [this]() {
        if (isVisible()) {
            count();
            update();
        }
    });
    count();
}

void CurvesPalette::setMode(int mode)
{
    m_mode = mode;
    m_point = m_hover = -1;
    count();
    place();
    update();
}

void CurvesPalette::count()
{
    m_bars.fill(0, 192);
    const QImage i = GradeStack::self()->shown();
    for (int y = 0; y < i.height(); y += 2) {
        const uchar *p = i.constScanLine(y);
        for (int x = 0; x < i.width(); x += 2, p += 8) {
            if (m_mode == Custom) {
                for (int c = 0; c < 3; ++c) {
                    m_bars[c * 64 + p[c] / 4] += 1;
                }
                continue;
            }
            const float c[3] = {p[0] / 255.f, p[1] / 255.f, p[2] / 255.f};
            const auto h = fg::hsl(c);
            const float hi = std::max({c[0], c[1], c[2]}), lo = std::min({c[0], c[1], c[2]});
            if (m_mode <= HueLum) {
                m_bars[qMin(63, int(h[0] * 64))] += hi - lo; // grey has no hue
            } else {
                m_bars[qMin(63, int((m_mode == LumSat ? fg::luma(c) : hi > 0 ? (hi - lo) / hi : 0) * 64))] += 1;
            }
        }
    }
    double top = 1;
    for (double b : std::as_const(m_bars)) {
        top = qMax(top, b);
    }
    for (double &b : m_bars) {
        b = std::pow(b / top, 0.45);
    }
}

void CurvesPalette::place()
{
    const double W = width(), pad = 10;
    m_modes.clear();
    const double mw = (W - pad * 2 - 30) / 6;
    for (int i = 0; i < 6; ++i) {
        m_modes << QRectF(pad + i * mw, 6, mw - 4, 22);
    }
    m_reset = QRectF(W - pad - 24, 5, 24, 24);
    m_channels.clear();
    const double side = m_mode == Custom ? 30 : 0;
    if (m_mode == Custom) {
        for (int i = 0; i < 4; ++i) {
            m_channels << QRectF(W - pad - 24, 42 + i * 30, 24, 24);
        }
    }
    m_canvas = QRectF(pad, 36, W - pad * 2 - side - (side ? 4 : 0), qMax(40.0, height() - 36.0 - pad));
}

QPointF CurvesPalette::at(float x, float y) const
{
    const QRectF c = m_canvas.adjusted(6, 6, -6, -6);
    return {c.left() + x * c.width(), c.bottom() - y * c.height()};
}

static fg::Points &started(fg::Points &p, int curve)
{
    if (p.empty() && !fg::aroundTheWheel(curve)) {
        p = fg::neutralIsHalf(curve) ? fg::Points{{0.f, 0.5f}, {1.f, 0.5f}} : fg::Points{{0.f, 0.f}, {1.f, 1.f}};
    }
    return p;
}

int CurvesPalette::pointAt(const QPointF &pos) const
{
    Node n = GradeStack::self()->node();
    const auto &p = started(n.curve[curve()], curve());
    int best = -1;
    double far = 11;
    for (size_t i = 0; i < p.size(); ++i) {
        const QPointF d = at(p[i].first, p[i].second) - pos;
        if (std::hypot(d.x(), d.y()) < far) {
            far = std::hypot(d.x(), d.y());
            best = int(i);
        }
    }
    return best;
}

bool CurvesPalette::pressed(const QPointF &pos, Qt::KeyboardModifiers, Qt::MouseButton b)
{
    auto *g = GradeStack::self();
    const int c = curve();
    if (b == Qt::LeftButton) {
        for (int i = 0; i < m_modes.size(); ++i) {
            if (m_modes.at(i).contains(pos)) {
                setMode(i);
                return false;
            }
        }
        for (int i = 0; i < m_channels.size(); ++i) {
            if (m_channels.at(i).contains(pos)) {
                m_channel = i;
                update();
                return false;
            }
        }
        if (m_reset.contains(pos)) {
            g->change([c](Node &n) { n.curve[c].clear(); });
            return false;
        }
    }
    if (!m_canvas.contains(pos)) {
        return false;
    }
    m_point = pointAt(pos);
    if (b == Qt::RightButton) {
        if (m_point >= 0) {
            g->change([&](Node &n) {
                auto &p = started(n.curve[c], c);
                const bool end = !fg::aroundTheWheel(c) && (m_point == 0 || m_point == int(p.size()) - 1);
                if (!end) {
                    p.erase(p.begin() + m_point);
                }
            });
        }
        m_point = -1;
        return false;
    }
    if (m_point < 0) {
        const QRectF in = m_canvas.adjusted(6, 6, -6, -6);
        const float x = float(qBound(0.0, (pos.x() - in.left()) / in.width(), 1.0));
        g->change([&](Node &n) {
            auto &p = started(n.curve[c], c);
            const bool ring = fg::aroundTheWheel(c);
            const float y = p.empty() ? 0.5f : fg::Line(p, ring)(x);
            if (ring && p.empty()) { // two neighbours keep the rest of the colours as they are
                for (float side : {-0.09f, 0.09f}) {
                    p.emplace_back(x + side - std::floor(x + side), 0.5f);
                }
            }
            p.emplace_back(x, y);
            std::stable_sort(p.begin(), p.end(), [](auto &a, auto &b) { return a.first < b.first; });
        });
        m_point = pointAt(at(x, [&]() {
            const auto &p = g->node().curve[c];
            for (const auto &q : p) {
                if (qAbs(q.first - x) < 0.0002f) {
                    return q.second;
                }
            }
            return 0.5f;
        }()));
    }
    setCursor(Qt::ClosedHandCursor);
    return m_point >= 0;
}

void CurvesPalette::dragged(const QPointF &pos, Qt::KeyboardModifiers)
{
    const QRectF in = m_canvas.adjusted(6, 6, -6, -6);
    const int c = curve();
    GradeStack::self()->change([&](Node &n) {
        auto &p = started(n.curve[c], c);
        if (m_point < 0 || m_point >= int(p.size())) {
            return;
        }
        const float gap = 0.01f;
        const float left = m_point > 0 ? p[size_t(m_point) - 1].first + gap : 0, right = m_point + 1 < int(p.size()) ? p[size_t(m_point) + 1].first - gap : 1;
        p[size_t(m_point)] = {std::clamp(float((pos.x() - in.left()) / in.width()), left, std::max(left, right)),
                              std::clamp(float((in.bottom() - pos.y()) / in.height()), 0.f, 1.f)};
    });
    update();
}

void CurvesPalette::released()
{
    m_point = -1;
}

void CurvesPalette::hovered(const QPointF &pos)
{
    m_hover = m_canvas.contains(pos) ? pointAt(pos) : -1;
    if (m_canvas.contains(pos)) {
        setCursor(m_hover >= 0 ? Qt::OpenHandCursor : Qt::CrossCursor);
    }
}

bool CurvesPalette::doubled(const QPointF &pos)
{
    const int i = pointAt(pos), c = curve();
    if (i < 0) {
        return false;
    }
    GradeStack::self()->change([&](Node &n) { // the point goes back to where nothing is changed
        auto &p = started(n.curve[c], c);
        p[size_t(i)].second = fg::neutralIsHalf(c) ? 0.5f : p[size_t(i)].first;
    });
    return true;
}

void CurvesPalette::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setOpacity(glide(1, usable() ? 1 : 0.4, 0.08));
    const QString names[6] = {i18nc("curves", "Custom"), i18nc("curves", "Hue vs Hue"), i18nc("curves", "Hue vs Sat"),
                              i18nc("curves", "Hue vs Lum"), i18nc("curves", "Lum vs Sat"), i18nc("curves", "Sat vs Sat")};
    for (int i = 0; i < 6; ++i) {
        paintButton(p, m_modes.at(i), names[i], i == m_mode, m_modes.at(i).contains(m_at), 10 + i * 2);
    }
    Node n = GradeStack::self()->node();
    paintReset(p, m_reset, !n.curve[curve()].empty(), 5, m_reset.contains(m_at));
    for (int i = 0; i < m_channels.size(); ++i) {
        const QRectF r = m_channels.at(i);
        const double on = glide(30 + i, i == m_channel ? 1 : 0, 0.05);
        QColor c = CHANNELS[i];
        c.setAlphaF(float(0.12 + 0.75 * on));
        p.setBrush(c);
        p.setPen(QPen(CHANNELS[i], r.contains(m_at) ? 1.8 : 1.1));
        p.drawEllipse(r.center(), 9 + on, 9 + on);
        p.setFont(Favor::smallFont());
        p.setPen(on > 0.5 ? t.onAccent : CHANNELS[i]);
        p.drawText(r, Qt::AlignCenter, QStringLiteral("YRGB").at(i));
    }
    // The field
    QPainterPath field;
    field.addRoundedRect(m_canvas, 7, 7);
    p.setPen(Qt::NoPen);
    p.fillPath(field, t.field);
    p.save();
    p.setClipPath(field);
    const QRectF in = m_canvas.adjusted(6, 6, -6, -6);
    const bool hues = m_mode >= HueHue && m_mode <= HueLum;
    if (hues) {
        QLinearGradient g(in.topLeft(), in.topRight());
        g.setStops(hueStops());
        p.save();
        p.setOpacity(p.opacity() * 0.16);
        p.fillRect(m_canvas, g);
        p.restore();
        p.fillRect(QRectF(m_canvas.left(), m_canvas.bottom() - 4, m_canvas.width(), 4), g);
    }
    p.setPen(QPen(QColor(255, 255, 255, 16), 1));
    for (int k = 1; k < 4; ++k) {
        p.drawLine(at(k / 4.f, 0), at(k / 4.f, 1));
        p.drawLine(at(0, k / 4.f), at(1, k / 4.f));
    }
    // What is in the picture
    const int sets = m_mode == Custom ? 3 : 1;
    p.setCompositionMode(QPainter::CompositionMode_Plus);
    for (int s = 0; s < sets; ++s) {
        QPainterPath hill(at(0, 0));
        for (int k = 0; k < 64; ++k) {
            hill.lineTo(at((k + 0.5f) / 64, float(glideFrom(2000 + s * 64 + k, 0, m_bars.at(s * 64 + k), 0.07) * 0.8)));
        }
        hill.lineTo(at(1, 0));
        QColor c = m_mode == Custom ? CHANNELS[s + 1] : t.textDim;
        c.setAlphaF(m_mode == Custom ? 0.17f : 0.2f);
        p.setPen(Qt::NoPen);
        p.setBrush(c);
        p.drawPath(hill);
    }
    p.setCompositionMode(QPainter::CompositionMode_SourceOver);
    // The lines; the current one on top
    QList<int> lines;
    if (m_mode == Custom) {
        for (int c = 0; c < 4; ++c) {
            if (c != m_channel) {
                lines << c;
            }
        }
    }
    lines << curve();
    for (int c : std::as_const(lines)) {
        const bool own = c == curve();
        if (!own && n.curve[c].empty()) {
            continue;
        }
        const fg::Line line(n.curve[c], fg::aroundTheWheel(c));
        QPainterPath path;
        for (int k = 0; k <= SAMPLES; ++k) {
            const float x = k / float(SAMPLES), rest = fg::neutralIsHalf(c) ? 0.5f : x, y = line.empty() ? rest : line(x);
            const quint64 key = 10000 + quint64(c) * 200 + k;
            if (own && m_point >= 0) {
                hold(key, y);
            }
            const QPointF q = at(x, float(glideFrom(key, rest, y, 0.05)));
            k ? path.lineTo(q) : path.moveTo(q);
        }
        const QColor colour = m_mode == Custom ? CHANNELS[c] : t.accent;
        if (own) {
            QColor glow = colour;
            for (double w : {9.0, 5.0}) {
                glow.setAlphaF(0.10f);
                p.setPen(QPen(glow, w, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                p.setBrush(Qt::NoBrush);
                p.drawPath(path);
            }
        }
        QColor pen = colour;
        pen.setAlphaF(own ? 1.f : 0.45f);
        if (own && hues) {
            QLinearGradient g(in.topLeft(), in.topRight());
            g.setStops(hueStops(0.55, 1));
            p.setPen(QPen(g, 2.2, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        } else {
            p.setPen(QPen(pen, own ? 2.0 : 1.3, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        }
        p.setBrush(Qt::NoBrush);
        p.drawPath(path);
    }
    p.restore();
    const auto &points = started(n.curve[curve()], curve());
    for (size_t i = 0; i < points.size(); ++i) {
        const bool mine = int(i) == m_point, near = int(i) == m_hover;
        const quint64 key = 3000 + i;
        const double big = glide(key, mine ? 1 : near ? 0.6 : 0, 0.04);
        const QPointF q = at(points[i].first, points[i].second);
        const QColor c = hues ? hueColour(points[i].first, 0.6, 1) : m_mode == Custom ? CHANNELS[m_channel] : t.accent;
        QColor halo = c;
        halo.setAlphaF(float(0.3 * big));
        p.setPen(Qt::NoPen);
        p.setBrush(halo);
        p.drawEllipse(q, 6 + 6 * big, 6 + 6 * big);
        p.setPen(QPen(c, 1.8));
        p.setBrush(mine ? c : t.field);
        p.drawEllipse(q, 4.2 + big, 4.2 + big);
    }
    p.setPen(QPen(t.border, 1));
    p.setBrush(Qt::NoBrush);
    p.drawPath(field);
}

// --- The key --------------------------------------------------------------------------------------

QualifierPalette::QualifierPalette(QWidget *parent)
    : Palette(parent)
{
}

void QualifierPalette::place()
{
    const double pad = 12, W = width() - pad * 2;
    for (int i = 0; i < 4; ++i) {
        m_buttons[i] = QRectF(pad + i * (W + 6) / 4, 8, (W + 6) / 4 - 6, 24);
    }
    const double row = qBound(38.0, (height() - 44.0) / 3, 76.0);
    for (int i = 0; i < 3; ++i) {
        m_bars[i] = QRectF(pad, 44 + i * row + 18, W, row - 26);
    }
}

/// Outer and inner ends: full softness, low, high, full softness.
void QualifierPalette::edges(const Node &n, int bar, double out[4])
{
    if (bar == 0) {
        out[1] = n.keyHue[0] - n.keyHue[1];
        out[2] = n.keyHue[0] + n.keyHue[1];
        out[0] = out[1] - n.keyHue[2];
        out[3] = out[2] + n.keyHue[2];
        return;
    }
    const float *r = bar == 1 ? n.keySat : n.keyLum;
    out[1] = r[0];
    out[2] = r[1];
    out[0] = r[0] - r[2];
    out[3] = r[1] + r[3];
}

int QualifierPalette::partAt(int bar, double x) const
{
    double e[4];
    edges(GradeStack::self()->node(), bar, e);
    const double u = (x - m_bars[bar].left()) / m_bars[bar].width();
    const auto far = [&](double v) { return bar == 0 ? qAbs(std::remainder(u - v, 1.0)) : qAbs(u - qBound(0.0, v, 1.0)); };
    const double near = 9 / m_bars[bar].width();
    const std::pair<int, double> all[4] = {{Low, far(e[1])}, {High, far(e[2])}, {LowSoft, far(e[0])}, {HighSoft, far(e[3])}};
    const auto best = std::min_element(all, all + 4, [](auto &a, auto &b) { return a.second < b.second; });
    if (best->second < near) {
        return best->first;
    }
    return Whole;
}

bool QualifierPalette::pressed(const QPointF &pos, Qt::KeyboardModifiers, Qt::MouseButton b)
{
    if (b != Qt::LeftButton) {
        return false;
    }
    auto *g = GradeStack::self();
    if (m_buttons[0].contains(pos)) {
        MonitorTools::self()->setPicking(!MonitorTools::self()->picking());
    } else if (m_buttons[1].contains(pos)) {
        g->change([](Node &n) { n.key = true; });
        g->highlight(!g->highlighted());
    } else if (m_buttons[2].contains(pos)) {
        g->change([](Node &n) {
            n.keyInvert = !(n.key && n.keyInvert);
            n.key = true;
        });
    } else if (m_buttons[3].contains(pos)) {
        g->highlight(false);
        g->change([](Node &n) {
            const Node rest;
            n.key = n.keyInvert = false;
            std::copy_n(rest.keyHue, 3, n.keyHue);
            std::copy_n(rest.keySat, 4, n.keySat);
            std::copy_n(rest.keyLum, 4, n.keyLum);
        });
    }
    for (int i = 0; i < 3; ++i) {
        if (m_bars[i].adjusted(-6, -4, 6, 4).contains(pos)) {
            m_bar = i;
            m_part = partAt(i, pos.x());
            m_grab = (pos.x() - m_bars[i].left()) / m_bars[i].width();
            return true;
        }
    }
    return false;
}

void QualifierPalette::dragged(const QPointF &pos, Qt::KeyboardModifiers)
{
    const double u = (pos.x() - m_bars[m_bar].left()) / m_bars[m_bar].width(), by = u - m_grab;
    m_grab = u;
    GradeStack::self()->change([&](Node &n) {
        n.key = true;
        if (m_bar == 0) {
            float *h = n.keyHue;
            const double from = qAbs(std::remainder(u - h[0], 1.0));
            if (m_part == Whole) {
                h[0] = float(h[0] + by - std::floor(h[0] + by));
            } else if (m_part == Low || m_part == High) {
                h[1] = float(qBound(0.005, from, 0.5));
            } else {
                h[2] = float(qBound(0.0, from - h[1], 0.4));
            }
            return;
        }
        float *r = m_bar == 1 ? n.keySat : n.keyLum;
        if (m_part == Whole) {
            const float d = float(qBound(double(-r[0]), by, double(1 - r[1])));
            r[0] += d;
            r[1] += d;
        } else if (m_part == Low) {
            r[0] = float(qBound(0.0, u, r[1] - 0.01));
        } else if (m_part == High) {
            r[1] = float(qBound(r[0] + 0.01, u, 1.0));
        } else if (m_part == LowSoft) {
            r[2] = float(qBound(0.0, r[0] - u, 1.0));
        } else {
            r[3] = float(qBound(0.0, u - r[1], 1.0));
        }
    });
    update();
}

void QualifierPalette::hovered(const QPointF &pos)
{
    m_hover = -1;
    for (int i = 0; i < 3; ++i) {
        if (m_bars[i].adjusted(-6, -4, 6, 4).contains(pos)) {
            const int part = partAt(i, pos.x());
            m_hover = i * 10 + part;
            setCursor(part == Whole ? Qt::OpenHandCursor : Qt::SizeHorCursor);
        }
    }
}

void QualifierPalette::pick(const QColor &colour, bool more)
{
    const float c[3] = {colour.redF(), colour.greenF(), colour.blueF()};
    const auto v = fg::hsl(c);
    GradeStack::self()->change([&](Node &n) {
        n.key = true;
        const auto widen = [&](float *r, float at) {
            if (more) {
                r[0] = std::min(r[0], std::max(0.f, at - 0.04f));
                r[1] = std::max(r[1], std::min(1.f, at + 0.04f));
            } else {
                r[0] = std::max(0.f, at - 0.18f);
                r[1] = std::min(1.f, at + 0.18f);
                r[2] = r[3] = 0.1f;
            }
        };
        if (!more) {
            n.keyHue[0] = v[0];
            n.keyHue[1] = v[1] < 0.06f ? 0.5f : 0.035f; // grey: any hue
            n.keyHue[2] = 0.04f;
        } else if (v[1] >= 0.06f) {
            const float d = float(std::remainder(double(v[0]) - n.keyHue[0], 1.0));
            const float grow = std::max(0.f, std::abs(d) + 0.01f - n.keyHue[1]) / 2;
            n.keyHue[0] += d > 0 ? grow : -grow;
            n.keyHue[0] -= std::floor(n.keyHue[0]);
            n.keyHue[1] = std::min(0.5f, n.keyHue[1] + grow);
        }
        widen(n.keySat, std::min(1.f, v[1]));
        widen(n.keyLum, v[2]);
    });
}

void QualifierPalette::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setOpacity(glide(1, usable() ? 1 : 0.4, 0.08));
    auto *g = GradeStack::self();
    const Node n = g->node();
    const QString names[4] = {i18nc("key", "Pick Color"), i18nc("key", "Highlight"), i18nc("key", "Invert"), i18nc("key", "Reset")};
    const bool on[4] = {MonitorTools::self() && MonitorTools::self()->picking(), g->highlighted(), n.key && n.keyInvert, false};
    for (int i = 0; i < 4; ++i) {
        paintButton(p, m_buttons[i], names[i], on[i], m_buttons[i].contains(m_at), 10 + i * 2);
    }
    const double lit = glide(5, n.key ? 1 : 0.35, 0.08);
    const QString titles[3] = {i18nc("color correction", "Hue"), i18nc("color correction", "Saturation"), i18nc("key", "Luminance")};
    for (int i = 0; i < 3; ++i) {
        const QRectF r = m_bars[i];
        double e[4];
        edges(n, i, e);
        for (int k = 0; k < 4; ++k) {
            if (m_dragging && m_bar == i) {
                hold(40 + i * 4 + k, e[k]);
            }
            e[k] = glide(40 + i * 4 + k, e[k], 0.05);
        }
        p.setFont(Favor::smallFont());
        p.setPen(t.textDim);
        Favor::fitText(p, QRectF(r.left(), r.top() - 18, r.width() / 2, 16), Qt::AlignLeft | Qt::AlignVCenter, titles[i]);
        p.setFont(Favor::digitsFont(-0.5));
        p.drawText(QRectF(r.center().x(), r.top() - 18, r.width() / 2, 16), Qt::AlignRight | Qt::AlignVCenter,
                   i == 0 ? QStringLiteral("%1° ± %2°").arg(qRound(n.keyHue[0] * 360)).arg(qRound(n.keyHue[1] * 360))
                          : QStringLiteral("%1 – %2").arg(qRound(e[1] * 100)).arg(qRound(e[2] * 100)));
        QLinearGradient band(r.topLeft(), r.topRight());
        const double hue = n.keyHue[0];
        if (i == 0) {
            band.setStops(hueStops(0.78, 0.86));
        } else if (i == 1) {
            band.setStops({{0, QColor(0x6B6D75)}, {1, hueColour(hue, 0.9, 0.9)}});
        } else {
            band.setStops({{0, QColor(0x0A0A0C)}, {1, QColor(0xF2F3F6)}});
        }
        QPainterPath shape;
        shape.addRoundedRect(r, 6, 6);
        p.save();
        p.setClipPath(shape);
        p.fillRect(r, t.field);
        p.setOpacity(p.opacity() * 0.25);
        p.fillRect(r, band);
        p.setOpacity(p.opacity() * 4 * lit);
        // What is taken, in full colour, with its soft sides.
        for (int turn = i == 0 ? -1 : 0; turn <= (i == 0 ? 1 : 0); ++turn) {
            const auto x = [&](double v) { return r.left() + (v + turn) * r.width(); };
            QPainterPath taken(QPointF(x(e[0]), r.bottom()));
            taken.lineTo(x(e[1]), r.top());
            taken.lineTo(x(e[2]), r.top());
            taken.lineTo(x(e[3]), r.bottom());
            taken.closeSubpath();
            p.fillPath(taken, band);
            p.setPen(QPen(QColor(255, 255, 255, 170), 1.3));
            p.setBrush(Qt::NoBrush);
            p.drawPath(taken);
        }
        p.restore();
        for (int k : {1, 2}) {
            double v = i == 0 ? e[k] - std::floor(e[k]) : qBound(0.0, e[k], 1.0);
            const int part = k == 1 ? Low : High;
            const double warm = glide(80 + i * 4 + k, m_hover == i * 10 + part || (m_dragging && m_bar == i && m_part == part) ? 1 : 0, 0.04);
            const double x = r.left() + v * r.width(), w = 3 + 1.5 * warm;
            p.setPen(QPen(QColor(0, 0, 0, 120), 1));
            p.setBrush(Favor::mix(t.accent, QColor(0xF4F5F8), warm));
            p.drawRoundedRect(QRectF(x - w, r.top() - 2 - warm, w * 2, r.height() + 4 + 2 * warm), w, w);
        }
        p.setPen(QPen(t.border, 1));
        p.setBrush(Qt::NoBrush);
        p.drawPath(shape);
    }
}

// --- The window -----------------------------------------------------------------------------------

WindowPalette::WindowPalette(QWidget *parent)
    : Palette(parent)
{
    m_controls = {
        {i18nc("window of a color node", "Width"), 1, 150, 25, 0.2, 1, FIELD(w, 100), true},
        {i18nc("window of a color node", "Height"), 1, 150, 25, 0.2, 1, FIELD(h, 100), true},
        {i18nc("window of a color node", "Horizontal"), -20, 120, 50, 0.2, 1, FIELD(x, 100), true},
        {i18nc("window of a color node", "Vertical"), -20, 120, 50, 0.2, 1, FIELD(y, 100), true},
        {i18n("Rotation"), -180, 180, 0, 0.5, 1, FIELD(turn, 1), true},
        {i18nc("window of a color node", "Softness"), 0, 60, 10, 0.2, 1, FIELD(soft, 100), true},
        {i18n("Opacity"), 0, 100, 100, 0.3, 0, FIELD(opacity, 1), true},
    };
}

void WindowPalette::place()
{
    const double pad = 12, W = width() - pad * 2;
    for (int i = 0; i < 4; ++i) {
        m_shapes[i] = QRectF(pad + i * 42, 6, 38, 28);
    }
    const double from = pad + 4 * 42 + 6, w = (W + pad - from + 6) / 3;
    for (int i = 0; i < 3; ++i) {
        m_buttons[i] = QRectF(from + i * w, 8, w - 6, 24);
    }
    const double row = qBound(18.0, (height() - 46.0) / m_controls.size(), 32.0);
    for (int i = 0; i < m_controls.size(); ++i) {
        m_controls[i].rect = QRectF(pad, 42 + i * row, W, row);
    }
}

bool WindowPalette::pressed(const QPointF &pos, Qt::KeyboardModifiers, Qt::MouseButton)
{
    auto *g = GradeStack::self();
    for (int i = 0; i < 4; ++i) {
        if (m_shapes[i].contains(pos)) {
            g->change([i](Node &n) {
                if (i == Node::Gradient && n.shape != i) {
                    n.soft = 0.3f;
                }
                n.shape = i;
            });
        }
    }
    if (m_buttons[0].contains(pos)) {
        g->change([](Node &n) { n.shape = n.shape ? n.shape : int(Node::Circle); });
        g->highlight(!g->highlighted());
    } else if (m_buttons[1].contains(pos)) {
        g->change([](Node &n) { n.shapeInvert = !n.shapeInvert; });
    } else if (m_buttons[2].contains(pos)) {
        g->highlight(false);
        g->change([](Node &n) {
            const Node r;
            n.x = r.x, n.y = r.y, n.w = r.w, n.h = r.h, n.turn = r.turn, n.soft = r.soft, n.shapeInvert = false, n.shape = 0, n.opacity = 100;
        });
    }
    return false;
}

void WindowPalette::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setOpacity(glide(1, usable() ? 1 : 0.4, 0.08));
    auto *g = GradeStack::self();
    const Node n = g->node();
    for (int i = 0; i < 4; ++i) {
        paintButton(p, m_shapes[i], {}, n.shape == i, m_shapes[i].contains(m_at), 10 + i * 2);
        const QPointF c = m_shapes[i].center();
        p.setBrush(Qt::NoBrush);
        p.setPen(QPen(n.shape == i ? t.text : t.textDim, 1.6, Qt::SolidLine, Qt::RoundCap));
        if (i == Node::None) {
            p.drawEllipse(c, 6, 6);
            p.drawLine(c + QPointF(-4.2, 4.2), c + QPointF(4.2, -4.2));
        } else if (i == Node::Circle) {
            p.drawEllipse(c, 9, 6.5);
        } else if (i == Node::Box) {
            p.drawRoundedRect(QRectF(c.x() - 9, c.y() - 6, 18, 12), 1.5, 1.5);
        } else {
            QLinearGradient fall(c - QPointF(0, 7), c + QPointF(0, 7));
            fall.setColorAt(0, n.shape == i ? t.text : t.textDim);
            fall.setColorAt(1, Qt::transparent);
            p.setPen(Qt::NoPen);
            p.setBrush(fall);
            p.drawRoundedRect(QRectF(c.x() - 9, c.y() - 7, 18, 14), 2, 2);
        }
    }
    const QString names[3] = {i18nc("key", "Highlight"), i18nc("key", "Invert"), i18nc("key", "Reset")};
    const bool on[3] = {g->highlighted(), n.shapeInvert, false};
    for (int i = 0; i < 3; ++i) {
        paintButton(p, m_buttons[i], names[i], on[i], m_buttons[i].contains(m_at), 30 + i * 2);
    }
    for (int i = 0; i < m_controls.size(); ++i) {
        // Without a shape only the strength of the node means something.
        const bool means = n.shape != Node::None || i == m_controls.size() - 1;
        p.save();
        p.setOpacity(p.opacity() * glide(50 + i, means ? 1 : 0.35, 0.06));
        paintControl(p, i);
        p.restore();
    }
}

// --- Tabs -----------------------------------------------------------------------------------------

GradeTools::GradeTools(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    m_curves = new CurvesPalette(this);
    m_qualifier = new QualifierPalette(this);
    m_window = new WindowPalette(this);
    m_pages = {m_curves, m_qualifier, m_window};
    m_slide.setDuration(Favor::tokens().animations ? 280 : 0);
    m_slide.setEasingCurve(QEasingCurve::OutCubic);
    connect(&m_slide, &QVariantAnimation::valueChanged, this, [this]() { arrange(); });
    if (auto *m = MonitorTools::self()) {
        connect(m, &MonitorTools::picked, m_qualifier, &QualifierPalette::pick);
        connect(m, &MonitorTools::pickingChanged, m_qualifier, qOverload<>(&QWidget::update));
    }
    m_slide.setStartValue(0.0);
    m_slide.setEndValue(0.0);
    arrange();
}

void GradeTools::setTab(int tab)
{
    if (tab == m_tab) {
        return;
    }
    const double from = m_slide.currentValue().toDouble();
    m_tab = tab;
    m_slide.stop();
    m_slide.setStartValue(from);
    m_slide.setEndValue(double(tab));
    m_slide.start();
    if (auto *m = MonitorTools::self()) {
        m->setPicking(false);
        m->setShaping(tab == 2);
    }
    update();
}

void GradeTools::arrange()
{
    const double at = m_slide.currentValue().toDouble();
    for (int i = 0; i < m_pages.size(); ++i) {
        const int x = qRound((i - at) * width());
        m_pages.at(i)->setGeometry(x, 34, width(), qMax(1, height() - 34));
        m_pages.at(i)->setVisible(qAbs(x) < width());
    }
    update(0, 0, width(), 34);
}

QRectF GradeTools::tabRect(int i) const
{
    const double w = qMin(150.0, (width() - 16.0) / 3);
    return {width() / 2.0 - w * 1.5 + i * w, 0, w, 32};
}

void GradeTools::resizeEvent(QResizeEvent *)
{
    arrange();
}

void GradeTools::mousePressEvent(QMouseEvent *e)
{
    for (int i = 0; i < 3; ++i) {
        if (tabRect(i).contains(e->position())) {
            setTab(i);
        }
    }
}

void GradeTools::mouseMoveEvent(QMouseEvent *e)
{
    m_hover = -1;
    for (int i = 0; i < 3; ++i) {
        if (tabRect(i).contains(e->position())) {
            m_hover = i;
        }
    }
    setCursor(m_hover >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void GradeTools::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void GradeTools::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const QString names[3] = {i18nc("palette", "Curves"), i18nc("palette", "Qualifier"), i18nc("palette", "Window")};
    const double at = m_slide.currentValue().toDouble();
    const QRectF r = tabRect(0);
    const double x = r.center().x() + at * r.width();
    QRadialGradient light(QPointF(x, 32), 60);
    QColor c = t.accent;
    c.setAlphaF(0.22f);
    light.setColorAt(0, c);
    c.setAlphaF(0);
    light.setColorAt(1, c);
    p.fillRect(QRectF(x - 60, 0, 120, 32), light);
    p.setPen(QPen(t.border, 1));
    p.drawLine(QPointF(8, 32.5), QPointF(width() - 8, 32.5));
    p.setPen(Qt::NoPen);
    p.setBrush(t.accent);
    p.drawRoundedRect(QRectF(x - 20, 31, 40, 2.5), 1.2, 1.2);
    QFont f = font();
    for (int i = 0; i < 3; ++i) {
        const double on = qMax(0.0, 1 - qAbs(at - i)), warm = glide(i, m_hover == i ? 1 : 0, 0.04);
        f.setWeight(i == m_tab ? QFont::DemiBold : QFont::Medium);
        p.setFont(f);
        p.setPen(Favor::mix(t.text, t.textDim, qMax(on, warm)));
        Favor::fitText(p, tabRect(i).adjusted(6, 0, -6, 0), Qt::AlignCenter, names[i]);
    }
}

// --- On the monitor -------------------------------------------------------------------------------

MonitorTools *MonitorTools::self()
{
    static QPointer<MonitorTools> s;
    if (!s) {
        Monitor *m = pCore->monitorManager() ? pCore->monitorManager()->projectMonitor() : nullptr;
        if (auto *v = m ? m->findChild<VideoWidget *>() : nullptr) {
            s = new MonitorTools(v);
        }
    }
    return s;
}

MonitorTools::MonitorTools(VideoWidget *over)
    : Living(over)
    , m_monitor(over)
{
    setMouseTracking(true);
    setAttribute(Qt::WA_NoSystemBackground);
    setAttribute(Qt::WA_TranslucentBackground);
    over->installEventFilter(this);
    setGeometry(QRect(QPoint(), over->size()));
    connect(GradeStack::self(), &GradeStack::changed, this, [this]() { refresh(); });
    connect(GradeStack::self(), &GradeStack::clipChanged, this, [this]() { refresh(); });
    hide();
}

void MonitorTools::setPicking(bool on)
{
    if (on != m_picking) {
        m_picking = on;
        refresh();
        Q_EMIT pickingChanged();
    }
}

void MonitorTools::setShaping(bool on)
{
    m_shaping = on;
    refresh();
}

void MonitorTools::refresh()
{
    const bool shape = m_shaping && GradeStack::self()->clip() >= 0 && GradeStack::self()->node().shape != Node::None;
    setVisible(m_picking || shape);
    if (isVisible()) {
        setGeometry(QRect(QPoint(), m_monitor->size()));
        raise();
        update();
    }
}

bool MonitorTools::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_monitor && e->type() == QEvent::Resize) {
        setGeometry(QRect(QPoint(), m_monitor->size()));
    }
    return false;
}

QRectF MonitorTools::picture() const
{
    const QRectF r = m_monitor->rect();
    const double zoom = m_monitor->zoom();
    const QPointF mid(m_monitor->width() / 2.0, m_monitor->height() / 2.0);
    return QRectF(mid + (r.topLeft() - mid) * zoom - QPointF(m_monitor->offset()), r.size() * zoom);
}

QPointF MonitorTools::point(const Node &n, Handle h) const
{
    const QRectF r = picture();
    const QPointF mid(r.left() + n.x * r.width(), r.top() + n.y * r.height());
    const double a = qDegreesToRadians(double(n.turn)), H = r.height();
    const auto to = [&](double x, double y) { return mid + QPointF(x * std::cos(a) - y * std::sin(a), x * std::sin(a) + y * std::cos(a)) * H; };
    const bool fall = n.shape == Node::Gradient;
    switch (h) {
    case Width:
        return to(n.w, 0);
    case Height:
        return fall ? mid : to(0, n.h);
    case Corner:
        return n.shape == Node::Circle ? to(n.w * M_SQRT1_2, n.h * M_SQRT1_2) : to(n.w, n.h);
    case Turn:
        return to(0, fall ? -0.18 : -n.h - 0.07);
    case Soft:
        return fall ? to(0, n.soft) : to(-n.w - n.soft, 0);
    default:
        return mid;
    }
}

MonitorTools::Handle MonitorTools::handleAt(const QPointF &p) const
{
    const Node n = GradeStack::self()->node();
    if (!m_shaping || n.shape == Node::None) {
        return None;
    }
    const bool fall = n.shape == Node::Gradient;
    for (Handle h : {Turn, Soft, Corner, Width, Height}) {
        if (fall && (h == Corner || h == Width || h == Height)) {
            continue;
        }
        const QPointF d = point(n, h) - p;
        if (std::hypot(d.x(), d.y()) < 13) {
            return h;
        }
    }
    const QRectF r = picture();
    const QPointF d = (p - point(n, Centre)) / r.height();
    const double a = qDegreesToRadians(double(n.turn)), x = d.x() * std::cos(a) + d.y() * std::sin(a), y = -d.x() * std::sin(a) + d.y() * std::cos(a);
    const bool in = fall ? qAbs(y) < 0.06 : n.shape == Node::Box ? qAbs(x) < n.w && qAbs(y) < n.h : std::hypot(x / n.w, y / n.h) < 1;
    return in ? Centre : None;
}

/// The colour that goes into the node. When the clip fills the monitor it is taken from before the node, else from the monitor.
QColor MonitorTools::colourAt(const QPointF &p) const
{
    auto *g = GradeStack::self();
    const QRectF r = picture();
    const double u = (p.x() - r.left()) / r.width(), v = (p.y() - r.top()) / r.height();
    if (u < 0 || v < 0 || u >= 1 || v >= 1) {
        return {};
    }
    const auto pixel = [&](const QImage &i) {
        double c[3] = {0, 0, 0};
        int n = 0;
        for (int dy = -1; dy <= 1; ++dy) {
            for (int dx = -1; dx <= 1; ++dx) {
                const QPoint q(int(u * i.width()) + dx, int(v * i.height()) + dy);
                if (i.valid(q)) {
                    const QColor k = i.pixelColor(q);
                    c[0] += k.redF(), c[1] += k.greenF(), c[2] += k.blueF();
                    ++n;
                }
            }
        }
        return n ? QColor::fromRgbF(float(c[0] / n), float(c[1] / n), float(c[2] / n)) : QColor();
    };
    const QColor seen = pixel(g->shown());
    if (!g->source().isNull()) {
        QList<Node> before, all;
        for (int i = 0; i < g->nodes().size(); ++i) {
            if (g->nodes().at(i).on) {
                all << g->nodes().at(i).node;
                if (i < g->current()) {
                    before << g->nodes().at(i).node;
                }
            }
        }
        const QColor full = pixel(GradeStack::graded(g->source(), all));
        if (!seen.isValid() || qAbs(full.redF() - seen.redF()) + qAbs(full.greenF() - seen.greenF()) + qAbs(full.blueF() - seen.blueF()) < 0.25f) {
            return pixel(GradeStack::graded(g->source(), before));
        }
    }
    return seen;
}

void MonitorTools::mousePressEvent(QMouseEvent *e)
{
    m_last = m_at = e->position();
    if (e->button() != Qt::LeftButton) {
        if (m_picking) {
            setPicking(false);
        } else {
            e->ignore();
        }
        return;
    }
    if (m_picking) {
        const QColor c = colourAt(m_at);
        if (c.isValid()) {
            GradeStack::self()->hold(true);
            m_drag = Centre;
            Q_EMIT picked(c, e->modifiers().testFlag(Qt::ShiftModifier));
        }
        return;
    }
    m_drag = handleAt(m_at);
    if (m_drag == None) {
        e->ignore();
        return;
    }
    GradeStack::self()->hold(true);
}

void MonitorTools::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    if (m_picking) {
        if (m_drag != None) {
            const QColor c = colourAt(m_at);
            if (c.isValid()) {
                Q_EMIT picked(c, true);
            }
        }
        setCursor(Qt::CrossCursor);
        update();
        return;
    }
    if (m_drag == None) {
        m_hover = handleAt(m_at);
        setCursor(m_hover == None ? Qt::ArrowCursor : m_hover == Centre ? Qt::SizeAllCursor : Qt::PointingHandCursor);
        update();
        return;
    }
    const QRectF r = picture();
    const QPointF by = m_at - m_last;
    m_last = m_at;
    GradeStack::self()->change([&](Node &n) {
        const QPointF d = (m_at - point(n, Centre)) / r.height();
        const double a = qDegreesToRadians(double(n.turn)), x = d.x() * std::cos(a) + d.y() * std::sin(a), y = -d.x() * std::sin(a) + d.y() * std::cos(a);
        const auto size = [](double v) { return float(qBound(0.01, qAbs(v), 1.5)); };
        switch (m_drag) {
        case Width:
            n.w = size(x);
            break;
        case Height:
            n.h = size(y);
            break;
        case Corner: {
            const double now = n.shape == Node::Circle ? std::hypot(x, y) / (std::hypot(n.w, n.h) * M_SQRT1_2) : std::hypot(x, y) / std::hypot(n.w, n.h);
            n.w = size(n.w * now);
            n.h = size(n.h * now);
            break;
        }
        case Turn: {
            double to = qRadiansToDegrees(std::atan2(d.x(), -d.y()));
            if (e->modifiers().testFlag(Qt::ShiftModifier)) {
                to = qRound(to / 15) * 15;
            }
            n.turn = float(to);
            break;
        }
        case Soft:
            n.soft = float(qBound(0.0, n.shape == Node::Gradient ? y : -x - n.w, 0.6));
            break;
        default:
            n.x = float(qBound(-0.2, n.x + by.x() / r.width(), 1.2));
            n.y = float(qBound(-0.2, n.y + by.y() / r.height(), 1.2));
        }
    });
}

void MonitorTools::mouseReleaseEvent(QMouseEvent *)
{
    if (m_drag != None) {
        GradeStack::self()->hold(false);
    }
    m_drag = None;
    update();
}

void MonitorTools::wheelEvent(QWheelEvent *e)
{
    if (m_picking || handleAt(e->position()) == None) {
        e->ignore();
        return;
    }
    const float k = float(std::pow(1.05, e->angleDelta().y() / 120.0));
    GradeStack::self()->change([k](Node &n) {
        n.w = std::clamp(n.w * k, 0.01f, 1.5f);
        n.h = std::clamp(n.h * k, 0.01f, 1.5f);
    });
}

void MonitorTools::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    m_hover = None;
    update();
}

void MonitorTools::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    if (m_picking) {
        const QColor c = m_at.x() >= 0 ? colourAt(m_at) : QColor();
        if (c.isValid()) { // the colour under the pointer in a ring beside it
            const QPointF q = m_at + QPointF(30, -30);
            p.setPen(QPen(QColor(0, 0, 0, 120), 6));
            p.setBrush(c);
            p.drawEllipse(q, 17, 17);
            p.setPen(QPen(Qt::white, 2.5));
            p.drawEllipse(q, 17, 17);
        }
        return;
    }
    Node n = GradeStack::self()->node();
    if (!m_shaping || n.shape == Node::None) {
        return;
    }
    // The shape comes up from its centre, and glides when it is changed by a palette or an undo.
    const auto now = [&](quint64 key, float v) {
        if (m_drag != None) {
            hold(key, v);
        }
        return float(glide(key, v, 0.05));
    };
    n.x = now(1, n.x), n.y = now(2, n.y), n.turn = now(5, n.turn), n.soft = now(6, n.soft);
    n.w = float(glideFrom(3, 0, n.w, m_drag != None ? 0.001 : 0.05));
    n.h = float(glideFrom(4, 0, n.h, m_drag != None ? 0.001 : 0.05));
    const QRectF r = picture();
    const double H = r.height();
    p.save();
    p.translate(point(n, Centre));
    p.rotate(n.turn);
    const auto outline = [&](double more, const QPen &pen) {
        p.setPen(pen);
        p.setBrush(Qt::NoBrush);
        const double w = qMax(0.0, (n.w + more) * H), h = qMax(0.0, (n.h + more) * H);
        if (n.shape == Node::Circle) {
            p.drawEllipse(QPointF(), w, h);
        } else if (n.shape == Node::Box) {
            p.drawRoundedRect(QRectF(-w, -h, 2 * w, 2 * h), more > 0 ? more * H : 0, more > 0 ? more * H : 0);
        } else {
            p.drawLine(QPointF(-3 * H, more * H), QPointF(3 * H, more * H));
        }
    };
    QPen soft(QColor(255, 255, 255, 130), 1.2, Qt::DashLine);
    outline(n.soft, soft);
    if (n.soft < qMin(n.w, n.h) || n.shape == Node::Gradient) {
        outline(-n.soft, soft);
    }
    outline(0, QPen(QColor(0, 0, 0, 120), 4));
    outline(0, QPen(t.accent, 2));
    p.restore();
    const bool fall = n.shape == Node::Gradient;
    p.setPen(QPen(QColor(255, 255, 255, 140), 1.2));
    p.drawLine(fall ? point(n, Centre) : (point(n, Turn) * 0.0 + point(n, Centre) + (point(n, Turn) - point(n, Centre)) * (n.h / (n.h + 0.07))), point(n, Turn));
    for (Handle h : {Centre, Width, Height, Corner, Turn, Soft}) {
        if (fall && (h == Width || h == Height || h == Corner)) {
            continue;
        }
        const double big = glide(20 + h, m_drag == h ? 1 : m_hover == h ? 0.7 : 0, 0.04);
        const QPointF q = point(n, h);
        p.setPen(QPen(QColor(0, 0, 0, 130), 1));
        p.setBrush(Favor::mix(t.accent, h == Soft ? QColor(0xFBBF24) : QColor(0xF4F5F8), big));
        p.drawEllipse(q, 4.5 + 2.5 * big, 4.5 + 2.5 * big);
    }
}
