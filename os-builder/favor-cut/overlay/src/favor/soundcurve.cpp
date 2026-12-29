// SPDX-License-Identifier: GPL-3.0-or-later
#include "soundcurve.h"

#include <QLocale>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <complex>

using favor::sound::Band;
using favor::sound::Biquad;
using favor::sound::Tap;

static constexpr double LOW = 20, HIGH = 20000, SPAN = 18, RATE = 48000;
static constexpr int FFT = 4096, BARS = 72;
enum : quint64 { FREQ = 1ull << 40, GAIN = 2ull << 40, WIDE = 3ull << 40, NEAR = 4ull << 40, WORKS = 5ull << 40, LESS = 6ull << 40, WORD = 7ull << 40 };

static QColor colourOf(int i)
{
    static const QColor c[] = {0xF87171, 0xFBBF24, 0x34D399, 0x38BDF8, 0x818CF8, 0xE879F9};
    return c[i];
}

SoundCurve::SoundCurve(QWidget *parent)
    : Living(parent)
    , m_bars(BARS, 0)
{
    setMouseTracking(true);
    m_window.resize(FFT);
    for (int i = 0; i < FFT; ++i) {
        m_window[i] = 0.5 - 0.5 * std::cos(2 * M_PI * i / (FFT - 1));
    }
    connect(&m_look, &QTimer::timeout, this, [this]() {
        if (isVisible()) {
            listen();
        }
    });
    m_look.start(33);
}

void SoundCurve::setSound(const Sound &s)
{
    if (!(s == m_sound)) {
        m_sound = s;
        update();
    }
}

QRectF SoundCurve::field() const
{
    return QRectF(rect()).adjusted(12, 4, -30, -18);
}

double SoundCurve::xOf(double freq) const
{
    const QRectF f = field();
    return f.left() + f.width() * std::log(freq / LOW) / std::log(HIGH / LOW);
}

double SoundCurve::freqAt(double x) const
{
    const QRectF f = field();
    return LOW * std::pow(HIGH / LOW, qBound(0.0, (x - f.left()) / f.width(), 1.0));
}

double SoundCurve::yOf(double dB) const
{
    const QRectF f = field();
    return f.center().y() - dB / SPAN * f.height() / 2;
}

double SoundCurve::dBAt(double y) const
{
    const QRectF f = field();
    return qBound(-SPAN, (f.center().y() - y) / (f.height() / 2) * SPAN, SPAN);
}

QPointF SoundCurve::pointOf(int i) const
{
    const Band &b = m_sound.band[i];
    const bool cut = b.kind == Band::LowCut || b.kind == Band::HighCut;
    return {xOf(b.freq), yOf(cut ? 0 : b.gain)};
}

int SoundCurve::at(const QPointF &p) const
{
    int best = -1;
    double near = 15;
    for (int i = 0; i < 6; ++i) {
        const QPointF d = pointOf(i) - p;
        const double far = std::hypot(d.x(), d.y());
        if (far < near) {
            near = far;
            best = i;
        }
    }
    return best;
}

void SoundCurve::listen()
{
    Tap *tap = m_tap ? m_tap() : nullptr;
    const uint32_t now = tap ? tap->at.load(std::memory_order_acquire) : m_heard;
    bool live = false;
    if (now != m_heard && now >= uint32_t(FFT)) {
        m_heard = now;
        live = true;
        std::vector<std::complex<double>> x(FFT);
        for (int i = 0; i < FFT; ++i) {
            x[i] = tap->v[(now - FFT + i) % Tap::SIZE].load(std::memory_order_relaxed) * m_window[i];
        }
        for (int i = 1, j = 0; i < FFT; ++i) {
            int bit = FFT >> 1;
            for (; j & bit; bit >>= 1) {
                j ^= bit;
            }
            j ^= bit;
            if (i < j) {
                std::swap(x[i], x[j]);
            }
        }
        for (int n = 2; n <= FFT; n <<= 1) {
            const std::complex<double> step = std::polar(1.0, -2 * M_PI / n);
            for (int i = 0; i < FFT; i += n) {
                std::complex<double> w = 1;
                for (int k = 0; k < n / 2; ++k, w *= step) {
                    const auto a = x[i + k], b = x[i + k + n / 2] * w;
                    x[i + k] = a + b;
                    x[i + k + n / 2] = a - b;
                }
            }
        }
        const double rate = tap->rate.load(std::memory_order_relaxed);
        for (int b = 0; b < BARS; ++b) {
            const double from = LOW * std::pow(HIGH / LOW, double(b) / BARS), to = LOW * std::pow(HIGH / LOW, double(b + 1) / BARS);
            const int first = qBound(1, int(from * FFT / rate), FFT / 2 - 1), last = qBound(first + 1, int(std::ceil(to * FFT / rate)), FFT / 2);
            double most = 0;
            for (int i = first; i < last; ++i) {
                most = qMax(most, std::abs(x[i]));
            }
            // From -84 dB to 0; the higher the tone, the quieter it is in nature: 3 dB more for every octave.
            const double dB = 20 * std::log10(most * 4 / FFT + 1e-9) + 3 * std::log2(std::sqrt(from * to) / 1000);
            const double level = qBound(0.0, (dB + 84) / 84, 1.0);
            m_bars[b] = level > m_bars[b] ? m_bars[b] + (level - m_bars[b]) * 0.6 : m_bars[b] + (level - m_bars[b]) * 0.18;
        }
        m_less = tap->less.load(std::memory_order_relaxed);
    } else {
        for (double &b : m_bars) {
            live |= b > 0.004;
            b *= 0.9;
        }
        live |= m_less < -0.05;
        m_less *= 0.85;
    }
    if (live) {
        update();
    }
}

static QString hertz(double f)
{
    return f < 1000 ? QStringLiteral("%1 Hz").arg(QLocale().toString(f, 'f', 0)) : QStringLiteral("%1 kHz").arg(QLocale().toString(f / 1000, 'f', f < 10000 ? 2 : 1));
}

void SoundCurve::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const QRectF f = field();
    p.setOpacity(isEnabled() ? 1 : 0.4);

    // Every number of the curve goes to its place by itself; the held one is under the hand at once.
    for (int i = 0; i < 6; ++i) {
        const Band &b = m_sound.band[i];
        Band &s = m_shown.band[i];
        const double half = m_press == i ? 0.008 : 0.05;
        s.kind = b.kind;
        s.on = b.on;
        s.freq = std::exp2(glide(FREQ + i, std::log2(b.freq), half));
        s.gain = glide(GAIN + i, b.gain, half);
        s.q = glide(WIDE + i, b.q, half);
    }

    p.setPen(QPen(t.border, 1));
    p.setBrush(t.field);
    p.drawRoundedRect(f.adjusted(0.5, 0.5, -0.5, -0.5), 8, 8);
    QPainterPath inside;
    inside.addRoundedRect(f.adjusted(1, 1, -1, -1), 7, 7);
    p.save();
    p.setClipPath(inside, Qt::IntersectClip);
    QColor line = t.border;
    line.setAlphaF(0.75f);
    p.setPen(QPen(line, 1));
    for (double q : {50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0}) {
        p.drawLine(QPointF(std::round(xOf(q)) + 0.5, f.top()), QPointF(std::round(xOf(q)) + 0.5, f.bottom()));
    }
    for (int d : {-12, -6, 6, 12}) {
        p.drawLine(QPointF(f.left(), std::round(yOf(d)) + 0.5), QPointF(f.right(), std::round(yOf(d)) + 0.5));
    }
    p.setPen(QPen(t.borderStrong, 1));
    p.drawLine(QPointF(f.left(), std::round(yOf(0)) + 0.5), QPointF(f.right(), std::round(yOf(0)) + 0.5));

    // The sound itself.
    QPainterPath wave;
    wave.moveTo(f.left(), f.bottom());
    for (int b = 0; b < BARS; ++b) {
        const double x = f.left() + f.width() * (b + 0.5) / BARS, y = f.bottom() - m_bars[b] * f.height() * 0.92;
        if (!b) {
            wave.lineTo(f.left(), y);
        }
        const double before = f.left() + f.width() * (b - 0.5) / BARS;
        wave.cubicTo((x + before) / 2, wave.currentPosition().y(), (x + before) / 2, y, x, y);
    }
    wave.lineTo(f.right(), wave.currentPosition().y());
    wave.lineTo(f.right(), f.bottom());
    QLinearGradient light(0, f.top(), 0, f.bottom());
    QColor c(0x34D399);
    c.setAlphaF(0.55f);
    light.setColorAt(0, c);
    c.setAlphaF(0.08f);
    light.setColorAt(1, c);
    p.fillPath(wave, light);

    // The part of every band by itself, then all of them together.
    std::array<Biquad, 6> chain;
    std::array<double, 6> works;
    for (int i = 0; i < 6; ++i) {
        chain[i] = Biquad(m_shown.band[i], RATE);
        works[i] = glide(WORKS + i, m_sound.band[i].works() ? 1 : 0, 0.05);
    }
    QPainterPath sum;
    std::array<QPainterPath, 6> own;
    for (double x = f.left(); x <= f.right() + 1; x += 2) {
        const double q = LOW * std::pow(HIGH / LOW, (x - f.left()) / f.width());
        double all = 0;
        for (int i = 0; i < 6; ++i) {
            const double d = works[i] > 0.001 ? chain[i].at(q, RATE) * works[i] : 0;
            all += d;
            if (own[i].elementCount() == 0) {
                own[i].moveTo(x, yOf(0));
            }
            own[i].lineTo(x, yOf(d));
        }
        sum.elementCount() == 0 ? sum.moveTo(x, yOf(all)) : sum.lineTo(x, yOf(all));
    }
    for (int i = 0; i < 6; ++i) {
        const double near = glide(NEAR + i, i == m_press || (m_press < 0 && i == m_hover) ? 1 : 0, 0.05);
        if (works[i] > 0.001) {
            own[i].lineTo(f.right() + 2, yOf(0));
            QColor k = colourOf(i);
            k.setAlphaF(float((0.10 + 0.22 * near) * works[i]));
            p.fillPath(own[i], k);
        }
    }
    QColor glow = t.accent;
    glow.setAlphaF(0.22f);
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(glow, 6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p.drawPath(sum);
    p.setPen(QPen(Favor::mix(QColor(Qt::white), t.accent, 0.35), 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p.drawPath(sum);
    p.restore();

    for (int i = 0; i < 6; ++i) {
        const Band &b = m_shown.band[i];
        const bool cut = b.kind == Band::LowCut || b.kind == Band::HighCut;
        const QPointF at(xOf(b.freq), yOf(cut ? 0 : b.gain));
        const double near = glide(NEAR + i, i == m_press || (m_press < 0 && i == m_hover) ? 1 : 0, 0.05);
        QColor k = colourOf(i);
        if (near > 0.01) {
            QColor halo = k;
            halo.setAlphaF(float(0.30 * near));
            p.setPen(Qt::NoPen);
            p.setBrush(halo);
            p.drawEllipse(at, 8 + 5 * near, 8 + 5 * near);
        }
        p.setPen(QPen(Favor::mix(k, t.textFaint, qMax(works[i], near * 0.6)), 1.6));
        p.setBrush(Favor::mix(k, t.panel, 0.15 + 0.75 * works[i]));
        p.drawEllipse(at, 7 + near, 7 + near);
        p.setFont(Favor::digitsFont(-2));
        p.setPen(works[i] > 0.5 ? QColor(10, 12, 18) : t.textDim);
        p.drawText(QRectF(at.x() - 8, at.y() - 8, 16, 16), Qt::AlignCenter, QString::number(i + 1));
    }

    // What the held or nearest point says.
    const int says = m_press >= 0 ? m_press : m_hover;
    const double word = glide(WORD, says >= 0 ? 1 : 0, 0.05);
    p.setFont(Favor::smallFont());
    if (says >= 0) {
        const Band &b = m_sound.band[says];
        const bool cut = b.kind == Band::LowCut || b.kind == Band::HighCut;
        const QString text = cut ? hertz(b.freq) : hertz(b.freq) + QStringLiteral("   %1%2 dB").arg(b.gain > 0 ? QStringLiteral("+") : QString(), QLocale().toString(b.gain, 'f', 1));
        const double w = p.fontMetrics().horizontalAdvance(text) + 14;
        const QPointF at = pointOf(says);
        const double y = at.y() > f.top() + 40 ? at.y() - 36 : at.y() + 16;
        const QRectF bubble(qBound(f.left() + 2, at.x() - w / 2, f.right() - w - 2), y, w, 20);
        p.setOpacity(word);
        p.setPen(QPen(colourOf(says), 1));
        p.setBrush(t.raised);
        p.drawRoundedRect(bubble, 6, 6);
        p.setPen(t.text);
        p.drawText(bubble, Qt::AlignCenter, text);
        p.setOpacity(1);
    }
    p.setPen(t.textFaint);
    for (const auto &[q, name] : {std::pair{50.0, "50"}, {200.0, "200"}, {1000.0, "1k"}, {5000.0, "5k"}, {12000.0, "12k"}}) {
        p.drawText(QRectF(xOf(q) - 20, f.bottom() + 2, 40, 14), Qt::AlignCenter, QString::fromLatin1(name));
    }

    // How much is taken away now, from the top down.
    const QRectF m(f.right() + 8, f.top(), 8, f.height());
    p.setPen(Qt::NoPen);
    p.setBrush(t.field);
    p.drawRoundedRect(m, 4, 4);
    const double less = qBound(0.0, -glide(LESS, m_less, 0.03) / 24, 1.0);
    if (less > 0.004) {
        QLinearGradient g(m.topLeft(), m.bottomLeft());
        g.setColorAt(0, QColor(0xFBBF24));
        g.setColorAt(1, QColor(0xF87171));
        p.setBrush(g);
        p.drawRoundedRect(QRectF(m.left(), m.top(), m.width(), qMax(8.0, m.height() * less)), 4, 4);
    }
}

void SoundCurve::mousePressEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i < 0) {
        return;
    }
    if (e->button() == Qt::RightButton) {
        m_sound.band[i] = Sound().band[i];
        update();
        Q_EMIT changed(m_sound);
        return;
    }
    if (e->button() == Qt::LeftButton) {
        m_press = i;
        m_grip = e->position() - pointOf(i);
        update();
    }
}

void SoundCurve::mouseMoveEvent(QMouseEvent *e)
{
    if (m_press < 0) {
        const int i = at(e->position());
        if (i != m_hover) {
            m_hover = i;
            setCursor(i >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
            update();
        }
        return;
    }
    Band &b = m_sound.band[m_press];
    const QPointF p = e->position() - m_grip;
    b.freq = freqAt(p.x());
    if (b.kind == Band::LowCut || b.kind == Band::HighCut) {
        b.on = true;
    } else if (!e->modifiers().testFlag(Qt::ShiftModifier)) {
        const double d = dBAt(p.y());
        b.gain = std::abs(d) < 0.35 ? 0 : d;
    }
    update();
    Q_EMIT changed(m_sound);
}

void SoundCurve::mouseReleaseEvent(QMouseEvent *)
{
    m_press = -1;
    update();
}

void SoundCurve::mouseDoubleClickEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i < 0) {
        return;
    }
    Band &b = m_sound.band[i];
    const Band rest = Sound().band[i];
    if (b.kind == Band::LowCut || b.kind == Band::HighCut) {
        b.on = !b.on;
    } else {
        b = rest;
    }
    m_press = -1;
    update();
    Q_EMIT changed(m_sound);
}

void SoundCurve::wheelEvent(QWheelEvent *e)
{
    const int i = m_press >= 0 ? m_press : at(e->position());
    if (i < 0) {
        e->ignore();
        return;
    }
    // How wide the band is.
    Band &b = m_sound.band[i];
    b.q = qBound(0.2, b.q * std::pow(1.12, e->angleDelta().y() / 120.0), 12.0);
    update();
    Q_EMIT changed(m_sound);
    e->accept();
}

void SoundCurve::leaveEvent(QEvent *)
{
    if (m_press < 0) {
        m_hover = -1;
        update();
    }
}
