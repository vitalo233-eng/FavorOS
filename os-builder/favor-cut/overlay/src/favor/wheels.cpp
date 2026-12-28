// SPDX-License-Identifier: GPL-3.0-or-later
#include "wheels.h"
#include "assets/model/assetcommand.hpp"
#include "assets/model/assetparametermodel.hpp"
#include "core.h"
#include "effects/effectstack/model/effectstackmodel.hpp"
#include "favortheme.h"
#include "mainwindow.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <KLocalizedString>
#include <QConicalGradient>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QtMath>

namespace {
const char *const keys[3] = {"lift", "gamma", "gain"};
constexpr double neutral[3] = {0, 1, 1};
constexpr double low[3] = {-1, 0.02, 0}, high[3] = {1, 2, 4};
/// How far from the middle the colour goes at the edge of the wheel.
constexpr double reach[3] = {0.25, 0.5, 0.75};
/// Directions of red, green and blue, where a vectorscope has them.
constexpr double way[3] = {104, 224, 344};

QPointF unit(int c)
{
    return {std::cos(qDegreesToRadians(way[c])), -std::sin(qDegreesToRadians(way[c]))};
}

QPointF puck(const std::array<double, 3> &v, double r)
{
    const double y = (v[0] + v[1] + v[2]) / 3;
    QPointF p;
    for (int c = 0; c < 3; ++c) {
        p += unit(c) * (v[c] - y);
    }
    return p * (2.0 / 3 / r);
}
}

ColorWheels::ColorWheels(QWidget *parent)
    : QWidget(parent)
{
    for (int i = 0; i < 3; ++i) {
        m_value[i].fill(neutral[i]);
    }
    setMouseTracking(true);
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (isVisible() && m_drag < 0) {
            read();
        }
    });
    m_watch.start(120);
}

QSize ColorWheels::sizeHint() const
{
    return {720, 300};
}

QSize ColorWheels::minimumSizeHint() const
{
    return {330, 200};
}

static int clipToGrade()
{
    TimelineWidget *t = pCore->window() ? pCore->window()->getCurrentTimeline() : nullptr;
    if (!t || !t->model()) {
        return -1;
    }
    const auto m = t->model();
    for (int i = m->getTracksCount() - 1; i >= 0; --i) {
        const int track = m->getTrackIndexFromPosition(i);
        if (!m->isAudioTrack(track)) {
            const int id = m->getClipByPosition(track, pCore->getMonitorPosition());
            if (id > -1) {
                return id;
            }
        }
    }
    for (int id : t->controller()->selection()) {
        if (m->isClip(id) && !m->isAudioTrack(m->getItemTrackId(id))) {
            return id;
        }
    }
    return -1;
}

std::shared_ptr<AssetParameterModel> ColorWheels::effect(bool make)
{
    m_clip = clipToGrade();
    if (m_clip < 0) {
        return nullptr;
    }
    const auto stack = pCore->window()->getCurrentTimeline()->model()->getClipEffectStackModel(m_clip);
    if (!stack) {
        return nullptr;
    }
    auto found = stack->getAssetModelById(QStringLiteral("lift_gamma_gain"));
    if (!found && make && stack->appendEffect(QStringLiteral("lift_gamma_gain"))) {
        found = stack->getAssetModelById(QStringLiteral("lift_gamma_gain"));
    }
    return found;
}

void ColorWheels::read()
{
    const int before = m_clip;
    const auto old = m_value;
    const auto e = effect(false);
    for (int i = 0; i < 3; ++i) {
        m_value[i].fill(neutral[i]);
    }
    for (int row = 0; e && row < e->rowCount(); ++row) {
        const QModelIndex ix = e->index(row, 0);
        const QString name = e->data(ix, AssetParameterModel::NameRole).toString();
        // What was never touched has no value of its own: it stays neutral.
        bool ok = false;
        const double value = e->getParamFromName(name).toString().section(QLatin1Char('='), -1).section(QLatin1Char(';'), 0, 0).toDouble(&ok);
        for (int i = 0; i < 3 && ok; ++i) {
            for (int c = 0; c < 3; ++c) {
                if (name == QLatin1String(keys[i]) + QLatin1Char('_') + QLatin1Char("rgb"[c])) {
                    m_value[i][c] = value;
                }
            }
        }
    }
    if (before != m_clip || old != m_value) {
        update();
    }
}

void ColorWheels::write(int i, const Rgb &v)
{
    const auto e = effect(true);
    if (!e) {
        return;
    }
    QList<QModelIndex> at;
    QStringList values;
    for (int c = 0; c < 3; ++c) {
        const QString name = QLatin1String(keys[i]) + QLatin1Char('_') + QLatin1Char("rgb"[c]);
        m_value[i][c] = qBound(low[i], v[c], high[i]);
        for (int row = 0; row < e->rowCount(); ++row) {
            const QModelIndex ix = e->index(row, 0);
            if (e->data(ix, AssetParameterModel::NameRole).toString() == name) {
                at << ix;
                values << QString::number(m_value[i][c], 'f', 4);
            }
        }
    }
    if (at.size() == 3) {
        pCore->pushUndo(new AssetMultiCommand(e, at, values));
    }
    update();
}

ColorWheels::Place ColorWheels::place(int i) const
{
    const double top = 34, foot = 58, gap = 10;
    const double w = (width() - gap * 4) / 3.0;
    Place p;
    p.whole = QRectF(gap + i * (w + gap), 0, w, height());
    const double d = qMax(60.0, qMin(w - 8, height() - top - foot - 18));
    p.ring = QRectF(p.whole.center().x() - d / 2, top + (height() - top - foot - 18 - d) / 2, d, d);
    const double rw = qMin(w - 8, qMax(d, 170.0));
    p.roller = QRectF(p.whole.center().x() - rw / 2, height() - foot, rw, 14);
    p.values = QRectF(p.roller.left(), height() - foot + 20, rw, 32);
    p.reset = QRectF(p.whole.right() - 24, 7, 20, 20);
    return p;
}

int ColorWheels::hit(const QPointF &pos, bool *reset) const
{
    for (int i = 0; i < 3; ++i) {
        const Place p = place(i);
        if (reset && p.reset.contains(pos)) {
            *reset = true;
            return i * 2;
        }
        if (p.roller.adjusted(0, -7, 0, 7).contains(pos)) {
            return i * 2 + 1;
        }
        if (p.ring.contains(pos)) {
            return i * 2;
        }
    }
    return -1;
}

void ColorWheels::mousePressEvent(QMouseEvent *e)
{
    bool reset = false;
    const int h = hit(e->position(), &reset);
    if (e->button() != Qt::LeftButton || h < 0) {
        return;
    }
    if (reset) {
        Rgb v;
        v.fill(neutral[h / 2]);
        write(h / 2, v);
        return;
    }
    m_drag = h;
    m_last = e->position();
}

void ColorWheels::mouseMoveEvent(QMouseEvent *e)
{
    if (m_drag < 0) {
        const int h = hit(e->position());
        if (h != m_hover) {
            m_hover = h;
            setCursor(h < 0 ? Qt::ArrowCursor : h % 2 ? Qt::SizeHorCursor : Qt::CrossCursor);
            update();
        }
        return;
    }
    const int i = m_drag / 2;
    // Slow, as with a real ball: the hand moves far, the colour a little. Shift is slower still.
    const double slow = e->modifiers().testFlag(Qt::ShiftModifier) ? 0.12 : 0.5;
    const QPointF d = (e->position() - m_last) * slow;
    m_last = e->position();
    Rgb v = m_value[i];
    if (m_drag % 2) {
        m_roll[i] += e->modifiers().testFlag(Qt::ShiftModifier) ? d.x() : d.x() * 2;
        for (double &c : v) {
            c += d.x() / 200 * (i == 0 ? 1 : 2);
        }
    } else {
        const double y = (v[0] + v[1] + v[2]) / 3;
        QPointF at = puck(v, reach[i]) + d / (place(i).ring.width() / 2);
        const double far = std::hypot(at.x(), at.y());
        if (far > 1) {
            at /= far;
        }
        for (int c = 0; c < 3; ++c) {
            v[c] = y + QPointF::dotProduct(at, unit(c)) * reach[i];
        }
    }
    write(i, v);
}

void ColorWheels::mouseReleaseEvent(QMouseEvent *)
{
    m_drag = -1;
    update();
}

void ColorWheels::mouseDoubleClickEvent(QMouseEvent *e)
{
    const int h = hit(e->position());
    if (h < 0) {
        return;
    }
    const int i = h / 2;
    Rgb v = m_value[i];
    const double y = (v[0] + v[1] + v[2]) / 3;
    for (double &c : v) {
        c = h % 2 ? c - y + neutral[i] : y;
    }
    write(i, v);
}

void ColorWheels::wheelEvent(QWheelEvent *e)
{
    const int h = hit(e->position());
    if (h < 0) {
        return;
    }
    Rgb v = m_value[h / 2];
    const double d = e->angleDelta().y() / 120.0;
    m_roll[h / 2] += d * 4;
    for (double &c : v) {
        c += d * 0.01;
    }
    write(h / 2, v);
    e->accept();
}

void ColorWheels::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void ColorWheels::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const QString names[3] = {i18nc("color wheel", "Lift"), i18nc("color wheel", "Gamma"), i18nc("color wheel", "Gain")};
    const QColor primary[3] = {QColor(0xF05B5B), QColor(0x4CC977), QColor(0x4F8DF7)};
    p.setOpacity(m_clip < 0 ? 0.45 : 1);
    for (int i = 0; i < 3; ++i) {
        const Place at = place(i);
        const bool changed = std::any_of(m_value[i].begin(), m_value[i].end(), [i](double c) { return qAbs(c - neutral[i]) > 0.0005; });
        QFont f = font();
        f.setWeight(QFont::DemiBold);
        p.setFont(f);
        p.setPen(t.text);
        p.drawText(QRectF(at.whole.left(), 4, at.whole.width(), 26), Qt::AlignCenter, names[i]);
        // Reset
        p.setPen(QPen(changed ? t.text : t.textFaint, 1.6, Qt::SolidLine, Qt::RoundCap));
        const QRectF r = at.reset.adjusted(4, 4, -4, -4);
        p.drawArc(r, 50 * 16, 285 * 16);
        const QPointF tip(r.center().x() + r.width() / 2 * std::cos(qDegreesToRadians(50.0)), r.center().y() - r.height() / 2 * std::sin(qDegreesToRadians(50.0)));
        p.drawLine(tip, tip + QPointF(0.4, -4));
        p.drawLine(tip, tip + QPointF(-4, 0.2));
        // Ring of colours
        const QPointF mid = at.ring.center();
        const double R = at.ring.width() / 2, thick = qBound(5.0, R * 0.085, 10.0);
        QConicalGradient hue(mid, way[0]);
        for (int k = 0; k <= 12; ++k) {
            hue.setColorAt(k / 12.0, QColor::fromHsvF(std::fmod(k / 12.0, 1.0), 0.78, 0.82));
        }
        QPainterPath ring;
        ring.addEllipse(mid, R, R);
        ring.addEllipse(mid, R - thick, R - thick);
        p.fillPath(ring, hue);
        // The ball: dark, with a breath of colour near the edge
        const double in = R - thick - 1.5;
        QRadialGradient ball(mid - QPointF(0, in * 0.35), in * 1.35);
        ball.setColorAt(0, QColor(0x33353D));
        ball.setColorAt(0.65, QColor(0x202227));
        ball.setColorAt(1, QColor(0x131418));
        p.setPen(Qt::NoPen);
        p.setBrush(ball);
        p.drawEllipse(mid, in, in);
        p.save();
        QPainterPath clip;
        clip.addEllipse(mid, in, in);
        p.setClipPath(clip);
        p.setOpacity(p.opacity() * (m_hover == i * 2 || m_drag == i * 2 ? 0.34 : 0.2));
        p.setBrush(hue);
        QPainterPath haze;
        haze.addEllipse(mid, in, in);
        haze.addEllipse(mid, in * 0.72, in * 0.72);
        p.drawPath(haze);
        p.restore();
        p.setPen(QPen(QColor(255, 255, 255, 34), 1));
        p.drawLine(QPointF(mid.x() - in, mid.y()), QPointF(mid.x() + in, mid.y()));
        p.drawLine(QPointF(mid.x(), mid.y() - in), QPointF(mid.x(), mid.y() + in));
        const QPointF dot = mid + puck(m_value[i], reach[i]) * (in - 6);
        if (changed) {
            p.setPen(QPen(QColor(255, 255, 255, 90), 1.2));
            p.drawLine(mid, dot);
        }
        p.setPen(QPen(QColor(0, 0, 0, 130), 3.6));
        p.setBrush(Qt::NoBrush);
        p.drawEllipse(dot, 5, 5);
        p.setPen(QPen(m_drag == i * 2 ? t.accent : QColor(0xF4F5F8), 1.8));
        p.drawEllipse(dot, 5, 5);
        // Roller of the master
        QLinearGradient body(at.roller.topLeft(), at.roller.topRight());
        const bool warm = m_hover == i * 2 + 1 || m_drag == i * 2 + 1;
        body.setColorAt(0, QColor(0x101114));
        body.setColorAt(0.5, warm ? QColor(0x50535F) : QColor(0x3E4049));
        body.setColorAt(1, QColor(0x101114));
        p.setPen(Qt::NoPen);
        p.setBrush(body);
        p.drawRoundedRect(at.roller, 3, 3);
        p.save();
        p.setClipRect(at.roller);
        for (int k = 0; k < 40; ++k) {
            // Notches of a cylinder: closer to each other at the sides.
            const double a = std::fmod(k * 9 + m_roll[i] * 0.8, 180.0);
            const double x = at.roller.center().x() - std::cos(qDegreesToRadians(a < 0 ? a + 180 : a)) * at.roller.width() / 2;
            p.setPen(QPen(QColor(0, 0, 0, 90), 1));
            p.drawLine(QPointF(x, at.roller.top()), QPointF(x, at.roller.bottom()));
        }
        p.restore();
        // Numbers
        const double y = (m_value[i][0] + m_value[i][1] + m_value[i][2]) / 3;
        const double shown[4] = {y, m_value[i][0], m_value[i][1], m_value[i][2]};
        p.setFont(Favor::digitsFont(-0.5));
        for (int c = 0; c < 4; ++c) {
            const double w = at.values.width() / 4;
            const QRectF cell(at.values.left() + c * w + 2, at.values.top(), w - 4, 18);
            p.setPen(t.textDim);
            p.drawText(cell, Qt::AlignCenter, QString::number(qAbs(shown[c]) < 0.005 ? 0 : shown[c], 'f', 2));
            p.setPen(Qt::NoPen);
            p.setBrush(c == 0 ? t.textDim : primary[c - 1]);
            p.drawRoundedRect(QRectF(cell.left(), cell.bottom() + 2, cell.width(), 2), 1, 1);
        }
    }
}
