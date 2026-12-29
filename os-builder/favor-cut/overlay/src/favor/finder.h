// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "cards.h"
#include "living.h"

#include <QFileSystemWatcher>
#include <QImage>
#include <QMutex>
#include <QThread>
#include <QUrl>
#include <QWaitCondition>

class QPushButton;
class QLineEdit;

/** Takes frames out of films, one after another, away from the window. What the pointer asks for goes first. */
class Peeks : public QThread
{
    Q_OBJECT
public:
    explicit Peeks(QObject *parent = nullptr);
    ~Peeks() override;
    /// `part`: how far into the film, less than zero for the picture of the file.
    void want(const QString &file, double part);
    void forgetWaiting();

Q_SIGNALS:
    void ready(const QString &file, double part, const QImage &image, double seconds);

protected:
    void run() override;

private:
    QMutex m_mutex;
    QWaitCondition m_wake;
    QStringList m_files;
    QString m_now;
    double m_part = -1;
    bool m_stop = false;
};

/** Where to look: folders of the person, disks, and the folders they keep at hand. */
class FinderPlaces : public Living
{
    Q_OBJECT
public:
    explicit FinderPlaces(QWidget *parent = nullptr);
    void setCurrent(const QString &path);
    void keep(const QString &path, bool on);
    bool kept(const QString &path) const { return m_kept.contains(path); }

Q_SIGNALS:
    void chosen(const QString &path);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;
    void contextMenuEvent(QContextMenuEvent *) override;
    void showEvent(QShowEvent *) override;

private:
    struct Place
    {
        QString name, path;
        int sign;
        bool head = false;
        QRectF rect;
    };
    void read();
    int at(const QPointF &p) const;
    QList<Place> m_places;
    QStringList m_kept;
    QString m_current;
    QPointF m_at{-1, -1};
    QTimer m_again;
};

/** The way to the folder, every step of it to be clicked. */
class FinderPath : public Living
{
    Q_OBJECT
public:
    explicit FinderPath(QWidget *parent = nullptr);
    void setPath(const QString &path);
    QSize sizeHint() const override { return {200, 32}; }

Q_SIGNALS:
    void chosen(const QString &path);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    struct Step
    {
        QString name, path;
        QRectF rect;
    };
    QList<Step> m_steps;
    QPointF m_at{-1, -1};
};

/** Folders and films of one folder as big pictures; under the pointer a film is run through. */
class FinderFiles : public Living
{
    Q_OBJECT
public:
    enum Kind { Folder, Film, Sound, Picture };
    struct File
    {
        QString name, path;
        Kind kind;
        quint64 key = 0;
        QRectF rect;
        bool chosen = false, there = false; // in the media pool already
    };
    explicit FinderFiles(QWidget *parent = nullptr);
    void setFiles(const QList<File> &files, bool other);
    void setSearch(const QString &text);
    QList<QUrl> chosen() const;
    void chooseAll();
    void markThere();
    double wanted() const { return m_wanted; }
    bool scrub(const QString &file, double part); // for the check

Q_SIGNALS:
    void opened(const QString &folder);
    void wantedInPool(const QList<QUrl> &files);
    void choiceChanged(int many);
    void upWanted();
    void keepWanted(const QString &folder);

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
    void wheelEvent(QWheelEvent *) override;

private:
    struct Known
    {
        QImage image;
        double seconds = 0;
    };
    void place();
    void paintFile(QPainter &p, const File &f);
    void choose(int i, Qt::KeyboardModifiers keys);
    void tell();
    int at(const QPointF &p) const;
    void drag();
    QList<File> m_all, m_files;
    QHash<QString, Known> m_known;
    QSet<QString> m_asked;
    QString m_search, m_scrubbed;
    QImage m_frame;
    double m_part = 0, m_wanted = 150, m_run = 0;
    int m_last = -1;
    quint64 m_flash = 0;
    QPointF m_at{-1, -1}, m_from;
    bool m_pressed = false, m_loosen = false;
    Peeks m_peeks;
};

/** The media browser of the Media page. */
class Finder : public QWidget
{
    Q_OBJECT
public:
    explicit Finder(QWidget *parent = nullptr);
    QUrl url() const { return QUrl::fromLocalFile(m_path); }
    void setUrl(const QUrl &url);
    FinderFiles *files() const { return m_files; }

protected:
    void showEvent(QShowEvent *) override;
    void mousePressEvent(QMouseEvent *) override;

private:
    void go(const QString &path, bool remember = true);
    void back();
    void up();
    void read(bool other);
    void add(const QList<QUrl> &urls);
    QString m_path;
    QStringList m_past;
    FinderPlaces *m_places;
    FinderPath *m_way;
    FinderFiles *m_files;
    SmoothArea *m_area;
    QLineEdit *m_search;
    QPushButton *m_add;
    QFileSystemWatcher m_watch;
    QTimer m_again;
    int m_serial = 0;
    bool m_read = false;
};
