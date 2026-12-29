// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <favor-cut/sound.h>
#include <functional>
#include <vector>

/** The curve of the equaliser: six points to be pulled, the living spectrum of the sound behind them, and on the right
 *  how much the compressor takes at this moment. */
class SoundCurve : public Living
{
    Q_OBJECT
public:
    using Sound = favor::sound::Sound;
    explicit SoundCurve(QWidget *parent = nullptr);
    void setSound(const Sound &s);
    /// Where the filter leaves what it plays; may be nothing.
    void setTap(const std::function<favor::sound::Tap *()> &tap) { m_tap = tap; }
    bool held() const { return m_press >= 0; }

Q_SIGNALS:
    void changed(const favor::sound::Sound &s);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    QRectF field() const;
    double xOf(double freq) const;
    double freqAt(double x) const;
    double yOf(double dB) const;
    double dBAt(double y) const;
    QPointF pointOf(int i) const;
    int at(const QPointF &p) const;
    void listen();
    Sound m_sound, m_shown;
    std::function<favor::sound::Tap *()> m_tap;
    std::vector<double> m_bars, m_window;
    uint32_t m_heard = 0;
    double m_less = 0;
    int m_hover = -1, m_press = -1;
    QPointF m_grip;
    QTimer m_look;
};
