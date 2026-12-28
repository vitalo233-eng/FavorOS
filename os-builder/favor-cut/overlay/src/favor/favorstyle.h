// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QHash>
#include <QPointer>
#include <QProxyStyle>
#include <QVariantAnimation>

/** The controls of FavorOS for a program of Qt Widgets; the timeline and other QML take it too
 *  (org.kde.desktop draws its controls with the style of the program). */
class FavorStyle : public QProxyStyle
{
    Q_OBJECT
public:
    FavorStyle();
    void drawPrimitive(PrimitiveElement e, const QStyleOption *o, QPainter *p, const QWidget *w) const override;
    void drawControl(ControlElement e, const QStyleOption *o, QPainter *p, const QWidget *w) const override;
    void drawComplexControl(ComplexControl c, const QStyleOptionComplex *o, QPainter *p, const QWidget *w) const override;
    QRect subControlRect(ComplexControl c, const QStyleOptionComplex *o, SubControl s, const QWidget *w) const override;
    QRect subElementRect(SubElement e, const QStyleOption *o, const QWidget *w) const override;
    QSize sizeFromContents(ContentsType t, const QStyleOption *o, const QSize &s, const QWidget *w) const override;
    int pixelMetric(PixelMetric m, const QStyleOption *o, const QWidget *w) const override;
    int styleHint(StyleHint h, const QStyleOption *o, const QWidget *w, QStyleHintReturn *r) const override;
    void polish(QWidget *w) override;
    void unpolish(QWidget *w) override;
    using QProxyStyle::polish;

protected:
    bool eventFilter(QObject *o, QEvent *e) override;

private:
    /// How far the pointer has lit the control, 0..1.
    double glow(const QStyleOption *o, const QWidget *w) const;
    mutable QHash<const QObject *, QPointer<QVariantAnimation>> m_glow;
};
