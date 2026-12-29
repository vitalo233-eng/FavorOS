// SPDX-License-Identifier: GPL-3.0-or-later
#include "tiles.h"
#include "bin/abstractprojectitem.h"
#include "core.h"
#include "definitions.h"
#include "favortheme.h"

#include <KLocalizedString>
#include <QAbstractItemView>
#include <QFileInfo>
#include <QIcon>
#include <QPainter>
#include <QPainterPath>
#include <cmath>

static constexpr int GAP = 6, NAME = 24;

ClipTiles::ClipTiles(QObject *parent)
    : QObject(parent)
{
    m_clock.start();
    m_next.setSingleShot(true);
    m_next.setTimerType(Qt::PreciseTimer);
}

QRect ClipTiles::picture(const QRect &tile)
{
    return tile.adjusted(GAP, GAP, -GAP, -NAME);
}

QRect ClipTiles::name(const QRect &tile)
{
    return {tile.left() + GAP, tile.bottom() - NAME + 3, tile.width() - 2 * GAP, NAME - 4};
}

QSize ClipTiles::tile(int width, int wanted)
{
    const int many = qMax(1, width / (wanted + 2 * GAP)), w = qMax(60, width / many);
    return {w, int((w - 2 * GAP) / pCore->getCurrentDar()) + GAP + NAME};
}

double ClipTiles::glide(quintptr item, int what, double start, double target, double half)
{
    if (!Favor::tokens().animations) {
        return target;
    }
    const qint64 now = m_clock.elapsed();
    auto it = m_values.find({item, what});
    if (it == m_values.end()) {
        it = m_values.insert({item, what}, {start, now});
    }
    Value &v = it.value();
    v.now += (target - v.now) * (1 - std::exp2(-double(qBound(qint64(4), now - v.at, qint64(40))) / 1000 / half));
    v.at = now;
    if (std::abs(target - v.now) < 0.004) {
        v.now = target;
    } else {
        m_next.start(8);
    }
    return v.now;
}

ClipTiles::Places ClipTiles::paint(QPainter *p, const QStyleOptionViewItem &o, const QModelIndex &i, const QImage &soundIcon, const QImage &videoIcon,
                                   const QImage &zonesIcon)
{
    const auto &t = Favor::tokens();
    auto *view = const_cast<QAbstractItemView *>(qobject_cast<const QAbstractItemView *>(o.widget));
    if (view) {
        connect(&m_next, &QTimer::timeout, view->viewport(), qOverload<>(&QWidget::update), Qt::UniqueConnection);
    }
    const int type = i.data(AbstractProjectItem::ItemTypeRole).toInt();
    const int kind = i.data(AbstractProjectItem::ClipType).toInt();
    const bool folder = type == AbstractProjectItem::FolderItem, chosen = o.state & QStyle::State_Selected, over = o.state & QStyle::State_MouseOver;
    const quintptr id = qHash(i.data(AbstractProjectItem::DataId).toString() + QLatin1Char('/') + QString::number(type) + QLatin1Char('/') +
                              i.data(AbstractProjectItem::DataName).toString());
    const double born = glide(id, 0, 0, 1, 0.07), up = glide(id, 1, 0, over ? 1 : 0, 0.05), on = glide(id, 2, 0, chosen ? 1 : 0, 0.05);

    Places places;
    const QRectF whole = picture(o.rect);
    places.picture = whole.toRect();
    p->save();
    p->setRenderHints(QPainter::Antialiasing | QPainter::SmoothPixmapTransform);
    p->setOpacity(born);
    const QPointF c = whole.center();
    p->translate(c);
    const double grow = (0.9 + 0.1 * born) * (1 + 0.018 * up);
    p->scale(grow, grow);
    p->translate(-c);

    const double round = 8;
    // Light around the chosen one and under the raised one.
    for (int k = 1; k <= 4 && on + up > 0.01; ++k) {
        QColor g = t.accent;
        g.setAlphaF(float((0.17 * on + 0.06 * up * (1 - on)) / k));
        p->setPen(QPen(g, k * 3.0));
        p->setBrush(Qt::NoBrush);
        p->drawRoundedRect(whole, round, round);
    }
    QPainterPath shape;
    shape.addRoundedRect(whole, round, round);
    p->save();
    p->setClipPath(shape, Qt::IntersectClip);
    const QIcon icon = qvariant_cast<QIcon>(i.data(AbstractProjectItem::DataThumbnail));
    if (folder) {
        const bool cuts = i.data(AbstractProjectItem::SequenceFolder).toBool();
        QLinearGradient g(whole.topLeft(), whole.bottomRight());
        g.setColorAt(0, Favor::mix(t.accent, t.raised, 0.20 + 0.12 * up));
        g.setColorAt(1, Favor::mix(t.accent, t.window, 0.07));
        p->fillRect(whole, g);
        Favor::paintFolder(*p, whole, up);
        if (cuts) {
            // The folder of cuts: two clips, one over the other.
            const double s = qMin(whole.width(), whole.height() * 1.6) * 0.17;
            p->setPen(Qt::NoPen);
            p->setBrush(t.onAccent);
            p->setOpacity(born * 0.75);
            p->drawRoundedRect(QRectF(c.x() - s * 0.5, c.y() - s * 0.06, s * 0.7, s * 0.24), 2, 2);
            p->drawRoundedRect(QRectF(c.x() - s * 0.15, c.y() + s * 0.28, s * 0.7, s * 0.24), 2, 2);
            p->setOpacity(born);
        }
    } else {
        p->fillRect(whole, t.window);
        const auto sizes = icon.availableSizes();
        const QPixmap pix = sizes.isEmpty() ? QPixmap() : icon.pixmap(sizes.first(), 1.0);
        if (!pix.isNull()) {
            // The whole picture stays in sight.
            const QSizeF s = QSizeF(pix.size()).scaled(whole.size(), Qt::KeepAspectRatio);
            const bool full = std::abs(s.width() - whole.width()) < 6 && std::abs(s.height() - whole.height()) < 6;
            p->drawPixmap(full ? whole : QRectF(QPointF(c.x() - s.width() / 2, c.y() - s.height() / 2), s), pix, QRectF(pix.rect()));
        } else if (t.animations) {
            // A wave of light until there is a picture.
            const double at = std::fmod(m_clock.elapsed() / 1300.0, 1.0) * 2 - 0.5;
            QLinearGradient g(whole.topLeft(), whole.topRight());
            const QColor low = t.raised, high = Favor::mix(t.text, t.raised, 0.10);
            g.setColorAt(0, low);
            g.setColorAt(qBound(0.01, at, 0.99), high);
            g.setColorAt(1, low);
            p->fillRect(whole, g);
            m_next.start(16);
        }
        QLinearGradient foot(QPointF(0, whole.bottom() - 30), whole.bottomLeft());
        foot.setColorAt(0, Qt::transparent);
        foot.setColorAt(1, QColor(0, 0, 0, 150));
        p->fillRect(QRectF(whole.left(), whole.bottom() - 30, whole.width(), 31), foot);
    }

    const auto status = FileStatus::ClipStatus(i.data(AbstractProjectItem::ClipStatus).toInt());
    const bool lost = !folder && status == FileStatus::StatusMissing;
    // Where the pointer stands in the film.
    const bool film = !folder && (kind == ClipType::AV || kind == ClipType::Video || kind == ClipType::Playlist);
    if (film && up > 0.01 && view) {
        const double x = view->viewport()->mapFromGlobal(QCursor::pos()).x();
        if (over && x >= whole.left() && x <= whole.right()) {
            QColor line = t.accent;
            line.setAlphaF(float(0.25 * up));
            p->fillRect(QRectF(whole.left(), whole.bottom() - 3, whole.width(), 3), QColor(255, 255, 255, int(50 * up)));
            p->fillRect(QRectF(whole.left(), whole.bottom() - 3, x - whole.left(), 3), t.accent);
            p->fillRect(QRectF(x - 2.5, whole.top(), 5, whole.height()), line);
            p->fillRect(QRectF(x - 0.6, whole.top(), 1.2, whole.height()), QColor(255, 255, 255, int(230 * up)));
        }
    }
    // Work on the file.
    const int done = i.data(AbstractProjectItem::JobProgress).toInt();
    const auto job = i.data(AbstractProjectItem::JobStatus).value<TaskManagerStatus>();
    if (!folder && done < 100 && (job == TaskManagerStatus::Running || job == TaskManagerStatus::Pending)) {
        const double part = job == TaskManagerStatus::Running ? glide(id, 3, 0, done / 100.0, 0.12) : 0;
        p->fillRect(QRectF(whole.left(), whole.bottom() - 4, whole.width(), 5), QColor(0, 0, 0, 140));
        p->fillRect(QRectF(whole.left(), whole.bottom() - 4, whole.width() * part, 5), t.accent);
    }
    p->restore();

    const auto plate = [&](const QRectF &r, const QColor &back) {
        p->setPen(Qt::NoPen);
        p->setBrush(back);
        p->drawRoundedRect(r, 4, 4);
    };
    const QColor glass(10, 12, 16, 170);
    p->setFont(Favor::smallFont());
    if (!folder) {
        QString length = i.data(AbstractProjectItem::DataDuration).toString();
        while (length.startsWith(QLatin1String("00:")) && length.count(QLatin1Char(':')) > 2) {
            length.remove(0, 3);
        }
        if (!length.isEmpty()) {
            const double w = p->fontMetrics().horizontalAdvance(length) + 10;
            const QRectF r(whole.right() - w - 5, whole.bottom() - 22, w, 16);
            plate(r, glass);
            p->setPen(QColor(255, 255, 255, 225));
            p->drawText(r, Qt::AlignCenter, length);
        }
        // How many times it is on the timeline.
        const QString used = i.data(AbstractProjectItem::UsageCount).toString();
        if (!used.isEmpty() && used != QLatin1String("0")) {
            const double w = qMax(18, p->fontMetrics().horizontalAdvance(used) + 10);
            const QRectF r(whole.left() + 5, whole.bottom() - 22, w, 16);
            plate(r, t.accent);
            p->setPen(t.onAccent);
            p->drawText(r, Qt::AlignCenter, used);
        }
        double left = whole.left() + 6;
        for (const QString &colour : i.data(AbstractProjectItem::DataTag).toString().split(QLatin1Char(';'), Qt::SkipEmptyParts)) {
            p->setPen(QPen(QColor(0, 0, 0, 120), 1));
            p->setBrush(QColor(colour));
            p->drawEllipse(QRectF(left, whole.top() + 6, 9, 9));
            left += 12;
        }
        if (status == FileStatus::StatusProxy || status == FileStatus::StatusProxyOnly) {
            const QRectF r(left, whole.top() + 4, 16, 16);
            plate(r, QColor(0xFBBF24));
            p->setPen(Qt::black);
            p->drawText(r, Qt::AlignCenter, i18nc("@label The first letter of Proxy, used as abbreviation", "P"));
        }
        if (i.model()->hasChildren(i)) { // there are zones inside
            const QRectF r(left, whole.top() + 4, 20, 20);
            plate(r, glass);
            p->drawImage(r.adjusted(2, 2, -2, -2), zonesIcon);
        }
        // Only the sound or only the picture can be taken from here.
        if (i.data(AbstractProjectItem::ClipHasAudioAndVideo).toBool() && whole.height() > 56 &&
            (kind == ClipType::AV || kind == ClipType::Playlist || kind == ClipType::Timeline)) {
            QRectF r(whole.right() - 27, whole.top() + 5, 22, 22);
            places.sound = r.toRect();
            places.video = r.translated(0, 25).toRect();
            if (up > 0.01) {
                p->setOpacity(born * up);
                for (const auto &[where, image] : {std::pair{places.sound, soundIcon}, std::pair{places.video, videoIcon}}) {
                    const QRectF q = QRectF(where).translated((1 - up) * 10, 0);
                    plate(q, glass);
                    p->drawImage(QRectF(q.center().x() - 8, q.center().y() - 8, 16, 16), image);
                }
                p->setOpacity(born);
            }
        }
        if (lost || !i.data(AbstractProjectItem::JobSuccess).toBool()) {
            QIcon::fromTheme(QStringLiteral("dialog-warning")).paint(p, QRectF(c.x() - 14, c.y() - 14, 28, 28).toRect());
        }
    }
    const QColor quiet = Favor::mix(t.accent, t.border, 0.45 * up);
    p->setBrush(Qt::NoBrush);
    p->setPen(QPen(lost ? QColor(0xF87171) : Favor::mix(t.accent, quiet, on), 1 + 1.0 * on));
    p->drawRoundedRect(whole, round, round);
    p->restore();

    p->save();
    p->setOpacity(born);
    QFont f = o.font;
    f.setWeight(on > 0.5 ? QFont::DemiBold : QFont::Normal);
    p->setFont(f);
    p->setPen(Favor::mix(t.text, t.textDim, qMax(on, up)));
    const QString name = i.data(AbstractProjectItem::DataName).toString();
    const QRect line = ClipTiles::name(o.rect);
    p->drawText(line, Qt::AlignHCenter | Qt::AlignVCenter, p->fontMetrics().elidedText(name, Qt::ElideMiddle, line.width()));
    p->restore();
    return places;
}
