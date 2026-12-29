// SPDX-License-Identifier: GPL-3.0-or-later
#include "corner.h"
#include "core.h"
#include "dialogs/splash.hpp"
#include "kdenlivesettings.h"
#include "mainwindow.h"
#include "project/projectmanager.h"

#include <KActionCollection>
#include <KConfigGroup>
#include <KLocalizedString>
#include <KSharedConfig>
#include <QDesktopServices>
#include <QHelpEvent>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QPointer>
#include <QToolTip>
#include <config-kdenlive.h>

void Favor::openStart(MainWindow *w)
{
    static QPointer<Splash> open;
    if (open) {
        QMetaObject::invokeMethod(open->root(), "requestActivate");
        return;
    }
    QMap<int, QString> films;
    const auto entries = KConfigGroup(KSharedConfig::openConfig(), QStringLiteral("Recent Files")).entryMap();
    for (auto i = entries.cbegin(); i != entries.cend(); ++i) {
        if (i.key().startsWith(QLatin1String("File"))) {
            films.insert(100 - i.key().mid(4).toInt(), i.value());
        }
    }
    QStringList ids = KdenliveSettings::recentProfiles(), names = KdenliveSettings::recentProfileNames();
    if (ids.isEmpty()) {
        ids = QStringList{KdenliveSettings::default_profile().isEmpty() ? QStringLiteral("atsc_1080p_25") : KdenliveSettings::default_profile()};
        names = ids;
    }
    open = new Splash(QString(KDENLIVE_VERSION), films.values(), ids, names, true, false, false, false, w);
    Splash *s = open;
    // Whatever is chosen, the window goes first and the film that is open asks to be saved by itself.
    const auto then = [s, w](const std::function<void()> &f) {
        s->hideSplash();
        s->deleteLater();
        QTimer::singleShot(0, w, f);
    };
    ProjectManager *films_ = pCore->projectManager();
    QObject::connect(s, &Splash::openFile, w, [then, films_](const QString &file) { then([films_, file]() { films_->openFile(QUrl::fromLocalFile(file)); }); });
    QObject::connect(s, &Splash::openOtherFile, w, [then, films_]() { then([films_]() { films_->slotOpenFile(); }); });
    QObject::connect(s, &Splash::openBlank, w, [then, films_]() { then([films_]() { films_->newFile(false); }); });
    QObject::connect(s, &Splash::openTemplate, w, [then, films_](const QString &file) {
        then([films_, file]() { file.isEmpty() ? films_->newFile(true) : films_->newFile(file, false); });
    });
    QObject::connect(s, &Splash::firstStart, w, [then](const QString &size, const QString &fps, bool lines, int video, int audio) {
        then([=]() { pCore->startFromGuessedProfile(size, fps, lines, video, audio); });
    });
    QObject::connect(s, &Splash::openLink, w, [](const QString &url) { QDesktopServices::openUrl(QUrl(url)); });
    QObject::connect(s, &Splash::closeApp, w, [then]() { then([]() {}); }); // only the window: the film stays open
}

Corner::Corner(MainWindow *w, QWidget *parent)
    : Living(parent)
    , m_window(w)
{
    setFixedSize(sizeHint());
    setMouseTracking(true);
}

int Corner::at(const QPointF &p) const
{
    return place(0).contains(p) ? 0 : place(1).contains(p) ? 1 : -1;
}

void Corner::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    for (int i = 0; i < 2; ++i) {
        const double up = glide(1 + i, m_hover == i ? 1 : 0, 0.05), down = glide(4 + i, m_down == i ? 1 : 0, 0.03);
        const QRectF r = place(i);
        p.setPen(Qt::NoPen);
        QColor back = t.hover;
        back.setAlphaF(float(up));
        p.setBrush(back);
        p.drawRoundedRect(r, 9, 9);
        p.save();
        p.translate(r.center());
        p.scale(1 + 0.08 * up - 0.12 * down, 1 + 0.08 * up - 0.12 * down);
        p.setPen(QPen(Favor::mix(t.accent, t.textDim, up), 1.7, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.setBrush(Qt::NoBrush);
        if (i == 0) {
            QPainterPath house;
            house.moveTo(-9, 0);
            house.lineTo(0, -8.5);
            house.lineTo(9, 0);
            p.drawPath(house);
            p.drawPolyline(QPolygonF({{-6.5, -1.5}, {-6.5, 8}, {6.5, 8}, {6.5, -1.5}}));
            // The door opens under the pointer.
            QColor warm = t.accent;
            warm.setAlphaF(float(0.75 * up));
            p.setBrush(warm);
            p.drawRect(QRectF(-2.2, 2.2, 4.4, 5.8));
        } else {
            p.rotate(60 * up);
            QPainterPath wheel;
            for (int k = 0; k <= 64; ++k) {
                const double a = 2 * M_PI * k / 64, far = 7.4 + 1.6 * std::tanh(3.2 * std::cos(8 * a));
                const QPointF at(far * std::cos(a), far * std::sin(a));
                k ? wheel.lineTo(at) : wheel.moveTo(at);
            }
            wheel.closeSubpath();
            p.drawPath(wheel);
            p.drawEllipse(QPointF(), 2.9, 2.9);
        }
        p.restore();
    }
}

void Corner::mousePressEvent(QMouseEvent *e)
{
    m_down = e->button() == Qt::LeftButton ? at(e->position()) : -1;
    update();
}

void Corner::mouseReleaseEvent(QMouseEvent *e)
{
    const int was = m_down;
    m_down = -1;
    update();
    if (was < 0 || at(e->position()) != was) {
        return;
    }
    if (was == 0) {
        Favor::openStart(m_window);
    } else if (QAction *a = m_window->actionCollection()->action(QStringLiteral("project_settings"))) {
        a->trigger();
    }
}

void Corner::mouseMoveEvent(QMouseEvent *e)
{
    m_hover = at(e->position());
    setCursor(m_hover < 0 ? Qt::ArrowCursor : Qt::PointingHandCursor);
    update();
}

void Corner::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

bool Corner::event(QEvent *e)
{
    if (e->type() == QEvent::ToolTip) {
        auto *h = static_cast<QHelpEvent *>(e);
        const int i = at(h->pos());
        QToolTip::showText(h->globalPos(), i < 0 ? QString() : i == 0 ? i18nc("button", "All Projects") : i18n("Project Settings"), this);
        return true;
    }
    return Living::event(e);
}
