// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "palette.h"

#include <QVariantAnimation>

class VideoWidget;

/** Lines drawn by hand: brightness and the three colours; hue, brightness and saturation against each other. */
class CurvesPalette : public Palette
{
    Q_OBJECT
public:
    enum Mode { Custom, HueHue, HueSat, HueLum, LumSat, SatSat };
    explicit CurvesPalette(QWidget *parent = nullptr);
    void setMode(int mode);
    QRectF canvas() const { return m_canvas; }

protected:
    void paintEvent(QPaintEvent *) override;
    void place() override;
    bool pressed(const QPointF &, Qt::KeyboardModifiers, Qt::MouseButton) override;
    void dragged(const QPointF &, Qt::KeyboardModifiers) override;
    void released() override;
    void hovered(const QPointF &) override;
    bool doubled(const QPointF &) override;

private:
    int m_mode = Custom, m_channel = 0;
    int m_point = -1, m_hover = -1;
    QRectF m_canvas, m_reset;
    QList<QRectF> m_modes, m_channels;
    QList<double> m_bars; // of the picture: 3 × 64 of the colours, or 64 of the hues
    int curve() const { return m_mode == Custom ? m_channel : Node::HueHue + m_mode - 1; }
    QPointF at(float x, float y) const;
    int pointAt(const QPointF &p) const;
    void count();
};

/** The key: which hues, saturations and brightnesses the node takes. */
class QualifierPalette : public Palette
{
    Q_OBJECT
public:
    explicit QualifierPalette(QWidget *parent = nullptr);
    /// A colour of the monitor; `more` widens what is taken already.
    void pick(const QColor &c, bool more);

protected:
    void paintEvent(QPaintEvent *) override;
    void place() override;
    bool pressed(const QPointF &, Qt::KeyboardModifiers, Qt::MouseButton) override;
    void dragged(const QPointF &, Qt::KeyboardModifiers) override;
    void hovered(const QPointF &) override;

private:
    enum Part { None, Low, High, LowSoft, HighSoft, Whole };
    QRectF m_bars[3], m_buttons[4];
    int m_bar = -1, m_part = None, m_hover = -1;
    double m_grab = 0;
    static void edges(const Node &n, int bar, double out[4]);
    int partAt(int bar, double x) const;
};

/** The window: a shape on the picture inside which the node works. It is moved on the monitor itself. */
class WindowPalette : public Palette
{
    Q_OBJECT
public:
    explicit WindowPalette(QWidget *parent = nullptr);

protected:
    void paintEvent(QPaintEvent *) override;
    void place() override;
    bool pressed(const QPointF &, Qt::KeyboardModifiers, Qt::MouseButton) override;

private:
    QRectF m_shapes[4], m_buttons[3];
};

/** Curves, the key and the window behind three tabs. */
class GradeTools : public Living
{
    Q_OBJECT
public:
    explicit GradeTools(QWidget *parent = nullptr);
    void setTab(int tab);
    int tab() const { return m_tab; }
    CurvesPalette *curves() const { return m_curves; }
    QualifierPalette *qualifier() const { return m_qualifier; }
    QSize sizeHint() const override { return {460, 330}; }
    QSize minimumSizeHint() const override { return {280, 200}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void resizeEvent(QResizeEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    void arrange();
    QRectF tabRect(int i) const;
    CurvesPalette *m_curves;
    QualifierPalette *m_qualifier;
    WindowPalette *m_window;
    QList<QWidget *> m_pages;
    QVariantAnimation m_slide;
    int m_tab = 0, m_hover = -1;
};

/** Over the picture of the timeline monitor: the window of the node with its handles, or the eyedropper. */
class MonitorTools : public Living
{
    Q_OBJECT
public:
    /// The one of the project monitor.
    static MonitorTools *self();
    void setPicking(bool on);
    bool picking() const { return m_picking; }
    /// The window is shown and can be moved.
    void setShaping(bool on);

Q_SIGNALS:
    void picked(const QColor &c, bool more);
    void pickingChanged();

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    explicit MonitorTools(VideoWidget *over);
    using Node = GradeStack::Node;
    enum Handle { None, Centre, Width, Height, Corner, Turn, Soft };
    void refresh();
    QRectF picture() const;
    QPointF point(const Node &n, Handle h) const;
    Handle handleAt(const QPointF &p) const;
    QColor colourAt(const QPointF &p) const;
    VideoWidget *m_monitor;
    bool m_picking = false, m_shaping = false;
    Handle m_drag = None, m_hover = None;
    QPointF m_last, m_at{-1, -1};
};
