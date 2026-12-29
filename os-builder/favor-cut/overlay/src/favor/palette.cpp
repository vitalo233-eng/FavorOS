// SPDX-License-Identifier: GPL-3.0-or-later
#include "palette.h"

#include <QKeyEvent>
#include <QLineEdit>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QtMath>

static constexpr quint64 VALUES = 1000, HOVERS = 2000;

Palette::Palette(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    m_edit = new QLineEdit(this);
    m_edit->setAlignment(Qt::AlignCenter);
    m_edit->setFrame(false);
    m_edit->hide();
    m_edit->installEventFilter(this);
    connect(GradeStack::self(), &GradeStack::changed, this, [this]() { update(); });
    connect(GradeStack::self(), &GradeStack::clipChanged, this, [this]() {
        endEdit(false);
        update();
    });
}

QRectF Palette::numberRect(const Control &c) const
{
    if (c.slider) {
        return {c.rect.right() - 54, c.rect.center().y() - 11, 54, 22};
    }
    return {c.rect.left() + 2, c.rect.bottom() - 20, c.rect.width() - 4, 19};
}

QRectF Palette::trackRect(const Control &c) const
{
    const double left = c.rect.left() + qMin(120.0, c.rect.width() * 0.34);
    return {left, c.rect.center().y() - 9, qMax(10.0, numberRect(c).left() - 12 - left), 18};
}

int Palette::controlAt(const QPointF &p) const
{
    for (int i = 0; i < m_controls.size(); ++i) {
        if (m_controls.at(i).rect.contains(p)) {
            return i;
        }
    }
    return -1;
}

void Palette::put(int i, double v)
{
    const Control &c = m_controls.at(i);
    v = qBound(c.low, v, c.high);
    GradeStack::self()->change([&](Node &n) { c.set(n, v); });
    hold(VALUES + i, c.get(GradeStack::self()->node()));
    update();
}

void Palette::mousePressEvent(QMouseEvent *e)
{
    endEdit(true);
    m_last = m_at = e->position();
    if (!usable()) {
        return;
    }
    m_control = e->button() == Qt::LeftButton ? controlAt(e->position()) : -1;
    if (m_control >= 0) {
        const Control &c = m_controls.at(m_control);
        m_value = c.get(GradeStack::self()->node());
        m_dragging = true;
        GradeStack::self()->hold(true);
        if (c.slider && trackRect(c).contains(e->position())) {
            const QRectF t = trackRect(c);
            m_value = c.low + (c.high - c.low) * qBound(0.0, (e->position().x() - t.left()) / t.width(), 1.0);
            put(m_control, m_value);
        }
        return;
    }
    if (pressed(e->position(), e->modifiers(), e->button()) && e->button() == Qt::LeftButton) {
        m_dragging = true;
        GradeStack::self()->hold(true);
    }
}

void Palette::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    if (!m_dragging) {
        const int i = controlAt(m_at);
        setCursor(i >= 0 ? Qt::SizeHorCursor : Qt::ArrowCursor);
        if (i < 0) {
            hovered(m_at);
        }
        update();
        return;
    }
    if (m_control < 0) {
        dragged(m_at, e->modifiers());
        return;
    }
    const Control &c = m_controls.at(m_control);
    const double slow = e->modifiers().testFlag(Qt::ShiftModifier) ? 0.2 : 1;
    const double step = c.slider ? (c.high - c.low) / trackRect(c).width() : c.perPixel;
    // The number runs on past its end only as far as the hand can bring it back at once.
    m_value = qBound(c.low, m_value + (m_at.x() - m_last.x()) * step * slow, c.high);
    m_last = m_at;
    put(m_control, m_value);
}

void Palette::mouseReleaseEvent(QMouseEvent *)
{
    if (m_dragging) {
        m_dragging = false;
        GradeStack::self()->hold(false);
        if (m_control < 0) {
            released();
        }
    }
    m_control = -1;
    update();
}

void Palette::mouseDoubleClickEvent(QMouseEvent *e)
{
    if (!usable() || e->button() != Qt::LeftButton) {
        return;
    }
    const int i = controlAt(e->position());
    if (i < 0) {
        doubled(e->position());
        return;
    }
    const Control &c = m_controls.at(i);
    if (!numberRect(c).contains(e->position())) {
        const double before = c.get(GradeStack::self()->node());
        put(i, c.neutral);
        hold(VALUES + i, before); // it is seen how it goes back
        return;
    }
    m_editing = i;
    m_edit->setGeometry(numberRect(c).toRect());
    m_edit->setText(QString::number(c.get(GradeStack::self()->node()), 'f', c.decimals));
    m_edit->show();
    m_edit->setFocus();
    m_edit->selectAll();
}

void Palette::endEdit(bool take)
{
    const int i = m_editing;
    m_editing = -1;
    if (i < 0) {
        return;
    }
    m_edit->hide();
    bool ok = false;
    const double v = m_edit->text().trimmed().replace(QLatin1Char(','), QLatin1Char('.')).toDouble(&ok);
    if (take && ok && i < m_controls.size()) {
        put(i, v);
    }
}

bool Palette::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_edit && e->type() == QEvent::KeyPress) {
        const int key = static_cast<QKeyEvent *>(e)->key();
        if (key == Qt::Key_Return || key == Qt::Key_Enter || key == Qt::Key_Escape) {
            endEdit(key != Qt::Key_Escape);
            return true;
        }
    } else if (o == m_edit && e->type() == QEvent::FocusOut) {
        endEdit(true);
    }
    return Living::eventFilter(o, e);
}

void Palette::wheelEvent(QWheelEvent *e)
{
    const int i = controlAt(e->position());
    if (i < 0 || !usable()) {
        e->ignore();
        return;
    }
    const Control &c = m_controls.at(i);
    const double fine = e->modifiers().testFlag(Qt::ShiftModifier) ? 1 : 5;
    const int d = e->angleDelta().y() ? e->angleDelta().y() : e->angleDelta().x();
    put(i, c.get(GradeStack::self()->node()) + d / 120.0 * fine * std::pow(10.0, -c.decimals));
    e->accept();
}

void Palette::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    hovered(m_at);
    update();
}

void Palette::resizeEvent(QResizeEvent *)
{
    endEdit(false);
    place();
}

void Palette::paintControl(QPainter &p, int i)
{
    const auto &t = Favor::tokens();
    const Control &c = m_controls.at(i);
    const double target = c.get(GradeStack::self()->node());
    const double span = c.high - c.low;
    const double v = c.low + span * glide(VALUES + i, (target - c.low) / span, 0.05);
    const bool mine = m_control == i || (!m_dragging && c.rect.contains(m_at));
    const double warm = glide(HOVERS + i, mine ? 1 : 0, 0.04);
    const bool changed = qAbs(target - c.neutral) > std::pow(10.0, -c.decimals) / 2;
    const QRectF num = numberRect(c);
    const double shown = qAbs(v) < std::pow(10.0, -c.decimals) / 2 ? 0 : v;
    p.setFont(Favor::smallFont());
    p.setPen(Favor::mix(t.text, t.textDim, warm));
    if (c.slider) {
        const QRectF track = trackRect(c);
        Favor::fitText(p, QRectF(c.rect.left(), c.rect.top(), track.left() - c.rect.left() - 10, c.rect.height()), Qt::AlignLeft | Qt::AlignVCenter, c.label);
        const double y = track.center().y(), x = track.left() + track.width() * (v - c.low) / span;
        const double home = track.left() + track.width() * qBound(0.0, (c.neutral - c.low) / span, 1.0);
        p.setPen(Qt::NoPen);
        if (c.track.style() != Qt::NoBrush) {
            QLinearGradient g(track.topLeft(), track.topRight());
            g.setStops(c.track.gradient()->stops());
            p.setBrush(g);
            p.drawRoundedRect(QRectF(track.left(), y - 2, track.width(), 4), 2, 2);
        } else {
            p.setBrush(t.field);
            p.drawRoundedRect(QRectF(track.left(), y - 2, track.width(), 4), 2, 2);
            p.setBrush(t.accent);
            p.drawRoundedRect(QRectF(QPointF(qMin(home, x), y - 2), QPointF(qMax(home, x), y + 2)), 2, 2);
        }
        QColor halo = t.accent;
        halo.setAlphaF(float(0.28 * warm));
        p.setBrush(halo);
        p.drawEllipse(QPointF(x, y), 6 + 5 * warm, 6 + 5 * warm);
        p.setBrush(QColor(0xF4F5F8));
        p.drawEllipse(QPointF(x, y), 5.5 + warm, 5.5 + warm);
    } else {
        Favor::fitText(p, QRectF(c.rect.left(), c.rect.top(), c.rect.width(), c.rect.height() - 21), Qt::AlignHCenter | Qt::AlignBottom, c.label);
    }
    p.setPen(QPen(Favor::mix(t.accent, t.border, warm * 0.7), 1));
    p.setBrush(Favor::mix(t.raised, t.field, warm * 0.6));
    p.drawRoundedRect(num.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
    p.setFont(Favor::digitsFont(-0.5));
    p.setPen(changed ? t.text : t.textDim);
    p.drawText(num, Qt::AlignCenter, QString::number(shown, 'f', c.decimals));
    if (!c.slider && changed) {
        // A line from rest to the value: how far it has gone is seen without reading.
        const double at = num.left() + 4 + (num.width() - 8) * (v - c.low) / span, home = num.left() + 4 + (num.width() - 8) * (c.neutral - c.low) / span;
        p.setPen(Qt::NoPen);
        p.setBrush(t.accent);
        p.drawRoundedRect(QRectF(QPointF(qMin(at, home), num.bottom() - 2), QPointF(qMax(at, home), num.bottom())), 1, 1);
    }
}

void Palette::paintControls(QPainter &p)
{
    for (int i = 0; i < m_controls.size(); ++i) {
        if (!m_controls.at(i).rect.isEmpty()) {
            paintControl(p, i);
        }
    }
}

void Palette::paintReset(QPainter &p, const QRectF &at, bool changed, quint64 key, bool hover)
{
    const auto &t = Favor::tokens();
    const double turn = glide(key, hover ? 1 : 0, 0.07);
    p.save();
    p.translate(at.center());
    p.rotate(-60 * turn);
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(Favor::mix(t.accent, changed ? t.text : t.textFaint, changed ? turn : 0), 1.6, Qt::SolidLine, Qt::RoundCap));
    const double r = qMin(at.width(), at.height()) / 2 - 4;
    p.drawArc(QRectF(-r, -r, 2 * r, 2 * r), 50 * 16, 285 * 16);
    const QPointF tip(r * std::cos(qDegreesToRadians(50.0)), -r * std::sin(qDegreesToRadians(50.0)));
    p.drawLine(tip, tip + QPointF(0.4, -4));
    p.drawLine(tip, tip + QPointF(-4, 0.2));
    p.restore();
}

void Palette::paintButton(QPainter &p, const QRectF &r, const QString &text, bool on, bool hover, quint64 key)
{
    const auto &t = Favor::tokens();
    const double lit = glide(key, on ? 1 : 0, 0.05), warm = glide(key + 1, hover ? 1 : 0, 0.04);
    QColor back = Favor::mix(t.accent, Favor::mix(t.hover, t.raised, warm), lit * 0.32);
    p.setPen(QPen(Favor::mix(t.accent, t.border, qMax(lit * 0.8, warm * 0.4)), 1));
    p.setBrush(back);
    p.drawRoundedRect(r.adjusted(0.5, 0.5, -0.5, -0.5), 6, 6);
    p.setFont(Favor::smallFont());
    p.setPen(Favor::mix(t.text, t.textDim, qMax(lit, warm)));
    Favor::fitText(p, r.adjusted(6, 0, -6, 0), Qt::AlignCenter, text);
}
