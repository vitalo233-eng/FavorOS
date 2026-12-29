// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "definitions.h"

#include <QTimer>
#include <QVariantAnimation>
#include <QWidget>
#include <functional>
#include <memory>

class EffectItemModel;
class EffectStackModel;
class QFontComboBox;
class QLineEdit;
class QPlainTextEdit;
class SoundCurve;
namespace favor::sound {
struct Sound;
}
namespace favor::title {
struct Title;
}
class TimelineItemModel;

/** What a clip on the timeline always has, ready to be changed without adding effects: place, size,
 *  crop, opacity, speed, sound. A diamond at a section makes its values change in time.
 *  The third tab gives way to the list of effects below. */
class Inspector : public QWidget
{
    Q_OBJECT
public:
    enum Tab { Video, Audio, Effects };
    explicit Inspector(QWidget *parent = nullptr);
    void setOwner(const ObjectId &owner, const std::shared_ptr<EffectStackModel> &stack);
    void clear();
    /// Its own tabs are here, not only the list of effects.
    bool opened() const { return m_clip; }
    /// The sound the stack of effects makes, and a new one for it.
    static favor::sound::Sound soundOf(const std::shared_ptr<EffectStackModel> &stack);
    bool effectsShown() const { return m_tab == Effects || !m_clip; }
    void setTab(Tab tab);
    /// As by hand, for the pictures and the check of speed.
    void toggleSmooth();
    void preset(int i);
    void setBlend(int mode);
    double blend();
    void openBlend();
    QString soundText();
    /// The frame follows the main face of the clip, or stops looking for it.
    void follow();
    QString titleText();
    void setWords(const QString &text);
    void setUpscale(double percent);
    void setVoice(double clean, double level);
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

Q_SIGNALS:
    void tabChanged();
    /// A title is called by its text.
    void renamed(const QString &name);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    enum Kind { Slide, Pair, Switches, Curve, Menu, Words, Letters, Colour };
    enum Id { Zoom, Position, Rotation, Flip, Follow, CropLeft, CropRight, CropTop, CropBottom, Rounding, Opacity, Blend, Speed, SpeedWays, Smooth, Detail, Clean, Volume, Balance, VoiceClean, VoiceLevel, Equal, Presets, Gate, Threshold, Ratio, Attack, Release, Makeup, Limit, TitleText, TitleLook, TitleFont, TitleWeight, TitleSize, TitlePlace, TitleSide, TitleColour, TitleAccent, TitleSpeed, TitleShade, TitleBehind };
    struct Row
    {
        Id id;
        Kind kind;
        QString label;
        double neutral, low, high; // what the slider covers
        double min, max;           // what may be typed
        int decimals;
        QString unit;
        double perPixel;
        double value[4] = {0, 0, 0, 0};
        QStringList names; // of switches
    };
    struct Section
    {
        QString title;
        QString effect; // whose values may change in time, or nothing
        QList<Row> rows;
        double open = 1;
        bool wanted = true;
        bool moving = false, here = false; // keyframes: there are some, there is one at the playhead
    };
    struct Hit
    {
        enum What { None, TabButton, Head, Diamond, Before, After, ResetAll, Slider, Number, Link, Switch, Choice, Reset } what = None;
        int section = -1, row = -1, part = 0;
        bool operator==(const Hit &) const = default;
    };

    ObjectId m_owner;
    bool m_clip = false; // something is open
    bool m_channel = false; // a track or the whole film: only its sound
    QString m_name;
    bool m_handled = false;
    bool m_titled = false; // a moving title
    std::shared_ptr<EffectStackModel> m_video, m_audio;
    int m_videoClip = -1, m_audioClip = -1;
    Tab m_tab = Video;
    bool m_linked = true;
    QList<Section> m_sections[4]; // the picture, the sound, the sound of a whole track, a moving title
    QStringList m_armed; // sections whose next change makes a keyframe
    QTimer m_watch;
    QVariantAnimation m_slide, m_fold;
    Hit m_hover, m_press;
    QPointF m_from;
    double m_base[2] = {0, 0};
    QStringList m_baseRect;
    bool m_moved = false;
    QLineEdit *m_edit;
    SoundCurve *m_curve;
    QPlainTextEdit *m_words;
    QFontComboBox *m_font;
    Hit m_editing;

    int set() const { return m_channel ? 2 : m_tab == Audio ? 1 : m_titled ? 3 : 0; }
    QList<Section> &sections() { return m_sections[set()]; }
    bool has(Tab t) const;
    QRectF tabRect(int t) const;
    void walk(const std::function<void(int section, int row, const QRectF &)> &f) const;
    Hit hit(const QPointF &p) const;
    QRectF sliderRect(const QRectF &row) const;
    QRectF numberRect(const QRectF &row, const Row &r, int part) const;
    QRectF resetRect(const QRectF &row) const;
    QRectF switchRect(const QRectF &row, const Row &r, int part) const;
    QRectF choiceRect(const QRectF &row) const;
    void choose(Row &r, const QRectF &row);
    void refit();
    std::shared_ptr<TimelineItemModel> timeline() const;
    std::shared_ptr<EffectItemModel> effect(const QString &id, bool make);
    int frameIn(int clip) const;
    QVariant valueOf(const QString &effect, const QString &param);
    void setValue(const QString &effect, const QString &param, const QVariant &value);
    QStringList rect(const QString &effect);
    void setPlain(const QString &id, const QString &param, const QString &text, const QString &step);
    favor::sound::Sound sound();
    void setSound(const favor::sound::Sound &s);
    favor::title::Title title();
    void setTitle(const favor::title::Title &n);
    static double heightOf(const Row &r);
    void read();
    void handles();
    void write(Row &r, int part, double v, bool final);
    void reset(Row &r);
    void toggleKeyframe(Section &s);
    void jump(const Section &s, bool forward);
    void startEdit(const Hit &h);
    void endEdit(bool take);
    static double toSlider(const Row &r, double v);
    static double fromSlider(const Row &r, double x);
    void followed(const QString &why);
    class Reframe *m_reframe = nullptr;
    std::weak_ptr<EffectStackModel> m_followed;
    int m_followedClip = -1;
};
