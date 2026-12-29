// The frame follows the main face of a clip: found by a tool of the engine, moved as a calm hand moves a camera.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QMap>
#include <QObject>
#include <QProcess>
#include <QSizeF>

class Reframe : public QObject
{
    Q_OBJECT
public:
    explicit Reframe(QObject *parent = nullptr);
    /// from, to: frames of the clip as it is played; speed: of the clip.
    void start(const QString &file, int from, int to, double speed);
    void stop();
    bool running() const { return m_tool.state() != QProcess::NotRunning; }
    double progress() const { return m_progress; }
    /// Where the picture has to lie in a frame of this size, for the frames where its way bends. zoom: at least as large as this.
    QMap<int, QRectF> way(const QSizeF &frame, double zoom) const;

Q_SIGNALS:
    void changed();
    /// why: nothing when all is well.
    void done(const QString &why);

private:
    struct Seen
    {
        int frame;
        bool here;
        double x, y, h;
    };
    void take();
    QProcess m_tool;
    QByteArray m_rest;
    QList<Seen> m_seen;
    QSizeF m_film;
    int m_from = 0, m_to = 0;
    double m_progress = 0;
    bool m_stopped = false;
};
