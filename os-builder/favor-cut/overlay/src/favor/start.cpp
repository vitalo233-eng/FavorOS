// SPDX-License-Identifier: GPL-3.0-or-later
#include "start.h"
#include "core.h"
#include "favortheme.h"
#include "monitor/monitor.h"
#include "monitor/monitormanager.h"
#include "monitor/monitorproxy.h"
#include "profiles/profilemodel.hpp"

#include <KLocalizedString>
#include <QCryptographicHash>
#include <QDir>
#include <QFileInfo>
#include <QImageReader>
#include <QLocale>
#include <QStandardPaths>

namespace Favor {

static QString coverPath(const QString &film)
{
    const QByteArray name = QCryptographicHash::hash(QFileInfo(film).absoluteFilePath().toUtf8(), QCryptographicHash::Sha256).toHex().left(32);
    return QStandardPaths::writableLocation(QStandardPaths::AppDataLocation) + QStringLiteral("/covers/%1.png").arg(QString::fromLatin1(name));
}

QString coverOf(const QString &film)
{
    const QString path = coverPath(film);
    return QFileInfo::exists(path) ? path : QString();
}

void keepCover(const QString &film, const QImage &picture, const QString &about)
{
    if (picture.isNull()) {
        return;
    }
    const QString path = coverPath(film);
    QDir().mkpath(QFileInfo(path).absolutePath());
    QImage small = picture.scaled(480, 480, Qt::KeepAspectRatio, Qt::SmoothTransformation).convertToFormat(QImage::Format_RGB32);
    small.setText(QStringLiteral("About"), about);
    small.save(path);
}

void dropCover(const QString &film)
{
    QFile::remove(coverPath(film));
}

void keepCoverOfOpenFilm(const QString &film)
{
    Monitor *m = pCore->monitorManager() ? pCore->monitorManager()->projectMonitor() : nullptr;
    if (!m || !m->getControllerProxy()) {
        return;
    }
    const auto &profile = pCore->getCurrentProfile();
    const QSize whole(qRound(profile->height() * profile->dar()), profile->height());
    const QSize size = whole.scaled(480, 480, Qt::KeepAspectRatio);
    const int seconds = qRound(pCore->projectDuration() / qMax(1.0, profile->fps()));
    const QString length = seconds >= 3600 ? QStringLiteral("%1:%2:%3").arg(seconds / 3600).arg(seconds / 60 % 60, 2, 10, QLatin1Char('0')).arg(seconds % 60, 2, 10, QLatin1Char('0'))
                                           : QStringLiteral("%1:%2").arg(seconds / 60).arg(seconds % 60, 2, 10, QLatin1Char('0'));
    const QString about = QStringLiteral("%1 × %2 · %3 · %4").arg(profile->width()).arg(profile->height()).arg(i18n("%1 fps", QLocale().toString(profile->fps(), 'g', 4)), length);
    keepCover(film, m->getControllerProxy()->extractFrame(QString(), size.width() & ~1, size.height() & ~1), about);
}

QString aboutOf(const QString &cover)
{
    return cover.isEmpty() ? QString() : QImageReader(cover).text(QStringLiteral("About"));
}

QVariantMap colours()
{
    const Tokens &t = tokens();
    return {{QStringLiteral("window"), t.window},   {QStringLiteral("panel"), t.panel},       {QStringLiteral("raised"), t.raised},
            {QStringLiteral("hover"), t.hover},     {QStringLiteral("press"), t.press},       {QStringLiteral("field"), t.field},
            {QStringLiteral("border"), t.border},   {QStringLiteral("borderStrong"), t.borderStrong},
            {QStringLiteral("text"), t.text},       {QStringLiteral("dim"), t.textDim},       {QStringLiteral("faint"), t.textFaint},
            {QStringLiteral("accent"), t.accent},   {QStringLiteral("onAccent"), t.onAccent}, {QStringLiteral("danger"), t.danger},
            {QStringLiteral("ok"), t.ok},           {QStringLiteral("moves"), t.animations},
            {QStringLiteral("fast"), t.animations ? 160 : 0}, {QStringLiteral("calm"), t.animations ? 320 : 0},  {QStringLiteral("radius"), t.radius}};
}
}
