// SPDX-License-Identifier: GPL-3.0-or-later
#include "favorstyle.h"
#include "favortheme.h"

#include <QAbstractButton>
#include <QAbstractItemView>
#include <QAbstractSpinBox>
#include <QComboBox>
#include <QEvent>
#include <QLineEdit>
#include <QMenu>
#include <QPainter>
#include <QPainterPath>
#include <QScrollBar>
#include <QSlider>
#include <QStyleOption>
#include <QTabBar>
#include <QToolBar>

using Favor::mix;
using Favor::tokens;

namespace {
void rounded(QPainter *p, const QRectF &r, double radius, const QBrush &fill, const QColor &line = Qt::transparent, double width = 1)
{
    p->save();
    p->setRenderHint(QPainter::Antialiasing);
    p->setBrush(fill);
    p->setPen(line.alpha() ? QPen(line, width) : QPen(Qt::NoPen));
    const double in = line.alpha() ? width / 2 : 0;
    p->drawRoundedRect(r.adjusted(in, in, -in, -in), radius, radius);
    p->restore();
}
void chevron(QPainter *p, const QRectF &box, Qt::ArrowType to, const QColor &c)
{
    const double s = qMin(4.0, qMin(box.width(), box.height()) / 3.2);
    p->save();
    p->setRenderHint(QPainter::Antialiasing);
    p->translate(box.center());
    p->rotate(to == Qt::DownArrow ? 0 : to == Qt::UpArrow ? 180 : to == Qt::RightArrow ? -90 : 90);
    p->setPen(QPen(c, 1.5, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p->drawPolyline(QPolygonF({{-s, -s / 2}, {0, s / 2}, {s, -s / 2}}));
    p->restore();
}
QColor alpha(QColor c, double a)
{
    c.setAlphaF(a);
    return c;
}
bool on(const QStyleOption *o, QStyle::StateFlag f)
{
    return o && o->state.testFlag(f);
}
/// Accent, lit from above.
QLinearGradient lit(const QRectF &r, const QColor &c)
{
    QLinearGradient g(r.topLeft(), r.bottomLeft());
    g.setColorAt(0, c.lighter(110));
    g.setColorAt(1, c.darker(108));
    return g;
}
}

FavorStyle::FavorStyle()
    : QProxyStyle(QStringLiteral("Fusion"))
{
    setObjectName(QStringLiteral("favor"));
}

void FavorStyle::polish(QWidget *w)
{
    QProxyStyle::polish(w);
    if (qobject_cast<QAbstractButton *>(w) || qobject_cast<QComboBox *>(w) || qobject_cast<QScrollBar *>(w) || qobject_cast<QSlider *>(w)
        || qobject_cast<QLineEdit *>(w) || qobject_cast<QAbstractSpinBox *>(w)) {
        w->setAttribute(Qt::WA_Hover);
        w->installEventFilter(this);
    }
    if (qobject_cast<QMenu *>(w) || w->inherits("QComboBoxPrivateContainer") || w->inherits("QTipLabel")) {
        w->setAttribute(Qt::WA_TranslucentBackground);
    }
}

void FavorStyle::unpolish(QWidget *w)
{
    w->removeEventFilter(this);
    if (auto a = m_glow.take(w)) {
        a->deleteLater();
    }
    QProxyStyle::unpolish(w);
}

bool FavorStyle::eventFilter(QObject *o, QEvent *e)
{
    if (e->type() == QEvent::Enter || e->type() == QEvent::Leave) {
        auto *w = qobject_cast<QWidget *>(o);
        if (w && tokens().animations) {
            QVariantAnimation *a = m_glow.value(o);
            const double from = a ? a->currentValue().toDouble() : (e->type() == QEvent::Enter ? 0. : 1.);
            if (!a) {
                a = new QVariantAnimation(w);
                m_glow.insert(o, a);
                connect(a, &QVariantAnimation::valueChanged, w, [w]() { w->update(); });
                connect(w, &QObject::destroyed, this, [this, o]() { m_glow.remove(o); });
            }
            a->stop();
            a->setDuration(e->type() == QEvent::Enter ? 120 : 220);
            a->setEasingCurve(QEasingCurve::OutCubic);
            a->setStartValue(from);
            a->setEndValue(e->type() == QEvent::Enter ? 1. : 0.);
            a->start();
        }
    }
    return QProxyStyle::eventFilter(o, e);
}

double FavorStyle::glow(const QStyleOption *o, const QWidget *w) const
{
    if (!on(o, State_Enabled)) {
        return 0;
    }
    if (const QVariantAnimation *a = m_glow.value(w)) {
        return a->currentValue().toDouble();
    }
    return on(o, State_MouseOver) ? 1 : 0;
}

void FavorStyle::drawPrimitive(PrimitiveElement e, const QStyleOption *o, QPainter *p, const QWidget *w) const
{
    const auto &t = tokens();
    const QRectF r = o->rect;
    const bool enabled = on(o, State_Enabled);
    switch (e) {
    case PE_PanelButtonCommand: {
        const auto *b = qstyleoption_cast<const QStyleOptionButton *>(o);
        const bool flat = b && b->features.testFlag(QStyleOptionButton::Flat);
        const bool primary = b && (b->features.testFlag(QStyleOptionButton::DefaultButton) || (w && w->property("favorPrimary").toBool())) && enabled;
        const double g = glow(o, w);
        const QRectF box = r.adjusted(1, 1, -1, -1);
        if (primary || on(o, State_On)) {
            const QColor c = on(o, State_Sunken) ? t.accent.darker(115) : mix(t.accent.lighter(112), t.accent, g);
            if (g > 0) {
                rounded(p, r, t.radius + 1, alpha(t.accent, 0.28 * g));
            }
            rounded(p, box, t.radius, lit(box, c));
        } else if (!flat || g > 0 || on(o, State_Sunken)) {
            QColor c = on(o, State_Sunken) ? t.press : mix(t.hover, flat ? t.panel : t.raised, g);
            rounded(p, box, t.radius, enabled ? c : alpha(c, 0.45), flat ? Qt::transparent : mix(t.borderStrong, t.border, g));
        }
        if (on(o, State_HasFocus) && on(o, State_KeyboardFocusChange)) {
            rounded(p, r, t.radius + 1, Qt::NoBrush, t.accent, 1.5);
        }
        return;
    }
    case PE_PanelButtonTool:
    case PE_PanelButtonBevel: {
        const double g = glow(o, w);
        const QRectF box = r.adjusted(1, 1, -1, -1);
        if (on(o, State_On)) {
            rounded(p, box, 7, alpha(t.accent, 0.20 + 0.08 * g), alpha(t.accent, 0.45));
        } else if (on(o, State_Sunken)) {
            rounded(p, box, 7, t.press);
        } else if (g > 0) {
            rounded(p, box, 7, alpha(t.hover, g));
        }
        return;
    }
    case PE_PanelLineEdit:
    case PE_FrameLineEdit: {
        if (e == PE_PanelLineEdit) {
            const auto *f = qstyleoption_cast<const QStyleOptionFrame *>(o);
            if (f && f->lineWidth <= 0) {
                return; // inside a spin box or a list
            }
        }
        const bool focus = on(o, State_HasFocus);
        if (focus) {
            rounded(p, r, t.radius, alpha(t.accent, 0.22));
        }
        rounded(p, r.adjusted(1, 1, -1, -1), t.radius - 1, enabled ? t.field : alpha(t.field, 0.5), focus ? t.accent : mix(t.borderStrong, t.border, glow(o, w)));
        return;
    }
    case PE_IndicatorCheckBox:
    case PE_IndicatorItemViewItemCheck:
    case PE_IndicatorRadioButton: {
        const bool round = e == PE_IndicatorRadioButton;
        const double s = qMin(r.width(), r.height()) - 1;
        const QRectF box(r.center().x() - s / 2, r.center().y() - s / 2, s, s);
        const double rad = round ? s / 2 : 5;
        const bool set = on(o, State_On), part = on(o, State_NoChange);
        if (set || part) {
            rounded(p, box, rad, enabled ? QBrush(lit(box, t.accent)) : QBrush(t.borderStrong));
            p->save();
            p->setRenderHint(QPainter::Antialiasing);
            if (round) {
                p->setPen(Qt::NoPen);
                p->setBrush(t.onAccent);
                p->drawEllipse(box.center(), s / 5, s / 5);
            } else {
                p->setPen(QPen(t.onAccent, 1.8, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
                if (part) {
                    p->drawLine(QPointF(box.left() + s * .28, box.center().y()), QPointF(box.right() - s * .28, box.center().y()));
                } else {
                    p->drawPolyline(QPolygonF({{box.left() + s * .26, box.top() + s * .53}, {box.left() + s * .43, box.top() + s * .70}, {box.left() + s * .75, box.top() + s * .33}}));
                }
            }
            p->restore();
        } else {
            rounded(p, box, rad, t.field, mix(t.accent, t.borderStrong, 0.6 * glow(o, w)), 1.3);
        }
        return;
    }
    case PE_IndicatorBranch: {
        if (on(o, State_Children)) {
            chevron(p, r, on(o, State_Open) ? Qt::DownArrow : Qt::RightArrow, on(o, State_MouseOver) ? t.text : t.textDim);
        }
        return;
    }
    case PE_IndicatorArrowDown:
    case PE_IndicatorArrowUp:
    case PE_IndicatorArrowLeft:
    case PE_IndicatorArrowRight:
        chevron(p, r,
                e == PE_IndicatorArrowDown   ? Qt::DownArrow
                : e == PE_IndicatorArrowUp   ? Qt::UpArrow
                : e == PE_IndicatorArrowLeft ? Qt::LeftArrow
                                             : Qt::RightArrow,
                enabled ? t.textDim : t.borderStrong);
        return;
    case PE_PanelItemViewItem: {
        const auto *v = qstyleoption_cast<const QStyleOptionViewItem *>(o);
        if (v && v->backgroundBrush.style() != Qt::NoBrush) {
            p->fillRect(o->rect, v->backgroundBrush);
        }
        const bool sel = on(o, State_Selected);
        if (!sel && !on(o, State_MouseOver)) {
            return;
        }
        // A row of many columns is one plate.
        QRectF box = r.adjusted(0, 1, 0, -1);
        const auto pos = v ? v->viewItemPosition : QStyleOptionViewItem::OnlyOne;
        const bool first = pos == QStyleOptionViewItem::OnlyOne || pos == QStyleOptionViewItem::Beginning || pos == QStyleOptionViewItem::Invalid;
        const bool last = pos == QStyleOptionViewItem::OnlyOne || pos == QStyleOptionViewItem::End || pos == QStyleOptionViewItem::Invalid;
        box.adjust(first ? 1 : -10, 0, last ? -1 : 10, 0);
        p->save();
        p->setClipRect(o->rect);
        rounded(p, box, 6, sel ? alpha(t.accent, 0.26) : alpha(t.hover, 0.8), sel ? alpha(t.accent, 0.5) : QColor(Qt::transparent));
        p->restore();
        return;
    }
    case PE_PanelItemViewRow:
        if (const auto *v = qstyleoption_cast<const QStyleOptionViewItem *>(o); v && v->features.testFlag(QStyleOptionViewItem::Alternate)) {
            p->fillRect(o->rect, alpha(t.raised, 0.25));
        }
        return;
    case PE_PanelMenu:
    case PE_FrameMenu:
        if (e == PE_PanelMenu) {
            rounded(p, r, 11, mix(t.raised, t.panel, 0.5), t.borderStrong);
        }
        return;
    case PE_PanelTipLabel:
        rounded(p, r, 7, t.raised, t.borderStrong);
        return;
    case PE_FrameFocusRect:
        if (on(o, State_KeyboardFocusChange)) {
            rounded(p, r, 6, Qt::NoBrush, t.accent, 1.4);
        }
        return;
    case PE_Frame:
        // Lists stand on their panel without a line around.
        if (qobject_cast<const QAbstractItemView *>(w)) {
            return;
        }
        rounded(p, r, 7, Qt::NoBrush, t.border);
        return;
    case PE_FrameGroupBox:
        rounded(p, r, 9, alpha(t.raised, 0.35), t.border);
        return;
    case PE_FrameTabWidget:
        p->setPen(t.border);
        p->drawLine(o->rect.topLeft(), o->rect.topRight());
        return;
    case PE_FrameTabBarBase:
    case PE_PanelToolBar:
    case PE_PanelMenuBar:
    case PE_FrameStatusBarItem:
    case PE_PanelStatusBar:
    case PE_FrameDockWidget:
        return;
    case PE_IndicatorToolBarSeparator: {
        const QColor c = t.borderStrong;
        if (on(o, State_Horizontal)) {
            p->fillRect(QRectF(r.center().x(), r.top() + r.height() * .24, 1, r.height() * .52), c);
        } else {
            p->fillRect(QRectF(r.left() + r.width() * .24, r.center().y(), r.width() * .52, 1), c);
        }
        return;
    }
    default:
        QProxyStyle::drawPrimitive(e, o, p, w);
    }
}

void FavorStyle::drawControl(ControlElement e, const QStyleOption *o, QPainter *p, const QWidget *w) const
{
    const auto &t = tokens();
    const QRectF r = o->rect;
    switch (e) {
    case CE_PushButtonBevel:
        if (const auto *b = qstyleoption_cast<const QStyleOptionButton *>(o)) {
            proxy()->drawPrimitive(PE_PanelButtonCommand, o, p, w);
            if (b->features.testFlag(QStyleOptionButton::HasMenu)) {
                chevron(p, QRectF(r.right() - 20, r.top(), 16, r.height()), Qt::DownArrow, t.textDim);
            }
            return;
        }
        break;
    case CE_PushButtonLabel:
        if (const auto *b = qstyleoption_cast<const QStyleOptionButton *>(o)) {
            QStyleOptionButton c = *b;
            if ((c.features.testFlag(QStyleOptionButton::DefaultButton) || (w && w->property("favorPrimary").toBool()) || on(o, State_On)) && on(o, State_Enabled)) {
                c.palette.setColor(QPalette::ButtonText, t.onAccent);
            }
            QProxyStyle::drawControl(e, &c, p, w);
            return;
        }
        break;
    case CE_TabBarTabShape:
        if (const auto *b = qstyleoption_cast<const QStyleOptionTab *>(o)) {
            const bool side = b->shape == QTabBar::RoundedWest || b->shape == QTabBar::RoundedEast || b->shape == QTabBar::TriangularWest
                              || b->shape == QTabBar::TriangularEast;
            const QRectF box = r.adjusted(2, 3, -2, -3);
            if (on(o, State_Selected)) {
                rounded(p, box, 7, t.raised);
                const QRectF line = side ? QRectF(r.left(), r.center().y() - 8, 2.5, 16) : QRectF(r.center().x() - 10, r.bottom() - 1.5, 20, 2.5);
                rounded(p, line, 1.2, t.accent);
            } else if (on(o, State_MouseOver)) {
                rounded(p, box, 7, alpha(t.hover, 0.5));
            }
            return;
        }
        break;
    case CE_TabBarTabLabel:
        if (const auto *b = qstyleoption_cast<const QStyleOptionTab *>(o)) {
            QStyleOptionTab c = *b;
            const QColor text = on(o, State_Selected) ? t.text : on(o, State_MouseOver) ? mix(t.text, t.textDim, 0.6) : t.textDim;
            c.palette.setColor(QPalette::WindowText, text);
            c.palette.setColor(QPalette::ButtonText, text);
            c.state.setFlag(State_HasFocus, false);
            QProxyStyle::drawControl(e, &c, p, w);
            return;
        }
        break;
    case CE_MenuBarEmptyArea:
        return;
    case CE_MenuBarItem:
        if (const auto *m = qstyleoption_cast<const QStyleOptionMenuItem *>(o)) {
            if (on(o, State_Selected)) {
                rounded(p, r.adjusted(1, 2, -1, -2), 6, on(o, State_Sunken) ? t.press : t.hover);
            }
            drawItemText(p, m->rect, Qt::AlignCenter | Qt::TextShowMnemonic | Qt::TextDontClip | Qt::TextSingleLine, m->palette, on(o, State_Enabled), m->text,
                         QPalette::WindowText);
            return;
        }
        break;
    case CE_MenuItem:
        if (const auto *m = qstyleoption_cast<const QStyleOptionMenuItem *>(o)) {
            if (m->menuItemType == QStyleOptionMenuItem::Separator && m->text.isEmpty()) {
                p->fillRect(QRectF(r.left() + 12, r.center().y(), r.width() - 24, 1), t.border);
                return;
            }
            QStyleOptionMenuItem c = *m;
            if (on(o, State_Selected) && on(o, State_Enabled)) {
                rounded(p, r.adjusted(5, 1, -5, -1), 7, alpha(t.accent, 0.22), alpha(t.accent, 0.35));
            }
            c.state.setFlag(State_Selected, false);
            c.palette.setColor(QPalette::Window, Qt::transparent);
            QProxyStyle::drawControl(e, &c, p, w);
            return;
        }
        break;
    case CE_MenuEmptyArea:
    case CE_MenuHMargin:
    case CE_MenuVMargin:
        return;
    case CE_HeaderSection:
        p->fillRect(o->rect, t.panel);
        p->fillRect(QRectF(r.left(), r.bottom(), r.width(), 1), t.border);
        p->fillRect(QRectF(r.right(), r.top() + 6, 1, r.height() - 12), t.border);
        return;
    case CE_HeaderEmptyArea:
        p->fillRect(o->rect, t.panel);
        return;
    case CE_ProgressBarGroove:
        rounded(p, r, qMin(r.height() / 2, 6.0), t.field, t.border);
        return;
    case CE_ProgressBarContents:
        if (const auto *b = qstyleoption_cast<const QStyleOptionProgressBar *>(o); b && b->maximum > b->minimum) {
            const double f = double(b->progress - b->minimum) / (b->maximum - b->minimum);
            if (f > 0) {
                const QRectF box(r.left() + 1, r.top() + 1, qMax(r.height(), (r.width() - 2) * f), r.height() - 2);
                QLinearGradient g(box.topLeft(), box.topRight());
                g.setColorAt(0, t.accent.darker(125));
                g.setColorAt(1, t.accent.lighter(110));
                rounded(p, box, qMin(box.height() / 2, 6.0), g);
            }
            return;
        }
        break;
    case CE_ToolBar:
        return;
    case CE_Splitter: {
        const bool vertical = !on(o, State_Horizontal);
        const QColor c = on(o, State_MouseOver) || on(o, State_Sunken) ? t.accent : t.borderStrong;
        rounded(p, vertical ? QRectF(r.center().x() - 14, r.center().y() - 1, 28, 2) : QRectF(r.center().x() - 1, r.center().y() - 14, 2, 28), 1, c);
        return;
    }
    default:
        break;
    }
    QProxyStyle::drawControl(e, o, p, w);
}

void FavorStyle::drawComplexControl(ComplexControl c, const QStyleOptionComplex *o, QPainter *p, const QWidget *w) const
{
    const auto &t = tokens();
    const double g = glow(o, w);
    const bool enabled = on(o, State_Enabled);
    switch (c) {
    case CC_ScrollBar:
        if (const auto *s = qstyleoption_cast<const QStyleOptionSlider *>(o)) {
            const QRectF h = subControlRect(c, o, SC_ScrollBarSlider, w);
            if (s->maximum <= s->minimum) {
                return;
            }
            const bool held = s->activeSubControls.testFlag(SC_ScrollBarSlider) && on(o, State_Sunken);
            const double thin = 5 + 3 * g;
            const QRectF bar = s->orientation == Qt::Vertical ? QRectF(h.right() - thin - 1, h.top() + 2, thin, h.height() - 4)
                                                              : QRectF(h.left() + 2, h.bottom() - thin - 1, h.width() - 4, thin);
            rounded(p, bar, thin / 2, held ? t.accent : alpha(mix(t.textDim, t.borderStrong, g), 0.55 + 0.35 * g));
            return;
        }
        break;
    case CC_Slider:
        if (const auto *s = qstyleoption_cast<const QStyleOptionSlider *>(o)) {
            const QRectF groove = subControlRect(c, o, SC_SliderGroove, w);
            const QRectF h = subControlRect(c, o, SC_SliderHandle, w);
            const QPointF at = h.center();
            const bool hor = s->orientation == Qt::Horizontal;
            const QRectF line = hor ? QRectF(groove.left(), groove.center().y() - 2, groove.width(), 4) : QRectF(groove.center().x() - 2, groove.top(), 4, groove.height());
            rounded(p, line, 2, t.press);
            QRectF done = line;
            if (hor) {
                s->upsideDown ? done.setLeft(at.x()) : done.setRight(at.x());
            } else {
                s->upsideDown ? done.setTop(at.y()) : done.setBottom(at.y());
            }
            if (enabled) {
                rounded(p, done, 2, t.accent);
            }
            if (s->subControls.testFlag(SC_SliderTickmarks) && s->tickPosition != QSlider::NoTicks) {
                QStyleOptionSlider ticks = *s;
                ticks.subControls = SC_SliderTickmarks;
                QProxyStyle::drawComplexControl(c, &ticks, p, w);
            }
            const double rad = 6 + g;
            if (enabled) {
                rounded(p, QRectF(at.x() - rad - 4, at.y() - rad - 4, 2 * rad + 8, 2 * rad + 8), rad + 4, alpha(t.accent, 0.25 * g));
            }
            rounded(p, QRectF(at.x() - rad, at.y() - rad, 2 * rad, 2 * rad), rad, enabled ? QColor(0xF4F8FD) : t.borderStrong, enabled ? t.accent : t.border, 2);
            return;
        }
        break;
    case CC_ComboBox:
        if (const auto *b = qstyleoption_cast<const QStyleOptionComboBox *>(o)) {
            const QRectF r = b->rect;
            if (b->frame) {
                const bool lit = on(o, State_HasFocus) || on(o, State_On);
                rounded(p, r.adjusted(1, 1, -1, -1), t.radius - 1, b->editable ? t.field : mix(t.hover, t.raised, g),
                        lit ? alpha(t.accent, 0.8) : mix(t.borderStrong, t.border, g));
            }
            chevron(p, subControlRect(c, o, SC_ComboBoxArrow, w), Qt::DownArrow, enabled ? mix(t.text, t.textDim, g) : t.borderStrong);
            return;
        }
        break;
    case CC_SpinBox:
        if (const auto *b = qstyleoption_cast<const QStyleOptionSpinBox *>(o)) {
            if (b->frame) {
                const bool focus = on(o, State_HasFocus);
                rounded(p, QRectF(b->rect).adjusted(1, 1, -1, -1), t.radius - 1, t.field, focus ? t.accent : mix(t.borderStrong, t.border, g));
            }
            if (b->buttonSymbols != QAbstractSpinBox::NoButtons) {
                for (auto [sub, dir, flag] : {std::tuple{SC_SpinBoxUp, Qt::UpArrow, QAbstractSpinBox::StepUpEnabled},
                                              std::tuple{SC_SpinBoxDown, Qt::DownArrow, QAbstractSpinBox::StepDownEnabled}}) {
                    const bool can = b->stepEnabled.testFlag(flag) && enabled;
                    const bool over = b->activeSubControls == sub && can;
                    chevron(p, subControlRect(c, o, sub, w), dir, over ? t.accent : can ? t.textDim : t.borderStrong);
                }
            }
            return;
        }
        break;
    case CC_ToolButton:
        if (const auto *b = qstyleoption_cast<const QStyleOptionToolButton *>(o)) {
            const QRect button = subControlRect(c, o, SC_ToolButton, w);
            const QRect menu = subControlRect(c, o, SC_ToolButtonMenu, w);
            const bool split = b->features.testFlag(QStyleOptionToolButton::MenuButtonPopup);
            if (w && w->property("favorPrimary").toBool()) {
                const QRectF box = QRectF(b->rect).adjusted(1, 1, -1, -1);
                if (g > 0) {
                    rounded(p, b->rect, t.radius + 1, alpha(t.accent, 0.35 * g));
                }
                rounded(p, box, t.radius, lit(box, on(o, State_Sunken) ? t.accent.darker(115) : t.accent));
                p->save();
                QFont f = w->font();
                f.setWeight(QFont::DemiBold);
                p->setFont(f);
                p->setPen(t.onAccent);
                p->drawText(b->rect, Qt::AlignCenter, b->text);
                p->restore();
                return;
            }
            if (w && w->property("favorFlat").toBool()) {
                const bool lit = on(o, State_On);
                if (g > 0 || lit) {
                    rounded(p, QRectF(b->rect).adjusted(1, 1, -1, -1), 6, alpha(t.raised, lit ? 1 : 0.75 * g));
                }
                QStyleOptionToolButton label = *b;
                label.palette.setColor(QPalette::ButtonText, lit ? t.text : mix(t.text, t.textDim, 0.6 * g));
                proxy()->drawControl(CE_ToolButtonLabel, &label, p, w);
                return;
            }
            QStyleOptionToolButton whole = *b;
            whole.rect = b->rect;
            if (g > 0 || on(o, State_On) || on(o, State_Sunken)) {
                drawPrimitive(PE_PanelButtonTool, &whole, p, w);
            }
            QStyleOptionToolButton label = *b;
            label.rect = button;
            if (on(o, State_On)) {
                label.palette.setColor(QPalette::ButtonText, mix(t.accent, t.text, 0.7));
            }
            proxy()->drawControl(CE_ToolButtonLabel, &label, p, w);
            if (split) {
                chevron(p, menu, Qt::DownArrow, t.textDim);
            } else if (b->features.testFlag(QStyleOptionToolButton::HasMenu)) {
                chevron(p, QRectF(b->rect.right() - 9, b->rect.bottom() - 9, 8, 8), Qt::DownArrow, t.textDim);
            }
            return;
        }
        break;
    default:
        break;
    }
    QProxyStyle::drawComplexControl(c, o, p, w);
}

QRect FavorStyle::subControlRect(ComplexControl c, const QStyleOptionComplex *o, SubControl s, const QWidget *w) const
{
    if (c == CC_ScrollBar) {
        // No arrows at the ends: the whole length is the groove.
        if (const auto *b = qstyleoption_cast<const QStyleOptionSlider *>(o)) {
            const bool hor = b->orientation == Qt::Horizontal;
            const int len = hor ? b->rect.width() : b->rect.height();
            const int range = b->maximum - b->minimum;
            const int size = range > 0 ? qBound(qMin(28, len), int(qint64(len) * b->pageStep / (range + b->pageStep)), len) : len;
            const int at = sliderPositionFromValue(b->minimum, b->maximum, b->sliderPosition, len - size, b->upsideDown);
            auto part = [&](int from, int length) {
                const QRect q = hor ? QRect(b->rect.x() + from, b->rect.y(), length, b->rect.height()) : QRect(b->rect.x(), b->rect.y() + from, b->rect.width(), length);
                return visualRect(b->direction, b->rect, q);
            };
            switch (s) {
            case SC_ScrollBarSlider:
                return part(at, size);
            case SC_ScrollBarGroove:
                return b->rect;
            case SC_ScrollBarSubPage:
                return part(0, at);
            case SC_ScrollBarAddPage:
                return part(at + size, len - at - size);
            default:
                return {};
            }
        }
    }
    return QProxyStyle::subControlRect(c, o, s, w);
}

QRect FavorStyle::subElementRect(SubElement e, const QStyleOption *o, const QWidget *w) const
{
    return QProxyStyle::subElementRect(e, o, w);
}

QSize FavorStyle::sizeFromContents(ContentsType ct, const QStyleOption *o, const QSize &s, const QWidget *w) const
{
    QSize z = QProxyStyle::sizeFromContents(ct, o, s, w);
    switch (ct) {
    case CT_PushButton:
        return {z.width() + 8, qMax(z.height(), 30)};
    case CT_ComboBox:
    case CT_LineEdit:
    case CT_SpinBox:
        return {z.width(), qMax(z.height(), 28)};
    case CT_MenuItem:
        if (const auto *m = qstyleoption_cast<const QStyleOptionMenuItem *>(o); m && m->menuItemType == QStyleOptionMenuItem::Separator && m->text.isEmpty()) {
            return {z.width(), 9};
        }
        return {z.width() + 14, qMax(z.height(), 28)};
    case CT_MenuBarItem:
        return {z.width() + 4, qMax(z.height(), 28)};
    case CT_TabBarTab:
        return {z.width() + 6, qMax(z.height(), 30)};
    case CT_ItemViewItem:
        return {z.width(), z.height() + 4};
    case CT_HeaderSection:
        return {z.width(), qMax(z.height(), 26)};
    default:
        return z;
    }
}

int FavorStyle::pixelMetric(PixelMetric m, const QStyleOption *o, const QWidget *w) const
{
    if (m == PM_SmallIconSize && w && w->property("favorSigns").isValid()) {
        return w->property("favorSigns").toInt();
    }
    switch (m) {
    case PM_ScrollBarExtent:
        return 11;
    case PM_ScrollBarSliderMin:
        return 28;
    case PM_ScrollView_ScrollBarOverlap:
    case PM_ScrollView_ScrollBarSpacing:
        return 0;
    case PM_IndicatorWidth:
    case PM_IndicatorHeight:
    case PM_ExclusiveIndicatorWidth:
    case PM_ExclusiveIndicatorHeight:
        return 17;
    case PM_SliderThickness:
    case PM_SliderControlThickness:
        return 22;
    case PM_SliderLength:
        return 16;
    case PM_MenuPanelWidth:
        return 1;
    case PM_MenuVMargin:
        return 5;
    case PM_MenuHMargin:
        return 0;
    case PM_ToolBarItemSpacing:
        return 3;
    case PM_ToolBarItemMargin:
        return 2;
    case PM_ToolBarFrameWidth:
        return 0;
    case PM_ToolBarIconSize:
        return 18;
    case PM_SplitterWidth:
        return 6;
    case PM_ButtonShiftHorizontal:
    case PM_ButtonShiftVertical:
    case PM_TabBarTabShiftVertical:
    case PM_TabBarTabShiftHorizontal:
    case PM_TabBarBaseOverlap:
        return 0;
    default:
        return QProxyStyle::pixelMetric(m, o, w);
    }
}

int FavorStyle::styleHint(StyleHint h, const QStyleOption *o, const QWidget *w, QStyleHintReturn *r) const
{
    switch (h) {
    case SH_ScrollBar_LeftClickAbsolutePosition:
        return 1;
    case SH_ItemView_ShowDecorationSelected:
    case SH_ComboBox_ListMouseTracking:
    case SH_MenuBar_MouseTracking:
    case SH_Menu_MouseTracking:
        return 1;
    case SH_EtchDisabledText:
    case SH_DitherDisabledText:
    case SH_ItemView_ActivateItemOnSingleClick:
        return 0;
    case SH_ToolTip_WakeUpDelay:
        return 450;
    case SH_Menu_SloppySubMenus:
        return 1;
    default:
        return QProxyStyle::styleHint(h, o, w, r);
    }
}
