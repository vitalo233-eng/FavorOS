// SPDX-License-Identifier: GPL-3.0-or-later
#include "meters.h"
#include "core.h"
#include "monitor/monitormanager.h"

#include <KLocalizedString>
#include <QMouseEvent>
#include <QMutex>
#include <QPainter>
#include <QPainterPath>
#include <QPointer>
#include <QThreadPool>
#include <algorithm>
#include <atomic>

static constexpr int COLUMNS = 240, LEVELS = 256, WHEEL = 256;
enum : quint64 { TAB = 0, LINE = 10, NEAR = 20, SEEN = 30, OVER = 40, UNDER = 50, ZOOM = 60, HAIR = 61 };

/// Counts of one frame and the light they leave; made in another thread, shown in the window.
struct ColorMeters::Trace
{
    QMutex lock; // of `shown` and `level`
    std::atomic<bool> busy{false};
    int mode = -1;
    double rest = 0; // how far the light is from the frame
    std::vector<float> light;
    QImage shown[3];
    std::array<std::array<float, LEVELS>, 3> level{}; // of the histogram
    std::array<double, 3> average{}, top{}, bottom{};
};

namespace {

/// Reads places of a picture of any kind the monitor may show, 0…1.
class Look
{
public:
    explicit Look(const SharedFrame &f)
        : m_format(f.get_image_format())
        , m_w(f.get_image_width())
        , m_h(f.get_image_height())
    {
        const uint8_t *data = f.is_valid() ? f.get_image(m_format) : nullptr;
        if (!data || m_w < 2 || m_h < 2) {
            m_w = 0;
            return;
        }
        mlt_image_s image{};
        mlt_image_set_values(&image, const_cast<uint8_t *>(data), m_format, m_w, m_h);
        std::copy_n(image.planes, 4, m_plane);
        std::copy_n(image.strides, 4, m_stride);
        const bool old = f.get_int("colorspace") == 601 || f.get_int("colorspace") == 170;
        m_full = f.get_int("full_range");
        m_r = old ? 1.402f : 1.5748f;
        m_b = old ? 1.772f : 1.8556f;
        const float kr = old ? 0.299f : 0.2126f, kb = old ? 0.114f : 0.0722f;
        m_gr = m_r * kr / (1 - kr - kb);
        m_gb = m_b * kb / (1 - kr - kb);
        switch (m_format) {
        case mlt_image_rgb:
        case mlt_image_rgba:
        case mlt_image_rgba64:
        case mlt_image_yuv422:
        case mlt_image_yuv420p:
        case mlt_image_yuv420p10:
        case mlt_image_yuv422p16:
        case mlt_image_yuv444p10:
            break;
        default:
            m_w = 0;
        }
    }
    int width() const { return m_w; }
    int height() const { return m_h; }
    void operator()(int x, int y, float *c) const
    {
        const uint8_t *row = m_plane[0] + size_t(y) * m_stride[0];
        const auto wide = [this](int plane, int px, int py) { return float(reinterpret_cast<const uint16_t *>(m_plane[plane] + size_t(py) * m_stride[plane])[px]); };
        switch (m_format) {
        case mlt_image_rgb:
        case mlt_image_rgba: {
            const uint8_t *p = row + x * (m_format == mlt_image_rgb ? 3 : 4);
            for (int i = 0; i < 3; ++i) {
                c[i] = p[i] / 255.f;
            }
            return;
        }
        case mlt_image_rgba64: {
            const auto *p = reinterpret_cast<const uint16_t *>(row) + x * 4;
            for (int i = 0; i < 3; ++i) {
                c[i] = p[i] / 65535.f;
            }
            return;
        }
        case mlt_image_yuv422:
            return colour(row[x * 2], row[(x & ~1) * 2 + 1], row[(x & ~1) * 2 + 3], 1, c);
        case mlt_image_yuv420p:
            return colour(row[x], m_plane[1][size_t(y / 2) * m_stride[1] + x / 2], m_plane[2][size_t(y / 2) * m_stride[2] + x / 2], 1, c);
        case mlt_image_yuv420p10:
            return colour(wide(0, x, y), wide(1, x / 2, y / 2), wide(2, x / 2, y / 2), 4, c);
        case mlt_image_yuv422p16:
            return colour(wide(0, x, y), wide(1, x / 2, y), wide(2, x / 2, y), 256, c);
        default:
            return colour(wide(0, x, y), wide(1, x, y), wide(2, x, y), 4, c);
        }
    }

private:
    void colour(float y, float u, float v, float scale, float *c) const
    {
        y /= scale;
        u = u / scale - 128;
        v = v / scale - 128;
        y = m_full ? y / 255 : (y - 16) / 219;
        u /= m_full ? 255 : 224;
        v /= m_full ? 255 : 224;
        c[0] = std::clamp(y + m_r * v, 0.f, 1.f);
        c[1] = std::clamp(y - m_gr * v - m_gb * u, 0.f, 1.f);
        c[2] = std::clamp(y + m_b * u, 0.f, 1.f);
    }
    mlt_image_format m_format;
    int m_w, m_h;
    uint8_t *m_plane[4] = {};
    int m_stride[4] = {};
    bool m_full = false;
    float m_r, m_b, m_gr, m_gb;
};

const QColor TRACE[3] = {QColor(255, 92, 92), QColor(74, 222, 128), QColor(96, 150, 255)};

/// Where a colour is on the wheel, from -0.5 to 0.5 both ways: red goes up, blue to the right.
QPointF onWheel(const float *c)
{
    const float y = 0.2126f * c[0] + 0.7152f * c[1] + 0.0722f * c[2];
    return {(c[2] - y) / 1.8556, -(c[0] - y) / 1.5748};
}

} // namespace

ColorMeters::ColorMeters(QWidget *parent)
    : Living(parent)
    , m_trace(std::make_shared<Trace>())
{
    setMouseTracking(true);
    connect(pCore->monitorManager(), &MonitorManager::frameDisplayed, this, &ColorMeters::take);
    m_fade.setSingleShot(true);
    m_fade.setInterval(16);
    connect(&m_fade, &QTimer::timeout, this, &ColorMeters::work);
}

ColorMeters::~ColorMeters() = default;

void ColorMeters::setMode(int mode)
{
    if (mode != m_mode && mode >= 0 && mode < Modes) {
        m_mode = mode;
        forget(SEEN);
        work();
        update();
    }
}

std::array<double, 3> ColorMeters::average() const
{
    QMutexLocker guard(&m_trace->lock);
    return m_trace->average;
}

void ColorMeters::take(const SharedFrame &f)
{
    m_last = f;
    if (isVisible()) {
        work();
    }
}

void ColorMeters::showEvent(QShowEvent *)
{
    work();
}

void ColorMeters::work()
{
    if (!m_last.is_valid() || m_last.get_image_width() < 2) {
        return;
    }
    if (m_trace->busy.exchange(true)) {
        m_fade.start(); // the thread has not finished with the frame before
        return;
    }
    QThreadPool::globalInstance()->start([trace = m_trace, frame = m_last, mode = m_mode, me = QPointer<ColorMeters>(this), quick = Favor::tokens().animations]() {
        const Look look(frame);
        const int planes = mode == Vector ? 1 : 3, wide = mode == Vector ? WHEEL : mode == Histogram ? LEVELS : COLUMNS, high = mode == Vector ? WHEEL : mode == Histogram ? 1 : LEVELS;
        const size_t one = size_t(wide) * high;
        std::vector<float> now(one * planes, 0.f);
        std::array<double, 3> average{}, top{}, bottom{};
        // About as many places as the trace can tell apart.
        const int across = qMin(look.width(), mode == Vector || mode == Histogram ? 480 : COLUMNS * 2), down = qMin(look.height(), 270);
        const float worth = across && down ? 1.f / (float(across) * down) : 0;
        for (int j = 0; look.width() && j < down; ++j) {
            const int y = int((j + 0.5) * look.height() / down);
            for (int i = 0; i < across; ++i) {
                float c[3];
                look(int((i + 0.5) * look.width() / across), y, c);
                for (int k = 0; k < 3; ++k) {
                    average[k] += c[k] * worth;
                    top[k] += c[k] > 0.997f ? worth : 0;
                    bottom[k] += c[k] < 0.003f ? worth : 0;
                }
                if (mode == Vector) {
                    const QPointF p = onWheel(c);
                    now[size_t(qBound(0, int((p.y() + 0.5) * WHEEL), WHEEL - 1)) * WHEEL + qBound(0, int((p.x() + 0.5) * WHEEL), WHEEL - 1)] += 1;
                } else {
                    for (int k = 0; k < 3; ++k) {
                        const float v = c[k] * (LEVELS - 1);
                        const int low = qMin(int(v), LEVELS - 2);
                        if (mode == Histogram) {
                            now[one * k + int(v + 0.5f)] += 1;
                        } else { // between two levels, so that eight bits do not draw stripes
                            const size_t at = one * k + size_t(i * COLUMNS / across);
                            now[at + size_t(LEVELS - 1 - low) * wide] += 1 - (v - low);
                            now[at + size_t(LEVELS - 2 - low) * wide] += v - low;
                        }
                    }
                }
            }
        }
        if (mode == Histogram) { // a soft line, the highest hill is full height
            float most = 1e-6f;
            for (int k = 0; k < 3; ++k) {
                std::vector<float> was(now.begin() + one * k, now.begin() + one * (k + 1));
                for (int i = 0; i < LEVELS; ++i) {
                    float sum = 0, weight = 0;
                    for (int d = -4; d <= 4; ++d) {
                        if (i + d >= 0 && i + d < LEVELS) {
                            const float w = 5 - std::abs(d);
                            sum += was[i + d] * w;
                            weight += w;
                        }
                    }
                    now[one * k + i] = std::sqrt(sum / weight);
                    if (i > 1 && i < LEVELS - 2) {
                        most = std::max(most, now[one * k + i]);
                    }
                }
            }
            for (float &v : now) {
                v = std::min(1.f, v / most);
            }
        } else {
            if (mode != Vector) { // the levels of eight bits run together
                for (size_t x = 0; x < size_t(wide) * planes; ++x) {
                    float *v = &now[(x / wide) * one + x % wide], before = v[0];
                    for (int y = 1; y + 1 < high; ++y) {
                        float &at = v[size_t(y) * wide];
                        const float was = at;
                        at = (before + 2 * was + v[size_t(y + 1) * wide]) / 4;
                        before = was;
                    }
                }
            }
            const float power = mode == Vector ? 0.9f : (mode == Waveform ? 3.5f : 6.f) / (float(down) * across / COLUMNS / 40);
            for (float &v : now) {
                v = v > 0 ? 1 - std::exp(-v * power) : 0;
            }
        }
        // The light goes to the new frame, it does not jump.
        auto &light = trace->light;
        float rest = 0;
        if (trace->mode != mode || light.size() != now.size() || !quick) {
            light = std::move(now);
            trace->mode = mode;
        } else {
            for (size_t i = 0; i < light.size(); ++i) {
                const float d = now[i] - light[i];
                light[i] += d * (d > 0 ? 0.55f : 0.3f);
                rest = std::max(rest, std::abs(now[i] - light[i]));
            }
        }
        QImage shown[3];
        if (mode != Histogram) {
            for (int k = 0; k < planes; ++k) {
                QImage &im = shown[k];
                im = QImage(wide, high, QImage::Format_ARGB32_Premultiplied);
                for (int y = 0; y < high; ++y) {
                    auto *p = reinterpret_cast<QRgb *>(im.scanLine(y));
                    const float *v = &light[one * k + size_t(y) * wide];
                    for (int x = 0; x < wide; ++x) {
                        if (v[x] < 0.004f) {
                            p[x] = 0;
                            continue;
                        }
                        float r, g, b;
                        if (mode == Vector) { // every place in its own colour
                            const float cr = -(float(y) / WHEEL - 0.5f) * 1.5748f, cb = (float(x) / WHEEL - 0.5f) * 1.8556f, l = 0.55f;
                            r = l + cr * 1.3f;
                            b = l + cb * 1.3f;
                            g = l - (0.2126f * cr + 0.0722f * cb) / 0.7152f * 1.3f;
                        } else {
                            r = TRACE[k].redF();
                            g = TRACE[k].greenF();
                            b = TRACE[k].blueF();
                        }
                        // Where there is a lot of light the trace is almost white.
                        const float a = v[x], hot = a * a * 0.45f;
                        const auto put = [&](float c) { return int(std::clamp((c + (1 - c) * hot) * a, 0.f, a) * 255); };
                        p[x] = qRgba(put(r), put(g), put(b), int(a * 255));
                    }
                }
            }
        }
        {
            QMutexLocker guard(&trace->lock);
            for (int k = 0; k < 3; ++k) {
                trace->shown[k] = shown[k];
                if (mode == Histogram) {
                    std::copy_n(light.begin() + one * k, LEVELS, trace->level[k].begin());
                }
            }
            trace->average = average;
            trace->top = top;
            trace->bottom = bottom;
            trace->rest = rest;
        }
        trace->busy = false;
        QMetaObject::invokeMethod(qApp, [me, rest]() {
            if (me) {
                me->update();
                if (rest > 0.01f && me->isVisible()) {
                    me->m_fade.start();
                }
            }
        }, Qt::QueuedConnection);
    });
}

QRectF ColorMeters::tabRect(int i) const
{
    const double w = (width() - 16.0) / int(Modes);
    return {8 + i * w, 0, w, 32};
}

QRectF ColorMeters::field() const
{
    return QRectF(rect()).adjusted(m_mode == Vector ? 10 : 38, 44, -10, -12);
}

void ColorMeters::mousePressEvent(QMouseEvent *e)
{
    for (int i = 0; i < Modes; ++i) {
        if (tabRect(i).contains(e->position())) {
            setMode(i);
        }
    }
}

void ColorMeters::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    m_hover = -1;
    for (int i = 0; i < Modes; ++i) {
        if (tabRect(i).contains(m_at)) {
            m_hover = i;
        }
    }
    setCursor(m_hover >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void ColorMeters::wheelEvent(QWheelEvent *e)
{
    if (m_mode == Vector) {
        m_zoom = qBound(1.0, m_zoom * std::pow(1.2, e->angleDelta().y() / 120.0), 4.0);
        update();
        e->accept();
    }
}

void ColorMeters::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    m_hover = -1;
    update();
}

void ColorMeters::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHints(QPainter::Antialiasing | QPainter::SmoothPixmapTransform);
    const QString names[Modes] = {i18nc("color meter", "Parade"), i18nc("color meter", "Waveform"), i18nc("color meter", "Vectorscope"), i18nc("color meter", "Histogram")};
    p.setPen(QPen(t.border, 1));
    p.drawLine(QPointF(8, 32.5), QPointF(width() - 8, 32.5));
    const double x = glide(LINE, tabRect(m_mode).center().x(), 0.05);
    QRadialGradient light(QPointF(x, 32), 56);
    QColor c = t.accent;
    c.setAlphaF(0.22f);
    light.setColorAt(0, c);
    c.setAlphaF(0);
    light.setColorAt(1, c);
    p.fillRect(QRectF(x - 56, 0, 112, 32), light);
    p.setPen(Qt::NoPen);
    p.setBrush(t.accent);
    p.drawRoundedRect(QRectF(x - 18, 31, 36, 2.5), 1.2, 1.2);
    QFont f = font();
    for (int i = 0; i < Modes; ++i) {
        const double on = glide(TAB + i, i == m_mode ? 1 : 0, 0.05), near = glide(NEAR + i, i == m_hover ? 1 : 0, 0.04);
        f.setWeight(i == m_mode ? QFont::DemiBold : QFont::Medium);
        p.setFont(f);
        p.setPen(Favor::mix(t.text, t.textDim, qMax(on, near * 0.7)));
        Favor::fitText(p, tabRect(i).adjusted(3, 0, -3, 0), Qt::AlignCenter, names[i]);
    }

    QImage shown[3];
    std::array<std::array<float, LEVELS>, 3> level;
    std::array<double, 3> top, bottom;
    bool ready;
    {
        QMutexLocker guard(&m_trace->lock);
        std::copy(m_trace->shown, m_trace->shown + 3, shown);
        level = m_trace->level;
        top = m_trace->top;
        bottom = m_trace->bottom;
        ready = m_trace->mode == m_mode && (m_mode == Histogram || !shown[0].isNull()) && m_trace->average[0] + m_trace->average[1] + m_trace->average[2] >= 0;
    }
    ready = ready && m_last.is_valid();
    const double seen = glideFrom(SEEN, 0, ready ? 1 : 0, 0.08);
    const QRectF r = field();
    QColor faint = t.border;
    faint.setAlphaF(0.8f);

    if (m_mode == Vector) {
        const double side = qMin(r.width(), r.height()), zoom = glide(ZOOM, m_zoom, 0.06);
        const QPointF m = r.center();
        QPainterPath round;
        round.addEllipse(m, side / 2, side / 2);
        p.save();
        p.setClipPath(round);
        QRadialGradient deep(m, side / 2);
        deep.setColorAt(0, t.field);
        deep.setColorAt(1, Favor::mix(t.panel, t.field, 0.6));
        p.fillPath(round, deep);
        p.setBrush(Qt::NoBrush);
        p.setPen(QPen(faint, 1));
        for (double k : {0.25, 0.5, 0.75}) {
            p.drawEllipse(m, side / 2 * k, side / 2 * k);
        }
        p.drawLine(m - QPointF(side / 2, 0), m + QPointF(side / 2, 0));
        p.drawLine(m - QPointF(0, side / 2), m + QPointF(0, side / 2));
        const double scale = side * zoom;
        // The line on which the skin of all people lies.
        const double a = 123 * M_PI / 180;
        QPen skin(QColor(255, 196, 160, 130), 1.2, Qt::DashLine);
        p.setPen(skin);
        p.drawLine(m, m + QPointF(std::cos(a), -std::sin(a)) * side / 2);
        p.setOpacity(seen);
        p.setCompositionMode(QPainter::CompositionMode_Plus);
        p.drawImage(QRectF(m.x() - scale / 2, m.y() - scale / 2, scale, scale), shown[0]);
        p.setCompositionMode(QPainter::CompositionMode_SourceOver);
        p.setOpacity(1);
        p.setFont(Favor::digitsFont(-1));
        const std::pair<const char *, std::array<float, 3>> goals[] = {{"R", {.75f, 0, 0}}, {"Mg", {.75f, 0, .75f}}, {"B", {0, 0, .75f}}, {"Cy", {0, .75f, .75f}}, {"G", {0, .75f, 0}}, {"Yl", {.75f, .75f, 0}}};
        for (const auto &[name, rgb] : goals) {
            const QPointF q = m + onWheel(rgb.data()) * scale;
            const QColor k = QColor::fromRgbF(0.35f + rgb[0] * 0.8f, 0.35f + rgb[1] * 0.8f, 0.35f + rgb[2] * 0.8f);
            p.setPen(QPen(k, 1.3));
            p.setBrush(Qt::NoBrush);
            p.drawRoundedRect(QRectF(q.x() - 5, q.y() - 5, 10, 10), 2.5, 2.5);
            const QPointF out = q - m;
            const QPointF at = q - out / std::hypot(out.x(), out.y()) * 15; // inwards: the edge of the wheel would cut it
            p.drawText(QRectF(at.x() - 12, at.y() - 8, 24, 16), Qt::AlignCenter, QString::fromLatin1(name));
        }
        p.restore();
        p.setPen(QPen(t.border, 1));
        p.setBrush(Qt::NoBrush);
        p.drawEllipse(m, side / 2, side / 2);
        if (zoom > 1.01) {
            p.setPen(t.textDim);
            p.setFont(Favor::digitsFont(-1));
            p.drawText(r, Qt::AlignRight | Qt::AlignBottom, QStringLiteral("%1×").arg(QLocale().toString(zoom, 'f', 1)));
        }
        return;
    }

    const int panels = m_mode == Parade ? 3 : 1;
    const double gap = 6, w = (r.width() - gap * (panels - 1)) / panels;
    p.setFont(Favor::digitsFont(-2));
    for (int k = 0; k < panels; ++k) {
        const QRectF b(r.left() + k * (w + gap), r.top(), w, r.height());
        QPainterPath round;
        round.addRoundedRect(b, 6, 6);
        p.fillPath(round, t.field);
        p.save();
        p.setClipPath(round);
        p.setPen(QPen(faint, 1));
        for (int s = 1; s < 4; ++s) {
            if (m_mode == Histogram) {
                p.drawLine(QPointF(b.left() + b.width() * s / 4, b.top()), QPointF(b.left() + b.width() * s / 4, b.bottom()));
            } else {
                p.drawLine(QPointF(b.left(), b.top() + b.height() * s / 4), QPointF(b.right(), b.top() + b.height() * s / 4));
            }
        }
        p.setOpacity(seen);
        p.setCompositionMode(QPainter::CompositionMode_Plus);
        if (m_mode == Histogram) {
            for (int i = 0; i < 3; ++i) {
                QPainterPath hill;
                for (int v = 0; v < LEVELS; ++v) {
                    const QPointF q(b.left() + b.width() * v / (LEVELS - 1), b.bottom() - level[i][v] * b.height() * 0.94 * seen);
                    v ? hill.lineTo(q) : hill.moveTo(q);
                }
                p.setPen(QPen(TRACE[i], 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                p.setBrush(Qt::NoBrush);
                p.drawPath(hill);
                hill.lineTo(b.bottomRight());
                hill.lineTo(b.bottomLeft());
                QLinearGradient g(b.topLeft(), b.bottomLeft());
                QColor q = TRACE[i];
                q.setAlphaF(0.42f);
                g.setColorAt(0, q);
                q.setAlphaF(0.10f);
                g.setColorAt(1, q);
                p.fillPath(hill, g);
            }
        } else if (m_mode == Parade) {
            p.drawImage(b.adjusted(3, 0, -3, 0), shown[k]);
        } else {
            for (const QImage &i : shown) {
                p.drawImage(b.adjusted(3, 0, -3, 0), i);
            }
        }
        p.setCompositionMode(QPainter::CompositionMode_SourceOver);
        p.setOpacity(1);
        // An edge glows when more than a hundredth of the picture is cut off there.
        for (int i = m_mode == Parade ? k : 0; i < (m_mode == Parade ? k + 1 : 3); ++i) {
            for (bool up : {true, false}) {
                const double cut = glide((up ? OVER : UNDER) + i, (up ? top : bottom)[i] > 0.01 ? 1 : 0, 0.1);
                if (cut < 0.01) {
                    continue;
                }
                QColor q = TRACE[i];
                const bool flat = m_mode == Histogram;
                const double part = 1.0 / (m_mode == Parade ? 1 : 3), from = m_mode == Parade ? 0 : i * part;
                const QRectF edge = flat ? QRectF(up ? b.right() - 12 : b.left(), b.top() + b.height() * from, 12, b.height() * part)
                                         : QRectF(b.left() + b.width() * from, up ? b.top() : b.bottom() - 12, b.width() * part, 12);
                QLinearGradient g(flat ? (up ? edge.topRight() : edge.topLeft()) : up ? edge.topLeft() : edge.bottomLeft(), flat ? (up ? edge.topLeft() : edge.topRight()) : up ? edge.bottomLeft() : edge.topLeft());
                q.setAlphaF(float(0.75 * cut));
                g.setColorAt(0, q);
                q.setAlphaF(0);
                g.setColorAt(1, q);
                p.fillRect(edge, g);
            }
        }
        p.restore();
        p.setPen(QPen(t.border, 1));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(b, 6, 6);
    }
    p.setPen(t.textFaint);
    if (m_mode == Histogram) {
        return;
    }
    // Ten bits, as in other rooms where colour is made.
    for (int s = 0; s <= 4; ++s) {
        const double y = r.top() + r.height() * s / 4;
        p.drawText(QRectF(0, y - 8, 32, 16), Qt::AlignRight | Qt::AlignVCenter, QString::number(qRound(1023 * (4 - s) / 4.0)));
    }
    const double hair = glide(HAIR, r.contains(m_at) ? 1 : 0, 0.04);
    if (hair > 0.01 && m_at.y() >= 0) {
        const double y = qBound(r.top(), m_at.y(), r.bottom());
        QColor k = t.accent;
        k.setAlphaF(float(0.8 * hair));
        p.setPen(QPen(k, 1));
        p.drawLine(QPointF(r.left(), y), QPointF(r.right(), y));
        const QRectF tag(2, y - 9, 33, 18);
        p.setOpacity(hair);
        p.setPen(Qt::NoPen);
        p.setBrush(t.accent);
        p.drawRoundedRect(tag, 5, 5);
        p.setPen(t.onAccent);
        p.drawText(tag, Qt::AlignCenter, QString::number(qRound(1023 * (r.bottom() - y) / r.height())));
    }
}
