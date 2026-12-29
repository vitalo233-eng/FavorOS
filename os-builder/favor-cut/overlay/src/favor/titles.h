// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <QPixmap>
#include <favor-cut/title.h>
#include <memory>

namespace Favor {
/// The name of a kind of title, for lists.
QString titleName(int look);
/// Puts a title over everything at the playhead: one step for the hand that takes it back.
bool addTitle(const favor::title::Title &title);
/// The clip on the timeline every title is made of; empty when it could not be made.
QString titleClip();
/// A small picture of a kind of title.
QPixmap titlePicture(const favor::title::Title &title, const QSizeF &size, double scale, double at = -1);
}

/** Moving titles as cards. Under the pointer a card plays; it is dragged to the timeline, or put at the playhead by two clicks. */
class TitleCards : public Living
{
    Q_OBJECT
public:
    explicit TitleCards(QWidget *parent = nullptr);
    QRectF card(int i) const { return m_cards.value(i).rect; }
    static QWidget *panel(QWidget *parent);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    void resizeEvent(QResizeEvent *) override;

private:
    struct Card
    {
        favor::title::Title title;
        QString name;
        int group;
        QRectF rect;
        QPixmap still;
        std::shared_ptr<favor::title::Letters> letters;
    };
    void place();
    int at(const QPointF &p) const;
    void drag(int i);
    QList<Card> m_cards;
    QStringList m_groups;
    QList<double> m_heads;
    QPointF m_at{-1, -1}, m_from;
    int m_pressed = -1, m_running = -1, m_flash = -1;
    double m_time = 0;
};
