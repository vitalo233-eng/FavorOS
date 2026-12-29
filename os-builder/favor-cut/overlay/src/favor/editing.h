// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <QStringList>

class KActionCollection;
class MainWindow;
class VideoWidget;

/** Ways a clip comes from the media pool onto the timeline, as they are called in Resolve. */
namespace Favor {
enum class Edit { Insert, Overwrite, Replace, OnTop, Append };
/// `clips` as they are dragged: "4", "V4", "4/in/out".
bool edit(Edit how, const QStringList &clips);
/// The clip of the source monitor with its marks, for the keys.
bool edit(MainWindow *w, Edit how);
/// The keys of Resolve where this program has the same action. What the person changed stays.
void takeKeys(MainWindow *w);
}

/** Over the timeline monitor while a clip is dragged to it: where the clip should go. */
class EditOverlay : public Living
{
    Q_OBJECT
public:
    static void install();

protected:
    void paintEvent(QPaintEvent *) override;
    void dragEnterEvent(QDragEnterEvent *) override;
    void dragMoveEvent(QDragMoveEvent *) override;
    void dragLeaveEvent(QDragLeaveEvent *) override;
    void dropEvent(QDropEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    explicit EditOverlay(VideoWidget *over);
    QRectF tile(int i) const;
    void leave();
    void paintSign(QPainter &p, int i, const QRectF &r, const QColor &c, double live);
    VideoWidget *m_monitor;
    int m_hover = -1;
    bool m_open = false;
};
