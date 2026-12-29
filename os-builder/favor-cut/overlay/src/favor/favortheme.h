// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QColor>
#include <QFont>
#include <QString>

class QApplication;
class QPainter;
class QRectF;
class QStyle;

/** Colours of Favor Cut: the dark navy of FavorOS with the accent of the person, calmer around
 *  the picture, so that it does not deceive the eye when colours are graded. */
namespace Favor {
struct Tokens
{
    QColor window, panel, raised, hover, press, field, border, borderStrong;
    QColor text, textDim, textFaint, accent, onAccent, ok, warn, danger;
    bool animations = true;
    int radius = 8;
};
/// Read once from the settings of FavorOS (the person's own file, else the shared one).
const Tokens &tokens();
QColor mix(const QColor &a, const QColor &b, double ofA);
/// The style of the program; docks make their own copies of it.
QStyle *createStyle();
/// Small text of labels, and numbers that do not jump while they run.
QFont smallFont();
QFont digitsFont(double more = 0);
/// One line in a narrow place: a long word of another language gets smaller first, and is cut only after that.
void fitText(QPainter &p, const QRectF &r, int flags, const QString &text);
/// A folder in the middle of a tile; `up` from 0 to 1 opens it a little.
void paintFolder(QPainter &p, const QRectF &tile, double up);
/// Before the first window: colour scheme, font, style.
void apply(QApplication &app);
}
