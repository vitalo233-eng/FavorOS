// SPDX-License-Identifier: GPL-3.0-or-later
#include "favortheme.h"
#include "favorstyle.h"

#include <KColorScheme>
#include <KIconLoader>
#include <KSharedConfig>
#include <QApplication>
#include <QDir>
#include <QFile>
#include <QFontDatabase>
#include <QIcon>
#include <QPainter>
#include <QStandardPaths>
#include <pwd.h>
#include <unistd.h>

namespace Favor {

QColor mix(const QColor &a, const QColor &b, double f)
{
    return QColor::fromRgbF(a.redF() * f + b.redF() * (1 - f), a.greenF() * f + b.greenF() * (1 - f), a.blueF() * f + b.blueF() * (1 - f));
}

static QString appearance(const QString &key)
{
    const QString dir = qEnvironmentVariable("FAVOR_ROOT", QStringLiteral("/var/lib/favoros")) + QStringLiteral("/system/");
    QStringList files;
    if (const passwd *pw = getpwuid(getuid())) {
        files << dir + QStringLiteral("favor-user-%1.toml").arg(QString::fromLocal8Bit(pw->pw_name));
    }
    files << dir + QStringLiteral("favor.toml");
    for (const QString &path : std::as_const(files)) {
        QFile f(path);
        if (!f.open(QIODevice::ReadOnly | QIODevice::Text)) {
            continue;
        }
        bool in = false;
        while (!f.atEnd()) {
            const QString line = QString::fromUtf8(f.readLine()).trimmed();
            if (line.startsWith(QLatin1Char('['))) {
                in = line == QLatin1String("[appearance]");
            } else if (in && line.section(QLatin1Char('='), 0, 0).trimmed() == key) {
                return line.section(QLatin1Char('='), 1).trimmed().remove(QLatin1Char('"'));
            }
        }
        return {};
    }
    return {};
}

static Tokens make()
{
    Tokens t;
    const QString name = appearance(QStringLiteral("accent"));
    // The same numbers as favor_config::Accent::rgb; black gives the silver of its glow.
    t.accent = name == QLatin1String("violet")     ? QColor(0xA78BFA)
               : name == QLatin1String("emerald")  ? QColor(0x34D399)
               : name == QLatin1String("coral")    ? QColor(0xFB7185)
               : name == QLatin1String("amber")    ? QColor(0xFBBF24)
               : name == QLatin1String("graphite") ? QColor(0x94A3B8)
               : name == QLatin1String("black")    ? QColor(0xCBD2DC)
                                                   : QColor(0x38BDF8);
    t.animations = appearance(QStringLiteral("animations")) != QLatin1String("false");
    t.window = mix(QColor(0x141519), t.accent, 0.99);
    t.panel = mix(QColor(0x202127), t.accent, 0.985);
    t.raised = mix(QColor(0x2C2E36), t.accent, 0.975);
    t.hover = mix(QColor(0x383A45), t.accent, 0.95);
    t.press = mix(QColor(0x434652), t.accent, 0.92);
    t.field = mix(QColor(0x17181C), t.accent, 0.99);
    t.border = mix(QColor(0x30323B), t.accent, 0.98);
    t.borderStrong = mix(QColor(0x434652), t.accent, 0.96);
    t.text = QColor(0xECEDF1);
    t.textDim = QColor(0xA6A9B4);
    t.textFaint = QColor(0x7D808C);
    t.onAccent = QColor(0x04111F);
    t.ok = QColor(0x34D399);
    t.warn = QColor(0xFBBF24);
    t.danger = QColor(0xFB7185);
    return t;
}

const Tokens &tokens()
{
    static const Tokens t = make();
    return t;
}

QStyle *createStyle()
{
    return new FavorStyle;
}

/// KDE's widgets take their colours from a scheme file: ours, written anew at every start.
static QString writeScheme()
{
    const Tokens &t = tokens();
    auto c = [](const QColor &q) { return QStringLiteral("%1,%2,%3").arg(q.red()).arg(q.green()).arg(q.blue()); };
    QString out = QStringLiteral("[General]\nName=Favor\nColorScheme=Favor\n\n");
    auto set = [&](const QString &name, const QColor &bg, const QColor &alt, const QColor &fg) {
        out += QStringLiteral("[Colors:%1]\nBackgroundNormal=%2\nBackgroundAlternate=%3\nForegroundNormal=%4\nForegroundInactive=%5\n"
                              "ForegroundActive=%6\nForegroundLink=%6\nForegroundVisited=%6\nForegroundNegative=%7\nForegroundNeutral=%8\n"
                              "ForegroundPositive=%9\n")
                   .arg(name, c(bg), c(alt), c(fg), c(t.textDim), c(t.accent), c(t.danger), c(t.warn), c(t.ok));
        out += QStringLiteral("DecorationFocus=%1\nDecorationHover=%1\n\n").arg(c(t.accent));
    };
    set(QStringLiteral("Window"), t.panel, t.window, t.text);
    set(QStringLiteral("View"), t.field, t.panel, t.text);
    set(QStringLiteral("Button"), t.raised, t.hover, t.text);
    set(QStringLiteral("Selection"), t.accent, mix(t.accent, t.window, 0.7), t.onAccent);
    set(QStringLiteral("Tooltip"), t.raised, t.panel, t.text);
    set(QStringLiteral("Complementary"), t.panel, t.window, t.text);
    set(QStringLiteral("Header"), t.panel, t.window, t.text);
    out += QStringLiteral("[KDE]\ncontrast=2\n");
    const QString dir = QStandardPaths::writableLocation(QStandardPaths::GenericCacheLocation) + QStringLiteral("/favor-cut");
    QDir().mkpath(dir);
    const QString path = dir + QStringLiteral("/favor.colors");
    QFile f(path);
    if (f.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        f.write(out.toUtf8());
    }
    return path;
}

static QFont base()
{
    static const QString family = QFontDatabase::families().contains(QStringLiteral("Inter")) ? QStringLiteral("Inter") : QString();
    QFont f = QFontDatabase::systemFont(QFontDatabase::GeneralFont);
    if (!family.isEmpty()) {
        f.setFamily(family);
    }
    f.setPointSizeF(9.5);
    return f;
}

QFont smallFont()
{
    QFont f = base();
    f.setPointSizeF(8.5);
    return f;
}

QFont digitsFont(double more)
{
    QFont f = base();
    f.setPointSizeF(9.5 + more);
    f.setFeature("tnum", 1);
    return f;
}

void fitText(QPainter &p, const QRectF &r, int flags, const QString &text)
{
    const QFont was = p.font();
    const double wide = QFontMetricsF(was).horizontalAdvance(text);
    if (wide > r.width()) {
        QFont f = was;
        f.setPointSizeF(qMax(qMax(was.pointSizeF() * 0.8, 7.0), was.pointSizeF() * r.width() / wide * 0.99));
        p.setFont(f);
    }
    p.drawText(r, flags, QFontMetricsF(p.font()).elidedText(text, Qt::ElideRight, r.width() + 0.5));
    p.setFont(was);
}

void apply(QApplication &app)
{
    const QString scheme = writeScheme();
    app.setProperty("KDE_COLOR_SCHEME_PATH", scheme);
    QPalette pal = KColorScheme::createApplicationPalette(KSharedConfig::openConfig(scheme));
    const Tokens &t = tokens();
    pal.setColor(QPalette::PlaceholderText, t.textFaint);
    pal.setColor(QPalette::Light, t.borderStrong);
    pal.setColor(QPalette::Midlight, t.border);
    pal.setColor(QPalette::Mid, t.border);
    pal.setColor(QPalette::Dark, t.window);
    pal.setColor(QPalette::Shadow, QColor(0x020308));
    pal.setColor(QPalette::Accent, t.accent);
    for (auto role : {QPalette::WindowText, QPalette::Text, QPalette::ButtonText}) {
        pal.setColor(QPalette::Disabled, role, mix(t.textFaint, t.panel, 0.6));
    }
    app.setFont(base());
    QIcon::setThemeName(QStringLiteral("breeze-dark"));
    app.setStyle(createStyle());
    app.setPalette(pal);
    KIconLoader::global()->setCustomPalette(pal);
}
}
