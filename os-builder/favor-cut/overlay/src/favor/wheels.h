// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QPointF>
#include <QTimer>
#include <QWidget>
#include <array>
#include <memory>

class AssetParameterModel;
class QLabel;

/** Lift, gamma and gain as three wheels with a master roller under each: the primary correction of
 *  the picture under the playhead (else of the selected clip). The effect appears with the first touch. */
class ColorWheels : public QWidget
{
    Q_OBJECT
public:
    explicit ColorWheels(QWidget *parent = nullptr);
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    using Rgb = std::array<double, 3>;
    struct Place
    {
        QRectF whole, ring, roller, reset, values;
    };
    std::array<Rgb, 3> m_value;
    std::array<double, 3> m_roll{};
    QTimer m_watch;
    int m_clip = -1;
    int m_drag = -1; // wheel * 2 + (roller ? 1 : 0)
    int m_hover = -1;
    QPointF m_last;

    Place place(int i) const;
    int hit(const QPointF &p, bool *reset = nullptr) const;
    std::shared_ptr<AssetParameterModel> effect(bool make);
    void read();
    void write(int i, const Rgb &v);
};
