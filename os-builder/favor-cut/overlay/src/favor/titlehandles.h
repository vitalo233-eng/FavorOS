// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <favor-cut/title.h>
#include <optional>

class VideoWidget;

/** Over the viewer while a moving title is chosen: a frame around its letters. The hand moves it, corners make it larger or
 *  smaller; the middle of the picture and its safe edges hold it a little. */
class TitleHandles : public Living
{
    Q_OBJECT
public:
    /// The one over the viewer of the timeline, made when it is first asked for.
    static TitleHandles *get();
    /// Nothing to be shown without a title.
    void follow(const std::optional<favor::title::Title> &title);
    QRectF box() const;
    bool held() const { return m_part >= 0; }

Q_SIGNALS:
    void changed(const favor::title::Title &title);
    /// Two clicks: the words are to be written.
    void wanted();

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    explicit TitleHandles(VideoWidget *over);
    QRectF picture() const;
    int at(const QPointF &p) const; // 0 the body, 1…4 corners, -1 nothing
    VideoWidget *m_monitor;
    std::optional<favor::title::Title> m_title;
    favor::title::Title m_was;
    favor::title::Letters m_letters;
    QSizeF m_made;
    QPointF m_from;
    int m_part = -1, m_hover = -1;
    double m_guides[2] = {-1, -1}; // where it is held, in hundredths
};
