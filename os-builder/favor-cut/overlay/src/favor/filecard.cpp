// SPDX-License-Identifier: GPL-3.0-or-later
#include "filecard.h"
#include "bin/bin.h"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "core.h"
#include "doc/kdenlivedoc.h"
#include "gradestack.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"

#include <KIO/OpenFileManagerWindowJob>
#include <KLocalizedString>
#include <QFileInfo>
#include <QFontMetrics>
#include <QLocale>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>

static constexpr double SIDE = 12, TABS = 42, TILE = 50, GAP = 7;

FileCard::FileCard(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (isVisible() && !m_bin.isEmpty()) {
            read(); // stars, colours and the use change elsewhere too
        }
    });
    m_watch.start(500);
    hide();
}

std::shared_ptr<ProjectClip> FileCard::clip() const
{
    return m_bin.isEmpty() || !pCore->projectItemModel() ? nullptr : pCore->projectItemModel()->getClipByBinID(m_bin);
}

void FileCard::setClip(const QString &bin)
{
    if (bin != m_bin) {
        m_bin = bin;
        m_still = m_running = {};
        m_frame = m_shown = -1;
        m_facts.clear();
        ++m_round;
        for (int i = 0; i < 40; ++i) {
            forget(100 + i); // the facts come in again
        }
        forget(1);
        read();
        if (const auto c = clip()) {
            Favor::clipPicture(m_bin, qMin(m_length / 10, 100), this, [this, bin](const QImage &i) {
                if (bin == m_bin) {
                    m_still = i;
                    update();
                }
            });
        }
    }
    setVisible(!bin.isEmpty());
}

void FileCard::setEffects(bool on)
{
    if (on != m_effects) {
        m_effects = on;
        refit();
        Q_EMIT tabChanged();
    }
}

/// As people call them.
static QString codecName(const QString &codec)
{
    static const QHash<QString, QString> names = {
        {QStringLiteral("h264"), QStringLiteral("H.264")},   {QStringLiteral("hevc"), QStringLiteral("H.265")},     {QStringLiteral("prores"), QStringLiteral("ProRes")},
        {QStringLiteral("dnxhd"), QStringLiteral("DNxHR")},  {QStringLiteral("mpeg2video"), QStringLiteral("MPEG-2")}, {QStringLiteral("mpeg4"), QStringLiteral("MPEG-4")},
        {QStringLiteral("vorbis"), QStringLiteral("Vorbis")}, {QStringLiteral("opus"), QStringLiteral("Opus")},     {QStringLiteral("mjpeg"), QStringLiteral("Motion JPEG")},
    };
    return codec.startsWith(QLatin1String("pcm")) ? QStringLiteral("PCM") : names.value(codec, codec.toUpper());
}

static QString sizeName(int w, int h)
{
    const int side = qMin(w, h), wide = qMax(w, h);
    return wide >= 7680 ? QStringLiteral("8K") : wide >= 3840 ? QStringLiteral("4K") : side == 1440 ? QStringLiteral("2K") : side == 1080 ? QStringLiteral("Full HD") : side == 720 ? QStringLiteral("HD") : QString();
}

void FileCard::read()
{
    const auto c = clip();
    if (!c) {
        return;
    }
    const auto get = [&c](const QString &name) { return c->getProducerProperty(name); };
    const QLocale l;
    QList<Fact> now;
    m_length = c->frameDuration();
    const ClipType::ProducerType type = c->clipType();
    const bool video = type == ClipType::AV || type == ClipType::Video, sound = type == ClipType::AV || type == ClipType::Audio;
    m_moves = m_length > 1 && type != ClipType::Audio && type != ClipType::Image && type != ClipType::Color;
    const QSize size = c->frameSize();
    if (size.width() > 0 && (video || type == ClipType::Image || type == ClipType::Timeline)) {
        const QString called = sizeName(size.width(), size.height());
        now << Fact{QStringLiteral("%1 × %2").arg(size.width()).arg(size.height()), called.isEmpty() ? i18nc("fact of a file", "Resolution") : called};
    }
    if (video) {
        now << Fact{l.toString(c->getOriginalFps(), 'f', qAbs(c->getOriginalFps() - qRound(c->getOriginalFps())) < 0.001 ? 0 : 2), i18nc("fact of a file", "Frames per Second")};
    }
    now << Fact{pCore->timecode().getTimecodeFromFrames(m_length), i18nc("fact of a file", "Duration")};
    if (video) {
        const QString stream = QStringLiteral("meta.media.%1.codec.").arg(get(QStringLiteral("video_index")).toInt());
        const QString pixels = get(stream + QStringLiteral("pix_fmt"));
        const QString codec = codecName(get(stream + QStringLiteral("name")));
        if (!codec.isEmpty()) {
            now << Fact{codec, i18nc("fact of a file", "Video Codec")};
        }
        if (!pixels.isEmpty()) {
            const int bits = pixels.contains(QLatin1String("12")) && !pixels.startsWith(QLatin1String("nv12")) ? 12 : pixels.contains(QLatin1String("10")) ? 10 : 8;
            const QString parts = pixels.contains(QLatin1String("444")) || pixels.contains(QLatin1String("rgb")) || pixels.contains(QLatin1String("gbr")) ? QStringLiteral("4:4:4")
                                  : pixels.contains(QLatin1String("422")) ? QStringLiteral("4:2:2") : QStringLiteral("4:2:0");
            now << Fact{parts, i18nc("fact of a file, depth of its colours", "%1 bit", bits)};
        }
        const int space = get(QStringLiteral("meta.media.colorspace")).toInt(), light = get(QStringLiteral("meta.media.color_trc")).toInt();
        now << Fact{light == 16 ? QStringLiteral("HDR PQ") : light == 18 ? QStringLiteral("HDR HLG") : space == 2020 || space == 9 || space == 10 ? QStringLiteral("Rec. 2020") : space == 601 || space == 170 || space == 5 ? QStringLiteral("Rec. 601") : QStringLiteral("Rec. 709"),
                    i18nc("fact of a file", "Color Space")};
    }
    if (sound) {
        const QString stream = QStringLiteral("meta.media.%1.codec.").arg(get(QStringLiteral("audio_index")).toInt());
        const int channels = get(stream + QStringLiteral("channels")).toInt(), rate = get(stream + QStringLiteral("sample_rate")).toInt();
        const QString codec = codecName(get(stream + QStringLiteral("name")));
        if (!codec.isEmpty()) {
            now << Fact{codec, i18nc("fact of a file", "Audio Codec")};
        }
        if (channels > 0) {
            now << Fact{channels == 1 ? i18n("Mono") : channels == 2 ? i18n("Stereo") : channels == 6 ? QStringLiteral("5.1") : channels == 8 ? QStringLiteral("7.1") : QString::number(channels),
                        rate > 0 ? i18nc("sample rate", "%1 kHz", l.toString(rate / 1000.0, 'g', 4)) : i18nc("fact of a file", "Channels")};
        }
    }
    if (const qint64 bytes = get(QStringLiteral("kdenlive:file_size")).toLongLong(); bytes > 0) {
        now << Fact{l.formattedDataSize(bytes, 1, QLocale::DataSizeTraditionalFormat), i18nc("fact of a file", "File Size")};
    }
    now << Fact{l.toString(c->timelineInstances().size()), i18nc("fact of a file: how many times it is there", "On the Timeline")};
    if (now.size() % 2) {
        now.last().wide = true;
    }
    QList<Tag> tags;
    const QStringList on = c->tags().split(QLatin1Char(';'), Qt::SkipEmptyParts);
    for (const QStringList &t : pCore->currentDoc()->getProjectTags()) {
        tags << Tag{t.value(1), t.value(2), on.contains(t.value(1))};
    }
    const QString file = c->url(), place = file.isEmpty() || !QFileInfo::exists(file) ? QString() : QFileInfo(file).absolutePath();
    const int stars = int(c->rating()) / 2;
    if (now != m_facts || tags != m_tags || stars != m_stars || c->clipName() != m_name || place != m_place) {
        m_facts = now;
        m_tags = tags;
        m_stars = stars;
        m_name = c->clipName();
        m_place = place;
        refit();
    }
}

/// The picture under the pointer; one at a time, always the newest.
void FileCard::ask()
{
    if (m_asking || m_frame < 0 || m_frame == m_shown) {
        return;
    }
    m_asking = true;
    const int frame = m_frame;
    Favor::clipPicture(m_bin, frame, this, [this, frame, bin = m_bin](const QImage &i) {
        m_asking = false;
        if (bin == m_bin && m_frame >= 0 && !i.isNull()) {
            m_running = i;
            m_shown = frame;
            update();
        }
        ask();
    });
}

QRectF FileCard::tab(int i) const
{
    const double w = (width() - 2 * SIDE) / 2;
    return {SIDE + i * w, 5, w, TABS - 11};
}

QRectF FileCard::picture() const
{
    const double w = width() - 2 * SIDE;
    return {SIDE, TABS + 4, w, qMin(w * 9 / 16, 300.0)};
}

QRectF FileCard::star(int i) const
{
    return {SIDE - 2 + i * 21, picture().bottom() + 32, 21, 22};
}

QRectF FileCard::dot(int i) const
{
    return {width() - SIDE - (m_tags.size() - i) * 21.0 + 2, picture().bottom() + 33, 20, 20};
}

QRectF FileCard::fact(int i) const
{
    const double w = (width() - 2 * SIDE - GAP) / 2;
    return {SIDE + (i % 2) * (w + GAP), picture().bottom() + 64 + (i / 2) * (TILE + GAP), m_facts.at(i).wide ? 2 * w + GAP : w, TILE};
}

QRectF FileCard::folder() const
{
    return m_place.isEmpty() ? QRectF() : QRectF(SIDE, picture().bottom() + 64 + (m_facts.size() + 1) / 2 * (TILE + GAP) + 1, width() - 2 * SIDE, 32);
}

void FileCard::refit()
{
    setFixedHeight(m_effects ? int(TABS) : int((m_place.isEmpty() ? picture().bottom() + 64 + (m_facts.size() + 1) / 2 * (TILE + GAP) : folder().bottom()) + 14));
    update();
}

void FileCard::resizeEvent(QResizeEvent *)
{
    refit();
}

void FileCard::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    const QRectF p = picture();
    const bool over = !m_effects && p.contains(m_at);
    if (over && m_moves) {
        m_frame = qBound(0, int((m_at.x() - p.left()) / p.width() * m_length), m_length - 1);
        ask();
    } else {
        m_frame = m_shown = -1;
    }
    bool hand = over || tab(0).contains(m_at) || tab(1).contains(m_at) || (!m_effects && folder().contains(m_at));
    QString tip;
    for (int i = 0; i < 5; ++i) {
        hand |= !m_effects && star(i).contains(m_at);
    }
    for (int i = 0; i < m_tags.size(); ++i) {
        if (!m_effects && dot(i).contains(m_at)) {
            hand = true;
            tip = m_tags.at(i).name;
        }
    }
    if (!m_effects && folder().contains(m_at)) {
        tip = m_place;
    }
    setToolTip(tip);
    setCursor(hand ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void FileCard::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    m_frame = m_shown = -1;
    update();
}

void FileCard::mousePressEvent(QMouseEvent *e)
{
    const QPointF at = e->position();
    const auto c = clip();
    if (e->button() != Qt::LeftButton || !c) {
        return;
    }
    for (int i = 0; i < 2; ++i) {
        if (tab(i).contains(at)) {
            setEffects(i);
            return;
        }
    }
    if (m_effects) {
        return;
    }
    if (picture().contains(at) && m_frame >= 0) { // the viewer goes to what is seen here
        pCore->monitorManager()->clipMonitor()->slotSeek(m_frame);
        return;
    }
    if (folder().contains(at)) {
        KIO::highlightInFileManager({QUrl::fromLocalFile(c->url())});
        return;
    }
    for (int i = 0; i < 5; ++i) {
        if (star(i).contains(at)) {
            const int now = i + 1 == m_stars ? 0 : i + 1; // once more takes them away
            c->setRating(uint(now * 2));
            pCore->projectItemModel()->onItemUpdated(m_bin, {AbstractProjectItem::DataRating});
            read();
            return;
        }
    }
    for (int i = 0; i < m_tags.size(); ++i) {
        if (dot(i).contains(at)) {
            QStringList on = c->tags().split(QLatin1Char(';'), Qt::SkipEmptyParts);
            const QString was = on.join(QLatin1Char(';')), t = m_tags.at(i).colour;
            if (!on.removeAll(t)) {
                on << t;
            }
            const QString key = QStringLiteral("kdenlive:tags");
            pCore->activeBin()->slotEditClipCommand(m_bin, {{key, was}}, {{key, on.join(QLatin1Char(';'))}});
            read();
            return;
        }
    }
}

static QPainterPath starShape(const QPointF &c, double r)
{
    QPainterPath s;
    for (int i = 0; i < 10; ++i) {
        const double a = -M_PI / 2 + i * M_PI / 5, k = i % 2 ? r * 0.46 : r;
        const QPointF q = c + QPointF(std::cos(a) * k, std::sin(a) * k);
        i ? s.lineTo(q) : s.moveTo(q);
    }
    s.closeSubpath();
    return s;
}

void FileCard::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setRenderHint(QPainter::SmoothPixmapTransform);
    QFont bold = font();
    bold.setWeight(QFont::DemiBold);

    const QRectF bed(SIDE, 5, width() - 2 * SIDE, TABS - 11);
    p.setPen(Qt::NoPen);
    p.setBrush(t.field);
    p.drawRoundedRect(bed, 7, 7);
    p.setBrush(Favor::mix(t.accent, t.raised, 0.32));
    p.drawRoundedRect(QRectF(SIDE + glide(0, m_effects ? 1 : 0, 0.05) * bed.width() / 2 + 2, 7, bed.width() / 2 - 4, TABS - 15), 5.5, 5.5);
    p.setFont(bold);
    const QString names[2] = {i18nc("tab: facts of a file", "File"), i18n("Effects")};
    for (int i = 0; i < 2; ++i) {
        p.setPen(Favor::mix(t.text, t.textDim, glide(3 + i, m_effects == bool(i) || tab(i).contains(m_at) ? 1 : 0)));
        p.drawText(tab(i), Qt::AlignCenter, names[i]);
    }
    if (m_effects) {
        return;
    }

    // The picture, with its own light under it.
    const QRectF at = picture();
    const double seen = glideFrom(1, 0, m_still.isNull() ? 0 : 1, 0.09), warm = glide(2, at.contains(m_at) ? 1 : 0, 0.06);
    const QImage &shown = m_frame >= 0 && !m_running.isNull() ? m_running : m_still;
    if (!m_still.isNull()) {
        const QColor of = m_still.scaled(1, 1, Qt::IgnoreAspectRatio, Qt::SmoothTransformation).pixelColor(0, 0);
        for (int i = 6; i > 0; --i) {
            QColor c = QColor::fromHslF(qMax(0.f, of.hslHueF()), qMin(1.f, of.hslSaturationF() * 1.4f), 0.5f);
            c.setAlphaF(float(seen * (0.035 + 0.02 * warm)));
            p.setPen(Qt::NoPen);
            p.setBrush(c);
            p.drawRoundedRect(at.adjusted(-i * 1.6, -i * 1.2, i * 1.6, i * 2), 9 + i, 9 + i);
        }
    }
    QPainterPath round;
    round.addRoundedRect(at, 9, 9);
    p.fillPath(round, QColor(0x0C0D11));
    p.save();
    p.setClipPath(round);
    if (!shown.isNull()) {
        const QSizeF s = QSizeF(shown.size()).scaled(at.size(), Qt::KeepAspectRatio);
        QRectF r(at.center() - QPointF(s.width() / 2, s.height() / 2), s);
        const double grow = (1 - seen) * 0.05;
        r.adjust(-r.width() * grow, -r.height() * grow, r.width() * grow, r.height() * grow);
        p.setOpacity(seen);
        p.drawImage(r, shown);
        p.setOpacity(1);
    } else if (m_length > 0 && !m_moves) { // only sound: a quiet wave
        p.setPen(QPen(t.accent, 3, Qt::SolidLine, Qt::RoundCap));
        for (int i = 0; i < 21; ++i) {
            const double x = at.center().x() + (i - 10) * 8, h = 5 + 26 * std::abs(std::sin(i * 1.7) * std::cos(i * 0.45));
            p.drawLine(QPointF(x, at.center().y() - h), QPointF(x, at.center().y() + h));
        }
    }
    if (warm > 0.01 && m_length > 1 && m_moves) {
        const double x = qBound(at.left(), m_at.x() < 0 ? at.left() : m_at.x(), at.right());
        QLinearGradient dark(at.bottomLeft(), at.bottomLeft() - QPointF(0, 46));
        dark.setColorAt(0, QColor(0, 0, 0, int(170 * warm)));
        dark.setColorAt(1, Qt::transparent);
        p.fillRect(at, dark);
        p.fillRect(QRectF(at.left(), at.bottom() - 3, (x - at.left()) * warm, 3), t.accent);
        if (m_frame >= 0) {
            p.setPen(QPen(QColor(255, 255, 255, int(190 * warm)), 1.2));
            p.drawLine(QPointF(x, at.top()), QPointF(x, at.bottom()));
            const QString time = pCore->timecode().getTimecodeFromFrames(m_frame);
            p.setFont(Favor::digitsFont(-1));
            const double w = p.fontMetrics().horizontalAdvance(time) + 12;
            const QRectF b(qBound(at.left() + 4, x - w / 2, at.right() - w - 4), at.bottom() - 28, w, 19);
            p.setPen(Qt::NoPen);
            p.setBrush(QColor(0, 0, 0, 150));
            p.drawRoundedRect(b, 5, 5);
            p.setPen(Qt::white);
            p.drawText(b, Qt::AlignCenter, time);
        }
    }
    p.restore();
    p.setPen(QPen(Favor::mix(t.accent, t.border, warm * 0.7), 1));
    p.setBrush(Qt::NoBrush);
    p.drawRoundedRect(at, 9, 9);

    QFont big = bold;
    big.setPointSizeF(big.pointSizeF() + 1.5);
    p.setFont(big);
    p.setPen(t.text);
    p.drawText(QRectF(SIDE, at.bottom() + 8, width() - 2 * SIDE, 22), Qt::AlignVCenter | Qt::AlignLeft, p.fontMetrics().elidedText(m_name, Qt::ElideMiddle, int(width() - 2 * SIDE)));

    int under = -1;
    for (int i = 0; i < 5; ++i) {
        if (star(i).contains(m_at)) {
            under = i;
        }
    }
    const QColor gold(0xFBBF24);
    for (int i = 0; i < 5; ++i) {
        const double lit = glide(10 + i, i < m_stars ? 1 : 0, 0.04 + i * 0.012), near = glide(20 + i, i <= under ? 1 : 0, 0.035);
        const QPointF c = star(i).center();
        if (lit > 0.01) {
            QRadialGradient light(c, 13);
            QColor g = gold;
            g.setAlphaF(float(0.3 * lit));
            light.setColorAt(0, g);
            light.setColorAt(1, Qt::transparent);
            p.setPen(Qt::NoPen);
            p.setBrush(light);
            p.drawEllipse(c, 13, 13);
        }
        QColor fill = gold;
        fill.setAlphaF(float(qMax(lit, near * 0.35)));
        p.setPen(QPen(Favor::mix(gold, t.textFaint, qMax(lit, near)), 1.2, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.setBrush(fill);
        p.drawPath(starShape(c, 7.2 + 1.3 * near + std::sin(lit * M_PI) * 2.5));
    }
    for (int i = 0; i < m_tags.size(); ++i) {
        const Tag &tag = m_tags.at(i);
        const double on = glide(30 + i * 2, tag.on ? 1 : 0, 0.05), near = glide(31 + i * 2, dot(i).contains(m_at) ? 1 : 0, 0.035);
        // The colours of the program are gentler than those kept in the project.
        const QColor pure(tag.colour), c = QColor::fromHslF(qMax(0.f, pure.hslHueF()), qMin(0.85f, pure.hslSaturationF()), 0.62f);
        const QPointF o = dot(i).center();
        if (on > 0.01) {
            QColor g = c;
            g.setAlphaF(float(0.28 * on));
            p.setPen(Qt::NoPen);
            p.setBrush(g);
            p.drawEllipse(o, 5 + 4.5 * on, 5 + 4.5 * on);
        }
        QColor ring = c;
        ring.setAlphaF(float(0.45 + 0.55 * qMax(on, near)));
        QColor fill = c;
        fill.setAlphaF(float(0.18 + 0.82 * on));
        p.setPen(QPen(ring, 1.5));
        p.setBrush(fill);
        p.drawEllipse(o, 5 + near, 5 + near);
    }

    for (int i = 0; i < m_facts.size(); ++i) {
        const Fact &f = m_facts.at(i);
        // One after another.
        const double come = glideFrom(100 + i, 0, 1, 0.05 + 0.022 * i), near = glide(150 + i, fact(i).contains(m_at) ? 1 : 0);
        const QRectF r = fact(i).translated(0, 10 * (1 - come));
        p.setOpacity(come);
        p.setPen(QPen(Favor::mix(t.accent, t.border, near * 0.45), 1));
        p.setBrush(Favor::mix(t.hover, t.raised, near * 0.6));
        p.drawRoundedRect(r.adjusted(0.5, 0.5, -0.5, -0.5), 8, 8);
        p.setFont(bold);
        p.setPen(t.text);
        Favor::fitText(p, QRectF(r.left() + 11, r.top() + 7, r.width() - 22, 19), Qt::AlignVCenter | Qt::AlignLeft, f.value);
        p.setFont(Favor::smallFont());
        p.setPen(t.textDim);
        Favor::fitText(p, QRectF(r.left() + 11, r.top() + 26, r.width() - 22, 16), Qt::AlignVCenter | Qt::AlignLeft, f.label);
    }
    p.setOpacity(1);
    if (const QRectF r = folder(); !r.isEmpty()) {
        const double near = glide(200, r.contains(m_at) ? 1 : 0);
        p.setPen(Qt::NoPen);
        QColor back = t.hover;
        back.setAlphaF(float(near));
        p.setBrush(back);
        p.drawRoundedRect(r, 7, 7);
        const QPointF c(r.left() + 16, r.center().y());
        QPainterPath f;
        f.addRoundedRect(QRectF(c.x() - 7, c.y() - 4, 14, 9.5), 1.8, 1.8);
        f.addRoundedRect(QRectF(c.x() - 7, c.y() - 6.5, 6.5, 5), 1.5, 1.5);
        p.setBrush(Favor::mix(t.accent, t.textDim, 0.4 + 0.6 * near));
        p.drawPath(f.simplified());
        p.setPen(Favor::mix(t.text, t.textDim, near));
        p.setFont(Favor::smallFont());
        p.drawText(r.adjusted(32, 0, -8, 0), Qt::AlignVCenter | Qt::AlignLeft, p.fontMetrics().elidedText(m_place, Qt::ElideMiddle, int(r.width() - 40)));
    }
}
