// favor-cut-parts MELT ARGUMENTS… : an export in parts, on all the chosen cores and cards at once.
//
// The film is cut into pieces of a few seconds. Every worker takes the next piece when it is done with its own, so a fast card
// gets many and a slow one gets few. The sound is made once, in one go. At the end the pieces are joined without encoding anew.
// What cannot be made in parts goes to the plain renderer. Progress is told in its words.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "hardware.h"
#include "pool.h"
#include <algorithm>
#include <chrono>
#include <climits>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <filesystem>
#include <fstream>
#include <map>
#include <poll.h>
#include <sched.h>
#include <set>
#include <sstream>
#include <string>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>
#include <vector>

namespace fs = std::filesystem;
using Clock = std::chrono::steady_clock;
using namespace favor;

namespace {

std::string unescape(const std::string &s)
{
    std::string r;
    for (size_t i = 0; i < s.size(); ++i) {
        if (s[i] == '%' && i + 2 < s.size() && isxdigit(s[i + 1]) && isxdigit(s[i + 2])) {
            r += char(strtol(s.substr(i + 1, 2).c_str(), nullptr, 16));
            i += 2;
        } else {
            r += s[i];
        }
    }
    return r;
}

std::string escape(const std::string &s)
{
    std::string r;
    for (char c : s) {
        if (c == '&') r += "&amp;";
        else if (c == '"') r += "&quot;";
        else if (c == '<') r += "&lt;";
        else r += c;
    }
    return r;
}

std::string plainText(std::string s)
{
    for (const auto &[from, to] : std::map<std::string, std::string>{{"&quot;", "\""}, {"&lt;", "<"}, {"&gt;", ">"}, {"&apos;", "'"}, {"&#38;", "&"}}) {
        for (size_t at; (at = s.find(from)) != std::string::npos;) s.replace(at, from.size(), to);
    }
    for (size_t at = 0; (at = s.find("&amp;", at)) != std::string::npos; ++at) s.replace(at, 5, "&");
    return s;
}

struct Consumer {
    size_t begin = 0, end = 0; // of the element in the text
    std::vector<std::pair<std::string, std::string>> attributes;

    std::string get(const std::string &name) const
    {
        for (const auto &[k, v] : attributes)
            if (k == name) return plainText(v);
        return {};
    }
    void set(const std::string &name, const std::string &value)
    {
        for (auto &[k, v] : attributes) {
            if (k == name) {
                v = escape(value);
                return;
            }
        }
        attributes.emplace_back(name, escape(value));
    }
    void drop(const std::string &name)
    {
        std::erase_if(attributes, [&](const auto &a) { return a.first == name; });
    }
    std::string text() const
    {
        std::string r = "<consumer";
        for (const auto &[k, v] : attributes) r += " " + k + "=\"" + v + "\"";
        return r + "/>";
    }
};

bool parse(const std::string &xml, Consumer &c)
{
    c.begin = xml.find("<consumer");
    if (c.begin == std::string::npos) return false;
    size_t at = c.begin + 9;
    while (at < xml.size() && xml[at] != '>') {
        if (isspace(static_cast<unsigned char>(xml[at])) || xml[at] == '/') {
            ++at;
            continue;
        }
        const size_t eq = xml.find('=', at);
        if (eq == std::string::npos || eq + 1 >= xml.size()) return false;
        const char quote = xml[eq + 1];
        const size_t close = xml.find(quote, eq + 2);
        if ((quote != '"' && quote != '\'') || close == std::string::npos) return false;
        c.attributes.emplace_back(xml.substr(at, eq - at), xml.substr(eq + 2, close - eq - 2));
        at = close + 1;
    }
    if (at >= xml.size()) return false;
    c.end = at + 1;
    if (xml[at - 1] != '/') {
        const size_t closing = xml.find("</consumer>", at);
        if (closing == std::string::npos) return false;
        c.end = closing + 11;
    }
    return true;
}

void useChosenCores()
{
    const std::vector<int> cpus = hardware().cpus;
    if (cpus.empty()) return;
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int c : cpus)
        if (c >= 0 && c < CPU_SETSIZE) CPU_SET(c, &set);
    sched_setaffinity(0, sizeof set, &set);
}

std::string attributeOf(const std::string &xml, const std::string &element, const std::string &name)
{
    const size_t at = xml.find(element), end = xml.find('>', at), a = xml.find(" " + name + "=\"", at);
    if (at == std::string::npos || a == std::string::npos || a > end) return {};
    const size_t from = a + name.size() + 3;
    return xml.substr(from, xml.find('"', from) - from);
}

struct Child {
    pid_t pid = -1;
    int err = -1;
    std::string line, said;
};

Child start(const std::vector<std::string> &command, const std::map<std::string, std::string> &env)
{
    Child c;
    int p[2];
    if (pipe2(p, O_CLOEXEC) != 0) return c;
    c.pid = fork();
    if (c.pid == 0) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        dup2(p[1], 2);
        const int null = open("/dev/null", O_RDWR);
        dup2(null, 0);
        dup2(null, 1);
        for (const auto &[k, v] : env) setenv(k.c_str(), v.c_str(), 1);
        std::vector<char *> argv;
        for (const std::string &a : command) argv.push_back(const_cast<char *>(a.c_str()));
        argv.push_back(nullptr);
        execvp(argv[0], argv.data());
        _exit(127);
    }
    close(p[1]);
    fcntl(p[0], F_SETFL, O_NONBLOCK);
    c.err = p[0];
    return c;
}

struct Piece {
    int from = 0, to = 0;
    bool done = false;
    int tries = 0;
};

struct Worker {
    Child child;
    int piece = -1, frame = 0;
    std::string file;
    Clock::time_point since;
    double perFrame = 0; // ms, from the pieces it has done
    bool audio = false;
};

std::string folder;
void clean()
{
    std::error_code e;
    if (!folder.empty()) fs::remove_all(folder, e);
}

/// Reads what a child says; returns the last frame it named or -1.
int listen(Child &c)
{
    char buffer[4096];
    int frame = -1;
    for (ssize_t n; (n = read(c.err, buffer, sizeof buffer)) > 0;) {
        for (ssize_t i = 0; i < n; ++i) {
            if (buffer[i] != '\n' && buffer[i] != '\r') {
                c.line += buffer[i];
                continue;
            }
            const size_t at = c.line.find("Current Frame:");
            if (at != std::string::npos) frame = atoi(c.line.c_str() + at + 14);
            else if (!c.line.empty()) c.said = (c.said + c.line + "\n").substr(0, getenv("FAVOR_CUT_DEBUG") ? 400000 : 4000);
            c.line.clear();
        }
    }
    return frame;
}

} // namespace

int main(int argc, char **argv)
{
    if (argc < 3) {
        fprintf(stderr, "favor-cut-parts MELT ARGUMENTS…\n");
        return 2;
    }
    useChosenCores();
    setenv("FAVOR_CUT_EXPORT", "1", 1);
    const auto whole = [&]() -> int {
        clean();
        execvp(argv[1], argv + 1);
        return 127;
    };

    std::string scene;
    for (int i = argc - 1; i > 1 && scene.empty(); --i) {
        const std::string a = unescape(argv[i]);
        if (a.rfind("xml:", 0) == 0) scene = a.substr(4);
        else if (a.size() > 4 && (a.ends_with(".mlt") || a.ends_with(".xml") || a.ends_with(".kdenlive"))) scene = a;
        if (const auto q = scene.find('?'); q != std::string::npos) scene.resize(q);
    }
    std::ifstream in(scene, std::ios::binary);
    const std::string xml((std::istreambuf_iterator<char>(in)), {});
    Consumer base;
    if (xml.empty() || !parse(xml, base)) return whole();

    const std::string target = base.get("target"), format = base.get("f"), codec = base.get("vcodec");
    const int from = atoi(base.get("in").c_str()), to = atoi(base.get("out").c_str()), frames = to - from + 1;
    // Only films in containers that can be joined, made in one pass.
    static const std::set<std::string> joins{"mp4", "mov", "matroska", "webm", "ipod"};
    const bool silent = base.get("an") == "1" || base.get("audio_off") == "1";
    if (base.get("mlt_service") != "avformat" || !joins.count(format) || target.find('%') != std::string::npos || !base.get("pass").empty() || base.get("vn") == "1"
        || base.get("video_off") == "1" || codec.empty() || frames < 240 || getenv("FAVOR_CUT_WHOLE"))
        return whole();

    const fs::path out = target;
    folder = (out.parent_path() / ("." + out.filename().string() + ".parts")).string();
    std::error_code e;
    const auto prepare = [&]() {
        fs::remove_all(folder, e);
        if (!fs::create_directory(folder, e)) return false;
        for (int s : {SIGTERM, SIGINT, SIGHUP})
            signal(s, [](int) {
                clean();
                _exit(1);
            });
        return true;
    };

    // Effects computed on the cards: one renderer shares the frames between all of them, and only needs to look far enough ahead
    // for the slow ones to be of use. Every process of its own would pay for starting the networks.
    const int cores = cpuCount();
    if (xml.find("favor_upscale") != std::string::npos || xml.find("favor_motion") != std::string::npos) {
        int cards = 0;
        for (Gpu *gpu : Pool::get().cards()) cards += !gpu->software;
        const int w = atoi(attributeOf(xml, "<profile", "width").c_str()), h = atoi(attributeOf(xml, "<profile", "height").c_str());
        const double room = std::min(2048., double(sysconf(_SC_AVPHYS_PAGES)) * sysconf(_SC_PAGESIZE) / 1048576 / 4);
        const int ahead = int(std::min(200., room * 1048576 / std::max(1, w * h * 4)));
        if (cards < 2 || ahead < 24 || frames < ahead * 8 || !prepare()) return whole();
        Consumer c = base;
        c.set("buffer", std::to_string(ahead));
        c.set("real_time", std::to_string(-std::clamp(cores, 2, 16)));
        const std::string file = folder + "/film.mlt";
        std::ofstream(file, std::ios::binary) << xml.substr(0, base.begin) << c.text() << xml.substr(base.end);
        Child film = start({argv[1], "-loglevel", "error", "-progress2", "xml:" + file}, {{"FAVOR_CUT_AHEAD", std::to_string(ahead)}});
        int status = 0, said = -1;
        while (waitpid(film.pid, &status, WNOHANG) == 0) {
            pollfd p{film.err, POLLIN, 0};
            poll(&p, 1, 200);
            const int frame = listen(film);
            if (frame >= 0 && frame != said) {
                said = frame;
                fprintf(stderr, "Current Frame: %10d, percentage: %10d\n", frame, std::clamp(int(100. * (frame - from) / frames), 0, 99));
                fflush(stderr);
            }
        }
        listen(film);
        fprintf(stderr, "%s", film.said.c_str());
        clean();
        fflush(stderr);
        _exit(WIFEXITED(status) ? WEXITSTATUS(status) : 1);
    }
    std::vector<Worker> workers(size_t(std::clamp(cores / 8, 1, 4)));
    if (workers.size() < 2) return whole();

    if (!prepare()) return whole();

    // Short enough to end together, long enough for the encoder to work well.
    const int length = std::clamp(frames / int(workers.size() * 8), 96, 480);
    std::vector<Piece> pieces;
    for (int at = from; at <= to;) {
        int end = std::min(to, at + length - 1);
        if (to - end < length / 2) end = to;
        pieces.push_back({at, end});
        at = end + 1;
    }
    const std::string suffix = out.extension().string();
    const auto scenery = [&](const Consumer &c, const std::string &name) {
        const std::string file = folder + "/" + name + ".mlt";
        std::ofstream f(file, std::ios::binary);
        f << xml.substr(0, base.begin) << c.text() << xml.substr(base.end);
        return file;
    };
    int made = 0;
    const auto launch = [&](Worker &w, int piece) {
        const std::string name = std::to_string(piece) + "-" + std::to_string(made++);
        Consumer c = base;
        w.file = folder + "/" + name + suffix;
        c.set("target", w.file);
        std::map<std::string, std::string> env;
        if (w.audio) {
            c.set("video_off", "1");
            c.set("vn", "1");
        } else {
            c.set("in", std::to_string(pieces[size_t(piece)].from));
            c.set("out", std::to_string(pieces[size_t(piece)].to));
            c.set("an", "1");
            c.set("audio_off", "1");
            c.drop("movflags");
            c.set("real_time", std::to_string(-std::max(1, cores / int(workers.size()))));
            ++pieces[size_t(piece)].tries;
        }
        w.piece = piece;
        w.frame = 0;
        w.since = Clock::now();
        // The working folder stays: names in the project may be relative to it.
        w.child = start({argv[1], "-loglevel", "error", "-progress2", "xml:" + scenery(c, name)}, env);
    };
    const auto stop = [](Worker &w) {
        if (w.child.pid > 0) {
            kill(w.child.pid, SIGKILL);
            waitpid(w.child.pid, nullptr, 0);
            close(w.child.err);
        }
        w.child = Child();
        w.piece = -1;
    };
    const auto fail = [&]() -> int {
        for (Worker &w : workers) stop(w);
        fprintf(stderr, "favor-cut-parts: making the film in one piece\n");
        return whole();
    };

    std::map<int, std::string> ready;
    if (!silent) {
        Worker sound;
        sound.audio = true;
        workers.push_back(sound);
        launch(workers.back(), -2);
    }
    const auto elapsed = [](Clock::time_point t) { return std::chrono::duration<double, std::milli>(Clock::now() - t).count(); };
    int told = -1;
    for (;;) {
        // Work for everyone who is free.
        int next = 0;
        for (Worker &w : workers) {
            if (w.audio || w.child.pid > 0) continue;
            while (next < int(pieces.size()) && (pieces[size_t(next)].tries > 0 || pieces[size_t(next)].done)) ++next;
            if (next < int(pieces.size())) {
                // A card so slow that the others finish the rest before it makes one piece only keeps everyone waiting.
                double others = 0;
                int left = 0;
                for (const Worker &o : workers)
                    if (!o.audio && &o != &w && o.perFrame > 0) others += 1 / o.perFrame;
                for (const Piece &p : pieces)
                    if (!p.done) left += p.to - p.from + 1;
                if (w.perFrame > 0 && others > 0 && w.perFrame * length > left / others) continue;
                launch(w, next);
                continue;
            }
            // Nothing left: take over the piece that would otherwise be waited for the longest.
            Worker *slow = nullptr;
            double worst = 0;
            for (Worker &o : workers) {
                if (o.audio || o.child.pid <= 0 || o.piece < 0 || pieces[size_t(o.piece)].tries > 1) continue;
                const int size = pieces[size_t(o.piece)].to - pieces[size_t(o.piece)].from + 1;
                const double each = o.frame > 0 ? elapsed(o.since) / o.frame : o.perFrame > 0 ? o.perFrame : 0;
                const double wait = o.frame > 0 || each > 0 ? each * (size - o.frame) : elapsed(o.since);
                if (w.perFrame > 0 && wait > 1.3 * w.perFrame * size + 1500 && wait > worst) {
                    worst = wait;
                    slow = &o;
                }
            }
            if (slow) launch(w, slow->piece);
        }

        std::vector<pollfd> fds;
        for (Worker &w : workers)
            if (w.child.pid > 0) fds.push_back({w.child.err, POLLIN, 0});
        if (fds.empty()) break;
        poll(fds.data(), fds.size(), 200);

        for (Worker &w : workers) {
            if (w.child.pid <= 0) continue;
            const int frame = listen(w.child);
            if (frame >= 0 && !w.audio) w.frame = std::max(w.frame, frame >= pieces[size_t(w.piece)].from ? frame - pieces[size_t(w.piece)].from : frame);
            int status = 0;
            if (waitpid(w.child.pid, &status, WNOHANG) != w.child.pid) continue;
            listen(w.child);
            close(w.child.err);
            const std::string said = w.child.said;
            w.child = Child();
            const int piece = w.piece;
            w.piece = -1;
            const bool good = WIFEXITED(status) && WEXITSTATUS(status) == 0 && fs::exists(w.file, e) && fs::file_size(w.file, e) > 0;
            if (!good) {
                fprintf(stderr, "%s", said.c_str());
                if (w.audio || pieces[size_t(piece)].tries > 2) return fail();
                bool another = false;
                for (const Worker &o : workers) another |= o.child.pid > 0 && o.piece == piece;
                if (!another && !pieces[size_t(piece)].done) {
                    launch(w, piece);
                }
                continue;
            }
            if (w.audio) {
                ready[-2] = w.file;
                continue;
            }
            Piece &p = pieces[size_t(piece)];
            const double each = elapsed(w.since) / (p.to - p.from + 1);
            w.perFrame = w.perFrame > 0 ? (w.perFrame + each) / 2 : each;
            if (p.done) continue;
            p.done = true;
            ready[piece] = w.file;
            for (Worker &o : workers)
                if (o.piece == piece) stop(o); // someone else was making the same
        }

        std::map<int, int> progress;
        int count = 0;
        for (const Worker &w : workers)
            if (!w.audio && w.piece >= 0) progress[w.piece] = std::max(progress[w.piece], w.frame);
        for (const auto &[piece, n] : progress) count += n;
        for (const Piece &p : pieces)
            if (p.done) count += p.to - p.from + 1;
        const int percent = std::min(99, int(100. * count / frames));
        if (count != told) {
            told = count;
            fprintf(stderr, "Current Frame: %10d, percentage: %10d\n", from + count, percent);
            fflush(stderr);
        }
    }
    if (ready.size() != pieces.size() + (silent ? 0 : 1)) return fail();

    const std::string list = folder + "/list";
    {
        std::ofstream f(list);
        f << "ffconcat version 1.0\n";
        for (size_t i = 0; i < pieces.size(); ++i) f << "file '" << fs::path(ready[int(i)]).filename().string() << "'\n";
    }
    const char *tool = getenv("FAVOR_CUT_FFMPEG");
    std::vector<std::string> join{tool ? tool : "ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", list};
    if (!silent) join.insert(join.end(), {"-i", ready[-2], "-map", "0:v", "-map", "1:a?"});
    join.insert(join.end(), {"-c", "copy", "-map_metadata", silent ? "0" : "1"});
    if (!base.get("vtag").empty()) join.insert(join.end(), {"-tag:v", base.get("vtag")});
    const std::string flags = base.get("movflags");
    if (!flags.empty()) join.insert(join.end(), {"-movflags", flags});
    const std::string joined = folder + "/joined" + suffix;
    join.push_back(joined);
    Child last = start(join, {});
    int status = 0;
    while (waitpid(last.pid, &status, WNOHANG) == 0) {
        pollfd p{last.err, POLLIN, 0};
        poll(&p, 1, 200);
        listen(last);
    }
    listen(last);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0 || !fs::exists(joined, e)) {
        fprintf(stderr, "%s", last.said.c_str());
        return fail();
    }
    fs::rename(joined, target, e);
    if (e) return fail();
    clean();
    fprintf(stderr, "Current Frame: %10d, percentage: %10d\n", to, 100);
    fflush(stderr);
    _exit(0);
}
