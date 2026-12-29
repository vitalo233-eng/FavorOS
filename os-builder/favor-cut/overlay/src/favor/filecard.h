// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "living.h"

#include <QImage>
#include <memory>

class ProjectClip;

/** What a file of the media pool is: its picture, that runs under the pointer, its facts, stars and colours.
 *  The second tab gives way to the effects below. */
class FileCard : public Living
{
    Q_OBJECT
public:
    explicit FileCard(QWidget *parent = nullptr);
    /// Nothing for an empty name.
    void setClip(const QString &bin);
    bool effectsShown() const { return m_effects; }
    void setEffects(bool on);
    QRectF picture() const;
    QRectF star(int i) const;

Q_SIGNALS:
    void tabChanged();

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    void resizeEvent(QResizeEvent *) override;

private:
    struct Fact
    {
        QString value, label;
        bool wide = false;
        bool operator==(const Fact &) const = default;
    };
    struct Tag
    {
        QString colour, name;
        bool on;
        bool operator==(const Tag &) const = default;
    };
    std::shared_ptr<ProjectClip> clip() const;
    void read();
    void ask();
    void refit();
    QRectF tab(int i) const;
    QRectF dot(int i) const;
    QRectF fact(int i) const;
    QRectF folder() const;
    QString m_bin, m_name, m_place;
    QList<Fact> m_facts;
    QList<Tag> m_tags;
    QImage m_still, m_running;
    int m_frame = -1, m_shown = -1, m_length = 0, m_stars = 0, m_round = 0;
    bool m_effects = false, m_asking = false, m_moves = false;
    QPointF m_at{-1, -1};
    QTimer m_watch;
};
