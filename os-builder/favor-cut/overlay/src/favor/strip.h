// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <QElapsedTimer>
#include <favor-cut/sound.h>
#include <functional>

class QLineEdit;

/** One channel of the mixer: what works on its sound, panorama, volume, level, and the three buttons. It only shows
 *  and moves; the sound itself is in the hands it is given. */
class MixStrip : public Living
{
    Q_OBJECT
public:
    struct Hands
    {
        std::function<double()> gain, pan; // dB; -50…50
        std::function<void(double)> setGain, setPan;
        std::function<bool()> muted, solo, armed;
        std::function<void()> mute, listen, arm, effects;
        std::function<QStringList()> chain; // names of the effects
        std::function<favor::sound::Sound()> sound;
        std::function<void()> tune; // opens the equalizer
        bool percent = false;               // the volume is that of the microphone
    };
    MixStrip(const QString &tag, bool master, const Hands &hands, QWidget *parent);
    void setName(const QString &name);
    void setLevels(const QVector<double> &dB);
    void setPercent(bool on);
    QSize sizeHint() const override { return {92, 420}; }
    QSize minimumSizeHint() const override { return {92, 190}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void resizeEvent(QResizeEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    enum Part { None, Curve, Chain, Pan, Gain, Solo, Record, Mute, Fader, Meter };
    Part at(const QPointF &p) const;
    void place();
    void type(bool take);
    void put(Part part, double v);
    double faderY(double gain) const;
    double gainAt(double y) const;
    QString m_tag, m_name;
    bool m_master;
    Hands m_hands;
    QRectF m_curve, m_chain, m_pan, m_gain, m_solo, m_rec, m_mute, m_title, m_fader, m_meter;
    QVector<double> m_levels, m_shown, m_peaks, m_held;
    bool m_clipped = false;
    Part m_hover = None, m_press = None;
    QPointF m_last;
    double m_value = 0;
    QStringList m_names;
    favor::sound::Sound m_sound;
    QTimer m_look;
    QLineEdit *m_edit;
};
