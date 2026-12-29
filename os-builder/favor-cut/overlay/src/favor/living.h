// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "favortheme.h"

#include <QElapsedTimer>
#include <QHash>
#include <QTimer>
#include <QWidget>
#include <cmath>

/** A widget whose drawing goes smoothly to where things belong. Its paint function asks `glide(key, target)` for every
 *  number it draws; while some have not arrived, the next frame follows by itself. */
class Living : public QWidget
{
public:
    explicit Living(QWidget *parent = nullptr)
        : QWidget(parent)
    {
        m_next.setSingleShot(true);
        m_next.setTimerType(Qt::PreciseTimer);
        connect(&m_next, &QTimer::timeout, this, [this]() { update(); });
    }

protected:
    /// To be made at the beginning of a paint function.
    class Frame
    {
    public:
        explicit Frame(Living *w)
            : m_w(w)
        {
            const qint64 ms = w->m_clock.isValid() ? w->m_clock.elapsed() : 16;
            w->m_clock.start();
            // After a rest the first step is a small one.
            w->m_dt = w->m_busy ? qMin(ms, qint64(50)) / 1000.0 : 0.016;
            w->m_busy = false;
        }
        ~Frame()
        {
            if (m_w->m_busy) {
                m_w->m_next.start(8);
            }
        }

    private:
        Living *m_w;
    };

    /// `half` is the time in which half of the way is made.
    double glide(quint64 key, double target, double half = 0.045)
    {
        return glideFrom(key, target, target, half);
    }
    double glideFrom(quint64 key, double start, double target, double half = 0.045)
    {
        if (!Favor::tokens().animations) {
            return target;
        }
        auto it = m_now.find(key);
        if (it == m_now.end()) {
            it = m_now.insert(key, start);
        }
        double &v = it.value();
        v += (target - v) * (1 - std::exp2(-m_dt / half));
        if (std::abs(target - v) < m_fine) {
            v = target;
        } else {
            m_busy = true;
        }
        return v;
    }
    /// The hand holds it: no delay.
    void hold(quint64 key, double value) { m_now.insert(key, value); }
    void forget(quint64 key) { m_now.remove(key); }
    void forgetAll() { m_now.clear(); }
    /// Something moves without an end of its own.
    void goOn() { m_busy = m_busy || Favor::tokens().animations; }
    double seconds() const { return m_dt; }
    double m_fine = 0.002;

private:
    friend class Frame;
    QHash<quint64, double> m_now;
    QElapsedTimer m_clock;
    QTimer m_next;
    double m_dt = 0.016;
    bool m_busy = false;
};
