/*
    SPDX-FileCopyrightText: 2026 FavorOS
    SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-KDE-Accepted-GPL
*/
#include "hardware.h"
#include "deliver.h"
#include "favortheme.h"
#include <KLocalizedString>
#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLabel>
#include <QLocale>
#include <QMouseEvent>
#include <QPainter>
#include <QProcess>
#include <QPushButton>
#include <QSaveFile>
#include <QStandardPaths>
#include <QThread>
#include <QVBoxLayout>
#include <algorithm>
#ifdef Q_OS_LINUX
#include <sched.h>
#endif

static constexpr double CELL = 44, SPACE = 6;

// --- Cores --------------------------------------------------------------------------------------

CoreGrid::CoreGrid(const QList<int> &cores, QWidget *parent)
    : QWidget(parent)
    , m_cores(cores)
{
    setMouseTracking(true);
    setCursor(Qt::PointingHandCursor);
    QSizePolicy s(QSizePolicy::Expanding, QSizePolicy::Fixed);
    s.setHeightForWidth(true);
    setSizePolicy(s);
}

void CoreGrid::setChosen(const QSet<int> &all)
{
    m_chosen = all;
    update();
}

int CoreGrid::columns(int w) const
{
    return qMax(1, qMin(int(m_cores.size()), int((w + SPACE) / (CELL + SPACE))));
}

int CoreGrid::heightForWidth(int w) const
{
    const int rows = (m_cores.size() + columns(w) - 1) / columns(w);
    return int(rows * (34 + SPACE) - SPACE);
}

QSize CoreGrid::sizeHint() const
{
    return {420, heightForWidth(420)};
}

QRectF CoreGrid::cell(int i) const
{
    const int n = columns(width());
    return {(i % n) * (CELL + SPACE), (i / n) * (34 + SPACE), CELL, 34};
}

int CoreGrid::at(const QPointF &p) const
{
    for (int i = 0; i < m_cores.size(); ++i) {
        if (cell(i).contains(p)) {
            return i;
        }
    }
    return -1;
}

void CoreGrid::mousePressEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i >= 0 && e->button() == Qt::LeftButton) {
        m_turnOn = !m_chosen.contains(m_cores[i]);
        Q_EMIT switched(m_cores[i], m_turnOn);
    }
}

void CoreGrid::mouseMoveEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i != m_hover) {
        m_hover = i;
        update();
        if (i >= 0 && (e->buttons() & Qt::LeftButton) && m_chosen.contains(m_cores[i]) != m_turnOn) {
            Q_EMIT switched(m_cores[i], m_turnOn);
        }
    }
}

void CoreGrid::leaveEvent(QEvent *)
{
    m_hover = -1;
    update();
}

void CoreGrid::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    p.setFont(Favor::digitsFont());
    for (int i = 0; i < m_cores.size(); ++i) {
        const QRectF r = cell(i).adjusted(0.5, 0.5, -0.5, -0.5);
        const bool on = m_chosen.contains(m_cores[i]), near = i == m_hover;
        if (on) {
            QLinearGradient g(r.topLeft(), r.bottomLeft());
            g.setColorAt(0, Favor::mix(t.accent, t.raised, near ? 0.55 : 0.42));
            g.setColorAt(1, Favor::mix(t.accent, t.raised, near ? 0.38 : 0.24));
            p.setBrush(g);
        } else {
            p.setBrush(near ? t.hover : t.field);
        }
        p.setPen(QPen(on ? Favor::mix(t.accent, t.raised, 0.8) : near ? t.borderStrong : t.border, 1));
        p.drawRoundedRect(r, 7, 7);
        p.setPen(on ? t.text : t.textFaint);
        p.drawText(r, Qt::AlignCenter, QString::number(m_cores[i] + 1));
    }
}

// --- Devices ------------------------------------------------------------------------------------

DeviceCard::DeviceCard(const QString &key, const QString &name, QWidget *parent)
    : QWidget(parent)
    , key(key)
    , m_name(name)
{
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    setCursor(Qt::PointingHandCursor);
    const bool move = Favor::tokens().animations;
    for (QVariantAnimation *a : {&m_flip, &m_grow}) {
        a->setDuration(move ? (a == &m_flip ? 180 : 600) : 0);
        a->setEasingCurve(QEasingCurve::OutCubic);
        a->setStartValue(a == &m_flip ? 1.0 : 0.0);
        a->setEndValue(a == &m_flip ? 1.0 : 0.0);
        connect(a, &QVariantAnimation::valueChanged, this, [this]() { update(); });
    }
}

void DeviceCard::setAbout(const QString &about)
{
    m_about = about;
    update();
}

void DeviceCard::setShare(double share, const QString &text)
{
    m_shareText = text;
    if (!qFuzzyCompare(2 + share, 2 + m_share)) {
        m_grow.stop();
        m_grow.setStartValue(qMax(0., m_share));
        m_grow.setEndValue(qMax(0., share));
        m_share = share;
        m_grow.start();
    }
    update();
}

void DeviceCard::setOn(bool on)
{
    if (on == m_on) {
        return;
    }
    const double from = m_flip.currentValue().toDouble();
    m_on = on;
    m_flip.stop();
    m_flip.setStartValue(from);
    m_flip.setEndValue(on ? 1.0 : 0.0);
    m_flip.start();
}

void DeviceCard::mousePressEvent(QMouseEvent *e)
{
    if (e->button() == Qt::LeftButton) {
        setOn(!m_on);
        Q_EMIT toggled(m_on);
    }
}

void DeviceCard::enterEvent(QEnterEvent *)
{
    m_hover = true;
    update();
}

void DeviceCard::leaveEvent(QEvent *)
{
    m_hover = false;
    update();
}

void DeviceCard::paintEvent(QPaintEvent *)
{
    const auto &t = Favor::tokens();
    const double on = isEnabled() ? m_flip.currentValue().toDouble() : 0;
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const QRectF r = QRectF(rect()).adjusted(0.5, 0.5, -0.5, -0.5);
    QLinearGradient g(r.topLeft(), r.bottomRight());
    g.setColorAt(0, Favor::mix(t.accent, m_hover && isEnabled() ? t.hover : t.raised, 0.16 * on));
    g.setColorAt(1, m_hover && isEnabled() ? t.hover : t.raised);
    p.setBrush(g);
    p.setPen(QPen(Favor::mix(t.accent, t.border, 0.6 * on), 1));
    p.drawRoundedRect(r, t.radius + 2, t.radius + 2);

    // The switch.
    const QRectF s(r.right() - 16 - 40, r.center().y() - 11, 40, 22);
    p.setPen(QPen(on > 0.5 ? t.accent : t.borderStrong, 1));
    p.setBrush(Favor::mix(t.accent, t.field, on));
    p.drawRoundedRect(s, 11, 11);
    p.setPen(Qt::NoPen);
    p.setBrush(isEnabled() ? QColor(0xF1F2F6) : t.textFaint);
    p.drawEllipse(QPointF(s.left() + 11 + 18 * on, s.center().y()), 7.5, 7.5);

    const double left = r.left() + 16, right = s.left() - 16;
    QFont f = font();
    f.setWeight(QFont::DemiBold);
    p.setFont(f);
    p.setPen(isEnabled() ? t.text : t.textDim);
    const bool bar = m_share >= 0 && isEnabled();
    const double y = bar ? r.top() + 10 : r.center().y() - 20;
    p.drawText(QRectF(left, y, right - left, 20), Qt::AlignVCenter | Qt::AlignLeft, QFontMetrics(f).elidedText(m_name, Qt::ElideRight, int(right - left)));
    p.setFont(Favor::smallFont());
    p.setPen(t.textDim);
    const QString about = bar && !m_shareText.isEmpty() ? m_shareText : m_about;
    p.drawText(QRectF(left, y + 20, right - left, 18), Qt::AlignVCenter | Qt::AlignLeft, p.fontMetrics().elidedText(about, Qt::ElideRight, int(right - left)));
    if (bar) {
        const QRectF track(left, r.bottom() - 15, right - left, 4);
        p.setPen(Qt::NoPen);
        p.setBrush(t.field);
        p.drawRoundedRect(track, 2, 2);
        p.setBrush(Favor::mix(t.accent, t.textFaint, on));
        p.drawRoundedRect(QRectF(track.topLeft(), QSizeF(qMax(4., track.width() * m_grow.currentValue().toDouble()), 4)), 2, 2);
    }
}

// --- The page -----------------------------------------------------------------------------------

static QString file()
{
    const QString other = qEnvironmentVariable("FAVOR_CUT_HARDWARE");
    return other.isEmpty() ? QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation) + QStringLiteral("/favor-cut-hardware") : other;
}

/// "0-15,24" as the kernel writes it.
static QList<int> range(const QString &path)
{
    QList<int> r;
    QFile f(path);
    if (f.open(QIODevice::ReadOnly)) {
        for (const QString &part : QString::fromLatin1(f.readAll()).trimmed().split(QLatin1Char(','), Qt::SkipEmptyParts)) {
            const int from = part.section(QLatin1Char('-'), 0, 0).toInt(), to = part.section(QLatin1Char('-'), -1).toInt();
            for (int i = from; i <= to; ++i) {
                r << i;
            }
        }
    }
    return r;
}

static QList<int> cpus()
{
    QList<int> r = range(QStringLiteral("/sys/devices/system/cpu/online"));
    for (int i = 0; r.isEmpty() && i < QThread::idealThreadCount(); ++i) {
        r << i;
    }
    return r;
}

/// The strongest cores of a processor that has several kinds; all of them when it has one kind.
static QList<int> fastOnes(const QList<int> &all)
{
    QList<int> r = range(QStringLiteral("/sys/devices/cpu_core/cpus")); // Intel
    if (!r.isEmpty()) {
        return r;
    }
    QHash<int, int> power;
    int low = INT_MAX;
    for (int cpu : all) {
        const QString base = QStringLiteral("/sys/devices/system/cpu/cpu%1/").arg(cpu);
        for (const char *name : {"cpu_capacity", "cpufreq/cpuinfo_max_freq"}) {
            QFile f(base + QLatin1String(name));
            if (f.open(QIODevice::ReadOnly)) {
                power[cpu] = f.readAll().trimmed().toInt();
                break;
            }
        }
        low = qMin(low, power.value(cpu));
    }
    for (int cpu : all) {
        // Cores of one kind differ a little in their top speed; another kind differs a lot.
        if (power.value(cpu) > low * 1.25) {
            r << cpu;
        }
    }
    return r.isEmpty() ? all : r;
}

HardwarePage::State HardwarePage::load()
{
    State s;
    const QList<int> all = cpus();
    QFile f(file());
    if (f.open(QIODevice::ReadOnly)) {
        for (const QString &line : QString::fromUtf8(f.readAll()).split(QLatin1Char('\n'))) {
            const QString key = line.section(QLatin1Char('='), 0, 0);
            for (const QString &v : line.section(QLatin1Char('='), 1).split(QLatin1Char(','), Qt::SkipEmptyParts)) {
                if (key == QLatin1String("cpus") && all.contains(v.toInt())) {
                    s.cores << v.toInt();
                } else if (key == QLatin1String("gpus-off")) {
                    s.off << v;
                } else if (key == QLatin1String("npu")) {
                    s.npu = v != QLatin1String("0");
                }
            }
        }
    }
    if (s.cores.isEmpty()) {
        s.cores = QSet<int>(all.begin(), all.end());
    }
    return s;
}

void HardwarePage::applyCores()
{
#ifdef Q_OS_LINUX
    static bool held = false;
    const State s = load();
    const bool all = s.cores.size() == cpus().size();
    if (all && !held) {
        return; // leave what the system decided
    }
    held = !all;
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int c : s.cores) {
        if (c < CPU_SETSIZE) {
            CPU_SET(c, &set);
        }
    }
    for (const QString &task : QDir(QStringLiteral("/proc/self/task")).entryList(QDir::Dirs | QDir::NoDotAndDotDot)) {
        sched_setaffinity(task.toInt(), sizeof set, &set);
    }
#endif
}

static QLabel *heading(const QString &text, QWidget *parent)
{
    auto *l = new QLabel(text, parent);
    QFont f = l->font();
    f.setPointSizeF(f.pointSizeF() * 1.15);
    f.setWeight(QFont::DemiBold);
    l->setFont(f);
    return l;
}

static QLabel *small(const QString &text, QWidget *parent)
{
    auto *l = new QLabel(text, parent);
    l->setFont(Favor::smallFont());
    l->setWordWrap(true);
    QPalette p = l->palette();
    p.setColor(QPalette::WindowText, Favor::tokens().textDim);
    l->setPalette(p);
    return l;
}

HardwarePage::HardwarePage(QWidget *parent)
    : QWidget(parent)
    , m_state(load())
    , m_all(cpus())
    , m_fast(fastOnes(m_all))
{
    for (int c : m_all) {
        if (!m_fast.contains(c)) {
            m_slow << c;
        }
    }
    auto *box = new QVBoxLayout(this);
    box->setSpacing(8);

    auto *top = new QHBoxLayout;
    top->addWidget(heading(i18nc("settings", "Processor"), this));
    top->addStretch();
    top->addWidget(m_count = small({}, this));
    m_count->setWordWrap(false);
    box->addLayout(top);
    m_quick = new Chips(this);
    QStringList ways{i18nc("processor cores", "All Cores")};
    if (!m_slow.isEmpty()) {
        ways << i18nc("processor cores", "Fast") << i18nc("processor cores", "Economical");
    } else {
        ways << i18nc("processor cores", "Half");
    }
    ways << i18nc("processor cores", "Custom");
    m_quick->setChoices(ways);
    box->addWidget(m_quick);
    const auto grid = [&](const QString &name, const QList<int> &cores) {
        if (!name.isEmpty()) {
            box->addWidget(small(name, this));
        }
        auto *g = new CoreGrid(cores, this);
        connect(g, &CoreGrid::switched, this, [this](int core, bool on) {
            if (on) {
                m_state.cores << core;
            } else if (m_state.cores.size() > 1) { // something has to work
                m_state.cores.remove(core);
            }
            sync();
        });
        m_grids << g;
        box->addWidget(g);
    };
    if (m_slow.isEmpty()) {
        grid({}, m_all);
    } else {
        grid(i18nc("processor cores", "Fast cores"), m_fast);
        grid(i18nc("processor cores", "Economical cores"), m_slow);
    }
    connect(m_quick, &Chips::chosen, this, [this](int i) {
        const QList<int> pick = i == 0 ? m_all : m_slow.isEmpty() ? (i == 1 ? m_all.mid(0, qMax(1, int(m_all.size()) / 2)) : QList<int>())
                                               : (i == 1 ? m_fast : i == 2 ? m_slow : QList<int>());
        if (!pick.isEmpty()) {
            m_state.cores = QSet<int>(pick.begin(), pick.end());
        }
        sync();
    });

    box->addSpacing(14);
    auto *cards = new QHBoxLayout;
    cards->addWidget(heading(i18nc("settings", "Graphics Cards"), this));
    cards->addStretch();
    cards->addWidget(m_measure = new QPushButton(i18nc("@action:button", "Measure Speed"), this));
    connect(m_measure, &QPushButton::clicked, this, [this]() { ask(true); });
    box->addLayout(cards);
    box->addLayout(m_cardsBox = new QVBoxLayout);
    m_cardsBox->setSpacing(8);
    box->addWidget(m_note = small(i18n("Looking for graphics cards…"), this));

    box->addSpacing(14);
    box->addWidget(heading(i18nc("settings", "Neural Module"), this));
    m_npu = new DeviceCard(QStringLiteral("npu"), i18n("NPU"), this);
    m_npu->setOn(false);
    m_npu->setEnabled(false);
    m_npu->setAbout(i18n("Not found in this device: neural effects run on the graphics cards."));
    connect(m_npu, &DeviceCard::toggled, this, [this](bool on) {
        m_state.npu = on;
        sync();
    });
    box->addWidget(m_npu);
    box->addStretch();
    sync();
}

void HardwarePage::showEvent(QShowEvent *e)
{
    QWidget::showEvent(e);
    if (!m_asked) {
        m_asked = true;
        ask(false);
    }
}

/// In a process of its own: a driver that fails there does not take the film with it.
void HardwarePage::ask(bool measure)
{
    if (m_tool) {
        return;
    }
    m_tool = new QProcess(this);
    QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
    env.insert(QStringLiteral("FAVOR_CUT_HARDWARE"), QStringLiteral("/dev/null")); // all of them, also those that are off
    m_tool->setProcessEnvironment(env);
    m_tool->setProgram(QCoreApplication::applicationDirPath() + QStringLiteral("/favor-cut-hardware"));
    if (measure) {
        m_tool->setArguments({QStringLiteral("measure"), QStringLiteral("640"), QStringLiteral("360")});
        m_measure->setEnabled(false);
        m_measure->setText(i18nc("@action:button", "Measuring…"));
    }
    connect(m_tool, &QProcess::finished, this, [this]() {
        const QByteArray answer = m_tool->readAllStandardOutput();
        m_tool->deleteLater();
        m_tool = nullptr;
        m_measure->setEnabled(true);
        m_measure->setText(i18nc("@action:button", "Measure Speed"));
        take(answer);
    });
    connect(m_tool, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart) {
            m_tool->deleteLater();
            m_tool = nullptr;
            take({});
        }
    });
    m_tool->start(QIODevice::ReadOnly);
}

void HardwarePage::take(const QByteArray &answer)
{
    const QJsonObject o = QJsonDocument::fromJson(answer.mid(qMax(0, answer.indexOf("{\"gpus\"")))).object();
    const QJsonArray gpus = o.value(QLatin1String("gpus")).toArray();
    for (const QJsonValue &v : gpus) {
        const QJsonObject g = v.toObject();
        const QString key = g.value(QLatin1String("key")).toString();
        auto it = std::find_if(m_cards.begin(), m_cards.end(), [&](const DeviceCard *c) { return c->key == key; });
        DeviceCard *card = it != m_cards.end() ? *it : nullptr;
        if (!card) {
            card = new DeviceCard(key, g.value(QLatin1String("name")).toString(), this);
            const double gb = g.value(QLatin1String("memory")).toDouble() / 1024;
            card->setAbout(g.value(QLatin1String("discrete")).toBool() ? i18nc("graphics card", "Separate card · %1 GB of its own memory", QLocale().toString(gb, 'f', 0))
                                                                       : i18nc("graphics card", "Built into the processor"));
            connect(card, &DeviceCard::toggled, this, [this, key](bool on) {
                if (on) {
                    m_state.off.remove(key);
                } else {
                    m_state.off << key;
                }
                sync();
            });
            m_cards << card;
            m_cardsBox->addWidget(card);
        }
        if (g.value(QLatin1String("fine")).toDouble() > 0) {
            m_speed[key] = 1000 / g.value(QLatin1String("fine")).toDouble();
        }
    }
    m_measure->setVisible(!m_cards.isEmpty());
    const QString npu = o.value(QLatin1String("npu")).toObject().value(QLatin1String("name")).toString();
    if (!npu.isEmpty()) {
        m_npu->setEnabled(true);
        m_npu->setAbout(i18n("%1 · takes neural effects, the graphics cards stay free", npu));
    }
    sync();
}

void HardwarePage::showShares()
{
    double all = 0;
    for (const DeviceCard *c : std::as_const(m_cards)) {
        all += c->isOn() ? m_speed.value(c->key) : 0;
    }
    for (DeviceCard *c : std::as_const(m_cards)) {
        const double fps = m_speed.value(c->key);
        if (fps <= 0) {
            continue;
        }
        const double share = c->isOn() && all > 0 ? fps / all : 0;
        c->setShare(share, i18nc("speed of a graphics card; %2 is a percentage", "Super Scale from 360p to 1440p: %1 frames per second · takes %2% of the work",
                                 QLocale().toString(fps, 'f', fps < 10 ? 1 : 0), QLocale().toString(share * 100, 'f', share > 0 && share < 0.1 ? 1 : 0)));
    }
}

void HardwarePage::sync()
{
    for (CoreGrid *g : std::as_const(m_grids)) {
        g->setChosen(m_state.cores);
    }
    const auto same = [this](const QList<int> &l) { return m_state.cores == QSet<int>(l.begin(), l.end()); };
    m_quick->setCurrent(same(m_all) ? 0
                        : m_slow.isEmpty() ? (same(m_all.mid(0, qMax(1, int(m_all.size()) / 2))) ? 1 : 2)
                                           : (same(m_fast) ? 1 : same(m_slow) ? 2 : 3));
    m_count->setText(i18nc("chosen processor cores", "%1 of %2", m_state.cores.size(), m_all.size()));
    int on = 0;
    for (DeviceCard *c : std::as_const(m_cards)) {
        c->setOn(!m_state.off.contains(c->key));
        on += c->isOn();
    }
    m_npu->setOn(m_npu->isEnabled() && m_state.npu);
    if (m_asked && !m_tool) {
        m_note->setText(m_cards.isEmpty() ? i18n("No graphics card that can compute was found: neural effects will only be drawn when the film is exported.")
                        : on == 0         ? i18n("All cards are switched off: neural effects will only be drawn when the film is exported.")
                        : on > 1          ? i18n("The work is shared by itself: every card gets as many frames as it can finish in time.")
                                          : i18n("Neural effects run on this card."));
    }
    showShares();
    Q_EMIT changed();
}

bool HardwarePage::hasChanged() const
{
    return !(m_state == load());
}

void HardwarePage::reload()
{
    m_state = load();
    sync();
}

void HardwarePage::restoreDefaults()
{
    m_state = State();
    m_state.cores = QSet<int>(m_all.begin(), m_all.end());
    sync();
}

void HardwarePage::save()
{
    if (!hasChanged()) {
        return;
    }
    QStringList cores;
    if (m_state.cores.size() < m_all.size()) {
        QList<int> l(m_state.cores.begin(), m_state.cores.end());
        std::sort(l.begin(), l.end());
        for (int c : std::as_const(l)) {
            cores << QString::number(c);
        }
    }
    QStringList off(m_state.off.begin(), m_state.off.end());
    off.sort();
    QDir().mkpath(QFileInfo(file()).path());
    QSaveFile f(file());
    if (f.open(QIODevice::WriteOnly)) {
        f.write(QStringLiteral("cpus=%1\ngpus-off=%2\nnpu=%3\n").arg(cores.join(QLatin1Char(',')), off.join(QLatin1Char(','))).arg(m_state.npu ? 1 : 0).toUtf8());
        f.commit();
    }
    applyCores();
}
