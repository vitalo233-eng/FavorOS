// SPDX-License-Identifier: GPL-3.0-or-later
#include "reframe.h"
#include "core.h"
#include "profiles/profilemodel.hpp"

#include <KLocalizedString>
#include <QCoreApplication>
#include <QRectF>
#include <algorithm>
#include <cmath>

Reframe::Reframe(QObject *parent)
    : QObject(parent)
{
    m_tool.setProcessChannelMode(QProcess::SeparateChannels);
    connect(&m_tool, &QProcess::readyReadStandardOutput, this, &Reframe::take);
    connect(&m_tool, &QProcess::finished, this, [this](int code, QProcess::ExitStatus status) {
        take();
        m_progress = 0;
        if (m_stopped) {
            Q_EMIT changed();
            return;
        }
        const bool ok = code == 0 && status == QProcess::NormalExit && !m_seen.isEmpty();
        const bool face = std::any_of(m_seen.cbegin(), m_seen.cend(), [](const Seen &s) { return s.here; });
        Q_EMIT done(!ok ? i18n("The film could not be read") : !face ? i18n("No face was found in the clip") : QString());
        Q_EMIT changed();
    });
}

void Reframe::start(const QString &file, int from, int to, double speed)
{
    if (running()) {
        return;
    }
    m_seen.clear();
    m_rest.clear();
    m_film = {};
    m_from = from;
    m_to = to;
    m_progress = 0;
    m_stopped = false;
    const auto &p = pCore->getProjectProfile();
    const int step = qMax(1, qRound(pCore->getCurrentFps() / 6));
    m_tool.setProgram(QCoreApplication::applicationDirPath() + QStringLiteral("/favor-cut-people"));
    m_tool.setArguments({file, QString::number(from), QString::number(to), QString::number(step), QString::number(speed, 'f', 6), QString::number(p.frame_rate_num()), QString::number(p.frame_rate_den())});
    m_tool.start(QIODevice::ReadOnly);
    Q_EMIT changed();
}

void Reframe::stop()
{
    if (running()) {
        m_stopped = true;
        m_tool.kill();
    }
}

void Reframe::take()
{
    m_rest += m_tool.readAllStandardOutput();
    for (qsizetype end; (end = m_rest.indexOf('\n')) >= 0; m_rest.remove(0, end + 1)) {
        const QList<QByteArray> l = m_rest.left(end).split(' ');
        if (l.size() == 3 && l.at(0) == "SIZE") {
            m_film = {l.at(1).toDouble(), l.at(2).toDouble()};
        } else if (l.size() >= 2) {
            m_seen << Seen{l.at(0).toInt(), l.size() == 4, l.value(1).toDouble(), l.value(2).toDouble(), l.value(3).toDouble()};
        }
    }
    if (!m_seen.isEmpty()) {
        m_progress = qBound(0., double(m_seen.last().frame - m_from) / qMax(1, m_to - m_from), 1.);
    }
    Q_EMIT changed();
}

QMap<int, QRectF> Reframe::way(const QSizeF &frame, double zoom) const
{
    QMap<int, QRectF> all;
    QList<Seen> s = m_seen;
    const auto first = std::find_if(s.cbegin(), s.cend(), [](const Seen &a) { return a.here; });
    if (first == s.cend() || m_film.isEmpty() || frame.isEmpty()) {
        return all;
    }
    // Where nobody is seen, the frame waits where it was.
    Seen last = *first;
    QList<double> heights;
    for (Seen &a : s) {
        if (a.here) {
            last = a;
            heights << a.h;
        } else {
            a.x = last.x;
            a.y = last.y;
            a.h = last.h;
        }
    }
    std::nth_element(heights.begin(), heights.begin() + heights.size() / 2, heights.end());
    const double face = heights.at(heights.size() / 2);

    // The picture as it lies in the frame by itself, and how much larger it has to be to leave no empty edge.
    const double fit = qMin(frame.width() / m_film.width(), frame.height() / m_film.height());
    const QSizeF lies = m_film * fit;
    const double fill = qMax(frame.width() / lies.width(), frame.height() / lies.height());
    double z = qMax(fill, zoom);
    if (z < fill * 1.05) {
        // As wide as the frame: there is only something to follow when it comes nearer.
        z = fill < 1.05 ? qBound(1.15, 0.3 / qMax(0.02, face * lies.height() / frame.height()), 2.2) : fill;
    }
    const QSizeF size = lies * z;

    // A cut inside the clip is a jump; between two of them the way is made even.
    const int n = int(s.size());
    const double pace = n > 1 ? double(s.at(1).frame - s.at(0).frame) / pCore->getCurrentFps() : 0.2;
    const double wide = 0.55 / qMax(0.01, pace);
    QList<int> parts{0};
    for (int i = 1; i < n; ++i) {
        const bool stays = i + 1 >= n || std::hypot(s.at(i + 1).x - s.at(i).x, s.at(i + 1).y - s.at(i).y) < 0.1;
        if (stays && std::hypot(s.at(i).x - s.at(i - 1).x, s.at(i).y - s.at(i - 1).y) > 0.22) {
            parts << i;
        }
    }
    parts << n;
    const auto put = [&](int at, const QPointF &p) {
        const double left = qBound(qMin(0., frame.width() - size.width()), frame.width() / 2 - p.x() * size.width(), qMax(0., frame.width() - size.width()));
        const double top = qBound(qMin(0., frame.height() - size.height()), frame.height() * 0.42 - p.y() * size.height(), qMax(0., frame.height() - size.height()));
        // The rectangle is that of the frame, grown; the picture lies in its middle.
        const QSizeF r = frame * z;
        all.insert(at, QRectF(left - (r.width() - size.width()) / 2, top - (r.height() - size.height()) / 2, r.width(), r.height()));
    };
    for (int k = 0; k + 1 < parts.size(); ++k) {
        const int a = parts.at(k), b = parts.at(k + 1);
        QList<QPointF> even;
        for (int i = a; i < b; ++i) {
            double x = 0, y = 0, sum = 0;
            for (int j = qMax(a, i - int(wide * 3)); j < qMin(b, i + int(wide * 3) + 1); ++j) {
                const double d = (j - i) / wide, w = std::exp(-d * d / 2);
                x += s.at(j).x * w;
                y += s.at(j).y * w;
                sum += w;
            }
            // Where the edge of the picture stops the frame, there is nothing to follow either.
            const double mx = qMin(0.5, frame.width() / 2 / size.width()), top = qMin(0.5, frame.height() * 0.42 / size.height()), bottom = qMin(0.5, frame.height() * 0.58 / size.height());
            even << QPointF(qBound(mx, x / sum, 1 - mx), size.height() > frame.height() + 1 ? qBound(top, y / sum, qMax(top, 1 - bottom)) : 0.5);
        }
        // Someone who only sways gets a camera that stands still.
        const auto [l, r] = std::minmax_element(even.cbegin(), even.cend(), [](const QPointF &p, const QPointF &q) { return p.x() < q.x(); });
        const auto [u, d] = std::minmax_element(even.cbegin(), even.cend(), [](const QPointF &p, const QPointF &q) { return p.y() < q.y(); });
        const double tall = qMax(0.04, 0.35 * face * m_film.height() / m_film.width());
        const int begin = k ? s.at(a).frame : m_from, end = b < n ? s.at(b).frame - 1 : m_to;
        if (r->x() - l->x() < tall && d->y() - u->y() < 0.35 * face) {
            const QPointF middle((l->x() + r->x()) / 2, (u->y() + d->y()) / 2);
            put(begin, middle);
            if (parts.size() > 2 && end > begin) {
                put(end, middle);
            }
            continue;
        }
        // As few keyframes as the way needs.
        QList<int> keep{0, int(even.size()) - 1};
        const std::function<void(int, int)> split = [&](int i, int j) {
            int worst = -1;
            double off = 0.045 * frame.width() / size.width() + 0.005;
            for (int m = i + 1; m < j; ++m) {
                const double t = double(m - i) / (j - i), e = t * t * (3 - 2 * t);
                const QPointF p = even.at(i) + (even.at(j) - even.at(i)) * e;
                const double w = qMax(std::abs(p.x() - even.at(m).x()), std::abs(p.y() - even.at(m).y()));
                if (w > off) {
                    off = w;
                    worst = m;
                }
            }
            if (worst > 0) {
                keep << worst;
                split(i, worst);
                split(worst, j);
            }
        };
        split(0, int(even.size()) - 1);
        std::sort(keep.begin(), keep.end());
        for (int i : std::as_const(keep)) {
            put(i == 0 ? begin : i == even.size() - 1 ? end : s.at(a + i).frame, even.at(i));
        }
    }
    return all;
}
