// SPDX-License-Identifier: GPL-3.0-or-later
#include "titles.h"
#include "bin/bin.h"
#include "bin/clipcreator.hpp"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "cards.h"
#include "core.h"
#include "doc/docundostack.hpp"
#include "doc/kdenlivedoc.h"
#include "editing.h"
#include "effects/effectstack/model/effectitemmodel.hpp"
#include "effects/effectstack/model/effectstackmodel.hpp"
#include "mainwindow.h"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <KLocalizedString>
#include <QApplication>
#include <QDrag>
#include <QEventLoop>
#include <QMimeData>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QUuid>

using namespace favor;
static constexpr double HEAD = 30, GAP = 8, NAME = 22, LASTS = 3.2;
static const char *const MARK = "kdenlive:favor_title", *const EFFECT = "favor_title";
enum : quint64 { HOVER = 1ull << 40, BORN = 2ull << 40, FLASH = 3ull << 40 };

QString Favor::titleName(int look)
{
    const QString names[title::Looks] = {
        i18nc("kind of moving title", "Soft"),   i18nc("kind of moving title", "Rising"), i18nc("kind of moving title", "Typing"), i18nc("kind of moving title", "Wide"),
        i18nc("kind of moving title", "Bar"),    i18nc("kind of moving title", "Plates"), i18nc("kind of moving title", "Neon"),   i18nc("kind of moving title", "Jumping"),
        i18nc("kind of moving title", "Halves"), i18nc("kind of moving title", "Glitch"), i18nc("kind of moving title", "Shine"),  i18nc("kind of moving title", "Border"),
        i18nc("kind of moving title", "Filling"), i18nc("kind of moving title", "Wave"),  i18nc("kind of moving title", "Impact"), i18nc("kind of moving title", "Credits"),
        i18nc("kind of moving title", "Glass")};
    return names[qBound(0, look, int(title::Looks) - 1)];
}

QPixmap Favor::titlePicture(const title::Title &n, const QSizeF &size, double scale, double at)
{
    QPixmap pix((size * scale).toSize());
    pix.setDevicePixelRatio(scale);
    pix.fill(Qt::transparent);
    QPainter p(&pix);
    title::paint(p, size, n, title::Letters(n, size), at < 0 ? LASTS / 2 : at, LASTS);
    return pix;
}

QString Favor::titleClip()
{
    const auto model = pCore->projectItemModel();
    for (const QString &id : model->getAllClipIds()) {
        const auto clip = model->getClipByBinID(id);
        if (clip && clip->getProducerIntProperty(QLatin1String(MARK))) {
            return id;
        }
    }
    QString made;
    QEventLoop wait;
    const int length = pCore->getDurationFromString(QStringLiteral("00:00:05:00"));
    ClipCreator::createColorClip(QStringLiteral("0x00000000"), length, i18nc("clip in the media pool", "Title"), QStringLiteral("-1"), model, [&](const QString &id) {
        made = id;
        wait.quit();
    }, false);
    if (made.isEmpty()) {
        // It is read on another thread, in a moment.
        QTimer::singleShot(3000, &wait, &QEventLoop::quit);
        wait.exec(QEventLoop::ExcludeUserInputEvents);
    }
    if (const auto clip = made.isEmpty() ? nullptr : model->getClipByBinID(made)) {
        clip->setProducerProperty(QLatin1String(MARK), 1);
        return made;
    }
    return {};
}

/// Clips that came onto the timeline since `before` become titles.
static int dress(const QString &bin, const QList<int> &before, const title::Title &n)
{
    TimelineWidget *w = pCore->window()->getCurrentTimeline();
    const auto clip = pCore->projectItemModel()->getClipByBinID(bin);
    int last = -1;
    if (!w || !clip) {
        return last;
    }
    for (int id : clip->timelineInstances()) {
        if (before.contains(id) || !w->model()->isClip(id)) {
            continue;
        }
        const auto stack = w->model()->getClipEffectStackModel(id);
        stack->appendEffect(QLatin1String(EFFECT), false, {{QStringLiteral("kdenlive:builtin"), QStringLiteral("1")}, {QStringLiteral("kdenlive:hiddenbuiltin"), QStringLiteral("1")}});
        if (const auto e = stack->getBuiltInEffect(QLatin1String(EFFECT))) {
            e->setParameter(QStringLiteral("words"), title::write(n));
        }
        last = id;
    }
    if (last >= 0) {
        w->model()->requestSetSelection({last});
        w->controller()->showAsset(last);
    }
    return last;
}

/// An empty step is taken away again, so that the hand does not take back nothing.
static void endStep(bool something)
{
    const auto steps = pCore->currentDoc()->commandStack();
    steps->endMacro();
    if (!something && steps->index() > 0) {
        const_cast<QUndoCommand *>(steps->command(steps->index() - 1))->setObsolete(true);
        steps->undo();
    }
}

bool Favor::addTitle(const title::Title &n)
{
    TimelineWidget *w = pCore->window()->getCurrentTimeline();
    const QString bin = w ? titleClip() : QString();
    const auto clip = bin.isEmpty() ? nullptr : pCore->projectItemModel()->getClipByBinID(bin);
    if (!clip) {
        return false;
    }
    const QList<int> before = clip->timelineInstances();
    pCore->currentDoc()->commandStack()->beginMacro(i18nc("undo", "Add title"));
    const int made = edit(Edit::OnTop, {bin}) ? dress(bin, before, n) : -1;
    endStep(made >= 0);
    if (made >= 0) {
        // Where it can be seen, not after its end.
        w->controller()->setPosition(w->model()->getClipPosition(made) + w->model()->getClipPlaytime(made) / 2);
    }
    return made >= 0;
}

TitleCards::TitleCards(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    m_groups = {i18nc("moving titles", "Titles"), i18nc("moving titles", "Lower Thirds"), i18nc("moving titles", "Bright"), i18nc("moving titles", "End of the Film")};
    const QString words = i18nc("text of a new title", "Your Title"), second = i18nc("text of a new title, its second line", "Second line");
    const auto add = [&](int group, title::Look look, double size, double x = 50, double y = 50, int side = 1, const QColor &accent = QColor()) {
        title::Title n;
        n.look = look;
        n.size = size;
        n.x = x;
        n.y = y;
        n.side = side;
        n.text = words + QLatin1Char('\n') + second;
        if (accent.isValid()) {
            n.accent = accent;
        }
        m_cards << Card{n, Favor::titleName(look), group, {}, {}, {}};
    };
    using namespace title;
    add(0, Rise, 13);
    add(0, Fade, 13);
    add(0, Typing, 11);
    add(0, Wide, 11);
    add(0, Shine, 14, 50, 50, 1, QColor(0xFBBF24));
    add(0, Border, 11);
    add(0, Fill, 15);
    add(1, Bar, 7.5, 9, 80, 0);
    add(1, Plate, 7, 9, 80, 0);
    add(1, Glass, 6.5, 50, 82, 1);
    add(2, Neon, 14, 50, 50, 1, QColor(0xF472B6));
    add(2, Glitch, 14);
    add(2, Impact, 16, 50, 50, 1, QColor(0xFB923C));
    add(2, Pop, 14, 50, 50, 1, QColor(0xFBBF24));
    add(2, Split, 15);
    add(2, Wave, 13);
    add(3, Credits, 7);
    m_cards.last().title.text = i18nc("text of new credits at the end of a film", "Directed by\nYour Name\n\nMusic\nYour Name\n\nThank you for watching");
}

QWidget *TitleCards::panel(QWidget *parent)
{
    auto *area = new SmoothArea(parent);
    area->setWidget(new TitleCards(area));
    return area;
}

void TitleCards::place()
{
    const double w = width() - 2 * GAP;
    const int many = qMax(1, int((w + GAP) / (132 + GAP)));
    const double cw = (w - (many - 1) * GAP) / many, ch = cw * 9 / 16 + NAME;
    double y = 2;
    m_heads.clear();
    for (int g = 0; g < m_groups.size(); ++g) {
        m_heads << y;
        y += HEAD;
        int k = 0;
        for (Card &c : m_cards) {
            if (c.group != g) {
                continue;
            }
            const QRectF r(GAP + (k % many) * (cw + GAP), y + (k / many) * (ch + 4), cw, ch);
            if (r.size() != c.rect.size()) {
                c.still = {};
                c.letters.reset();
            }
            c.rect = r;
            ++k;
        }
        y += ((k + many - 1) / many) * (ch + 4) + 4;
    }
    if (const int h = int(y) + 10; h != minimumHeight()) {
        setFixedHeight(h);
    }
}

int TitleCards::at(const QPointF &p) const
{
    for (int i = 0; i < m_cards.size(); ++i) {
        if (m_cards[i].rect.contains(p)) {
            return i;
        }
    }
    return -1;
}

void TitleCards::paintEvent(QPaintEvent *e)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setRenderHint(QPainter::SmoothPixmapTransform);
    QFont bold = font();
    bold.setWeight(QFont::DemiBold);
    for (int g = 0; g < m_heads.size(); ++g) {
        p.setFont(bold);
        p.setPen(t.text);
        Favor::fitText(p, QRectF(GAP + 2, m_heads[g], width() - 2 * GAP - 4, HEAD), Qt::AlignVCenter | Qt::AlignLeft, m_groups[g]);
    }
    const int here = at(m_at);
    if (here != m_running) {
        m_running = here;
        m_time = 0;
    }
    for (int i = 0; i < m_cards.size(); ++i) {
        Card &c = m_cards[i];
        if (!c.rect.intersects(QRectF(e->rect()))) {
            continue;
        }
        const double up = glide(HOVER + i, i == here ? 1 : 0, 0.05), born = glideFrom(BORN + i, 0, 1, 0.05 + 0.012 * (i % 6));
        const QRectF r = c.rect.adjusted(0, 0, 0, -NAME);
        p.save();
        p.setOpacity(born);
        const double grow = (0.94 + 0.06 * born) * (1 + 0.025 * up);
        p.translate(r.center());
        p.scale(grow, grow);
        p.translate(-r.center());
        for (int k = 1; k <= 4 && up > 0.01; ++k) {
            QColor g = t.accent;
            g.setAlphaF(float(0.09 * up / k));
            p.setPen(QPen(g, k * 3.0));
            p.setBrush(Qt::NoBrush);
            p.drawRoundedRect(r, 7, 7);
        }
        QPainterPath shape;
        shape.addRoundedRect(r, 7, 7);
        p.save();
        p.setClipPath(shape, Qt::IntersectClip);
        QLinearGradient back(r.topLeft(), r.bottomRight());
        back.setColorAt(0, Favor::mix(c.title.accent, t.raised, 0.20 + 0.1 * up));
        back.setColorAt(1, Favor::mix(c.title.accent, t.window, 0.05));
        p.fillRect(r, back);
        // In a card letters are larger than in the film, or nobody could read them.
        title::Title shown = c.title;
        shown.size *= c.group == 1 ? 2 : 1.35;
        shown.y = c.group == 1 ? 74 : shown.y;
        if (i == here && t.animations) {
            if (!c.letters) {
                c.letters = std::make_shared<title::Letters>(shown, r.size());
            }
            m_time = m_time > LASTS + 0.25 ? 0 : m_time + seconds();
            p.translate(r.topLeft());
            title::paint(p, r.size(), shown, *c.letters, qMin(m_time, LASTS), LASTS);
            goOn();
        } else {
            if (c.still.isNull() || c.still.devicePixelRatio() != devicePixelRatioF()) {
                c.still = Favor::titlePicture(shown, r.size(), devicePixelRatioF());
            }
            p.drawPixmap(r, c.still, QRectF(c.still.rect()));
        }
        p.restore();
        if (m_flash == i) {
            const double f = glide(FLASH, 0, 0.12);
            QColor white(255, 255, 255, int(150 * f));
            p.setPen(Qt::NoPen);
            p.setBrush(white);
            p.drawRoundedRect(r, 7, 7);
            m_flash = f < 0.01 ? -1 : m_flash;
        }
        p.setBrush(Qt::NoBrush);
        p.setPen(QPen(Favor::mix(t.accent, t.border, 0.6 * up), 1));
        p.drawRoundedRect(r, 7, 7);
        p.restore();
        p.setOpacity(born);
        p.setFont(Favor::smallFont());
        p.setPen(Favor::mix(t.text, t.textDim, up));
        Favor::fitText(p, QRectF(c.rect.left() + 1, c.rect.bottom() - NAME + 2, c.rect.width() - 2, NAME - 4), Qt::AlignCenter, c.name);
        p.setOpacity(1);
    }
}

void TitleCards::mousePressEvent(QMouseEvent *e)
{
    m_from = e->position();
    m_pressed = e->button() == Qt::LeftButton ? at(m_from) : -1;
}

void TitleCards::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    if (m_pressed >= 0 && (m_at - m_from).manhattanLength() > QApplication::startDragDistance()) {
        const int i = m_pressed;
        m_pressed = -1;
        drag(i);
        m_at = {-1, -1};
    }
    setCursor(at(m_at) >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void TitleCards::mouseReleaseEvent(QMouseEvent *)
{
    m_pressed = -1;
}

void TitleCards::mouseDoubleClickEvent(QMouseEvent *e)
{
    m_pressed = -1;
    if (const int i = at(e->position()); i >= 0) {
        hold(FLASH, 1);
        m_flash = i;
        update();
        Favor::addTitle(m_cards[i].title);
    }
}

void TitleCards::drag(int i)
{
    const Card &c = m_cards.at(i);
    const title::Title n = c.title;
    const QString bin = Favor::titleClip();
    const auto clip = bin.isEmpty() ? nullptr : pCore->projectItemModel()->getClipByBinID(bin);
    if (!clip || !QApplication::mouseButtons().testFlag(Qt::LeftButton)) {
        return;
    }
    const QList<int> before = clip->timelineInstances();
    auto *mime = new QMimeData;
    mime->setData(QStringLiteral("text/producerslist"), bin.toUtf8());
    mime->setData(QStringLiteral("text/dragid"), QUuid::createUuid().toByteArray());
    QPixmap pix(c.rect.size().toSize() * devicePixelRatioF());
    pix.setDevicePixelRatio(devicePixelRatioF());
    pix.fill(Qt::transparent);
    render(&pix, QPoint(), QRegion(c.rect.toRect()), RenderFlags());
    mime->setData(QStringLiteral("text/dragpixmapheight"), QByteArray::number(int(c.rect.height())));
    auto *drag = new QDrag(this);
    drag->setMimeData(mime);
    drag->setPixmap(pix);
    drag->setHotSpot((m_from - c.rect.topLeft()).toPoint());
    pCore->currentDoc()->commandStack()->beginMacro(i18nc("undo", "Add title"));
    drag->exec(Qt::CopyAction | Qt::MoveAction, Qt::CopyAction);
    // The timeline puts the clip in its place a moment after the hand lets go.
    QEventLoop wait;
    QTimer::singleShot(80, &wait, &QEventLoop::quit);
    wait.exec(QEventLoop::ExcludeUserInputEvents);
    endStep(dress(bin, before, n) >= 0);
}

void TitleCards::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    update();
}

void TitleCards::resizeEvent(QResizeEvent *)
{
    place();
}
