// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <QList>
#include <QWidget>
#include <kddockwidgets/DockWidget.h>

class QLabel;
class QToolButton;

/** The line above the panels: what is shown on the left, the name of the project in the middle,
 *  mixer, scopes, inspector and export on the right. */
class TopBar : public QWidget
{
    Q_OBJECT
public:
    explicit TopBar(QWidget *parent = nullptr);
    /// `icon` is one of the names drawn by `drawIcon`.
    void addPanel(const QString &icon, const QString &name, KDDockWidgets::QtWidgets::DockWidget *dock, bool right);
    QToolButton *addExport(const QString &name);
    void setProject(const QString &name, bool modified);

protected:
    void paintEvent(QPaintEvent *) override;
    void resizeEvent(QResizeEvent *) override;

private:
    QWidget *m_left, *m_right;
    QLabel *m_project;
};
