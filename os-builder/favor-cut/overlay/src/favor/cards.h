// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <QPersistentModelIndex>
#include <QPixmap>
#include <QScrollArea>
#include <QVariantAnimation>

class QAbstractItemModel;

/** Effects as cards with a picture of what they do. Under the pointer a card is divided: how it was on the left,
 *  how it becomes on the right. Folders fold away. */
class EffectCards : public Living
{
    Q_OBJECT
public:
    explicit EffectCards(QWidget *parent = nullptr);
    void setModel(QAbstractItemModel *model);
    void setCurrent(const QModelIndex &index);
    /// While something is searched for, nothing is folded.
    void setSearching(bool on);
    int topOf(const QModelIndex &index) const;

Q_SIGNALS:
    void chosen(const QModelIndex &index);
    void wanted(const QModelIndex &index);
    void favorite(const QModelIndex &index);
    void menu(const QModelIndex &index, const QPoint &global);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    void leaveEvent(QEvent *) override;
    void resizeEvent(QResizeEvent *) override;
    void keyPressEvent(QKeyEvent *) override;

private:
    struct Card
    {
        QPersistentModelIndex index;
        QString id, name;
        bool sound = false, loved = false;
        /// A transition: a picture that says where it comes first, or one of the simple ways.
        enum Way { No, Luma, Fade, Slide, Strip } way = No;
        quint64 key = 0;
        QRectF rect;
    };
    struct Folder
    {
        QString name;
        QList<Card> cards;
        bool shut = false;
        quint64 key = 0;
        QRectF head;
        double open = 1;
    };
    void read();
    void place();
    void paintCard(QPainter &p, const Card &c, double seen);
    const Card *cardAt(const QPointF &p) const;
    int headAt(const QPointF &p) const;
    static QRectF starOf(const QRectF &card);
    QPixmap picture(const QString &id);
    /// The way from one picture to the other, at some moment of it.
    QImage between(const Card &c, double at);
    QHash<QString, QImage> m_ways;
    QImage m_first, m_second;
    QAbstractItemModel *m_model = nullptr;
    QList<Folder> m_folders;
    QStringList m_shut;
    QHash<QString, QPixmap> m_pictures;
    QPersistentModelIndex m_current;
    QTimer m_later;
    QPointF m_at{-1, -1}, m_from;
    quint64 m_flash = 0;
    bool m_searching = false, m_pressed = false;
    double m_cardW = 120, m_cardH = 92, m_run = 0, m_runs = 0;
    quint64 m_run_key = 0;
};

/** The place where the cards are rolled, without jumps. */
class SmoothArea : public QScrollArea
{
public:
    explicit SmoothArea(QWidget *parent = nullptr);

protected:
    void wheelEvent(QWheelEvent *) override;

private:
    QVariantAnimation m_go;
    int m_goal = 0;
};
