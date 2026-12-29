// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "palette.h"

/** The primary correction of the current node: lift, gamma, gain and offset as wheels with a master roller under each,
 *  temperature, contrast and the like above them, saturation, shadows and the like below. */
class ColorWheels : public Palette
{
    Q_OBJECT
public:
    explicit ColorWheels(QWidget *parent = nullptr);
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

protected:
    void paintEvent(QPaintEvent *) override;
    void place() override;
    bool pressed(const QPointF &, Qt::KeyboardModifiers, Qt::MouseButton) override;
    void dragged(const QPointF &, Qt::KeyboardModifiers) override;
    void released() override;
    void hovered(const QPointF &) override;
    bool doubled(const QPointF &) override;
    void wheelEvent(QWheelEvent *) override;

private:
    struct Place
    {
        QRectF whole, ring, roller, reset, values;
    };
    std::array<Place, 4> m_places;
    std::array<double, 4> m_roll{};
    int m_drag = -1; // wheel * 2 + (roller ? 1 : 0)
    int m_hover = -1;
    QPointF m_last;

    int hit(const QPointF &p, bool *reset = nullptr) const;
    void paintWheel(QPainter &p, int i);
};
