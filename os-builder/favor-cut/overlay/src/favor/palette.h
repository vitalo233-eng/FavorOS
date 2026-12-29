// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "gradestack.h"
#include "living.h"

class QLineEdit;

/** A palette of the colour page: numbers of the current node that are dragged, rolled with the wheel, typed after a
 *  double click, and go back to rest after a double click on their name. */
class Palette : public Living
{
public:
    using Node = GradeStack::Node;
    struct Control
    {
        QString label;
        double low, high, neutral, perPixel;
        int decimals;
        std::function<double(const Node &)> get;
        std::function<void(Node &, double)> set;
        bool slider = false; // with a track, else a number under its name
        QBrush track = {};   // of a slider: colours along it
        QRectF rect = {};
    };
    explicit Palette(QWidget *parent = nullptr);

protected:
    QList<Control> m_controls;
    /// Puts `rect` of the controls and everything else in place; called before painting and after a change of size.
    virtual void place() {}
    /// Clicks and drags outside the controls. True: it is taken.
    virtual bool pressed(const QPointF &, Qt::KeyboardModifiers, Qt::MouseButton) { return false; }
    virtual void dragged(const QPointF &, Qt::KeyboardModifiers) {}
    virtual void released() {}
    virtual void hovered(const QPointF &) {}
    virtual bool doubled(const QPointF &) { return false; }
    void paintControls(QPainter &p);
    void paintControl(QPainter &p, int i);
    /// The small round arrow that brings values back.
    void paintReset(QPainter &p, const QRectF &r, bool changed, quint64 key, bool hover);
    /// A flat button with a name or a picture.
    void paintButton(QPainter &p, const QRectF &r, const QString &text, bool on, bool hover, quint64 key);
    bool usable() const { return GradeStack::self()->clip() >= 0; }
    bool m_dragging = false;
    QPointF m_at{-1, -1};

    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void resizeEvent(QResizeEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    int controlAt(const QPointF &p) const;
    QRectF numberRect(const Control &c) const;
    QRectF trackRect(const Control &c) const;
    void put(int i, double v);
    void endEdit(bool take);
    QLineEdit *m_edit;
    int m_editing = -1, m_control = -1;
    double m_value = 0;
    QPointF m_last;
};
