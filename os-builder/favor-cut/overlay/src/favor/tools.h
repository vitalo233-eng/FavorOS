// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

class KActionCollection;
class QAction;
class QMenu;
class QSlider;

/** The strip above the timeline: what the hand does there, the ways of putting a clip in, the magnet, marks, and how
 *  much time is seen. All of it are the actions of the program, so keys and menus say the same. */
class TimelineTools : public Living
{
    Q_OBJECT
public:
    enum Id { Options, Select, Trim, Blade, Slip, Spacer, Insert, Overwrite, Replace, Snap, Mark, Mix, Fit, Less, More, Scale, None };
    /// `view` is filled with everything else when it is about to be shown; `scale` is the slider that rules the timeline.
    TimelineTools(KActionCollection *actions, QMenu *view, QSlider *scale, QWidget *parent);
    QRectF place(Id id) const;
    QSize sizeHint() const override { return {900, 40}; }
    QSize minimumSizeHint() const override { return {240, 40}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    bool event(QEvent *) override;

private:
    QAction *action(Id id) const;
    QList<Id> middle() const;
    Id at(const QPointF &p) const;
    QString tip(Id id) const;
    void paintSign(QPainter &p, Id id, const QColor &ink, double on, double warm);
    void scaleTo(double x);
    void marks();
    KActionCollection *m_actions;
    QMenu *m_view;
    QSlider *m_scale;
    Id m_hover = None, m_press = None;
    QTimer m_look;
    quint64 m_state = 0;
};
