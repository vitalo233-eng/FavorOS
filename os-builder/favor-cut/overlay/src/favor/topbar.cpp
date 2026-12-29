// SPDX-License-Identifier: GPL-3.0-or-later
#include "topbar.h"
#include "favortheme.h"

#include <QHBoxLayout>
#include <QLabel>
#include <QPainter>
#include <QPainterPath>
#include <QTimer>
#include <QToolButton>
#include <kddockwidgets/core/DockWidget.h>

static void drawIcon(QPainter &p, const QString &id, const QColor &c)
{
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(QPen(c, 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    if (id == QLatin1String("media")) {
        p.drawRoundedRect(QRectF(3, 7.5, 14, 12), 2.5, 2.5);
        p.drawPolyline(QPolygonF({{7, 4.5}, {18.5, 4.5}, {21, 7}, {21, 15.5}}));
        p.drawPolyline(QPolygonF({{5, 17.5}, {8.7, 13}, {11.2, 15.8}, {13, 14}, {15.5, 17}}));
    } else if (id == QLatin1String("effects")) {
        QPainterPath s;
        s.moveTo(12, 3);
        s.quadTo(12.8, 10.2, 20, 11);
        s.quadTo(12.8, 11.8, 12, 19);
        s.quadTo(11.2, 11.8, 4, 11);
        s.quadTo(11.2, 10.2, 12, 3);
        p.drawPath(s);
        p.drawLine(QPointF(19, 16.5), QPointF(19, 20.5));
        p.drawLine(QPointF(17, 18.5), QPointF(21, 18.5));
    } else if (id == QLatin1String("transitions")) {
        p.drawRoundedRect(QRectF(3, 6, 11, 12), 2, 2);
        p.drawRoundedRect(QRectF(10, 6, 11, 12), 2, 2);
        p.drawLine(QPointF(10.5, 17), QPointF(13.5, 7));
    } else if (id == QLatin1String("titles")) {
        p.drawPolyline(QPolygonF({{5, 8}, {5, 5}, {19, 5}, {19, 8}}));
        p.drawLine(QPointF(12, 5), QPointF(12, 19));
        p.drawLine(QPointF(9.5, 19), QPointF(14.5, 19));
    } else if (id == QLatin1String("subtitles")) {
        p.drawRoundedRect(QRectF(3, 5, 18, 14), 2.5, 2.5);
        p.drawLine(QPointF(6.5, 12.2), QPointF(10.5, 12.2));
        p.drawLine(QPointF(13.5, 12.2), QPointF(17.5, 12.2));
        p.drawLine(QPointF(6.5, 15.4), QPointF(14.5, 15.4));
    } else if (id == QLatin1String("mixer")) {
        for (int i = 0; i < 3; ++i) {
            const double x = 5 + i * 7, y = i == 1 ? 8 : 15;
            p.drawLine(QPointF(x, 4), QPointF(x, y - 2.4));
            p.drawLine(QPointF(x, y + 2.4), QPointF(x, 20));
            p.drawEllipse(QPointF(x, y), 2.4, 2.4);
        }
    } else if (id == QLatin1String("scopes")) {
        p.drawRoundedRect(QRectF(3, 4.5, 18, 15), 2.5, 2.5);
        QPainterPath s(QPointF(6, 15));
        s.cubicTo(9, 3, 11, 20, 14, 11);
        s.cubicTo(15, 8, 16.5, 8.5, 18, 11);
        p.drawPath(s);
    } else if (id == QLatin1String("inspector")) {
        for (int i = 0; i < 3; ++i) {
            const double y = 6 + i * 6, x = i == 1 ? 15 : 9;
            p.drawLine(QPointF(3.5, y), QPointF(x - 2.2, y));
            p.drawLine(QPointF(x + 2.2, y), QPointF(20.5, y));
            p.drawEllipse(QPointF(x, y), 2.2, 2.2);
        }
    } else {
        p.drawPolyline(QPolygonF({{7.5, 8}, {12, 3.5}, {16.5, 8}}));
        p.drawLine(QPointF(12, 3.5), QPointF(12, 15));
        p.drawPolyline(QPolygonF({{4, 14}, {4, 20}, {20, 20}, {20, 14}}));
    }
}

/// Tells when a panel came to the front of its tabs or went behind.
class ShowWatch : public QObject
{
public:
    ShowWatch(QObject *parent, std::function<void()> f)
        : QObject(parent)
        , m_f(std::move(f))
    {
    }
    bool eventFilter(QObject *, QEvent *e) override
    {
        if (e->type() == QEvent::Show || e->type() == QEvent::Hide) {
            m_f();
        }
        return false;
    }

private:
    std::function<void()> m_f;
};

static QIcon icon(const QString &id)
{
    const auto &t = Favor::tokens();
    QIcon out;
    for (double scale : {1.0, 2.0, 3.0}) {
        for (auto [state, color] : {std::pair{QIcon::Off, t.textDim}, std::pair{QIcon::On, Favor::mix(t.accent, QColor(Qt::white), 0.75)}}) {
            QPixmap px(QSize(18, 18) * scale);
            px.fill(Qt::transparent);
            px.setDevicePixelRatio(scale);
            QPainter p(&px);
            p.scale(18 / 24.0, 18 / 24.0);
            drawIcon(p, id, color);
            p.end();
            out.addPixmap(px, QIcon::Normal, state);
        }
    }
    return out;
}

TopBar::TopBar(QWidget *parent)
    : QWidget(parent)
    , m_left(new QWidget(this))
    , m_right(new QWidget(this))
    , m_project(new QLabel(this))
{
    setFixedHeight(40);
    for (QWidget *w : {m_left, m_right}) {
        auto *l = new QHBoxLayout(w);
        l->setContentsMargins(6, 4, 6, 4);
        l->setSpacing(2);
    }
    QFont f = font();
    f.setPointSizeF(10.5);
    f.setWeight(QFont::DemiBold);
    m_project->setFont(f);
    m_project->setAlignment(Qt::AlignCenter);
}

void TopBar::addPanel(const QString &id, const QString &name, KDDockWidgets::QtWidgets::DockWidget *dock, bool right)
{
    if (!dock) {
        return;
    }
    auto *b = new QToolButton(right ? m_right : m_left);
    b->setIcon(icon(id));
    b->setIconSize({18, 18});
    b->setText(name);
    b->setToolButtonStyle(Qt::ToolButtonTextBesideIcon);
    b->setCheckable(true);
    b->setProperty("favorFlat", true);
    b->setMinimumHeight(30);
    b->setFocusPolicy(Qt::NoFocus);
    (right ? m_right : m_left)->layout()->addWidget(b);
    const auto sync = [b, dock]() { QTimer::singleShot(0, b, [b, dock]() { b->setChecked(dock->isVisible()); }); };
    connect(dock, &KDDockWidgets::QtWidgets::DockWidget::isOpenChanged, b, sync);
    connect(dock, &KDDockWidgets::QtWidgets::DockWidget::isCurrentTabChanged, b, sync);
    dock->installEventFilter(new ShowWatch(b, sync));
    connect(b, &QToolButton::clicked, this, [dock, sync]() {
        if (dock->isVisible()) {
            dock->close();
        } else {
            dock->open();
            dock->setAsCurrentTab();
        }
        sync();
    });
    sync();
}

QToolButton *TopBar::addExport(const QString &name)
{
    auto *b = new QToolButton(m_right);
    b->setText(name);
    b->setObjectName(QStringLiteral("favorExport"));
    b->setProperty("favorPrimary", true);
    b->setFocusPolicy(Qt::NoFocus);
    b->setMinimumSize(92, 30);
    m_right->layout()->addWidget(b);
    return b;
}

void TopBar::setProject(const QString &name, bool modified)
{
    m_project->setText(modified ? name + QStringLiteral("  •") : name);
    resizeEvent(nullptr);
}

void TopBar::resizeEvent(QResizeEvent *)
{
    const int l = m_left->sizeHint().width(), r = m_right->sizeHint().width();
    m_left->setGeometry(0, 0, l, height());
    m_right->setGeometry(width() - r, 0, r, height());
    // In the middle of the window, not of what is left between the buttons.
    const int side = qMax(l, r) + 8;
    m_project->setGeometry(side, 0, qMax(0, width() - 2 * side), height());
}

void TopBar::paintEvent(QPaintEvent *)
{
    QPainter p(this);
    p.fillRect(rect(), Favor::tokens().window);
}
