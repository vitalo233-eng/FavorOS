// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "gradestack.h"
#include "living.h"

class QLineEdit;
class QVariantAnimation;

/** The colour nodes of the clip, joined in the order the picture goes through them. */
class NodeGraph : public Living
{
    Q_OBJECT
public:
    explicit NodeGraph(QWidget *parent = nullptr);
    QSize sizeHint() const override { return {520, 300}; }
    QSize minimumSizeHint() const override { return {220, 130}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    bool eventFilter(QObject *, QEvent *) override;

private:
    using Item = GradeStack::Item;
    QSizeF cell() const;
    QRectF where(int i, int count) const;
    int nodeAt(const QPointF &p) const;
    QRectF button(int i) const;
    void pictures();
    void rename(int i);
    QHash<const void *, QImage> m_pictures;
    QString m_drawn; // what the pictures were made of
    int m_hover = -1, m_press = -1, m_button = -1;
    bool m_dragging = false;
    QPointF m_from, m_by;
    double m_zoom = 1, m_flow = 0, m_pulse = 0;
    QLineEdit *m_name;
    int m_naming = -1;
};

/** All clips of the timeline in a row, with the picture they have after their nodes. */
/** The time of the clip being coloured: the keys of the current node, where its window follows something, the playhead. */
class KeyLane : public Living
{
    Q_OBJECT
public:
    explicit KeyLane(QWidget *parent = nullptr);
    QSize sizeHint() const override { return {900, 30}; }
    QSize minimumSizeHint() const override { return {200, 30}; }
    enum Part { None, Before, Key, After, Back, Stop, Ahead, Lane, Clear };
    QRectF place(Part part) const;
    double xOf(double frame) const;

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseReleaseEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    bool event(QEvent *) override;

private:
    Part at(const QPointF &p) const;
    int frameAt(double x) const;
    int keyAt(const QPointF &p) const;
    bool can(Part part) const;
    Part m_hover = None, m_press = None;
    int m_key = -1, m_to = -1; // being moved
    QPointF m_at{-1, -1};
    QString m_told;
    double m_run = 0;
};

class ClipStrip : public Living
{
    Q_OBJECT
public:
    explicit ClipStrip(QWidget *parent = nullptr);
    QSize sizeHint() const override { return {900, 126}; }
    QSize minimumSizeHint() const override { return {200, 104}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;

    void resizeEvent(QResizeEvent *) override;

private:
    /// Above the lane of keys.
    double tall() const { return m_lane->isHidden() ? height() : height() - m_lane->height(); }
    KeyLane *m_lane;
    struct Clip
    {
        int id, position, frame;
        QString track, bin, name;
        QStringList grade;
        bool operator==(const Clip &) const = default;
    };
    void read();
    QImage picture(const Clip &c);
    double step() const;
    int clipAt(const QPointF &p) const;
    QList<Clip> m_clips;
    QHash<QString, QImage> m_plain; // by clip and frame
    QHash<QString, QImage> m_graded; // the same and the nodes
    QSet<QString> m_asked;
    QTimer m_watch;
    double m_scroll = 0;
    int m_hover = -1, m_shown = -1;
};

/** Looks made ready and stills of the person: each card shows the picture of the monitor with this grade. */
class Gallery : public Living
{
    Q_OBJECT
public:
    explicit Gallery(QWidget *parent = nullptr);
    QSize sizeHint() const override { return {300, 300}; }
    QSize minimumSizeHint() const override { return {150, 130}; }

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void mouseDoubleClickEvent(QMouseEvent *) override;
    void wheelEvent(QWheelEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    void dragEnterEvent(QDragEnterEvent *) override;
    void dragLeaveEvent(QDragLeaveEvent *) override;
    void dropEvent(QDropEvent *) override;

public:
    /// For the checks: files as if dropped, a tab, a card.
    void show(int tab);
    void take(const QStringList &files);
    int count() const { return int(m_cards[m_tab].size()); }
    void useCard(int i) { use(m_cards[m_tab].at(i)); }

private:
    struct Card
    {
        QString name;
        QStringList grade;
        QString file; // of a still
        QImage picture;
    };
    void load();
    void grab();
    void askTables();
    void picturesOfLooks();
    void use(const Card &c);
    QList<Card> &cards() { return m_cards[m_tab]; }
    QRectF tabRect(int i) const;
    QRectF grabRect() const;
    QRectF cardRect(int i) const;
    int cardAt(const QPointF &p) const;
    double full() const;
    static constexpr int TABS = 3; // looks, tables of colours, stills
    QList<Card> m_cards[TABS];
    int m_tab = 0, m_hover = -1;
    double m_scroll = 0;
    QPointF m_at;
    qint64 m_source[TABS] = {0, 0, 0};
    bool m_over = false; // files are held above
};
