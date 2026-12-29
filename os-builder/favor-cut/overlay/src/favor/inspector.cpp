// SPDX-License-Identifier: GPL-3.0-or-later
#include "inspector.h"
#include "assets/keyframes/model/keyframemodellist.hpp"
#include "assets/model/assetparametermodel.hpp"
#include "bin/projectclip.h"
#include "bin/projectitemmodel.h"
#include "core.h"
#include "monitor/monitormanager.h"
#include "doc/docundostack.hpp"
#include "doc/kdenlivedoc.h"
#include "effects/effectstack/model/effectitemmodel.hpp"
#include "effects/effectstack/model/effectstackmodel.hpp"
#include "favortheme.h"
#include "mainwindow.h"
#include "assets/model/assetcommand.hpp"
#include "soundcurve.h"
#include "titlehandles.h"
#include "titles.h"
#include "reframe.h"
#include "monitor/monitor.h"
#include "timeline2/model/clipmodel.hpp"
#include "timeline2/model/timelineitemmodel.hpp"
#include "timeline2/view/timelinecontroller.h"
#include "timeline2/view/timelinewidget.h"

#include <KLocalizedString>
#include <QTimer>
#include <QKeyEvent>
#include <QLineEdit>
#include <QColorDialog>
#include <QFontComboBox>
#include <QLocale>
#include <QPlainTextEdit>
#include <QMouseEvent>
#include <QPainter>
#include <QMenu>
#include <QPainterPath>
#include <QScopeGuard>

static constexpr double TABS = 40, HEAD = 34, ROW = 30, GAP = 8, SIDE = 12;
static const char *const TRANSFORM = "qtblend", *const CROP = "qtcrop", *const VOLUME = "volume", *const BALANCE = "audiobalance", *const UPSCALE = "favor_upscale", *const MOTION = "favor_motion", *const SOUND = "favor_sound", *const VOICE = "favor_voice", *const BLEND = "favor_blend", *const TITLE = "favor_title";
static constexpr double GRAPH = 176, WORDS = 82;
using favor::sound::Sound;
using favor::title::Title;

Inspector::Inspector(QWidget *parent)
    : QWidget(parent)
    , m_edit(new QLineEdit(this))
    , m_curve(new SoundCurve(this))
    , m_words(new QPlainTextEdit(this))
    , m_font(new QFontComboBox(this))
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    m_edit->hide();
    m_edit->setAlignment(Qt::AlignCenter);
    m_edit->setFrame(false);
    m_edit->installEventFilter(this);
    const QString px = i18nc("pixels, a unit", "px");
    m_sections[0] = {
        {i18nc("inspector", "Transform"),
         QLatin1String(TRANSFORM),
         {{Zoom, Pair, i18n("Zoom"), 1, 0, 4, 0.01, 100, 3, {}, 0.005},
          {Position, Pair, i18nc("inspector", "Position"), 0, -1920, 1920, -20000, 20000, 0, {}, 1},
          {Rotation, Slide, i18nc("inspector", "Rotation"), 0, -180, 180, -360, 360, 1, QStringLiteral("°"), 0.5},
          {Flip, Switches, i18n("Flip"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector", "Horizontal"), i18nc("inspector", "Vertical")}},
          {Follow, Switches, i18nc("inspector", "Smart Frame"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector", "Follow the Face")}}}},
        {i18n("Cropping"),
         QLatin1String(CROP),
         {{CropLeft, Slide, i18nc("inspector", "Crop Left"), 0, 0, 1920, 0, 20000, 0, px, 1},
          {CropRight, Slide, i18nc("inspector", "Crop Right"), 0, 0, 1920, 0, 20000, 0, px, 1},
          {CropTop, Slide, i18nc("inspector", "Crop Top"), 0, 0, 1080, 0, 20000, 0, px, 1},
          {CropBottom, Slide, i18nc("inspector", "Crop Bottom"), 0, 0, 1080, 0, 20000, 0, px, 1},
          {Rounding, Slide, i18n("Corner Radius"), 0, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5}}},
        {i18n("Composite"), QLatin1String(TRANSFORM), {{Opacity, Slide, i18nc("inspector", "Opacity"), 100, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5}, {Blend, Menu, i18nc("inspector", "Blend Mode"), 0, 0, 29, 0, 29, 0, {}, 0}}},
        {i18n("Speed Change"),
         {},
         {{Speed, Slide, i18n("Speed"), 100, 10, 1000, 1, 10000, 0, QStringLiteral("%"), 1},
          {SpeedWays, Switches, i18n("Direction"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector", "Reverse"), i18n("Keep Pitch")}},
          {Smooth, Switches, i18nc("inspector", "Smooth Motion"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector", "Draw Missing Frames")}}}},
        {i18nc("inspector", "Super Scale"),
         QLatin1String(UPSCALE),
         {{Detail, Slide, i18nc("inspector", "Detail"), 0, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5},
          {Clean, Slide, i18nc("inspector", "Clean Up"), 30, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5}}},
    };
    const QString dB = i18nc("decibel, a unit", "dB"), ms = i18nc("milliseconds, a unit", "ms");
    m_sections[1] = {
        {i18n("Volume"), QLatin1String(VOLUME), {{Volume, Slide, i18n("Volume"), 0, -60, 24, -100, 50, 1, i18nc("decibel, a unit", "dB"), 0.2}}},
        {i18nc("inspector", "Pan"), QLatin1String(BALANCE), {{Balance, Slide, i18n("Left / Right"), 0, -100, 100, -100, 100, 0, {}, 1}}},
        {i18nc("inspector, sound", "Clear Voice"),
         QLatin1String(VOICE),
         {{VoiceClean, Slide, i18nc("inspector, sound", "Without Noise"), 0, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5},
          {VoiceLevel, Slide, i18nc("inspector, sound", "Even Loudness"), 0, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5}}},
        {i18nc("inspector, sound", "Equalizer"),
         {},
         {{Equal, Curve, {}, 0, 0, 1, 0, 1, 0, {}, 0},
          {Presets, Switches, i18nc("inspector, ready sounds", "Presets"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("ready sound", "Voice"), i18nc("ready sound", "Warm"), i18nc("ready sound", "Bright"), i18nc("ready sound", "Phone")}}}},
        {i18nc("inspector, sound", "Dynamics"),
         {},
         {{Threshold, Slide, i18nc("inspector, sound", "Compressor"), 0, -60, 0, -60, 0, 1, dB, 0.2},
          {Ratio, Slide, i18nc("inspector, sound", "Ratio"), 3, 1, 20, 1, 50, 1, QStringLiteral(":1"), 0.05},
          {Attack, Slide, i18nc("inspector, sound", "Attack"), 10, 0.1, 100, 0.1, 500, 1, ms, 0.2},
          {Release, Slide, i18nc("inspector, sound", "Release"), 150, 5, 1000, 5, 5000, 0, ms, 2},
          {Makeup, Slide, i18nc("inspector, sound", "Make-up"), 0, -24, 24, -24, 24, 1, dB, 0.1},
          {Gate, Slide, i18nc("inspector, sound", "Noise Gate"), -80, -80, 0, -80, 0, 1, dB, 0.2},
          {Limit, Slide, i18nc("inspector, sound", "Limiter"), 0, -40, 0, -40, 0, 1, dB, 0.2}}},
        {i18n("Speed Change"),
         {},
         {{Speed, Slide, i18n("Speed"), 100, 10, 1000, 1, 10000, 0, QStringLiteral("%"), 1},
          {SpeedWays, Switches, i18n("Direction"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector", "Reverse"), i18n("Keep Pitch")}}}},
    };
    m_sections[2] = {m_sections[1][3], m_sections[1][4]}; // of a whole track
    m_sections[3] = {
        {i18nc("inspector", "Title"),
         {},
         {{TitleText, Words, {}, 0, 0, 1, 0, 1, 0, {}, 0},
          {TitleLook, Menu, i18nc("inspector, a title", "Movement"), 0, 0, 1, 0, favor::title::Looks - 1, 0, {}, 0},
          {TitleSpeed, Slide, i18nc("inspector, a title", "Pace"), 1, 0.25, 4, 0.1, 10, 2, QStringLiteral("×"), 0.01},
          {TitleFont, Letters, i18n("Font"), 0, 0, 1, 0, 1, 0, {}, 0},
          {TitleWeight, Slide, i18nc("inspector, thickness of letters", "Weight"), 700, 100, 900, 100, 900, 0, {}, 2},
          {TitleSize, Slide, i18nc("inspector, a title", "Size"), 10, 2, 40, 1, 100, 1, QStringLiteral("%"), 0.1},
          {TitlePlace, Pair, i18nc("inspector", "Position"), 50, 0, 100, -100, 200, 1, {}, 0.2},
          {TitleSide, Switches, i18nc("inspector, a title", "Align"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("align", "Left"), i18nc("align", "Center"), i18nc("align", "Right")}},
          {TitleColour, Colour, i18nc("inspector, a title", "Color"), 0, 0, 1, 0, 1, 0, {}, 0},
          {TitleAccent, Colour, i18nc("inspector, a title", "Second Color"), 0, 0, 1, 0, 1, 0, {}, 0},
          {TitleShade, Slide, i18nc("inspector, a title", "Shadow"), 40, 0, 100, 0, 100, 0, QStringLiteral("%"), 0.5},
          {TitleBehind, Switches, i18nc("inspector, a title", "Layer"), 0, 0, 1, 0, 1, 0, {}, 0, {}, {i18nc("inspector, a title", "Behind the Person")}}}},
        m_sections[0][0], m_sections[0][2]};
    m_words->hide();
    m_words->setTabChangesFocus(true);
    m_words->setPlaceholderText(i18nc("inspector, a title", "Text of the title"));
    connect(m_words, &QPlainTextEdit::textChanged, this, [this]() {
        if (m_titled && m_clip) {
            Title n = title();
            n.text = m_words->toPlainText();
            setTitle(n);
        }
    });
    m_font->hide();
    m_font->setEditable(false);
    m_font->setFocusPolicy(Qt::ClickFocus);
    connect(m_font, &QFontComboBox::currentFontChanged, this, [this](const QFont &f) {
        if (m_titled && m_clip) {
            Title n = title();
            n.font = f.family();
            setTitle(n);
        }
    });
    connect(m_curve, &SoundCurve::changed, this, [this](const Sound &s) {
        pCore->monitorManager()->activateMonitor(Kdenlive::ProjectMonitor);
        setSound(s);
        read();
    });
    m_curve->setTap([this]() -> favor::sound::Tap * {
        const auto e = m_tab == Audio ? effect(QLatin1String(SOUND), false) : nullptr;
        return e ? static_cast<favor::sound::Tap *>(e->filter().get_data("_tap")) : nullptr;
    });
    m_curve->hide();
    const bool move = Favor::tokens().animations;
    m_slide.setDuration(move ? 260 : 0);
    m_slide.setEasingCurve(QEasingCurve::OutCubic);
    m_slide.setStartValue(0.0);
    m_slide.setEndValue(0.0);
    connect(&m_slide, &QVariantAnimation::valueChanged, this, [this]() { update(); });
    m_fold.setDuration(move ? 220 : 0);
    m_fold.setEasingCurve(QEasingCurve::OutCubic);
    m_fold.setStartValue(0.0);
    m_fold.setEndValue(1.0);
    connect(&m_fold, &QVariantAnimation::valueChanged, this, [this](const QVariant &v) {
        for (Section &s : sections()) {
            const double to = s.wanted ? 1 : 0;
            s.open = v.toDouble() >= 1 ? to : s.open + (to - s.open) * v.toDouble();
        }
        refit();
    });
    connect(&m_watch, &QTimer::timeout, this, [this]() {
        if (isVisible() && m_clip && m_press.what == Hit::None && m_editing.what == Hit::None) {
            read();
        }
        handles();
    });
    m_watch.start(100);
    refit();
}

/// The frame around a title in the viewer, while there is something to take hold of.
void Inspector::handles()
{
    const bool on = isVisible() && m_titled && m_tab == Video;
    TitleHandles *h = on || m_handled ? TitleHandles::get() : nullptr;
    if (!h) {
        return;
    }
    if (!m_handled) {
        m_handled = true;
        connect(h, &TitleHandles::changed, this, [this](const Title &n) {
            setTitle(n);
            read();
        });
        connect(h, &TitleHandles::wanted, this, [this]() {
            m_words->setFocus();
            m_words->selectAll();
        });
    }
    const auto t = on ? timeline() : nullptr;
    const int at = pCore->getMonitorPosition(), from = t && t->isClip(m_videoClip) ? t->getClipPosition(m_videoClip) : -1;
    const bool here = from >= 0 && at >= from && at < from + t->getClipPlaytime(m_videoClip) && !pCore->monitorManager()->projectMonitor()->isPlaying();
    h->follow(here ? std::optional(title()) : std::nullopt);
}

std::shared_ptr<TimelineItemModel> Inspector::timeline() const
{
    return pCore->currentDoc() ? pCore->currentDoc()->getTimeline(m_owner.uuid, true) : nullptr;
}

void Inspector::setOwner(const ObjectId &owner, const std::shared_ptr<EffectStackModel> &stack)
{
    endEdit(false);
    m_owner = owner;
    m_video.reset();
    m_audio.reset();
    m_videoClip = m_audioClip = -1;
    m_press = m_hover = {};
    m_armed.clear();
    m_titled = false;
    const auto t = timeline();
    m_clip = owner.type == KdenliveObjectType::TimelineClip && t && t->isClip(owner.itemId);
    m_channel = t && stack && (owner.type == KdenliveObjectType::Master || (owner.type == KdenliveObjectType::TimelineTrack && t->isTrack(owner.itemId) && t->isAudioTrack(owner.itemId)));
    if (m_channel) {
        m_clip = true;
        m_audio = stack;
        m_tab = m_tab == Audio ? Audio : Effects;
        read();
    } else if (m_clip) {
        const int track = t->getClipTrackId(owner.itemId);
        const bool sound = track > -1 ? t->isAudioTrack(track) : t->getClipState(owner.itemId).first == PlaylistState::AudioOnly;
        const int other = t->getClipSplitPartner(owner.itemId);
        (sound ? m_audioClip : m_videoClip) = owner.itemId;
        (sound ? m_audio : m_video) = stack;
        if (other > -1) {
            (sound ? m_videoClip : m_audioClip) = other;
            (sound ? m_video : m_audio) = t->getClipEffectStackModel(other);
        }
        // The other half of the pair is a tab away; what was chosen comes first.
        if (m_tab != Effects) {
            m_tab = sound ? Audio : Video;
        }
        m_titled = m_video && effect(QLatin1String(TITLE), false);
        read();
    }
    m_titled = m_titled && m_clip && !m_channel;
    m_name.clear();
    m_slide.stop();
    m_slide.setStartValue(double(m_tab));
    m_slide.setEndValue(double(m_tab));
    m_slide.setCurrentTime(m_slide.duration());
    setVisible(m_clip);
    refit();
    Q_EMIT tabChanged();
}

void Inspector::clear()
{
    endEdit(false);
    m_owner = ObjectId();
    m_clip = m_channel = m_titled = false;
    m_video.reset();
    m_audio.reset();
    m_videoClip = m_audioClip = -1;
    m_press = m_hover = {};
    setVisible(true); // tells what to do
    refit();
}

bool Inspector::has(Tab t) const
{
    return t == Effects || (m_channel && t == Audio) || (t == Video ? m_videoClip : m_audioClip) > -1;
}

void Inspector::setTab(Tab tab)
{
    if (!m_clip || !has(tab) || tab == m_tab) {
        return;
    }
    endEdit(false);
    const double from = m_slide.currentValue().toDouble();
    m_tab = tab;
    m_slide.stop();
    m_slide.setStartValue(from);
    m_slide.setEndValue(double(tab));
    m_slide.start();
    if (tab != Effects) {
        read();
    }
    refit();
    Q_EMIT tabChanged();
}

// --- Values -------------------------------------------------------------------------------------

std::shared_ptr<EffectItemModel> Inspector::effect(const QString &id, bool make)
{
    const auto &stack = id == QLatin1String(VOLUME) || id == QLatin1String(BALANCE) || id == QLatin1String(SOUND) || id == QLatin1String(VOICE) ? m_audio : m_video;
    if (!stack) {
        return nullptr;
    }
    auto found = stack->getBuiltInEffect(id);
    if (!found && make) {
        stack->appendEffect(id, false, {{QStringLiteral("kdenlive:builtin"), QStringLiteral("1")}, {QStringLiteral("kdenlive:hiddenbuiltin"), QStringLiteral("1")}});
        found = stack->getBuiltInEffect(id);
    }
    return found;
}

/// The playhead in the clip's own time, as keyframes count it; kept inside the clip.
int Inspector::frameIn(int clip) const
{
    const auto t = timeline();
    if (!t || !t->isClip(clip)) {
        return 0;
    }
    const int in = t->getClipIn(clip), at = pCore->getMonitorPosition() - t->getClipPosition(clip);
    return in + qBound(0, at, t->getClipPlaytime(clip) - 1);
}

static QModelIndex indexOf(const std::shared_ptr<EffectItemModel> &e, const QString &param)
{
    for (int row = 0; row < e->rowCount(); ++row) {
        const QModelIndex ix = e->index(row, 0);
        if (e->data(ix, AssetParameterModel::NameRole).toString() == param) {
            return ix;
        }
    }
    return {};
}

QVariant Inspector::valueOf(const QString &id, const QString &param)
{
    const auto e = effect(id, false);
    const auto keys = e ? e->getKeyframeModel() : nullptr;
    if (!keys || keys->isEmpty()) {
        return {};
    }
    const QModelIndex ix = indexOf(e, param);
    return ix.isValid() ? keys->getInterpolatedValue(frameIn(m_tab == Audio ? m_audioClip : m_videoClip), ix) : QVariant();
}

void Inspector::setValue(const QString &id, const QString &param, const QVariant &value)
{
    const auto e = effect(id, true);
    const auto keys = e ? e->getKeyframeModel() : nullptr;
    const QModelIndex ix = e ? indexOf(e, param) : QModelIndex();
    if (!keys || !ix.isValid()) {
        return;
    }
    const int frame = frameIn(m_tab == Audio ? m_audioClip : m_videoClip);
    const GenTime at(frame, pCore->getCurrentFps());
    // Once values move in time, a change belongs to the frame it was made on.
    if ((m_armed.contains(id) || !keys->singleKeyframe()) && !keys->hasKeyframe(frame)) {
        keys->addKeyframe(at, KeyframeType::CurveSmooth);
    }
    keys->updateKeyframe(at, value, -1, ix);
    if (!e->isAssetEnabled()) {
        e->setAssetEnabled(true); // asleep until the first change
    }
}

/// Voice, warm, bright, phone.
static Sound ready(int i)
{
    Sound s;
    auto &b = s.band;
    const auto put = [&](int n, double freq, double gain, double q) {
        b[n].freq = freq;
        b[n].gain = gain;
        b[n].q = q;
    };
    switch (i) {
    case 0:
        b[0].on = true;
        put(2, 300, -2.5, 1);
        put(3, 3200, 3.5, 0.9);
        put(4, 9000, 2, 0.71);
        s.threshold = -24;
        s.ratio = 3;
        s.makeup = 4;
        s.limit = -1;
        break;
    case 1:
        put(1, 180, 4, 0.71);
        put(3, 3000, -1.5, 0.8);
        put(4, 8000, -3, 0.71);
        break;
    case 2:
        put(1, 150, -1.5, 0.71);
        put(3, 4000, 2, 0.8);
        put(4, 8000, 5, 0.71);
        break;
    default:
        b[0].on = b[5].on = true;
        b[0].freq = 400;
        b[0].q = 1.1;
        b[5].freq = 3200;
        b[5].q = 1.1;
        put(3, 1600, 6, 1.2);
    }
    return s;
}

/// As they are written: digits that nobody hears do not count.
static bool same(const Sound &a, const Sound &b)
{
    return favor::sound::write(a) == favor::sound::write(b);
}

Sound Inspector::soundOf(const std::shared_ptr<EffectStackModel> &stack)
{
    const auto e = stack ? stack->getBuiltInEffect(QLatin1String(SOUND)) : nullptr;
    const QModelIndex ix = e ? indexOf(e, QStringLiteral("sound")) : QModelIndex();
    return ix.isValid() ? favor::sound::read(e->data(ix, AssetParameterModel::ValueRole).toString().toLatin1().constData()) : Sound();
}

Sound Inspector::sound()
{
    return soundOf(m_audio);
}

void Inspector::setPlain(const QString &id, const QString &param, const QString &text, const QString &step)
{
    // The filter and its first value are one step for the hand that takes it back.
    const auto steps = pCore->currentDoc()->commandStack();
    const bool first = !effect(id, false);
    if (first) {
        steps->beginMacro(step);
    }
    const auto end = qScopeGuard([&]() {
        if (first) {
            steps->endMacro();
        }
    });
    const auto e = effect(id, true);
    const QModelIndex ix = e ? indexOf(e, param) : QModelIndex();
    if (!ix.isValid() || e->data(ix, AssetParameterModel::ValueRole).toString() == text) {
        return;
    }
    pCore->pushUndo(new AssetCommand(e, ix, text));
    if (!e->isAssetEnabled()) {
        e->setAssetEnabled(true);
    }
}

Title Inspector::title()
{
    const auto e = m_video ? effect(QLatin1String(TITLE), false) : nullptr;
    const QModelIndex ix = e ? indexOf(e, QStringLiteral("words")) : QModelIndex();
    return ix.isValid() ? favor::title::read(e->data(ix, AssetParameterModel::ValueRole).toString()) : Title();
}

void Inspector::setTitle(const Title &n)
{
    setPlain(QLatin1String(TITLE), QStringLiteral("words"), favor::title::write(n), i18nc("undo", "Change title"));
    if (const auto e = effect(QLatin1String(TITLE), false)) {
        Q_EMIT e->modelChanged(); // the clip on the timeline is called by its text
    }
}

void Inspector::follow()
{
    if (!m_reframe) {
        m_reframe = new Reframe(this);
        connect(m_reframe, &Reframe::changed, this, [this]() {
            if (isVisible()) {
                read();
                update();
            }
        });
        connect(m_reframe, &Reframe::done, this, &Inspector::followed);
    }
    if (m_reframe->running()) {
        m_reframe->stop();
        return;
    }
    const auto t = timeline();
    if (!t || !m_video || !t->isClip(m_videoClip)) {
        return;
    }
    const auto bin = pCore->projectItemModel()->getClipByBinID(t->getClipBinId(m_videoClip));
    const double speed = t->getClipSpeed(m_videoClip);
    if (!bin || bin->url().isEmpty() || speed <= 0) {
        pCore->displayMessage(i18n("Only the frame of a film that runs forwards can follow a face"), InformationMessage, 4000);
        return;
    }
    m_followed = m_video;
    m_followedClip = m_videoClip;
    const auto [in, out] = t->getClipInOut(m_videoClip);
    m_reframe->start(bin->url(), in, out, speed);
}

void Inspector::followed(const QString &why)
{
    const auto stack = m_followed.lock();
    const auto t = timeline();
    if (!stack || !t || !t->isClip(m_followedClip)) {
        return; // the clip is gone meanwhile
    }
    if (!why.isEmpty()) {
        pCore->displayMessage(why, InformationMessage, 4000);
        return;
    }
    const auto steps = pCore->currentDoc()->commandStack();
    steps->beginMacro(i18n("Follow the face"));
    const auto end = qScopeGuard([&]() { steps->endMacro(); });
    auto e = stack->getBuiltInEffect(QLatin1String(TRANSFORM));
    if (!e) {
        stack->appendEffect(QLatin1String(TRANSFORM), false);
        e = stack->getBuiltInEffect(QLatin1String(TRANSFORM));
    }
    const auto keys = e ? e->getKeyframeModel() : nullptr;
    const QModelIndex ix = e ? indexOf(e, QStringLiteral("rect")) : QModelIndex();
    if (!keys || !ix.isValid()) {
        return;
    }
    const auto [in, out] = t->getClipInOut(m_followedClip);
    const QStringList now = keys->getInterpolatedValue(in, ix).toString().split(QLatin1Char(' '), Qt::SkipEmptyParts);
    const QSize f = pCore->getCurrentFrameSize();
    const QMap<int, QRectF> way = m_reframe->way(f, keys->singleKeyframe() && now.size() > 3 ? now.at(2).toDouble() / f.width() : 1);
    if (way.isEmpty()) {
        return;
    }
    if (!keys->singleKeyframe()) {
        keys->removeAllKeyframes();
    }
    const double fps = pCore->getCurrentFps();
    for (auto it = way.cbegin(); it != way.cend(); ++it) {
        const GenTime at(it.key(), fps);
        if (!keys->hasKeyframe(it.key())) {
            keys->addKeyframe(at, KeyframeType::CurveSmooth);
        }
        const QRectF r = it.value();
        keys->updateKeyframe(at, QStringLiteral("%1 %2 %3 %4 %5").arg(qRound(r.x())).arg(qRound(r.y())).arg(qRound(r.width())).arg(qRound(r.height())).arg(now.value(4, QStringLiteral("1"))), -1, ix);
    }
    if (!e->isAssetEnabled()) {
        e->setAssetEnabled(true);
    }
    read();
    update();
}

QString Inspector::titleText()
{
    return favor::title::write(title());
}

void Inspector::setWords(const QString &text)
{
    m_words->setPlainText(text);
}

void Inspector::setSound(const Sound &s)
{
    setPlain(QLatin1String(SOUND), QStringLiteral("sound"), QString::fromStdString(favor::sound::write(s)), i18nc("undo", "Change sound"));
}

/// x, y, width, height and opacity of the picture.
QStringList Inspector::rect(const QString &id)
{
    const QSize f = pCore->getCurrentFrameSize();
    QStringList r = valueOf(id, QStringLiteral("rect")).toString().split(QLatin1Char(' '), Qt::SkipEmptyParts);
    if (r.size() < 4) {
        r = {QStringLiteral("0"), QStringLiteral("0"), QString::number(f.width()), QString::number(f.height())};
    }
    if (r.size() < 5) {
        r << QStringLiteral("1");
    }
    return r;
}

void Inspector::read()
{
    const auto t = timeline();
    const int clip = m_tab == Audio ? m_audioClip : m_videoClip;
    if (!t || m_tab == Effects || (!m_channel && !t->isClip(clip))) {
        return;
    }
    const QSize f = pCore->getCurrentFrameSize();
    const double W = f.width(), H = f.height();
    const QStringList place = m_tab == Video ? rect(QLatin1String(TRANSFORM)) : QStringList();
    const QStringList crop = m_tab == Video ? rect(QLatin1String(CROP)) : QStringList();
    const Sound heard = m_tab == Audio ? sound() : Sound();
    if (m_tab == Audio && !m_curve->held()) {
        m_curve->setSound(heard);
    }
    const Title words = m_titled ? title() : Title();
    if (m_titled) {
        const QSignalBlocker one(m_words), two(m_font);
        if (m_words->toPlainText() != words.text) {
            m_words->setPlainText(words.text); // taken back, or another title
        }
        if (const QString name = words.text.simplified(); !name.isEmpty() && name != m_name) {
            m_name = name;
            Q_EMIT renamed(name);
        }
        const QString family = words.font.isEmpty() ? QApplication::font().family() : words.font;
        if (m_font->currentFont().family() != family && !m_font->view()->isVisible()) {
            m_font->setCurrentFont(QFont(family));
        }
    }
    bool changed = false;
    for (Section &s : sections()) {
        for (Row &r : s.rows) {
            double a = r.neutral, b = r.neutral;
            const auto n = [](const QStringList &l, int i) { return l.at(i).toDouble(); };
            switch (r.id) {
            case Zoom:
                a = n(place, 2) / W;
                b = n(place, 3) / H;
                break;
            case Position:
                r.high = W;
                r.low = -W;
                a = n(place, 0) + n(place, 2) / 2 - W / 2;
                b = H / 2 - n(place, 1) - n(place, 3) / 2;
                break;
            case Rotation:
                a = valueOf(QLatin1String(TRANSFORM), QStringLiteral("rotation")).toDouble();
                break;
            case Flip:
                a = m_video && m_video->hasBuiltInEffect(QStringLiteral("avfilter.hflip"));
                b = m_video && m_video->hasBuiltInEffect(QStringLiteral("avfilter.vflip"));
                break;
            case Follow: {
                const bool on = m_reframe && m_reframe->running();
                const QString name = on ? i18nc("inspector, %1 a part of the work", "Looking for faces: %1 %", qRound(m_reframe->progress() * 100)) : i18nc("inspector", "Follow the Face");
                changed |= r.names.first() != name;
                r.names.first() = name;
                a = on;
                break;
            }
            case Blend:
                a = blend();
                b = 0;
                break;
            case Smooth:
                a = m_video && m_video->hasBuiltInEffect(QLatin1String(MOTION));
                b = 0;
                break;
            case Detail:
                a = valueOf(QLatin1String(UPSCALE), QStringLiteral("strength")).toDouble();
                break;
            case Clean: {
                const QVariant v = valueOf(QLatin1String(UPSCALE), QStringLiteral("denoise"));
                a = v.isValid() ? v.toDouble() : r.neutral;
                break;
            }
            case CropLeft:
                r.high = W;
                a = n(crop, 0);
                break;
            case CropRight:
                r.high = W;
                a = W - n(crop, 0) - n(crop, 2);
                break;
            case CropTop:
                r.high = H;
                a = n(crop, 1);
                break;
            case CropBottom:
                r.high = H;
                a = H - n(crop, 1) - n(crop, 3);
                break;
            case Rounding:
                a = valueOf(QLatin1String(CROP), QStringLiteral("radius")).toDouble() * 100;
                break;
            case Opacity:
                a = n(place, 4) * 100;
                break;
            case Speed:
                a = qAbs(t->getClipSpeed(clip)) * 100;
                break;
            case SpeedWays:
                a = t->getClipSpeed(clip) < 0;
                b = t->isClip(clip) && t->m_allClips.at(clip)->getIntProperty(QStringLiteral("warp_pitch"));
                break;
            case Volume:
                a = valueOf(QLatin1String(VOLUME), QStringLiteral("level")).toDouble();
                break;
            case Balance: {
                const QVariant v = valueOf(QLatin1String(BALANCE), QStringLiteral("split"));
                a = v.isValid() ? (v.toDouble() - 0.5) * 200 : 0;
                break;
            }
            case VoiceClean:
                a = valueOf(QLatin1String(VOICE), QStringLiteral("amount")).toDouble();
                break;
            case VoiceLevel:
                a = valueOf(QLatin1String(VOICE), QStringLiteral("level")).toDouble();
                break;
            case Equal:
                a = heard.equalises();
                b = 0;
                break;
            case Presets:
                for (int i = 0; i < 4; ++i) {
                    const double now = same(heard, ready(i));
                    changed |= now != r.value[i];
                    r.value[i] = now;
                }
                a = r.value[0];
                b = r.value[1];
                break;
            case Gate:
                a = heard.gate;
                break;
            case Threshold:
                a = heard.threshold;
                break;
            case Ratio:
                a = heard.ratio;
                break;
            case Attack:
                a = heard.attack;
                break;
            case Release:
                a = heard.release;
                break;
            case Makeup:
                a = heard.makeup;
                break;
            case Limit:
                a = heard.limit;
                break;
            case TitleText:
            case TitleFont:
                break;
            case TitleLook:
                a = words.look;
                b = 0;
                break;
            case TitleWeight:
                a = words.weight;
                break;
            case TitleSize:
                a = words.size;
                break;
            case TitlePlace:
                a = words.x;
                b = words.y;
                break;
            case TitleSide:
                changed |= r.value[2] != (words.side == 2);
                r.value[2] = words.side == 2;
                a = words.side == 0;
                b = words.side == 1;
                break;
            case TitleColour:
                a = words.colour.rgba();
                break;
            case TitleAccent:
                a = words.accent.rgba();
                break;
            case TitleSpeed:
                a = words.speed;
                break;
            case TitleShade:
                a = words.shade;
                break;
            case TitleBehind:
                a = !pCore->window()->getCurrentTimeline()->controller()->peopleOver(clip).isEmpty();
                break;
            }
            changed |= !qFuzzyCompare(1 + a, 1 + r.value[0]) || !qFuzzyCompare(1 + b, 1 + r.value[1]);
            r.value[0] = a;
            r.value[1] = b;
        }
        bool moving = false, here = false;
        if (const auto e = s.effect.isEmpty() ? nullptr : effect(s.effect, false)) {
            if (const auto keys = e->getKeyframeModel(); keys && !keys->isEmpty()) {
                moving = !keys->singleKeyframe() || m_armed.contains(s.effect);
                here = moving && keys->hasKeyframe(frameIn(clip));
            }
        }
        changed |= moving != s.moving || here != s.here;
        s.moving = moving;
        s.here = here;
    }
    if (changed) {
        update();
    }
}

void Inspector::write(Row &r, int part, double v, bool final)
{
    v = qBound(r.min, v, r.max);
    const auto t = timeline();
    const int clip = m_tab == Audio ? m_audioClip : m_videoClip;
    if (!t || (!m_channel && !t->isClip(clip))) {
        return;
    }
    const QSize f = pCore->getCurrentFrameSize();
    const double W = f.width(), H = f.height();
    // From where the hand took it, so that rounding to pixels does not add up.
    const auto putRect = [this](const char *id, double x, double y, double w, double h, double opacity) {
        QStringList out;
        for (double n : {x, y, w, h}) {
            out << QString::number(qRound(n));
        }
        if (qstrcmp(id, TRANSFORM) == 0) {
            out << QString::number(opacity, 'f', 3);
        }
        setValue(QLatin1String(id), QStringLiteral("rect"), out.join(QLatin1Char(' ')));
    };
    const auto from = [this](const char *id) {
        const QStringList l = m_baseRect.isEmpty() ? rect(QLatin1String(id)) : m_baseRect;
        return std::array<double, 5>{l.at(0).toDouble(), l.at(1).toDouble(), l.at(2).toDouble(), l.at(3).toDouble(), l.at(4).toDouble()};
    };
    switch (r.id) {
    case Zoom: {
        const auto b = from(TRANSFORM);
        double zx = b[2] / W, zy = b[3] / H;
        const double was = part ? zy : zx;
        (part ? zy : zx) = v;
        if (m_linked) {
            (part ? zx : zy) = was > 0.0001 ? (part ? zx : zy) * v / was : v;
        }
        const double w = qMax(1.0, W * zx), h = qMax(1.0, H * zy);
        putRect(TRANSFORM, b[0] + b[2] / 2 - w / 2, b[1] + b[3] / 2 - h / 2, w, h, b[4]);
        break;
    }
    case Position: {
        const auto b = from(TRANSFORM);
        putRect(TRANSFORM, part ? b[0] : v + W / 2 - b[2] / 2, part ? H / 2 - v - b[3] / 2 : b[1], b[2], b[3], b[4]);
        break;
    }
    case Blend:
        setPlain(QLatin1String(BLEND), QStringLiteral("mode"), QString::number(int(v)), i18nc("undo", "Change blend mode"));
        break;
    case Rotation:
        setValue(QLatin1String(TRANSFORM), QStringLiteral("rotation"), v);
        break;
    case Flip: {
        const QString id = part ? QStringLiteral("avfilter.vflip") : QStringLiteral("avfilter.hflip");
        if (const auto e = effect(id, false)) {
            m_video->removeEffect(e);
        } else {
            effect(id, true);
        }
        break;
    }
    case Follow:
        follow();
        return;
    case Smooth:
        if (const auto e = effect(QLatin1String(MOTION), false)) {
            m_video->removeEffect(e);
        } else {
            effect(QLatin1String(MOTION), true);
        }
        break;
    case Detail:
    case Clean:
        if (r.id == Clean && !effect(QLatin1String(UPSCALE), false)) {
            // Nothing is redrawn yet: cleaning alone starts it too.
            setValue(QLatin1String(UPSCALE), QStringLiteral("strength"), 100);
        }
        setValue(QLatin1String(UPSCALE), r.id == Detail ? QStringLiteral("strength") : QStringLiteral("denoise"), v);
        break;
    case CropLeft:
    case CropRight:
    case CropTop:
    case CropBottom: {
        const auto b = from(CROP);
        double left = b[0], top = b[1], right = W - b[0] - b[2], bottom = H - b[1] - b[3];
        (r.id == CropLeft ? left : r.id == CropRight ? right : r.id == CropTop ? top : bottom) = v;
        // At least two pixels stay.
        left = r.id == CropLeft ? qMin(left, W - right - 2) : left;
        right = r.id == CropRight ? qMin(right, W - left - 2) : right;
        top = r.id == CropTop ? qMin(top, H - bottom - 2) : top;
        bottom = r.id == CropBottom ? qMin(bottom, H - top - 2) : bottom;
        putRect(CROP, left, top, W - left - right, H - top - bottom, 1);
        break;
    }
    case Rounding:
        setValue(QLatin1String(CROP), QStringLiteral("radius"), v / 100);
        break;
    case Opacity: {
        const auto b = from(TRANSFORM);
        putRect(TRANSFORM, b[0], b[1], b[2], b[3], v / 100);
        break;
    }
    case Speed:
    case SpeedWays: {
        const bool pitch = t->m_allClips.at(clip)->getIntProperty(QStringLiteral("warp_pitch"));
        const double now = t->getClipSpeed(clip) * 100;
        if (r.id == SpeedWays) {
            t->requestClipTimeWarp(clip, part ? now : -now, part ? !pitch : pitch, true);
        } else if (final) {
            t->requestClipTimeWarp(clip, now < 0 ? -v : v, pitch, true);
        } else {
            r.value[0] = v; // the clip itself changes when the hand lets go
            update();
            return;
        }
        break;
    }
    case Volume:
        setValue(QLatin1String(VOLUME), QStringLiteral("level"), v);
        break;
    case Balance:
        setValue(QLatin1String(BALANCE), QStringLiteral("split"), 0.5 + v / 200);
        break;
    case VoiceLevel:
        if (!effect(QLatin1String(VOICE), false)) {
            // The effect begins without noise; here only the loudness was asked for.
            setValue(QLatin1String(VOICE), QStringLiteral("amount"), 0);
        }
        setValue(QLatin1String(VOICE), QStringLiteral("level"), v);
        break;
    case VoiceClean:
        setValue(QLatin1String(VOICE), QStringLiteral("amount"), v);
        break;
    case Equal: {
        Sound s = sound();
        s.band = Sound().band;
        setSound(s);
        break;
    }
    case Presets:
        setSound(same(sound(), ready(part)) ? Sound() : ready(part));
        break;
    case Gate:
    case Threshold:
    case Ratio:
    case Attack:
    case Release:
    case Makeup:
    case Limit: {
        Sound s = sound();
        (r.id == Gate ? s.gate : r.id == Threshold ? s.threshold : r.id == Ratio ? s.ratio : r.id == Attack ? s.attack : r.id == Release ? s.release : r.id == Makeup ? s.makeup : s.limit) = std::round(v * 100) / 100;
        setSound(s);
        break;
    }
    case TitleBehind: {
        // The clip on the screen stays the title.
        auto *c = pCore->window()->getCurrentTimeline()->controller();
        const int id = clip;
        QTimer::singleShot(0, c, [this, c, id]() {
            c->setBehindPeople(id, c->peopleOver(id).isEmpty());
            timeline()->requestSetSelection({id});
            read();
            update();
        });
        break;
    }
    case TitleText:
    case TitleFont:
    case TitleColour:
    case TitleAccent:
        break;
    case TitleLook:
    case TitleWeight:
    case TitleSize:
    case TitlePlace:
    case TitleSide:
    case TitleSpeed:
    case TitleShade: {
        Title n = title();
        const double x = std::round(v * 100) / 100;
        switch (r.id) {
        case TitleLook:
            n.look = int(v);
            break;
        case TitleWeight:
            n.weight = qRound(v / 10) * 10;
            break;
        case TitleSize:
            n.size = x;
            break;
        case TitlePlace:
            (part ? n.y : n.x) = x;
            break;
        case TitleSide:
            n.side = part;
            break;
        case TitleSpeed:
            n.speed = x;
            break;
        default:
            n.shade = x;
        }
        setTitle(n);
        break;
    }
    }
    read();
    update();
}

/// The ways a picture lies on the one below, in the groups of other programs.
static const QList<QList<std::pair<int, QString>>> &blends()
{
    static const QList<QList<std::pair<int, QString>>> all = {
        {{0, i18nc("blend mode", "Normal")}},
        {{16, i18nc("blend mode", "Darken")}, {13, i18nc("blend mode", "Multiply")}, {19, i18nc("blend mode", "Color Burn")}},
        {{17, i18nc("blend mode", "Lighten")}, {14, i18nc("blend mode", "Screen")}, {18, i18nc("blend mode", "Color Dodge")}, {12, i18nc("blend mode", "Add")}},
        {{15, i18nc("blend mode", "Overlay")}, {21, i18nc("blend mode", "Soft Light")}, {20, i18nc("blend mode", "Hard Light")}},
        {{22, i18nc("blend mode", "Difference")}, {23, i18nc("blend mode", "Exclusion")}},
    };
    return all;
}

static QString blendName(int mode)
{
    for (const auto &group : blends()) {
        for (const auto &[id, name] : group) {
            if (id == mode) {
                return name;
            }
        }
    }
    return i18nc("blend mode", "Other");
}

/// A warm light over a cold one, as this mode puts them together.
static QIcon blendSign(int mode, double scale)
{
    const QSize size(26, 26);
    QImage i(size * scale, QImage::Format_ARGB32_Premultiplied);
    i.setDevicePixelRatio(scale);
    i.fill(Qt::transparent);
    QPainter p(&i);
    p.setRenderHint(QPainter::Antialiasing);
    QPainterPath edge;
    edge.addRoundedRect(QRectF(QPointF(), size), 5, 5);
    p.setClipPath(edge);
    QLinearGradient below(0, 0, size.width(), 0);
    below.setColorAt(0, QColor(0x1E3A8A));
    below.setColorAt(1, QColor(0x7DD3FC));
    p.fillRect(QRectF(QPointF(), size), below);
    p.setCompositionMode(QPainter::CompositionMode(mode));
    QLinearGradient over(0, 0, 0, size.height());
    over.setColorAt(0, QColor(0xFDBA74));
    over.setColorAt(1, QColor(0xDB2777));
    p.setPen(Qt::NoPen);
    p.setBrush(over);
    p.drawEllipse(QPointF(size.width() / 2.0, size.height() / 2.0), 8.5, 8.5);
    p.end();
    return QIcon(QPixmap::fromImage(i));
}

double Inspector::blend()
{
    const auto e = effect(QLatin1String(BLEND), false);
    const QModelIndex ix = e ? indexOf(e, QStringLiteral("mode")) : QModelIndex();
    return ix.isValid() ? e->data(ix, AssetParameterModel::ValueRole).toDouble() : 0;
}

void Inspector::setBlend(int mode)
{
    for (Section &s : m_sections[0]) {
        for (Row &r : s.rows) {
            if (r.id == Blend) {
                write(r, 0, mode, true);
            }
        }
    }
}

void Inspector::openBlend()
{
    int section = -1, row = -1;
    QRectF at;
    walk([&](int s, int r, const QRectF &q) {
        if (r >= 0 && sections()[s].rows[r].id == Blend) {
            section = s;
            row = r;
            at = q;
        }
    });
    if (section >= 0) {
        choose(sections()[section].rows[row], at);
    }
}

void Inspector::choose(Row &r, const QRectF &row)
{
    const QRectF at = choiceRect(row);
    QMenu menu(this);
    menu.setMinimumWidth(int(at.width()));
    if (r.id == TitleLook) {
        for (int look = 0; look < favor::title::Looks; ++look) {
            QAction *a = menu.addAction(Favor::titleName(look));
            a->setData(look);
            a->setCheckable(true);
            a->setChecked(look == int(r.value[0]));
        }
        if (const QAction *a = menu.exec(mapToGlobal(at.bottomLeft().toPoint() + QPoint(0, 3)))) {
            write(r, 0, a->data().toInt(), true);
        }
        return;
    }
    if (r.kind == Colour) {
        QColorDialog ask(this);
        const Title was = title();
        const bool main = r.id == TitleColour;
        ask.setCurrentColor(main ? was.colour : was.accent);
        const auto put = [this, main](const QColor &c) {
            Title n = title();
            (main ? n.colour : n.accent) = c;
            setTitle(n);
            read();
            update();
        };
        connect(&ask, &QColorDialog::currentColorChanged, this, put); // seen at once in the film
        if (ask.exec() != QDialog::Accepted) {
            put(main ? was.colour : was.accent);
        }
        return;
    }
    menu.setProperty("favorSigns", 26); // larger pictures than usual
    for (const auto &group : blends()) {
        if (!menu.isEmpty()) {
            menu.addSeparator();
        }
        for (const auto &[id, name] : group) {
            QAction *a = menu.addAction(blendSign(id, devicePixelRatioF()), name);
            a->setData(id);
            a->setCheckable(true);
            a->setChecked(id == int(r.value[0]));
        }
    }
    if (const QAction *a = menu.exec(mapToGlobal(at.bottomLeft().toPoint() + QPoint(0, 3)))) {
        write(r, 0, a->data().toInt(), true);
    }
}

void Inspector::preset(int i)
{
    setSound(ready(i));
    read();
    update();
}

QString Inspector::soundText()
{
    return QString::fromStdString(favor::sound::write(sound()));
}

void Inspector::toggleSmooth()
{
    for (Section &s : m_sections[0]) {
        for (Row &r : s.rows) {
            if (r.id == Smooth) {
                write(r, 0, 0, true);
            }
        }
    }
}

void Inspector::setVoice(double clean, double level)
{
    setValue(QLatin1String(VOICE), QStringLiteral("amount"), clean);
    setValue(QLatin1String(VOICE), QStringLiteral("level"), level);
}

void Inspector::setUpscale(double percent)
{
    for (Section &s : m_sections[0]) {
        for (Row &r : s.rows) {
            if (r.id == Detail) {
                write(r, 0, percent, true);
            }
        }
    }
}

void Inspector::reset(Row &r)
{
    m_baseRect.clear();
    if (r.kind == Curve) {
        write(r, 0, 0, true);
        return;
    }
    if (r.kind == Words || r.kind == Letters || r.kind == Colour || r.id == TitleSide || r.id == TitleLook) {
        return; // there is nothing they come from
    }
    if (r.kind == Switches) {
        for (int part = 0; part < r.names.size() && part < 4; ++part) {
            if (r.value[part] > 0) {
                write(r, part, 0, true);
            }
        }
        return;
    }
    if (r.kind == Pair) {
        const bool linked = m_linked;
        m_linked = false;
        write(r, 0, r.neutral, true);
        write(r, 1, r.neutral, true);
        m_linked = linked;
        return;
    }
    if (qAbs(r.value[0] - r.neutral) > 0.0005) {
        write(r, 0, r.neutral, true);
    }
}

void Inspector::toggleKeyframe(Section &s)
{
    const auto e = effect(s.effect, true);
    const auto keys = e ? e->getKeyframeModel() : nullptr;
    if (!keys) {
        return;
    }
    const int frame = frameIn(m_tab == Audio ? m_audioClip : m_videoClip);
    const GenTime at(frame, pCore->getCurrentFps());
    if (keys->hasKeyframe(frame)) {
        if (!keys->singleKeyframe()) {
            keys->removeKeyframe(at);
        } else if (m_armed.contains(s.effect)) {
            m_armed.removeAll(s.effect);
        } else {
            m_armed << s.effect;
        }
    } else {
        keys->addKeyframe(at, KeyframeType::CurveSmooth);
    }
    read();
    update();
}

void Inspector::jump(const Section &s, bool forward)
{
    const auto e = effect(s.effect, false);
    const auto keys = e ? e->getKeyframeModel() : nullptr;
    const auto t = timeline();
    const int clip = m_tab == Audio ? m_audioClip : m_videoClip;
    if (!keys || !t) {
        return;
    }
    const double fps = pCore->getCurrentFps();
    const GenTime at(frameIn(clip), fps);
    bool ok = false;
    const Keyframe k = forward ? keys->getNextKeyframe(at, &ok) : keys->getPrevKeyframe(at, &ok);
    if (ok) {
        pCore->getMonitor(Kdenlive::ProjectMonitor)->requestSeek(k.first.frames(fps) - t->getClipIn(clip) + t->getClipPosition(clip));
    }
}

// --- Places -------------------------------------------------------------------------------------

QRectF Inspector::tabRect(int t) const
{
    const double w = (width() - 2 * SIDE) / 3.0;
    return {SIDE + t * w, 5, w, TABS - 11};
}

double Inspector::heightOf(const Row &r)
{
    return r.kind == Curve ? GRAPH : r.kind == Words ? WORDS : ROW;
}

void Inspector::walk(const std::function<void(int, int, const QRectF &)> &f) const
{
    if (!m_clip || m_tab == Effects) {
        return;
    }
    double y = TABS;
    const auto &all = m_sections[set()];
    for (int s = 0; s < all.size(); ++s) {
        f(s, -1, QRectF(0, y, width(), HEAD));
        y += HEAD;
        for (int r = 0; r < all[s].rows.size(); ++r) {
            const double h = heightOf(all[s].rows[r]) * all[s].open;
            if (h > 0.5) {
                f(s, r, QRectF(0, y, width(), h));
            }
            y += h;
        }
        y += GAP * all[s].open + 1;
    }
}

QSize Inspector::sizeHint() const
{
    double y = TABS;
    if (!m_clip) {
        y = 170;
    } else {
        walk([&y](int, int, const QRectF &r) { y = qMax(y, r.bottom()); });
        y += m_tab == Effects ? 0 : GAP;
    }
    return {300, qCeil(y)};
}

QSize Inspector::minimumSizeHint() const
{
    return {220, sizeHint().height()};
}

void Inspector::refit()
{
    setFixedHeight(sizeHint().height());
    QRectF graph, words, letters;
    walk([&](int s, int r, const QRectF &at) {
        if (r >= 0 && m_sections[set()][s].open > 0.9) {
            const Kind kind = m_sections[set()][s].rows[r].kind;
            (kind == Words ? words : kind == Letters ? letters : graph) = kind == Words || kind == Letters ? at : graph;
        }
        if (r >= 0 && m_sections[set()][s].rows[r].kind == Curve) {
            graph = at;
        }
    });
    m_curve->setVisible(m_clip && m_tab == Audio && graph.height() > 30);
    m_words->setVisible(m_clip && !words.isEmpty());
    m_words->setGeometry(words.adjusted(SIDE, 2, -SIDE, -6).toRect());
    m_font->setVisible(m_clip && !letters.isEmpty());
    m_font->setGeometry(choiceRect(letters).adjusted(0, -2, 22, 2).toRect());
    if (m_curve->isVisibleTo(this)) {
        m_curve->setGeometry(graph.adjusted(0, 0, 0, -4).toRect());
    }
    update();
}

static double labelWidth(double w)
{
    return qBound(76.0, w * 0.31, 130.0);
}

QRectF Inspector::resetRect(const QRectF &row) const
{
    return {row.right() - SIDE - 16, row.center().y() - 9, 18, 18};
}

QRectF Inspector::numberRect(const QRectF &row, const Row &r, int part) const
{
    const double end = row.right() - SIDE - 22;
    if (r.kind == Slide) {
        return {end - 66, row.center().y() - 11, 66, 22};
    }
    const double left = SIDE + labelWidth(width()), gap = 26, w = (end - left - gap) / 2;
    return {left + part * (w + gap), row.center().y() - 11, w, 22};
}

QRectF Inspector::switchRect(const QRectF &row, const Row &r, int part) const
{
    const double end = row.right() - SIDE - 22, left = SIDE + labelWidth(width()), n = r.names.size(), w = (end - left - 6 * (n - 1)) / n;
    return {left + part * (w + 6), row.center().y() - 11, w, 22};
}

QRectF Inspector::choiceRect(const QRectF &row) const
{
    const double left = SIDE + labelWidth(width());
    return {left, row.center().y() - 11, row.right() - SIDE - 22 - left, 22};
}

QRectF Inspector::sliderRect(const QRectF &row) const
{
    const double left = SIDE + labelWidth(width()) + 4;
    return {left, row.center().y() - 9, row.right() - SIDE - 22 - 66 - 12 - left, 18};
}

static QRectF diamondRect(const QRectF &head, int part) // before, diamond, after
{
    return {head.right() - SIDE - 22 - 58 + part * 19, head.center().y() - 9, 19, 18};
}

Inspector::Hit Inspector::hit(const QPointF &p) const
{
    Hit h;
    if (!m_clip) {
        return h;
    }
    for (int t = 0; t < 3; ++t) {
        if (tabRect(t).contains(p)) {
            return {Hit::TabButton, -1, -1, t};
        }
    }
    walk([&](int s, int row, const QRectF &at) {
        if (!at.contains(p)) {
            return;
        }
        const Section &sec = m_sections[set()][s];
        h.section = s;
        h.row = row;
        if (row < 0) {
            h.what = Hit::Head;
            if (resetRect(at).contains(p)) {
                h.what = Hit::ResetAll;
            } else if (!sec.effect.isEmpty()) {
                const Hit::What marks[] = {Hit::Before, Hit::Diamond, Hit::After};
                for (int i = 0; i < 3; ++i) {
                    if (diamondRect(at, i).contains(p) && (i == 1 || sec.moving)) {
                        h.what = marks[i];
                    }
                }
            }
            return;
        }
        const Row &r = sec.rows[row];
        if (r.kind == Curve || r.kind == Words || r.kind == Letters) {
            return; // it has hands of its own
        }
        if (resetRect(at).contains(p)) {
            h.what = Hit::Reset;
        } else if (r.kind == Menu || r.kind == Colour) {
            if (choiceRect(at).contains(p)) {
                h.what = Hit::Choice;
            }
        } else if (r.kind == Switches) {
            for (int i = 0; i < r.names.size(); ++i) {
                if (switchRect(at, r, i).contains(p)) {
                    h.what = Hit::Switch;
                    h.part = i;
                }
            }
        } else {
            for (int i = 0; i < (r.kind == Pair ? 2 : 1); ++i) {
                if (numberRect(at, r, i).contains(p)) {
                    h.what = Hit::Number;
                    h.part = i;
                }
            }
            if (r.kind == Slide && sliderRect(at).adjusted(-6, 0, 6, 0).contains(p)) {
                h.what = Hit::Slider;
            }
            if (r.id == Zoom && p.x() > numberRect(at, r, 0).right() && p.x() < numberRect(at, r, 1).left()) {
                h.what = Hit::Link;
            }
        }
    });
    return h;
}

/// Speed is even in steps of "twice as fast", everything else in its own units.
double Inspector::toSlider(const Row &r, double v)
{
    if (r.id == Speed || r.id == Attack || r.id == Release || r.id == Ratio || r.id == TitleSpeed) {
        return qBound(0.0, std::log(qMax(v, 0.1) / r.low) / std::log(r.high / r.low), 1.0);
    }
    return qBound(0.0, (v - r.low) / (r.high - r.low), 1.0);
}

double Inspector::fromSlider(const Row &r, double x)
{
    x = qBound(0.0, x, 1.0);
    // The neutral value holds the hand a little.
    if (qAbs(x - toSlider(r, r.neutral)) < 0.012) {
        return r.neutral;
    }
    return r.id == Speed || r.id == Attack || r.id == Release || r.id == Ratio || r.id == TitleSpeed ? r.low * std::pow(r.high / r.low, x) : r.low + x * (r.high - r.low);
}

// --- Hand ---------------------------------------------------------------------------------------

void Inspector::mousePressEvent(QMouseEvent *e)
{
    // What is changed here is seen in the viewer of the timeline.
    pCore->monitorManager()->activateMonitor(Kdenlive::ProjectMonitor);
    endEdit(true);
    const Hit h = hit(e->position());
    if (e->button() != Qt::LeftButton || h.what == Hit::None) {
        return;
    }
    m_press = h;
    m_from = e->position();
    m_moved = false;
    m_baseRect.clear();
    if (h.what == Hit::TabButton) {
        setTab(Tab(h.part));
        return;
    }
    Section &s = sections()[h.section];
    switch (h.what) {
    case Hit::Head:
        s.wanted = !s.wanted;
        m_fold.stop();
        m_fold.start();
        return;
    case Hit::Diamond:
        toggleKeyframe(s);
        return;
    case Hit::Before:
    case Hit::After:
        jump(s, h.what == Hit::After);
        return;
    case Hit::ResetAll:
        for (Row &r : s.rows) {
            reset(r);
        }
        return;
    case Hit::Link:
        m_linked = !m_linked;
        update();
        return;
    default:
        break;
    }
    Row &r = s.rows[h.row];
    if (h.what == Hit::Reset) {
        reset(r);
    } else if (h.what == Hit::Choice) {
        QRectF place;
        walk([&](int s, int row, const QRectF &q) {
            if (s == h.section && row == h.row) {
                place = q;
            }
        });
        m_press = {};
        choose(r, place);
    } else if (h.what == Hit::Switch) {
        write(r, h.part, 1, true);
    } else {
        m_base[0] = r.value[0];
        m_base[1] = r.value[1];
        const bool cropped = r.id >= CropLeft && r.id <= CropBottom;
        if (m_tab == Video && (cropped || r.id == Zoom || r.id == Position || r.id == Opacity)) {
            m_baseRect = rect(QLatin1String(cropped ? CROP : TRANSFORM));
        }
        if (h.what == Hit::Slider) {
            mouseMoveEvent(e);
        }
    }
}

void Inspector::mouseMoveEvent(QMouseEvent *e)
{
    if (m_press.what != Hit::Slider && m_press.what != Hit::Number) {
        const Hit h = hit(e->position());
        if (!(h == m_hover)) {
            m_hover = h;
            setCursor(h.what == Hit::Number ? Qt::SizeHorCursor : h.what == Hit::None ? Qt::ArrowCursor : Qt::PointingHandCursor);
            update();
        }
        return;
    }
    Row &r = sections()[m_press.section].rows[m_press.row];
    if (m_press.what == Hit::Slider) {
        QRectF at;
        walk([&](int s, int row, const QRectF &q) {
            if (s == m_press.section && row == m_press.row) {
                at = sliderRect(q);
            }
        });
        m_moved = true;
        write(r, 0, fromSlider(r, (e->position().x() - at.left()) / qMax(1.0, at.width())), false);
        return;
    }
    const double d = e->position().x() - m_from.x();
    if (!m_moved && qAbs(d) < 4) {
        return;
    }
    m_moved = true;
    const double fine = e->modifiers().testFlag(Qt::ShiftModifier) ? 0.1 : 1;
    write(r, m_press.part, m_base[m_press.part] + d * r.perPixel * fine, false);
}

void Inspector::mouseReleaseEvent(QMouseEvent *)
{
    const Hit h = m_press;
    m_press = {};
    m_baseRect.clear();
    if (h.what == Hit::Number && !m_moved) {
        startEdit(h);
    } else if ((h.what == Hit::Number || h.what == Hit::Slider) && h.section < sections().size()) {
        Row &r = sections()[h.section].rows[h.row];
        if (r.id == Speed) {
            write(r, 0, r.value[0], true);
        }
    }
    update();
}

void Inspector::mouseDoubleClickEvent(QMouseEvent *e)
{
    const Hit h = hit(e->position());
    if (h.what == Hit::Slider) {
        reset(sections()[h.section].rows[h.row]);
    } else {
        mousePressEvent(e);
    }
}

void Inspector::leaveEvent(QEvent *)
{
    m_hover = {};
    update();
}

void Inspector::startEdit(const Hit &h)
{
    const Row &r = sections()[h.section].rows[h.row];
    walk([&](int s, int row, const QRectF &at) {
        if (s == h.section && row == h.row) {
            m_edit->setGeometry(numberRect(at, r, h.part).toAlignedRect());
        }
    });
    m_editing = h;
    m_edit->setFont(Favor::digitsFont());
    m_edit->setText(QLocale().toString(r.value[h.part], 'f', r.decimals).remove(QLocale().groupSeparator()));
    m_edit->show();
    m_edit->selectAll();
    m_edit->setFocus();
}

void Inspector::endEdit(bool take)
{
    if (m_editing.what == Hit::None) {
        return;
    }
    const Hit h = m_editing;
    m_editing = {};
    m_edit->hide();
    bool ok = false;
    double v = QLocale().toDouble(m_edit->text().trimmed(), &ok);
    if (!ok) {
        v = m_edit->text().trimmed().replace(QLatin1Char(','), QLatin1Char('.')).toDouble(&ok);
    }
    if (take && ok && m_clip && h.section < sections().size()) {
        m_baseRect.clear();
        write(sections()[h.section].rows[h.row], h.part, v, true);
    }
}

bool Inspector::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_edit && e->type() == QEvent::KeyPress) {
        const int key = static_cast<QKeyEvent *>(e)->key();
        if (key == Qt::Key_Escape || key == Qt::Key_Return || key == Qt::Key_Enter) {
            endEdit(key != Qt::Key_Escape);
            setFocus();
            return true;
        }
    } else if (o == m_edit && e->type() == QEvent::FocusOut) {
        endEdit(true);
    }
    return QWidget::eventFilter(o, e);
}

// --- Picture ------------------------------------------------------------------------------------

static void drawReset(QPainter &p, const QRectF &at, const QColor &c)
{
    p.setPen(QPen(c, 1.5, Qt::SolidLine, Qt::RoundCap));
    p.setBrush(Qt::NoBrush);
    const QRectF r = at.adjusted(4, 4, -4, -4);
    p.drawArc(r, 50 * 16, 285 * 16);
    const QPointF tip(r.center().x() + r.width() / 2 * std::cos(qDegreesToRadians(50.0)), r.center().y() - r.height() / 2 * std::sin(qDegreesToRadians(50.0)));
    p.drawLine(tip, tip + QPointF(0.4, -3.6));
    p.drawLine(tip, tip + QPointF(-3.6, 0.2));
}

void Inspector::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    if (!m_clip) {
        const QPointF c(width() / 2.0, 72);
        p.setPen(QPen(t.textFaint, 1.8, Qt::SolidLine, Qt::RoundCap));
        for (int i = 0; i < 3; ++i) {
            const double y = c.y() - 14 + i * 14, x = c.x() + (i == 1 ? 9 : -9);
            p.drawLine(QPointF(c.x() - 24, y), QPointF(x - 4.5, y));
            p.drawLine(QPointF(x + 4.5, y), QPointF(c.x() + 24, y));
            p.drawEllipse(QPointF(x, y), 4.5, 4.5);
        }
        p.setPen(t.textDim);
        p.drawText(QRectF(SIDE, 106, width() - 2 * SIDE, 50), Qt::AlignHCenter | Qt::AlignTop | Qt::TextWordWrap, i18n("Select a clip to change it"));
        return;
    }
    // Tabs
    QFont tabFont = font();
    tabFont.setWeight(QFont::DemiBold);
    const QString names[3] = {i18n("Video"), i18n("Audio"), i18n("Effects")};
    const QRectF bed(SIDE, 5, width() - 2 * SIDE, TABS - 11);
    p.setPen(Qt::NoPen);
    p.setBrush(t.field);
    p.drawRoundedRect(bed, 7, 7);
    const double w = bed.width() / 3;
    const QRectF knob(SIDE + m_slide.currentValue().toDouble() * w + 2, 7, w - 4, TABS - 15);
    p.setBrush(Favor::mix(t.accent, t.raised, 0.32));
    p.drawRoundedRect(knob, 5.5, 5.5);
    p.setFont(tabFont);
    for (int i = 0; i < 3; ++i) {
        p.setPen(!has(Tab(i)) ? t.textFaint : i == m_tab ? t.text : m_hover.what == Hit::TabButton && m_hover.part == i ? t.text : t.textDim);
        p.drawText(tabRect(i), Qt::AlignCenter, names[i]);
    }
    const auto &all = m_sections[set()];
    const auto own = [](const Row &r) { return r.kind == Words || r.kind == Letters || r.kind == Colour || r.id == TitleSide || r.id == TitleLook; }; // nothing they come from
    walk([&](int si, int ri, const QRectF &at) {
        const Section &s = all[si];
        const bool over = m_hover.section == si && m_hover.row == ri;
        if (ri < 0) {
            if (si > 0) {
                p.fillRect(QRectF(SIDE, at.top(), width() - 2 * SIDE, 1), t.border);
            }
            // Triangle that turns
            p.save();
            p.translate(SIDE + 5, at.center().y());
            p.rotate(90 * s.open);
            p.setPen(QPen(over ? t.text : t.textDim, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p.drawPolyline(QPolygonF({{-2, -4}, {2.2, 0}, {-2, 4}}));
            p.restore();
            p.setFont(tabFont);
            p.setPen(t.text);
            p.drawText(at.adjusted(SIDE + 18, 0, -110, 0), Qt::AlignVCenter | Qt::AlignLeft, s.title);
            bool changed = false;
            for (const Row &r : s.rows) {
                changed |= !own(r) && (qAbs(r.value[0] - r.neutral) > 0.0005 || (r.kind != Slide && qAbs(r.value[1] - r.neutral) > 0.0005));
            }
            if (changed) {
                drawReset(p, resetRect(at), over && m_hover.what == Hit::ResetAll ? t.text : t.textDim);
            }
            if (!s.effect.isEmpty()) {
                const QPointF d = diamondRect(at, 1).center();
                QPainterPath k;
                k.moveTo(d + QPointF(0, -5.2));
                k.lineTo(d + QPointF(5.2, 0));
                k.lineTo(d + QPointF(0, 5.2));
                k.lineTo(d + QPointF(-5.2, 0));
                k.closeSubpath();
                const bool near = over && m_hover.what == Hit::Diamond;
                p.setPen(QPen(s.moving ? t.accent : near ? t.text : t.textFaint, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                p.setBrush(s.here ? QBrush(t.accent) : Qt::NoBrush);
                p.drawPath(k);
                p.setBrush(Qt::NoBrush);
                if (s.moving) {
                    for (int i : {0, 2}) {
                        const QPointF a = diamondRect(at, i).center();
                        const double x = i ? 2 : -2;
                        const bool on = over && m_hover.what == (i ? Hit::After : Hit::Before);
                        p.setPen(QPen(on ? t.text : t.textDim, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                        p.drawPolyline(QPolygonF({a + QPointF(-x, -4), a + QPointF(x, 0), a + QPointF(-x, 4)}));
                    }
                }
            }
            return;
        }
        const Row &r = s.rows[ri];
        if (r.kind == Curve || r.kind == Words) {
            return;
        }
        p.save();
        p.setClipRect(at);
        p.setOpacity(s.open);
        p.setFont(font());
        p.setPen(t.textDim);
        const double lw = labelWidth(width());
        Favor::fitText(p, QRectF(SIDE, at.top(), lw - 4, at.height()), Qt::AlignVCenter | Qt::AlignLeft, r.label);
        const bool changed = !own(r) && (qAbs(r.value[0] - r.neutral) > 0.0005 || (r.kind != Slide && qAbs(r.value[1] - r.neutral) > 0.0005));
        if (r.kind == Slide) {
            const QRectF track = sliderRect(at);
            const double y = track.center().y(), x0 = track.left() + toSlider(r, r.neutral) * track.width(),
                         x = track.left() + toSlider(r, r.value[0]) * track.width();
            const bool held = m_press.section == si && m_press.row == ri && m_press.what == Hit::Slider;
            p.setPen(Qt::NoPen);
            p.setBrush(t.field);
            p.drawRoundedRect(QRectF(track.left(), y - 2, track.width(), 4), 2, 2);
            p.setBrush(t.accent);
            p.drawRoundedRect(QRectF(qMin(x0, x), y - 2, qAbs(x - x0), 4), 2, 2);
            if (r.neutral > r.low && r.neutral < r.high) {
                p.setBrush(t.textFaint);
                p.drawRoundedRect(QRectF(x0 - 0.75, y - 5, 1.5, 10), 0.7, 0.7);
            }
            if (held || (over && m_hover.what == Hit::Slider)) {
                QColor glow = t.accent;
                glow.setAlpha(held ? 90 : 50);
                p.setBrush(glow);
                p.drawEllipse(QPointF(x, y), 10, 10);
            }
            p.setBrush(QColor(0xF1F2F6));
            p.drawEllipse(QPointF(x, y), 5.5, 5.5);
        }
        if (r.kind == Menu) {
            const QRectF b = choiceRect(at);
            const bool near = over && m_hover.what == Hit::Choice;
            p.setPen(QPen(near ? t.borderStrong : t.border, 1));
            p.setBrush(near ? t.hover : t.raised);
            p.drawRoundedRect(b.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
            p.setPen(t.text);
            Favor::fitText(p, b.adjusted(9, 0, -24, 0), Qt::AlignVCenter | Qt::AlignLeft, r.id == TitleLook ? Favor::titleName(int(r.value[0])) : blendName(int(r.value[0])));
            const QPointF c(b.right() - 12, b.center().y() + 0.5);
            p.setPen(QPen(near ? t.text : t.textDim, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            p.setBrush(Qt::NoBrush);
            p.drawPolyline(QPolygonF({c + QPointF(-3.5, -1.8), c + QPointF(0, 1.8), c + QPointF(3.5, -1.8)}));
        } else if (r.kind == Colour) {
            const QRectF b = choiceRect(at);
            const bool near = over && m_hover.what == Hit::Choice;
            const QColor c = QColor::fromRgba(QRgb(r.value[0]));
            p.setPen(QPen(near ? t.borderStrong : t.border, 1));
            p.setBrush(near ? t.hover : t.raised);
            p.drawRoundedRect(b.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
            p.setPen(QPen(QColor(255, 255, 255, 50), 1));
            p.setBrush(c);
            p.drawRoundedRect(QRectF(b.left() + 4.5, b.top() + 4.5, near ? 40 : 34, b.height() - 9), 3.5, 3.5);
            p.setPen(t.textDim);
            p.setFont(Favor::digitsFont());
            p.drawText(b.adjusted(52, 0, -6, 0), Qt::AlignVCenter | Qt::AlignLeft, c.name().toUpper());
        } else if (r.kind == Switches) {
            for (int i = 0; i < r.names.size(); ++i) {
                const QRectF b = switchRect(at, r, i);
                const bool on = r.value[i] > 0, near = over && m_hover.what == Hit::Switch && m_hover.part == i;
                p.setPen(QPen(on ? t.accent : near ? t.borderStrong : t.border, 1));
                p.setBrush(on ? Favor::mix(t.accent, t.raised, 0.32) : near ? t.hover : t.raised);
                p.drawRoundedRect(b.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
                p.setPen(on || near ? t.text : t.textDim);
                Favor::fitText(p, b.adjusted(3, 0, -3, 0), Qt::AlignCenter, r.names.at(i));
            }
        } else if (r.kind != Letters) {
            for (int i = 0; i < (r.kind == Pair ? 2 : 1); ++i) {
                const QRectF b = numberRect(at, r, i);
                const bool near = (over && m_hover.what == Hit::Number && m_hover.part == i) ||
                                  (m_press.what == Hit::Number && m_press.section == si && m_press.row == ri && m_press.part == i);
                p.setPen(QPen(near ? t.accent : t.border, 1));
                p.setBrush(t.field);
                p.drawRoundedRect(b.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
                QRectF inside = r.kind == Pair ? b.adjusted(6, 0, -6, 0) : b.adjusted(2, 0, -2, 0);
                if (r.kind == Pair) {
                    p.setPen(t.textFaint);
                    p.setFont(Favor::smallFont());
                    p.drawText(inside, Qt::AlignVCenter | Qt::AlignLeft, i ? QStringLiteral("Y") : QStringLiteral("X"));
                    inside.adjust(12, 0, 0, 0);
                }
                p.setFont(Favor::digitsFont());
                p.setPen(t.text);
                const double v = qAbs(r.value[i]) < 0.5 * std::pow(10, -r.decimals) ? 0 : r.value[i];
                p.drawText(inside, (r.kind == Pair ? Qt::AlignRight : Qt::AlignHCenter) | Qt::AlignVCenter,
                           QLocale().toString(v, 'f', r.decimals) + (r.unit.isEmpty() ? QString() : (r.unit.size() > 1 ? QStringLiteral(" ") : QString()) + r.unit));
            }
            if (r.id == Zoom) {
                const QPointF c((numberRect(at, r, 0).right() + numberRect(at, r, 1).left()) / 2, at.center().y());
                p.setPen(QPen(m_linked ? t.accent : over && m_hover.what == Hit::Link ? t.text : t.textFaint, 1.5, Qt::SolidLine, Qt::RoundCap));
                p.setBrush(Qt::NoBrush);
                const double gap = m_linked ? 0 : 1.6;
                p.drawRoundedRect(QRectF(c.x() - 8 - gap, c.y() - 3, 9, 6), 3, 3);
                p.drawRoundedRect(QRectF(c.x() - 1 + gap, c.y() - 3, 9, 6), 3, 3);
            }
        }
        if (changed) {
            drawReset(p, resetRect(at), over && m_hover.what == Hit::Reset ? t.text : t.textFaint);
        }
        p.restore();
    });
}
