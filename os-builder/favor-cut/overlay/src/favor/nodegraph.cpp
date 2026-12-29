// SPDX-License-Identifier: GPL-3.0-or-later
#include "nodegraph.h"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "core.h"
#include "mainwindow.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <KIO/OpenFileManagerWindowJob>
#include <KLocalizedString>
#include <QContextMenuEvent>
#include <QDateTime>
#include <QDir>
#include <QDragEnterEvent>
#include <QFile>
#include <QFileDialog>
#include <QKeyEvent>
#include <QLineEdit>
#include <QMenu>
#include <QMimeData>
#include <QMouseEvent>
#include <QPainter>
#include <QTimer>
#include <QToolTip>
#include <QHelpEvent>
#include <QPainterPath>
#include <QStandardPaths>

static constexpr double HEAD = 36;

static void picture(QPainter &p, const QImage &i, const QRectF &r, double round)
{
    QPainterPath shape;
    shape.addRoundedRect(r, round, round);
    p.save();
    p.setClipPath(shape, Qt::IntersectClip);
    p.setRenderHint(QPainter::SmoothPixmapTransform);
    if (i.isNull()) {
        p.fillRect(r, Favor::tokens().field);
    } else {
        const double k = qMax(r.width() / i.width(), r.height() / i.height());
        const QSizeF s(i.width() * k, i.height() * k);
        p.drawImage(QRectF(r.center() - QPointF(s.width() / 2, s.height() / 2), s), i);
    }
    p.restore();
}

static void glow(QPainter &p, const QRectF &r, double round, const QColor &c, double much)
{
    p.setBrush(Qt::NoBrush);
    for (int k = 1; k <= 4; ++k) {
        QColor q = c;
        q.setAlphaF(float(much * 0.16 / k));
        p.setPen(QPen(q, k * 3.0));
        p.drawRoundedRect(r, round, round);
    }
}

// --- Nodes ----------------------------------------------------------------------------------------

NodeGraph::NodeGraph(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    m_name = new QLineEdit(this);
    m_name->setAlignment(Qt::AlignCenter);
    m_name->hide();
    m_name->installEventFilter(this);
    connect(GradeStack::self(), &GradeStack::changed, this, [this]() {
        m_pulse = 1; // light runs along the wires
        pictures();
        update();
    });
    connect(GradeStack::self(), &GradeStack::clipChanged, this, [this]() {
        forgetAll();
        update();
    });
    connect(GradeStack::self(), &GradeStack::pictureChanged, this, [this]() {
        pictures();
        update();
    });
}

void NodeGraph::pictures()
{
    auto *g = GradeStack::self();
    if (!isVisible() || g->source().isNull()) {
        return;
    }
    QString key = QString::number(g->source().cacheKey());
    for (const Item &i : g->nodes()) {
        key += QLatin1Char('|') + i.text + QLatin1Char(i.on ? '1' : '0');
    }
    if (key == m_drawn) {
        return;
    }
    m_drawn = key;
    m_pictures.clear();
    QImage at = g->source().scaled(160, 160, Qt::KeepAspectRatio, Qt::SmoothTransformation);
    for (const Item &i : g->nodes()) {
        if (i.on) {
            at = GradeStack::graded(at, {i.node});
        }
        m_pictures.insert(i.effect.get(), at);
    }
}

QSizeF NodeGraph::cell() const
{
    const QImage &i = GradeStack::self()->source();
    const double shape = i.isNull() || !i.height() ? 9 / 16.0 : qBound(0.4, double(i.height()) / i.width(), 1.2);
    const double w = 122 * m_zoom;
    return {w, w * shape + 20 * m_zoom};
}

/// Rows of nodes, as the lines of a text; the wire goes on at the beginning of the next row.
QRectF NodeGraph::where(int i, int count) const
{
    const QSizeF s = cell();
    const double gap = 46 * m_zoom, side = 40;
    const int row = qMax(1, int((width() - side * 2 + gap) / (s.width() + gap)));
    const int rows = (count + row - 1) / row, wide = qMin(row, count);
    const double left = (width() - wide * (s.width() + gap) + gap) / 2;
    const double line = s.height() + 34 * m_zoom, top = HEAD + qMax(6.0, (height() - HEAD - rows * line + 34 * m_zoom) / 2);
    return {left + (i % row) * (s.width() + gap), top + (i / row) * line, s.width(), s.height()};
}

int NodeGraph::nodeAt(const QPointF &p) const
{
    const int n = int(GradeStack::self()->nodes().size());
    for (int i = 0; i < n; ++i) {
        if (where(i, n).contains(p)) {
            return i;
        }
    }
    return -1;
}

QRectF NodeGraph::button(int i) const
{
    return {width() - 38.0 - i * 32, 5, 28, 26};
}

void NodeGraph::mousePressEvent(QMouseEvent *e)
{
    auto *g = GradeStack::self();
    m_from = e->position();
    m_by = {};
    m_dragging = false;
    m_press = -1;
    if (e->button() != Qt::LeftButton) {
        return;
    }
    if (button(0).contains(m_from)) {
        g->add();
        return;
    }
    if (button(1).contains(m_from)) {
        g->toggleAll();
        return;
    }
    m_press = nodeAt(m_from);
    if (m_press >= 0) {
        const QRectF r = where(m_press, int(g->nodes().size()));
        if (QRectF(r.left(), r.bottom() - 20 * m_zoom, 22 * m_zoom, 20 * m_zoom).contains(m_from)) {
            g->toggle(m_press); // the number switches the node, as in Resolve
            m_press = -1;
            return;
        }
        g->select(m_press);
    }
}

void NodeGraph::mouseMoveEvent(QMouseEvent *e)
{
    const int n = int(GradeStack::self()->nodes().size());
    if (m_press >= 0 && e->buttons() & Qt::LeftButton) {
        m_by = e->position() - m_from;
        m_dragging = m_dragging || m_by.manhattanLength() > 8;
        if (m_dragging) {
            const QPointF mid = where(m_press, n).center() + m_by;
            int to = m_press;
            double far = 1e9;
            for (int i = 0; i < n; ++i) {
                const QPointF d = where(i, n).center() - mid;
                if (std::hypot(d.x(), d.y()) < far) {
                    far = std::hypot(d.x(), d.y());
                    to = i;
                }
            }
            if (to != m_press) {
                m_from += where(to, n).center() - where(m_press, n).center();
                m_by = e->position() - m_from;
                GradeStack::self()->move(m_press, to);
                m_press = to;
            }
        }
        update();
        return;
    }
    m_hover = nodeAt(e->position());
    m_button = button(0).contains(e->position()) ? 0 : button(1).contains(e->position()) ? 1 : -1;
    setToolTip(m_button == 0 ? i18nc("color nodes", "Add Node") : m_button == 1 ? i18nc("color nodes", "Turn all nodes off or on") : QString());
    setCursor(m_hover >= 0 || m_button >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void NodeGraph::mouseReleaseEvent(QMouseEvent *)
{
    m_press = -1;
    m_dragging = false;
    m_by = {};
    update();
}

void NodeGraph::mouseDoubleClickEvent(QMouseEvent *e)
{
    const int i = nodeAt(e->position());
    if (i >= 0) {
        rename(i);
    }
}

void NodeGraph::rename(int i)
{
    const QRectF r = where(i, int(GradeStack::self()->nodes().size()));
    m_naming = i;
    m_name->setGeometry(QRectF(r.left() - 10, r.bottom() - 24, r.width() + 20, 26).toRect());
    m_name->setText(GradeStack::self()->nodes().at(i).name);
    m_name->show();
    m_name->setFocus();
    m_name->selectAll();
}

bool NodeGraph::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_name && m_naming >= 0) {
        const int key = e->type() == QEvent::KeyPress ? static_cast<QKeyEvent *>(e)->key() : 0;
        if (key == Qt::Key_Return || key == Qt::Key_Enter || key == Qt::Key_Escape || e->type() == QEvent::FocusOut) {
            const int i = m_naming;
            m_naming = -1;
            m_name->hide();
            if (key != Qt::Key_Escape) {
                GradeStack::self()->rename(i, m_name->text());
            }
            return key != 0;
        }
    }
    return false;
}

void NodeGraph::wheelEvent(QWheelEvent *e)
{
    m_zoom = qBound(0.6, m_zoom * std::pow(1.1, e->angleDelta().y() / 120.0), 1.8);
    update();
}

void NodeGraph::leaveEvent(QEvent *)
{
    m_hover = m_button = -1;
    update();
}

void NodeGraph::contextMenuEvent(QContextMenuEvent *e)
{
    auto *g = GradeStack::self();
    if (g->clip() < 0) {
        return;
    }
    const int i = nodeAt(e->pos());
    QMenu menu(this);
    if (i >= 0) {
        g->select(i);
        if (const std::string lut = g->node().lut; !lut.empty() && !QFile::exists(QString::fromStdString(lut))) {
            menu.addAction(i18nc("color nodes", "LUT file not found: %1", QFileInfo(QString::fromStdString(lut)).fileName()))->setEnabled(false);
            menu.addSeparator();
        }
        menu.addAction(i18nc("color nodes", "Add Node"), this, [g]() { g->add(); });
        menu.addAction(g->nodes().at(i).on ? i18nc("color nodes", "Turn Off") : i18nc("color nodes", "Turn On"), this, [g, i]() { g->toggle(i); });
        menu.addAction(i18nc("color nodes", "Rename…"), this, [this, i]() { rename(i); });
        if (!g->node().lut.empty()) {
            menu.addAction(i18nc("color nodes", "Remove LUT"), this, [g]() { g->change([](GradeStack::Node &n) { n.lut.clear(); }); });
        }
        menu.addAction(i18nc("color nodes", "Reset"), this, [g, i]() { g->reset(i); });
        menu.addAction(i18nc("color nodes", "Delete"), this, [g, i]() { g->remove(i); });
    } else {
        menu.addAction(i18nc("color nodes", "Add Node"), this, [g]() { g->add(); });
    }
    menu.addSeparator();
    menu.addAction(i18nc("color nodes", "Turn all nodes off or on"), this, [g]() { g->toggleAll(); });
    menu.addAction(i18nc("color nodes", "Reset All"), this, [g]() { g->resetAll(); })->setEnabled(!g->nodes().isEmpty());
    menu.exec(e->globalPos());
}

void NodeGraph::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    auto *g = GradeStack::self();
    const auto &nodes = g->nodes();
    const int n = int(nodes.size());
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    // A quiet sheet of dots
    QRadialGradient back(rect().center(), qMax(width(), height()) * 0.7);
    back.setColorAt(0, Favor::mix(t.accent, t.panel, 0.05));
    back.setColorAt(1, t.window);
    p.fillRect(rect(), back);
    p.setPen(QPen(QColor(255, 255, 255, 15), 1.6, Qt::SolidLine, Qt::RoundCap));
    for (int y = int(HEAD) + 14; y < height(); y += 22) {
        for (int x = 14; x < width(); x += 22) {
            p.drawPoint(x, y);
        }
    }
    QFont f = font();
    f.setWeight(QFont::DemiBold);
    p.setFont(f);
    p.setPen(t.text);
    Favor::fitText(p, QRectF(12, 0, width() - 90, HEAD), Qt::AlignLeft | Qt::AlignVCenter, i18nc("panel", "Nodes"));
    const bool anyOn = std::any_of(nodes.cbegin(), nodes.cend(), [](const Item &i) { return i.on; });
    for (int i = 0; i < 2; ++i) {
        const QRectF r = button(i);
        const double warm = glide(i, m_button == i ? 1 : 0, 0.04);
        p.setPen(Qt::NoPen);
        QColor c = t.hover;
        c.setAlphaF(float(warm));
        p.setBrush(c);
        p.drawRoundedRect(r, 6, 6);
        p.setPen(QPen(Favor::mix(t.text, t.textDim, warm), 1.8, Qt::SolidLine, Qt::RoundCap));
        const QPointF m = r.center();
        if (i == 0) {
            p.drawLine(m - QPointF(5, 0), m + QPointF(5, 0));
            p.drawLine(m - QPointF(0, 5), m + QPointF(0, 5));
        } else { // the switch of everything
            p.setPen(QPen(n && !anyOn ? t.accent : Favor::mix(t.text, t.textDim, warm), 1.8, Qt::SolidLine, Qt::RoundCap));
            p.drawArc(QRectF(m.x() - 5.5, m.y() - 5, 11, 11), 120 * 16, 300 * 16);
            p.drawLine(m - QPointF(0, 6.5), m - QPointF(0, 0.5));
        }
    }
    if (n == 0) {
        p.setFont(Favor::smallFont());
        p.setPen(t.textFaint);
        const QRectF r(20, HEAD, width() - 40, height() - HEAD);
        p.drawText(r, Qt::AlignCenter | Qt::TextWordWrap,
                   g->clip() < 0 ? i18nc("color nodes", "Move the playhead to a clip to grade it")
                                 : i18nc("color nodes", "Move a wheel or a curve: the first node appears by itself"));
        return;
    }
    // Places, on their way
    const auto key = [&](int i, int what) { return quint64(quintptr(nodes.at(i).effect.get())) * 16 + 8 + what; };
    QList<QRectF> at;
    for (int i = 0; i < n; ++i) {
        const QRectF to = where(i, n);
        const bool mine = m_dragging && i == m_press;
        if (mine) {
            hold(key(i, 0), to.x() + m_by.x());
            hold(key(i, 1), to.y() + m_by.y());
        }
        const double x = glide(key(i, 0), to.x() + (mine ? m_by.x() : 0), 0.06), y = glide(key(i, 1), to.y() + (mine ? m_by.y() : 0), 0.06);
        at << QRectF(x, y, to.width(), to.height());
    }
    // Wires, and the light that runs in them after a change
    const auto port = [&](int i, bool out) { return QPointF(out ? at.at(i).right() : at.at(i).left(), at.at(i).top() + (at.at(i).height() - 20 * m_zoom) / 2); };
    QPainterPath wires;
    const QPointF in(14, port(0, false).y()), out(width() - 14, port(n - 1, true).y());
    QPointF from = in;
    for (int i = 0; i <= n; ++i) {
        const QPointF to = i < n ? port(i, false) : out;
        wires.moveTo(from);
        if (to.x() >= from.x() - 2) {
            const double k = qMax(14.0, (to.x() - from.x()) / 2);
            wires.cubicTo(from + QPointF(k, 0), to - QPointF(k, 0), to);
        } else { // down to the next row
            const double y = (from.y() + to.y()) / 2, r = 16;
            wires.cubicTo(from + QPointF(r * 1.6, 0), QPointF(from.x() + r * 1.6, y), QPointF(from.x(), y));
            wires.lineTo(to.x(), y);
            wires.cubicTo(QPointF(to.x() - r * 1.6, y), to - QPointF(r * 1.6, 0), to);
        }
        if (i < n) {
            from = port(i, true);
        }
    }
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(QColor(0, 0, 0, 90), 4));
    p.drawPath(wires);
    p.setPen(QPen(t.borderStrong, 2));
    p.drawPath(wires);
    if (m_pulse > 0.01 && t.animations) {
        m_flow += seconds() * 190;
        m_pulse = qMax(0.0, m_pulse - seconds() / 1.3);
        QColor c = t.accent;
        for (const auto &[w, a] : {std::pair{7.0, 0.18}, {2.4, 0.95}}) {
            c.setAlphaF(float(a * qMin(1.0, m_pulse * 2)));
            QPen pen(c, w, Qt::CustomDashLine, Qt::RoundCap);
            pen.setDashPattern({22 / w, 60 / w});
            pen.setDashOffset(-m_flow / w);
            p.setPen(pen);
            p.drawPath(wires);
        }
        goOn();
    }
    for (const QPointF &q : {in, out}) {
        p.setPen(QPen(t.accent, 2));
        p.setBrush(t.window);
        p.drawEllipse(q, 5, 5);
    }
    for (int i = 0; i < n; ++i) {
        const Item &item = nodes.at(i);
        const double born = glideFrom(key(i, 2), Favor::tokens().animations ? 0 : 1, 1, 0.06);
        const double cur = glide(key(i, 3), i == g->current() ? 1 : 0, 0.05), warm = glide(key(i, 4), i == m_hover ? 1 : 0, 0.04), on = glide(key(i, 5), item.on ? 1 : 0, 0.05);
        QRectF r = at.at(i);
        const double k = 0.7 + 0.3 * born + (m_dragging && i == m_press ? 0.05 : 0);
        p.save();
        p.setOpacity(born * (0.45 + 0.55 * on));
        p.translate(r.center());
        p.scale(k, k);
        p.translate(-r.center());
        if (cur > 0.01) {
            glow(p, r, 8, t.accent, cur);
        }
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(0, 0, 0, 90));
        p.drawRoundedRect(r.translated(0, 3), 8, 8);
        p.setBrush(Favor::mix(t.hover, t.raised, warm));
        p.drawRoundedRect(r, 8, 8);
        const double foot = 20 * m_zoom;
        picture(p, m_pictures.value(item.effect.get()), r.adjusted(3, 3, -3, -foot), 6);
        if (on < 0.99) {
            p.setPen(QPen(QColor(255, 255, 255, int(150 * (1 - on))), 1.6, Qt::SolidLine, Qt::RoundCap));
            p.drawLine(r.topLeft() + QPointF(8, 8), QPointF(r.right() - 8, r.bottom() - foot - 5));
        }
        QFont small = Favor::digitsFont(-1);
        small.setPointSizeF(small.pointSizeF() * qBound(0.85, m_zoom, 1.25));
        p.setFont(small);
        p.setPen(Favor::mix(t.accent, t.textDim, cur));
        const QString number = QStringLiteral("%1").arg(i + 1, 2, 10, QLatin1Char('0'));
        const double wide = p.fontMetrics().horizontalAdvance(number) + 7;
        p.drawText(QRectF(r.left() + 7, r.bottom() - foot, wide, foot), Qt::AlignLeft | Qt::AlignVCenter, number);
        // What the node does: wheels, curves, a key, a window
        const auto &v = item.node;
        auto wheels = v;
        for (auto &c : wheels.curve) {
            c.clear();
        }
        const bool curves = std::any_of(std::begin(v.curve), std::end(v.curve), [](const auto &c) { return !c.empty(); });
        const bool does[4] = {!wheels.colourless(), curves, v.key, v.shape != 0};
        double x = r.right() - 8;
        p.setBrush(Qt::NoBrush);
        for (int s = 3; s >= 0; --s) {
            if (!does[s]) {
                continue;
            }
            const QPointF m(x - 5, r.bottom() - foot / 2);
            p.setPen(QPen(Favor::mix(t.accent, t.textDim, 0.75), 1.4, Qt::SolidLine, Qt::RoundCap));
            if (s == 0) {
                p.drawEllipse(m, 4, 4);
                p.drawPoint(m);
            } else if (s == 1) {
                QPainterPath c(m + QPointF(-4.5, 4));
                c.cubicTo(m + QPointF(1, 4), m + QPointF(-1, -4), m + QPointF(4.5, -4));
                p.drawPath(c);
            } else if (s == 2) {
                p.drawLine(m + QPointF(-4, 4), m + QPointF(1.5, -1.5));
                p.drawEllipse(m + QPointF(3, -3), 1.8, 1.8);
            } else {
                p.drawRect(QRectF(m.x() - 4, m.y() - 3.5, 8, 7));
            }
            x -= 14;
        }
        // A node without a name of its own is called by its table.
        const QString called = !item.name.isEmpty() || v.lut.empty() ? item.name : QFileInfo(QString::fromStdString(v.lut)).completeBaseName();
        if (!called.isEmpty()) {
            p.setFont(Favor::smallFont());
            p.setPen(t.text);
            Favor::fitText(p, QRectF(r.left() + 7 + wide, r.bottom() - foot, x - r.left() - 9 - wide, foot), Qt::AlignLeft | Qt::AlignVCenter, called);
        }
        p.setPen(QPen(Favor::mix(t.accent, t.borderStrong, qMax(cur, warm * 0.35)), 1 + cur));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(r, 8, 8);
        for (bool side : {false, true}) {
            p.setPen(QPen(t.window, 1.5));
            p.setBrush(Favor::mix(t.accent, t.textDim, cur));
            p.drawEllipse(port(i, side), 4, 4);
        }
        p.restore();
    }
}

// --- Clips ----------------------------------------------------------------------------------------

KeyLane::KeyLane(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    connect(GradeStack::self(), &GradeStack::changed, this, [this]() { update(); });
    connect(GradeStack::self(), &GradeStack::clipChanged, this, [this]() {
        m_told.clear();
        update();
    });
    connect(GradeStack::self(), &GradeStack::lost, this, [this](const QString &why) {
        m_told = why;
        QTimer::singleShot(5000, this, [this]() {
            m_told.clear();
            update();
        });
        update();
    });
    auto *watch = new QTimer(this); // the playhead
    connect(watch, &QTimer::timeout, this, [this, was = -1]() mutable {
        const int now = pCore->getMonitorPosition();
        if (isVisible() && now != was) {
            was = now;
            update();
        }
    });
    watch->start(40);
}

QRectF KeyLane::place(Part part) const
{
    const double y = (height() - 24) / 2.0;
    switch (part) {
    case Before:
        return {8, y, 22, 24};
    case Key:
        return {30, y, 26, 24};
    case After:
        return {56, y, 22, 24};
    case Lane:
        return {90, y, width() - 90.0 - 104, 24};
    case Back:
        return {width() - 94.0, y, 28, 24};
    case Stop:
        return {width() - 66.0, y, 28, 24};
    case Ahead:
        return {width() - 38.0, y, 28, 24};
    default:
        return {};
    }
}

KeyLane::Part KeyLane::at(const QPointF &p) const
{
    for (Part part : {Before, Key, After, Back, Stop, Ahead, Lane}) {
        if (place(part).contains(p)) {
            return part;
        }
    }
    return None;
}

bool KeyLane::can(Part part) const
{
    const auto *g = GradeStack::self();
    if (g->clip() < 0) {
        return false;
    }
    const auto &keys = g->film().keys;
    switch (part) {
    case Before:
        return !keys.empty() && keys.front().first < g->frame();
    case After:
        return !keys.empty() && keys.back().first > g->frame();
    case Back:
    case Ahead:
        return !g->tracking() && g->node().shape != GradeStack::Node::None;
    case Stop:
        return g->tracking();
    default:
        return true;
    }
}

double KeyLane::xOf(double frame) const
{
    const auto [in, out] = GradeStack::self()->range();
    const QRectF r = place(Lane).adjusted(8, 0, -8, 0);
    return r.left() + r.width() * (frame - in) / qMax(1, out - in);
}

int KeyLane::frameAt(double x) const
{
    const auto [in, out] = GradeStack::self()->range();
    const QRectF r = place(Lane).adjusted(8, 0, -8, 0);
    return qBound(in, in + qRound((x - r.left()) / qMax(1.0, r.width()) * (out - in)), out);
}

int KeyLane::keyAt(const QPointF &p) const
{
    int best = -1;
    double near = 8;
    if (place(Lane).contains(p)) {
        for (const auto &[f, n] : GradeStack::self()->film().keys) {
            const double d = qAbs(xOf(f) - p.x());
            if (d < near) {
                near = d;
                best = f;
            }
        }
    }
    return best;
}

bool KeyLane::event(QEvent *e)
{
    if (e->type() == QEvent::ToolTip) {
        const auto *h = static_cast<QHelpEvent *>(e);
        const Part part = at(h->pos());
        const auto *g = GradeStack::self();
        QString tip;
        switch (part) {
        case Before:
            tip = i18n("Go to Previous Keyframe");
            break;
        case After:
            tip = i18n("Go to Next Keyframe");
            break;
        case Key:
            tip = g->film().keyAt(g->frame()) ? i18n("Remove Keyframe") : i18n("Add Keyframe");
            break;
        case Back:
            tip = i18nc("the window of a color node follows what it holds", "Track Backwards");
            break;
        case Stop:
            tip = i18nc("the window of a color node follows what it holds", "Stop Tracking");
            break;
        case Ahead:
            tip = i18nc("the window of a color node follows what it holds", "Track Forwards");
            break;
        default:
            break;
        }
        if ((part == Back || part == Ahead) && g->node().shape == GradeStack::Node::None) {
            tip += QStringLiteral("\n") + i18n("First put a window on what is to be followed");
        }
        QToolTip::showText(h->globalPos(), tip, this, place(part).toRect());
        return true;
    }
    return Living::event(e);
}

void KeyLane::mousePressEvent(QMouseEvent *e)
{
    if (e->button() != Qt::LeftButton) {
        return;
    }
    auto *g = GradeStack::self();
    m_at = e->position();
    m_press = at(m_at);
    if (!can(m_press)) {
        m_press = None;
    }
    switch (m_press) {
    case Before:
        g->seekKey(-1);
        break;
    case After:
        g->seekKey(1);
        break;
    case Key:
        g->toggleKey();
        break;
    case Back:
        g->track(-1);
        break;
    case Ahead:
        g->track(1);
        break;
    case Stop:
        g->stopTracking();
        break;
    case Lane:
        m_key = m_to = keyAt(m_at);
        if (m_key < 0) {
            g->seek(frameAt(m_at.x()));
        }
        break;
    default:
        break;
    }
    update();
}

void KeyLane::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    m_hover = at(m_at);
    if (m_press == Lane) {
        if (m_key >= 0) {
            m_to = frameAt(m_at.x());
        } else {
            GradeStack::self()->seek(frameAt(m_at.x()));
        }
    }
    setCursor(m_press == Lane ? (m_key >= 0 ? Qt::SizeHorCursor : Qt::ArrowCursor)
              : m_hover == Lane ? (keyAt(m_at) >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor)
              : m_hover != None && can(m_hover) ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void KeyLane::mouseReleaseEvent(QMouseEvent *)
{
    auto *g = GradeStack::self();
    if (m_press == Lane && m_key >= 0) {
        if (m_to == m_key) {
            g->seek(m_key); // a click on it
        } else {
            g->moveKey(m_key, m_to);
        }
    }
    m_press = None;
    m_key = m_to = -1;
    update();
}

void KeyLane::leaveEvent(QEvent *)
{
    m_hover = None;
    m_at = {-1, -1};
    update();
}

void KeyLane::contextMenuEvent(QContextMenuEvent *e)
{
    auto *g = GradeStack::self();
    QMenu menu(this);
    menu.addAction(i18n("Remove All Keyframes"), this, [g]() { g->clearKeys(); })->setEnabled(!g->film().keys.empty());
    menu.addAction(i18nc("the window of a color node follows what it holds", "Clear Tracking"), this, [g]() { g->clearTrack(); })->setEnabled(!g->film().track.empty() && !g->tracking());
    menu.exec(e->globalPos());
}

void KeyLane::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.fillRect(rect(), t.window);
    auto *g = GradeStack::self();
    const auto &film = g->film();
    const bool here = film.keyAt(g->frame());
    const QColor gold(0xFBBF24), green(0x34D399);

    const QRectF lane = place(Lane).adjusted(0, 4, 0, -4);
    p.setPen(QPen(t.border, 1));
    p.setBrush(t.panel);
    p.drawRoundedRect(lane, 6, 6);
    const auto [in, out] = g->range();
    if (g->clip() >= 0) {
        p.save();
        QPainterPath shape;
        shape.addRoundedRect(lane.adjusted(1, 1, -1, -1), 5, 5);
        p.setClipPath(shape);
        const double mid = lane.center().y();
        if (!film.track.empty()) { // where the window follows: a green way, with the height it goes through
            const double a = xOf(qMax(in, film.from)), b = xOf(qMin(out, film.from + int(film.track.size()) - 1));
            QColor band = green;
            band.setAlphaF(0.16f);
            p.fillRect(QRectF(a, lane.top(), b - a, lane.height()), band);
            float low = 0, high = 0;
            for (const auto &s : film.track) {
                low = qMin(low, qMin(s.x, s.y));
                high = qMax(high, qMax(s.x, s.y));
            }
            const double k = (lane.height() - 6) / qMax(1.f, high - low);
            for (int axis = 0; axis < 2; ++axis) {
                QPainterPath line;
                const int step = qMax(1, int(film.track.size() / qMax(1.0, b - a)));
                for (size_t i = 0; i < film.track.size(); i += step) {
                    const float v = axis ? film.track[i].y : film.track[i].x;
                    const QPointF q(xOf(film.from + int(i)), lane.bottom() - 3 - (v - low) * k);
                    i ? line.lineTo(q) : line.moveTo(q);
                }
                QColor c = green;
                c.setAlphaF(axis ? 0.45f : 0.9f);
                p.setPen(QPen(c, 1.2));
                p.setBrush(Qt::NoBrush);
                p.drawPath(line);
            }
        }
        if (film.keys.size() > 1) {
            p.setPen(QPen(Favor::mix(gold, t.panel, 0.45), 1.5));
            p.drawLine(QPointF(xOf(film.keys.front().first), mid), QPointF(xOf(film.keys.back().first), mid));
        }
        p.restore();
        // The playhead
        const double x = xOf(pCore->getMonitorPosition() >= 0 ? g->frame() : in);
        QColor red(0xF87171);
        for (int i = 3; i > 0; --i) {
            red.setAlphaF(0.12f);
            p.setPen(QPen(red, 1.5 + i * 2));
            p.drawLine(QPointF(x, lane.top() + 1), QPointF(x, lane.bottom() - 1));
        }
        p.setPen(QPen(QColor(0xF87171), 1.5));
        p.drawLine(QPointF(x, lane.top() - 2), QPointF(x, lane.bottom() + 2));
        const int under = m_press == Lane ? m_key : keyAt(m_at);
        for (const auto &[f, n] : film.keys) {
            const quint64 key = 1000 + quint64(f) * 4;
            const double born = glideFrom(key, 0, 1, 0.05), warm = glide(key + 1, f == under || f == g->frame() ? 1 : 0, 0.04);
            const QPointF c(f == m_key ? xOf(m_to) : xOf(f), mid);
            p.save();
            p.translate(c);
            p.rotate(45);
            const double s = (4.2 + 1.3 * warm) * born;
            if (warm > 0.01) {
                QColor light = gold;
                light.setAlphaF(float(0.25 * warm));
                p.setPen(Qt::NoPen);
                p.setBrush(light);
                p.drawRoundedRect(QRectF(-s - 3, -s - 3, 2 * s + 6, 2 * s + 6), 3, 3);
            }
            p.setPen(QPen(t.window, 1));
            p.setBrush(Favor::mix(gold, QColor(0xE2E5EC), 0.35 + 0.65 * warm));
            p.drawRoundedRect(QRectF(-s, -s, 2 * s, 2 * s), 1.4, 1.4);
            p.restore();
        }
    }
    if (g->tracking()) {
        m_run += seconds();
        goOn();
    }
    for (Part part : {Before, Key, After, Back, Stop, Ahead}) {
        const bool ready = can(part);
        const quint64 key = 10 + part * 4;
        const double warm = glide(key, ready && m_hover == part ? 1 : 0, 0.04), seen = glide(key + 1, ready ? 1 : 0.35, 0.06), down = glide(key + 2, m_press == part ? 1 : 0, 0.03);
        const double lit = glide(key + 3, part == Key && here ? 1 : 0, 0.05);
        const QRectF r = place(part);
        const QPointF c = r.center();
        p.save();
        p.setOpacity(seen);
        if (warm > 0.01) {
            QColor back = t.hover;
            back.setAlphaF(float(warm));
            p.setPen(Qt::NoPen);
            p.setBrush(back);
            p.drawRoundedRect(r.adjusted(1, 1, -1, -1), 6, 6);
        }
        p.translate(c);
        p.scale(1 - 0.12 * down, 1 - 0.12 * down);
        const QColor ink = Favor::mix(t.text, t.textDim, warm);
        p.setPen(QPen(ink, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.setBrush(Qt::NoBrush);
        if (part == Before || part == After) {
            const double s = part == Before ? 1 : -1;
            p.drawPolyline(QPolygonF({{2 * s, -4}, {-2 * s, 0}, {2 * s, 4}}));
        } else if (part == Key) {
            p.rotate(45);
            const QRectF d(-4.8, -4.8, 9.6, 9.6);
            for (int i = 1; i <= 3 && lit > 0.01; ++i) {
                QColor light = gold;
                light.setAlphaF(float(0.16 * lit / i));
                p.setPen(QPen(light, 3 * i));
                p.drawRoundedRect(d, 1.6, 1.6);
            }
            p.setPen(QPen(Favor::mix(gold, ink, lit), 1.6));
            QColor fill = gold;
            fill.setAlphaF(float(lit));
            p.setBrush(fill);
            p.drawRoundedRect(d, 1.6, 1.6);
        } else if (part == Stop) {
            const double beat = g->tracking() ? 0.5 + 0.5 * std::sin(m_run * 6) : 0;
            p.setPen(Qt::NoPen);
            p.setBrush(Favor::mix(QColor(0xF87171), ink, g->tracking() ? 0.6 + 0.4 * beat : 0));
            p.drawRoundedRect(QRectF(-4.2, -4.2, 8.4, 8.4), 1.5, 1.5);
        } else {
            // Sights with an arrow the way they go.
            const double s = part == Back ? -1 : 1;
            const QPointF o(-3 * s, 0);
            p.setPen(QPen(Favor::mix(green, ink, warm), 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p.drawEllipse(o, 4.6, 4.6);
            p.drawPoint(o);
            p.drawPolyline(QPolygonF({{5.5 * s, -3.5}, {9 * s, 0}, {5.5 * s, 3.5}}));
        }
        p.restore();
    }
    const double told = glide(5, m_told.isEmpty() ? 0 : 1, 0.08);
    if (told > 0.01 && !m_told.isEmpty()) {
        p.setOpacity(told);
        p.setPen(Qt::NoPen);
        p.setBrush(Favor::mix(gold, t.panel, 0.18));
        p.drawRoundedRect(lane.adjusted(1, 1, -1, -1), 5, 5);
        p.setPen(gold);
        p.setFont(Favor::smallFont());
        Favor::fitText(p, lane.adjusted(8, 0, -8, 0), Qt::AlignCenter, m_told);
    }
}

ClipStrip::ClipStrip(QWidget *parent)
    : Living(parent)
    , m_lane(new KeyLane(this))
{
    setMouseTracking(true);
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (isVisible()) {
            read();
        }
    });
    m_watch.start(300);
    connect(GradeStack::self(), &GradeStack::changed, this, [this]() { read(); });
    connect(GradeStack::self(), &GradeStack::clipChanged, this, [this]() { update(); });
}

void ClipStrip::read()
{
    TimelineWidget *w = pCore->window() ? pCore->window()->getCurrentTimeline() : nullptr;
    const auto m = w ? w->model() : nullptr;
    if (!m) {
        return;
    }
    QList<Clip> now;
    int number = 0;
    for (int i = 0; i < m->getTracksCount(); ++i) {
        const int track = m->getTrackIndexFromPosition(i);
        if (m->isAudioTrack(track)) {
            continue;
        }
        ++number;
        for (int id : m->getItemsInRange(track, 0)) {
            if (m->isClip(id)) {
                Clip c;
                c.id = id;
                c.position = m->getClipPosition(id);
                c.frame = m->getClipIn(id) + m->getClipPlaytime(id) / 2;
                c.track = QStringLiteral("V%1").arg(number);
                c.bin = m->getClipBinId(id);
                c.grade = GradeStack::gradeOf(id);
                if (const auto b = pCore->projectItemModel()->getClipByBinID(c.bin)) {
                    c.name = b->clipName();
                }
                now << c;
            }
        }
    }
    std::stable_sort(now.begin(), now.end(), [](const Clip &a, const Clip &b) { return a.position < b.position; });
    if (now != m_clips) {
        m_clips = now;
        update();
    }
}

QImage ClipStrip::picture(const Clip &c)
{
    const QString key = c.bin + QLatin1Char('#') + QString::number(c.frame), graded = key + c.grade.join(QLatin1Char('|'));
    if (const auto it = m_graded.constFind(graded); it != m_graded.cend()) {
        return *it;
    }
    if (const auto it = m_plain.constFind(key); it != m_plain.cend()) {
        QList<GradeStack::Node> nodes;
        for (const QString &g : c.grade) {
            nodes << favor::grade::read(g.toStdString());
        }
        if (m_graded.size() > 400) {
            m_graded.clear();
        }
        return *m_graded.insert(graded, GradeStack::graded(*it, nodes));
    }
    if (!m_asked.contains(key)) {
        m_asked.insert(key);
        Favor::clipPicture(c.bin, c.frame, this, [this, key](const QImage &i) {
            if (!i.isNull()) {
                m_plain.insert(key, i.scaled(200, 200, Qt::KeepAspectRatio, Qt::SmoothTransformation));
                update();
            }
        });
    }
    return {};
}

double ClipStrip::step() const
{
    return qMax(60.0, (tall() - 34.0) * 16 / 9 + 10);
}

void ClipStrip::resizeEvent(QResizeEvent *)
{
    m_lane->setGeometry(0, height() - 30, width(), 30);
}

int ClipStrip::clipAt(const QPointF &p) const
{
    const int i = int(std::floor((p.x() - 10 + m_scroll) / step()));
    return i >= 0 && i < m_clips.size() ? i : -1;
}

void ClipStrip::mousePressEvent(QMouseEvent *e)
{
    const int i = clipAt(e->position());
    if (i < 0) {
        return;
    }
    TimelineWidget *w = pCore->window()->getCurrentTimeline();
    const Clip c = m_clips.at(i);
    if (GradeStack::self()->clip() != c.id && w->model()->isClip(c.id)) {
        // The place where this clip is seen: its middle, unless the playhead is in it.
        const int at = pCore->getMonitorPosition(), end = c.position + w->model()->getClipPlaytime(c.id);
        w->model()->requestClearSelection();
        w->model()->requestAddToSelection(c.id, true);
        if (at < c.position || at >= end) {
            w->controller()->setPosition(c.position);
        }
    }
    update();
}

void ClipStrip::mouseMoveEvent(QMouseEvent *e)
{
    m_hover = clipAt(e->position());
    setCursor(m_hover >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    setToolTip(m_hover >= 0 ? m_clips.at(m_hover).name : QString());
    update();
}

void ClipStrip::wheelEvent(QWheelEvent *e)
{
    const int d = e->angleDelta().x() ? e->angleDelta().x() : e->angleDelta().y();
    m_scroll = qBound(0.0, m_scroll - d, qMax(0.0, m_clips.size() * step() + 20 - width()));
    update();
}

void ClipStrip::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void ClipStrip::contextMenuEvent(QContextMenuEvent *e)
{
    const int i = clipAt(e->pos());
    auto *g = GradeStack::self();
    if (i < 0) {
        return;
    }
    const QStringList grade = m_clips.at(i).grade;
    QMenu menu(this);
    // As in Resolve: the grade of the clip under the pointer goes to the clip being worked on.
    menu.addAction(i18nc("color page", "Apply Grade of This Clip"), this, [g, grade]() { g->apply(grade, true); })
        ->setEnabled(!grade.isEmpty() && m_clips.at(i).id != g->clip());
    menu.exec(e->globalPos());
}

void ClipStrip::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.fillRect(rect(), t.window);
    const int current = GradeStack::self()->clip();
    int at = -1;
    for (int i = 0; i < m_clips.size(); ++i) {
        if (m_clips.at(i).id == current) {
            at = i;
        }
    }
    const double w = step(), most = qMax(0.0, m_clips.size() * w + 20 - width());
    if (at >= 0 && current != m_shown) { // the current clip comes into sight
        m_scroll = at * w < m_scroll ? at * w : (at + 1) * w + 20 > m_scroll + width() ? (at + 1) * w + 20 - width() : m_scroll;
    }
    m_shown = current;
    m_scroll = qBound(0.0, m_scroll, most);
    const double scroll = glide(1, m_scroll, 0.07);
    if (at >= 0) {
        const double x = 10 + glide(2, at * w, 0.06) - scroll;
        QRadialGradient light(QPointF(x + (w - 10) / 2, tall()), w * 0.8);
        QColor c = t.accent;
        c.setAlphaF(0.28f);
        light.setColorAt(0, c);
        c.setAlphaF(0);
        light.setColorAt(1, c);
        p.fillRect(rect(), light);
    }
    for (int i = 0; i < m_clips.size(); ++i) {
        const Clip &c = m_clips.at(i);
        QRectF r(10 + i * w - scroll, 18, w - 10, tall() - 34);
        if (r.right() < 0 || r.left() > width()) {
            continue;
        }
        const quint64 key = 16 + quint64(c.id) * 8;
        const double cur = glide(key, c.id == current ? 1 : 0, 0.05), warm = glide(key + 1, i == m_hover ? 1 : 0, 0.04);
        const QImage shown = picture(c);
        const double seen = glideFrom(key + 2, 0, shown.isNull() ? 0 : 1, 0.1);
        p.setFont(Favor::digitsFont(-1.5));
        // The number of a graded clip shines in all colours.
        if (!c.grade.isEmpty()) {
            QLinearGradient all(QPointF(r.left(), 0), QPointF(r.left() + 22, 0));
            all.setStops({{0, QColor(0xFB7185)}, {0.35, QColor(0xFBBF24)}, {0.65, QColor(0x34D399)}, {1, QColor(0x60A5FA)}});
            p.setPen(Qt::NoPen);
            p.setBrush(all);
            p.drawRoundedRect(QRectF(r.left(), 14.5, 20, 2), 1, 1);
        }
        p.setPen(Favor::mix(t.accent, t.textDim, cur));
        p.drawText(QRectF(r.left(), 0, 24, 15), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("%1").arg(i + 1, 2, 10, QLatin1Char('0')));
        p.setPen(t.textFaint);
        p.drawText(QRectF(r.left() + 24, 0, r.width() - 24, 15), Qt::AlignRight | Qt::AlignVCenter,
                   (w > 100 ? pCore->timecode().getTimecodeFromFrames(c.position) + QStringLiteral("  ") : QString()) + c.track);
        const double k = 1.5 * warm;
        const QRectF b = r.adjusted(-k, -k, k, k);
        if (cur > 0.01) {
            glow(p, b, 5, t.accent, cur);
        }
        p.setPen(Qt::NoPen);
        p.setBrush(t.panel);
        p.drawRoundedRect(b, 5, 5);
        p.save();
        p.setOpacity(seen);
        ::picture(p, shown, b, 5);
        p.restore();
        p.setPen(QPen(Favor::mix(t.accent, t.border, qMax(cur, warm * 0.4)), 1 + cur));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(b, 5, 5);
        p.setFont(Favor::smallFont());
        p.setPen(Favor::mix(t.text, t.textFaint, qMax(cur, warm)));
        p.drawText(QRectF(r.left(), r.bottom() + 1, r.width(), 15), Qt::AlignCenter, p.fontMetrics().elidedText(c.name, Qt::ElideMiddle, int(r.width())));
    }
}

// --- Looks and stills -----------------------------------------------------------------------------

static QString stillsFolder()
{
    return QStandardPaths::writableLocation(QStandardPaths::AppDataLocation) + QStringLiteral("/stills");
}

Gallery::Gallery(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    setAcceptDrops(true);
    const auto look = [this](const QString &name, const char *grade) { m_cards[0] << Card{name, {QString::fromLatin1(grade)}, {}, {}}; };
    look(i18nc("color look", "Cinema"), "lift:-0.02|0.005|0.035 gain:1.08|1.01|0.9 contrast:1.18 sat:52 boost:12");
    look(i18nc("color look", "Warm Evening"), "gain:1.12|1.01|0.84 gamma:1.05|1|0.95 temp:14 contrast:1.08 sat:56 highlights:-12");
    look(i18nc("color look", "Cold Night"), "gamma:0.86|0.94|1.1 gain:0.86|0.96|1.1 temp:-18 contrast:1.15 sat:42 shadows:-10");
    look(i18nc("color look", "Faded Film"), "lift:0.075|0.07|0.085 gain:0.97|0.95|0.9 contrast:0.92 sat:40 cm:0/0.03;0.25/0.24;0.75/0.78;1/0.96");
    look(i18nc("color look", "Vivid"), "contrast:1.12 sat:60 boost:35 detail:22");
    look(i18nc("color look", "Silver"), "sat:16 contrast:1.32 detail:30 highlights:8");
    look(i18nc("color look", "Black and White"), "sat:0 contrast:1.2 detail:18 cm:0/0;0.25/0.22;0.75/0.8;1/1");
    look(i18nc("color look", "Rose"), "lift:0.03|0|0.025 gain:1.06|0.97|1.01 tint:12 sat:50 contrast:0.98 highlights:6");
    look(i18nc("color look", "Forest"), "lift:-0.01|0.015|0 gamma:0.96|1.04|0.96 temp:4 sat:52 contrast:1.1 hh:0.12/0.5;0.2/0.6;0.45/0.5 hs:0.1/0.5;0.28/0.66;0.45/0.5");
    look(i18nc("color look", "Neon"), "lift:0.02|-0.02|0.07 gain:1.08|0.92|1.14 sat:64 boost:20 contrast:1.22");
    look(i18nc("color look", "Old Photo"), "sat:14 temp:42 lift:0.05|0.035|0.01 contrast:1.02 cm:0/0.04;0.5/0.5;1/0.93");
    look(i18nc("color look", "Clean Skin"), "gamma:1.04|1.02|1 detail:-28 hs:0.02/0.46;0.07/0.44;0.14/0.5;0.95/0.5 highlights:-8 boost:10");
    load();
    connect(GradeStack::self(), &GradeStack::pictureChanged, this, [this]() { picturesOfLooks(); });
}

/// Tables of colours (.cube) the person has taken here.
static QString tablesFolder()
{
    return QStandardPaths::writableLocation(QStandardPaths::AppDataLocation) + QStringLiteral("/luts");
}

void Gallery::take(const QStringList &files)
{
    QDir().mkpath(tablesFolder());
    QStringList bad;
    int good = 0;
    for (const QString &from : files) {
        const QFileInfo i(from);
        if (i.suffix().compare(QLatin1String("cube"), Qt::CaseInsensitive) || !favor::grade::Cube::load(from.toStdString())) {
            bad << i.fileName();
            continue;
        }
        QString to = tablesFolder() + QLatin1Char('/') + i.completeBaseName() + QStringLiteral(".cube");
        const auto same = [&]() {
            QFile a(from), b(to);
            return a.open(QIODevice::ReadOnly) && b.open(QIODevice::ReadOnly) && a.readAll() == b.readAll();
        };
        // Another table of the same name stays: films use it.
        for (int n = 2; QFile::exists(to) && !same(); ++n) {
            to = tablesFolder() + QLatin1Char('/') + i.completeBaseName() + QStringLiteral(" %1.cube").arg(n);
        }
        good += QFile::exists(to) || QFile::copy(from, to);
    }
    if (!bad.isEmpty()) {
        pCore->displayMessage(i18nc("color gallery", "Not a color table: %1", bad.join(QStringLiteral(", "))), ErrorMessage);
    }
    load();
    if (good) {
        show(1);
    }
}

void Gallery::askTables()
{
    take(QFileDialog::getOpenFileNames(this, i18nc("color gallery", "Add LUT Files"), QStandardPaths::writableLocation(QStandardPaths::DownloadLocation),
                                       i18nc("color gallery", "Color tables") + QStringLiteral(" (*.cube *.CUBE)")));
}

void Gallery::show(int tab)
{
    m_tab = tab;
    m_scroll = 0;
    m_hover = -1;
    for (int k = 0; k < 400; ++k) {
        forget(200 + k * 4 + 1); // the cards come up one after another
    }
    picturesOfLooks();
    update();
}

void Gallery::dragEnterEvent(QDragEnterEvent *e)
{
    const auto urls = e->mimeData()->urls();
    if (std::any_of(urls.begin(), urls.end(), [](const QUrl &u) { return u.isLocalFile() && u.path().endsWith(QLatin1String(".cube"), Qt::CaseInsensitive); })) {
        m_over = true;
        e->acceptProposedAction();
        update();
    }
}

void Gallery::dragLeaveEvent(QDragLeaveEvent *)
{
    m_over = false;
    update();
}

void Gallery::dropEvent(QDropEvent *e)
{
    QStringList files;
    for (const QUrl &u : e->mimeData()->urls()) {
        if (u.isLocalFile()) {
            files << u.toLocalFile();
        }
    }
    m_over = false;
    e->acceptProposedAction();
    take(files);
}

void Gallery::load()
{
    m_cards[1].clear();
    m_source[1] = 0;
    for (const QFileInfo &i : QDir(tablesFolder()).entryInfoList({QStringLiteral("*.cube")}, QDir::Files, QDir::Name | QDir::IgnoreCase)) {
        favor::grade::Node n;
        n.lut = i.filePath().toStdString();
        m_cards[1] << Card{i.completeBaseName(), {QString::fromStdString(favor::grade::write(n))}, i.filePath(), {}};
    }
    m_cards[2].clear();
    QDir d(stillsFolder());
    for (const QFileInfo &i : d.entryInfoList({QStringLiteral("*.grade")}, QDir::Files, QDir::Name | QDir::Reversed)) {
        QFile f(i.filePath());
        if (!f.open(QIODevice::ReadOnly)) {
            continue;
        }
        QStringList lines = QString::fromUtf8(f.readAll()).split(QLatin1Char('\n'));
        const QString name = lines.takeFirst();
        lines.removeAll(QString());
        const QString picture = i.path() + QLatin1Char('/') + i.completeBaseName() + QStringLiteral(".png");
        m_cards[2] << Card{name, lines, i.path() + QLatin1Char('/') + i.completeBaseName(), QImage(picture)};
    }
}

/// The picture of the monitor and the nodes of the clip are kept for this and other films.
void Gallery::grab()
{
    auto *g = GradeStack::self();
    if (g->clip() < 0 || g->shown().isNull()) {
        return;
    }
    QDir().mkpath(stillsFolder());
    const QDateTime now = QDateTime::currentDateTime();
    const QString base = stillsFolder() + QLatin1Char('/') + now.toString(QStringLiteral("yyyyMMdd-HHmmss-zzz"));
    QFile f(base + QStringLiteral(".grade"));
    if (!f.open(QIODevice::WriteOnly)) {
        return;
    }
    QStringList grade;
    for (const auto &n : g->nodes()) {
        if (n.on && !n.text.isEmpty()) {
            grade << n.text;
        }
    }
    f.write((now.toString(QStringLiteral("dd.MM HH:mm")) + QLatin1Char('\n') + grade.join(QLatin1Char('\n')) + QLatin1Char('\n')).toUtf8());
    f.close();
    g->shown().scaled(320, 320, Qt::KeepAspectRatio, Qt::SmoothTransformation).save(base + QStringLiteral(".png"));
    m_tab = 2;
    m_scroll = 0;
    load();
    forget(100);
    glideFrom(100, 1, 0);
    hold(100, 1); // the flash of a camera
    update();
}

void Gallery::picturesOfLooks()
{
    const QImage &s = GradeStack::self()->source();
    if (!isVisible() || m_tab > 1 || s.isNull() || s.cacheKey() == m_source[m_tab]) {
        return;
    }
    m_source[m_tab] = s.cacheKey();
    const QImage small = s.scaled(150, 150, Qt::KeepAspectRatio, Qt::SmoothTransformation);
    for (Card &c : m_cards[m_tab]) {
        c.picture = GradeStack::graded(small, {favor::grade::read(c.grade.first().toStdString())});
    }
    update();
}

QRectF Gallery::tabRect(int i) const
{
    const double w = (width() - 48.0) / TABS;
    return {8 + i * w, 0, w, 32};
}

QRectF Gallery::grabRect() const
{
    return {width() - 34.0, 4, 26, 24};
}

QRectF Gallery::cardRect(int i) const
{
    const int columns = qMax(1, (width() - 8) / 118);
    const double w = (width() - 8.0) / columns, h = w * 9 / 16 + 18;
    return {8 + (i % columns) * w, 40 + (i / columns) * h - m_scroll, w - 8, h - 8};
}

double Gallery::full() const
{
    const int n = int(m_cards[m_tab].size());
    return n ? cardRect(n - 1).bottom() + m_scroll + 8 : 0;
}

int Gallery::cardAt(const QPointF &p) const
{
    for (int i = 0; p.y() > 36 && i < m_cards[m_tab].size(); ++i) {
        if (cardRect(i).contains(p)) {
            return i;
        }
    }
    return -1;
}

void Gallery::mousePressEvent(QMouseEvent *e)
{
    if (e->button() != Qt::LeftButton) {
        return;
    }
    if (grabRect().contains(e->position())) {
        m_tab == 1 ? askTables() : grab();
        return;
    }
    for (int i = 0; i < TABS; ++i) {
        if (tabRect(i).contains(e->position()) && i != m_tab) {
            show(i);
        }
    }
}

void Gallery::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    m_hover = cardAt(m_at);
    setCursor(m_hover >= 0 || m_at.y() < 32 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    setToolTip(grabRect().contains(m_at) ? (m_tab == 1 ? i18nc("color gallery", "Add LUT Files") : i18nc("color gallery", "Keep this picture and its grade"))
               : m_hover >= 0           ? i18nc("color gallery", "Double click applies the grade")
                                        : QString());
    update();
}

void Gallery::mouseDoubleClickEvent(QMouseEvent *e)
{
    const int i = cardAt(e->position());
    if (i < 0) {
        return;
    }
    use(cards().at(i));
    hold(200 + i * 4 + 2, 1);
    update();
}

void Gallery::use(const Card &c)
{
    if (m_tab == 1) { // as in Resolve: the table goes into the current node, in place of the one it had
        auto *g = GradeStack::self();
        const std::string path = c.file.toStdString();
        if (g->nodes().isEmpty()) {
            favor::grade::Node n;
            n.lut = path;
            g->add(n, c.name);
        } else {
            g->change([&](GradeStack::Node &n) { n.lut = path; });
        }
    } else if (m_tab == 0) { // a look is one more node with its name
        auto *g = GradeStack::self();
        if (g->nodes().isEmpty() || g->node() != GradeStack::Node()) {
            g->add(favor::grade::read(c.grade.first().toStdString()), c.name);
        } else {
            g->change([&](GradeStack::Node &n) { n = favor::grade::read(c.grade.first().toStdString()); });
            g->rename(g->current(), c.name);
        }
    } else {
        GradeStack::self()->apply(c.grade, true);
    }
}

void Gallery::wheelEvent(QWheelEvent *e)
{
    m_scroll = qBound(0.0, m_scroll - e->angleDelta().y() / 2.0, qMax(0.0, full() - height()));
    update();
}

void Gallery::leaveEvent(QEvent *)
{
    m_hover = -1;
    m_at = {-1, -1};
    update();
}

void Gallery::contextMenuEvent(QContextMenuEvent *e)
{
    const int i = cardAt(e->pos());
    if (i < 0) {
        return;
    }
    const Card c = cards().at(i);
    QMenu menu(this);
    menu.addAction(i18nc("color gallery", "Apply Grade"), this, [c]() { GradeStack::self()->apply(c.grade, true); })->setEnabled(!c.grade.isEmpty());
    menu.addAction(i18nc("color gallery", "Add to the Nodes"), this, [c]() { GradeStack::self()->apply(c.grade, false); })->setEnabled(!c.grade.isEmpty());
    if (m_tab == 1) {
        menu.addSeparator();
        menu.addAction(i18nc("color gallery", "Show in Folder"), this, [c]() { KIO::highlightInFileManager({QUrl::fromLocalFile(c.file)}); });
    } else if (!c.file.isEmpty()) {
        menu.addSeparator();
        menu.addAction(i18nc("color gallery", "Delete Still"), this, [this, c]() {
            QFile::remove(c.file + QStringLiteral(".grade"));
            QFile::remove(c.file + QStringLiteral(".png"));
            load();
            update();
        });
    }
    menu.exec(e->globalPos());
}

void Gallery::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    picturesOfLooks();
    const QString tabs[TABS] = {i18nc("color gallery", "Looks"), i18nc("color gallery, files with tables of colors", "LUT"), i18nc("color gallery", "Stills")};
    QFont f = font();
    for (int i = 0; i < TABS; ++i) {
        const double on = glide(i, i == m_tab ? 1 : 0, 0.05);
        f.setWeight(i == m_tab ? QFont::DemiBold : QFont::Medium);
        p.setFont(f);
        p.setPen(Favor::mix(t.text, t.textDim, on));
        Favor::fitText(p, tabRect(i).adjusted(4, 0, -4, 0), Qt::AlignCenter, tabs[i]);
    }
    const double x = glide(10, tabRect(m_tab).center().x(), 0.05);
    p.setPen(QPen(t.border, 1));
    p.drawLine(QPointF(8, 32.5), QPointF(width() - 8, 32.5));
    p.setPen(Qt::NoPen);
    p.setBrush(t.accent);
    p.drawRoundedRect(QRectF(x - 18, 31, 36, 2.5), 1.2, 1.2);
    // A camera, or a plus for files
    const QRectF g = grabRect();
    const double warm = glide(4, g.contains(m_at) ? 1 : 0, 0.04);
    p.setBrush(Favor::mix(t.hover, t.panel, warm));
    p.drawRoundedRect(g, 6, 6);
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(Favor::mix(t.text, t.textDim, warm), 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    const QPointF m = g.center();
    const double plus = glide(11, m_tab == 1 ? 1 : 0, 0.06);
    p.save();
    p.setOpacity(plus);
    p.translate(m);
    p.rotate(90 * (1 - plus));
    p.drawLine(QPointF(-6, 0), QPointF(6, 0));
    p.drawLine(QPointF(0, -6), QPointF(0, 6));
    p.restore();
    p.setOpacity(1 - plus);
    p.drawRoundedRect(QRectF(m.x() - 8, m.y() - 4.5, 16, 11), 2.5, 2.5);
    p.drawEllipse(m + QPointF(0, 1), 3, 3);
    p.drawPolyline(QPolygonF({m + QPointF(-3, -4.5), m + QPointF(-1.8, -6.8), m + QPointF(1.8, -6.8), m + QPointF(3, -4.5)}));
    p.setOpacity(1);

    p.setClipRect(QRectF(0, 34, width(), height() - 34));
    const double goal = m_scroll, scroll = glide(5, goal, 0.06);
    p.translate(0, goal - scroll);
    if (cards().isEmpty()) {
        p.setFont(Favor::smallFont());
        p.setPen(t.textFaint);
        p.drawText(QRectF(16, 40, width() - 32, height() - 50), Qt::AlignCenter | Qt::TextWordWrap,
                   m_tab == 1 ? i18nc("color gallery", "Drop .cube files here or press the plus above") : i18nc("color gallery", "The camera above keeps a picture together with its grade"));
    }
    for (int i = 0; i < cards().size(); ++i) {
        const Card &c = cards().at(i);
        const QRectF cell = cardRect(i);
        if (cell.bottom() < 0 || cell.top() > height() + 40) {
            continue;
        }
        const quint64 key = 200 + quint64(i) * 4;
        const double near = glide(key, i == m_hover ? 1 : 0, 0.05), born = glideFrom(key + 1, -0.12 * qMin(i, 12), 1, 0.09), taken = glideFrom(key + 2, 0, 0, 0.16);
        const double seen = qBound(0.0, born, 1.0);
        QRectF r = cell.adjusted(0, 0, 0, -14);
        r.translate(0, (1 - seen) * 14 - 2 * near);
        p.save();
        p.setOpacity(seen);
        if (taken > 0.01) {
            glow(p, r, 6, t.accent, taken * 1.6);
        }
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(0, 0, 0, int(60 + 60 * near)));
        p.drawRoundedRect(r.translated(0, 2 + 2 * near), 6, 6);
        ::picture(p, c.picture, r, 6);
        p.setPen(QPen(Favor::mix(t.accent, t.border, qMax(near, taken)), 1 + near * 0.6));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(r, 6, 6);
        p.setFont(Favor::smallFont());
        p.setPen(Favor::mix(t.text, t.textDim, near));
        Favor::fitText(p, QRectF(cell.left(), cell.bottom() - 13, cell.width(), 15), Qt::AlignCenter, c.name);
        p.restore();
    }
    p.resetTransform();
    const double over = glide(12, m_over ? 1 : 0, 0.05);
    if (over > 0.01) {
        QColor c = t.accent;
        c.setAlphaF(float(0.16 * over));
        p.setClipping(false);
        p.setPen(QPen(Favor::mix(t.accent, t.panel, over), 2));
        p.setBrush(c);
        p.drawRoundedRect(QRectF(rect()).adjusted(4, 36, -4, -4), 9, 9);
    }
    const double flash = glideFrom(100, 0, 0, 0.12);
    if (flash > 0.01) {
        p.setClipping(false);
        p.fillRect(rect(), QColor(255, 255, 255, int(110 * flash)));
    }
}
