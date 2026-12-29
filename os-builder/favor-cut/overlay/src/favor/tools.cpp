// SPDX-License-Identifier: GPL-3.0-or-later
#include "tools.h"

#include <KActionCollection>
#include <KLocalizedString>
#include <QContextMenuEvent>
#include <QHelpEvent>
#include <QMenu>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QSlider>
#include <QToolTip>

static constexpr double CELL = 34, GAP = 15, EDGE = 8, WIDE = 120;

TimelineTools::TimelineTools(KActionCollection *actions, QMenu *view, QSlider *scale, QWidget *parent)
    : Living(parent)
    , m_actions(actions)
    , m_view(view)
    , m_scale(scale)
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    setFixedHeight(40);
    connect(scale, &QSlider::valueChanged, this, [this]() { update(); });
    // Tools are changed by keys and by the program itself; scale is set without a word too.
    connect(&m_look, &QTimer::timeout, this, [this]() {
        quint64 now = quint64(m_scale->value());
        for (int i = Select; i <= Mix; ++i) {
            const QAction *a = action(Id(i));
            now = now * 4 + (a && a->isChecked() ? 2 : 0) + (a && a->isEnabled() ? 1 : 0);
        }
        if (now != m_state && isVisible()) {
            m_state = now;
            update();
        }
    });
    m_look.start(100);
}

QAction *TimelineTools::action(Id id) const
{
    static const char *names[] = {nullptr, "select_tool", "ripple_tool", "razor_tool", "slip_tool", "spacer_tool", "favor_edit_insert", "favor_edit_overwrite", "favor_edit_replace",
                                  "snap", "add_marker_guide_quickly", "mix_clip", "zoom_fit", nullptr, nullptr, nullptr, nullptr};
    return names[id] ? m_actions->action(QString::fromLatin1(names[id])) : nullptr;
}

/// What stands in the middle; a narrow window keeps what is needed most.
QList<TimelineTools::Id> TimelineTools::middle() const
{
    QList<Id> all = {Select, Trim, Blade, Slip, Spacer, Insert, Overwrite, Replace, Snap, Mark, Mix};
    const double room = width() - 2 * EDGE - CELL - 2 * GAP - (width() > 520 ? WIDE : 0) - 3 * CELL;
    for (Id id : {Spacer, Slip, Mix, Replace, Overwrite, Insert, Mark, Trim}) {
        if (all.size() * CELL + 2 * GAP > room) {
            all.removeOne(id);
        }
    }
    return all;
}

static int groupOf(TimelineTools::Id id)
{
    return id <= TimelineTools::Spacer ? 0 : id <= TimelineTools::Replace ? 1 : 2;
}

QRectF TimelineTools::place(Id id) const
{
    const double y = (height() - 30) / 2.0, wide = width() > 520 ? WIDE : 0;
    switch (id) {
    case Options:
        return {EDGE, y, CELL, 30};
    case More:
        return {width() - EDGE - CELL, y, CELL, 30};
    case Scale:
        return wide > 0 ? QRectF(width() - EDGE - CELL - wide, y, wide, 30) : QRectF();
    case Less:
        return {width() - EDGE - 2 * CELL - wide, y, CELL, 30};
    case Fit:
        return {width() - EDGE - 3 * CELL - wide, y, CELL, 30};
    default:
        break;
    }
    const auto all = middle();
    const int i = int(all.indexOf(id));
    if (i < 0) {
        return {};
    }
    const auto x = [&all](int n) { return n * CELL + (groupOf(all.at(n)) - groupOf(all.first())) * GAP; };
    const double all_wide = x(int(all.size()) - 1) + CELL, from = EDGE + CELL + GAP, to = place(Fit).left() - GAP;
    const double left = qMax(from, qMin(width() / 2.0 - all_wide / 2, to - all_wide));
    return {left + x(i), y, CELL, 30};
}

TimelineTools::Id TimelineTools::at(const QPointF &p) const
{
    for (int i = Options; i < None; ++i) {
        if (place(Id(i)).contains(p)) {
            return Id(i);
        }
    }
    return None;
}

QString TimelineTools::tip(Id id) const
{
    QString text;
    switch (id) {
    case Options:
        return i18n("Timeline View Options");
    case Less:
        return i18n("Zoom Out");
    case More:
        return i18n("Zoom In");
    case Trim:
        text = i18nc("tool", "Trim");
        break;
    case Blade:
        text = i18nc("tool that cuts clips", "Blade");
        break;
    case Mark:
        text = i18n("Add Marker");
        break;
    case Mix:
        text = i18nc("between two clips", "Add Transition");
        break;
    case Scale:
    case None:
        return {};
    default:
        text = action(id) ? action(id)->text().remove(QLatin1Char('&')) : QString();
    }
    const QAction *a = action(id);
    const QString key = a ? a->shortcut().toString(QKeySequence::NativeText) : QString();
    return key.isEmpty() ? text : text + QStringLiteral("   ") + key;
}

bool TimelineTools::event(QEvent *e)
{
    if (e->type() == QEvent::ToolTip) {
        const auto *h = static_cast<QHelpEvent *>(e);
        const Id id = at(h->pos());
        QToolTip::showText(h->globalPos(), tip(id), this, place(id).toRect());
        return true;
    }
    return Living::event(e);
}

void TimelineTools::scaleTo(double x)
{
    const QRectF r = place(Scale).adjusted(8, 0, -8, 0);
    // The slider of the program counts from much to little.
    const double k = qBound(0.0, (x - r.left()) / r.width(), 1.0);
    m_scale->setValue(m_scale->minimum() + qRound((1 - k) * (m_scale->maximum() - m_scale->minimum())));
}

void TimelineTools::marks()
{
    QMenu menu(this);
    for (int i = 1; i <= 10; ++i) {
        if (QAction *a = m_actions->action(QStringLiteral("add_marker_guide_%1").arg(i)); a && a->isVisible()) {
            menu.addAction(a);
        }
    }
    if (!menu.isEmpty()) {
        menu.exec(mapToGlobal(place(Mark).bottomLeft().toPoint()));
    }
}

void TimelineTools::mousePressEvent(QMouseEvent *e)
{
    if (e->button() != Qt::LeftButton) {
        return;
    }
    m_press = at(e->position());
    switch (m_press) {
    case Scale:
        scaleTo(e->position().x());
        break;
    case Less:
        m_scale->setValue(m_scale->value() + 1);
        break;
    case More:
        m_scale->setValue(m_scale->value() - 1);
        break;
    case Options:
        m_view->exec(mapToGlobal(place(Options).bottomLeft().toPoint()));
        m_press = None;
        break;
    case None:
        break;
    default:
        if (QAction *a = action(m_press); a && a->isEnabled()) {
            a->trigger();
        }
    }
    update();
}

void TimelineTools::mouseMoveEvent(QMouseEvent *e)
{
    if (m_press == Scale) {
        scaleTo(e->position().x());
        return;
    }
    if (const Id now = at(e->position()); now != m_hover) {
        m_hover = now;
        setCursor(now == None ? Qt::ArrowCursor : Qt::PointingHandCursor);
        update();
    }
}

void TimelineTools::mouseReleaseEvent(QMouseEvent *)
{
    m_press = None;
    update();
}

void TimelineTools::wheelEvent(QWheelEvent *e)
{
    if (const Id id = at(e->position()); id >= Fit && id <= Scale && e->angleDelta().y()) {
        m_scale->setValue(m_scale->value() + (e->angleDelta().y() > 0 ? -1 : 1));
    }
}

void TimelineTools::leaveEvent(QEvent *)
{
    m_hover = None;
    update();
}

void TimelineTools::contextMenuEvent(QContextMenuEvent *e)
{
    if (at(e->pos()) == Mark) {
        marks();
    } else {
        m_view->exec(e->globalPos());
    }
}

/// `on` from 0 to 1 also moves the parts of a sign.
void TimelineTools::paintSign(QPainter &p, Id id, const QColor &ink, double on, double warm)
{
    const auto &t = Favor::tokens();
    p.setPen(QPen(ink, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p.setBrush(Qt::NoBrush);
    const auto block = [&p](double x, double y, double w, double h, const QColor &c) {
        p.setPen(Qt::NoPen);
        p.setBrush(c);
        p.drawRoundedRect(QRectF(x, y, w, h), 1.4, 1.4);
    };
    QColor pale = ink;
    pale.setAlphaF(0.45f);
    switch (id) {
    case Options:
        for (int i = 0; i < 3; ++i) {
            const double y = -5 + i * 5, x = (i == 1 ? 3 : -3) * (1 - 2 * warm);
            p.drawLine(QPointF(-8, y), QPointF(x - 2.2, y));
            p.drawLine(QPointF(x + 2.2, y), QPointF(8, y));
            p.drawEllipse(QPointF(x, y), 2, 2);
        }
        break;
    case Select: {
        p.setBrush(ink);
        p.drawPolygon(QPolygonF({{-4.5, -7.5}, {-4.5, 5.5}, {-1.2, 2.8}, {1, 7.6}, {3.2, 6.6}, {1, 2}, {5.2, 1.6}}));
        break;
    }
    case Trim: {
        const double k = 2 * qMax(on, warm);
        p.drawPolyline(QPolygonF({{-5, -7}, {-1.8, -7}, {-1.8, 7}, {-5, 7}}));
        p.drawPolyline(QPolygonF({{5, -7}, {1.8, -7}, {1.8, 7}, {5, 7}}));
        p.setBrush(ink);
        p.drawPolygon(QPolygonF({{-5.5, -2.4}, {-5.5, 2.4}, {-7.6 - k, 0}}));
        p.drawPolygon(QPolygonF({{5.5, -2.4}, {5.5, 2.4}, {7.6 + k, 0}}));
        break;
    }
    case Blade: {
        // A razor blade that turns towards its cut.
        p.rotate(-45 + 45 * qMax(on, warm * 0.4));
        QPainterPath b;
        b.addRoundedRect(QRectF(-8, -4.6, 16, 9.2), 1.6, 1.6);
        b.addEllipse(QPointF(0, 0), 1.7, 1.7);
        b.addRoundedRect(QRectF(-5.6, -0.8, 3, 1.6), 0.8, 0.8);
        b.addRoundedRect(QRectF(2.6, -0.8, 3, 1.6), 0.8, 0.8);
        b.setFillRule(Qt::OddEvenFill);
        p.setPen(Qt::NoPen);
        p.setBrush(ink);
        p.drawPath(b);
        break;
    }
    case Slip: {
        p.drawRoundedRect(QRectF(-8, -5, 16, 10), 2, 2);
        const double k = 2.2 * std::sin(on * M_PI) + 1.2 * warm;
        p.drawPolyline(QPolygonF({{-2.6 - k, -2.4}, {-5 - k * 0.6, 0}, {-2.6 - k, 2.4}}));
        p.drawPolyline(QPolygonF({{2.6 + k, -2.4}, {5 + k * 0.6, 0}, {2.6 + k, 2.4}}));
        p.drawLine(QPointF(0, -2.5), QPointF(0, 2.5));
        break;
    }
    case Spacer: {
        const double k = 1.6 * qMax(on, warm);
        block(-9 - k * 0.5, -5, 4.6, 10, ink);
        block(4.4 + k * 0.5, -5, 4.6, 10, ink);
        p.setPen(QPen(ink, 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.drawLine(QPointF(-2.2 - k * 0.4, 0), QPointF(2.2 + k * 0.4, 0));
        break;
    }
    case Insert: {
        const double d = 4 * warm;
        block(-9 - warm, 1, 6, 6, pale);
        block(3 + warm, 1, 6, 6, pale);
        block(-2.6, -7 + d, 5.2, 6, Favor::mix(QColor(0xFBBF24), ink, 0.55 + 0.45 * warm));
        break;
    }
    case Overwrite:
        block(-9, 1, 18, 6, pale);
        block(-3.6, -7 + 4 * warm, 7.2, 6, Favor::mix(QColor(0xFB7185), ink, 0.55 + 0.45 * warm));
        break;
    case Replace:
        block(-9, -3, 4.6, 6, pale);
        block(4.4, -3, 4.6, 6, pale);
        block(-3.3, -3, 6.6, 6, pale);
        block(-3.3, -3, 6.6 * (0.5 + 0.5 * warm), 6, Favor::mix(QColor(0x60A5FA), ink, 0.6 + 0.4 * warm));
        break;
    case Snap: {
        p.rotate(0);
        QPainterPath m;
        m.moveTo(-5.2, 5.5);
        m.lineTo(-5.2, -0.5);
        m.arcTo(QRectF(-5.2, -5.7, 10.4, 10.4), 180, -180);
        m.lineTo(5.2, 5.5);
        p.setPen(QPen(ink, 3.6, Qt::SolidLine, Qt::FlatCap));
        p.drawPath(m);
        p.setPen(QPen(Favor::mix(Qt::white, t.panel, 0.25 + 0.75 * on), 3.6, Qt::SolidLine, Qt::FlatCap));
        p.drawLine(QPointF(-5.2, 3.2), QPointF(-5.2, 5.9));
        p.drawLine(QPointF(5.2, 3.2), QPointF(5.2, 5.9));
        if (on > 0.01) { // it pulls
            QColor c = ink;
            c.setAlphaF(float(on));
            p.setPen(QPen(c, 1.2, Qt::SolidLine, Qt::RoundCap));
            p.drawLine(QPointF(-1.6, 7), QPointF(-1.6, 5.4));
            p.drawLine(QPointF(1.6, 7), QPointF(1.6, 5.4));
        }
        break;
    }
    case Mark: {
        QPainterPath s;
        s.moveTo(-4.8, -6.6);
        s.lineTo(4.8, -6.6);
        s.lineTo(4.8, 2);
        s.lineTo(0, 7);
        s.lineTo(-4.8, 2);
        s.closeSubpath();
        QColor fill = ink;
        fill.setAlphaF(float(0.25 + 0.75 * warm));
        p.setBrush(fill);
        p.drawPath(s);
        break;
    }
    case Mix: {
        // Two pictures that go over into each other.
        QPainterPath a, b;
        a.addPolygon(QPolygonF({{-9, -5.5}, {2 + 4 * warm, -5.5}, {-2 - 4 * warm, 5.5}, {-9, 5.5}}));
        a.closeSubpath();
        b.addPolygon(QPolygonF({{9, 5.5}, {-0.4 - 4 * warm, 5.5}, {3.6 + 4 * warm, -5.5}, {9, -5.5}}));
        b.closeSubpath();
        p.setPen(Qt::NoPen);
        p.setBrush(pale);
        p.drawPath(a);
        p.setBrush(ink);
        p.drawPath(b);
        break;
    }
    case Fit: {
        const double k = 1.5 * warm;
        p.drawLine(QPointF(-8, -5), QPointF(-8, 5));
        p.drawLine(QPointF(8, -5), QPointF(8, 5));
        p.drawLine(QPointF(-5 - k * 0.6, 0), QPointF(5 + k * 0.6, 0));
        p.drawPolyline(QPolygonF({{-2.8 - k, -2.6}, {-5.4 - k * 0.4, 0}, {-2.8 - k, 2.6}}));
        p.drawPolyline(QPolygonF({{2.8 + k, -2.6}, {5.4 + k * 0.4, 0}, {2.8 + k, 2.6}}));
        break;
    }
    case Less:
    case More:
        p.drawLine(QPointF(-4.5, 0), QPointF(4.5, 0));
        if (id == More) {
            p.drawLine(QPointF(0, -4.5), QPointF(0, 4.5));
        }
        break;
    default:
        break;
    }
}

void TimelineTools::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.fillRect(rect(), t.panel);
    const auto all = middle();
    // The light goes from tool to tool.
    for (Id id : all) {
        const QAction *a = action(id);
        if (groupOf(id) == 0 && a && a->isChecked()) {
            QRectF r = place(id);
            r.moveLeft(place(all.first()).left() + glide(1, r.left() - place(all.first()).left(), 0.05));
            QColor c = t.accent;
            for (int i = 4; i > 0; --i) {
                c.setAlphaF(0.045f);
                p.setPen(Qt::NoPen);
                p.setBrush(c);
                p.drawRoundedRect(r.adjusted(2 - i, 1 - i, i - 2, i - 1), 7 + i, 7 + i);
            }
            p.setBrush(Favor::mix(t.accent, t.panel, 0.34));
            p.setPen(QPen(Favor::mix(t.accent, t.panel, 0.75), 1));
            p.drawRoundedRect(r.adjusted(2.5, 1.5, -2.5, -1.5), 7, 7);
        }
    }
    for (int i = 1; i < all.size(); ++i) {
        if (groupOf(all.at(i)) != groupOf(all.at(i - 1))) {
            const double x = (place(all.at(i - 1)).right() + place(all.at(i)).left()) / 2;
            p.fillRect(QRectF(x - 0.5, 12, 1, height() - 24), t.border);
        }
    }
    QList<Id> shown = all;
    shown << Options << Fit << Less << More;
    for (Id id : std::as_const(shown)) {
        const QAction *a = action(id);
        const bool tool = groupOf(id) == 0 && id != Options, ready = !a || a->isEnabled();
        const quint64 key = 20 + id * 5;
        const double on = glide(key, a && a->isChecked() ? 1 : 0, 0.06), warm = glide(key + 1, ready && m_hover == id ? 1 : 0, 0.045), down = glide(key + 2, m_press == id ? 1 : 0, 0.025),
                     seen = glide(key + 3, ready ? 1 : 0.35, 0.06);
        const QRectF r = place(id);
        p.save();
        p.setOpacity(seen);
        if (warm > 0.01) {
            QColor c = t.hover;
            c.setAlphaF(float(warm * (tool ? 1 - on : 1)));
            p.setPen(Qt::NoPen);
            p.setBrush(c);
            p.drawRoundedRect(r.adjusted(2, 1, -2, -1), 7, 7);
        }
        const QColor calm = Favor::mix(t.text, t.textDim, warm), ink = Favor::mix(tool ? t.text : t.accent, calm, on);
        if (!tool && on > 0.01) { // a light under what stays switched on
            QRadialGradient light(QPointF(r.center().x(), r.bottom() + 2), 16);
            QColor c = t.accent;
            c.setAlphaF(float(0.5 * on));
            light.setColorAt(0, c);
            c.setAlphaF(0);
            light.setColorAt(1, c);
            p.fillRect(r, light);
        }
        p.translate(r.center());
        const double size = 1 - 0.12 * down;
        p.scale(size, size);
        paintSign(p, id, ink, on, warm);
        p.restore();
    }
    if (const QRectF r = place(Scale).adjusted(8, 0, -8, 0); r.width() > 20) {
        const double k = 1 - double(m_scale->value() - m_scale->minimum()) / qMax(1, m_scale->maximum() - m_scale->minimum());
        const double x = r.left() + glide(2, k, m_press == Scale ? 0.02 : 0.05) * r.width(), y = r.center().y();
        const double warm = glide(3, m_hover == Scale || m_press == Scale ? 1 : 0, 0.05);
        p.setPen(Qt::NoPen);
        p.setBrush(t.border);
        p.drawRoundedRect(QRectF(r.left(), y - 1.75, r.width(), 3.5), 1.75, 1.75);
        QLinearGradient way(QPointF(r.left(), 0), QPointF(x, 0));
        way.setColorAt(0, Favor::mix(t.accent, t.border, 0.35));
        way.setColorAt(1, t.accent);
        p.setBrush(way);
        p.drawRoundedRect(QRectF(r.left(), y - 1.75, x - r.left(), 3.5), 1.75, 1.75);
        QColor c = t.accent;
        c.setAlphaF(float(0.3 * warm));
        p.setBrush(c);
        p.drawEllipse(QPointF(x, y), 6 + 5 * warm, 6 + 5 * warm);
        p.setBrush(QColor(0xF1F2F6));
        p.drawEllipse(QPointF(x, y), 5 + warm, 5 + warm);
    }
}
