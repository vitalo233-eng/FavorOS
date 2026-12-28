// SPDX-License-Identifier: GPL-3.0-or-later
#include "deliver.h"
#include "core.h"
#include "dialogs/renderwidget.h"
#include "favortheme.h"
#include "kdenlivesettings.h"
#include "renderpresets/renderpresetrepository.hpp"

#include <KIO/OpenFileManagerWindowJob>
#include <KLocalizedString>
#include <QAction>
#include <QDir>
#include <QFileDialog>
#include <QFileInfo>
#include <QLabel>
#include <QLineEdit>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QPushButton>
#include <QScrollArea>
#include <QSlider>
#include <QHBoxLayout>
#include <QIcon>
#include <QVBoxLayout>

// --- Chips --------------------------------------------------------------------------------------

Chips::Chips(QWidget *parent)
    : QWidget(parent)
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    m_move.setDuration(Favor::tokens().animations ? 240 : 0);
    m_move.setEasingCurve(QEasingCurve::OutCubic);
    m_move.setStartValue(0.0);
    m_move.setEndValue(0.0);
    connect(&m_move, &QVariantAnimation::valueChanged, this, [this]() { update(); });
}

void Chips::setChoices(const QStringList &names)
{
    if (names == m_names) {
        return;
    }
    m_names = names;
    m_on.fill(true, names.size());
    m_on.resize(names.size(), true);
    m_current = qBound(0, m_current, qMax(0, int(names.size()) - 1));
    updateGeometry();
    update();
}

void Chips::setEnabledAt(int i, bool on)
{
    if (i < m_on.size() && m_on[i] != on) {
        m_on[i] = on;
        update();
    }
}

void Chips::setCurrent(int i)
{
    if (i == m_current) {
        return;
    }
    const double from = m_move.currentValue().toDouble();
    m_current = i;
    m_move.stop();
    m_move.setStartValue(from);
    m_move.setEndValue(double(i));
    m_move.start();
}

QSize Chips::sizeHint() const
{
    int w = 0;
    for (const QString &n : m_names) {
        w += fontMetrics().horizontalAdvance(n) + 20;
    }
    return {w, 30};
}

QSize Chips::minimumSizeHint() const
{
    return {120, 30};
}

void Chips::mousePressEvent(QMouseEvent *e)
{
    const int i = m_names.isEmpty() ? -1 : int(e->position().x() * m_names.size() / qMax(1, width()));
    if (e->button() == Qt::LeftButton && i >= 0 && i < m_names.size() && m_on[i]) {
        setCurrent(i);
        Q_EMIT chosen(i);
    }
}

void Chips::mouseMoveEvent(QMouseEvent *e)
{
    const int i = m_names.isEmpty() ? -1 : int(e->position().x() * m_names.size() / qMax(1, width()));
    if (i != m_hover) {
        m_hover = i;
        setCursor(i >= 0 && i < m_on.size() && m_on[i] ? Qt::PointingHandCursor : Qt::ArrowCursor);
        update();
    }
}

void Chips::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void Chips::paintEvent(QPaintEvent *)
{
    if (m_names.isEmpty()) {
        return;
    }
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setPen(Qt::NoPen);
    p.setBrush(t.field);
    p.drawRoundedRect(QRectF(rect()), 7, 7);
    const double w = width() / double(m_names.size());
    p.setBrush(Favor::mix(t.accent, t.raised, isEnabled() ? 0.32 : 0.1));
    p.drawRoundedRect(QRectF(m_move.currentValue().toDouble() * w + 2, 2, w - 4, height() - 4), 5.5, 5.5);
    for (int i = 0; i < m_names.size(); ++i) {
        p.setPen(!m_on[i] || !isEnabled() ? t.textFaint : i == m_current || i == m_hover ? t.text : t.textDim);
        p.drawText(QRectF(i * w + 4, 0, w - 8, height()), Qt::AlignCenter, fontMetrics().elidedText(m_names[i], Qt::ElideRight, int(w - 8)));
    }
}

// --- Cards --------------------------------------------------------------------------------------

FormatCards::FormatCards(QWidget *parent)
    : QWidget(parent)
{
    setMouseTracking(true);
    QSizePolicy s(QSizePolicy::Expanding, QSizePolicy::Fixed);
    s.setHeightForWidth(true);
    setSizePolicy(s);
}

void FormatCards::setCards(const QList<Card> &cards)
{
    m_cards = cards;
    updateGeometry();
}

void FormatCards::setCurrent(const QString &id)
{
    m_current = id;
    update();
}

static int cardColumns(int w)
{
    return w < 250 ? 2 : 3;
}

int FormatCards::heightForWidth(int w) const
{
    const int n = cardColumns(w);
    return int((m_cards.size() + n - 1) / n) * 72 - 8;
}

QSize FormatCards::sizeHint() const
{
    return {300, heightForWidth(width() > 100 ? width() : 300)};
}

QRectF FormatCards::place(int i) const
{
    const int n = cardColumns(width());
    const double w = (width() - 8.0 * (n - 1)) / n;
    return {(i % n) * (w + 8), (i / n) * 72.0, w, 64};
}

int FormatCards::at(const QPointF &p) const
{
    for (int i = 0; i < m_cards.size(); ++i) {
        if (place(i).contains(p)) {
            return i;
        }
    }
    return -1;
}

void FormatCards::mousePressEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i >= 0 && e->button() == Qt::LeftButton) {
        setCurrent(m_cards[i].id);
        Q_EMIT chosen(m_current);
    }
}

void FormatCards::mouseMoveEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i != m_hover) {
        m_hover = i;
        setCursor(i < 0 ? Qt::ArrowCursor : Qt::PointingHandCursor);
        update();
    }
}

void FormatCards::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void FormatCards::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    QFont big = font();
    big.setWeight(QFont::DemiBold);
    big.setPointSizeF(big.pointSizeF() + 1);
    for (int i = 0; i < m_cards.size(); ++i) {
        const Card &c = m_cards[i];
        const QRectF r = place(i).adjusted(0.5, 0.5, -0.5, -0.5);
        const bool on = c.id == m_current;
        QLinearGradient fill(r.topLeft(), r.bottomLeft());
        const QColor base = on ? Favor::mix(t.accent, t.raised, 0.30) : i == m_hover ? t.hover : t.raised;
        fill.setColorAt(0, base.lighter(108));
        fill.setColorAt(1, base);
        p.setPen(QPen(on ? t.accent : t.border, on ? 1.4 : 1));
        p.setBrush(fill);
        p.drawRoundedRect(r, 8, 8);
        p.setPen(t.text);
        p.setFont(big);
        p.drawText(r.adjusted(4, 12, -4, 0), Qt::AlignHCenter | Qt::AlignTop, c.name);
        p.setPen(on ? Favor::mix(t.text, t.accent, 0.6) : t.textDim);
        p.setFont(Favor::smallFont());
        p.drawText(r.adjusted(4, 0, -4, -11), Qt::AlignHCenter | Qt::AlignBottom, p.fontMetrics().elidedText(c.about, Qt::ElideRight, int(r.width() - 8)));
    }
}

// --- Queue --------------------------------------------------------------------------------------

RenderQueue::RenderQueue(QWidget *parent)
    : QWidget(parent)
{
    setMouseTracking(true);
    setMinimumWidth(200);
    connect(&m_tick, &QTimer::timeout, this, [this]() {
        if (isVisible()) {
            refresh();
        }
    });
    m_tick.start(40);
}

void RenderQueue::setSource(RenderWidget *source)
{
    m_source = source;
    refresh();
}

bool RenderQueue::busy() const
{
    return std::any_of(m_jobs.begin(), m_jobs.end(), [](const Job &j) { return j.status < FINISHEDJOB; });
}

void RenderQueue::refresh()
{
    QList<Job> jobs;
    bool moved = false;
    if (m_source) {
        const auto *tree = m_source->m_view.running_jobs;
        for (int i = 0; i < tree->topLevelItemCount(); ++i) {
            const auto *item = static_cast<RenderJobItem *>(tree->topLevelItem(i));
            Job j;
            j.path = item->data(1, Qt::DisplayRole).toString();
            j.note = item->data(1, Qt::UserRole).toString();
            j.status = item->status();
            j.progress = j.status == FINISHEDJOB ? 100 : item->data(1, RenderWidget::ProgressRole).toInt();
            if (j.status == FINISHEDJOB) {
                j.buttons = {Play, Folder, Remove};
            } else if (j.status == FAILEDJOB) {
                j.buttons = {Log, Remove};
            } else if (j.status == ABORTEDJOB) {
                j.buttons = {Remove};
            } else {
                j.buttons = {Cancel};
            }
            double &shown = m_shown[j.path];
            const double to = j.progress;
            if (to < shown) {
                shown = to;
                moved = true;
            } else if (to - shown > 0.05) {
                shown += Favor::tokens().animations ? (to - shown) * 0.12 : to - shown;
                moved = true;
            }
            jobs << j;
        }
    }
    const bool same = jobs.size() == m_jobs.size() && std::equal(jobs.begin(), jobs.end(), m_jobs.begin(), [](const Job &a, const Job &b) {
                          return a.path == b.path && a.note == b.note && a.status == b.status;
                      });
    if (!same || moved) {
        m_jobs = jobs;
        update();
    }
}

QRectF RenderQueue::place(int i) const
{
    return {8, 40 + i * 92.0, width() - 16.0, 84};
}

QRectF RenderQueue::buttonRect(int job, int button) const
{
    const QRectF r = place(job);
    const int n = int(m_jobs[job].buttons.size());
    return {r.right() - 8 - (n - button) * 28.0, r.top() + 8, 26, 24};
}

void RenderQueue::mouseMoveEvent(QMouseEvent *e)
{
    int job = -1, button = -1;
    for (int i = 0; i < m_jobs.size(); ++i) {
        if (place(i).contains(e->position())) {
            job = i;
            for (int b = 0; b < m_jobs[i].buttons.size(); ++b) {
                if (buttonRect(i, b).contains(e->position())) {
                    button = b;
                }
            }
        }
    }
    if (job != m_hoverJob || button != m_hoverButton) {
        m_hoverJob = job;
        m_hoverButton = button;
        setCursor(button < 0 ? Qt::ArrowCursor : Qt::PointingHandCursor);
        const QString tips[] = {i18n("Play"), i18n("Show in Folder"), i18n("What went wrong"), i18n("Cancel"), i18n("Remove from the list")};
        setToolTip(button < 0 ? QString() : tips[m_jobs[job].buttons[button]]);
        update();
    }
}

void RenderQueue::leaveEvent(QEvent *)
{
    m_hoverJob = m_hoverButton = -1;
    update();
}

void RenderQueue::mousePressEvent(QMouseEvent *e)
{
    mouseMoveEvent(e);
    if (!m_source || m_hoverButton < 0 || e->button() != Qt::LeftButton) {
        return;
    }
    const Job j = m_jobs[m_hoverJob];
    auto *tree = m_source->m_view.running_jobs;
    auto *item = tree->topLevelItem(m_hoverJob);
    if (!item) {
        return;
    }
    tree->setCurrentItem(item);
    switch (j.buttons[m_hoverButton]) {
    case Play:
        m_source->slotPlayRendering(item, 1);
        break;
    case Folder:
        KIO::highlightInFileManager({QUrl::fromLocalFile(j.path)});
        break;
    case Log:
        m_source->showNormal();
        m_source->raise();
        m_source->activateWindow();
        break;
    case Cancel:
    case Remove:
        m_source->slotAbortCurrentJob();
        break;
    }
    refresh();
}

void RenderQueue::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    QFont head = font();
    head.setWeight(QFont::DemiBold);
    p.setFont(head);
    p.setPen(t.text);
    p.drawText(QRectF(14, 6, width() - 28, 28), Qt::AlignVCenter | Qt::AlignLeft, i18n("Render Queue"));
    if (m_jobs.isEmpty()) {
        p.setPen(QPen(t.textFaint, 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        const QPointF c(width() / 2.0, 110);
        p.drawRoundedRect(QRectF(c.x() - 24, c.y() - 16, 48, 32), 5, 5);
        for (int i = 0; i < 4; ++i) {
            p.drawLine(c + QPointF(-24 + 9.6 * (i + 1), -16), c + QPointF(-24 + 9.6 * (i + 1), -10));
            p.drawLine(c + QPointF(-24 + 9.6 * (i + 1), 16), c + QPointF(-24 + 9.6 * (i + 1), 10));
        }
        p.setFont(font());
        p.setPen(t.textDim);
        p.drawText(QRectF(14, 142, width() - 28, 60), Qt::AlignHCenter | Qt::AlignTop | Qt::TextWordWrap, i18n("Finished films will be here"));
        return;
    }
    for (int i = 0; i < m_jobs.size(); ++i) {
        const Job &j = m_jobs[i];
        const QRectF r = place(i).adjusted(0.5, 0.5, -0.5, -0.5);
        const QColor tint = j.status == FINISHEDJOB ? t.ok : j.status == FAILEDJOB ? t.danger : j.status == ABORTEDJOB ? t.textFaint : t.accent;
        p.setPen(QPen(t.border, 1));
        p.setBrush(i == m_hoverJob ? t.hover : t.raised);
        p.drawRoundedRect(r, 8, 8);
        const double left = r.left() + 12, textRight = m_jobs[i].buttons.isEmpty() ? r.right() - 12 : buttonRect(i, 0).left() - 6;
        p.setFont(head);
        p.setPen(t.text);
        p.drawText(QRectF(left, r.top() + 8, textRight - left, 24), Qt::AlignVCenter | Qt::AlignLeft,
                   p.fontMetrics().elidedText(QFileInfo(j.path).fileName(), Qt::ElideMiddle, int(textRight - left)));
        p.setFont(Favor::smallFont());
        p.setPen(j.status == FINISHEDJOB || j.status == FAILEDJOB ? tint : t.textDim);
        p.drawText(QRectF(left, r.top() + 34, r.width() - 80, 18), Qt::AlignVCenter | Qt::AlignLeft,
                   p.fontMetrics().elidedText(j.note, Qt::ElideRight, int(r.width() - 80)));
        const double done = m_shown.value(j.path) / 100;
        p.setFont(Favor::digitsFont());
        p.setPen(t.text);
        if (j.status < FAILEDJOB) {
            p.drawText(QRectF(r.right() - 72, r.top() + 34, 60, 18), Qt::AlignVCenter | Qt::AlignRight, QStringLiteral("%1 %").arg(qRound(done * 100)));
        }
        const QRectF bar(left, r.bottom() - 20, r.width() - 24, 6);
        p.setPen(Qt::NoPen);
        p.setBrush(t.field);
        p.drawRoundedRect(bar, 3, 3);
        if (done > 0.001 && j.status < FAILEDJOB) {
            QRectF full = bar;
            full.setWidth(qMax(6.0, bar.width() * done));
            QLinearGradient g(full.topLeft(), full.topRight());
            g.setColorAt(0, Favor::mix(tint, t.raised, 0.55));
            g.setColorAt(1, tint);
            p.setBrush(g);
            p.drawRoundedRect(full, 3, 3);
        }
        for (int b = 0; b < j.buttons.size(); ++b) {
            const QRectF at = buttonRect(i, b);
            const bool on = i == m_hoverJob && b == m_hoverButton;
            if (on) {
                p.setPen(Qt::NoPen);
                p.setBrush(t.press);
                p.drawRoundedRect(at, 5, 5);
            }
            const QPointF c = at.center();
            p.setPen(QPen(on ? t.text : t.textDim, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p.setBrush(Qt::NoBrush);
            switch (j.buttons[b]) {
            case Play:
                p.drawPolygon(QPolygonF({c + QPointF(-3.5, -5), c + QPointF(5, 0), c + QPointF(-3.5, 5)}));
                break;
            case Folder:
                p.drawPolygon(QPolygonF({c + QPointF(-6.5, -5), c + QPointF(-2, -5), c + QPointF(0, -3), c + QPointF(6.5, -3), c + QPointF(6.5, 5), c + QPointF(-6.5, 5)}));
                break;
            case Log:
                p.drawEllipse(c, 6, 6);
                p.drawLine(c + QPointF(0, -3), c + QPointF(0, 0.6));
                p.drawPoint(c + QPointF(0, 3.2));
                break;
            default:
                p.drawLine(c + QPointF(-4, -4), c + QPointF(4, 4));
                p.drawLine(c + QPointF(4, -4), c + QPointF(-4, 4));
            }
        }
    }
}

// --- Page ---------------------------------------------------------------------------------------

/// Kinds of files; for each, the presets of graphics cards by the encoder they need, then the one
/// of the processor.
static const QHash<QString, QList<std::pair<QString, QString>>> &presets()
{
    static const QHash<QString, QList<std::pair<QString, QString>>> all = {
        {QStringLiteral("h264"),
         {{QStringLiteral("h264_nvenc"), QStringLiteral("NVENC H264 VBR")},
          {QStringLiteral("h264_vaapi"), QStringLiteral("VAAPI H264")},
          {QStringLiteral("h264_qsv"), QStringLiteral("Quick Sync Intel H264")},
          {{}, QStringLiteral("MP4-H264/AAC")}}},
        {QStringLiteral("h265"),
         {{QStringLiteral("hevc_nvenc"), QStringLiteral("NVENC H265 VBR")},
          {QStringLiteral("hevc_vaapi"), QStringLiteral("VAAPI H265")},
          {QStringLiteral("hevc_qsv"), QStringLiteral("Quick Sync Intel H265")},
          {{}, QStringLiteral("MP4-H265 (HEVC)")}}},
        {QStringLiteral("av1"),
         {{QStringLiteral("av1_nvenc"), QStringLiteral("NVENC AV1 VBR")},
          {QStringLiteral("av1_vaapi"), QStringLiteral("VAAPI AV1")},
          {{}, QStringLiteral("WebM-AV1/Opus (libre-dav1d)")}}},
        {QStringLiteral("prores"), {{{}, QStringLiteral("ProRes 422 HQ")}}},
        {QStringLiteral("gif"), {{{}, QStringLiteral("GIF High Quality")}}},
        {QStringLiteral("sound"), {{{}, QStringLiteral("WAV")}}},
    };
    return all;
}

QString Deliver::preset(const QString &format, bool gpu)
{
    const QStringList can = KdenliveSettings::supportedHWCodecs();
    for (const auto &[codec, name] : presets().value(format)) {
        if ((codec.isEmpty() || (gpu && can.contains(codec))) && RenderPresetRepository::get()->presetExists(name)) {
            return name;
        }
    }
    return {};
}

bool Deliver::gpuCan(const QString &format)
{
    return preset(format, true) != preset(format, false);
}

static QLabel *caption(const QString &text, QWidget *parent)
{
    auto *l = new QLabel(text, parent);
    QPalette p = l->palette();
    p.setColor(QPalette::WindowText, Favor::tokens().textDim);
    l->setPalette(p);
    return l;
}

Deliver::Deliver(QWidget *parent)
    : QWidget(parent)
    , m_cards(new FormatCards(this))
    , m_name(new QLineEdit(this))
    , m_folder(new QLineEdit(this))
    , m_size(new Chips(this))
    , m_encoder(new Chips(this))
    , m_range(new Chips(this))
    , m_quality(new QSlider(Qt::Horizontal, this))
    , m_qualityText(new QLabel(this))
    , m_summary(new QLabel(this))
    , m_warning(new QLabel(this))
    , m_picture(new QWidget(this))
    , m_answers(new QWidget(this))
    , m_go(new QPushButton(i18n("Start Export"), this))
{
    m_cards->setCards({{QStringLiteral("h264"), QStringLiteral("H.264"), i18n("Plays everywhere")},
                       {QStringLiteral("h265"), QStringLiteral("H.265"), i18n("Smaller file")},
                       {QStringLiteral("av1"), QStringLiteral("AV1"), i18n("For the web")},
                       {QStringLiteral("prores"), QStringLiteral("ProRes"), i18n("For further work")},
                       {QStringLiteral("gif"), QStringLiteral("GIF"), i18n("Short loop")},
                       {QStringLiteral("sound"), QStringLiteral("WAV"), i18n("Sound only")}});
    m_encoder->setChoices({i18nc("encoder", "Automatic"), i18n("Graphics Card"), i18n("Processor")});
    m_range->setChoices({i18n("Whole Film"), i18n("Marked Part")});
    m_quality->setRange(0, 100);
    m_quality->setValue(75);
    m_folder->setReadOnly(true);
    m_folder->setFocusPolicy(Qt::NoFocus);
    m_folder->setCursor(Qt::PointingHandCursor);
    m_folder->installEventFilter(this);
    m_folder->setMinimumHeight(30);
    m_folder->setTextMargins(6, 0, 4, 0);
    connect(m_folder->addAction(QIcon::fromTheme(QStringLiteral("folder-open")), QLineEdit::TrailingPosition), &QAction::triggered, this, &Deliver::chooseFolder);
    m_name->setTextMargins(6, 0, 4, 0);
    new QHBoxLayout(m_answers);
    m_answers->layout()->setContentsMargins(0, 0, 0, 0);
    m_answers->hide();
    m_warning->setWordWrap(true);
    QPalette warn = m_warning->palette();
    warn.setColor(QPalette::WindowText, Favor::tokens().warn);
    m_warning->setPalette(warn);
    m_go->setProperty("favorPrimary", true);
    m_go->setMinimumHeight(38);
    m_name->setMinimumHeight(30);

    auto *inside = new QWidget(this);
    auto *l = new QVBoxLayout(inside);
    l->setContentsMargins(12, 10, 12, 10);
    l->setSpacing(6);
    const auto group = [&](const QString &name, QWidget *w, QVBoxLayout *to) {
        to->addWidget(caption(name, this));
        to->addWidget(w);
        to->addSpacing(8);
    };
    group(i18n("Format"), m_cards, l);
    group(i18n("File Name"), m_name, l);
    group(i18n("Folder"), m_folder, l);
    auto *pl = new QVBoxLayout(m_picture);
    pl->setContentsMargins(0, 0, 0, 0);
    pl->setSpacing(6);
    group(i18n("Resolution"), m_size, pl);
    auto *ql = new QHBoxLayout;
    ql->addWidget(caption(i18n("Quality"), this));
    ql->addStretch();
    ql->addWidget(m_qualityText);
    pl->addLayout(ql);
    pl->addWidget(m_quality);
    pl->addSpacing(8);
    group(i18n("Encoder"), m_encoder, pl);
    l->addWidget(m_picture);
    group(i18n("What to Export"), m_range, l);
    l->addStretch();
    auto *scroll = new QScrollArea(this);
    scroll->setFrameShape(QFrame::NoFrame);
    scroll->setWidgetResizable(true);
    scroll->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
    scroll->setWidget(inside);
    auto *all = new QPushButton(i18n("All Settings…"), this);
    all->setMinimumHeight(38);
    auto *outer = new QVBoxLayout(this);
    outer->setContentsMargins(0, 0, 0, 0);
    outer->setSpacing(0);
    outer->addWidget(scroll, 1);
    auto *foot = new QVBoxLayout;
    foot->setContentsMargins(12, 6, 12, 12);
    foot->setSpacing(8);
    foot->addWidget(m_warning);
    foot->addWidget(m_answers);
    foot->addWidget(m_summary);
    auto *buttons = new QHBoxLayout;
    buttons->setSpacing(8);
    buttons->addWidget(all);
    buttons->addWidget(m_go, 1);
    foot->addLayout(buttons);
    outer->addLayout(foot);
    m_warning->hide();

    connect(m_cards, &FormatCards::chosen, this, &Deliver::apply);
    connect(m_size, &Chips::chosen, this, &Deliver::apply);
    connect(m_encoder, &Chips::chosen, this, &Deliver::apply);
    connect(m_range, &Chips::chosen, this, &Deliver::apply);
    connect(m_quality, &QSlider::valueChanged, this, &Deliver::apply);
    connect(m_name, &QLineEdit::editingFinished, this, &Deliver::applyName);
    connect(m_go, &QPushButton::clicked, this, &Deliver::start);
    connect(all, &QPushButton::clicked, this, [this]() {
        if (m_source) {
            m_source->showNormal();
            m_source->raise();
            m_source->activateWindow();
        }
    });
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (isVisible()) {
            follow();
        }
    });
    m_watch.start(300);
}

bool Deliver::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_folder && e->type() == QEvent::MouseButtonRelease) {
        chooseFolder();
        return true;
    }
    return QWidget::eventFilter(o, e);
}

void Deliver::chooseFolder()
{
    if (!m_source) {
        return;
    }
    const QFileInfo now(m_source->m_view.out_file->url().toLocalFile());
    const QString dir = QFileDialog::getExistingDirectory(this, i18n("Folder"), now.absolutePath());
    if (!dir.isEmpty()) {
        m_source->m_view.out_file->setUrl(QUrl::fromLocalFile(QDir(dir).filePath(now.fileName())));
        follow();
    }
}

QList<QSize> Deliver::sizes() const
{
    const QSize f = pCore->getCurrentFrameSize();
    QList<QSize> out = {f};
    // By the shorter side, so that a film for a phone is called the same way.
    for (int s : {2160, 1440, 1080, 720}) {
        const int small = qMin(f.width(), f.height());
        if (s != small && out.size() < 4) {
            out << QSize(qRound(f.width() * double(s) / small / 2) * 2, qRound(f.height() * double(s) / small / 2) * 2);
        }
    }
    return out;
}

void Deliver::setSource(RenderWidget *source)
{
    const bool first = m_source != source;
    m_source = source;
    if (!source) {
        return;
    }
    if (first) {
        // The kind of file used the last time, else the common one.
        QString format = QStringLiteral("h264");
        bool gpu = true;
        for (auto it = presets().cbegin(); it != presets().cend(); ++it) {
            for (const auto &[codec, name] : it.value()) {
                if (name == KdenliveSettings::renderProfile()) {
                    format = it.key();
                    gpu = !codec.isEmpty() || !gpuCan(format);
                }
            }
        }
        m_cards->setCurrent(format);
        m_encoder->setCurrent(gpu ? 0 : 2);
        apply();
    }
    follow();
}

void Deliver::apply()
{
    if (!m_source || m_reading) {
        return;
    }
    auto &v = m_source->m_view;
    const QString format = m_cards->current();
    const QString name = preset(format, m_encoder->current() != 2);
    if (name.isEmpty()) {
        m_warning->setText(i18n("This kind of file cannot be made here: the encoder is missing"));
        m_warning->show();
        m_go->setEnabled(false);
        return;
    }
    if (m_source->m_currentProfile != name) {
        v.searchLine->clear();
        m_source->focusItem(name);
        if (m_source->m_currentProfile != name) {
            m_source->m_currentProfile = name;
            KdenliveSettings::setRenderProfile(name);
            m_source->loadProfile();
        }
    }
    const QList<QSize> all = sizes();
    const int size = qBound(0, m_size->current(), int(all.size()) - 1);
    v.render_at_preview_res->setChecked(false);
    if (size > 0) {
        v.rescale->setChecked(true);
        QSignalBlocker a(v.rescale_width), b(v.rescale_height);
        v.rescale_width->setValue(all[size].width());
        v.rescale_height->setValue(all[size].height());
    } else {
        v.rescale->setChecked(false);
    }
    v.qualityGroup->setChecked(true);
    v.quality->setValue(qRound(v.quality->maximum() * m_quality->value() / 100.0));
    (m_range->current() == 1 ? v.render_zone : v.render_full)->setChecked(true);
    m_source->slotRenderModeChanged();
    m_source->refreshParams();
    follow();
}

void Deliver::applyName()
{
    if (!m_source || m_name->text().trimmed().isEmpty()) {
        return;
    }
    const QFileInfo now(m_source->m_view.out_file->url().toLocalFile());
    QString name = m_name->text().trimmed();
    name.replace(QLatin1Char('/'), QLatin1Char('-'));
    m_source->m_view.out_file->setUrl(QUrl::fromLocalFile(now.dir().filePath(name + QLatin1Char('.') + now.suffix())));
    follow();
}

/// Shows what the render window has now: the project, its length and size may have changed.
void Deliver::follow()
{
    if (!m_source) {
        return;
    }
    m_reading = true;
    const auto &v = m_source->m_view;
    const QFileInfo out(v.out_file->url().toLocalFile());
    if (!m_name->hasFocus() && m_name->text() != out.completeBaseName()) {
        m_name->setText(out.completeBaseName());
    }
    QString folder = out.absolutePath();
    if (folder.startsWith(QDir::homePath())) {
        folder.replace(0, QDir::homePath().size(), QStringLiteral("~"));
    }
    folder = m_folder->fontMetrics().elidedText(folder, Qt::ElideMiddle, qMax(60, m_folder->width() - 48));
    if (m_folder->text() != folder) {
        m_folder->setText(folder);
    }
    m_folder->setToolTip(out.absolutePath());
    const QList<QSize> all = sizes();
    QStringList names;
    for (const QSize &s : all) {
        const int small = qMin(s.width(), s.height());
        names << (small == 2160 ? QStringLiteral("4K") : QStringLiteral("%1p").arg(small));
    }
    m_size->setChoices(names);
    const QString format = m_cards->current();
    m_picture->setVisible(format != QLatin1String("sound"));
    const bool gpu = gpuCan(format);
    m_encoder->setEnabledAt(1, gpu);
    if (!gpu && m_encoder->current() == 1) {
        m_encoder->setCurrent(0);
    }
    const bool scaled = format == QLatin1String("prores") || format == QLatin1String("gif");
    m_quality->setEnabled(!scaled);
    const int q = m_quality->value();
    m_qualityText->setText(scaled ? i18nc("quality", "Fixed") : q >= 90 ? i18nc("quality", "Best") : q >= 60 ? i18nc("quality", "High") : q >= 30 ? i18nc("quality", "Medium") : i18nc("quality", "Small File"));
    const QSize s = all.value(qBound(0, m_size->current(), int(all.size()) - 1));
    const QString length = pCore->timecode().getDisplayTimecodeFromFrames(qMax(0, m_source->m_renderDuration), false);
    m_summary->setText(format == QLatin1String("sound") ? length
                                                        : QStringLiteral("%1 × %2  ·  %3 fps  ·  %4").arg(s.width()).arg(s.height()).arg(QLocale().toString(pCore->getCurrentFps(), 'g', 4), length));
    const QString warning = v.infoMessage->isHidden() ? QString() : v.infoMessage->text();
    m_warning->setText(warning);
    m_warning->setVisible(!warning.isEmpty());
    // What the render window asks (a film from a phone has an uneven frame rate) is answered here.
    const QList<QAction *> asked = warning.isEmpty() ? QList<QAction *>() : v.infoMessage->actions();
    QStringList key;
    for (const QAction *a : asked) {
        key << a->text();
    }
    if (m_answers->property("asked").toStringList() != key) {
        m_answers->setProperty("asked", key);
        qDeleteAll(m_answers->findChildren<QPushButton *>());
        for (QAction *a : asked) {
            auto *b = new QPushButton(a->text(), m_answers);
            b->setMinimumHeight(30);
            connect(b, &QPushButton::clicked, a, &QAction::trigger, Qt::QueuedConnection);
            m_answers->layout()->addWidget(b);
        }
        m_answers->setVisible(!asked.isEmpty());
    }
    m_go->setEnabled(v.buttonRender->isEnabled() && pCore->projectDuration() > 1);
    m_reading = false;
}

void Deliver::choose(const QString &format, int encoder, bool marked, const QString &name, int size)
{
    m_cards->setCurrent(format);
    m_encoder->setCurrent(encoder);
    m_size->setCurrent(size);
    m_range->setCurrent(marked);
    apply();
    m_name->setText(name);
    applyName();
}

void Deliver::start()
{
    applyName();
    apply();
    if (m_source) {
        m_source->slotPrepareExport();
    }
}
