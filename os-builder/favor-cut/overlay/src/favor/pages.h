// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QString>
class MainWindow;
namespace Favor {
/// The top bar over the panels; the central widget of the window.
void buildFrame(MainWindow *w, QWidget *docks);
/// Puts the panels as the page wants them. What the person moved on a page is kept for this page.
bool openPage(MainWindow *w, const QString &page);
}
