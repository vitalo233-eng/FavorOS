// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QHash>
#include <QPointer>
#include <QTimer>
#include <QVariantAnimation>
#include <QWidget>
#include "living.h"

class QLabel;
class QLineEdit;
class QPushButton;
class QSlider;
class RenderWidget;

/** One of a few, side by side, with a light that slides to the chosen one. */
class Chips : public QWidget
{
    Q_OBJECT
public:
    explicit Chips(QWidget *parent = nullptr);
    void setChoices(const QStringList &names);
    void setEnabledAt(int i, bool on);
    void setCurrent(int i);
    int current() const { return m_current; }
    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

Q_SIGNALS:
    void chosen(int i);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    QStringList m_names;
    QList<bool> m_on;
    int m_current = 0, m_hover = -1;
    QVariantAnimation m_move;
};

/** What the film is made for: a card for each kind of file. */
class FormatCards : public Living
{
    Q_OBJECT
public:
    struct Card
    {
        QString id, name, about;
    };
    explicit FormatCards(QWidget *parent = nullptr);
    void setCards(const QList<Card> &cards);
    void setCurrent(const QString &id);
    QString current() const { return m_current; }
    bool hasHeightForWidth() const override { return true; }
    int heightForWidth(int w) const override;
    QSize sizeHint() const override;

Q_SIGNALS:
    void chosen(const QString &id);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    QList<Card> m_cards;
    QString m_current;
    int m_hover = -1;
    QRectF place(int i) const;
    int at(const QPointF &p) const;
};

/** The films being made and made: progress, time left, and what can be done with each. */
class RenderQueue : public Living
{
    Q_OBJECT
public:
    explicit RenderQueue(QWidget *parent = nullptr);
    void setSource(RenderWidget *source);
    bool busy() const;

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    enum Button { Play, Folder, Log, Cancel, Remove };
    struct Job
    {
        QString path, note;
        int status = 0;
        int progress = 0;
        QList<Button> buttons;
    };
    QPointer<RenderWidget> m_source;
    QList<Job> m_jobs;
    QHash<QString, QImage> m_pictures; // the frame the film stood on when it was sent here
    double m_run = 0;
    QHash<QString, double> m_shown; // progress as drawn: runs after the real one
    QTimer m_tick;
    int m_hoverJob = -1, m_hoverButton = -1;
    void refresh();
    QRectF place(int i) const;
    QRectF buttonRect(int job, int button) const;
};

/** The Deliver page: a few plain choices over the machinery of the render window, which stays
 *  a button away with everything it can do. */
class Deliver : public QWidget
{
    Q_OBJECT
public:
    explicit Deliver(QWidget *parent = nullptr);
    /// Called when the page opens: the render window is made with the first project.
    void setSource(RenderWidget *source);
    /// Which preset makes this kind of file, with the graphics card or without.
    static QString preset(const QString &format, bool gpu);
    static bool gpuCan(const QString &format);
    void start();
    /// The same choices as by hand, for the checks: 0 automatic, 1 the graphics card, 2 the processor.
    void choose(const QString &format, int encoder, bool marked, const QString &name, int size = 0);

private:
    QPointer<RenderWidget> m_source;
    FormatCards *m_cards;
    QLineEdit *m_name;
    QLineEdit *m_folder;
    Chips *m_size, *m_encoder, *m_range;
    QSlider *m_quality;
    QLabel *m_qualityText, *m_summary, *m_warning;
    QWidget *m_picture, *m_answers;
    QPushButton *m_go;
    QTimer m_watch;
    bool m_reading = false;
    void apply();
    void applyName();
    void follow();
    void chooseFolder();
    bool eventFilter(QObject *o, QEvent *e) override;
    QList<QSize> sizes() const;
};
