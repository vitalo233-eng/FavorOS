// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"
#include "monitor/scopes/sharedframe.h"

#include <array>
#include <memory>
#include <vector>

/** What the picture of the monitor is made of: red, green and blue side by side, the same one over another, its colours
 *  round the wheel, and how much there is of each brightness. The traces fade like those of a tube. */
class ColorMeters : public Living
{
    Q_OBJECT
public:
    enum Mode { Parade, Waveform, Vector, Histogram, Modes };
    explicit ColorMeters(QWidget *parent = nullptr);
    ~ColorMeters() override;
    QSize sizeHint() const override { return {400, 300}; }
    QSize minimumSizeHint() const override { return {180, 150}; }
    void setMode(int mode);
    /// For the checks: the average of red, green and blue as the last trace has it, 0…1.
    std::array<double, 3> average() const;

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void showEvent(QShowEvent *) override;

private:
    struct Trace;
    void take(const SharedFrame &f);
    void work();
    QRectF tabRect(int i) const;
    QRectF field() const;
    std::shared_ptr<Trace> m_trace;
    SharedFrame m_last;
    int m_mode = Parade, m_hover = -1;
    double m_zoom = 1; // of the wheel of colours
    QPointF m_at{-1, -1};
    QTimer m_fade;
};
