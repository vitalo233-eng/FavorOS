// SPDX-License-Identifier: GPL-3.0-or-later
#include "finder.h"
#include "bin/bin.h"
#include "bin/projectitemmodel.h"
#include "core.h"
#include "doc/kthumb.h"
#include "mainwindow.h"

#include <mlt++/MltProducer.h>
#include <mlt++/MltProfile.h>

#include <KConfigGroup>
#include <KLocalizedString>
#include <KSharedConfig>
#include <QApplication>
#include <QCollator>
#include <QContextMenuEvent>
#include <QDir>
#include <QDrag>
#include <QHBoxLayout>
#include <QImageReader>
#include <QLineEdit>
#include <QMenu>
#include <QMimeData>
#include <QMimeDatabase>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QPointer>
#include <QPushButton>
#include <QScrollBar>
#include <QStandardPaths>
#include <QToolButton>
#include <QtConcurrent/QtConcurrentRun>

static constexpr double GAP = 10, NAME = 24;
enum : quint64 { HOVER = 1ull << 40, CHOSEN = 2ull << 40, BORN = 3ull << 40, SHOWN = 4ull << 40, THERE = 5ull << 40, FLASH = 6ull << 40, LINE = 7ull << 40 };
enum Sign { House, FilmSign, PictureSign, Note, Arrow, Desk, Disk, FolderSign };

static KConfigGroup settings()
{
    return KSharedConfig::openConfig()->group(QStringLiteral("FavorFinder"));
}

static QString clock(double seconds)
{
    const int s = qRound(seconds);
    return s >= 3600 ? QStringLiteral("%1:%2:%3").arg(s / 3600).arg(s / 60 % 60, 2, 10, QLatin1Char('0')).arg(s % 60, 2, 10, QLatin1Char('0'))
                     : QStringLiteral("%1:%2").arg(s / 60).arg(s % 60, 2, 10, QLatin1Char('0'));
}

static void paintSign(QPainter &p, const QRectF &r, int sign, const QColor &c)
{
    p.save();
    p.translate(r.topLeft());
    p.scale(r.width() / 20, r.height() / 20);
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(c, 1.6, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    QPainterPath q;
    switch (sign) {
    case House:
        q.addPolygon(QPolygonF({{3, 9.5}, {10, 3.5}, {17, 9.5}}));
        q.addPolygon(QPolygonF({{5, 8.5}, {5, 16.5}, {15, 16.5}, {15, 8.5}}));
        break;
    case FilmSign:
        q.addRoundedRect(QRectF(2.5, 4.5, 15, 11), 2, 2);
        q.addPolygon(QPolygonF({{8.5, 7.8}, {12, 10}, {8.5, 12.2}, {8.5, 7.8}}));
        break;
    case PictureSign:
        q.addRoundedRect(QRectF(2.5, 4, 15, 12), 2, 2);
        q.addPolygon(QPolygonF({{3, 14}, {7.5, 9.5}, {11, 13}, {13, 11.2}, {17, 14.5}}));
        q.addEllipse(QPointF(13, 7.5), 1, 1);
        break;
    case Note:
        q.addPolygon(QPolygonF({{8, 14.5}, {8, 5}, {15.5, 3.5}, {15.5, 13}}));
        q.addEllipse(QPointF(6, 14.7), 2, 1.8);
        q.addEllipse(QPointF(13.5, 13.2), 2, 1.8);
        break;
    case Arrow:
        q.addPolygon(QPolygonF({{10, 3.5}, {10, 12.5}}));
        q.addPolygon(QPolygonF({{6, 9}, {10, 13}, {14, 9}}));
        q.addPolygon(QPolygonF({{4, 16.5}, {16, 16.5}}));
        break;
    case Desk:
        q.addRoundedRect(QRectF(2.5, 4, 15, 9.5), 1.5, 1.5);
        q.addPolygon(QPolygonF({{7, 16.5}, {13, 16.5}}));
        break;
    case Disk:
        q.addRoundedRect(QRectF(2.5, 5.5, 15, 9), 2, 2);
        q.addPolygon(QPolygonF({{12, 11.5}, {14.5, 11.5}}));
        break;
    default:
        q.addPolygon(QPolygonF({{2.5, 15.5}, {2.5, 5}, {8, 5}, {10, 7}, {17.5, 7}, {17.5, 15.5}, {2.5, 15.5}}));
    }
    p.drawPath(q);
    p.restore();
}

void Favor::paintFolder(QPainter &p, const QRectF &r, double up)
{
    const auto &t = tokens();
    // A folder that opens a little under the pointer.
    const QPointF c = r.center();
    const double s = qMin(r.width(), r.height() * 1.6) * 0.17;
    p.setPen(Qt::NoPen);
    QPainterPath back;
    back.addRoundedRect(QRectF(c.x() - s, c.y() - s * 0.72, s * 0.9, s * 0.5), s * 0.12, s * 0.12);
    back.addRoundedRect(QRectF(c.x() - s, c.y() - s * 0.5, s * 2, s * 1.25), s * 0.14, s * 0.14);
    back.setFillRule(Qt::WindingFill);
    p.setBrush(mix(t.accent, t.window, 0.55));
    p.drawPath(back);
    const double lean = s * 0.28 * up;
    QPainterPath front;
    front.addPolygon(QPolygonF({{c.x() - s + lean * 0.2, c.y() + s * 0.75}, {c.x() - s + lean, c.y() - s * 0.28 + lean * 0.8}, {c.x() + s + lean, c.y() - s * 0.28 + lean * 0.8}, {c.x() + s, c.y() + s * 0.75}}));
    front.closeSubpath();
    QLinearGradient fill(c.x(), c.y() - s * 0.3, c.x(), c.y() + s * 0.75);
    fill.setColorAt(0, mix(QColor(Qt::white), t.accent, 0.25));
    fill.setColorAt(1, t.accent);
    p.setBrush(fill);
    p.setPen(QPen(fill, s * 0.12, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
    p.drawPath(front);
}

// ---- Peeks ----------------------------------------------------------------------------------------------------------

Peeks::Peeks(QObject *parent)
    : QThread(parent)
{
}

Peeks::~Peeks()
{
    {
        QMutexLocker lock(&m_mutex);
        m_stop = true;
        m_wake.wakeAll();
    }
    wait();
}

void Peeks::want(const QString &file, double part)
{
    QMutexLocker lock(&m_mutex);
    if (part < 0) {
        m_files << file;
    } else {
        m_now = file;
        m_part = part;
    }
    if (!isRunning()) {
        start(QThread::LowPriority);
    }
    m_wake.wakeAll();
}

void Peeks::forgetWaiting()
{
    QMutexLocker lock(&m_mutex);
    m_files.clear();
}

void Peeks::run()
{
    QString open;
    std::unique_ptr<Mlt::Profile> profile;
    std::unique_ptr<Mlt::Producer> producer;
    Q_FOREVER {
        QString file;
        double part = -1;
        {
            QMutexLocker lock(&m_mutex);
            while (!m_stop && m_files.isEmpty() && m_now.isEmpty()) {
                m_wake.wait(&m_mutex);
            }
            if (m_stop) {
                return;
            }
            if (!m_now.isEmpty()) {
                file = m_now;
                part = m_part;
                m_now.clear();
            } else {
                file = m_files.takeFirst();
            }
        }
        const QString kind = QMimeDatabase().mimeTypeForFile(file, QMimeDatabase::MatchExtension).name();
        if (kind.startsWith(QLatin1String("image/"))) {
            QImageReader reader(file);
            reader.setAutoTransform(true);
            if (const QSize s = reader.size(); s.isValid() && s.width() > 480) {
                reader.setScaledSize(s.scaled(480, 480, Qt::KeepAspectRatio));
            }
            Q_EMIT ready(file, part, reader.read(), 0);
            continue;
        }
        if (file != open) {
            open = file;
            producer.reset();
            profile.reset(new Mlt::Profile("atsc_1080p_25"));
            producer.reset(new Mlt::Producer(*profile, "avformat", file.toUtf8().constData()));
            if (producer->is_valid() && kind.startsWith(QLatin1String("video/"))) {
                profile->from_producer(*producer);
                profile->set_explicit(1);
                const double dar = profile->dar() > 0 ? profile->dar() : 16 / 9.0;
                const QSize s = QSizeF(dar * 1000, 1000).scaled(320, 320, Qt::KeepAspectRatio).toSize();
                profile->set_width(qMax(16, s.width() & ~7));
                profile->set_height(qMax(16, s.height() & ~1));
                producer.reset(new Mlt::Producer(*profile, file.toUtf8().constData()));
            }
        }
        if (!producer || !producer->is_valid()) {
            Q_EMIT ready(file, part, QImage(), 0);
            continue;
        }
        const int length = qMax(1, producer->get_length());
        const double seconds = length / qMax(1.0, profile->fps());
        QImage image;
        if (kind.startsWith(QLatin1String("video/"))) {
            image = KThumb::getFrame(*producer, qBound(0, int((part < 0 ? 0.12 : part) * length), length - 1), profile->width(), profile->height());
        }
        Q_EMIT ready(file, part, image, seconds);
    }
}

// ---- FinderPlaces ---------------------------------------------------------------------------------------------------

FinderPlaces::FinderPlaces(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    setFixedWidth(158);
    m_kept = settings().readEntry("kept", QStringList());
    // Disks come and go.
    m_again.setInterval(2500);
    connect(&m_again, &QTimer::timeout, this, [this]() {
        if (isVisible()) {
            read();
        } else {
            m_again.stop();
        }
    });
    read();
}

void FinderPlaces::showEvent(QShowEvent *)
{
    read();
    m_again.start();
}

void FinderPlaces::read()
{
    QList<Place> places;
    const auto add = [&](const QString &name, const QString &path, int sign) {
        if (!path.isEmpty()) {
            places << Place{name, path, sign};
        }
    };
    add(i18nc("@title a folder", "Home"), QDir::homePath(), House);
    const std::initializer_list<std::tuple<QString, QStandardPaths::StandardLocation, int>> own{
        {i18nc("@title a folder", "Videos"), QStandardPaths::MoviesLocation, FilmSign},       {i18nc("@title a folder", "Pictures"), QStandardPaths::PicturesLocation, PictureSign},
        {i18nc("@title a folder", "Music"), QStandardPaths::MusicLocation, Note},             {i18nc("@title a folder", "Downloads"), QStandardPaths::DownloadLocation, Arrow},
        {i18nc("@title a folder", "Desktop"), QStandardPaths::DesktopLocation, Desk}};
    for (const auto &[name, where, sign] : own) {
        const QString path = QStandardPaths::writableLocation(where);
        if (path != QDir::homePath() && QFileInfo::exists(path)) {
            add(name, path, sign);
        }
    }
    // From the table of the system: asking a sleeping disk itself would stop the window.
    QList<Place> disks;
    QFile mounts(QStringLiteral("/proc/self/mounts"));
    if (mounts.open(QIODevice::ReadOnly)) {
        const auto lines = mounts.readAll().split('\n');
        for (const QByteArray &line : lines) {
            const auto part = line.split(' ');
            if (part.size() < 2) {
                continue;
            }
            const QString path = QString::fromUtf8(QByteArray(part.at(1)).replace("\\040", " "));
            if (path.startsWith(QLatin1String("/run/media/")) || path.startsWith(QLatin1String("/media/")) || path.startsWith(QLatin1String("/mnt/"))) {
                disks << Place{path.section(QLatin1Char('/'), -1), path, Disk};
            }
        }
    }
    const auto head = [&](const QString &name, const QList<Place> &more) {
        if (!more.isEmpty()) {
            Place h{name, QString(), 0};
            h.head = true;
            places << h << more;
        }
    };
    head(i18nc("@title a list", "Disks"), disks);
    QList<Place> kept;
    for (const QString &k : std::as_const(m_kept)) {
        kept << Place{QFileInfo(k).fileName(), k, FolderSign};
    }
    head(i18nc("@title a list", "Kept Folders"), kept);
    double y = 6;
    for (Place &q : places) {
        y += q.head ? 10 : 0;
        q.rect = QRectF(6, y, width() - 12, q.head ? 22 : 30);
        y += q.rect.height() + 2;
    }
    m_places = places;
    setMinimumHeight(int(y) + 6);
    update();
}

void FinderPlaces::setCurrent(const QString &path)
{
    m_current = path;
    update();
}

void FinderPlaces::keep(const QString &path, bool on)
{
    m_kept.removeAll(path);
    if (on) {
        m_kept << path;
    }
    settings().writeEntry("kept", m_kept);
    read();
}

int FinderPlaces::at(const QPointF &p) const
{
    for (int i = 0; i < m_places.size(); ++i) {
        if (!m_places.at(i).head && m_places.at(i).rect.contains(p)) {
            return i;
        }
    }
    return -1;
}

void FinderPlaces::mousePressEvent(QMouseEvent *e)
{
    if (const int i = at(e->position()); i >= 0 && e->button() == Qt::LeftButton) {
        Q_EMIT chosen(m_places.at(i).path);
    }
}

void FinderPlaces::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    setCursor(at(m_at) >= 0 ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void FinderPlaces::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    update();
}

void FinderPlaces::contextMenuEvent(QContextMenuEvent *e)
{
    const int i = at(e->pos());
    if (i < 0 || !kept(m_places.at(i).path)) {
        return;
    }
    const QString path = m_places.at(i).path;
    QMenu menu(this);
    menu.addAction(i18n("Do Not Keep at Hand"), this, [this, path]() { keep(path, false); });
    menu.exec(e->globalPos());
}

void FinderPlaces::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    // The place that is nearest above the open folder has the light.
    int best = -1;
    for (int i = 0; i < m_places.size(); ++i) {
        const QString &q = m_places.at(i).path;
        if (!q.isEmpty() && (m_current == q || m_current.startsWith(q + QLatin1Char('/'))) && (best < 0 || q.size() > m_places.at(best).path.size())) {
            best = i;
        }
    }
    if (best >= 0) {
        const double y = glide(LINE, m_places.at(best).rect.top(), 0.06);
        const QRectF r(6, y, width() - 12, 30);
        QColor back = t.accent;
        back.setAlphaF(0.20f);
        p.setPen(Qt::NoPen);
        p.setBrush(back);
        p.drawRoundedRect(r, 7, 7);
        p.setBrush(t.accent);
        p.drawRoundedRect(QRectF(r.left(), r.top() + 7, 3, r.height() - 14), 1.5, 1.5);
    }
    for (int i = 0; i < m_places.size(); ++i) {
        const Place &q = m_places.at(i);
        const quint64 key = qHash(q.path + q.name) & 0xffffffff;
        if (q.head) {
            p.setFont(Favor::smallFont());
            p.setPen(t.textFaint);
            Favor::fitText(p, q.rect.adjusted(8, 0, -4, 0), Qt::AlignVCenter | Qt::AlignLeft, q.name);
            continue;
        }
        const double warm = glide(HOVER + key, q.rect.contains(m_at) ? 1 : 0, 0.04), on = glide(CHOSEN + key, i == best ? 1 : 0, 0.05);
        if (warm > 0.01) {
            QColor back = t.hover;
            back.setAlphaF(float(0.7 * warm * (1 - on)));
            p.setPen(Qt::NoPen);
            p.setBrush(back);
            p.drawRoundedRect(q.rect, 7, 7);
        }
        paintSign(p, QRectF(q.rect.left() + 9 + warm, q.rect.center().y() - 8.5, 17, 17), q.sign, Favor::mix(t.accent, t.textDim, qMax(on, warm * 0.6)));
        p.setFont(font());
        p.setPen(Favor::mix(t.text, t.textDim, qMax(on, warm)));
        Favor::fitText(p, q.rect.adjusted(34 + warm, 0, -4, 0), Qt::AlignVCenter | Qt::AlignLeft, q.name);
    }
}

// ---- FinderPath -----------------------------------------------------------------------------------------------------

FinderPath::FinderPath(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
}

void FinderPath::setPath(const QString &path)
{
    m_steps.clear();
    const QString home = QDir::homePath();
    QString base = QStringLiteral("/");
    if (path == home || path.startsWith(home + QLatin1Char('/'))) {
        base = home;
        m_steps << Step{i18nc("@title a folder", "Home"), home, {}};
    } else {
        m_steps << Step{QStringLiteral("/"), base, {}};
    }
    QString now = base;
    const auto more = path.mid(base.size()).split(QLatin1Char('/'), Qt::SkipEmptyParts);
    for (const QString &s : more) {
        now = QDir(now).filePath(s);
        m_steps << Step{s, now, {}};
    }
    update();
}

void FinderPath::mousePressEvent(QMouseEvent *e)
{
    for (const Step &s : std::as_const(m_steps)) {
        if (s.rect.contains(e->position())) {
            const QString path = s.path;
            Q_EMIT chosen(path);
            return;
        }
    }
}

void FinderPath::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    setCursor(std::any_of(m_steps.cbegin(), m_steps.cend(), [this](const Step &s) { return s.rect.contains(m_at); }) ? Qt::PointingHandCursor : Qt::ArrowCursor);
    update();
}

void FinderPath::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    update();
}

void FinderPath::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    // The end of the way matters most: what does not fit goes from the beginning.
    QList<double> w;
    double all = 0;
    for (const Step &s : std::as_const(m_steps)) {
        w << qMin(200.0, fontMetrics().horizontalAdvance(s.name) + 18.0);
        all += w.last() + 12;
    }
    int from = 0;
    while (all > width() && from < m_steps.size() - 1) {
        all -= w.at(from) + 12;
        m_steps[from++].rect = {};
    }
    double x = 0;
    for (int i = from; i < m_steps.size(); ++i) {
        Step &s = m_steps[i];
        const quint64 key = qHash(s.path) & 0xffffffff;
        const bool last = i == m_steps.size() - 1;
        const double born = glideFrom(BORN + key, 0, 1, 0.07);
        s.rect = QRectF(x, 2, qMin(w.at(i), width() - x), height() - 4);
        const double warm = glide(HOVER + key, s.rect.contains(m_at) ? 1 : 0, 0.04);
        p.setOpacity(born);
        if (warm > 0.01) {
            QColor back = t.hover;
            back.setAlphaF(float(warm));
            p.setPen(Qt::NoPen);
            p.setBrush(back);
            p.drawRoundedRect(s.rect, 6, 6);
        }
        p.setPen(Favor::mix(t.text, t.textDim, last ? 1 : warm));
        Favor::fitText(p, s.rect.translated((1 - born) * -10, 0).adjusted(6, 0, -6, 0), Qt::AlignCenter, s.name);
        x += w.at(i);
        if (!last) {
            p.setPen(QPen(t.textFaint, 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
            const double y = height() / 2.0;
            p.drawPolyline(QPolygonF({{x + 4, y - 3.5}, {x + 7.5, y}, {x + 4, y + 3.5}}));
        }
        x += 12;
    }
}

// ---- FinderFiles ----------------------------------------------------------------------------------------------------

FinderFiles::FinderFiles(QWidget *parent)
    : Living(parent)
{
    setMouseTracking(true);
    setFocusPolicy(Qt::StrongFocus);
    m_wanted = settings().readEntry("size", 150.0);
    connect(&m_peeks, &Peeks::ready, this, [this](const QString &file, double part, const QImage &image, double seconds) {
        if (part >= 0) {
            if (file == m_scrubbed) {
                m_frame = image;
                update();
            }
            return;
        }
        m_known.insert(file, {image, seconds});
        update();
    });
}

void FinderFiles::setFiles(const QList<File> &files, bool other)
{
    const QList<QUrl> was = chosen();
    m_all = files;
    if (other) {
        m_peeks.forgetWaiting();
        m_asked.clear();
        m_known.clear();
        m_scrubbed.clear();
        m_last = -1;
        forgetAll();
    }
    for (File &f : m_all) {
        f.key = qHash(f.path) & 0xffffffff;
        f.chosen = !other && was.contains(QUrl::fromLocalFile(f.path));
    }
    markThere();
}

void FinderFiles::markThere()
{
    for (File &f : m_all) {
        f.there = f.kind != Folder && pCore->projectItemModel() && !pCore->projectItemModel()->getClipByUrl(QFileInfo(f.path)).isEmpty();
    }
    setSearch(m_search);
}

void FinderFiles::setSearch(const QString &text)
{
    for (const File &f : std::as_const(m_files)) {
        for (File &a : m_all) {
            if (a.path == f.path) {
                a.chosen = a.chosen || f.chosen;
            }
        }
    }
    m_search = text;
    m_files.clear();
    for (const File &f : std::as_const(m_all)) {
        if (text.isEmpty() || f.name.contains(text, Qt::CaseInsensitive)) {
            m_files << f;
        }
    }
    for (File &a : m_all) {
        a.chosen = false;
    }
    place();
    tell();
    update();
}

void FinderFiles::place()
{
    const double w = width() - 2 * GAP;
    const int many = qMax(1, int((w + GAP) / (m_wanted + GAP)));
    const double one = (w - (many - 1) * GAP) / many, high = one * 9 / 16 + NAME;
    for (int i = 0; i < m_files.size(); ++i) {
        m_files[i].rect = QRectF(GAP + (i % many) * (one + GAP), 4 + (i / many) * (high + 6), one, high);
    }
    const int h = m_files.isEmpty() ? 160 : int(m_files.last().rect.bottom()) + 14;
    if (h != minimumHeight()) {
        setMinimumHeight(h);
    }
}

QList<QUrl> FinderFiles::chosen() const
{
    QList<QUrl> l;
    for (const File &f : m_files) {
        if (f.chosen) {
            l << QUrl::fromLocalFile(f.path);
        }
    }
    return l;
}

void FinderFiles::tell()
{
    Q_EMIT choiceChanged(int(std::count_if(m_files.cbegin(), m_files.cend(), [](const File &f) { return f.chosen; })));
}

void FinderFiles::chooseAll()
{
    for (File &f : m_files) {
        f.chosen = f.kind != Folder;
    }
    tell();
    update();
}

bool FinderFiles::scrub(const QString &file, double part)
{
    for (const File &f : std::as_const(m_files)) {
        if (f.path.endsWith(file)) {
            QMouseEvent e(QEvent::MouseMove, QPointF(f.rect.left() + f.rect.width() * part, f.rect.top() + 20), QPointF(), Qt::NoButton, Qt::NoButton, Qt::NoModifier);
            mouseMoveEvent(&e);
            return true;
        }
    }
    return false;
}

int FinderFiles::at(const QPointF &p) const
{
    for (int i = 0; i < m_files.size(); ++i) {
        if (m_files.at(i).rect.contains(p)) {
            return i;
        }
    }
    return -1;
}

void FinderFiles::choose(int i, Qt::KeyboardModifiers keys)
{
    if (keys.testFlag(Qt::ShiftModifier) && m_last >= 0 && m_last < m_files.size() && i >= 0) {
        for (int k = 0; k < m_files.size(); ++k) {
            m_files[k].chosen = k >= qMin(i, m_last) && k <= qMax(i, m_last);
        }
    } else if (keys.testFlag(Qt::ControlModifier) && i >= 0) {
        m_files[i].chosen = !m_files.at(i).chosen;
        m_last = i;
    } else {
        for (int k = 0; k < m_files.size(); ++k) {
            m_files[k].chosen = k == i;
        }
        m_last = i;
    }
    tell();
    update();
}

void FinderFiles::mousePressEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (e->button() != Qt::LeftButton && e->button() != Qt::RightButton) {
        e->ignore(); // the button "back" of the mouse
        return;
    }
    m_from = e->position();
    // One of many that are chosen may be the handle for all of them.
    m_loosen = i >= 0 && m_files.at(i).chosen && !(e->modifiers() & (Qt::ControlModifier | Qt::ShiftModifier));
    m_pressed = i >= 0 && e->button() == Qt::LeftButton;
    if (!m_loosen) {
        choose(i, e->modifiers());
    }
}

void FinderFiles::mouseReleaseEvent(QMouseEvent *e)
{
    if (m_pressed && m_loosen && e->button() == Qt::LeftButton) {
        choose(at(e->position()), Qt::NoModifier);
    }
    m_pressed = m_loosen = false;
}

void FinderFiles::drag()
{
    m_pressed = m_loosen = false;
    const QList<QUrl> urls = chosen();
    const int i = at(m_from);
    if (urls.isEmpty() || i < 0) {
        return;
    }
    auto *d = new QDrag(this);
    auto *mime = new QMimeData;
    mime->setUrls(urls);
    d->setMimeData(mime);
    const QRectF r = m_files.at(i).rect;
    QPixmap pix(r.size().toSize() * devicePixelRatioF());
    pix.setDevicePixelRatio(devicePixelRatioF());
    pix.fill(Qt::transparent);
    m_at = {-1, -1};
    render(&pix, QPoint(), QRegion(r.toRect()), RenderFlags());
    if (urls.size() > 1) {
        const auto &t = Favor::tokens();
        QPainter p(&pix);
        p.setRenderHint(QPainter::Antialiasing);
        p.setPen(Qt::NoPen);
        p.setBrush(t.accent);
        p.drawEllipse(QRectF(6, 6, 26, 26));
        p.setPen(t.onAccent);
        p.drawText(QRectF(6, 6, 26, 26), Qt::AlignCenter, QString::number(urls.size()));
    }
    d->setPixmap(pix);
    d->setHotSpot((m_from - r.topLeft()).toPoint());
    d->exec(Qt::CopyAction);
}

void FinderFiles::mouseMoveEvent(QMouseEvent *e)
{
    m_at = e->position();
    if (m_pressed && (m_at - m_from).manhattanLength() > QApplication::startDragDistance()) {
        drag();
        return;
    }
    const int i = at(m_at);
    if (i >= 0 && m_files.at(i).kind == Film) {
        const File &f = m_files.at(i);
        const double part = qBound(0.0, (m_at.x() - f.rect.left()) / f.rect.width(), 0.999);
        if (f.path != m_scrubbed) {
            m_scrubbed = f.path;
            m_frame = {};
        }
        m_part = part;
        m_peeks.want(f.path, part);
    } else {
        m_scrubbed.clear();
    }
    setToolTip(i >= 0 ? m_files.at(i).name : QString());
    update();
}

void FinderFiles::leaveEvent(QEvent *)
{
    m_at = {-1, -1};
    m_scrubbed.clear();
    update();
}

void FinderFiles::mouseDoubleClickEvent(QMouseEvent *e)
{
    const int i = at(e->position());
    if (i < 0 || e->button() != Qt::LeftButton) {
        return;
    }
    const File f = m_files.at(i);
    if (f.kind == Folder) {
        Q_EMIT opened(f.path);
        return;
    }
    m_flash = f.key;
    hold(FLASH, 1);
    update();
    Q_EMIT wantedInPool({QUrl::fromLocalFile(f.path)});
}

void FinderFiles::contextMenuEvent(QContextMenuEvent *e)
{
    const QList<QUrl> urls = chosen();
    if (urls.isEmpty()) {
        return;
    }
    QMenu menu(this);
    menu.addAction(i18n("Add to Media Pool"), this, [this, urls]() { Q_EMIT wantedInPool(urls); });
    if (urls.size() == 1 && QFileInfo(urls.first().toLocalFile()).isDir()) {
        menu.addAction(i18n("Keep Folder at Hand"), this, [this, urls]() { Q_EMIT keepWanted(urls.first().toLocalFile()); });
    }
    menu.exec(e->globalPos());
}

void FinderFiles::resizeEvent(QResizeEvent *e)
{
    if (e->size().width() != e->oldSize().width()) {
        place();
    }
}

void FinderFiles::keyPressEvent(QKeyEvent *e)
{
    if (e->matches(QKeySequence::SelectAll)) {
        chooseAll();
    } else if (e->key() == Qt::Key_Backspace) {
        Q_EMIT upWanted();
    } else if (e->key() == Qt::Key_Return || e->key() == Qt::Key_Enter) {
        const QList<QUrl> urls = chosen();
        if (urls.size() == 1 && QFileInfo(urls.first().toLocalFile()).isDir()) {
            Q_EMIT opened(urls.first().toLocalFile());
        } else if (!urls.isEmpty()) {
            Q_EMIT wantedInPool(urls);
        }
    } else if (const int many = m_files.isEmpty() ? 0 : qMax(1, int((width() - GAP) / (m_files.first().rect.width() + GAP)));
               many && (e->key() == Qt::Key_Left || e->key() == Qt::Key_Right || e->key() == Qt::Key_Up || e->key() == Qt::Key_Down)) {
        const int step = e->key() == Qt::Key_Left ? -1 : e->key() == Qt::Key_Right ? 1 : e->key() == Qt::Key_Up ? -many : many;
        const int to = m_last < 0 ? 0 : qBound(0, m_last + step, int(m_files.size()) - 1);
        choose(to, Qt::NoModifier);
        if (auto *area = qobject_cast<QScrollArea *>(parentWidget()->parentWidget())) {
            const QPoint c = m_files.at(to).rect.center().toPoint();
            area->ensureVisible(c.x(), c.y(), 0, int(m_files.at(to).rect.height()));
        }
    } else {
        Living::keyPressEvent(e);
    }
}

void FinderFiles::wheelEvent(QWheelEvent *e)
{
    if (!e->modifiers().testFlag(Qt::ControlModifier)) {
        e->ignore();
        return;
    }
    m_wanted = qBound(90.0, m_wanted * std::pow(1.15, e->angleDelta().y() / 120.0), 420.0);
    settings().writeEntry("size", m_wanted);
    place();
    update();
}

void FinderFiles::paintFile(QPainter &p, const File &f)
{
    const auto &t = Favor::tokens();
    const bool here = f.rect.contains(m_at);
    const double up = glide(HOVER + f.key, here ? 1 : 0, 0.05), on = glide(CHOSEN + f.key, f.chosen ? 1 : 0, 0.05);
    const double born = glideFrom(BORN + f.key, 0, 1, 0.07);
    const QRectF r = f.rect.adjusted(0, 0, 0, -NAME);
    p.save();
    p.setOpacity(born);
    p.translate(r.center());
    const double grow = (0.93 + 0.07 * born) * (1 + 0.02 * up);
    p.scale(grow, grow);
    p.translate(-r.center());
    for (int k = 1; k <= 4 && on + up > 0.01; ++k) {
        QColor g = t.accent;
        g.setAlphaF(float((0.16 * on + 0.07 * up * (1 - on)) / k));
        p.setPen(QPen(g, k * 3.0));
        p.setBrush(Qt::NoBrush);
        p.drawRoundedRect(r, 8, 8);
    }
    QPainterPath shape;
    shape.addRoundedRect(r, 8, 8);
    p.save();
    p.setClipPath(shape, Qt::IntersectClip);
    const bool folder = f.kind == Folder;
    const QColor own = folder ? t.accent : f.kind == Sound ? QColor(0x34D399) : t.textDim;
    QLinearGradient g(r.topLeft(), r.bottomRight());
    g.setColorAt(0, folder || f.kind == Sound ? Favor::mix(own, t.raised, 0.20 + 0.12 * up) : t.field);
    g.setColorAt(1, folder || f.kind == Sound ? Favor::mix(own, t.window, 0.07) : t.field);
    p.fillRect(r, g);
    const Known known = m_known.value(f.path);
    if (!folder && !m_asked.contains(f.path)) {
        m_asked << f.path;
        m_peeks.want(f.path, -1);
    }
    if (folder) {
        Favor::paintFolder(p, r, up);
    } else if (f.kind == Sound) {
        const int bars = 26;
        const double w = (r.width() - 24) / bars;
        p.setPen(Qt::NoPen);
        p.setBrush(Favor::mix(QColor(Qt::white), own, 0.25 * up));
        for (int i = 0; i < bars; ++i) {
            const double seed = ((f.key >> (i % 20)) & 0xff) / 255.0;
            const double h = r.height() * (0.08 + 0.5 * seed * std::sin(M_PI * (i + 0.5) / bars) * (1 - up * 0.45 * (1 + std::sin(m_run * 5 + i * 0.9 + seed * 6)) / 2));
            p.drawRoundedRect(QRectF(r.left() + 12 + i * w, r.center().y() - h / 2, w * 0.6, h), w * 0.3, w * 0.3);
        }
        if (here) {
            m_run += seconds();
            goOn();
        }
    } else {
        const bool runs = here && f.path == m_scrubbed && !m_frame.isNull();
        const QImage &image = runs ? m_frame : known.image;
        const double seen = glide(SHOWN + f.key, image.isNull() ? 0 : 1, 0.09);
        if (!image.isNull()) {
            p.setOpacity(born * seen);
            const QSizeF s = QSizeF(image.size()).scaled(r.size(), Qt::KeepAspectRatio);
            p.drawImage(QRectF(r.center() - QPointF(s.width() / 2, s.height() / 2), s), image);
            p.setOpacity(born);
        } else if (!m_known.contains(f.path)) {
            // Waits for its picture: a light runs over it.
            m_run += seconds() * 0.2;
            const double x = r.left() + (std::fmod(m_run * 1.2, 1.6) - 0.3) * r.width();
            QLinearGradient light(x - 40, 0, x + 40, 0);
            QColor c = t.hover;
            light.setColorAt(0.5, c);
            c.setAlpha(0);
            light.setColorAt(0, c);
            light.setColorAt(1, c);
            p.fillRect(r, light);
            goOn();
        } else {
            paintSign(p, QRectF(r.center() - QPointF(14, 14), QSizeF(28, 28)), f.kind == Film ? FilmSign : PictureSign, t.textFaint);
        }
        if (f.kind == Film && here) {
            const double x = r.left() + r.width() * m_part;
            p.fillRect(QRectF(x - 2.5, r.top(), 5, r.height()), QColor(255, 255, 255, 40));
            p.fillRect(QRectF(x - 0.7, r.top(), 1.4, r.height()), QColor(255, 255, 255, 230));
        }
    }
    if (known.seconds > 0) {
        p.setFont(Favor::digitsFont());
        const QString text = here && f.kind == Film ? clock(known.seconds * m_part) + QStringLiteral(" / ") + clock(known.seconds) : clock(known.seconds);
        const double w = p.fontMetrics().horizontalAdvance(text) + 12, h = p.fontMetrics().height() + 2;
        const QRectF b(r.right() - w - 5, r.bottom() - h - 5, w, h);
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(8, 10, 14, 175));
        p.drawRoundedRect(b, 5, 5);
        p.setPen(QColor(240, 243, 248));
        p.drawText(b, Qt::AlignCenter, text);
    }
    if (m_flash == f.key) {
        const double q = glide(FLASH, 0, 0.12);
        p.fillRect(r, QColor(255, 255, 255, int(150 * q)));
        if (q < 0.01) {
            m_flash = 0;
        }
    }
    p.restore();
    p.setBrush(Qt::NoBrush);
    p.setPen(QPen(Favor::mix(t.accent, Favor::mix(t.accent, t.border, 0.45 * up), on), 1 + on));
    p.drawRoundedRect(r, 8, 8);
    if (const double there = glide(THERE + f.key, f.there ? 1 : 0, 0.07); there > 0.01) {
        const QPointF c(r.right() - 15, r.top() + 15);
        p.setOpacity(born * there);
        p.setPen(Qt::NoPen);
        p.setBrush(t.ok);
        p.drawEllipse(c, 9 * there, 9 * there);
        p.setPen(QPen(QColor(8, 20, 14), 2, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.drawPolyline(QPolygonF({c + QPointF(-3.8, 0.2), c + QPointF(-1, 3), c + QPointF(4, -2.8)}));
    }
    p.restore();
    p.setOpacity(born);
    p.setFont(Favor::smallFont());
    p.setPen(Favor::mix(t.text, t.textDim, qMax(on, up)));
    const QRectF line(f.rect.left() + 2, f.rect.bottom() - NAME + 3, f.rect.width() - 4, NAME - 5);
    p.drawText(line, Qt::AlignCenter, p.fontMetrics().elidedText(f.name, Qt::ElideMiddle, int(line.width())));
    p.setOpacity(1);
}

void FinderFiles::paintEvent(QPaintEvent *e)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHints(QPainter::Antialiasing | QPainter::SmoothPixmapTransform);
    for (const File &f : std::as_const(m_files)) {
        if (QRectF(e->rect()).intersects(f.rect.adjusted(-10, -10, 10, 10))) {
            paintFile(p, f);
        }
    }
    if (m_files.isEmpty()) {
        p.setPen(t.textFaint);
        const QRectF r(10, 20, width() - 20, 120);
        paintSign(p, QRectF(r.center().x() - 20, r.top() + 8, 40, 40), FolderSign, t.textFaint);
        p.drawText(r.adjusted(0, 60, 0, 0), Qt::AlignHCenter | Qt::TextWordWrap, m_search.isEmpty() ? i18n("No films, sounds or pictures here") : i18nc("a list after a search", "Nothing found"));
    }
}

// ---- Finder ---------------------------------------------------------------------------------------------------------

Finder::Finder(QWidget *parent)
    : QWidget(parent)
    , m_places(new FinderPlaces)
    , m_way(new FinderPath(this))
    , m_files(new FinderFiles)
    , m_area(new SmoothArea(this))
    , m_search(new QLineEdit(this))
    , m_add(new QPushButton(this))
{
    m_path = settings().readEntry("path", QString());
    if (!QFileInfo(m_path).isDir()) {
        m_path = QStandardPaths::writableLocation(QStandardPaths::MoviesLocation);
    }
    if (!QFileInfo(m_path).isDir()) {
        m_path = QDir::homePath();
    }
    const auto button = [this](const char *icon, const QString &tip, auto what) {
        auto *b = new QToolButton(this);
        b->setIcon(QIcon::fromTheme(QString::fromLatin1(icon)));
        b->setToolTip(tip);
        b->setAutoRaise(true);
        connect(b, &QToolButton::clicked, this, what);
        return b;
    };
    auto *top = new QHBoxLayout;
    top->setContentsMargins(8, 6, 8, 2);
    top->setSpacing(4);
    top->addWidget(button("go-previous", i18nc("@info:tooltip to the folder before", "Back"), [this]() { back(); }));
    top->addWidget(button("go-up", i18nc("@info:tooltip to the folder above", "Up"), [this]() { up(); }));
    top->addWidget(m_way, 1);
    m_search->setPlaceholderText(i18n("Search…"));
    m_search->setClearButtonEnabled(true);
    m_search->setFixedWidth(130);
    top->addWidget(m_search);

    auto *left = new SmoothArea(this);
    left->setVerticalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
    left->setWidget(m_places);
    left->setFixedWidth(158);
    m_area->setWidget(m_files);
    for (QScrollArea *a : {static_cast<QScrollArea *>(left), static_cast<QScrollArea *>(m_area)}) {
        a->viewport()->setAutoFillBackground(false);
        a->widget()->setAutoFillBackground(false);
    }
    auto *middle = new QHBoxLayout;
    middle->setContentsMargins(0, 0, 0, 0);
    middle->setSpacing(0);
    middle->addWidget(left);
    middle->addWidget(m_area, 1);

    m_add->setProperty("favorPrimary", true);
    m_add->setEnabled(false);
    m_add->setText(i18n("Add to Media Pool"));
    auto *bottom = new QHBoxLayout;
    bottom->setContentsMargins(8, 4, 8, 8);
    bottom->addStretch(1);
    bottom->addWidget(m_add);

    auto *all = new QVBoxLayout(this);
    all->setContentsMargins(0, 0, 0, 0);
    all->setSpacing(2);
    all->addLayout(top);
    all->addLayout(middle, 1);
    all->addLayout(bottom);

    connect(m_places, &FinderPlaces::chosen, this, [this](const QString &p) { go(p); });
    connect(m_way, &FinderPath::chosen, this, [this](const QString &p) { go(p); });
    connect(m_files, &FinderFiles::opened, this, [this](const QString &p) { go(p); });
    connect(m_files, &FinderFiles::upWanted, this, &Finder::up);
    connect(m_files, &FinderFiles::keepWanted, this, [this](const QString &p) { m_places->keep(p, true); });
    connect(m_files, &FinderFiles::wantedInPool, this, &Finder::add);
    connect(m_files, &FinderFiles::choiceChanged, this, [this](int many) {
        m_add->setEnabled(many > 0);
        m_add->setText(many > 1 ? i18n("Add to Media Pool") + QStringLiteral(" · %1").arg(many) : i18n("Add to Media Pool"));
    });
    connect(m_add, &QPushButton::clicked, this, [this]() { add(m_files->chosen()); });
    connect(m_search, &QLineEdit::textChanged, m_files, &FinderFiles::setSearch);
    m_again.setSingleShot(true);
    connect(&m_again, &QTimer::timeout, this, [this]() { read(false); });
    connect(&m_watch, &QFileSystemWatcher::directoryChanged, this, [this]() { m_again.start(400); });
}

void Finder::showEvent(QShowEvent *e)
{
    QWidget::showEvent(e);
    if (!m_read) {
        m_read = true;
        // What is in the media pool has its mark here.
        const auto mark = [this]() { QTimer::singleShot(300, m_files, &FinderFiles::markThere); };
        connect(pCore->projectItemModel().get(), &QAbstractItemModel::rowsInserted, this, mark);
        connect(pCore->projectItemModel().get(), &QAbstractItemModel::rowsRemoved, this, mark);
        go(m_path, false);
    }
}

void Finder::mousePressEvent(QMouseEvent *e)
{
    if (e->button() == Qt::BackButton) {
        back();
    }
}

void Finder::setUrl(const QUrl &url)
{
    if (const QString path = url.toLocalFile(); QFileInfo(path).isDir()) {
        go(path, false);
    }
}

void Finder::go(const QString &path, bool remember)
{
    if (remember && path != m_path) {
        m_past << m_path;
    }
    const QString clean = QDir::cleanPath(path);
    m_path = clean;
    settings().writeEntry("path", m_path);
    m_way->setPath(m_path);
    m_places->setCurrent(m_path);
    m_search->clear();
    if (m_read) {
        read(true);
    }
}

void Finder::back()
{
    if (!m_past.isEmpty()) {
        go(m_past.takeLast(), false);
    }
}

void Finder::up()
{
    if (m_path != QLatin1String("/")) {
        go(QFileInfo(m_path).path());
    }
}

void Finder::add(const QList<QUrl> &urls)
{
    if (!urls.isEmpty()) {
        pCore->bin()->droppedUrls(urls);
    }
}

void Finder::read(bool other)
{
    if (const auto was = m_watch.directories(); !was.isEmpty()) {
        m_watch.removePaths(was);
    }
    const int serial = ++m_serial;
    const QString path = m_path;
    QPointer<Finder> self(this);
    // A folder on a slow disk must not stop the window.
    auto future = QtConcurrent::run([path]() {
        QList<FinderFiles::File> files;
        QMimeDatabase kinds;
        auto list = QDir(path).entryInfoList(QDir::Dirs | QDir::Files | QDir::NoDotAndDotDot);
        QCollator order;
        order.setNumericMode(true);
        order.setCaseSensitivity(Qt::CaseInsensitive);
        std::sort(list.begin(), list.end(), [&](const QFileInfo &a, const QFileInfo &b) {
            return a.isDir() != b.isDir() ? a.isDir() : order.compare(a.fileName(), b.fileName()) < 0;
        });
        for (const QFileInfo &i : std::as_const(list)) {
            FinderFiles::File f{i.fileName(), i.filePath(), FinderFiles::Folder};
            if (!i.isDir()) {
                const QString kind = kinds.mimeTypeForFile(i.fileName(), QMimeDatabase::MatchExtension).name();
                if (kind.startsWith(QLatin1String("video/"))) {
                    f.kind = FinderFiles::Film;
                } else if (kind.startsWith(QLatin1String("audio/"))) {
                    f.kind = FinderFiles::Sound;
                } else if (kind.startsWith(QLatin1String("image/"))) {
                    f.kind = FinderFiles::Picture;
                } else {
                    continue;
                }
            }
            files << f;
        }
        return files;
    });
    future.then(this, [self, serial, other, path](const QList<FinderFiles::File> &files) {
        if (self && serial == self->m_serial) {
            self->m_files->setFiles(files, other);
            if (other) {
                self->m_area->verticalScrollBar()->setValue(0);
            }
            self->m_watch.addPath(path);
        }
    });
}
