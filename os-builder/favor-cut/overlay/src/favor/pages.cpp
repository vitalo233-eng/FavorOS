// SPDX-License-Identifier: GPL-3.0-or-later
#include "inspector.h"
#include "pages.h"
#include "corner.h"
#include "core.h"
#include "doc/kdenlivedoc.h"
#include "editing.h"
#include "favortheme.h"
#include "layouts/layoutswitcher.h"
#include "mainwindow.h"
#include "statusbarmessagelabel.h"
#include "topbar.h"

#include <KActionCollection>
#include <KLocalizedString>
#include <KToolBar>
#include <QApplication>
#include <QComboBox>
#include <QGridLayout>
#include <QEasingCurve>
#include <QMouseEvent>
#include <QPainter>
#include <QPointer>
#include <QStatusBar>
#include <QTimer>
#include <QToolBar>
#include <QToolButton>
#include <QVariantAnimation>
#include <QVBoxLayout>
#include <functional>
#include <kddockwidgets/LayoutSaver.h>
#include <kddockwidgets/MainWindow.h>
#include <kddockwidgets/core/DockRegistry.h>
#include <kddockwidgets/core/DockWidget.h>

using Dock = KDDockWidgets::QtWidgets::DockWidget;
using KDDockWidgets::InitialOption;

namespace Favor {

static Dock *dock(const char *name)
{
    auto *d = KDDockWidgets::DockRegistry::self()->dockByName(QString::fromLatin1(name));
    return d ? static_cast<Dock *>(KDDockWidgets::QtCommon::View_qt::asQWidget(d)) : nullptr;
}

static QPointer<KDDockWidgets::QtWidgets::MainWindow> s_docks;
static QString s_page;
static QHash<QString, QByteArray> s_kept;
static QHash<QString, std::function<void()>> s_share;
static QTimer *s_again = nullptr;

/// Until the person moves a border of the page, its panels keep their shares of the window at any
/// size of it. A border moved by hand is left alone from then on.
class Shares : public QObject
{
public:
    using QObject::QObject;
    bool eventFilter(QObject *o, QEvent *e) override
    {
        if (e->type() == QEvent::Resize && o == s_docks) {
            s_again->start();
        } else if (e->type() == QEvent::MouseMove && static_cast<QMouseEvent *>(e)->buttons() && QByteArray(o->metaObject()->className()).contains("Separator")) {
            s_share.remove(s_page);
        }
        return false;
    }
};

void buildFrame(MainWindow *w, QWidget *docks)
{
    s_docks = qobject_cast<KDDockWidgets::QtWidgets::MainWindow *>(docks);
    s_again = new QTimer(docks);
    s_again->setSingleShot(true);
    s_again->setInterval(60);
    QObject::connect(s_again, &QTimer::timeout, docks, []() {
        if (const auto share = s_share.value(s_page)) {
            share(); // the second pass settles what the first one could not take from a neighbour
            share();
        }
    });
    qApp->installEventFilter(new Shares(docks));
    auto *frame = new QWidget(w);
    auto *l = new QVBoxLayout(frame);
    l->setContentsMargins(0, 0, 0, 0);
    l->setSpacing(0);
    // Names of the editing modes are long in some languages; the list has room for them, the bar has not.
    for (QToolBar *b : docks->findChildren<QToolBar *>()) {
        for (QComboBox *c : b->findChildren<QComboBox *>()) {
            c->setMaximumWidth(170);
        }
    }
    auto *bar = new TopBar(frame);
    bar->addPanel(QStringLiteral("media"), i18nc("page", "Media"), dock("project_bin"), false);
    bar->addPanel(QStringLiteral("effects"), i18n("Effects"), dock("effect_list"), false);
    bar->addPanel(QStringLiteral("transitions"), i18n("Transitions"), dock("transition_list"), false);
    bar->addPanel(QStringLiteral("titles"), i18nc("panel", "Titles"), dock("titles"), false);
    bar->addPanel(QStringLiteral("subtitles"), i18n("Subtitles"), dock("subtitles"), false);
    bar->addPanel(QStringLiteral("scopes"), i18nc("panel", "Scopes"), dock("color_meters"), true);
    bar->addPanel(QStringLiteral("mixer"), i18n("Mixer"), dock("mixer"), true);
    bar->addPanel(QStringLiteral("inspector"), i18n("Inspector"), dock("effect_stack"), true);
    QToolButton *out = bar->addExport(i18n("Export"));
    QObject::connect(out, &QToolButton::clicked, w, [w]() {
        if (QAction *a = w->actionCollection()->action(QStringLiteral("project_render"))) {
            a->trigger();
        }
    });
    l->addWidget(bar);
    l->addWidget(docks, 1);
    // Below: messages on the left, pages exactly in the middle, tools of the timeline on the right.
    auto *foot = new QWidget(frame);
    foot->setFixedHeight(54);
    auto *g = new QGridLayout(foot);
    g->setContentsMargins(10, 0, 10, 0);
    g->setColumnStretch(0, 1);
    g->setColumnStretch(2, 1);
    QStatusBar *status = w->statusBar();
    if (auto *m = status->findChild<StatusBarMessageLabel *>()) {
        m->setMinimumWidth(1); // a long message is cut, and does not make the window wider
        m->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Preferred);
        g->addWidget(m, 0, 0);
        m->show();
    }
    if (auto *m = status->findChild<LayoutSwitcher *>()) {
        g->addWidget(m, 0, 1);
        m->show();
    }
    if (auto *m = status->findChild<QToolBar *>()) {
        m->hide(); // empty: its buttons are over the timeline
    }
    g->addWidget(new Corner(w, foot), 0, 2, Qt::AlignRight | Qt::AlignVCenter);
    l->addWidget(foot);
    status->setFixedHeight(0);
    status->hide();
    w->setCentralWidget(frame);
    // The name of the project and whether it is saved.
    auto *t = new QTimer(bar);
    QObject::connect(t, &QTimer::timeout, bar, [bar]() {
        if (KdenliveDoc *d = pCore->currentDoc()) {
            const QString name = d->url().isEmpty() ? i18n("Untitled") : d->url().fileName().section(QLatin1Char('.'), 0, -2);
            const QString key = name + (d->isModified() ? QLatin1Char('*') : QLatin1Char(' '));
            if (bar->property("shown").toString() != key) {
                bar->setProperty("shown", key);
                bar->setProject(name, d->isModified());
            }
        }
    });
    t->start(400);
    EditOverlay::install();
}

/// The page that is left melts into the new one, which comes from its side.
class Leaving : public QWidget
{
public:
    Leaving(QWidget *over, bool right)
        : QWidget(over)
        , m_old(over->grab())
        , m_right(right)
    {
        setAttribute(Qt::WA_TransparentForMouseEvents);
        setGeometry(over->rect());
        show();
        raise();
        m_go.setDuration(260);
        m_go.setStartValue(0.0);
        m_go.setEndValue(1.0);
        connect(&m_go, &QVariantAnimation::valueChanged, this, [this]() { update(); });
        connect(&m_go, &QVariantAnimation::finished, this, &QObject::deleteLater);
        // The first moments go to the layout of the new page.
        QTimer::singleShot(30, this, [this]() { m_go.start(); });
    }

protected:
    void paintEvent(QPaintEvent *) override
    {
        const double at = QEasingCurve(QEasingCurve::OutCubic).valueForProgress(m_go.state() == QAbstractAnimation::Stopped ? 0 : m_go.currentValue().toDouble());
        QPainter p(this);
        p.setOpacity(1 - at);
        p.translate((m_right ? -1 : 1) * 46 * at, 0);
        p.drawPixmap(0, 0, m_old);
    }

private:
    QPixmap m_old;
    bool m_right;
    QVariantAnimation m_go;
};

bool openPage(MainWindow *w, const QString &page)
{
    static const QStringList pages = {QStringLiteral("logging"), QStringLiteral("editing"), QStringLiteral("effects"), QStringLiteral("color"),
                                      QStringLiteral("audio"), QStringLiteral("deliver")};
    if (!s_docks || !pages.contains(page)) {
        return false;
    }
    if (!s_page.isEmpty()) {
        s_kept.insert(s_page, KDDockWidgets::LayoutSaver(KDDockWidgets::RestoreOption_RelativeToMainWindow).serializeLayout());
    }
    const bool same = s_page == page;
    if (!same && !s_page.isEmpty() && tokens().animations && s_docks->isVisible() && !qEnvironmentVariableIsSet("FAVOR_CUT_PAGE")) {
        static QPointer<Leaving> l;
        delete l;
        l = new Leaving(s_docks, pages.indexOf(page) > pages.indexOf(s_page));
        l->setParent(s_docks->parentWidget()); // over the docks, not among them
        l->setGeometry(s_docks->geometry());
        l->show();
        l->raise();
    }
    s_page = page;
    if (!same && s_kept.contains(page) && KDDockWidgets::LayoutSaver(KDDockWidgets::RestoreOption_RelativeToMainWindow).restoreLayout(s_kept.value(page))) {
        s_again->start();
        return true;
    }
    const int W = qMax(800, s_docks->width()), H = qMax(500, s_docks->height());
    s_docks->setUpdatesEnabled(false);
    for (auto *d : KDDockWidgets::DockRegistry::self()->dockwidgets()) {
        d->forceClose();
    }
    // Every panel is put after its left (or upper) neighbour and then gets its exact share.
    struct Want
    {
        Dock *dock;
        int width, height; // hundredths of the window, 0: what is left
    };
    QList<Want> wants;
    const auto put = [&](const char *name, KDDockWidgets::Location where, const char *by, int width, int height) {
        if (Dock *d = dock(name)) {
            s_docks->addDockWidget(d, where, by ? dock(by) : nullptr, InitialOption(QSize(W * width / 100, H * height / 100)));
            wants << Want{d, width, height};
        }
    };
    const auto tab = [&](const char *name, const char *on) {
        Dock *d = dock(name), *o = dock(on);
        if (d && o) {
            o->addDockWidgetAsTab(d);
        }
    };
    using namespace KDDockWidgets;
    if (page == QLatin1String("logging")) {
        put("media_browser", Location_OnTop, nullptr, 34, 54);
        put("project_bin", Location_OnBottom, nullptr, 0, 0);
        put("clipmonitor", Location_OnRight, "media_browser", 46, 0);
        put("clip_properties", Location_OnRight, "clipmonitor", 0, 0);
    } else if (page == QLatin1String("editing")) {
        put("project_bin", Location_OnTop, nullptr, 19, 52);
        put("timeline", Location_OnBottom, nullptr, 0, 0);
        put("clipmonitor", Location_OnRight, "project_bin", 30, 0);
        put("projectmonitor", Location_OnRight, "clipmonitor", 31, 0);
        put("effect_stack", Location_OnRight, "projectmonitor", 0, 0);
        tab("effect_list", "project_bin");
        tab("transition_list", "project_bin");
        tab("titles", "project_bin");
        tab("subtitles", "project_bin");
    } else if (page == QLatin1String("effects")) {
        put("effect_list", Location_OnTop, nullptr, 18, 64);
        put("timeline", Location_OnBottom, nullptr, 0, 0);
        put("projectmonitor", Location_OnRight, "effect_list", 56, 0);
        put("effect_stack", Location_OnRight, "projectmonitor", 0, 0);
        tab("transition_list", "effect_list");
        tab("titles", "effect_list");
        tab("project_bin", "effect_list");
    } else if (page == QLatin1String("color")) {
        put("gallery", Location_OnTop, nullptr, 17, 49);
        put("color_wheels", Location_OnBottom, nullptr, 47, 0);
        put("clip_strip", Location_OnTop, "color_wheels", 0, 14);
        put("projectmonitor", Location_OnRight, "gallery", 50, 0);
        put("node_graph", Location_OnRight, "projectmonitor", 0, 0);
        put("grade_tools", Location_OnRight, "color_wheels", 29, 0);
        put("color_meters", Location_OnRight, "grade_tools", 0, 0);
        tab("effect_list", "gallery");
    } else if (page == QLatin1String("deliver")) {
        put("deliver", Location_OnLeft, nullptr, 23, 0);
        put("projectmonitor", Location_OnRight, "deliver", 55, 62);
        put("render_queue", Location_OnRight, "projectmonitor", 0, 0);
        put("timeline", Location_OnBottom, "projectmonitor", 0, 0);
    } else {
        put("effect_stack", Location_OnLeft, nullptr, 18, 0);
        put("timeline", Location_OnRight, "effect_stack", 56, 0);
        put("projectmonitor", Location_OnRight, "timeline", 0, 36);
        put("mixer", Location_OnBottom, "projectmonitor", 0, 0);
        tab("project_bin", "effect_stack");
        tab("effect_list", "effect_stack");
    }
    const auto share = [wants]() {
        const int W = s_docks->width(), H = s_docks->height();
        for (const Want &x : wants) {
            if (x.dock->isOpen()) {
                x.dock->dockWidget()->resizeInLayout(0, 0, x.width ? W * x.width / 100 - x.dock->width() : 0,
                                                     x.height ? H * x.height / 100 - x.dock->height() : 0);
            }
        }
    };
    s_share.insert(page, share);
    share();
    s_again->start();
    QTimer::singleShot(400, s_docks, []() { ::Core::self()->refreshProjectMonitorOnce(); });
    for (const char *first : {"project_bin", "effect_list", "gallery"}) {
        const bool here = page == QLatin1String("color") ? qstrcmp(first, "effect_list") != 0 : page == QLatin1String("effects") ? qstrcmp(first, "project_bin") != 0 : qstrcmp(first, "effect_list") != 0;
        Dock *d = dock(first);
        if (here && d && d->isOpen() && page != QLatin1String("audio") && page != QLatin1String("deliver")) {
            d->setAsCurrentTab();
        }
    }
    if (page == QLatin1String("audio")) {
        dock("effect_stack")->setAsCurrentTab();
        if (auto *inspector = w->findChild<Inspector *>()) {
            inspector->setTab(Inspector::Audio);
        }
    }
    s_docks->setUpdatesEnabled(true);
    Q_UNUSED(w)
    return true;
}
}
