// SPDX-License-Identifier: GPL-3.0-or-later
#include "meters.h"
#include "shots.h"
#include "cards.h"
#include "core.h"
#include "dialogs/splash.hpp"
#include "finder.h"
#include "soundcurve.h"
#include "start.h"
#include "strip.h"
#include "transport.h"
#include <QElapsedTimer>
#include <QQuickWindow>
#include <QTemporaryDir>
#include "profiles/profilemodel.hpp"
#include "effects/effectstack/model/effectstackmodel.hpp"
#include "effects/effectstack/model/effectitemmodel.hpp"
#include "effects/effectsrepository.hpp"
#include "monitor/videowidget.h"
#include "editing.h"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "dialogs/settings/kdenlivesettingsdialog.h"
#include "doc/docundostack.hpp"
#include "doc/kdenlivedoc.h"
#include "favor/deliver.h"
#include "favor/gradetools.h"
#include "favor/hardware.h"
#include "favor/filecard.h"
#include "favor/inspector.h"
#include "favor/nodegraph.h"
#include "favor/titlehandles.h"
#include "favor/corner.h"
#include "favor/titles.h"
#include "timeline2/model/clipmodel.hpp"
#include <kddockwidgets/DockWidget.h>
#include "favor/tools.h"
#include "favor/wheels.h"
#include "mainwindow.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "project/projectmanager.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <KActionCollection>
#include <KLocalizedString>
#include <QMenu>
#include <QIcon>
#include <QPalette>
#include <QApplication>
#include <QDir>
#include <QDomElement>
#include <QFile>
#include <QDragEnterEvent>
#include <QEventLoop>
#include <QMimeData>
#include <QMouseEvent>
#include <QPushButton>
#include <QScrollArea>
#include <QScrollBar>
#include <QVector3D>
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

static void hover(QWidget *w, QPointF at)
{
    QMouseEvent e(QEvent::MouseMove, at, w->mapToGlobal(at), Qt::NoButton, Qt::NoButton, Qt::NoModifier);
    QApplication::sendEvent(w, &e);
}

/// A window follows a balloon whose way is known; keys; the clip is cut at its beginning.
static void follow(MainWindow *w, const std::function<void(const QString &)> &save)
{
    auto *g = GradeStack::self();
    auto *lane = w->findChild<KeyLane *>();
    auto *tools = w->findChild<GradeTools *>();
    const auto t = w->getCurrentTimeline()->model();
    if (!lane || !tools || s_upper < 0) {
        return;
    }
    t->requestItemResize(s_upper, t->getClipPlaytime(s_upper) - 40, false);
    w->getCurrentTimeline()->controller()->setPosition(t->getClipPosition(s_upper) + 60);
    rest(700);
    tools->setTab(2);
    rest(300);
    const auto x = [](int n) { return (300 + 3.2 * (n + 1) + 115) / 1920; }; // ffmpeg counts from one
    const auto y = [](int n) { return (420 + 170 * std::sin((n + 1) / 30.0) + 150) / 1080; };
    qInfo() << "FOLLOW at" << g->frame() << "range" << g->range().first << g->range().second;
    const int from = g->frame();
    g->change([&](GradeStack::Node &n) {
        n.shape = GradeStack::Node::Circle;
        n.x = float(x(from));
        n.y = float(y(from));
        n.w = 0.10f;
        n.h = 0.135f;
        n.soft = 0.02f;
        n.hue = 78;
        n.sat = 75;
    });
    rest(500);
    drag(lane, lane->place(KeyLane::Ahead).center(), {0, 0});
    QElapsedTimer since;
    since.start();
    rest(900);
    save(QStringLiteral("follow-running"));
    while (g->tracking() && since.elapsed() < 40000) {
        rest(50);
    }
    const qint64 ms = since.elapsed();
    drag(lane, {lane->xOf(from), lane->height() / 2.0}, {0, 0});
    rest(200);
    drag(lane, lane->place(KeyLane::Back).center(), {0, 0});
    while (g->tracking() && since.elapsed() < 60000) {
        rest(50);
    }
    double worst = 0;
    for (int f = g->range().first; f <= g->range().second; ++f) {
        const auto n = g->film().at(f);
        worst = qMax(worst, std::hypot((n.x - x(f)) * 1920, (n.y - y(f)) * 1080));
    }
    qInfo() << "FOLLOW frames" << g->film().track.size() << "of" << g->range().second - g->range().first + 1 << "worst" << worst << "px;" << ms << "ms";
    qInfo() << "FOLLOW text" << g->nodes().value(0).text.left(200);
    // Keys: another colour at the end, half of the way in the middle.
    g->seek(from);
    lane->update();
    drag(lane, lane->place(KeyLane::Key).center(), {0, 0});
    g->seek(from + 100);
    g->change([](GradeStack::Node &n) { n.sat = 0; });
    rest(400);
    g->seek(from + 50);
    rest(900);
    save(QStringLiteral("follow"));
    qInfo() << "FOLLOW keys" << g->film().keys.size() << "sat in the middle" << g->node().sat << "undo" << pCore->currentDoc()->commandStack()->index();
    drag(lane, {lane->xOf(from + 100), lane->height() / 2.0}, {lane->xOf(from + 120) - lane->xOf(from + 100), 0});
    qInfo() << "FOLLOW key moved to" << (g->film().keys.empty() ? -1 : g->film().keys.back().first - from);
}

/// Some work on the colour page: wheels, a curve, a look, a key and a window.
/// A title from the gallery, written and moved; all of it taken back and done again.
/// Two clips shown whole, one right after the other: Smooth Cut between them, looked at while it goes.
static void smooth(const std::function<void(const QString &)> &save)
{
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto m = t->model();
    const auto steps = pCore->currentDoc()->commandStack();
    for (int i = 0; i < m->getTracksCount(); ++i) {
        const int tid = m->getTrackIndexFromPosition(i);
        const int first = m->getClipByPosition(tid, 0), second = first < 0 || m->isAudioTrack(tid) ? -1 : m->getClipByPosition(tid, m->getItemPlaytime(first));
        if (second < 0) {
            continue;
        }
        const auto mixed = [m, second]() { return m->data(m->makeClipIndexFromID(second), TimelineModel::MixRole).toInt(); };
        const int cut = m->getItemPosition(second), was = steps->index(), long_ = m->getItemPlaytime(first) + m->getItemPlaytime(second);
        t->controller()->insertNewMix(tid, cut, QStringLiteral("favor_smooth"));
        const auto [from, to] = m->getClipInOut(second);
        const int mix = mixed(), start = m->getItemPosition(second);
        qInfo() << "SMOOTH" << mix << "frames at" << start << "in" << steps->index() - was << "step; whole length" << long_ << "now" << start + m->getItemPlaytime(second) << from << to;
        m->requestMixSelection(second);
        rest(500);
        for (int k = 0; k <= 8; k += 2) {
            pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(start + mix * k / 8);
            rest(k ? 1500 : 6000);
            save(QStringLiteral("smooth-%1").arg(k));
        }
        steps->undo();
        rest(400);
        qInfo() << "SMOOTH undone" << m->getItemPlaytime(first) + m->getItemPlaytime(second) << mixed();
        steps->redo();
        rest(400);
        qInfo() << "SMOOTH again" << mixed();
        break;
    }
}

/// Every effect of the neural folder on the first clip, stopped and while it plays.
static void neural(MainWindow *w, const std::function<void(const QString &)> &save)
{
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto m = t->model();
    int clip = -1;
    for (int i = 0; i < m->getTracksCount() && clip < 0; ++i) {
        const int tid = m->getTrackIndexFromPosition(i);
        clip = m->isAudioTrack(tid) ? -1 : m->getClipByPosition(tid, 0);
    }
    auto *in = w->findChild<Inspector *>();
    if (clip < 0 || !in) {
        return;
    }
    m->requestSetSelection({clip});
    t->controller()->showAsset(clip);
    in->setTab(Inspector::Effects);
    auto *monitor = pCore->getMonitor(Kdenlive::ProjectMonitor);
    monitor->requestSeek(5);
    for (const char *id : {"person", "lens", "skin", "colour", "light", "faces", "fog", "focuscolor", "depth"}) {
        const auto steps = pCore->currentDoc()->commandStack();
        const int was = steps->index();
        t->controller()->addEffectToClip(QStringLiteral("favor_") + QLatin1String(id), clip);
        rest(5000);
        save(QStringLiteral("neural-") + QLatin1String(id));
        monitor->requestSeek(0);
        rest(1500);
        QElapsedTimer time;
        time.start();
        monitor->slotPlay();
        rest(2000);
        const int at = monitor->position();
        monitor->slotPlay();
        qInfo() << "NEURAL" << id << steps->index() - was << "step;" << at << "frames in" << time.elapsed() << "ms";
        rest(500);
        while (steps->index() > was) {
            steps->undo();
        }
        monitor->requestSeek(5);
        rest(300);
    }
}

/// Every way between the first two clips, in the middle.
static void ways(const std::function<void(const QString &)> &save)
{
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto m = t->model();
    const auto steps = pCore->currentDoc()->commandStack();
    for (int i = 0; i < m->getTracksCount(); ++i) {
        const int tid = m->getTrackIndexFromPosition(i);
        const int first = m->getClipByPosition(tid, 0), second = first < 0 || m->isAudioTrack(tid) ? -1 : m->getClipByPosition(tid, m->getItemPlaytime(first));
        if (second < 0) {
            continue;
        }
        for (const char *id : {"personlast", "farfirst", "through", "focus", "whip", "zoom", "turn", "light", "burn", "flash", "signal", "prism"}) {
            const int was = steps->index();
            t->controller()->insertNewMix(tid, m->getItemPosition(second), QStringLiteral("favor_") + QLatin1String(id));
            const int mix = m->data(m->makeClipIndexFromID(second), TimelineModel::MixRole).toInt();
            m->requestMixSelection(second);
            auto *monitor = pCore->getMonitor(Kdenlive::ProjectMonitor);
            monitor->requestSeek(m->getItemPosition(second));
            rest(300);
            QElapsedTimer time;
            time.start();
            monitor->slotPlay();
            rest(900);
            const int ran = monitor->position() - m->getItemPosition(second);
            monitor->slotPlay();
            const auto took = time.elapsed();
            monitor->requestSeek(m->getItemPosition(second) + mix * 45 / 100);
            rest(1700);
            save(QStringLiteral("way-") + QLatin1String(id));
            for (QScrollArea *a : pCore->window()->findChildren<QScrollArea *>()) {
                if (a->isVisible() && a->widget() && a->widget()->width() > a->viewport()->width()) {
                    for (QWidget *w : a->widget()->findChildren<QWidget *>()) {
                        if (w->isVisible() && w->minimumSizeHint().width() > a->viewport()->width() / 2) {
                            qInfo() << "WIDE" << w->metaObject()->className() << w->minimumSizeHint().width() << w->minimumWidth() << "of" << a->viewport()->width();
                        }
                    }
                }
            }
            qInfo() << "WAY" << id << mix << "frames," << steps->index() - was << "step; ran" << ran << "in" << took << "ms";
            while (steps->index() > was) {
                steps->undo();
            }
            rest(200);
        }
        break;
    }
}

/// The frame follows a face that walks through a wide picture.
static void walk(MainWindow *w, const std::function<void(const QString &)> &save)
{
    auto *in = w->findChild<Inspector *>();
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto m = t->model();
    int clip = -1;
    for (int i = 0; i < m->getTracksCount() && clip < 0; ++i) {
        const int tid = m->getTrackIndexFromPosition(i);
        clip = m->isAudioTrack(tid) ? -1 : m->getClipByPosition(tid, 0);
    }
    if (clip < 0 || !in) {
        return;
    }
    m->requestSetSelection({clip});
    t->controller()->showAsset(clip);
    in->setTab(Inspector::Video);
    const auto steps = pCore->currentDoc()->commandStack();
    const int was = steps->index();
    in->follow();
    rest(120);
    save(QStringLiteral("walk-looks"));
    QElapsedTimer time;
    time.start();
    while (steps->index() == was && time.elapsed() < 20000) {
        rest(100);
    }
    qInfo() << "WALK took" << time.elapsed() << "ms";
    const auto keys = m->getClipEffectStackModel(clip)->getBuiltInEffect(QStringLiteral("qtblend"));
    qInfo() << "WALK" << steps->index() - was << "step," << (keys ? keys->getAllParameters().first().second.toString() : QString());
    for (int f : {5, 80, 100, 195}) {
        pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(f);
        rest(900);
        save(QStringLiteral("walk-%1").arg(f));
    }
}

/// A large title over a person, then behind them, and back.
static void behind(MainWindow *w, const std::function<void(const QString &)> &save)
{
    auto *cards = w->findChild<TitleCards *>();
    auto *in = w->findChild<Inspector *>();
    if (!cards || !in) {
        return;
    }
    const auto steps = pCore->currentDoc()->commandStack();
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto m = t->model();
    Favor::titleClip();
    const int at = 20;
    pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(at);
    rest(500);
    QMouseEvent two(QEvent::MouseButtonDblClick, cards->card(0).center(), cards->mapToGlobal(cards->card(0).center()), Qt::LeftButton, Qt::LeftButton, Qt::NoModifier);
    QApplication::sendEvent(cards, &two);
    rest(1200);
    in->setTab(Inspector::Video);
    in->setWords(QStringLiteral("NASA SPACE"));
    rest(600);
    const auto chosen = m->getCurrentSelection();
    const int id = chosen.empty() ? -1 : *chosen.begin();
    drag(in, {in->width() * 0.5, 40 + 34 + 82 + 30 * 4 + 15}, {60, 0});
    pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(at + 60);
    rest(1500);
    save(QStringLiteral("behind-0"));
    const int was = steps->index(), tracks = m->getTracksCount(), clips = m->getClipsCount();
    qInfo() << "BEHIND" << t->controller()->setBehindPeople(id, true) << steps->index() - was << "step," << m->getTracksCount() - tracks << "tracks," << m->getClipsCount() - clips << "clips";
    m->requestSetSelection({id});
    rest(6000);
    save(QStringLiteral("behind-1"));
    for (int c : t->controller()->peopleOver(id)) {
        qInfo() << "BEHIND copy at" << m->getItemPosition(c) << m->getItemPlaytime(c) << "from" << m->getClipInOut(c).first << "; title at" << m->getItemPosition(id) << m->getItemPlaytime(id);
    }
    steps->undo();
    rest(500);
    qInfo() << "BEHIND undone" << m->getTracksCount() - tracks << m->getClipsCount() - clips;
    steps->redo();
    rest(500);
    qInfo() << "BEHIND again" << t->controller()->peopleOver(id).size();
    t->controller()->setBehindPeople(id, false);
    rest(500);
    qInfo() << "BEHIND front" << t->controller()->peopleOver(id).size() << m->getClipsCount() - clips;
}

static void titles(MainWindow *w, const QString &dir, const std::function<void(const QString &)> &save)
{
    auto *cards = w->findChild<TitleCards *>();
    auto *in = w->findChild<Inspector *>();
    if (QCoreApplication::arguments().last().endsWith(QLatin1String("title.kdenlive"))) {
        // Opened again: the text has to be there.
        TimelineWidget *t = pCore->window()->getCurrentTimeline();
        for (int i = 0; i < t->model()->getTracksCount(); ++i) {
            for (int id : t->model()->getItemsInRange(t->model()->getTrackIndexFromPosition(i), 0, -1, false)) {
                if (t->model()->isClip(id) && t->model()->getClipEffectStackModel(id)->hasBuiltInEffect(QStringLiteral("favor_title"))) {
                    t->model()->requestSetSelection({id});
                    t->controller()->showAsset(id);
                    rest(800);
                    qInfo() << "TITLES opened" << t->model()->data(t->model()->makeClipIndexFromID(id), TimelineModel::NameRole).toString() << in->titleText();
                }
            }
        }
        save(QStringLiteral("title-opened"));
        return;
    }
    if (!cards || !in) {
        qInfo() << "TITLES none";
        return;
    }
    const auto steps = pCore->currentDoc()->commandStack();
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    Favor::titleClip();
    const int was = steps->index(), clips = t->model()->getClipsCount();
    pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(150);
    rest(300);
    QMouseEvent two(QEvent::MouseButtonDblClick, cards->card(0).center(), cards->mapToGlobal(cards->card(0).center()), Qt::LeftButton, Qt::LeftButton, Qt::NoModifier);
    QApplication::sendEvent(cards, &two);
    rest(1200);
    qInfo() << "TITLES put" << t->model()->getClipsCount() - clips << "clip in" << steps->index() - was << "step, at" << pCore->getMonitorPosition();
    save(QStringLiteral("title-new"));
    in->setWords(QStringLiteral("Дюны\nПервая серия"));
    rest(900);
    qInfo() << "TITLES" << in->titleText() << "steps" << steps->index() - was;
    // The size, by the hand on its slider; then the whole picture smaller, which has to work after the letters.
    drag(in, {in->width() * 0.5, 40 + 34 + 82 + 30 * 4 + 15}, {25, 0});
    rest(900);
    qInfo() << "TITLES" << in->titleText();
    save(QStringLiteral("title-written"));
    if (auto *h = TitleHandles::get(); h && h->isVisible()) {
        // In the viewer: smaller by a corner, aside, and back almost to the middle, which takes it.
        const auto put = [&](QEvent::Type type, const QPointF &at, Qt::MouseButtons down) {
            QMouseEvent e(type, at, h->mapToGlobal(at), type == QEvent::MouseMove ? Qt::NoButton : Qt::LeftButton, down, Qt::NoModifier);
            QApplication::sendEvent(h, &e);
        };
        const QPointF centre = h->box().center();
        drag(h, h->box().bottomRight(), {-60, -40});
        rest(300);
        drag(h, h->box().center(), {-130, 90});
        rest(1200);
        save(QStringLiteral("title-moved"));
        qInfo() << "TITLES moved" << in->titleText().left(60);
        const QPointF from = h->box().center();
        put(QEvent::MouseButtonPress, from, Qt::LeftButton);
        put(QEvent::MouseMove, centre + QPointF(4, 20), Qt::LeftButton);
        rest(400);
        save(QStringLiteral("title-held"));
        put(QEvent::MouseButtonRelease, centre + QPointF(4, 20), Qt::NoButton);
        qInfo() << "TITLES held" << in->titleText().left(60);
    } else {
        qInfo() << "TITLES without a frame in the viewer";
    }
    pCore->projectManager()->saveFileAs(dir + QStringLiteral("/title.kdenlive"), true);
    while (steps->index() > was) {
        steps->undo();
    }
    rest(500);
    qInfo() << "TITLES undone" << t->model()->getClipsCount() - clips;
    while (steps->canRedo()) {
        steps->redo();
    }
    rest(900);
    qInfo() << "TITLES again" << t->model()->getClipsCount() - clips;
    if (auto *corner = w->findChild<Corner *>()) {
        hover(corner, corner->place(1).center());
        rest(400);
        corner->grab().save(dir + QStringLiteral("/corner.png"));
        drag(corner, corner->place(0).center(), {0, 0});
        rest(2500);
        bool seen = false;
        for (QWindow *one : QGuiApplication::topLevelWindows()) {
            if (auto *q = qobject_cast<QQuickWindow *>(one); q && q->isVisible() && q->width() > 500) {
                q->grabWindow().save(dir + QStringLiteral("/start-again.png"));
                q->close();
                seen = true;
            }
        }
        rest(500);
        qInfo() << "CORNER start" << seen << "film still there" << t->model()->getClipsCount();
    }
    // The gallery itself, larger, with a card that plays.
    QWidget *area = cards->parentWidget()->parentWidget();
    const QSize size = area->size();
    save(QStringLiteral("title-again"));
    for (QWidget *p = area; p; p = p->parentWidget()) {
        if (auto *d = qobject_cast<KDDockWidgets::QtWidgets::DockWidget *>(p)) {
            d->setAsCurrentTab();
        }
    }
    rest(1800);
    save(QStringLiteral("titles-tab"));
    area->resize(460, 1050);
    rest(1500);
    hover(cards, cards->card(1).center());
    rest(500);
    area->grab().save(dir + QStringLiteral("/titles.png"));
    area->resize(size);
}

static void grade(MainWindow *w, const std::function<void(const QString &)> &save)
{
    auto *wheels = w->findChild<ColorWheels *>();
    auto *tools = w->findChild<GradeTools *>();
    auto *g = GradeStack::self();
    if (!wheels || !tools || !wheels->isVisible()) {
        return;
    }
    save(QStringLiteral("color-empty"));
    const QPointF size(wheels->width(), wheels->height());
    drag(wheels, {0.125 * size.x(), 0.48 * size.y()}, {45, 42});
    drag(wheels, {0.625 * size.x(), 0.48 * size.y()}, {-60, -38});
    drag(wheels, {0.5 * size.x(), 34}, {30, 0});
    auto *curves = tools->curves();
    const QRectF c = curves->canvas();
    drag(curves, {c.left() + c.width() * 0.28, c.bottom() - c.height() * 0.28}, {0, 16});
    drag(curves, {c.left() + c.width() * 0.72, c.bottom() - c.height() * 0.72}, {0, -18});
    rest(300);
    g->rename(0, i18nc("color look", "Cinema"));
    g->add();
    curves->setMode(CurvesPalette::HueSat);
    drag(curves, {c.left() + c.width() * 0.05, c.center().y()}, {0, -40});
    rest(150);
    save(QStringLiteral("color-moving"));
    rest(1200);
    save(QStringLiteral("color-hue"));
    g->add();
    tools->setTab(1);
    tools->qualifier()->pick(QColor(0xD98C7E), false);
    g->change([](GradeStack::Node &n) { n.sat = 70; });
    g->highlight(true);
    rest(1500);
    save(QStringLiteral("color-key"));
    g->highlight(false);
    g->add();
    tools->setTab(2);
    g->change([](GradeStack::Node &n) {
        n.shape = GradeStack::Node::Circle;
        n.x = 0.45f, n.y = 0.42f, n.w = 0.3f, n.h = 0.24f, n.turn = -12;
        n.gain[0] = n.gain[1] = n.gain[2] = 1.25f;
    });
    rest(1500);
    save(QStringLiteral("color-window"));
    if (auto *meters = w->findChild<ColorMeters *>()) {
        for (int i = ColorMeters::Waveform; i < ColorMeters::Modes; ++i) {
            meters->setMode(i);
            rest(700);
            save(QStringLiteral("color-meters-%1").arg(i));
        }
        meters->setMode(ColorMeters::Parade);
        const auto a = meters->average();
        qInfo() << "METERS average" << a[0] << a[1] << a[2];
    }
    // A table of colours made here: teal shadows and orange lights; and a file that is not a table.
    if (auto *gallery = w->findChild<Gallery *>()) {
        QTemporaryDir dir;
        const auto put = [&](const QString &name, const std::function<QVector3D(QVector3D)> &f) {
            QFile file(dir.filePath(name));
            if (file.open(QIODevice::WriteOnly)) {
                file.write("TITLE \"check\"\nLUT_3D_SIZE 17\n");
                for (int i = 0; i < 17 * 17 * 17; ++i) {
                    const QVector3D c = f(QVector3D(float(i % 17), float(i / 17 % 17), float(i / 289)) / 16);
                    file.write(QStringLiteral("%1 %2 %3\n").arg(c.x()).arg(c.y()).arg(c.z()).toLatin1());
                }
            }
            return dir.filePath(name);
        };
        const auto split = [](QVector3D c) {
            const float y = 0.21f * c.x() + 0.72f * c.y() + 0.07f * c.z();
            return c * 0.8f + QVector3D(0.02f + 0.24f * y, 0.05f + 0.12f * y, 0.11f - 0.02f * y);
        };
        QFile wrong(dir.filePath(QStringLiteral("Wrong.cube")));
        if (wrong.open(QIODevice::WriteOnly)) {
            wrong.write("LUT_3D_SIZE 17\n0 0 0\n");
            wrong.close();
        }
        gallery->take({put(QStringLiteral("Teal and Orange.cube"), split), put(QStringLiteral("Green Night.cube"), [](QVector3D c) { return QVector3D(c.x() * 0.55f, c.y() * 0.95f, c.z() * 0.7f); }),
                       put(QStringLiteral("Swap.cube"), [](QVector3D c) { return QVector3D(c.z(), c.y(), c.x()); }), wrong.fileName()});
        rest(900);
        g->add();
        gallery->useCard(gallery->count() - 1);
        rest(1200);
        qInfo() << "LUT cards" << gallery->count() << "node" << g->grade().last();
        save(QStringLiteral("color-lut"));
    }
    // Everything back and again: undo must leave a clean clip.
    const QStringList full = g->grade();
    const auto undo = pCore->currentDoc()->commandStack();
    const int steps = undo->index();
    int back = 0;
    for (; !g->grade().isEmpty() && undo->canUndo(); ++back) {
        undo->undo();
        rest(200);
    }
    undo->setIndex(steps);
    rest(400);
    qInfo().noquote() << "GRADE undone in" << back << "steps, the same after redo:" << (g->grade() == full) << full.join(QStringLiteral(" | "));
    tools->setTab(0);
    curves->setMode(CurvesPalette::Custom);
    g->select(0);
    rest(1500);
}

/// What lies on the tracks, in one line.
static QString lying()
{
    const auto m = pCore->window()->getCurrentTimeline()->model();
    QStringList all;
    for (int i = m->getTracksCount() - 1; i >= 0; --i) {
        const int track = m->getTrackIndexFromPosition(i);
        QMap<int, QString> clips;
        for (int id : m->getItemsInRange(track, 0, -1, false)) {
            clips.insert(m->getClipPosition(id), QStringLiteral("%1+%2").arg(m->getClipPosition(id)).arg(m->getClipPlaytime(id)));
        }
        all << (m->isAudioTrack(track) ? QStringLiteral("a[") : QStringLiteral("v[")) + QStringList(clips.values()).join(QLatin1Char(' ')) + QLatin1Char(']');
    }
    return all.join(QLatin1Char(' '));
}

/// The ways of putting a clip on the timeline, each taken back; then the choice of them over the monitor.
template<typename F> static void edits(const F &save)
{
    QString clip;
    for (const QString &id : pCore->projectItemModel()->getAllClipIds()) {
        if (pCore->projectItemModel()->getClipByBinID(id)->clipType() != ClipType::Timeline) {
            clip = id;
        }
    }
    const QString before = lying();
    qInfo().noquote() << "EDIT before " << before;
    const std::pair<const char *, Favor::Edit> ways[] = {{"insert", Favor::Edit::Insert}, {"overwrite", Favor::Edit::Overwrite}, {"replace", Favor::Edit::Replace}, {"on top", Favor::Edit::OnTop}, {"append", Favor::Edit::Append}};
    for (const auto &[name, how] : ways) {
        pCore->window()->getCurrentTimeline()->controller()->setPosition(100);
        rest(200);
        const bool done = Favor::edit(how, {clip + QStringLiteral("/10/59")});
        const QString after = lying();
        pCore->currentDoc()->commandStack()->undo();
        rest(100);
        qInfo().noquote() << "EDIT" << name << done << after << (lying() == before ? "undone" : "NOT UNDONE");
    }
    auto *monitor = pCore->monitorManager()->projectMonitor()->findChild<VideoWidget *>();
    QMimeData data;
    data.setData(QStringLiteral("text/producerslist"), clip.toUtf8());
    QDragEnterEvent enter(QPoint(50, 50), Qt::CopyAction, &data, Qt::LeftButton, Qt::NoModifier);
    QApplication::sendEvent(monitor, &enter);
    if (auto *over = monitor->findChild<EditOverlay *>()) {
        rest(700);
        QDragMoveEvent move(QPoint(over->width() - 50, over->height() / 2), Qt::CopyAction, &data, Qt::LeftButton, Qt::NoModifier);
        static_cast<QObject *>(over)->event(&move);
        rest(500);
        save(QStringLiteral("edit-choice"));
        QDragLeaveEvent gone;
        QApplication::sendEvent(over, &gone);
        rest(500);
        qInfo() << "EDIT choice closed" << !over->isVisible();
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

/// What every effect sets on its filter, for the tool that makes the pictures of the cards.
static void dumpEffects(const QString &file)
{
    TimelineWidget *t = pCore->window()->getCurrentTimeline();
    const auto stack = t->model()->getClipEffectStackModel(s_upper);
    QFile was(file);
    QSet<QString> known; // one that stopped the program last time is not tried again
    if (was.open(QIODevice::ReadOnly)) {
        for (const QByteArray &line : was.readAll().split('\n')) {
            known.insert(QString::fromUtf8(line.split('\t').value(1)));
        }
        was.close();
    }
    QFile f(file);
    f.open(QIODevice::Append);
    const auto put = [&f](const QStringList &l) {
        f.write(l.join(QLatin1Char('\t')).toUtf8() + '\n');
        f.flush();
    };
    for (const auto &[id, name] : EffectsRepository::get()->getNames()) {
        if (known.contains(id) || EffectsRepository::get()->isAudioEffect(id)) {
            continue;
        }
        put({QStringLiteral("try"), id});
        const int before = stack->rowCount();
        if (!stack->appendEffect(id) || stack->rowCount() == before) {
            continue;
        }
        const auto effect = std::dynamic_pointer_cast<EffectItemModel>(stack->getEffectStackRow(stack->rowCount() - 1));
        if (!effect) {
            continue;
        }
        QStringList line{QStringLiteral("effect"), id, name};
        Mlt::Filter &filter = effect->filter();
        for (int i = 0; i < filter.count(); ++i) {
            const QString key = QString::fromUtf8(filter.get_name(i));
            if (!key.startsWith(QLatin1Char('_')) && filter.get(i)) {
                line << key + QLatin1Char('=') + QString::fromUtf8(filter.get(i)).replace(QLatin1Char('\t'), QLatin1Char(' ')).replace(QLatin1Char('\n'), QLatin1Char(' '));
            }
        }
        put(line);
        const QDomNodeList all = EffectsRepository::get()->getXml(id).elementsByTagName(QStringLiteral("parameter"));
        for (int i = 0; i < all.count(); ++i) {
            const QDomElement e = all.at(i).toElement();
            put({QStringLiteral("param"), id, e.attribute(QStringLiteral("name")), e.attribute(QStringLiteral("type")), e.attribute(QStringLiteral("default")), e.attribute(QStringLiteral("min")), e.attribute(QStringLiteral("max")), e.attribute(QStringLiteral("factor")), e.attribute(QStringLiteral("paramlist"))});
        }
        stack->removeEffect(effect);
        rest(1);
    }
    _exit(0);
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
    if (const QString cards = qEnvironmentVariable("FAVOR_CUT_EFFECTS"); !cards.isEmpty()) {
        dumpEffects(cards);
    }
    if (qgetenv("FAVOR_CUT_PAGE") == "start") {
        // The start window over a few films made here.
        QTemporaryDir box;
        QStringList films;
        int at = 20;
        for (const char *name : {"Trip to the sea", "Dunes at noon", "Birthday", "Northern lights", "An old film", "Interview", "Lost"}) {
            const QString film = box.filePath(QString::fromLatin1(name) + QStringLiteral(".kdenlive"));
            films << film;
            if (qstrcmp(name, "Lost")) {
                QFile f(film);
                [[maybe_unused]] const bool ok = f.open(QIODevice::WriteOnly);
            }
            if (qstrcmp(name, "An old film") && qstrcmp(name, "Lost")) {
                pCore->monitorManager()->projectMonitor()->slotSeek(at);
                rest(500);
                Favor::keepCoverOfOpenFilm(film);
                at += 170;
            }
        }
        for (const bool first : {false, true}) {
            Splash s(QStringLiteral("26.12.0"), films, {}, {}, true, first, !first, false);
            s.setReady();
            auto *win = qobject_cast<QQuickWindow *>(s.root());
            win->resize(1160, 720);
            const auto take = [&](const char *name) { win->grabWindow().save(dir + QLatin1Char('/') + QString::fromLatin1(name)); };
            if (first) {
                rest(1200);
                take("start-first.png");
                break;
            }
            rest(250);
            take("start-coming.png");
            rest(1500);
            take("start.png");
            QMouseEvent on(QEvent::MouseMove, QPointF(700, 200), win->mapToGlobal(QPointF(700, 200)), Qt::NoButton, Qt::NoButton, Qt::NoModifier);
            QApplication::sendEvent(win, &on);
            rest(500);
            take("start-hover.png");
            win->setProperty("sheet", true);
            rest(900);
            take("start-new.png");
            win->setProperty("sheet", false);
            s.showProgressMessage(QStringLiteral("Loading project…"));
            rest(700);
            take("start-opening.png");
        }
        for (const int kind : {0, 1, 2}) { // the small window: loading, after a crash, after an update
            Splash s(QStringLiteral("26.12.0"), {}, {}, {}, false, false, kind == 1, kind == 2);
            s.showProgressMessage(QStringLiteral("Loading effects…"));
            rest(900);
            qobject_cast<QQuickWindow *>(s.root())->grabWindow().save(dir + QStringLiteral("/loading-%1.png").arg(kind));
        }
        // A size there is no ready one for: made, and the film is opened with it.
        pCore->currentDoc()->setModified(false);
        pCore->startFromGuessedProfile(QStringLiteral("1440x1440x709x1x1x1x1"), QStringLiteral("24"), false, 2, 2);
        rest(2500);
        qInfo().noquote() << "START" << pCore->getCurrentProfile()->width() << pCore->getCurrentProfile()->height() << pCore->getCurrentFps() << KdenliveSettings::default_profile();
        _exit(0);
    }
    const QByteArray only = qgetenv("FAVOR_CUT_PAGE"); // one page, when only it was changed
    for (const char *page : {"logging", "editing", "effects", "color", "audio", "deliver"}) {
        if (!only.isEmpty() && !only.split(',').contains(page)) {
            continue;
        }
        if (!qstrcmp(page, "deliver")) {
            // The same project, for a check of saving and export.
            pCore->projectManager()->saveFileAs(dir + QStringLiteral("/project.kdenlive"), false);
        }
        Q_EMIT pCore->loadLayoutById(QString::fromLatin1(page), false);
        rest(1500);
        const auto save = [&](const QString &name) { w->grab().save(dir + QLatin1Char('/') + name + QStringLiteral(".png")); };
        if (!qstrcmp(page, "color")) {
            if (QCoreApplication::arguments().join(QLatin1Char(' ')).contains(QLatin1String("Track"))) {
                follow(w, save);
                pCore->projectManager()->saveFileAs(dir + QStringLiteral("/follow.kdenlive"), true);
                continue;
            }
            grade(w, save);
        }
        if (!qstrcmp(page, "logging")) {
            // The browser over the folder of the sample films, with the pointer in one of them.
            Finder *finder = pCore->mediaBrowser();
            finder->setUrl(QUrl::fromLocalFile(QFileInfo(QCoreApplication::arguments().last()).absolutePath()));
            rest(2500);
            save(QStringLiteral("logging-browser"));
            finder->files()->scrub(QStringLiteral("Hills.mp4"), 0.7);
            finder->files()->chooseAll();
            rest(1200);
            save(QStringLiteral("logging-scrub"));
        }
        if (!qstrcmp(page, "editing")) {
            // The buttons under the picture, by hand: play, faster back, round and round over the end.
            Monitor *m = pCore->monitorManager()->projectMonitor();
            if (auto *bar = m->findChild<Transport *>()) {
                const auto hit = [&](Transport::Part part) {
                    drag(bar, bar->place(part).center(), {0, 0});
                    rest(900);
                };
                const int from = m->position();
                hit(Transport::Play);
                save(QStringLiteral("play"));
                qInfo() << "PLAY from" << from << "to" << m->position() << m->isPlaying();
                hit(Transport::Back);
                hit(Transport::Back);
                hit(Transport::Back);
                save(QStringLiteral("play-back"));
                qInfo() << "PLAY back" << m->position() << m->isPlaying();
                hit(Transport::Stop);
                qInfo() << "PLAY stopped" << m->position() << m->isPlaying();
                hit(Transport::End);
                qInfo() << "PLAY end" << m->position() << "of" << pCore->projectDuration();
                m->slotSeek(pCore->projectDuration() - 15);
                hit(Transport::Loop);
                hit(Transport::Play);
                {
                    QElapsedTimer since;
                    since.start();
                    int was = m->position();
                    while (m->position() >= was && since.elapsed() < 4000) {
                        was = m->position();
                        rest(20);
                    }
                    qInfo() << "PLAY turned after" << since.elapsed() << "ms from" << was << "to" << m->position();
                }
                save(QStringLiteral("play-round"));
                qInfo() << "PLAY round" << m->position() << m->isPlaying();
                hit(Transport::Loop);
                qInfo() << "PLAY not round" << m->position() << m->isPlaying();
                hit(Transport::Stop);
                hit(Transport::Start);
                qInfo() << "PLAY start" << m->position() << m->isPlaying();
                m->slotSeek(from);
                rest(500);
            }
        }
        if (!qstrcmp(page, "effects")) {
            // The upper clip laid on the lower one in another way; the choice itself; and back.
            if (auto *in = w->findChild<Inspector *>()) {
                const auto stack = pCore->currentDoc()->commandStack();
                const int was = stack->index();
                const auto model = w->getCurrentTimeline()->model();
                model->requestClearSelection();
                int upper = -1;
                for (int i = 0; i < model->getTracksCount(); ++i) {
                    const int track = model->getTrackIndexFromPosition(i), clip = model->isAudioTrack(track) ? -1 : model->getClipByPosition(track, pCore->getMonitorPosition());
                    upper = clip >= 0 ? clip : upper;
                }
                model->requestAddToSelection(upper, true);
                w->getCurrentTimeline()->controller()->showAsset(upper);
                qInfo() << "BLEND on" << upper << model->getClipName(upper);
                in->setTab(Inspector::Video);
                rest(400);
                for (const int mode : {22, 14}) {
                    in->setBlend(mode);
                    rest(1200);
                    save(QStringLiteral("blend-%1").arg(mode));
                }
                pCore->projectManager()->saveFileAs(dir + QStringLiteral("/blend.kdenlive"), true);
                QTimer::singleShot(500, w, [&]() {
                    if (QWidget *menu = QApplication::activePopupWidget()) {
                        menu->grab().save(dir + QStringLiteral("/blend-menu.png"));
                        menu->close();
                    }
                });
                in->openBlend();
                qInfo() << "BLEND" << in->blend() << "steps" << stack->index() - was;
                while (stack->index() > was) {
                    stack->undo();
                }
                rest(300);
                qInfo() << "BLEND undone" << in->blend();
            }
        }
        if (!qstrcmp(page, "audio")) {
            // A ready sound, a point pulled by hand, the film playing; then all of it undone.
            const auto curves = w->findChildren<SoundCurve *>();
            SoundCurve *curve = curves.isEmpty() ? nullptr : curves.first();
            auto *in = w->findChild<Inspector *>();
            if (curve && in) {
                const auto stack = pCore->currentDoc()->commandStack();
                const int was = stack->index();
                in->setVoice(80, 50);
                in->preset(0);
                rest(300);
                pCore->monitorManager()->projectMonitor()->slotPlay();
                rest(2500);
                save(QStringLiteral("audio-equalizer"));
                pCore->monitorManager()->projectMonitor()->slotPlay();
                qInfo() << "SOUND" << in->soundText() << "steps" << stack->index() - was;
                while (stack->index() > was) {
                    stack->undo();
                }
                rest(300);
                qInfo() << "SOUND undone" << in->soundText();
                in->preset(0);
                rest(300);
                // The first channel of the mixer, by hand: its equalizer opens, a ready sound, the point pulled.
                if (auto *strip = w->findChild<MixStrip *>()) {
                    drag(strip, {strip->width() / 2.0, 56}, {0, 0});
                    rest(500);
                    in->preset(3);
                    rest(600);
                    drag(curve, {12 + (curve->width() - 42) * std::log(450 / 20.0) / std::log(1000.0), 4 + (curve->height() - 22) / 2.0}, {-20, -30});
                    rest(900);
                    save(QStringLiteral("audio-track"));
                    qInfo() << "TRACK" << in->soundText();
                }
            }
        }
        if (!qstrcmp(page, "effects")) {
            // The transitions, then a card with the pointer on it.
            for (EffectCards *cards : w->findChildren<EffectCards *>()) {
                QWidget *area = cards->parentWidget()->parentWidget();
                const QSize was = area->size();
                area->resize(420, 1500);
                rest(700);
                QMouseEvent on(QEvent::MouseMove, QPointF(70, 60), cards->mapToGlobal(QPointF(70, 60)), Qt::NoButton, Qt::NoButton, Qt::NoModifier);
                QApplication::sendEvent(cards, &on);
                rest(900);
                static int n = 0;
                area->grab().save(dir + QStringLiteral("/cards%1.png").arg(n++));
                area->resize(was);
            }
        }
        if (!qstrcmp(page, "editing")) {
            if (auto *tools = w->findChild<TimelineTools *>()) {
                const auto hit = [&](TimelineTools::Id id) { drag(tools, tools->place(id).center(), {0, 0}); };
                const auto is = [&](const char *name) { return w->actionCollection()->action(QString::fromLatin1(name))->isChecked(); };
                hit(TimelineTools::Blade);
                hit(TimelineTools::Snap);
                hover(tools, tools->place(TimelineTools::Insert).center());
                rest(400);
                save(QStringLiteral("tools-blade"));
                qInfo() << "TOOLS blade" << is("razor_tool") << "snap" << is("snap");
                hit(TimelineTools::Trim);
                hit(TimelineTools::More);
                hit(TimelineTools::More);
                rest(400);
                save(QStringLiteral("tools-trim"));
                qInfo() << "TOOLS trim" << is("ripple_tool");
                hit(TimelineTools::Snap);
                hit(TimelineTools::Fit);
                hit(TimelineTools::Select);
                rest(400);
                qInfo() << "TOOLS select" << is("select_tool") << "snap" << is("snap");
                if (auto *menu = w->findChild<QMenu *>(QStringLiteral("favor_view"))) {
                    menu->popup(tools->mapToGlobal(tools->place(TimelineTools::Options).topLeft().toPoint()));
                    rest(400);
                    menu->grab().save(dir + QStringLiteral("/tools-menu.png"));
                    menu->close();
                }
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_TITLES")) {
                titles(w, dir, save);
                continue;
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_WAYS")) {
                ways(save);
                continue;
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_WALK")) {
                walk(w, save);
                continue;
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_BEHIND")) {
                behind(w, save);
                continue;
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_NEURAL")) {
                neural(w, save);
                continue;
            }
            if (qEnvironmentVariableIsSet("FAVOR_CUT_SMOOTH")) {
                smooth(save);
                continue;
            }
            edits(save);
            if (auto *f = w->findChild<FileCard *>(); f && f->isVisible()) {
                rest(500);
                save(QStringLiteral("file"));
                drag(f, f->star(3).center(), {0, 0});
                hover(f, f->picture().topLeft() + QPointF(f->picture().width() * 0.7, 60));
                rest(600);
                save(QStringLiteral("file-skim"));
            }
        }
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
