// SPDX-License-Identifier: GPL-3.0-or-later
#include "titlehandles.h"
#include "core.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "monitor/videowidget.h"

#include <QMouseEvent>
#include <QPainter>
#include <QQuickItem>

using favor::title::Letters;
using favor::title::Title;
enum : quint64 { SHOWN = 1, LEFT, TOP, WIDTH, HEIGHT, WARM, GUIDE = 10, CORNER = 20 };

TitleHandles *TitleHandles::get()
{
    static QPointer<TitleHandles> one;
    if (!one) {
        Monitor *m = pCore->monitorManager() ? pCore->monitorManager()->projectMonitor() : nullptr;
        if (auto *v = m ? m->findChild<VideoWidget *>() : nullptr) {
            one = new TitleHandles(v);
        }
    }
    return one;
}

TitleHandles::TitleHandles(VideoWidget *over)
    : Living(over)
    , m_monitor(over)
{
    setAttribute(Qt::WA_NoSystemBackground);
    setMouseTracking(true);
    over->installEventFilter(this);
    m_fine = 0.05;
    hide();
}

QRectF TitleHandles::picture() const
{
    const QQuickItem *scene = m_monitor->rootObject();
    const QSize f = pCore->getCurrentFrameSize();
    if (!scene || f.isEmpty()) {
        return {};
    }
    const QPointF c = scene->property("center").toPointF();
    const double w = f.width() * scene->property("scalex").toDouble(), h = f.height() * scene->property("scaley").toDouble();
    return {c.x() - w / 2, c.y() - h / 2, w, h};
}

void TitleHandles::follow(const std::optional<Title> &title)
{
    const QRectF p = picture();
    // Rolling words are everywhere; a picture that is looked at closely has its own hand.
    const bool on = title && title->look != favor::title::Credits && !title->text.trimmed().isEmpty() && p.width() > 40 && qAbs(m_monitor->zoom() - 1) < 0.01;
    if (!on) {
        if (isVisible()) {
            m_title.reset();
            m_part = m_hover = -1;
            forgetAll();
            hide();
        }
        return;
    }
    if (held()) {
        return;
    }
    if (!m_title || !(*m_title == *title) || m_made != p.size()) {
        const bool only = m_title && m_made == p.size();
        Title a = only ? *m_title : Title(), b = *title;
        a.x = b.x;
        a.y = b.y;
        if (!only || !(a == b)) {
            m_letters = Letters(*title, p.size());
        }
        m_made = p.size();
        m_title = title;
        update();
    }
    if (!isVisible()) {
        setGeometry(m_monitor->contentsRect());
        show();
        raise();
    }
}

QRectF TitleHandles::box() const
{
    if (!m_title) {
        return {};
    }
    const QRectF p = picture();
    const double pad = m_letters.unit * 0.16;
    return m_letters.box.adjusted(-pad, -pad * 0.5, pad, pad * 0.5).translated(p.left() + p.width() * m_title->x / 100, p.top() + p.height() * m_title->y / 100);
}

int TitleHandles::at(const QPointF &p) const
{
    const QRectF b = box();
    const QPointF corners[] = {b.topLeft(), b.topRight(), b.bottomRight(), b.bottomLeft()};
    for (int i = 0; i < 4; ++i) {
        if (QLineF(p, corners[i]).length() < 12) {
            return i + 1;
        }
    }
    return b.contains(p) ? 0 : -1;
}

bool TitleHandles::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_monitor && e->type() == QEvent::Resize) {
        setGeometry(m_monitor->contentsRect());
    }
    return false;
}

void TitleHandles::mousePressEvent(QMouseEvent *e)
{
    m_part = e->button() == Qt::LeftButton && m_title ? at(e->position()) : -1;
    if (m_part < 0) {
        e->ignore(); // it is for the viewer
        return;
    }
    m_from = e->position();
    m_was = *m_title;
    update();
}

void TitleHandles::mouseMoveEvent(QMouseEvent *e)
{
    if (!held()) {
        const int now = m_title ? at(e->position()) : -1;
        if (now != m_hover) {
            m_hover = now;
            setCursor(now < 0 ? Qt::ArrowCursor : now == 0 ? Qt::SizeAllCursor : now % 2 ? Qt::SizeFDiagCursor : Qt::SizeBDiagCursor);
            update();
        }
        if (now < 0) {
            e->ignore();
        }
        return;
    }
    const QRectF p = picture();
    Title n = m_was;
    m_guides[0] = m_guides[1] = -1;
    if (m_part == 0) {
        const QPointF d = e->position() - m_from;
        const bool shift = e->modifiers().testFlag(Qt::ShiftModifier), straight = qAbs(d.x()) > qAbs(d.y());
        double to[2] = {m_was.x + (shift && !straight ? 0 : d.x() / p.width() * 100), m_was.y + (shift && straight ? 0 : d.y() / p.height() * 100)};
        const QRectF box = m_letters.box;
        const double size[2] = {p.width(), p.height()}, low[2] = {box.left(), box.top()}, high[2] = {box.right(), box.bottom()};
        if (!e->modifiers().testFlag(Qt::ControlModifier)) {
            for (int i = 0; i < 2; ++i) {
                // Its middle to the middle of the picture, its edges to the safe ones.
                const double a = low[i] / size[i] * 100, b = high[i] / size[i] * 100, near = 7 / size[i] * 100;
                double best = near;
                const double start = to[i];
                for (const auto &[mine, line] : {std::pair{(a + b) / 2, 50.0}, {a, 5.0}, {b, 95.0}}) {
                    if (const double off = line - (start + mine); qAbs(off) < best) {
                        best = qAbs(off);
                        to[i] = start + off;
                        m_guides[i] = line;
                    }
                }
            }
        }
        n.x = std::round(to[0] * 100) / 100;
        n.y = std::round(to[1] * 100) / 100;
    } else {
        // From the point where the title stands.
        const QPointF stand(p.left() + p.width() * m_was.x / 100, p.top() + p.height() * m_was.y / 100);
        const double was = QLineF(stand, m_from).length(), now = QLineF(stand, e->position()).length();
        n.size = std::round(qBound(1.0, m_was.size * now / qMax(was, 4.0), 100.0) * 100) / 100;
    }
    if (n.size != m_title->size) {
        m_letters = Letters(n, p.size());
    }
    m_title = n;
    Q_EMIT changed(n);
    update();
}

void TitleHandles::mouseReleaseEvent(QMouseEvent *e)
{
    if (!held()) {
        e->ignore();
        return;
    }
    m_part = -1;
    m_guides[0] = m_guides[1] = -1;
    update();
}

void TitleHandles::mouseDoubleClickEvent(QMouseEvent *e)
{
    if (m_title && at(e->position()) >= 0) {
        Q_EMIT wanted();
    } else {
        e->ignore();
    }
}

void TitleHandles::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void TitleHandles::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    if (!m_title) {
        return;
    }
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const double seen = glideFrom(SHOWN, 0, 100, 0.06) / 100, warm = glide(WARM, m_hover >= 0 || held() ? 100 : 0, 0.05) / 100;
    QRectF b = box();
    if (held()) { // no delay under the hand
        hold(LEFT, b.left());
        hold(TOP, b.top());
        hold(WIDTH, b.width());
        hold(HEIGHT, b.height());
    }
    b = QRectF(glide(LEFT, b.left(), 0.04), glide(TOP, b.top(), 0.04), glide(WIDTH, b.width(), 0.04), glide(HEIGHT, b.height(), 0.04));
    const double grow = (1 - seen) * 14;
    b.adjust(-grow, -grow, grow, grow);
    p.setOpacity(seen);
    const QRectF pic = picture();
    for (int i = 0; i < 2; ++i) {
        const double on = glide(GUIDE + i, m_guides[i] >= 0 ? 100 : 0, 0.03) / 100;
        if (on > 0.01 && m_guides[i] >= 0) {
            const double x = pic.left() + pic.width() * m_guides[i] / 100, y = pic.top() + pic.height() * m_guides[i] / 100;
            // It grows from the title to the edges.
            const QLineF line = i == 0 ? QLineF(x, b.center().y() - pic.height() * on, x, b.center().y() + pic.height() * on)
                                       : QLineF(b.center().x() - pic.width() * on, y, b.center().x() + pic.width() * on, y);
            p.save();
            p.setClipRect(pic);
            for (const auto &[wide, a] : {std::pair{7.0, 40}, {3.0, 90}, {1.2, 255}}) {
                QColor c = t.accent;
                c.setAlpha(int(a * on));
                p.setPen(QPen(c, wide));
                p.drawLine(line);
            }
            p.restore();
        }
    }
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(QColor(0, 0, 0, 90), 3));
    p.drawRoundedRect(b, 4, 4);
    for (int k = 1; k <= 3 && warm > 0.01; ++k) {
        QColor g = t.accent;
        g.setAlphaF(float(0.16 * warm / k));
        p.setPen(QPen(g, k * 4.0));
        p.drawRoundedRect(b, 4, 4);
    }
    p.setPen(QPen(Favor::mix(t.accent, QColor(255, 255, 255, 210), 0.35 + 0.65 * warm), 1.4));
    p.drawRoundedRect(b, 4, 4);
    const QPointF corners[] = {b.topLeft(), b.topRight(), b.bottomRight(), b.bottomLeft()};
    for (int i = 0; i < 4; ++i) {
        const double on = glide(CORNER + i, m_hover == i + 1 || m_part == i + 1 ? 100 : 0, 0.04) / 100;
        p.setPen(QPen(QColor(0, 0, 0, 110), 1));
        p.setBrush(Favor::mix(t.accent, QColor(Qt::white), on));
        p.drawEllipse(corners[i], 4.2 + 2.2 * on, 4.2 + 2.2 * on);
    }
    if (held()) {
        // What the hand is doing, in numbers.
        const QString text = m_part ? QStringLiteral("%1 %").arg(QLocale().toString(m_title->size, 'f', 1))
                                    : QStringLiteral("%1 · %2").arg(QLocale().toString(m_title->x, 'f', 1), QLocale().toString(m_title->y, 'f', 1));
        p.setFont(Favor::digitsFont());
        const double w = QFontMetricsF(p.font()).horizontalAdvance(text) + 18;
        QRectF tag(b.center().x() - w / 2, b.bottom() + 9, w, 22);
        if (tag.bottom() > height() - 2) {
            tag.moveBottom(b.top() - 9);
        }
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(12, 14, 20, 215));
        p.drawRoundedRect(tag, 7, 7);
        p.setPen(t.text);
        p.drawText(tag, Qt::AlignCenter, text);
    }
}
