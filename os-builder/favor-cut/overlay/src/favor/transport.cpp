// SPDX-License-Identifier: GPL-3.0-or-later
#include "transport.h"
#include "audiomixer/iecscale.h"

#include <KLocalizedString>
#include <QContextMenuEvent>
#include <QHelpEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QToolTip>

Transport::Transport(const Hands &hands, QWidget *parent)
    : Living(parent)
    , m_hands(hands)
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    // Playing begins and ends from the keyboard and by itself too.
    m_look.setInterval(120);
    connect(&m_look, &QTimer::timeout, this, [this]() {
        if (isVisible() && m_hands.speed() != m_speed) {
            m_speed = m_hands.speed();
            update();
        }
    });
    m_look.start();
}

QList<Transport::Part> Transport::shown() const
{
    // A narrow picture keeps what is needed most.
    if (width() >= 6 * STEP) {
        return {Start, Back, Stop, Play, End, Loop};
    }
    if (width() >= 5 * STEP) {
        return {Start, Back, Play, End, Loop};
    }
    if (width() >= 4 * STEP) {
        return {Start, Back, Play, End};
    }
    return {Start, Play, End};
}

QRectF Transport::place(Part part) const
{
    const auto all = shown();
    const int i = int(all.indexOf(part));
    if (i < 0) {
        return {};
    }
    const double wide = all.size() * STEP;
    const QWidget *bar = parentWidget();
    const double middle = bar ? mapFrom(bar, QPoint(bar->width() / 2, 0)).x() : width() / 2.0;
    const double left = qBound(0.0, middle - wide / 2, qMax(0.0, width() - wide));
    return {left + i * STEP, (height() - 30) / 2.0, double(STEP), 30};
}

Transport::Part Transport::at(const QPointF &p) const
{
    for (Part part : shown()) {
        if (place(part).contains(p)) {
            return part;
        }
    }
    return None;
}

QString Transport::tip(Part part) const
{
    switch (part) {
    case Start:
        return i18n("Jump to Start");
    case Back:
        return i18n("Play Reverse");
    case Stop:
        return i18n("Stop");
    case Play:
        return m_speed > 0 ? i18n("Pause") : i18n("Play");
    case End:
        return i18n("Jump to End");
    case Loop:
        return i18n("Loop");
    default:
        return {};
    }
}

bool Transport::event(QEvent *e)
{
    if (e->type() == QEvent::ToolTip) {
        const auto *h = static_cast<QHelpEvent *>(e);
        const Part part = at(h->pos());
        QToolTip::showText(h->globalPos(), tip(part), this, place(part).toRect());
        return true;
    }
    return Living::event(e);
}

void Transport::mousePressEvent(QMouseEvent *e)
{
    if (e->button() == Qt::LeftButton) {
        m_press = at(e->position());
        update();
    }
}

void Transport::mouseReleaseEvent(QMouseEvent *e)
{
    const Part part = m_press;
    m_press = None;
    m_hover = at(e->position());
    if (e->button() == Qt::LeftButton && part != None && part == m_hover) {
        const std::function<void()> does[] = {m_hands.start, m_hands.back, m_hands.stop, m_hands.play, m_hands.end, m_hands.loop};
        does[part]();
        m_speed = m_hands.speed();
    }
    update();
}

void Transport::mouseMoveEvent(QMouseEvent *e)
{
    const Part now = at(e->position());
    if (now != m_hover) {
        m_hover = now;
        setCursor(now == None ? Qt::ArrowCursor : Qt::PointingHandCursor);
        update();
    }
}

void Transport::contextMenuEvent(QContextMenuEvent *e)
{
    m_hands.menu();
    e->accept();
}

void Transport::leaveEvent(QEvent *)
{
    m_hover = None;
    update();
}

void Transport::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const double running = glide(1, m_speed != 0 ? 1 : 0, 0.07);
    if (m_speed != 0 && t.animations) {
        m_beat += seconds();
        goOn();
    }
    const auto all = shown();
    for (Part part : all) {
        const quint64 key = 100 + part * 10;
        const bool on = part == Play ? m_speed > 0 : part == Back ? m_speed < 0 : part == Loop && m_hands.looping();
        const double lit = glide(key, on ? 1 : 0, 0.05), warm = glide(key + 1, m_hover == part ? 1 : 0, 0.04), down = glide(key + 2, m_press == part ? 1 : 0, 0.025);
        const QRectF cell = place(part);
        const QPointF c = cell.center();
        if (part == Play || part == Back) {
            // Light behind the way it runs, breathing.
            if (lit > 0.01) {
                const double r = 21 + 2.5 * std::sin(m_beat * 4.2);
                QRadialGradient glow(c, r);
                QColor a = t.accent;
                a.setAlphaF(float(0.55 * lit));
                glow.setColorAt(0, a);
                a.setAlphaF(0);
                glow.setColorAt(1, a);
                p.setPen(Qt::NoPen);
                p.setBrush(glow);
                p.drawEllipse(c, r, r);
            }
        }
        const double half = 13 - down;
        const QRectF plate(c.x() - half, c.y() - half, 2 * half, 2 * half);
        if (warm > 0.01 || lit > 0.01) {
            QColor a = Favor::mix(t.accent, t.hover, lit);
            a.setAlphaF(float(part == Play || part == Back ? qMax(warm, lit) : qMax(warm * 0.9, lit * 0.28)));
            p.setPen(Qt::NoPen);
            p.setBrush(a);
            p.drawRoundedRect(plate, 8, 8);
        }
        const bool filled = part == Play || part == Back;
        const QColor ink = Favor::mix(filled ? t.onAccent : t.accent, Favor::mix(t.text, part == Stop ? Favor::mix(t.text, t.textFaint, running) : t.textDim, warm), lit);
        p.save();
        p.translate(c);
        p.scale(1 - 0.1 * down + 0.05 * warm, 1 - 0.1 * down + 0.05 * warm);
        p.setPen(QPen(ink, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.setBrush(ink);
        switch (part) {
        case Start:
        case End:
            if (part == Start) {
                p.scale(-1, 1);
            }
            p.drawPolygon(QPolygonF({{-5, -5}, {2.5, 0}, {-5, 5}}));
            p.drawLine(QPointF(5.5, -5), QPointF(5.5, 5));
            break;
        case Stop:
            p.drawRoundedRect(QRectF(-4.6, -4.6, 9.2, 9.2), 1, 1);
            break;
        case Back:
        case Play: {
            // The triangle opens into the two bars of the pause.
            if (part == Back) {
                p.scale(-1, 1);
            }
            const double k = part == Play ? lit : 0;
            const auto way = [k](QPointF a, QPointF b) { return a * (1 - k) + b * k; };
            p.drawPolygon(QPolygonF({way({-4.5, -6}, {-5, -5.5}), way({0.6, -3}, {-2, -5.5}), way({0.6, 3}, {-2, 5.5}), way({-4.5, 6}, {-5, 5.5})}));
            p.drawPolygon(QPolygonF({way({0.4, -3.1}, {2, -5.5}), way({5.8, 0}, {5, -5.5}), way({5.8, 0}, {5, 5.5}), way({0.4, 3.1}, {2, 5.5})}));
            break;
        }
        case Loop: {
            p.setBrush(Qt::NoBrush);
            const double turn = glide(key + 3, on ? 1 : 0, 0.09);
            p.rotate(180 * turn);
            const QRectF ring(-6.5, -5, 13, 10);
            QPainterPath upper, lower;
            upper.moveTo(-6.5, 1);
            upper.lineTo(-6.5, -0.5);
            upper.quadTo(-6.5, -4.5, -2.5, -4.5);
            upper.lineTo(5, -4.5);
            lower.moveTo(6.5, -1);
            lower.lineTo(6.5, 0.5);
            lower.quadTo(6.5, 4.5, 2.5, 4.5);
            lower.lineTo(-5, 4.5);
            p.drawPath(upper);
            p.drawPath(lower);
            p.drawPolyline(QPolygonF({{3, -7}, {5.6, -4.5}, {3, -2}}));
            p.drawPolyline(QPolygonF({{-3, 7}, {-5.6, 4.5}, {-3, 2}}));
            break;
        }
        default:
            break;
        }
        p.restore();
        // How many times faster
        if (filled && on && qAbs(m_speed) > 1.01) {
            QFont f = Favor::digitsFont();
            f.setPixelSize(9);
            f.setWeight(QFont::Bold);
            p.setFont(f);
            const QRectF badge(c.x() + 3, c.y() - 15, 20, 12);
            p.setPen(QPen(t.panel, 1.5));
            p.setBrush(t.text);
            p.drawRoundedRect(badge, 6, 6);
            p.setPen(t.window);
            p.drawText(badge, Qt::AlignCenter, QStringLiteral("%1×").arg(qAbs(m_speed), 0, 'g', 2));
        }
    }
}

// --- The level ----------------------------------------------------------------------------------

static constexpr double QUIET = -70;

LevelBar::LevelBar(QWidget *parent)
    : Living(parent)
{
    setSizePolicy(QSizePolicy::Preferred, QSizePolicy::Fixed);
    m_silence.setSingleShot(true);
    m_silence.setInterval(350);
    connect(&m_silence, &QTimer::timeout, this, [this]() {
        m_levels.fill(QUIET);
        update();
    });
}

void LevelBar::setAudioValues(const QVector<double> &dB)
{
    m_levels = dB;
    m_silence.start();
    QStringList said;
    for (double v : dB) {
        said << (v <= QUIET ? QStringLiteral("−∞") : QString::number(v, 'f', 1)) + QStringLiteral(" ") + i18n("dB");
    }
    setToolTip(said.join(QStringLiteral("   ")));
    update();
}

void LevelBar::mousePressEvent(QMouseEvent *)
{
    m_clipped = false;
    update();
}

void LevelBar::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const int many = qBound(1, int(m_levels.size()), 8);
    m_shown.resize(many, QUIET);
    m_peaks.resize(many, QUIET);
    m_held.resize(many, 0);
    const double thick = many > 2 ? qMax(1.5, (14.0 - (many - 1)) / many) : 5, gap = many > 2 ? 1 : 3;
    const double tall = many * thick + (many - 1) * gap;
    const QRectF whole(6, (height() - tall) / 2, width() - 20, tall);
    QLinearGradient light(whole.topLeft(), whole.topRight());
    light.setColorAt(0, QColor(0x0F9D75));
    light.setColorAt(IEC_Scale(-18), QColor(0x34D399));
    light.setColorAt(IEC_Scale(-9), QColor(0xFBBF24));
    light.setColorAt(IEC_Scale(-3), QColor(0xFB923C));
    light.setColorAt(1, QColor(0xF87171));
    p.setPen(Qt::NoPen);
    for (int i = 0; i < many; ++i) {
        const double now = i >= m_levels.size() || !std::isfinite(m_levels.at(i)) ? QUIET : qBound(QUIET, m_levels.at(i), 6.0);
        double &v = m_shown[i], &peak = m_peaks[i], &held = m_held[i];
        v = now >= v || !t.animations ? now : qMax(now, v - seconds() * 34);
        if (v >= peak) {
            peak = v;
            held = 1.4;
        } else if ((held -= seconds()) < 0) {
            peak = qMax(v, peak - seconds() * 26);
        }
        m_clipped = m_clipped || now > -0.05;
        if (v > now || peak > v) {
            goOn();
        }
        const QRectF way(whole.left(), whole.top() + i * (thick + gap), whole.width(), thick);
        p.setBrush(t.window);
        p.drawRoundedRect(way, thick / 2, thick / 2);
        const double far = way.width() * qBound(0.0, IEC_Scale(v), 1.0);
        if (v > QUIET + 1) {
            p.setBrush(light);
            p.drawRoundedRect(QRectF(way.left(), way.top(), qMax(far, thick), thick), thick / 2, thick / 2);
        }
        if (peak > QUIET + 1) {
            p.fillRect(QRectF(way.left() + way.width() * qBound(0.0, IEC_Scale(peak), 1.0) - 1.5, way.top(), 2, thick), light);
        }
    }
    const double burn = glide(1, m_clipped ? 1 : 0, 0.05);
    p.setBrush(Favor::mix(QColor(0xF87171), t.window, burn));
    p.drawRoundedRect(QRectF(whole.right() + 4, whole.top(), 4, whole.height()), 2, 2);
}
