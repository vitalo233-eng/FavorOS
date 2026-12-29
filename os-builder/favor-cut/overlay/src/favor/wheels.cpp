// SPDX-License-Identifier: GPL-3.0-or-later
#include "wheels.h"

#include <KLocalizedString>
#include <QConicalGradient>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QtMath>

namespace {
constexpr int WHEELS = 4;
constexpr float neutral[WHEELS] = {0, 1, 1, 0};
constexpr float low[WHEELS] = {-1, 0.02f, 0, -1}, high[WHEELS] = {1, 4, 8, 1};
/// How far from the middle the colour goes at the edge of the wheel.
constexpr double reach[WHEELS] = {0.25, 0.5, 0.75, 0.25};
/// Directions of red, green and blue, where a vectorscope has them.
constexpr double way[3] = {104, 224, 344};
constexpr quint64 PUCK = 10, ROLL = 30, WARM = 40, BACK = 50, NUMBER = 60;

QPointF unit(int c)
{
    return {std::cos(qDegreesToRadians(way[c])), -std::sin(qDegreesToRadians(way[c]))};
}

float *of(ColorWheels::Node &n, int i)
{
    return i == 0 ? n.lift : i == 1 ? n.gamma : i == 2 ? n.gain : n.offset;
}

QPointF puck(const float *v, double r)
{
    const double y = (v[0] + v[1] + v[2]) / 3;
    QPointF p;
    for (int c = 0; c < 3; ++c) {
        p += unit(c) * (v[c] - y);
    }
    return p * (2.0 / 3 / r);
}
}

#define FIELD(name) [](const Node &n) { return double(n.name); }, [](Node &n, double v) { n.name = float(v); }

ColorWheels::ColorWheels(QWidget *parent)
    : Palette(parent)
{
    m_controls = {
        {i18nc("color correction", "Temp"), -100, 100, 0, 0.4, 1, FIELD(temp)},
        {i18nc("color correction", "Tint"), -100, 100, 0, 0.4, 1, FIELD(tint)},
        {i18nc("color correction", "Contrast"), 0, 2, 1, 0.004, 3, FIELD(contrast)},
        {i18nc("color correction, the brightness that contrast does not change", "Pivot"), 0.02, 0.98, 0.435, 0.003, 3, FIELD(pivot)},
        {i18nc("color correction, detail of the middle tones", "Mid Detail"), -100, 100, 0, 0.4, 1, FIELD(detail)},
        {i18nc("color correction", "Color Boost"), -100, 100, 0, 0.4, 1, FIELD(boost)},
        {i18nc("color correction", "Shadows"), -100, 100, 0, 0.4, 1, FIELD(shadows)},
        {i18nc("color correction", "Highlights"), -100, 100, 0, 0.4, 1, FIELD(highlights)},
        {i18nc("color correction", "Saturation"), 0, 100, 50, 0.2, 1, FIELD(sat)},
        {i18nc("color correction", "Hue"), 0, 100, 50, 0.2, 1, FIELD(hue)},
        {i18nc("color correction, how much of the brightness of the change is kept", "Lum Mix"), 0, 100, 100, 0.2, 1, FIELD(mix)},
    };
}

QSize ColorWheels::sizeHint() const
{
    return {820, 330};
}

QSize ColorWheels::minimumSizeHint() const
{
    return {420, 210};
}

void ColorWheels::place()
{
    const double gap = 8, bar = 40, W = width() - gap * 2;
    const bool bars = height() > 250;
    for (int i = 0; i < m_controls.size(); ++i) {
        const bool up = i < 5;
        const int n = up ? 5 : 6, at = up ? i : i - 5;
        const double w = W / n;
        m_controls[i].rect = bars ? QRectF(gap + at * w + 3, up ? 4 : height() - bar - 6, w - 6, bar) : QRectF();
    }
    const double top = bars ? bar + 10 : 0, bottom = bars ? bar + 12 : 0;
    const double head = 24, foot = 46, H = height() - top - bottom;
    const double w = (W - gap * (WHEELS - 1)) / WHEELS;
    for (int i = 0; i < WHEELS; ++i) {
        Place &p = m_places[i];
        p.whole = QRectF(gap + i * (w + gap), top, w, H);
        const double d = qMax(50.0, qMin(w - 6, H - head - foot));
        p.ring = QRectF(p.whole.center().x() - d / 2, top + head + (H - head - foot - d) / 2, d, d);
        const double rw = qMin(w - 6, qMax(d, 150.0));
        p.roller = QRectF(p.whole.center().x() - rw / 2, p.whole.bottom() - foot + 8, rw, 12);
        p.values = QRectF(p.roller.left(), p.roller.bottom() + 3, rw, 22);
        p.reset = QRectF(p.whole.right() - 22, top + 2, 20, 20);
    }
}

int ColorWheels::hit(const QPointF &pos, bool *reset) const
{
    for (int i = 0; i < WHEELS; ++i) {
        const Place &p = m_places[i];
        if (p.reset.contains(pos)) {
            if (reset) {
                *reset = true;
            }
            return reset ? i * 2 : -1;
        }
        if (p.roller.adjusted(0, -4, 0, 4).contains(pos)) {
            return i * 2 + 1;
        }
        if (p.ring.contains(pos)) {
            return i * 2;
        }
    }
    return -1;
}

bool ColorWheels::pressed(const QPointF &pos, Qt::KeyboardModifiers, Qt::MouseButton b)
{
    bool reset = false;
    const int h = hit(pos, &reset);
    if (h < 0 || b != Qt::LeftButton) {
        return false;
    }
    if (reset) {
        GradeStack::self()->change([h](Node &n) { std::fill_n(of(n, h / 2), 3, neutral[h / 2]); });
        return false;
    }
    m_drag = h;
    m_last = pos;
    return true;
}

void ColorWheels::hovered(const QPointF &pos)
{
    m_hover = hit(pos);
    if (m_hover >= 0) {
        setCursor(m_hover % 2 ? Qt::SizeHorCursor : Qt::CrossCursor);
    }
}

static void light(ColorWheels::Node &n, int i, double by)
{
    float *v = of(n, i);
    // The wheel stays where it is at the end of the way: no channel is cut alone.
    for (int c = 0; c < 3; ++c) {
        by = qBound(double(low[i] - v[c]), by, double(high[i] - v[c]));
    }
    for (int c = 0; c < 3; ++c) {
        v[c] += float(by);
    }
}

void ColorWheels::dragged(const QPointF &pos, Qt::KeyboardModifiers m)
{
    const int i = m_drag / 2;
    // Slow, as with a real ball: the hand moves far, the colour a little. Shift is slower still.
    const bool fine = m.testFlag(Qt::ShiftModifier);
    const QPointF d = (pos - m_last) * (fine ? 0.12 : 0.5);
    m_last = pos;
    const double R = m_places[i].ring.width() / 2;
    GradeStack::self()->change([&](Node &n) {
        if (m_drag % 2) {
            m_roll[i] += d.x() * 2;
            light(n, i, d.x() / 200 * (i == 0 || i == 3 ? 1 : 2));
            return;
        }
        float *v = of(n, i);
        const double y = (v[0] + v[1] + v[2]) / 3;
        QPointF at = puck(v, reach[i]) + d / R;
        const double far = std::hypot(at.x(), at.y());
        if (far > 1) {
            at /= far;
        }
        for (int c = 0; c < 3; ++c) {
            v[c] = qBound(low[i], float(y + QPointF::dotProduct(at, unit(c)) * reach[i]), high[i]);
        }
    });
}

void ColorWheels::released()
{
    m_drag = -1;
}

bool ColorWheels::doubled(const QPointF &pos)
{
    const int h = hit(pos), i = h / 2;
    if (h < 0) {
        return false;
    }
    GradeStack::self()->change([&](Node &n) {
        float *v = of(n, i);
        const float y = (v[0] + v[1] + v[2]) / 3;
        for (int c = 0; c < 3; ++c) {
            v[c] = h % 2 ? v[c] - y + neutral[i] : y;
        }
    });
    return true;
}

void ColorWheels::wheelEvent(QWheelEvent *e)
{
    const int h = hit(e->position());
    if (h < 0 || !usable()) {
        Palette::wheelEvent(e);
        return;
    }
    const double d = e->angleDelta().y() / 120.0;
    m_roll[h / 2] += d * 4;
    GradeStack::self()->change([&](Node &n) { light(n, h / 2, d * 0.01); });
    e->accept();
}

void ColorWheels::paintWheel(QPainter &p, int i)
{
    const auto &t = Favor::tokens();
    static const QColor primary[3] = {QColor(0xF05B5B), QColor(0x4CC977), QColor(0x4F8DF7)};
    const QString names[WHEELS] = {i18nc("color wheel", "Lift"), i18nc("color wheel", "Gamma"), i18nc("color wheel", "Gain"), i18nc("color wheel", "Offset")};
    const Place &at = m_places[i];
    Node n = GradeStack::self()->node();
    const float *v = of(n, i);
    const bool changed = std::any_of(v, v + 3, [i](float c) { return qAbs(c - neutral[i]) > 0.0005f; });
    const bool mine = m_drag == i * 2;
    QFont f = font();
    f.setWeight(QFont::DemiBold);
    p.setFont(f);
    p.setPen(t.text);
    Favor::fitText(p, QRectF(at.whole.left() + 22, at.whole.top(), at.whole.width() - 44, 24), Qt::AlignCenter, names[i]);
    paintReset(p, at.reset, changed, BACK + i, at.reset.contains(m_at) && !m_dragging);

    const QPointF mid = at.ring.center();
    const double R = at.ring.width() / 2, thick = qBound(4.0, R * 0.085, 10.0);
    const double warm = glide(WARM + i, mine ? 1.0 : m_hover == i * 2 ? 0.55 : 0.0, 0.06);
    // Where the ball is; it glides there after a reset, an undo or on another node.
    const QPointF to = puck(v, reach[i]);
    if (mine) {
        hold(PUCK + i * 2, to.x());
        hold(PUCK + i * 2 + 1, to.y());
    }
    const QPointF pos(glide(PUCK + i * 2, to.x(), 0.06), glide(PUCK + i * 2 + 1, to.y(), 0.06));
    const double far = std::hypot(pos.x(), pos.y());
    const double angle = qRadiansToDegrees(std::atan2(-pos.y(), pos.x()));
    QConicalGradient hue(mid, way[0]);
    for (int k = 0; k <= 12; ++k) {
        hue.setColorAt(k / 12.0, QColor::fromHsvF(float(std::fmod(k / 12.0, 1.0)), 0.78f, float(0.80 + 0.12 * warm)));
    }
    // The colour the wheel gives shines out of it.
    if (far > 0.02) {
        QColor glow = QColor::fromHsvF(float(std::fmod((angle - way[0] + 720) / 360, 1.0)), 0.8f, 1.f);
        QRadialGradient out(mid + pos * R * 0.55, R * 1.05);
        glow.setAlphaF(float(qMin(0.42, far * 0.75)));
        out.setColorAt(0, glow);
        glow.setAlphaF(0);
        out.setColorAt(1, glow);
        p.setPen(Qt::NoPen);
        p.setBrush(out);
        p.drawEllipse(mid, R + 8, R + 8);
    }
    QPainterPath ring;
    ring.addEllipse(mid, R, R);
    ring.addEllipse(mid, R - thick, R - thick);
    p.fillPath(ring, hue);
    // The ball: dark, with a breath of colour near the edge.
    const double in = R - thick - 1.5;
    QRadialGradient ball(mid - QPointF(0, in * 0.35), in * 1.35);
    ball.setColorAt(0, QColor(0x33353D));
    ball.setColorAt(0.65, QColor(0x202227));
    ball.setColorAt(1, QColor(0x131418));
    p.setPen(Qt::NoPen);
    p.setBrush(ball);
    p.drawEllipse(mid, in, in);
    p.save();
    p.setOpacity(p.opacity() * (0.16 + 0.24 * warm));
    p.setBrush(hue);
    QPainterPath haze;
    haze.addEllipse(mid, in, in);
    haze.addEllipse(mid, in * 0.72, in * 0.72);
    p.drawPath(haze);
    p.restore();
    if (far > 0.02) {
        p.save();
        QPainterPath inside;
        inside.addEllipse(mid, in, in);
        p.setClipPath(inside);
        QColor c = QColor::fromHsvF(float(std::fmod((angle - way[0] + 720) / 360, 1.0)), 0.75f, 1.f);
        QRadialGradient g(mid + pos * (in - 6), in * 0.8);
        c.setAlphaF(float(0.18 + 0.3 * qMin(1.0, far)));
        g.setColorAt(0, c);
        c.setAlphaF(0);
        g.setColorAt(1, c);
        p.setPen(Qt::NoPen);
        p.setBrush(g);
        p.drawEllipse(mid, in, in);
        p.restore();
    }
    p.setPen(QPen(QColor(255, 255, 255, 30), 1));
    p.drawLine(QPointF(mid.x() - in, mid.y()), QPointF(mid.x() + in, mid.y()));
    p.drawLine(QPointF(mid.x(), mid.y() - in), QPointF(mid.x(), mid.y() + in));
    const QPointF dot = mid + pos * (in - 6);
    if (far > 0.01) {
        p.setPen(QPen(QColor(255, 255, 255, 90), 1.2));
        p.drawLine(mid, dot);
    }
    const double r = 4.5 + 1.5 * warm;
    p.setPen(QPen(QColor(0, 0, 0, 130), 3.6));
    p.setBrush(Qt::NoBrush);
    p.drawEllipse(dot, r, r);
    p.setPen(QPen(Favor::mix(t.accent, QColor(0xF4F5F8), mine ? 1 : 0), 1.8));
    p.drawEllipse(dot, r, r);

    // Roller of the master
    const bool turning = m_drag == i * 2 + 1;
    const double lit = glide(ROLL + i, turning ? 1.0 : m_hover == i * 2 + 1 ? 0.6 : 0.0, 0.05);
    QLinearGradient body(at.roller.topLeft(), at.roller.topRight());
    body.setColorAt(0, QColor(0x101114));
    body.setColorAt(0.5, Favor::mix(t.accent, QColor(0x44464F), lit * 0.3));
    body.setColorAt(1, QColor(0x101114));
    p.setPen(Qt::NoPen);
    p.setBrush(body);
    p.drawRoundedRect(at.roller, 3, 3);
    p.save();
    p.setClipRect(at.roller);
    const float y = (v[0] + v[1] + v[2]) / 3;
    if (turning) {
        hold(ROLL + 5 + i, m_roll[i]);
    }
    const double roll = glide(ROLL + 5 + i, m_roll[i], 0.08);
    for (int k = 0; k < 20; ++k) {
        // Notches of a cylinder: closer to each other at the sides.
        double a = std::fmod(k * 9 + roll * 0.8, 180.0);
        a = a < 0 ? a + 180 : a;
        const double x = at.roller.center().x() - std::cos(qDegreesToRadians(a)) * at.roller.width() / 2;
        p.setPen(QPen(QColor(0, 0, 0, 110), 1));
        p.drawLine(QPointF(x, at.roller.top()), QPointF(x, at.roller.bottom()));
        p.setPen(QPen(QColor(255, 255, 255, int(26 * std::sin(qDegreesToRadians(a)))), 1));
        p.drawLine(QPointF(x + 1, at.roller.top()), QPointF(x + 1, at.roller.bottom()));
    }
    p.restore();
    const double shown[4] = {y, v[0], v[1], v[2]};
    p.setFont(Favor::digitsFont(-0.5));
    for (int c = 0; c < 4; ++c) {
        const double w = at.values.width() / 4;
        const QRectF cell(at.values.left() + c * w + 2, at.values.top(), w - 4, 18);
        const quint64 key = NUMBER + i * 4 + c;
        if (m_drag / 2 == i && m_drag >= 0) {
            hold(key, shown[c]);
        }
        const double s = glide(key, shown[c], 0.05);
        p.setPen(t.textDim);
        p.drawText(cell, Qt::AlignCenter, QString::number(qAbs(s) < 0.005 ? 0 : s, 'f', 2));
        p.setPen(Qt::NoPen);
        p.setBrush(c == 0 ? t.textDim : primary[c - 1]);
        const double full = 0.35 + 0.65 * qMin(1.0, qAbs(s - neutral[i]) / reach[i]);
        p.drawRoundedRect(QRectF(cell.center().x() - cell.width() / 2 * full, cell.bottom(), cell.width() * full, 2), 1, 1);
    }
}

void ColorWheels::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setOpacity(glide(1, usable() ? 1 : 0.4, 0.08));
    for (int i = 0; i < WHEELS; ++i) {
        paintWheel(p, i);
    }
    paintControls(p);
}
