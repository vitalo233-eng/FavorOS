// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

class MainWindow;

namespace Favor {
/// The window with all films again, over the open one.
void openStart(MainWindow *w);
}

/** The lower right corner of the window, as in Resolve: a house for all films, a wheel for the settings of this one. */
class Corner : public Living
{
    Q_OBJECT
public:
    explicit Corner(MainWindow *w, QWidget *parent = nullptr);
    QSize sizeHint() const override { return {92, 40}; }
    QRectF place(int i) const { return {double(i) * 46 + 4, 2, 40, 36}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    bool event(QEvent *) override;

private:
    int at(const QPointF &p) const;
    MainWindow *m_window;
    int m_hover = -1, m_down = -1;
};
