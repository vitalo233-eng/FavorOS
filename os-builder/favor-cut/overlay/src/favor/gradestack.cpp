// SPDX-License-Identifier: GPL-3.0-or-later
#include "gradestack.h"
#include "assets/model/assetcommand.hpp"
#include "core.h"
#include "doc/docundostack.hpp"
#include "doc/kdenlivedoc.h"
#include "effects/effectstack/model/effectitemmodel.hpp"
#include "effects/effectstack/model/effectstackmodel.hpp"
#include "mainwindow.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/qmltypes/thumbnailprovider.h"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"
#include "undohelper.hpp"

#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include <favor-cut/track.h>

#include <KLocalizedString>
#include <QApplication>
#include <QElapsedTimer>
#include <QPointer>
#include <QThreadPool>
#include <QUrl>

static const QString GRADE = QStringLiteral("favor_grade");
static const QString VALUE = QStringLiteral("grade");
namespace fg = favor::grade;

static std::shared_ptr<TimelineItemModel> timeline()
{
    TimelineWidget *t = pCore->window() ? pCore->window()->getCurrentTimeline() : nullptr;
    return t ? t->model() : nullptr;
}

static int clipToGrade()
{
    const auto m = timeline();
    if (!m) {
        return -1;
    }
    for (int i = m->getTracksCount() - 1; i >= 0; --i) {
        const int track = m->getTrackIndexFromPosition(i);
        if (!m->isAudioTrack(track)) {
            const int id = m->getClipByPosition(track, pCore->getMonitorPosition());
            if (id > -1) {
                return id;
            }
        }
    }
    for (int id : pCore->window()->getCurrentTimeline()->controller()->selection()) {
        if (m->isClip(id) && !m->isAudioTrack(m->getItemTrackId(id))) {
            return id;
        }
    }
    return -1;
}

/// A still node with these values.
static fg::Moving still(const fg::Node &n)
{
    fg::Moving m;
    m.base = n;
    return m;
}

static int frameOf(const std::shared_ptr<TimelineItemModel> &t, int clip, int at)
{
    return t->getClipIn(clip) + qBound(0, at - t->getClipPosition(clip), t->getClipPlaytime(clip) - 1);
}

static QString nameIn(const QString &text)
{
    for (const QString &t : text.split(QLatin1Char(' '))) {
        if (t.startsWith(QLatin1String("name:"))) {
            return QUrl::fromPercentEncoding(t.mid(5).toLatin1());
        }
    }
    return {};
}

static QString put(const fg::Moving &node, const QString &name)
{
    QString text = QString::fromStdString(fg::write(node));
    if (!name.isEmpty()) {
        text = QStringLiteral("name:") + QString::fromLatin1(QUrl::toPercentEncoding(name)) + (text.isEmpty() ? QString() : QStringLiteral(" ") + text);
    }
    return text;
}

GradeStack *GradeStack::self()
{
    static QPointer<GradeStack> s;
    if (!s) {
        s = new GradeStack;
    }
    return s;
}

GradeStack::GradeStack()
    : QObject(qApp)
{
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (!m_held) {
            read();
        }
        // What moves by itself is seen moving in the palettes too.
        const bool moving = std::any_of(m_nodes.cbegin(), m_nodes.cend(), [](const Item &i) { return !i.film.still(); });
        m_watch.setInterval(moving ? 40 : 120);
    });
    m_watch.start(120);
    if (Monitor *m = pCore->monitorManager()->projectMonitor()) {
        connect(m, &Monitor::frameUpdated, this, [this](const QImage &i) {
            m_shown = i.scaled(480, 480, Qt::KeepAspectRatio, Qt::FastTransformation).convertToFormat(QImage::Format_RGBA8888);
            Q_EMIT pictureChanged();
        });
    }
}

std::shared_ptr<EffectStackModel> GradeStack::stack(int clip) const
{
    const auto m = timeline();
    return m && m->isClip(clip) ? m->getClipEffectStackModel(clip) : nullptr;
}

static QList<GradeStack::Item> itemsOf(const std::shared_ptr<EffectStackModel> &stack)
{
    QList<GradeStack::Item> out;
    for (int i = 0; stack && i < stack->rowCount(); ++i) {
        const auto e = std::dynamic_pointer_cast<EffectItemModel>(stack->getEffectStackRow(i));
        if (e && e->getAssetId() == GRADE) {
            GradeStack::Item item;
            item.effect = e;
            item.text = QString::fromUtf8(e->filter().get("grade"));
            item.on = e->isAssetEnabled();
            out << item;
        }
    }
    return out;
}

void GradeStack::read()
{
    const int clip = clipToGrade();
    const bool other = clip != m_clip;
    QList<Item> now = itemsOf(stack(clip));
    bool same = !other && now.size() == m_nodes.size();
    const auto model = timeline();
    const int at = model && model->isClip(clip) ? frameOf(model, clip, pCore->getMonitorPosition()) : 0;
    const bool moved = at != m_frame;
    m_frame = at;
    for (int i = 0; i < now.size(); ++i) {
        const Item *old = i < m_nodes.size() ? &m_nodes.at(i) : nullptr;
        if (old && old->text == now.at(i).text) {
            now[i].film = old->film;
            now[i].name = old->name;
        } else {
            now[i].film = fg::readMoving(now.at(i).text.toStdString());
            now[i].name = nameIn(now.at(i).text);
        }
        now[i].node = now.at(i).film.at(at);
        same = same && !(moved && !now.at(i).film.still());
        same = same && old && old->effect == now.at(i).effect && old->text == now.at(i).text && old->on == now.at(i).on;
    }
    if (!same) {
        if (m_highlight && (other || now.size() != m_nodes.size())) {
            highlight(false);
        }
        m_nodes = now;
        m_clip = clip;
        if (other) {
            m_current = now.size() - 1;
        } else if (m_wanted >= 0) {
            m_current = m_wanted;
        }
        m_wanted = -1;
        m_current = qBound(now.isEmpty() ? -1 : 0, m_current, int(now.size()) - 1);
    }
    const auto t = timeline();
    QString key;
    if (t && t->isClip(clip)) {
        const int into = qBound(0, pCore->getMonitorPosition() - t->getClipPosition(clip), t->getClipPlaytime(clip) - 1);
        const int step = qMax(1, qRound(pCore->getCurrentFps())); // one picture a second is enough
        const int frame = t->getClipIn(clip) + into / step * step;
        key = t->getClipBinId(clip) + QLatin1Char('#') + QString::number(frame);
        if (key != m_sourceKey) {
            m_sourceKey = key;
            Favor::clipPicture(t->getClipBinId(clip), frame, this, [this, key](const QImage &i) {
                if (key == m_sourceKey && !i.isNull()) {
                    m_source = i;
                    Q_EMIT pictureChanged();
                }
            });
        }
    }
    if (other) {
        Q_EMIT clipChanged();
    }
    if (!same) {
        Q_EMIT changed();
    }
}

GradeStack::Node GradeStack::node() const
{
    return m_current >= 0 && m_current < m_nodes.size() ? m_nodes.at(m_current).node : Node();
}

void GradeStack::write(int i, const fg::Moving &value, const QString &name, bool alone)
{
    if (i < 0 || i >= m_nodes.size()) {
        return;
    }
    Item &item = m_nodes[i];
    const QString text = put(value, name);
    if (text == item.text) {
        return;
    }
    for (int row = 0; row < item.effect->rowCount(); ++row) {
        const QModelIndex ix = item.effect->index(row, 0);
        if (item.effect->data(ix, AssetParameterModel::NameRole).toString() == VALUE) {
            if (alone) { // a step of its own, not one with the drag before it
                pCore->currentDoc()->commandStack()->beginMacro(i18nc("undo", "Change color node"));
            }
            pCore->pushUndo(new AssetCommand(item.effect, ix, text));
            if (alone) {
                pCore->currentDoc()->commandStack()->endMacro();
            }
            break;
        }
    }
    item.text = text;
    item.film = value;
    item.node = value.at(m_frame);
    item.name = name;
}

void GradeStack::change(const std::function<void(Node &)> &f)
{
    if (m_clip < 0) {
        return;
    }
    if (m_nodes.isEmpty()) {
        add();
        if (m_nodes.isEmpty()) {
            return;
        }
    }
    Node n = node();
    f(n);
    auto film = m_nodes.at(m_current).film;
    film.unfollow(n, m_frame);
    film.put(m_frame, n);
    write(m_current, film, m_nodes.at(m_current).name);
    Q_EMIT changed();
}

void GradeStack::hold(bool on)
{
    m_held = on;
}

void GradeStack::select(int node)
{
    if (node != m_current && node >= 0 && node < m_nodes.size()) {
        const bool shown = m_highlight;
        highlight(false);
        m_current = node;
        highlight(shown);
        Q_EMIT changed();
    }
}

void GradeStack::step(const QString &name, const std::function<void()> &f)
{
    const auto undo = pCore->currentDoc()->commandStack();
    undo->beginMacro(name);
    f();
    undo->endMacro();
    read();
}

int GradeStack::add(const Node &value, const QString &name)
{
    const auto s = stack(m_clip);
    if (!s) {
        return -1;
    }
    const int after = m_current;
    const int row = after >= 0 && after < m_nodes.size() ? m_nodes.at(after).effect->row() + 1 : -1;
    step(i18nc("undo", "Add color node"), [&]() {
        if (!s->appendEffect(GRADE)) {
            return;
        }
        const auto items = itemsOf(s);
        if (row >= 0 && items.size() > 1 && items.last().effect->row() != row) {
            s->moveEffect(row, items.last().effect);
        }
        m_wanted = after + 1;
        read();
        write(m_current, still(value), name);
    });
    Q_EMIT changed();
    return m_current;
}

void GradeStack::remove(int i)
{
    const auto s = stack(m_clip);
    if (s && i >= 0 && i < m_nodes.size()) {
        highlight(false);
        m_wanted = i <= m_current ? qMax(0, m_current - 1) : m_current;
        s->removeEffect(m_nodes.at(i).effect);
        read();
    }
}

void GradeStack::toggle(int i)
{
    if (i < 0 || i >= m_nodes.size()) {
        return;
    }
    Fun undo = []() { return true; };
    Fun redo = []() { return true; };
    m_nodes.at(i).effect->markEnabled(!m_nodes.at(i).on, undo, redo);
    pCore->pushUndo(undo, redo, i18nc("undo", "Switch color node"));
    read();
}

void GradeStack::toggleAll()
{
    const bool any = std::any_of(m_nodes.cbegin(), m_nodes.cend(), [](const Item &i) { return i.on; });
    Fun undo = []() { return true; };
    Fun redo = []() { return true; };
    for (const Item &i : std::as_const(m_nodes)) {
        if (i.on == any) {
            i.effect->markEnabled(!any, undo, redo);
        }
    }
    if (!m_nodes.isEmpty()) {
        pCore->pushUndo(undo, redo, i18nc("undo", "Switch color node"));
        read();
    }
}

void GradeStack::move(int from, int to)
{
    const auto s = stack(m_clip);
    if (!s || from == to || from < 0 || to < 0 || from >= m_nodes.size() || to >= m_nodes.size()) {
        return;
    }
    // The stack counts places as they are before the move.
    const int row = m_nodes.at(to).effect->row() + (to > from ? 1 : 0);
    m_wanted = to;
    s->moveEffect(row, m_nodes.at(from).effect);
    read();
}

void GradeStack::rename(int i, const QString &name)
{
    if (i >= 0 && i < m_nodes.size()) {
        write(i, m_nodes.at(i).film, name.trimmed(), true);
        Q_EMIT changed();
    }
}

void GradeStack::reset(int i)
{
    if (i >= 0 && i < m_nodes.size()) {
        write(i, fg::Moving(), m_nodes.at(i).name, true);
        Q_EMIT changed();
    }
}

void GradeStack::resetAll()
{
    const auto s = stack(m_clip);
    if (s && !m_nodes.isEmpty()) {
        highlight(false);
        step(i18nc("undo", "Reset all color nodes"), [&]() {
            for (const Item &i : std::as_const(m_nodes)) {
                s->removeEffect(i.effect);
            }
        });
    }
}

void GradeStack::highlight(bool on)
{
    on = on && m_current >= 0 && m_current < m_nodes.size();
    if (on == m_highlight) {
        return;
    }
    m_highlight = on;
    if (m_current >= 0 && m_current < m_nodes.size()) {
        m_nodes.at(m_current).effect->filter().set("_show", on ? 1 : 0);
        pCore->refreshProjectMonitorOnce();
    }
    Q_EMIT changed();
}

QStringList GradeStack::grade() const
{
    QStringList out;
    for (const Item &i : m_nodes) {
        out << put(still(i.node), i.name);
    }
    return out;
}

// --- In time ------------------------------------------------------------------------------------

const fg::Moving &GradeStack::film() const
{
    static const fg::Moving none;
    return m_current >= 0 && m_current < m_nodes.size() ? m_nodes.at(m_current).film : none;
}

std::pair<int, int> GradeStack::range() const
{
    const auto t = timeline();
    if (!t || !t->isClip(m_clip)) {
        return {0, 0};
    }
    const int in = t->getClipIn(m_clip);
    return {in, in + t->getClipPlaytime(m_clip) - 1};
}

void GradeStack::toggleKey()
{
    if (m_nodes.isEmpty()) {
        change([](Node &) {});
    }
    if (m_current < 0 || m_current >= m_nodes.size()) {
        return;
    }
    auto f = film();
    if (f.keyAt(m_frame)) {
        const Node here = f.set(m_frame);
        std::erase_if(f.keys, [this](const auto &k) { return k.first == m_frame; });
        if (f.keys.empty()) {
            f.base = here;
        }
    } else {
        f.key(m_frame, f.set(m_frame));
    }
    write(m_current, f, m_nodes.at(m_current).name, true);
    Q_EMIT changed();
}

void GradeStack::moveKey(int from, int to)
{
    auto f = film();
    if (from == to || !f.keyAt(from) || m_current < 0) {
        return;
    }
    const Node n = f.set(from);
    std::erase_if(f.keys, [from](const auto &k) { return k.first == from; });
    f.key(to, n);
    write(m_current, f, m_nodes.at(m_current).name, true);
    Q_EMIT changed();
}

void GradeStack::clearKeys()
{
    auto f = film();
    if (!f.keys.empty()) {
        f.base = f.set(m_frame);
        f.keys.clear();
        write(m_current, f, m_nodes.at(m_current).name, true);
        Q_EMIT changed();
    }
}

void GradeStack::clearTrack()
{
    auto f = film();
    if (!f.track.empty()) {
        // The window stays where it is seen now.
        Node n = f.at(m_frame);
        f.track.clear();
        if (f.keys.empty()) {
            f.base = n;
        }
        write(m_current, f, m_nodes.at(m_current).name, true);
        Q_EMIT changed();
    }
}

void GradeStack::seek(int frame)
{
    const auto t = timeline();
    if (t && t->isClip(m_clip)) {
        const auto [in, out] = range();
        pCore->window()->getCurrentTimeline()->controller()->setPosition(t->getClipPosition(m_clip) + qBound(in, frame, out) - in);
        read();
    }
}

void GradeStack::seekKey(int way)
{
    const auto &keys = film().keys;
    if (way > 0) {
        for (const auto &k : keys) {
            if (k.first > m_frame) {
                return seek(k.first);
            }
        }
    } else {
        for (auto k = keys.rbegin(); k != keys.rend(); ++k) {
            if (k->first < m_frame) {
                return seek(k->first);
            }
        }
    }
}

void GradeStack::stopTracking()
{
    if (m_stop) {
        *m_stop = true;
    }
}

void GradeStack::track(int way)
{
    const auto t = timeline();
    if (m_tracking || !t || !t->isClip(m_clip) || node().shape == Node::None || m_current < 0) {
        return;
    }
    const auto bin = pCore->projectItemModel()->getClipByBinID(t->getClipBinId(m_clip));
    const double speed = t->getClipSpeed(m_clip);
    if (!bin || bin->url().isEmpty() || speed <= 0) {
        Q_EMIT lost(i18n("Only the window of a film that runs forwards can follow it"));
        return;
    }
    const auto [in, out] = range();
    const Node window = node();
    const int from = m_frame, to = way > 0 ? out : in;
    const QString file = bin->url();
    m_before = film();
    m_from = m_frame;
    m_taken = 0;
    m_stop = std::make_shared<std::atomic_bool>(false);
    m_tracking = true;
    Q_EMIT changed();
    const QPointer<GradeStack> me(this);
    const auto stop = m_stop;
    QThreadPool::globalInstance()->start([=]() {
        namespace ft = favor::track;
        // The film is read here once more, small: the monitor goes on with its own work.
        Mlt::Profile profile;
        profile.get_profile()->width = pCore->getProjectProfile().width();
        profile.get_profile()->height = pCore->getProjectProfile().height();
        profile.set_frame_rate(pCore->getProjectProfile().frame_rate_num(), pCore->getProjectProfile().frame_rate_den());
        profile.set_sample_aspect(pCore->getProjectProfile().sample_aspect_num(), pCore->getProjectProfile().sample_aspect_den());
        profile.set_display_aspect(pCore->getProjectProfile().display_aspect_num(), pCore->getProjectProfile().display_aspect_den());
        profile.set_explicit(1);
        Mlt::Producer film(profile, nullptr, file.toUtf8().constData());
        const int H = 360, W = qRound(H * profile.dar() / 2) * 2;
        const auto look = [&](int frame) -> ft::Sizes {
            film.seek(qRound(frame * speed));
            std::unique_ptr<Mlt::Frame> f(film.get_frame());
            int w = W, h = H;
            mlt_image_format format = mlt_image_yuv420p;
            const uint8_t *image = f && f->is_valid() ? f->get_image(format, w, h) : nullptr;
            return image && format == mlt_image_yuv420p && w > 32 && h > 32 ? ft::Sizes(image, w, h, w) : ft::Sizes();
        };
        QList<fg::Moving::Track> steps;
        QString why;
        const auto tell = [&](bool end) {
            QMetaObject::invokeMethod(qApp, [me, steps, way, end, why]() {
                if (me && me->m_tracking) {
                    me->take(way, steps);
                    if (end) {
                        me->m_tracking = false;
                        if (!why.isEmpty()) {
                            Q_EMIT me->lost(why);
                        }
                        Q_EMIT me->changed();
                    }
                }
            });
            steps.clear();
        };
        Node n = window;
        ft::Sizes was = film.is_valid() ? look(from) : ft::Sizes();
        // The way of everything since a picture that is remembered: from it small errors are put right.
        const auto held = [&n](const ft::Sizes &s) {
            const fg::Window place(n, s.level.front().w, s.level.front().h);
            return ft::points(s.level.front(), [&place, &n](float x, float y) { return (place(int(x), int(y)) > 0.5f) != n.shapeInvert; });
        };
        ft::Grey old = was.level.empty() ? ft::Grey() : was.level.front();
        std::vector<ft::Point> points = was.level.empty() ? std::vector<ft::Point>() : held(was);
        Node then = n;
        ft::Move whole;
        QElapsedTimer since;
        since.start();
        for (int f = from + way; !*stop && (way > 0 ? f <= to : f >= to); f += way) {
            ft::Sizes now = was.level.empty() ? ft::Sizes() : look(f);
            if (now.level.empty()) {
                why = i18n("The film could not be read");
                break;
            }
            const double w = now.level.front().w, h = now.level.front().h;
            const fg::Window place(n, int(w), int(h));
            const auto by = ft::follow(was, now, [&place, &n](float x, float y) { return (place(int(x), int(y)) > 0.5f) != n.shapeInvert; });
            if (!by) {
                why = i18n("What the window follows was lost");
                break;
            }
            whole = ft::then(whole, *by);
            const auto better = ft::exact(old, now.level.front(), points, whole);
            if (better) {
                whole = *better;
            }
            const auto at = whole({float(then.x * w), float(then.y * h)});
            n.x = float(at.x / w);
            n.y = float(at.y / h);
            n.w = then.w * float(whole.size());
            n.h = then.h * float(whole.size());
            n.turn = then.turn + float(whole.turn());
            if (!better) { // it looks otherwise by now: this is what is remembered from here on
                old = now.level.front();
                points = held(now);
                then = n;
                whole = {};
            }
            steps << fg::Moving::Track{(n.x - window.x) * 100, (n.y - window.y) * 100, n.w / window.w, n.turn - window.turn};
            was = std::move(now);
            if (since.elapsed() > 60) {
                tell(false);
                since.restart();
            }
        }
        tell(true);
    });
}

/// Frames that have been followed since the last time; all of one following is one step of undo.
void GradeStack::take(int way, const QList<fg::Moving::Track> &steps)
{
    if (steps.isEmpty() || m_current < 0 || m_current >= m_nodes.size()) {
        return;
    }
    auto f = film();
    const auto start = m_before.taken(m_from);
    if (f.track.empty()) {
        f.from = m_from;
        f.track = {start};
    }
    for (; m_from < f.from; --f.from) { // what lies between an older track and this one
        f.track.insert(f.track.begin(), f.track.front());
    }
    while (m_from - f.from >= int(f.track.size())) {
        f.track.push_back(f.track.back());
    }
    for (const auto &s : steps) {
        const fg::Moving::Track all{start.x + s.x, start.y + s.y, start.size * s.size, start.turn + s.turn};
        m_taken += way;
        const int at = m_from + m_taken - f.from;
        if (at < 0) {
            f.track.insert(f.track.begin(), all);
            f.from -= 1;
        } else if (at >= int(f.track.size())) {
            f.track.push_back(all);
        } else {
            f.track[at] = all;
        }
    }
    write(m_current, f, m_nodes.at(m_current).name);
    seek(m_from + m_taken);
    Q_EMIT changed();
}

QStringList GradeStack::gradeOf(int clip)
{
    const auto m = timeline();
    QStringList out;
    if (m && m->isClip(clip)) {
        // As the clip is in its middle; what moves is not told here.
        const int middle = m->getClipIn(clip) + m->getClipPlaytime(clip) / 2;
        for (const Item &i : itemsOf(m->getClipEffectStackModel(clip))) {
            if (i.on) {
                out << put(still(fg::readMoving(i.text.toStdString()).at(middle)), nameIn(i.text));
            }
        }
    }
    return out;
}

void GradeStack::apply(const QStringList &nodes, bool replace)
{
    const auto s = stack(m_clip);
    if (!s || nodes.isEmpty()) {
        return;
    }
    highlight(false);
    step(i18nc("undo", "Apply grade"), [&]() {
        if (replace) {
            const auto old = m_nodes;
            for (const Item &i : old) {
                s->removeEffect(i.effect);
            }
            read();
        }
        for (const QString &text : nodes) {
            const Node n = fg::readMoving(text.toStdString()).at(0);
            // An untouched node is taken instead of a new one.
            if (!replace && m_current >= 0 && node() == Node()) {
                write(m_current, still(n), nameIn(text));
            } else {
                add(n, nameIn(text));
            }
        }
    });
    Q_EMIT changed();
}

QImage GradeStack::graded(const QImage &from, const QList<Node> &nodes)
{
    QImage out = from.convertToFormat(QImage::Format_RGBA8888);
    for (const Node &n : nodes) {
        const fg::Colour colour(n);
        const fg::Window window(n, out.width(), out.height());
        for (int y = 0; y < out.height(); ++y) {
            uchar *p = out.scanLine(y);
            for (int x = 0; x < out.width(); ++x, p += 4) {
                const float in[3] = {p[0] / 255.f, p[1] / 255.f, p[2] / 255.f};
                float c[3];
                colour(in, c);
                const float a = colour.key(in) * window(x, y);
                for (int i = 0; i < 3; ++i) {
                    p[i] = uchar(std::clamp((in[i] + (c[i] - in[i]) * a) * 255 + 0.5f, 0.f, 255.f));
                }
            }
        }
    }
    return out;
}

void Favor::clipPicture(const QString &binId, int frame, QObject *who, const std::function<void(const QImage &)> &then)
{
    static ThumbnailProvider maker;
    static auto *pool = []() {
        auto *p = new QThreadPool(qApp);
        p->setMaxThreadCount(3);
        return p;
    }();
    QPointer<QObject> to(who);
    pool->start([binId, frame, to, then]() {
        QSize size;
        const QImage i = maker.requestImage(binId + QStringLiteral("/#") + QString::number(frame), &size, {});
        QMetaObject::invokeMethod(qApp, [to, then, i]() {
            if (to) {
                then(i);
            }
        });
    });
}
