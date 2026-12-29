// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QElapsedTimer>
#include <QHash>
#include <QModelIndex>
#include <QRect>
#include <QStyleOptionViewItem>
#include <QTimer>

class QPainter;

/** Clips of the media pool as big pictures: they rise under the pointer, show the frame it stands on,
 *  and come in softly when they are new. */
class ClipTiles : public QObject
{
    Q_OBJECT
public:
    struct Places
    {
        QRect picture, sound, video; // where only the sound or only the picture may be taken from
    };
    explicit ClipTiles(QObject *parent = nullptr);
    Places paint(QPainter *p, const QStyleOptionViewItem &o, const QModelIndex &i, const QImage &sound, const QImage &video, const QImage &zones);
    /// The line under the picture.
    static QRect name(const QRect &tile);
    static QRect picture(const QRect &tile);
    /// The size of a tile, for as many as go into the width side by side.
    static QSize tile(int width, int wanted);

private:
    double glide(quintptr item, int what, double start, double target, double half);
    struct Value
    {
        double now;
        qint64 at;
    };
    QHash<QPair<quintptr, int>, Value> m_values;
    QElapsedTimer m_clock;
    QTimer m_next;
};
