// SPDX-License-Identifier: GPL-3.0-or-later
#include "shots.h"
#include "core.h"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "dialogs/settings/kdenlivesettingsdialog.h"
#include "favor/deliver.h"
#include "favor/hardware.h"
#include "favor/inspector.h"
#include "favor/wheels.h"
#include "mainwindow.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "project/projectmanager.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <QIcon>
#include <QPalette>
#include <QApplication>
#include <QDir>
#include <QEventLoop>
#include <QMouseEvent>
#include <QPushButton>
#include <QScrollArea>
#include <QScrollBar>
#include <QTimer>

static void rest(int ms)
{
    QEventLoop l;
    QTimer::singleShot(ms, &l, &QEventLoop::quit);
    l.exec();
}

static int s_upper = -1;

/// What was opened with the program goes onto the tracks, as after a few minutes of work.
static void fillTimeline()
{
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    if (!t || !t->model()) {
        return;
    }
    QStringList clips;
    for (const QString &id : pCore->projectItemModel()->getAllClipIds()) {
        if (pCore->projectItemModel()->getClipByBinID(id)->clipType() != ClipType::Timeline) {
            clips << id;
        }
    }
    QList<int> video;
    for (int i = 0; i < t->model()->getTracksCount(); ++i) {
        const int tid = t->model()->getTrackIndexFromPosition(i);
        if (!t->model()->isAudioTrack(tid)) {
            video << tid;
        }
    }
    if (clips.isEmpty() || video.isEmpty()) {
        return;
    }
    int at = 0, first = -1;
    for (const QString &id : std::as_const(clips)) {
        const QList<int> made = t->controller()->insertClips(video.first(), at, {id}, true, true);
        if (first < 0 && !made.isEmpty()) {
            first = made.first();
        }
        at = t->controller()->duration();
    }
    if (video.size() > 1) {
        s_upper = t->controller()->insertClips(video.at(1), 90, {clips.last()}, true, true).value(0, -1);
    }
    if (first >= 0) {
        t->model()->requestAddToSelection(first, true);
        t->controller()->showAsset(first);
    }
    t->controller()->setPosition(120);
}

/// A press, a move and a release, as from a mouse.
static void drag(QWidget *w, QPointF from, QPointF by)
{
    for (auto [type, at, down] : {std::tuple{QEvent::MouseButtonPress, from, Qt::LeftButton}, {QEvent::MouseMove, from + by, Qt::LeftButton},
                                  {QEvent::MouseButtonRelease, from + by, Qt::NoButton}}) {
        QMouseEvent e(type, at, w->mapToGlobal(at), type == QEvent::MouseMove ? Qt::NoButton : Qt::LeftButton, down, Qt::NoModifier);
        QApplication::sendEvent(w, &e);
    }
}

/// Both neural effects on a clip, and how many frames of it reach the monitor in five seconds.
static void measurePreview(MainWindow *w, Inspector *in, const QString &dir)
{
    if (!qEnvironmentVariableIsSet("FAVOR_CUT_NEURAL")) {
        return;
    }
    TimelineWidget *t = w->getCurrentTimeline();
    Monitor *m = pCore->monitorManager()->projectMonitor();
    const auto play = [&](const char *what) {
        int frames = 0, last = -1, skipped = 0;
        t->controller()->setPosition(100);
        rest(800);
        const auto c = QObject::connect(pCore->monitorManager(), &MonitorManager::frameDisplayed, w, [&](const SharedFrame &f) {
            const int at = f.get_position();
            if (at != last) {
                ++frames;
                skipped += last >= 0 && at > last ? at - last - 1 : 0;
                last = at;
            }
        });
        m->slotPlay();
        rest(1000); // the start
        frames = skipped = 0;
        rest(4000);
        const int shown = frames, lost = skipped;
        if (!shown && qEnvironmentVariableIsSet("FAVOR_CUT_DEBUG")) {
            abort();
        }
        m->slotPlay();
        QObject::disconnect(c);
        qInfo().noquote() << "PREVIEW" << what << shown / 4.0 << "of" << pCore->getCurrentFps() << "frames a second, skipped" << lost;
        rest(1500);
    };
    for (int i = 0; i < qEnvironmentVariableIntValue("FAVOR_CUT_STARTS"); ++i) {
        play("start");
    }
    play("without effects");
    in->toggleSmooth();
    play("smooth motion");
    in->setUpscale(100);
    play("smooth motion, super scale");
    in->toggleSmooth();
    play("super scale");
    if (qgetenv("FAVOR_CUT_NEURAL") == "preview") {
        _exit(0);
    }
    for (QWidget *p = in->parentWidget(); p; p = p->parentWidget()) {
        if (auto *area = qobject_cast<QScrollArea *>(p)) {
            area->verticalScrollBar()->setValue(area->verticalScrollBar()->maximum());
        }
    }
    rest(600);
    w->grab().save(dir + QStringLiteral("/neural.png"));
    QMetaObject::invokeMethod(w, "slotPreferences");
    rest(1500);
    for (QWidget *top : QApplication::topLevelWidgets()) {
        if (auto *d = qobject_cast<KdenliveSettingsDialog *>(top); d && d->isVisible()) {
            d->resize(980, 860);
            d->showHardware();
            rest(6000);
            d->grab().save(dir + QStringLiteral("/hardware.png"));
            for (QPushButton *b : d->findChild<HardwarePage *>()->findChildren<QPushButton *>()) {
                b->click();
            }
            rest(25000);
            d->grab().save(dir + QStringLiteral("/hardware-speed.png"));
            d->close();
        }
    }
    rest(500);
}

void takeShots(const QString &dir, const QSize &size)
{
    QDir().mkpath(dir);
    MainWindow *w = pCore->window();
    w->showNormal();
    w->resize(size);
    rest(2500);
    fillTimeline();
    rest(2500);
    QMetaObject::invokeMethod(pCore->window(), "slotFitZoom");
    rest(500);
    for (const char *page : {"logging", "editing", "effects", "color", "audio", "deliver"}) {
        if (!qstrcmp(page, "deliver")) {
            // The same project, for a check of saving and export.
            pCore->projectManager()->saveFileAs(dir + QStringLiteral("/project.kdenlive"), false);
        }
        Q_EMIT pCore->loadLayoutById(QString::fromLatin1(page), false);
        rest(1500);
        if (auto *wheels = w->findChild<ColorWheels *>(); wheels && wheels->isVisible()) {
            // A hand on the wheels: colder shadows, warmer lights.
            const QPointF size(wheels->width(), wheels->height());
            drag(wheels, {0.17 * size.x(), 0.45 * size.y()}, {45, 42});
            drag(wheels, {0.83 * size.x(), 0.45 * size.y()}, {-60, -38});
            rest(1500);
        }
        const auto save = [&](const QString &name) { w->grab().save(dir + QLatin1Char('/') + name + QStringLiteral(".png")); };
        save(QString::fromLatin1(page));
        if (auto *in = w->findChild<Inspector *>(); in && in->isVisible() && !qstrcmp(page, "editing")) {
            // The upper clip becomes a small picture with round corners, then its sound gets quieter.
            const double right = in->width() - 34, y = 40 + 34;
            TimelineWidget *t = pCore->window()->getCurrentTimeline();
            pCore->monitorManager()->activateMonitor(Kdenlive::ProjectMonitor);
            t->model()->requestClearSelection();
            t->model()->requestAddToSelection(s_upper, true);
            t->controller()->showAsset(s_upper);
            rest(600);
            drag(in, {right - 30, y + 15}, {-90, 0});
            drag(in, {right - 30, y + 45}, {180, 0});
            drag(in, {right - 33, y + 75}, {-12, 0});
            drag(in, {right - 33, y + 120 + 9 + 34 + 135}, {40, 0});
            drag(in, {right - 33, y + 120 + 9 + 34 + 150 + 9 + 34 + 15}, {-16, 0});
            rest(1500);
            save(QStringLiteral("inspector"));
            measurePreview(w, in, dir);
            in->setTab(Inspector::Audio);
            rest(400);
            drag(in, {right - 33, y + 15}, {-30, 0});
            rest(600);
            save(QStringLiteral("inspector-audio"));
            in->setTab(Inspector::Effects);
            rest(600);
            save(QStringLiteral("inspector-effects"));
            in->setTab(Inspector::Video);
        }
    }
    // The film itself, by the button of the page.
    if (auto *page = w->findChild<Deliver *>(); page && page->isVisible()) {
        auto *queue = w->findChild<RenderQueue *>();
        page->start();
        rest(3500);
        w->grab().save(dir + QStringLiteral("/deliver-running.png"));
        for (int i = 0; i < 600 && queue->busy(); ++i) {
            rest(200);
        }
        rest(1500);
        w->grab().save(dir + QStringLiteral("/deliver-done.png"));
        // Every kind of file, by the graphics card and without it.
        if (qEnvironmentVariableIsSet("FAVOR_CUT_FORMATS")) {
            for (const char *format : {"h264", "h265", "av1", "prores", "gif", "sound"}) {
                for (int encoder : {1, 2}) {
                    const QString kind = QString::fromLatin1(format);
                    if (encoder == 1 && !Deliver::gpuCan(kind)) {
                        continue;
                    }
                    page->choose(kind, encoder, true, kind + (encoder == 1 ? QStringLiteral("-card") : QStringLiteral("-processor")));
                    qInfo().noquote() << "EXPORT" << kind << Deliver::preset(kind, encoder == 1);
                    page->start();
                    rest(1000);
                    for (int i = 0; i < 300 && queue->busy(); ++i) {
                        rest(200);
                    }
                }
            }
            page->choose(QStringLiteral("h264"), 0, true, QStringLiteral("h264-small"), 3);
            page->start();
            rest(1000);
            for (int i = 0; i < 300 && queue->busy(); ++i) {
                rest(200);
            }
            rest(1500);
            w->grab().save(dir + QStringLiteral("/deliver-formats.png"));
        }
    }
    _exit(0);
}
