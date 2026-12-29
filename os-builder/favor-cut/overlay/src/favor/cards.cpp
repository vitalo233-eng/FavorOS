// SPDX-License-Identifier: GPL-3.0-or-later
#include "cards.h"
#include "assets/assetlist/model/assettreemodel.hpp"
#include "assets/assetlist/view/assetlistwidget.hpp"

#include <KConfigGroup>
#include <KLocalizedString>
#include <KSharedConfig>
#include <QAbstractItemModel>
#include <QApplication>
#include <QContextMenuEvent>
#include <QDrag>
#include <QKeyEvent>
#include <QMimeData>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QScrollBar>
#include <QStandardPaths>

static constexpr double HEAD = 30, GAP = 8, NAME = 22;
enum : quint64 { OPEN = 1ull << 40, HOVER = 2ull << 40, CHOSEN = 3ull << 40, BORN = 4ull << 40, HEADS = 5ull << 40, SPLIT = 6ull << 40, FLASH = 7ull << 40, STAR = 8ull << 40 };

EffectCards::EffectCards(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    setFocusPolicy(Qt::ClickFocus);
    m_shut = KSharedConfig::openConfig()->group(QStringLiteral("FavorCards")).readEntry("shut", QStringList());
    m_later.setSingleShot(true);
    connect(&m_later, &QTimer::timeout, this, &EffectCards::read);
}

void EffectCards::setModel(QAbstractItemModel *model)
{
    m_model = model;
    const auto again = [this]() { m_later.start(0); };
    connect(model, &QAbstractItemModel::modelReset, this, again);
    connect(model, &QAbstractItemModel::layoutChanged, this, again);
    connect(model, &QAbstractItemModel::rowsInserted, this, again);
    connect(model, &QAbstractItemModel::rowsRemoved, this, again);
    connect(model, &QAbstractItemModel::dataChanged, this, again);
    again();
}

void EffectCards::setSearching(bool on)
{
    m_searching = on;
    m_later.start(0);
}

void EffectCards::read()
{
    m_folders.clear();
    const std::function<void(const QModelIndex &, Folder &)> take = [&](const QModelIndex &parent, Folder &f) {
        for (int i = 0; i < m_model->rowCount(parent); ++i) {
            const QModelIndex at = m_model->index(i, 0, parent);
            const QString id = at.data(AssetTreeModel::IdRole).toString();
            if (id.isEmpty() || id == QLatin1String("root")) {
                take(at, f);
                continue;
            }
            if (id == QLatin1String("favor_sound") || id == QLatin1String("favor_grade") || id == QLatin1String("favor_blend") || id == QLatin1String("favor_title")) {
                continue; // they have places of their own: the Inspector and the Color page
            }
            const auto type = at.data(AssetTreeModel::TypeRole).value<AssetListType::AssetType>();
            Card c{at, id, at.data(AssetTreeModel::NameRole).toString()};
            c.sound = AssetListWidget::isAudioType(type) || type == AssetListType::AssetType::AudioComposition || type == AssetListType::AssetType::AudioTransition;
            c.way = type == AssetListType::AssetType::LumaTransition ? Card::Luma
                : id == QLatin1String("dissolve") || id == QLatin1String("luma") || id == QLatin1String("mix") ? Card::Fade
                : id == QLatin1String("slide") || id == QLatin1String("wipe") ? Card::Slide
                : !picture(QStringLiteral("way_") + id).isNull() ? Card::Strip : Card::No;
            c.loved = at.data(AssetTreeModel::FavoriteRole).toBool();
            c.key = qHash(f.name + id) & 0xffffffff;
            f.cards << c;
        }
    };
    for (int i = 0; m_model && i < m_model->rowCount(); ++i) {
        const QModelIndex at = m_model->index(i, 0);
        Folder f;
        f.name = at.data(AssetTreeModel::NameRole).toString();
        f.key = qHash(f.name) & 0xffffffff;
        if (at.data(AssetTreeModel::IdRole).toString() == QLatin1String("root")) {
            take(at, f);
        } else {
            f.name.clear();
            take(QModelIndex(), f);
            m_folders << f;
            break;
        }
        f.shut = m_shut.contains(f.name);
        // Effects of old projects are found by a search, and are not offered.
        if (!f.cards.isEmpty() && (m_searching || f.name != i18n("Deprecated"))) {
            m_folders << f;
        }
    }
    // What is taken most often comes first, what is for a few comes last.
    const QStringList first{i18n("Neural"), i18n("Stylize"), i18n("Color and Image Correction"), i18n("Blur and Sharpen"), i18n("Transform, Distort, and Perspective"),
                            i18n("Motion"), i18n("Grain and Noise"), i18n("Generate"), i18n("On Master"), i18n("Alpha, Mask, and Keying")};
    const QStringList last{i18n("VR360 and 3D"), i18n("Image Adjustment"), i18n("Utilities"), i18n("Misc"), i18n("Tools"), i18n("To be completed"), i18n("More Checks")};
    const auto rank = [&](const Folder &f) { return first.contains(f.name) ? first.indexOf(f.name) : last.contains(f.name) ? 200 + last.indexOf(f.name) : 100; };
    std::stable_sort(m_folders.begin(), m_folders.end(), [&](const Folder &a, const Folder &b) { return rank(a) < rank(b); });
    place();
    update();
}

void EffectCards::place()
{
    const double w = width() - 2 * GAP;
    const int many = qMax(1, int((w + GAP) / (112 + GAP)));
    m_cardW = (w - (many - 1) * GAP) / many;
    m_cardH = m_cardW * 9 / 16 + NAME;
    double y = 2;
    for (Folder &f : m_folders) {
        f.head = f.name.isEmpty() ? QRectF() : QRectF(GAP, y, w, HEAD);
        y += f.head.height();
        const int rows = (f.cards.size() + many - 1) / many;
        for (int i = 0; i < f.cards.size(); ++i) {
            f.cards[i].rect = QRectF(GAP + (i % many) * (m_cardW + GAP), y + (i / many) * (m_cardH + 4), m_cardW, m_cardH);
        }
        y += (rows * (m_cardH + 4) + 4) * f.open;
    }
    const int h = qMax(60, int(y) + 10);
    if (h != minimumHeight()) {
        setFixedHeight(h);
    }
}

QPixmap EffectCards::picture(const QString &id)
{
    auto it = m_pictures.find(id);
    if (it == m_pictures.end()) {
        const QString file = QStandardPaths::locate(QStandardPaths::GenericDataLocation, QStringLiteral("favor-cut/cards/") + QString(id).replace(QLatin1Char('/'), QLatin1Char('_')) + QStringLiteral(".jpg"));
        it = m_pictures.insert(id, file.isEmpty() ? QPixmap() : QPixmap(file));
    }
    return it.value();
}

QImage EffectCards::between(const Card &c, double at)
{
    static constexpr int W = 176, H = 99;
    const auto load = [](const char *name) {
        const QImage i(QStandardPaths::locate(QStandardPaths::GenericDataLocation, QStringLiteral("favor-cut/cards/%1.jpg").arg(QString::fromLatin1(name))));
        return i.scaled(W, H, Qt::IgnoreAspectRatio, Qt::SmoothTransformation).convertToFormat(QImage::Format_RGB32);
    };
    if (m_first.isNull()) {
        m_first = load("_source");
        m_second = load("_other");
    }
    if (m_first.isNull() || m_second.isNull()) {
        return {};
    }
    QImage out = m_first.copy();
    if (c.way == Card::Slide) {
        QPainter p(&out);
        p.drawImage(QPointF(W * (at - 1), 0), m_second);
        return out;
    }
    QImage luma;
    if (c.way == Card::Luma) {
        auto it = m_ways.find(c.id);
        if (it == m_ways.end()) {
            it = m_ways.insert(c.id, QImage(c.id).scaled(W, H, Qt::IgnoreAspectRatio, Qt::SmoothTransformation).convertToFormat(QImage::Format_Grayscale8));
        }
        luma = it.value();
        if (luma.isNull()) {
            return {};
        }
    }
    constexpr double soft = 0.08;
    for (int y = 0; y < H; ++y) {
        const uchar *l = luma.isNull() ? nullptr : luma.constScanLine(y);
        const QRgb *b = reinterpret_cast<const QRgb *>(m_second.constScanLine(y));
        QRgb *a = reinterpret_cast<QRgb *>(out.scanLine(y));
        for (int x = 0; x < W; ++x) {
            const int k = int(256 * (l ? qBound(0.0, (at * (1 + soft) - l[x] / 255.0) / soft, 1.0) : at));
            a[x] = qRgb((qRed(a[x]) * (256 - k) + qRed(b[x]) * k) >> 8, (qGreen(a[x]) * (256 - k) + qGreen(b[x]) * k) >> 8, (qBlue(a[x]) * (256 - k) + qBlue(b[x]) * k) >> 8);
        }
    }
    return out;
}

QRectF EffectCards::starOf(const QRectF &card)
{
    return {card.right() - 24, card.top() + 3, 21, 21};
}

const EffectCards::Card *EffectCards::cardAt(const QPointF &p) const
{
    for (const Folder &f : m_folders) {
        if (f.open < 0.9) {
            continue;
        }
        for (const Card &c : f.cards) {
            if (c.rect.contains(p)) {
                return &c;
            }
        }
    }
    return nullptr;
}

int EffectCards::headAt(const QPointF &p) const
{
    for (int i = 0; i < m_folders.size(); ++i) {
        if (m_folders.at(i).head.contains(p)) {
            return i;
        }
    }
    return -1;
}

void EffectCards::setCurrent(const QModelIndex &index)
{
    m_current = index;
    update();
}

int EffectCards::topOf(const QModelIndex &index) const
{
    for (const Folder &f : m_folders) {
        for (const Card &c : f.cards) {
            if (c.index == index) {
                return int(c.rect.top());
            }
        }
    }
    return 0;
}

void EffectCards::mousePressEvent(QMouseEvent *e)
{
    m_from = m_at = e->position();
    if (const int i = headAt(m_at); i >= 0 && e->button() == Qt::LeftButton) {
        Folder &f = m_folders[i];
        // With Shift all of them.
        const bool shut = !f.shut;
        for (Folder &one : m_folders) {
            if (&one == &f || e->modifiers().testFlag(Qt::ShiftModifier)) {
                one.shut = shut;
                m_shut.removeAll(one.name);
                if (shut) {
                    m_shut << one.name;
                }
            }
        }
        KSharedConfig::openConfig()->group(QStringLiteral("FavorCards")).writeEntry("shut", m_shut);
        update();
        return;
    }
    if (const Card *c = cardAt(m_at)) {
        if (e->button() == Qt::LeftButton && starOf(c->rect).contains(m_at)) {
            Q_EMIT favorite(c->index);
            return;
        }
        m_pressed = e->button() == Qt::LeftButton;
        m_current = c->index;
        Q_EMIT chosen(c->index);
        update();
    }
}

void EffectCards::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    if (m_pressed && (m_at - m_from).manhattanLength() > QApplication::startDragDistance() && m_current.isValid()) {
        m_pressed = false;
        const Card *c = cardAt(m_from);
        if (!c) {
            return;
        }
        auto *drag = new QDrag(this);
        drag->setMimeData(m_model->mimeData({c->index}));
        QPixmap pix(c->rect.size().toSize() * devicePixelRatioF());
        pix.setDevicePixelRatio(devicePixelRatioF());
        pix.fill(Qt::transparent);
        render(&pix, QPoint(), QRegion(c->rect.toRect()), RenderFlags());
        drag->setPixmap(pix);
        drag->setHotSpot((m_from - c->rect.topLeft()).toPoint());
        drag->exec(Qt::CopyAction | Qt::MoveAction);
        m_at = {-1, -1};
        return;
    }
    const Card *c = cardAt(m_at);
    setCursor(headAt(m_at) >= 0 || (c && starOf(c->rect).contains(m_at)) ? Qt::PointingHandCursor : Qt::ArrowCursor);
    setToolTip(c ? c->name : QString());
    update();
}

void EffectCards::mouseReleaseEvent(QMouseEvent *)
{
    m_pressed = false;
}

void EffectCards::mouseDoubleClickEvent(QMouseEvent *e)
{
    const Card *c = cardAt(e->position());
    if (e->button() != Qt::LeftButton || !c || starOf(c->rect).contains(e->position())) {
        mousePressEvent(e);
        return;
    }
    m_flash = c->key;
    hold(FLASH, 1);
    update();
    Q_EMIT wanted(c->index);
}

void EffectCards::keyPressEvent(QKeyEvent *e)
{
    if ((e->key() == Qt::Key_Return || e->key() == Qt::Key_Enter) && m_current.isValid()) {
        Q_EMIT wanted(m_current);
        return;
    }
    Living::keyPressEvent(e);
}

void EffectCards::contextMenuEvent(QContextMenuEvent *e)
{
    if (const Card *c = cardAt(e->pos())) {
        Q_EMIT menu(c->index, e->globalPos());
    }
}

void EffectCards::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    update();
}

void EffectCards::resizeEvent(QResizeEvent *e)
{
    if (e->size().width() != e->oldSize().width()) {
        place();
    }
}

static void paintStar(QPainter &p, const QPointF &c, double r)
{
    QPainterPath star;
    for (int i = 0; i < 10; ++i) {
        const double a = qDegreesToRadians(-90.0 + 36 * i), q = i % 2 ? r * 0.45 : r;
        const QPointF at = c + QPointF(std::cos(a) * q, std::sin(a) * q);
        i ? star.lineTo(at) : star.moveTo(at);
    }
    star.closeSubpath();
    p.drawPath(star);
}

void EffectCards::paintCard(QPainter &p, const Card &c, double seen)
{
    const auto &t = Favor::tokens();
    const bool here = c.rect.contains(m_at), mine = m_current.isValid() && m_current == c.index;
    const double up = glide(HOVER + c.key, here ? 1 : 0, 0.05), on = glide(CHOSEN + c.key, mine ? 1 : 0, 0.05);
    const double born = seen * glideFrom(BORN + c.key, 0, 1, 0.08);
    QRectF r = c.rect.adjusted(0, 0, 0, -NAME);
    p.save();
    p.setOpacity(born);
    const QPointF middle = r.center();
    p.translate(middle);
    const double grow = (0.94 + 0.06 * born) * (1 + 0.025 * up);
    p.scale(grow, grow);
    p.translate(-middle);
    for (int k = 1; k <= 4 && on + up > 0.01; ++k) {
        QColor g = t.accent;
        g.setAlphaF(float((0.16 * on + 0.07 * up * (1 - on)) / k));
        p.setPen(QPen(g, k * 3.0));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(r, 7, 7);
    }
    QPainterPath shape;
    shape.addRoundedRect(r, 7, 7);
    p.save();
    p.setClipPath(shape, Qt::IntersectClip);
    const QPixmap pix = c.sound || c.way ? QPixmap() : picture(c.id);
    // In the middle of the way at rest; under the pointer it runs.
    double at = 0.45;
    if (c.way && here && t.animations) {
        m_runs = m_run_key == c.key ? m_runs + seconds() : 0;
        m_run_key = c.key;
        at = qBound(0.0, std::fmod(m_runs / 1.5, 1.0) * 1.25 - 0.1, 1.0);
        goOn();
    }
    if (c.way == Card::Strip) {
        // Ten pictures one after another, each melting into the next.
        const QPixmap strip = picture(QStringLiteral("way_") + c.id);
        const double w = strip.width() / 10.0, n = at * 9;
        const int i = qMin(8, int(n));
        p.drawPixmap(r, strip, QRectF(i * w, 0, w, strip.height()));
        p.setOpacity(born * (n - i));
        p.drawPixmap(r, strip, QRectF((i + 1) * w, 0, w, strip.height()));
        p.setOpacity(born);
    } else if (const QImage way = c.way ? between(c, at) : QImage(); !way.isNull()) {
        p.drawImage(r, way);
    } else if (!pix.isNull()) {
        p.drawPixmap(r, pix, QRectF(pix.rect()));
        // Before and after, with the border under the pointer.
        const QPixmap before = picture(QStringLiteral("_source"));
        const double part = glide(SPLIT + c.key, here ? qBound(0.0, (m_at.x() - r.left()) / r.width(), 1.0) : 0, here ? 0.02 : 0.06);
        if (part > 0.004 && !before.isNull()) {
            p.drawPixmap(QRectF(r.left(), r.top(), r.width() * part, r.height()), before, QRectF(0, 0, before.width() * part, before.height()));
            const double x = r.left() + r.width() * part;
            p.fillRect(QRectF(x - 3, r.top(), 6, r.height()), QColor(255, 255, 255, 40));
            p.fillRect(QRectF(x - 0.7, r.top(), 1.4, r.height()), QColor(255, 255, 255, 230));
        }
    } else {
        const QColor own = c.sound ? QColor(0x34D399) : QColor::fromHsvF(float((c.key % 360) / 360.0), 0.45f, 0.85f);
        QLinearGradient g(r.topLeft(), r.bottomRight());
        g.setColorAt(0, Favor::mix(own, t.raised, 0.30 + 0.1 * up));
        g.setColorAt(1, Favor::mix(own, t.window, 0.10));
        p.fillRect(r, g);
        if (c.sound) {
            // A wave of its own for each; it moves under the pointer.
            const int bars = 24;
            const double w = (r.width() - 20) / bars, run = up > 0.01 ? m_run * 5 : 0;
            p.setPen(Qt::NoPen);
            for (int i = 0; i < bars; ++i) {
                const double seed = ((c.key >> (i % 16)) & 0xff) / 255.0;
                const double h = r.height() * (0.10 + 0.55 * seed * std::sin(M_PI * (i + 0.5) / bars) * (1 - up * 0.45 * (1 + std::sin(run + i * 0.9 + seed * 6)) / 2));
                p.setBrush(Favor::mix(QColor(Qt::white), own, 0.25 * up));
                p.drawRoundedRect(QRectF(r.left() + 10 + i * w, middle.y() - h / 2, w * 0.6, h), w * 0.3, w * 0.3);
            }
            if (here) {
                m_run += seconds();
                goOn();
            }
        } else {
            p.setPen(QPen(Favor::mix(QColor(Qt::white), own, 0.5), 2, Qt::SolidLine, Qt::RoundCap));
            for (int i = 0; i < 3; ++i) {
                const double y = middle.y() + (i - 1) * 11, at = middle.x() - 18 + 36 * (((c.key >> (i * 5)) & 31) / 31.0 * (1 - up) + up * (0.5 + 0.35 * (i % 2 ? 1 : -1)));
                p.drawLine(QPointF(middle.x() - 24, y), QPointF(middle.x() + 24, y));
                p.setBrush(t.panel);
                p.drawEllipse(QPointF(at, y), 4, 4);
            }
        }
    }
    if (m_flash == c.key) {
        const double f = glide(FLASH, 0, 0.12);
        p.fillRect(r, QColor(255, 255, 255, int(150 * f)));
        if (f < 0.01) {
            m_flash = 0;
        }
    }
    p.restore();
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(Favor::mix(t.accent, Favor::mix(t.accent, t.border, 0.45 * up), on), 1 + on));
    p.drawRoundedRect(r, 7, 7);
    const double star = glide(STAR + c.key, c.loved ? 1 : up * 0.75, 0.05);
    if (star > 0.01) {
        const QRectF s = starOf(r);
        const bool there = s.contains(m_at);
        p.setOpacity(born * star);
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(10, 12, 16, 150));
        p.drawEllipse(s.adjusted(1, 1, -1, -1));
        p.setPen(QPen(c.loved || there ? QColor(0xFBBF24) : QColor(235, 238, 245), 1.2));
        p.setBrush(c.loved ? QBrush(QColor(0xFBBF24)) : QBrush(Qt::NoBrush));
        paintStar(p, s.center() + QPointF(0, 0.6), there ? 6.6 : 5.8);
    }
    p.restore();
    p.setOpacity(born);
    p.setFont(Favor::smallFont());
    p.setPen(Favor::mix(t.text, t.textDim, qMax(on, up)));
    Favor::fitText(p, QRectF(c.rect.left() + 1, c.rect.bottom() - NAME + 2, c.rect.width() - 2, NAME - 4), Qt::AlignCenter, c.name);
    p.setOpacity(1);
}

void EffectCards::paintEvent(QPaintEvent *e)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHints(QPainter::Antialiasing | QPainter::SmoothPixmapTransform);
    const QRectF seen = e->rect();
    bool moved = false;
    for (Folder &f : m_folders) {
        const double open = glide(OPEN + f.key, f.shut && !m_searching ? 0 : 1, 0.05);
        if (open != f.open) {
            f.open = open;
            moved = true;
        }
        if (!f.head.isEmpty() && f.head.intersects(seen)) {
            const double warm = glide(HEADS + f.key, f.head.contains(m_at) ? 1 : 0, 0.04);
            if (warm > 0.01) {
                QColor back = t.hover;
                back.setAlphaF(float(0.7 * warm));
                p.setPen(Qt::NoPen);
                p.setBrush(back);
                p.drawRoundedRect(f.head.adjusted(-4, 3, 4, -3), 6, 6);
            }
            p.save();
            p.translate(f.head.left() + 6, f.head.center().y());
            p.rotate(90 * open);
            p.setPen(QPen(Favor::mix(t.accent, t.textDim, warm), 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p.drawPolyline(QPolygonF({{-2, -4}, {2.5, 0}, {-2, 4}}));
            p.restore();
            QFont bold = font();
            bold.setWeight(QFont::DemiBold);
            p.setFont(bold);
            p.setPen(t.text);
            Favor::fitText(p, f.head.adjusted(18, 0, -34, 0), Qt::AlignVCenter | Qt::AlignLeft, f.name);
            p.setFont(Favor::smallFont());
            p.setPen(t.textFaint);
            p.drawText(f.head.adjusted(0, 0, -4, 0), Qt::AlignVCenter | Qt::AlignRight, QString::number(f.cards.size()));
        }
        if (open > 0.02) {
            const double floor = f.head.bottom() + (f.cards.isEmpty() ? 0 : (f.cards.last().rect.bottom() - f.cards.first().rect.top() + 8)) * open;
            p.save();
            if (open < 1) {
                p.setClipRect(QRectF(0, f.head.bottom(), width(), floor - f.head.bottom()));
            }
            for (const Card &c : std::as_const(f.cards)) {
                if (c.rect.adjusted(-8, -8, 8, 8).intersects(seen) && c.rect.top() < floor) {
                    paintCard(p, c, open);
                }
            }
            p.restore();
        }
    }
    if (m_folders.isEmpty()) {
        p.setPen(t.textFaint);
        p.drawText(QRectF(10, 10, width() - 20, 40), Qt::AlignCenter, i18nc("a list after a search", "Nothing found"));
    }
    if (moved) {
        QTimer::singleShot(0, this, [this]() {
            place();
            update();
        });
    }
}

SmoothArea::SmoothArea(QWidget *parent)
    : QScrollArea(parent)
{
    setWidgetResizable(true);
    setFrameShape(QFrame::NoFrame);
    setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
    setVerticalScrollBarPolicy(Qt::ScrollBarAlwaysOn);
    m_go.setDuration(220);
    m_go.setEasingCurve(QEasingCurve::OutCubic);
    connect(&m_go, &QVariantAnimation::valueChanged, this, [this](const QVariant &v) { verticalScrollBar()->setValue(v.toInt()); });
}

void SmoothArea::wheelEvent(QWheelEvent *e)
{
    QScrollBar *bar = verticalScrollBar();
    if (!Favor::tokens().animations || !e->pixelDelta().isNull()) { // a touch pad is smooth by itself
        QScrollArea::wheelEvent(e);
        return;
    }
    const int from = m_go.state() == QAbstractAnimation::Running ? m_goal : bar->value();
    m_goal = qBound(bar->minimum(), from - e->angleDelta().y(), bar->maximum());
    m_go.stop();
    m_go.setStartValue(bar->value());
    m_go.setEndValue(m_goal);
    m_go.start();
    e->accept();
}
