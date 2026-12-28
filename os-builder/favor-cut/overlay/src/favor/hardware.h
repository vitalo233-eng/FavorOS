/*
    SPDX-FileCopyrightText: 2026 FavorOS
    SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-KDE-Accepted-GPL
*/
#pragma once
#include <QList>
#include <QSet>
#include <QVariantAnimation>
#include <QWidget>

class Chips;
class QLabel;
class QProcess;
class QPushButton;
class QVBoxLayout;

/** The cores of the processor as numbered keys; a stroke over them switches many. */
class CoreGrid : public QWidget
{
    Q_OBJECT
public:
    explicit CoreGrid(const QList<int> &cores, QWidget *parent = nullptr);
    void setChosen(const QSet<int> &all);
    bool hasHeightForWidth() const override { return true; }
    int heightForWidth(int w) const override;
    QSize sizeHint() const override;

Q_SIGNALS:
    void switched(int core, bool on);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void mouseMoveEvent(QMouseEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    int columns(int w) const;
    QRectF cell(int i) const;
    int at(const QPointF &p) const;
    const QList<int> m_cores;
    QSet<int> m_chosen;
    int m_hover = -1;
    bool m_turnOn = true;
};

/** A graphics card or the neural module: what it is, how fast it is, and its switch. */
class DeviceCard : public QWidget
{
    Q_OBJECT
public:
    DeviceCard(const QString &key, const QString &name, QWidget *parent = nullptr);
    const QString key;
    void setAbout(const QString &about);
    /// Part of the whole power, 0 to 1; below 0: not known.
    void setShare(double share, const QString &text);
    void setOn(bool on);
    bool isOn() const { return m_on; }
    QSize sizeHint() const override { return {420, 74}; }

Q_SIGNALS:
    void toggled(bool on);

protected:
    void paintEvent(QPaintEvent *) override;
    void mousePressEvent(QMouseEvent *) override;
    void enterEvent(QEnterEvent *) override;
    void leaveEvent(QEvent *) override;

private:
    QString m_name, m_about, m_shareText;
    bool m_on = true, m_hover = false;
    double m_share = -1, m_from = 0;
    QVariantAnimation m_flip, m_grow;
};

/** Settings › Hardware: which cores, graphics cards and neural module Favor Cut works with. */
class HardwarePage : public QWidget
{
    Q_OBJECT
public:
    explicit HardwarePage(QWidget *parent = nullptr);
    bool hasChanged() const;
    void save();
    void reload();
    void restoreDefaults();
    /// Holds every thread of this process, and what it starts, to the chosen cores.
    static void applyCores();

Q_SIGNALS:
    void changed();

protected:
    void showEvent(QShowEvent *) override;

private:
    struct State
    {
        QSet<int> cores;
        QSet<QString> off;
        bool npu = true;
        bool operator==(const State &) const = default;
    };
    static State load();
    void ask(bool measure);
    void take(const QByteArray &answer);
    void sync();
    void showShares();

    State m_state;
    QList<int> m_all, m_fast, m_slow;
    QList<CoreGrid *> m_grids;
    Chips *m_quick;
    QLabel *m_count, *m_note;
    QVBoxLayout *m_cardsBox;
    QList<DeviceCard *> m_cards;
    QHash<QString, double> m_speed; // frames a second, of the main effect
    DeviceCard *m_npu;
    QPushButton *m_measure;
    QProcess *m_tool = nullptr;
    bool m_asked = false;
};
