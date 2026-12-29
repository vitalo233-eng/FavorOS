// SPDX-License-Identifier: GPL-3.0-or-later
#include "editing.h"
#include "bin/bin.h"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "core.h"
#include "gradestack.h"
#include "mainwindow.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "monitor/videowidget.h"
#include "timeline2/model/timelinefunctions.hpp"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/model/trackmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"
#include "undohelper.hpp"

#include <KActionCollection>
#include <KLazyLocalizedString>
#include <KLocalizedString>
#include <QDragEnterEvent>
#include <QMimeData>
#include <QPainter>
#include <QPainterPath>

static QString nameOf(int i)
{
    switch (Favor::Edit(i)) {
    case Favor::Edit::Insert:
        return i18nc("edit, how a clip is put on the timeline", "Insert");
    case Favor::Edit::Overwrite:
        return i18nc("edit, how a clip is put on the timeline", "Overwrite");
    case Favor::Edit::Replace:
        return i18nc("edit, how a clip is put on the timeline", "Replace");
    case Favor::Edit::OnTop:
        return i18nc("edit, how a clip is put on the timeline", "Place on Top");
    default:
        return i18nc("edit, how a clip is put on the timeline", "Append at End");
    }
}

/// Something of the track lies between two frames.
static bool busy(const std::shared_ptr<TimelineItemModel> &m, int track, int from, int to)
{
    for (int id : m->getItemsInRange(track, from, to, false)) {
        if (m->isClip(id) && m->getClipPosition(id) < to && m->getClipPosition(id) + m->getClipPlaytime(id) > from) {
            return true;
        }
    }
    return false;
}

static int endOf(const std::shared_ptr<TimelineItemModel> &m, int track)
{
    int end = 0;
    for (int id : m->getItemsInRange(track, 0, -1, false)) {
        end = m->isClip(id) ? qMax(end, m->getClipPosition(id) + m->getClipPlaytime(id)) : end;
    }
    return end;
}

bool Favor::edit(Edit how, const QStringList &clips)
{
    TimelineWidget *w = pCore->window()->getCurrentTimeline();
    if (!w || !w->model() || clips.isEmpty()) {
        return false;
    }
    const std::shared_ptr<TimelineItemModel> m = w->model();
    Fun undo = []() { return true; };
    Fun redo = []() { return true; };
    int at = pCore->getMonitorPosition();
    const int start = at;
    bool done = true;
    int made = 0;
    for (const QString &text : clips) {
        const QStringList part = text.split(QLatin1Char('/'));
        QString id = part.first();
        bool picture = true, sound = true;
        if (id.startsWith(QLatin1Char('A')) || id.startsWith(QLatin1Char('V'))) {
            (id.startsWith(QLatin1Char('A')) ? picture : sound) = false;
            id.remove(0, 1);
        }
        const auto clip = pCore->projectItemModel()->getClipByBinID(id);
        if (!clip) { // a folder
            continue;
        }
        picture = picture && clip->hasVideo();
        sound = sound && clip->hasAudio();
        QPoint zone(0, int(clip->frameDuration()));
        if (part.size() >= 3 && part.at(2).toInt() > part.at(1).toInt()) {
            zone = QPoint(part.at(1).toInt(), part.at(2).toInt() + 1);
        }
        int length = zone.y() - zone.x();
        // The track being worked on, and the one of the other kind that goes with it.
        const int active = w->controller()->activeTrack();
        int video = -1, audio = -1;
        if (m->isTrack(active)) {
            const bool a = m->isAudioTrack(active);
            video = a ? m->getMirrorVideoTrackId(active) : active;
            audio = a ? active : m->getMirrorAudioTrackId(active);
        }
        QList<int> videos, audios; // from the lowest, from the first
        for (int i = 0; i < m->getTracksCount(); ++i) {
            const int track = m->getTrackIndexFromPosition(i);
            if (m->isAudioTrack(track)) {
                audios.prepend(track);
            } else {
                videos << track;
            }
        }
        video = video < 0 && !videos.isEmpty() ? videos.first() : video;
        audio = audio < 0 && !audios.isEmpty() ? audios.first() : audio;
        if (how == Edit::OnTop) {
            // The first free track over everything that is there.
            int top = -1;
            for (int i = 0; i < videos.size(); ++i) {
                top = busy(m, videos.at(i), at, at + length) ? i : top;
            }
            if (top + 1 < videos.size()) {
                video = videos.at(top + 1);
            } else if (picture) {
                done = m->requestTrackInsertion(-1, video, QString(), false, undo, redo);
            }
            int low = -1;
            for (int i = 0; i < audios.size(); ++i) {
                low = busy(m, audios.at(i), at, at + length) ? i : low;
            }
            if (low + 1 < audios.size()) {
                audio = audios.at(low + 1);
            } else if (sound && done) {
                done = m->requestTrackInsertion(0, audio, QString(), true, undo, redo);
            }
        } else if (how == Edit::Append) {
            at = 0;
            for (int track : {picture ? video : -1, sound ? audio : -1}) {
                at = track > -1 ? qMax(at, endOf(m, track)) : at;
            }
        } else if (how == Edit::Replace) {
            const int old = m->getClipByPosition(picture ? video : audio, at);
            if (old < 0) {
                pCore->displayMessage(i18nc("edit", "There is no clip under the playhead to replace"), ErrorMessage);
                undo();
                return false;
            }
            at = m->getClipPosition(old);
            const int need = m->getClipPlaytime(old);
            if (int(clip->frameDuration()) < need) {
                pCore->displayMessage(i18nc("edit", "The new clip is shorter than the one to replace"), ErrorMessage);
                undo();
                return false;
            }
            zone.setX(qMin(zone.x(), int(clip->frameDuration()) - need));
            zone.setY(zone.x() + need);
            length = need;
        }
        QList<int> tracks;
        if (picture && video > -1) {
            tracks << video;
        }
        if (sound && audio > -1) {
            tracks << audio;
        }
        if (tracks.isEmpty()) {
            continue;
        }
        if (how == Edit::Insert) {
            // Everything after the playhead gives way together, or sound and picture would part.
            for (int track : videos + audios) {
                if (!tracks.contains(track) && !m->trackIsLocked(track)) {
                    tracks << track;
                }
            }
        }
        const QString what = (!picture ? QStringLiteral("A") : !sound && clip->hasAudio() ? QStringLiteral("V") : QString()) + id;
        done = done && TimelineFunctions::insertZone(m, tracks, what, at, zone, how != Edit::Insert, false, undo, redo);
        if (!done) {
            break;
        }
        ++made;
        at += length;
    }
    if (!done || !made) {
        undo();
        pCore->displayMessage(i18nc("edit", "The clip could not be put on the timeline"), ErrorMessage);
        return false;
    }
    TimelineController *c = w->controller();
    const int end = at;
    Fun there = [c, end]() {
        c->setPosition(end);
        return true;
    };
    Fun back = [c, start]() {
        c->setPosition(start);
        return true;
    };
    there();
    UPDATE_UNDO_REDO_NOLOCK(there, back, undo, redo);
    pCore->pushUndo(undo, redo, nameOf(int(how)));
    return true;
}

bool Favor::edit(MainWindow *w, Edit how)
{
    Monitor *source = pCore->monitorManager()->clipMonitor();
    const QString id = source ? source->activeClipId() : QString();
    Q_UNUSED(w)
    if (id.isEmpty()) {
        pCore->displayMessage(i18nc("edit", "Choose a clip in the media pool first"), ErrorMessage);
        return false;
    }
    const QPoint zone = source->getZoneInfo();
    return edit(how, {QStringLiteral("%1/%2/%3").arg(id).arg(zone.x()).arg(zone.y() - 1)});
}

void Favor::takeKeys(MainWindow *w)
{
    KActionCollection *all = w->actionCollection();
    const auto add = [&](const char *name, Edit how) {
        QAction *a = all->addAction(QString::fromLatin1(name), w, [w, how]() { edit(w, how); });
        a->setText(nameOf(int(how)));
    };
    add("favor_edit_insert", Edit::Insert);
    add("favor_edit_overwrite", Edit::Overwrite);
    add("favor_edit_replace", Edit::Replace);
    add("favor_edit_on_top", Edit::OnTop);
    add("favor_edit_append", Edit::Append);
    static const std::pair<const char *, KLazyLocalizedString> pages[] = {
        {"logging", kli18nc("page", "Media")},     {"editing", kli18nc("page", "Edit")},   {"effects", kli18n("Effects")},
        {"color", kli18nc("page", "Color")}, {"audio", kli18nc("page", "Audio")}, {"deliver", kli18n("Export")}};
    for (const auto &[id, name] : pages) {
        const QString page = QString::fromLatin1(id);
        QAction *a = all->addAction(QStringLiteral("favor_page_") + page, w, [page]() { Q_EMIT pCore->loadLayoutById(page, false); });
        a->setText(i18nc("action, %1 is the name of a page of the program", "Page: %1", name.toString()));
    }
    const auto color = [&](const char *name, const QString &text, auto f) {
        QAction *a = all->addAction(QString::fromLatin1(name), w, f);
        a->setText(text);
    };
    color("color_node_add", i18nc("color nodes", "Add Node"), []() { GradeStack::self()->add(); });
    color("color_node_switch", i18nc("color nodes", "Turn the node off or on"), []() { GradeStack::self()->toggle(GradeStack::self()->current()); });
    color("color_nodes_switch", i18nc("color nodes", "Turn all nodes off or on"), []() { GradeStack::self()->toggleAll(); });
    static const QList<QPair<const char *, const char *>> keys = {
        // What Resolve has on the keyboard, by the names of Kdenlive's actions.
        {"select_tool", "A"},
        {"razor_tool", "B"},
        {"spacer_tool", "Y"},
        {"ripple_tool", "T"},
        {"slip_tool", "S"},
        {"cut_timeline_clip", "Ctrl+B; Ctrl+\\"},
        {"cut_timeline_all_clips", "Ctrl+Shift+B"},
        {"favor_edit_insert", "F9"},
        {"favor_edit_overwrite", "F10"},
        {"favor_edit_replace", "F11"},
        {"favor_edit_on_top", "F12"},
        {"favor_edit_append", "Shift+F12"},
        {"insert_to_in_point", "V"},
        {"overwrite_to_in_point", "Shift+V"},
        {"delete_selected_item", "Del; Backspace"},
        {"extract_clip", "Shift+Del; Shift+Backspace"},
        {"resize_timeline_clip_start", "Shift+["},
        {"resize_timeline_clip_end", "Shift+]"},
        {"mix_clip", "Ctrl+T"},
        {"edit_item_speed", "R"},
        {"edit_item_duration", "Ctrl+D"},
        {"group_clip", "Ctrl+Alt+L; Ctrl+G"},
        {"paste_effects", "Alt+V"},
        {"add_sequence_marker", "M"},
        {"edit_sequence_marker", "Shift+M"},
        {"monitor_seek_snap_backward", "Up"},
        {"monitor_seek_snap_forward", "Down"},
        {"monitor_seek_guide_backward", "Shift+Up"},
        {"monitor_seek_guide_forward", "Shift+Down"},
        {"monitor_play_zone", "Alt+/"},
        {"monitor_loop_zone", "Ctrl+/"},
        {"snap", "N"},
        {"zoom_fit", "Shift+Z"},
        {"monitor_fullscreen", "Ctrl+F; P"},
        {"switch_monitor", "Q"},
        {"focus_timecode", "="},
        {"select_timeline_clip", "Shift+S"},
        {"audio_record", "Shift+R"},
        {"color_node_add", "Alt+S"},
        {"color_node_switch", "Alt+D"},
        {"color_nodes_switch", "Shift+D"},
        {"favor_page_logging", "Shift+2"},
        {"favor_page_editing", "Shift+4"},
        {"favor_page_effects", "Shift+5"},
        {"favor_page_color", "Shift+6"},
        {"favor_page_audio", "Shift+7"},
        {"favor_page_deliver", "Shift+8"},
    };
    QHash<QAction *, QList<QKeySequence>> given;
    QSet<QString> taken;
    for (const auto &[name, text] : keys) {
        QAction *a = all->action(QString::fromLatin1(name));
        if (!a) {
            qWarning() << "no action for a key:" << name;
            continue;
        }
        QList<QKeySequence> list;
        for (const QString &one : QString::fromLatin1(text).split(QStringLiteral("; "))) {
            list << QKeySequence::fromString(one, QKeySequence::PortableText);
            taken.insert(list.last().toString(QKeySequence::PortableText));
        }
        given.insert(a, list);
    }
    // A key has one meaning: who had it before gives it up.
    for (QAction *a : all->actions()) {
        if (given.contains(a)) {
            continue;
        }
        const auto had = KActionCollection::defaultShortcuts(a);
        QList<QKeySequence> left;
        for (const QKeySequence &k : had) {
            if (!taken.contains(k.toString(QKeySequence::PortableText))) {
                left << k;
            }
        }
        if (left != had) {
            KActionCollection::setDefaultShortcuts(a, left);
        }
    }
    for (auto it = given.cbegin(); it != given.cend(); ++it) {
        KActionCollection::setDefaultShortcuts(it.key(), it.value());
    }
}

// --- While a clip is dragged ----------------------------------------------------------------------

static constexpr int TILES = 5;

void EditOverlay::install()
{
    Monitor *m = pCore->monitorManager() ? pCore->monitorManager()->projectMonitor() : nullptr;
    if (auto *v = m ? m->findChild<VideoWidget *>() : nullptr; v && !v->findChild<EditOverlay *>()) {
        new EditOverlay(v);
    }
}

EditOverlay::EditOverlay(VideoWidget *over)
    : Living(over)
    , m_monitor(over)
{
    setAcceptDrops(true);
    setAttribute(Qt::WA_NoSystemBackground);
    over->installEventFilter(this);
    hide();
}

bool EditOverlay::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_monitor && e->type() == QEvent::DragEnter) {
        auto *d = static_cast<QDragEnterEvent *>(e);
        if (d->mimeData()->hasFormat(QStringLiteral("text/producerslist"))) {
            forgetAll();
            m_open = true;
            m_hover = -1;
            setGeometry(m_monitor->contentsRect());
            show();
            raise();
            d->acceptProposedAction();
            return true;
        }
    } else if (o == m_monitor && e->type() == QEvent::Resize) {
        setGeometry(m_monitor->contentsRect());
    } else if (o == m_monitor && e->type() == QEvent::DragLeave && isVisible() && !rect().contains(mapFromGlobal(QCursor::pos()))) {
        leave();
    }
    return false;
}

QRectF EditOverlay::tile(int i) const
{
    // Two columns on the right side of the picture; the last one is wide.
    const double w = qBound(90.0, width() * 0.24, 190.0), h = qBound(44.0, (height() - 60.0) / 3, 92.0), gap = 8;
    const double left = width() - 2 * w - gap - 14, top = (height() - 3 * h - 2 * gap) / 2;
    return {left + (i % 2) * (w + gap), top + (i / 2) * (h + gap), i == TILES - 1 ? 2 * w + gap : w, h};
}

void EditOverlay::dragEnterEvent(QDragEnterEvent *e)
{
    if (e->mimeData()->hasFormat(QStringLiteral("text/producerslist"))) {
        e->setDropAction(Qt::CopyAction);
        e->accept();
    }
}

void EditOverlay::dragMoveEvent(QDragMoveEvent *e)
{
    int now = -1;
    for (int i = 0; i < TILES; ++i) {
        if (tile(i).contains(e->position())) {
            now = i;
        }
    }
    // Anywhere else on the picture means the usual way: over what is there.
    m_hover = now;
    e->setDropAction(Qt::CopyAction);
    e->accept();
    update();
}

void EditOverlay::leave()
{
    m_open = false;
    m_hover = -1;
    update();
    if (!Favor::tokens().animations) {
        hide();
    }
}

void EditOverlay::dragLeaveEvent(QDragLeaveEvent *)
{
    leave();
}

void EditOverlay::dropEvent(QDropEvent *e)
{
    const QStringList clips = QString::fromUtf8(e->mimeData()->data(QStringLiteral("text/producerslist"))).split(QLatin1Char(';'), Qt::SkipEmptyParts);
    const int how = m_hover < 0 ? int(Favor::Edit::Overwrite) : m_hover;
    e->setDropAction(Qt::CopyAction);
    e->accept();
    leave();
    // The drag has to end first.
    QTimer::singleShot(0, this, [clips, how]() { Favor::edit(Favor::Edit(how), clips); });
}

/// What happens to the clips, drawn with three bars.
void EditOverlay::paintSign(QPainter &p, int i, const QRectF &r, const QColor &c, double live)
{
    const auto &t = Favor::tokens();
    const double u = r.height() / 10, bar = u * 3.6;
    const double y = r.center().y();
    const auto block = [&](double x, double w, double yy, const QColor &q) {
        p.setPen(Qt::NoPen);
        p.setBrush(q);
        p.drawRoundedRect(QRectF(r.left() + x * r.width(), yy - bar / 2, w * r.width(), bar), 2, 2);
    };
    QColor old = t.text;
    old.setAlphaF(0.32f);
    switch (Favor::Edit(i)) {
    case Favor::Edit::Insert: // the neighbours give way
        block(0.02 - 0.02 * live, 0.3, y, old);
        block(0.68 + 0.02 * live, 0.3, y, old);
        block(0.35, 0.3, y - (1 - live) * u * 3.2, c);
        break;
    case Favor::Edit::Overwrite:
        block(0.02, 0.96, y, old);
        block(0.32, 0.36, y - (1 - live) * u * 3.2, c);
        break;
    case Favor::Edit::Replace:
        block(0.02, 0.28, y, old);
        block(0.7, 0.28, y, old);
        block(0.33, 0.34 * (1 - live) + 0.001, y, old);
        block(0.33 + 0.34 * (1 - live) * 0, 0.34 * (0.45 + 0.55 * live), y, c);
        break;
    case Favor::Edit::OnTop:
        block(0.1, 0.8, y + u * 2.4, old);
        block(0.3, 0.4, y - u * 2.2 - (1 - live) * u * 1.6, c);
        break;
    default:
        block(0.02, 0.27, y, old);
        block(0.32, 0.27, y, old);
        block(0.62 + 0.08 * (1 - live), 0.27, y, c);
    }
}

void EditOverlay::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const double shown = glideFrom(1, 0, m_open ? 1 : 0, 0.06);
    if (!m_open && shown < 0.01) {
        QTimer::singleShot(0, this, &QWidget::hide);
        return;
    }
    QLinearGradient dark(QPointF(tile(0).left() - 90, 0), QPointF(tile(0).left() + 40, 0));
    dark.setColorAt(0, Qt::transparent);
    QColor d = t.window;
    d.setAlphaF(float(0.72 * shown));
    dark.setColorAt(1, d);
    p.fillRect(rect(), dark);
    static const QColor colours[TILES] = {QColor(0xFBBF24), QColor(0xFB7185), QColor(0x60A5FA), QColor(0xA78BFA), QColor(0x34D399)};
    for (int i = 0; i < TILES; ++i) {
        // One after another from the right.
        const double seen = glideFrom(10 + i, -0.25 * i, m_open ? 1 : 0, 0.07), on = glide(20 + i, m_hover == i ? 1 : 0, 0.045);
        const double a = qBound(0.0, seen, 1.0);
        QRectF r = tile(i);
        r.translate((1 - a) * 40, 0);
        const double grow = 4 * on;
        r.adjust(-grow, -grow / 2, grow, grow / 2);
        p.save();
        p.setOpacity(a);
        const QColor c = colours[i];
        if (on > 0.01) {
            p.setBrush(Qt::NoBrush);
            for (int k = 1; k <= 5; ++k) {
                QColor g = c;
                g.setAlphaF(float(0.14 * on / k));
                p.setPen(QPen(g, k * 4.0));
                p.drawRoundedRect(r, 11, 11);
            }
        }
        QColor back = Favor::mix(c, t.raised, 0.10 + 0.34 * on);
        back.setAlphaF(float(0.86 + 0.1 * on));
        p.setPen(QPen(Favor::mix(c, t.borderStrong, 0.35 + 0.65 * on), 1 + on * 0.8));
        p.setBrush(back);
        p.drawRoundedRect(r, 11, 11);
        const double text = qMin(22.0, r.height() * 0.4);
        const double wide = qMin(r.width() - 24, (r.height() - text - 12) * 2.6);
        paintSign(p, i, QRectF(r.center().x() - wide / 2, r.top() + 8, wide, r.height() - text - 12), c, on);
        QFont f = font();
        f.setWeight(QFont::DemiBold);
        p.setFont(f);
        p.setPen(Favor::mix(QColor(Qt::white), t.text, on));
        Favor::fitText(p, QRectF(r.left() + 8, r.bottom() - text - 4, r.width() - 16, text), Qt::AlignCenter, nameOf(i));
        p.restore();
    }
}
