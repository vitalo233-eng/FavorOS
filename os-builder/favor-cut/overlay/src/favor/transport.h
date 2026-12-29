// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <functional>

/** The buttons under a picture: to the beginning, back, stop, play, to the end, round and round. They stand in the
 *  middle of the bar they lie on, whatever is beside them. */
class Transport : public Living
{
    Q_OBJECT
public:
    static constexpr int STEP = 32;
    enum Part { Start, Back, Stop, Play, End, Loop, None };
    QRectF place(Part part) const;
    struct Hands
    {
        std::function<double()> speed; // 0 when it stands
        std::function<bool()> looping;
        std::function<void()> start, back, stop, play, end, loop, menu;
    };
    Transport(const Hands &hands, QWidget *parent);
    QSize sizeHint() const override { return {6 * STEP, 30}; }
    QSize minimumSizeHint() const override { return {3 * STEP, 30}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    void leaveEvent(QEvent *) override;
    bool event(QEvent *) override;

private:
    QList<Part> shown() const;
    Part at(const QPointF &p) const;
    QString tip(Part part) const;
    Hands m_hands;
    Part m_hover = None, m_press = None;
    double m_speed = 0, m_beat = 0;
    QTimer m_look;
};

/** The loudness of what is heard, lying: jumps up, sinks slowly, keeps the highest for a while. */
class LevelBar : public Living
{
    Q_OBJECT
public:
    explicit LevelBar(QWidget *parent);
    void setAudioValues(const QVector<double> &dB);
    QSize sizeHint() const override { return {112, 30}; }
    QSize minimumSizeHint() const override { return {60, 30}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;

private:
    QVector<double> m_levels, m_shown, m_peaks, m_held;
    bool m_clipped = false;
    QTimer m_silence;
};
