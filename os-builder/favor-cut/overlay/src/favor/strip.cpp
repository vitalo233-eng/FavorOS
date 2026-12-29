// SPDX-License-Identifier: GPL-3.0-or-later
#include "strip.h"
#include "audiomixer/iecscale.h"

#include <KLocalizedString>
#include <QLineEdit>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>

static constexpr double QUIET = -70;

MixStrip::MixStrip(const QString &tag, bool master, const Hands &hands, QWidget *parent)
    : Living(parent)
    , m_tag(tag)
    , m_master(master)
    , m_hands(hands)
    , m_edit(new QLineEdit(this))
{
    setMouseTracking(true);
    setSizePolicy(QSizePolicy::Fixed, QSizePolicy::Expanding);
    m_edit->hide();
    m_edit->setAlignment(Qt::AlignCenter);
    m_edit->installEventFilter(this);
    connect(m_edit, &QLineEdit::editingFinished, this, [this]() { type(true); });
    // Effects are added and taken away elsewhere.
    m_look.setInterval(200);
    connect(&m_look, &QTimer::timeout, this, [this]() {
        if (isVisible() && m_hands.chain) {
            const QStringList now = m_hands.chain();
            const auto sound = m_hands.sound ? m_hands.sound() : m_sound;
            if (now != m_names || !(sound == m_sound)) {
                m_names = now;
                m_sound = sound;
                update();
            }
        }
    });
    m_look.start();
}

void MixStrip::setName(const QString &name)
{
    m_name = name;
    setToolTip(name);
    update();
}

void MixStrip::setLevels(const QVector<double> &dB)
{
    m_levels = dB;
    update();
}

void MixStrip::setPercent(bool on)
{
    m_hands.percent = on;
    update();
}

void MixStrip::place()
{
    const double w = width() - 12, h = height();
    double y = 12;
    m_title = {6, y, w, 20};
    y += 26;
    m_curve = h > 500 && m_hands.sound ? QRectF(6, y, w, 40) : QRectF();
    y += m_curve.isEmpty() ? 0 : 46;
    m_chain = h > 430 ? QRectF(6, y, w, 58) : QRectF();
    y += m_chain.isEmpty() ? 0 : 66;
    m_pan = m_hands.pan && h > 300 ? QRectF(width() / 2.0 - 21, y, 42, 42) : QRectF();
    y += m_pan.isEmpty() ? 0 : 50;
    const double b = (w - 8) / 3;
    if (m_master) {
        m_mute = {6, y, w, 21};
        m_solo = m_rec = {};
    } else {
        m_rec = {6, y, b, 21};
        m_solo = m_rec.translated(b + 4, 0);
        m_mute = m_solo.translated(b + 4, 0);
    }
    y += 28;
    m_gain = {6, y, w, 21};
    y += 31;
    m_fader = {8, y, 34, qMax(40.0, h - y - 12)};
    m_meter = {52, y, w - 52 + 2, m_fader.height()};
}

double MixStrip::faderY(double gain) const
{
    const double part = m_hands.percent ? gain / 100 : fromDB(gain) / 100;
    return m_fader.bottom() - 11 - (m_fader.height() - 22) * qBound(0.0, part, 1.0);
}

double MixStrip::gainAt(double y) const
{
    const double part = qBound(0.0, (m_fader.bottom() - 11 - y) / (m_fader.height() - 22), 1.0);
    return m_hands.percent ? part * 100 : qBound(-50.0, toDB(part * 100), 24.0);
}

MixStrip::Part MixStrip::at(const QPointF &p) const
{
    const std::pair<Part, QRectF> all[] = {{Curve, m_curve}, {Chain, m_chain}, {Pan, m_pan}, {Solo, m_solo}, {Record, m_rec}, {Mute, m_mute}, {Gain, m_gain}, {Fader, m_fader}, {Meter, m_meter}};
    for (const auto &[part, r] : all) {
        if (r.contains(p)) {
            return part;
        }
    }
    return None;
}

void MixStrip::put(Part part, double v)
{
    if (part == Pan) {
        m_hands.setPan(qRound(qBound(-50.0, v, 50.0)));
    } else {
        m_hands.setGain(m_hands.percent ? qBound(0.0, v, 100.0) : qBound(-50.0, v, 24.0));
    }
    update();
}

void MixStrip::mousePressEvent(QMouseEvent *e)
{
    type(true);
    if (e->button() != Qt::LeftButton) {
        e->ignore();
        return;
    }
    m_press = at(e->position());
    m_last = e->position();
    switch (m_press) {
    case Chain:
        m_hands.effects();
        break;
    case Curve:
        m_hands.tune();
        break;
    case Solo:
        m_hands.listen();
        break;
    case Record:
        m_hands.arm();
        break;
    case Mute:
        m_hands.mute();
        break;
    case Meter:
        m_clipped = false;
        break;
    case Pan:
        m_value = m_hands.pan();
        break;
    case Fader:
        // Beside the knob: the knob comes there.
        if (qAbs(e->position().y() - faderY(m_hands.gain())) > 14) {
            put(Fader, gainAt(e->position().y()));
        }
        [[fallthrough]];
    case Gain:
        m_value = faderY(m_hands.gain());
        break;
    default:
        break;
    }
    update();
}

void MixStrip::mouseMoveEvent(QMouseEvent *e)
{
    const double slow = e->modifiers().testFlag(Qt::ShiftModifier) ? 0.2 : 1;
    const QPointF d = (e->position() - m_last) * slow;
    m_last = e->position();
    if (m_press == Fader || m_press == Gain) {
        // The way of the hand is that of the knob; a number is moved sideways.
        m_value = qBound(m_fader.top() + 11, m_value + (m_press == Fader ? d.y() : -d.x() * 0.6), m_fader.bottom() - 11);
        double v = gainAt(m_value);
        // It stays a little at rest.
        v = !m_hands.percent && qAbs(v) < 0.25 && slow == 1 ? 0 : v;
        put(m_press, v);
    } else if (m_press == Pan) {
        m_value = qBound(-50.0, m_value + d.x() * 0.7 - d.y() * 0.7, 50.0);
        put(Pan, qAbs(m_value) < 2 && slow == 1 ? 0 : m_value);
    } else if (m_press == None) {
        m_hover = at(e->position());
        setCursor(m_hover == Gain ? Qt::SizeHorCursor : m_hover == None || m_hover == Meter ? Qt::ArrowCursor : Qt::PointingHandCursor);
        update();
    }
}

void MixStrip::mouseReleaseEvent(QMouseEvent *e)
{
    m_press = None;
    m_hover = at(e->position());
    update();
}

void MixStrip::mouseDoubleClickEvent(QMouseEvent *e)
{
    switch (at(e->position())) {
    case Pan:
        put(Pan, 0);
        break;
    case Fader:
        put(Fader, m_hands.percent ? 100 : 0);
        break;
    case Gain:
        m_press = None;
        m_edit->setGeometry(m_gain.toRect());
        m_edit->setText(QString::number(m_hands.gain(), 'f', 1));
        m_edit->show();
        m_edit->setFocus();
        m_edit->selectAll();
        break;
    default:
        mousePressEvent(e);
    }
}

void MixStrip::type(bool take)
{
    if (m_edit->isHidden()) {
        return;
    }
    m_edit->hide();
    bool ok = false;
    const double v = m_edit->text().trimmed().replace(QLatin1Char(','), QLatin1Char('.')).toDouble(&ok);
    if (take && ok) {
        put(Gain, v);
    }
}

bool MixStrip::eventFilter(QObject *o, QEvent *e)
{
    if (o == m_edit && e->type() == QEvent::KeyPress && static_cast<QKeyEvent *>(e)->key() == Qt::Key_Escape) {
        type(false);
        return true;
    }
    return false;
}

void MixStrip::wheelEvent(QWheelEvent *e)
{
    const Part part = at(e->position());
    const double d = e->angleDelta().y() / 120.0 * (e->modifiers().testFlag(Qt::ShiftModifier) ? 0.2 : 1);
    if (d == 0 || (part != Pan && part != Fader && part != Gain)) {
        e->ignore(); // the row of channels is rolled
        return;
    }
    put(part, part == Pan ? m_hands.pan() + d * 5 : m_hands.gain() + d * (m_hands.percent ? 5 : 0.5));
    e->accept();
}

void MixStrip::leaveEvent(QEvent *)
{
    m_hover = None;
    update();
}

void MixStrip::resizeEvent(QResizeEvent *)
{
    type(false);
    place();
}

void MixStrip::paintEvent(QPaintEvent *)
{
    Frame frame(this);
    const auto &t = Favor::tokens();
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing);
    const bool muted = m_hands.muted();
    const double live = glide(1, muted ? 0 : 1, 0.08);
    const QColor green(0x34D399), yellow(0xFBBF24), red(0xF87171);
    const QColor own = m_master ? t.accent : green;

    // The plate of the channel, with its colour on top.
    const QRectF plate = QRectF(rect()).adjusted(2.5, 2.5, -2.5, -2.5);
    QLinearGradient back(plate.topLeft(), plate.bottomLeft());
    back.setColorAt(0, Favor::mix(own, t.raised, 0.07 * live));
    back.setColorAt(0.5, Favor::mix(t.raised, t.panel, 0.5));
    p.setPen(QPen(t.border, 1));
    p.setBrush(back);
    p.drawRoundedRect(plate, 9, 9);
    p.setPen(Qt::NoPen);
    p.setBrush(Favor::mix(own, t.borderStrong, 0.25 + 0.75 * live));
    p.drawRoundedRect(QRectF(plate.center().x() - 16, plate.top() + 1, 32, 3), 1.5, 1.5);

    QFont bold = Favor::smallFont();
    bold.setWeight(QFont::DemiBold);
    p.setFont(bold);
    p.setPen(Favor::mix(t.text, t.textDim, live));
    Favor::fitText(p, m_title, Qt::AlignCenter, m_name.isEmpty() || m_master ? m_tag : m_tag + QStringLiteral("  ") + m_name);
    p.setFont(Favor::smallFont());

    if (!m_curve.isEmpty()) {
        using namespace favor::sound;
        const double warm = glide(500, m_hover == Curve ? 1 : 0, 0.04), on = glide(501, m_sound.works() ? 1 : 0, 0.06);
        p.setPen(QPen(Favor::mix(t.accent, t.border, 0.6 * warm), 1));
        p.setBrush(Favor::mix(t.hover, t.field, 0.5 * warm));
        p.drawRoundedRect(m_curve, 6, 6);
        QPainterPath line;
        std::array<Biquad, 6> chain;
        for (int i = 0; i < 6; ++i) {
            Band b = m_sound.band[i];
            const double gain = glide(510 + i, b.works() ? b.gain : 0, 0.07), cut = glide(520 + i, b.works() ? 1 : 0, 0.07);
            if (b.kind == Band::LowCut) { // comes from beyond the edge
                b.freq = 5 * std::pow(b.freq / 5, cut);
            } else if (b.kind == Band::HighCut) {
                b.freq = 22000 * std::pow(b.freq / 22000, cut);
            }
            b.gain = gain;
            chain[i] = cut > 0.001 || std::abs(gain) > 0.01 ? Biquad(b, 48000) : Biquad();
        }
        const QRectF in = m_curve.adjusted(2, 2, -2, -2);
        for (double x = in.left(); x <= in.right(); x += 1.5) {
            double d = 0;
            for (const Biquad &b : chain) {
                d += b.at(20 * std::pow(1000, (x - in.left()) / in.width()), 48000);
            }
            const QPointF q(x, in.center().y() - qBound(-18.0, d, 18.0) / 18 * in.height() / 2);
            line.elementCount() ? line.lineTo(q) : line.moveTo(q);
        }
        QPainterPath under = line;
        under.lineTo(in.right(), in.center().y());
        under.lineTo(in.left(), in.center().y());
        QColor c = own;
        c.setAlphaF(float(0.22 * on));
        p.fillPath(under, c);
        p.setBrush(Qt::NoBrush);
        p.setPen(QPen(Favor::mix(own, t.textFaint, on), 1.4, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        p.drawPath(line);
        if (on < 0.99) {
            p.setOpacity(1 - on);
            p.setPen(Favor::mix(t.text, t.textFaint, warm));
            Favor::fitText(p, m_curve.adjusted(5, 2, -5, 0), Qt::AlignHCenter | Qt::AlignTop, QStringLiteral("EQ"));
            p.setOpacity(1);
        }
    }
    if (!m_chain.isEmpty()) {
        const double warm = glide(2, m_hover == Chain ? 1 : 0, 0.04);
        p.setPen(QPen(Favor::mix(t.accent, t.border, 0.6 * warm), 1));
        p.setBrush(Favor::mix(t.hover, t.field, 0.5 * warm));
        p.drawRoundedRect(m_chain, 6, 6);
        if (m_names.isEmpty()) {
            p.setPen(Favor::mix(t.text, t.textFaint, warm));
            Favor::fitText(p, m_chain.adjusted(5, 0, -5, 0), Qt::AlignCenter, i18n("Effects"));
        }
        for (int i = 0; i < qMin(3, int(m_names.size())); ++i) {
            const double in = glideFrom(100 + i, 0, 1, 0.07);
            const QRectF r(m_chain.left() + 3, m_chain.top() + 3 + i * 18, m_chain.width() - 6, 16);
            p.setOpacity(in);
            p.setPen(Qt::NoPen);
            p.setBrush(Favor::mix(t.accent, t.raised, 0.22));
            p.drawRoundedRect(r, 4, 4);
            p.setPen(t.text);
            const bool more = i == 2 && m_names.size() > 3;
            Favor::fitText(p, r.adjusted(4, 0, -4, 0), Qt::AlignVCenter | Qt::AlignLeft, more ? QStringLiteral("+%1").arg(m_names.size() - 2) : m_names.at(i));
            p.setOpacity(1);
        }
        for (int i = m_names.size(); i < 3; ++i) {
            forget(100 + i);
        }
    }

    if (!m_pan.isEmpty()) {
        const double v = m_press == Pan ? m_hands.pan() : glide(3, m_hands.pan() / 50, 0.05) * 50, warm = glide(4, m_hover == Pan || m_press == Pan ? 1 : 0, 0.04);
        if (m_press == Pan) {
            hold(3, v / 50);
        }
        const QRectF arc = m_pan.adjusted(3, 3, -3, -3);
        p.setBrush(Qt::NoBrush);
        p.setPen(QPen(t.field, 4, Qt::SolidLine, Qt::RoundCap));
        p.drawArc(arc, -45 * 16, 270 * 16);
        p.setPen(QPen(Favor::mix(t.accent, t.textFaint, live), 4, Qt::SolidLine, Qt::RoundCap));
        if (qAbs(v) > 0.4) {
            p.drawArc(arc, 90 * 16, int(-v / 50 * 135 * 16));
        }
        QRadialGradient knob(arc.center() - QPointF(3, 5), 17);
        knob.setColorAt(0, Favor::mix(t.text, t.hover, 0.18 + 0.1 * warm));
        knob.setColorAt(1, t.raised);
        p.setPen(QPen(Favor::mix(t.accent, t.borderStrong, warm), 1));
        p.setBrush(knob);
        p.drawEllipse(arc.center(), 11.5, 11.5);
        p.save();
        p.translate(arc.center());
        p.rotate(v / 50 * 135);
        p.setPen(QPen(t.text, 2, Qt::SolidLine, Qt::RoundCap));
        p.drawLine(QPointF(0, -9), QPointF(0, -4.5));
        p.restore();
        p.setPen(t.textDim);
        const int side = qRound(v);
        if (warm > 0.3 && side) {
            p.drawText(QRectF(m_pan.right() + 1, m_pan.top(), 22, 14), Qt::AlignCenter, QString::number(qAbs(side) * 2));
        }
        p.setPen(side < 0 ? t.text : t.textFaint);
        p.drawText(QRectF(8, m_pan.bottom() - 14, 14, 14), Qt::AlignCenter, i18nc("Balance left", "L"));
        p.setPen(side > 0 ? t.text : t.textFaint);
        p.drawText(QRectF(width() - 22, m_pan.bottom() - 14, 14, 14), Qt::AlignCenter, i18nc("Balance right", "R"));
    }

    const auto button = [&](const QRectF &r, Part part, const QString &text, bool on, const QColor &c, quint64 key) {
        if (r.isEmpty()) {
            return;
        }
        const double lit = glide(key, on ? 1 : 0, 0.05), warm = glide(key + 1, m_hover == part ? 1 : 0, 0.04), down = glide(key + 2, m_press == part ? 1 : 0, 0.03);
        for (int k = 1; k <= 3 && lit > 0.01; ++k) {
            QColor g = c;
            g.setAlphaF(float(0.14 * lit / k));
            p.setPen(QPen(g, 3 * k));
            p.setBrush(Qt::NoBrush);
            p.drawRoundedRect(r, 6, 6);
        }
        p.setPen(QPen(Favor::mix(c, t.border, qMax(lit, 0.5 * warm)), 1));
        p.setBrush(Favor::mix(c, Favor::mix(t.hover, t.field, warm), lit * 0.85));
        p.drawRoundedRect(r.adjusted(0.5 + down, 0.5 + down, -0.5 - down, -0.5 - down), 6, 6);
        p.setFont(bold);
        p.setPen(Favor::mix(QColor(0x10131A), Favor::mix(t.text, t.textDim, warm), lit));
        Favor::fitText(p, r.adjusted(3, 0, -3, 0), Qt::AlignCenter, text);
        p.setFont(Favor::smallFont());
    };
    button(m_rec, Record, i18nc("one letter: record", "R"), m_hands.armed && m_hands.armed(), red, 10);
    button(m_solo, Solo, i18nc("one letter: listen to this track alone", "S"), m_hands.solo && m_hands.solo(), yellow, 14);
    button(m_mute, Mute, m_master ? i18nc("without sound", "Mute") : i18nc("one letter: mute", "M"), muted, m_master ? red : QColor(0xFB923C), 18);

    const double gain = m_hands.gain();
    const double warm = glide(5, m_hover == Gain || m_press == Gain ? 1 : 0, 0.04);
    p.setPen(QPen(Favor::mix(t.accent, t.border, 0.7 * warm), 1));
    p.setBrush(t.field);
    p.drawRoundedRect(m_gain.adjusted(0.5, 0.5, -0.5, -0.5), 5, 5);
    p.setFont(Favor::digitsFont(-0.5));
    p.setPen(qAbs(gain) > 0.04 ? t.text : t.textDim);
    const double seen = qAbs(gain) < 0.05 ? 0 : gain;
    p.drawText(m_gain, Qt::AlignCenter, m_hands.percent ? QStringLiteral("%1 %").arg(qRound(seen)) : (seen > 0 ? QStringLiteral("+") : QString()) + QString::number(seen, 'f', 1) + QStringLiteral(" ") + i18n("dB"));

    // The way of the fader and its marks.
    const double x = m_fader.center().x() + 2;
    p.setPen(Qt::NoPen);
    p.setBrush(t.window);
    p.drawRoundedRect(QRectF(x - 2, m_fader.top(), 4, m_fader.height()), 2, 2);
    QFont tiny = Favor::smallFont();
    tiny.setPixelSize(8);
    p.setFont(tiny);
    if (!m_hands.percent) {
        for (int mark : {24, 10, 5, 0, -5, -10, -20, -35, -50}) {
            const double y = faderY(mark);
            p.setPen(QPen(mark == 0 ? t.textDim : t.borderStrong, 1));
            p.drawLine(QPointF(x - 9, y), QPointF(x - 4, y));
            p.drawLine(QPointF(x + 4, y), QPointF(x + 9, y));
        }
    }
    const double part = glide(6, (m_fader.bottom() - faderY(gain)) / qMax(1.0, m_fader.height()), m_press == Fader ? 0.012 : 0.05);
    const double y = m_fader.bottom() - part * m_fader.height();
    // Light from the bottom of the way to the knob
    QLinearGradient way(QPointF(0, m_fader.bottom()), QPointF(0, y));
    QColor low = own;
    low.setAlphaF(0.1f);
    way.setColorAt(0, low);
    way.setColorAt(1, Favor::mix(own, t.textFaint, live));
    p.setPen(Qt::NoPen);
    p.setBrush(way);
    p.drawRoundedRect(QRectF(x - 1.5, y, 3, m_fader.bottom() - y), 1.5, 1.5);
    const double grip = glide(7, m_hover == Fader || m_press == Fader ? 1 : 0, 0.04);
    QRectF knob(x - 13, y - 9, 26, 18);
    p.setBrush(QColor(0, 0, 0, 70));
    p.drawRoundedRect(knob.translated(0, 2.5).adjusted(-1, 0, 1, 1), 5, 5);
    QLinearGradient metal(knob.topLeft(), knob.bottomLeft());
    metal.setColorAt(0, Favor::mix(QColor(Qt::white), QColor(0xC9CED8), 0.6 + 0.4 * grip));
    metal.setColorAt(0.48, QColor(0xB4BAC6));
    metal.setColorAt(0.52, QColor(0x8A919F));
    metal.setColorAt(1, QColor(0xAEB5C2));
    p.setPen(QPen(Favor::mix(t.accent, QColor(0x5B6270), grip), 1 + 0.5 * grip));
    p.setBrush(metal);
    p.drawRoundedRect(knob, 4.5, 4.5);
    p.setPen(QPen(Favor::mix(own, QColor(0x444A57), live), 2));
    p.drawLine(QPointF(knob.left() + 4, y), QPointF(knob.right() - 4, y));

    // Levels jump up and sink slowly; a line stays for a while where they were highest.
    const int many = qBound(1, int(m_levels.size()), 8);
    m_shown.resize(many, QUIET);
    m_peaks.resize(many, QUIET);
    m_held.resize(many, 0);
    const double bars = m_meter.width() - 13, wide = (bars - (many - 1) * 2) / many;
    const QRectF whole(m_meter.left(), m_meter.top() + 8, bars, m_meter.height() - 8);
    QLinearGradient light(whole.bottomLeft(), whole.topLeft());
    light.setColorAt(0, QColor(0x0F9D75));
    light.setColorAt(IEC_Scale(-18), green);
    light.setColorAt(IEC_Scale(-9), yellow);
    light.setColorAt(IEC_Scale(-3), QColor(0xFB923C));
    light.setColorAt(1, red);
    for (int i = 0; i < many; ++i) {
        const double now = muted || i >= m_levels.size() || !std::isfinite(m_levels.at(i)) ? QUIET : qBound(QUIET, m_levels.at(i), 6.0);
        double &v = m_shown[i], &peak = m_peaks[i], &held = m_held[i];
        v = now >= v || !t.animations ? now : qMax(now, v - seconds() * 34);
        if (v >= peak) {
            peak = v;
            held = 1.4;
        } else if ((held -= seconds()) < 0) {
            peak = qMax(v, peak - seconds() * 26);
        }
        m_clipped = m_clipped || now > -0.05;
        if (v > now || peak > v) {
            goOn();
        }
        const QRectF way(whole.left() + i * (wide + 2), whole.top(), wide, whole.height());
        p.setPen(Qt::NoPen);
        p.setBrush(t.window);
        p.drawRoundedRect(way, 2, 2);
        const double high = way.height() * qBound(0.0, IEC_Scale(v), 1.0);
        p.setBrush(light);
        p.setOpacity(0.35 + 0.65 * live);
        p.drawRoundedRect(QRectF(way.left(), way.bottom() - high, wide, high), 2, 2);
        const double top = way.bottom() - way.height() * qBound(0.0, IEC_Scale(peak), 1.0);
        if (peak > QUIET + 1) {
            p.fillRect(QRectF(way.left(), top - 1, wide, 2), light);
        }
        p.setOpacity(1);
    }
    const double burn = glide(8, m_clipped ? 1 : 0, 0.05);
    p.setPen(Qt::NoPen);
    p.setBrush(Favor::mix(red, t.window, burn));
    p.drawRoundedRect(QRectF(m_meter.left(), m_meter.top(), bars, 5), 2, 2);
    p.setPen(t.textFaint);
    for (int mark : {0, -6, -12, -20, -30, -50}) {
        const double my = whole.bottom() - whole.height() * IEC_Scale(mark);
        p.drawText(QRectF(whole.right() + 1, my - 5 + (mark == 0 ? 4 : 0), 14, 10), Qt::AlignLeft | Qt::AlignVCenter, QString::number(-mark));
    }
}
