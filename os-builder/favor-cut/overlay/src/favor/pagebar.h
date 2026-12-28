// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QString>
#include <QVariantAnimation>
#include <QWidget>

/** The pages of the work in the middle of the bottom bar: media, cut, effects, colour, sound,
 *  delivery. A light under the name moves from page to page. */
class PageBar : public QWidget
{
    Q_OBJECT
public:
    explicit PageBar(QWidget *parent = nullptr);
    void setPages(const QList<QPair<QString, QString>> &pages, const QString &current);
    QString current() const;
    void setCurrent(const QString &id);
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

Q_SIGNALS:
    void chosen(const QString &id);

protected:
    void paintEvent(QPaintEvent *) override;
    void mouseMoveEvent(QMouseEvent *e) override;
    void mousePressEvent(QMouseEvent *e) override;
    void leaveEvent(QEvent *) override;

private:
    struct Page
    {
        QString id, name;
        int x = 0, width = 0;
    };
    QList<Page> m_pages;
    int m_current = -1, m_hover = -1;
    QVariantAnimation m_move;
    int at(const QPoint &p) const;
    void place();
    void drawIcon(QPainter &p, const QString &id, const QRectF &box, const QColor &c) const;
};
