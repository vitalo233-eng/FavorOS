// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QImage>
#include <QString>
#include <QVariantMap>

/** What the start window shows of a film: the picture it was left at, and a few words. */
namespace Favor {
/// The picture of a film, taken when it is saved; empty when there is none.
QString coverOf(const QString &film);
void keepCover(const QString &film, const QImage &picture, const QString &about);
void dropCover(const QString &film);
/// The film that is open now, with the frame its monitor stands on.
void keepCoverOfOpenFilm(const QString &film);
/// "1920 × 1080 · 25 fps · 00:36", and nothing for a film without a picture.
QString aboutOf(const QString &cover);
/// Colours of the program for QML.
QVariantMap colours();
}
