// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QString>
/// `--screenshots DIR`: pictures of every page into DIR, then the program ends.
void takeShots(const QString &dir, const QSize &size);
