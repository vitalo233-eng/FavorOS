// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <favor-cut/grade.h>

#include <QImage>
#include <QObject>
#include <QTimer>
#include <atomic>
#include <functional>
#include <memory>

class EffectItemModel;
class EffectStackModel;

/** The colour nodes of the clip under the playhead (else of the selected clip), top track first. One node is one effect
 *  "favor_grade" of the clip; the pages and palettes of colour read and change them only through this class. */
class GradeStack : public QObject
{
    Q_OBJECT
public:
    using Node = favor::grade::Node;
    struct Item
    {
        std::shared_ptr<EffectItemModel> effect;
        QString text, name;
        favor::grade::Moving film;
        Node node; // as it is at the playhead
        bool on = true;
    };
    static GradeStack *self();

    int clip() const { return m_clip; }
    const QList<Item> &nodes() const { return m_nodes; }
    int current() const { return m_current; }
    /// The current node; a neutral one while the clip has none.
    Node node() const;
    /// Makes the first node when there is none. Changes made within three seconds are one step of undo.
    void change(const std::function<void(Node &)> &f);
    /// A drag begins or ends: until then the nodes are not read anew.
    void hold(bool on);
    void select(int node);
    /// Behind the current one. Returns its place.
    int add(const Node &node = {}, const QString &name = {});
    void remove(int node);
    void toggle(int node);
    void toggleAll();
    void move(int from, int to);
    void rename(int node, const QString &name);
    void reset(int node);
    void resetAll();
    /// Shows on the monitor what the key and the window of the current node take.
    void highlight(bool on);
    bool highlighted() const { return m_highlight; }
    /// The frame of the clip at the playhead, and the frames of it that are on the timeline.
    int frame() const { return m_frame; }
    std::pair<int, int> range() const;
    /// The current node in time.
    const favor::grade::Moving &film() const;
    /// A key at the playhead comes, or goes away.
    void toggleKey();
    void moveKey(int from, int to);
    void clearKeys();
    /// The playhead goes to a frame of the clip; to the next key in a direction.
    void seek(int frame);
    void seekKey(int way);
    /// The window follows what it holds, to the end of the clip (1) or to its beginning (-1).
    void track(int way);
    void stopTracking();
    bool tracking() const { return m_tracking; }
    void clearTrack();
    /// All nodes as they are now, for stills and for copying to another clip.
    QStringList grade() const;
    void apply(const QStringList &nodes, bool replace);

    /// The last picture of the timeline monitor, small; what goes into it, without the nodes.
    QImage shown() const { return m_shown; }
    QImage source() const { return m_source; }
    static QImage graded(const QImage &from, const QList<Node> &nodes);
    static QStringList gradeOf(int clip);

Q_SIGNALS:
    void changed();
    void clipChanged();
    void pictureChanged();
    /// Why the window could not follow.
    void lost(const QString &why);

private:
    GradeStack();
    std::shared_ptr<EffectStackModel> stack(int clip) const;
    void read();
    void write(int node, const favor::grade::Moving &film, const QString &name, bool alone = false);
    void take(int way, const QList<favor::grade::Moving::Track> &steps);
    void step(const QString &name, const std::function<void()> &f);
    int m_clip = -1, m_frame = 0, m_current = -1, m_wanted = -1;
    QString m_sourceKey;
    QList<Item> m_nodes;
    bool m_highlight = false, m_held = false, m_tracking = false;
    std::shared_ptr<std::atomic_bool> m_stop;
    favor::grade::Moving m_before; // tracking began, at which frame, and how far it has come
    int m_from = 0, m_taken = 0;
    QTimer m_watch;
    QImage m_shown, m_source;
};

/// Small pictures of clips without effects, made aside. `then` is called in the window's thread.
namespace Favor {
void clipPicture(const QString &binId, int frame, QObject *who, const std::function<void(const QImage &)> &then);
}
