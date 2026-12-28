// SPDX-License-Identifier: GPL-3.0-or-later
#include "pagebar.h"
#include "favortheme.h"

#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>

static constexpr int HEIGHT = 46;

PageBar::PageBar(QWidget *parent)
    : QWidget(parent)
{
    setMouseTracking(true);
    setCursor(Qt::PointingHandCursor);
    setSizePolicy(QSizePolicy::Fixed, QSizePolicy::Fixed);
    m_move.setDuration(Favor::tokens().animations ? 320 : 0);
    m_move.setEasingCurve(QEasingCurve::OutCubic);
    connect(&m_move, &QVariantAnimation::valueChanged, this, [this]() { update(); });
}

void PageBar::setPages(const QList<QPair<QString, QString>> &pages, const QString &current)
{
    m_pages.clear();
    m_current = m_hover = -1;
    for (const auto &p : pages) {
        m_pages.append({p.first, p.second});
    }
    place();
    setCurrent(current);
    updateGeometry();
    update();
}

void PageBar::place()
{
    int x = 0;
    for (Page &p : m_pages) {
        p.x = x;
        p.width = qMax(78, fontMetrics().horizontalAdvance(p.name) + 28);
        x += p.width;
    }
}

QSize PageBar::sizeHint() const
{
    return {m_pages.isEmpty() ? 0 : m_pages.last().x + m_pages.last().width, HEIGHT};
}

QSize PageBar::minimumSizeHint() const
{
    return sizeHint();
}

QString PageBar::current() const
{
    return m_current >= 0 ? m_pages.at(m_current).id : QString();
}

void PageBar::setCurrent(const QString &id)
{
    int to = -1;
    for (int i = 0; i < m_pages.size(); ++i) {
        if (m_pages.at(i).id == id) {
            to = i;
        }
    }
    if (to == m_current) {
        return;
    }
    const auto middle = [this](int i) { return m_pages.at(i).x + m_pages.at(i).width / 2.0; };
    if (to >= 0) {
        const bool from = m_current >= 0;
        m_move.stop();
        m_move.setStartValue(from && m_move.currentValue().isValid() ? m_move.currentValue().toDouble() : middle(to));
        m_move.setEndValue(middle(to));
        m_move.start();
    }
    m_current = to;
    update();
}

int PageBar::at(const QPoint &p) const
{
    for (int i = 0; i < m_pages.size(); ++i) {
        if (p.x() >= m_pages.at(i).x && p.x() < m_pages.at(i).x + m_pages.at(i).width) {
            return i;
        }
    }
    return -1;
}

void PageBar::mouseMoveEvent(QMouseEvent *e)
{
    const int h = at(e->pos());
    if (h != m_hover) {
        m_hover = h;
        update();
    }
}

void PageBar::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void PageBar::mousePressEvent(QMouseEvent *e)
{
    const int i = at(e->pos());
    if (i >= 0 && e->button() == Qt::LeftButton) {
        Q_EMIT chosen(m_pages.at(i).id);
    }
}

void PageBar::drawIcon(QPainter &p, const QString &id, const QRectF &b, const QColor &c) const
{
    p.save();
    p.translate(b.topLeft());
    p.scale(b.width() / 24, b.height() / 24);
    p.setPen(QPen(c, 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p.setBrush(Qt::NoBrush);
    if (id == QLatin1String("logging")) { // media: a stack of pictures
        p.drawRoundedRect(QRectF(3, 7.5, 14, 12), 2.5, 2.5);
        p.drawPolyline(QPolygonF({{7, 4.5}, {18.5, 4.5}, {21, 7}, {21, 15.5}}));
        p.drawPolyline(QPolygonF({{5, 17.5}, {8.7, 13}, {11.2, 15.8}, {13, 14}, {15.5, 17}}));
    } else if (id == QLatin1String("editing")) { // cut: tracks under the playhead
        p.drawRoundedRect(QRectF(3, 6, 6.5, 5), 1.4, 1.4);
        p.drawRoundedRect(QRectF(14.5, 6, 6.5, 5), 1.4, 1.4);
        p.drawRoundedRect(QRectF(3, 14, 6.5, 5), 1.4, 1.4);
        p.drawRoundedRect(QRectF(14.5, 14, 6.5, 5), 1.4, 1.4);
        p.drawLine(QPointF(12, 3), QPointF(12, 21));
    } else if (id == QLatin1String("effects")) { // nodes
        p.drawRoundedRect(QRectF(2.8, 4.5, 6, 6), 1.6, 1.6);
        p.drawRoundedRect(QRectF(2.8, 14, 6, 6), 1.6, 1.6);
        p.drawRoundedRect(QRectF(15.2, 9.2, 6, 6), 1.6, 1.6);
        QPainterPath a(QPointF(8.8, 7.5));
        a.cubicTo(12.5, 7.5, 11.5, 12.2, 15.2, 12.2);
        a.moveTo(8.8, 17);
        a.cubicTo(12.5, 17, 11.5, 12.2, 15.2, 12.2);
        p.drawPath(a);
    } else if (id == QLatin1String("color")) { // three wheels
        p.drawEllipse(QPointF(12, 8.4), 5, 5);
        p.drawEllipse(QPointF(8.2, 15), 5, 5);
        p.drawEllipse(QPointF(15.8, 15), 5, 5);
    } else if (id == QLatin1String("audio")) { // a wave
        const double h[] = {3, 7, 4.5, 8.5, 5, 7, 2.5};
        for (int i = 0; i < 7; ++i) {
            p.drawLine(QPointF(3 + i * 3, 12 - h[i]), QPointF(3 + i * 3, 12 + h[i]));
        }
    } else if (id == QLatin1String("deliver")) {
        p.drawPolyline(QPolygonF({{7.5, 8}, {12, 3.5}, {16.5, 8}}));
        p.drawLine(QPointF(12, 3.5), QPointF(12, 15));
        p.drawPolyline(QPolygonF({{4, 14}, {4, 20}, {20, 20}, {20, 14}}));
    } else {
        p.drawRoundedRect(QRectF(3.5, 4.5, 17, 15), 2.5, 2.5);
        p.drawLine(QPointF(9.5, 4.5), QPointF(9.5, 19.5));
    }
    p.restore();
}

void PageBar::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    if (m_current >= 0) {
        const double x = m_move.currentValue().toDouble();
        QColor c = t.accent;
        QRadialGradient light(QPointF(x, height()), 58, QPointF(x, height()));
        c.setAlphaF(0.30f);
        light.setColorAt(0, c);
        c.setAlphaF(0);
        light.setColorAt(1, c);
        p.fillRect(QRectF(x - 58, 0, 116, height()), light);
        p.setPen(Qt::NoPen);
        p.setBrush(t.accent);
        p.drawRoundedRect(QRectF(x - 17, height() - 3, 34, 3), 1.5, 1.5);
    }
    QFont f = font();
    f.setPointSizeF(8.5);
    for (int i = 0; i < m_pages.size(); ++i) {
        const Page &g = m_pages.at(i);
        const QColor c = i == m_current ? Favor::mix(t.accent, QColor(Qt::white), 0.72) : i == m_hover ? t.text : t.textDim;
        drawIcon(p, g.id, QRectF(g.x + g.width / 2.0 - 10, 4, 20, 20), c);
        f.setWeight(i == m_current ? QFont::DemiBold : QFont::Medium);
        p.setFont(f);
        p.setPen(i == m_current ? t.text : c);
        p.drawText(QRect(g.x, 24, g.width, 16), Qt::AlignCenter, g.name);
    }
}
