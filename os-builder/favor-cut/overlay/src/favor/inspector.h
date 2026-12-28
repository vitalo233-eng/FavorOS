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
class QLineEdit;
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
    bool effectsShown() const { return m_tab == Effects || !m_clip; }
    void setTab(Tab tab);
    /// As by hand, for the pictures and the check of speed.
    void toggleSmooth();
    void setUpscale(double percent);
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

Q_SIGNALS:
    void tabChanged();

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    enum Kind { Slide, Pair, Switches };
    enum Id { Zoom, Position, Rotation, Flip, CropLeft, CropRight, CropTop, CropBottom, Rounding, Opacity, Speed, SpeedWays, Smooth, Detail, Clean, Volume, Balance };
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
        double value[2] = {0, 0};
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
        enum What { None, TabButton, Head, Diamond, Before, After, ResetAll, Slider, Number, Link, Switch, Reset } what = None;
        int section = -1, row = -1, part = 0;
        bool operator==(const Hit &) const = default;
    };

    ObjectId m_owner;
    bool m_clip = false;
    std::shared_ptr<EffectStackModel> m_video, m_audio;
    int m_videoClip = -1, m_audioClip = -1;
    Tab m_tab = Video;
    bool m_linked = true;
    QList<Section> m_sections[2];
    QStringList m_armed; // sections whose next change makes a keyframe
    QTimer m_watch;
    QVariantAnimation m_slide, m_fold;
    Hit m_hover, m_press;
    QPointF m_from;
    double m_base[2] = {0, 0};
    QStringList m_baseRect;
    bool m_moved = false;
    QLineEdit *m_edit;
    Hit m_editing;

    QList<Section> &sections() { return m_sections[m_tab == Audio ? 1 : 0]; }
    bool has(Tab t) const;
    QRectF tabRect(int t) const;
    void walk(const std::function<void(int section, int row, const QRectF &)> &f) const;
    Hit hit(const QPointF &p) const;
    QRectF sliderRect(const QRectF &row) const;
    QRectF numberRect(const QRectF &row, const Row &r, int part) const;
    QRectF resetRect(const QRectF &row) const;
    QRectF switchRect(const QRectF &row, const Row &r, int part) const;
    void refit();
    std::shared_ptr<TimelineItemModel> timeline() const;
    std::shared_ptr<EffectItemModel> effect(const QString &id, bool make);
    int frameIn(int clip) const;
    QVariant valueOf(const QString &effect, const QString &param);
    void setValue(const QString &effect, const QString &param, const QVariant &value);
    QStringList rect(const QString &effect);
    void read();
    void write(Row &r, int part, double v, bool final);
    void reset(Row &r);
    void toggleKeyframe(Section &s);
    void jump(const Section &s, bool forward);
    void startEdit(const Hit &h);
    void endEdit(bool take);
    static double toSlider(const Row &r, double v);
    static double fromSlider(const Row &r, double x);
};
