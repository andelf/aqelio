#include "aqelio.h"

#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/eventloopinterface.h>
#include <fcitx-utils/log.h>

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstring>
#include <string>

#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

namespace aqelio {
namespace {

std::string socketPath() {
    const char *xdg = ::getenv("XDG_RUNTIME_DIR");
    std::string dir = (xdg && *xdg) ? std::string(xdg) + "/aqelio"
                                    : std::string("/tmp/aqelio-runtime-") +
                                          std::to_string(::getuid());
    return dir + "/fcitx5.sock";
}

/// Minimal extractor for the single `{"text":"…"}` field our daemon sends
/// (serde_json-escaped). Avoids pulling a JSON lib into an input-method
/// process. Handles \", \\, \/, \b\f\n\r\t and \uXXXX (BMP → UTF-8).
bool extractText(const std::string &line, std::string &out) {
    const std::string key = "\"text\"";
    auto pos = line.find(key);
    if (pos == std::string::npos) {
        return false;
    }
    pos = line.find(':', pos + key.size());
    if (pos == std::string::npos) {
        return false;
    }
    ++pos;
    while (pos < line.size() && (line[pos] == ' ' || line[pos] == '\t')) {
        ++pos;
    }
    if (pos >= line.size() || line[pos] != '"') {
        return false;
    }
    ++pos;
    std::string s;
    auto codepoint = [&line, &pos](unsigned &cp) {
        if (pos + 4 > line.size()) {
            return false;
        }
        cp = 0;
        for (int i = 0; i < 4; ++i, ++pos) {
            char c = line[pos];
            cp <<= 4;
            if (c >= '0' && c <= '9') {
                cp |= unsigned(c - '0');
            } else if (c >= 'a' && c <= 'f') {
                cp |= unsigned(c - 'a' + 10);
            } else if (c >= 'A' && c <= 'F') {
                cp |= unsigned(c - 'A' + 10);
            } else {
                return false;
            }
        }
        return true;
    };
    auto appendUtf8 = [&s](unsigned cp) {
        if (cp < 0x80) {
            s.push_back(char(cp));
        } else if (cp < 0x800) {
            s.push_back(char(0xC0 | (cp >> 6)));
            s.push_back(char(0x80 | (cp & 0x3F)));
        } else if (cp < 0x10000) {
            s.push_back(char(0xE0 | (cp >> 12)));
            s.push_back(char(0x80 | ((cp >> 6) & 0x3F)));
            s.push_back(char(0x80 | (cp & 0x3F)));
        } else {
            s.push_back(char(0xF0 | (cp >> 18)));
            s.push_back(char(0x80 | ((cp >> 12) & 0x3F)));
            s.push_back(char(0x80 | ((cp >> 6) & 0x3F)));
            s.push_back(char(0x80 | (cp & 0x3F)));
        }
    };
    while (pos < line.size()) {
        char c = line[pos++];
        if (c == '"') {
            out = std::move(s);
            return true;
        }
        if (c != '\\') {
            s.push_back(c);
            continue;
        }
        if (pos >= line.size()) {
            return false;
        }
        char e = line[pos++];
        switch (e) {
        case '"': s.push_back('"'); break;
        case '\\': s.push_back('\\'); break;
        case '/': s.push_back('/'); break;
        case 'b': s.push_back('\b'); break;
        case 'f': s.push_back('\f'); break;
        case 'n': s.push_back('\n'); break;
        case 'r': s.push_back('\r'); break;
        case 't': s.push_back('\t'); break;
        case 'u': {
            unsigned cp = 0;
            if (!codepoint(cp)) {
                return false;
            }
            // surrogate pair?
            if (cp >= 0xD800 && cp <= 0xDBFF && pos + 1 < line.size() &&
                line[pos] == '\\' && line[pos + 1] == 'u') {
                pos += 2;
                unsigned lo = 0;
                if (!codepoint(lo)) {
                    return false;
                }
                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
            }
            appendUtf8(cp);
            break;
        }
        default:
            return false;
        }
    }
    return false;
}

bool commitTo(fcitx::Instance *instance, const std::string &text) {
    auto *ic = instance->inputContextManager().lastFocusedInputContext();
    if (!ic || !ic->hasFocus()) {
        return false;
    }
    ic->commitString(text);
    return true;
}

} // namespace

AqelioCommit::AqelioCommit(fcitx::Instance *instance) : instance_(instance) {
    openSocket();
}

AqelioCommit::~AqelioCommit() {
    closeSocket();
}

void AqelioCommit::openSocket() {
    const std::string path = socketPath();
    if (path.size() >= sizeof(sockaddr_un::sun_path)) {
        FCITX_ERROR() << "aqelio-fcitx5: socket path is too long";
        return;
    }
    const std::string dir = path.substr(0, path.rfind('/'));
    ::mkdir(dir.c_str(), 0700);

    if (::access(path.c_str(), F_OK) == 0) {
        // stale leftover from a dead fcitx5? probe: if connect succeeds,
        // another instance is live and we must not clobber it.
        int probe = ::socket(AF_UNIX, SOCK_STREAM, 0);
        sockaddr_un addr{};
        addr.sun_family = AF_UNIX;
        std::strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
        bool alive = probe >= 0 && ::connect(probe, (sockaddr *)&addr, sizeof(addr)) == 0;
        if (probe >= 0) {
            ::close(probe);
        }
        if (alive) {
            FCITX_WARN() << "aqelio-fcitx5: another listener already owns " << path;
            return;
        }
        ::unlink(path.c_str());
    }

    listenFd_ = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (listenFd_ < 0) {
        FCITX_ERROR() << "aqelio-fcitx5: socket(): " << std::strerror(errno);
        return;
    }
    sockaddr_un addr{};
    addr.sun_family = AF_UNIX;
    std::strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
    if (::bind(listenFd_, (sockaddr *)&addr, sizeof(addr)) != 0) {
        FCITX_ERROR() << "aqelio-fcitx5: bind " << path << ": " << std::strerror(errno);
        ::close(listenFd_);
        listenFd_ = -1;
        return;
    }
    ::chmod(path.c_str(), 0600);
    if (::listen(listenFd_, 4) != 0) {
        FCITX_ERROR() << "aqelio-fcitx5: listen: " << std::strerror(errno);
        closeSocket();
        return;
    }

    // fcitx 5.1: Instance::eventLoop(); addIOEvent keeps working while we
    // hold the returned EventSourceIO.
    auto *loop = &instance_->eventLoop();
    ioSource_ = loop->addIOEvent(
        listenFd_, fcitx::IOEventFlag::In,
        [this](fcitx::EventSourceIO *, int, fcitx::IOEventFlags) {
            onClient();
            return true;
        });
    FCITX_INFO() << "aqelio-fcitx5: listening on " << path;
}

void AqelioCommit::closeSocket() {
    ioSource_.reset();
    if (listenFd_ >= 0) {
        ::close(listenFd_);
        listenFd_ = -1;
        ::unlink(socketPath().c_str());
    }
}

void AqelioCommit::onClient() {
    int client = ::accept4(listenFd_, nullptr, nullptr, SOCK_CLOEXEC | SOCK_NONBLOCK);
    if (client < 0) {
        if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
            return;
        }
        FCITX_ERROR() << "aqelio-fcitx5: accept: " << std::strerror(errno);
        return;
    }
    using namespace std::chrono;
    const auto deadline = steady_clock::now() + milliseconds(200);
    constexpr size_t maxRequestBytes = 64 * 1024;
    std::string line;
    while (line.size() < maxRequestBytes) {
        const auto remaining = ceil<milliseconds>(deadline - steady_clock::now()).count();
        if (remaining <= 0) {
            break;
        }
        pollfd p{client, POLLIN, 0};
        int pr = ::poll(&p, 1, static_cast<int>(remaining));
        if (pr <= 0) {
            break;
        }
        char buf[4096];
        ssize_t n = ::read(client, buf, std::min(sizeof(buf), maxRequestBytes - line.size()));
        if (n <= 0) {
            break;
        }
        line.append(buf, size_t(n));
        if (line.find('\n') != std::string::npos) {
            break;
        }
    }
    std::string text;
    const char *reply = "err invalid request\n";
    if (!line.empty() && line.back() == '\n' && extractText(line, text) && !text.empty()) {
        reply = commitTo(instance_, text) ? "ok\n" : "err no focused input context\n";
    }
    ::send(client, reply, std::strlen(reply), MSG_NOSIGNAL);
    ::close(client);
}

} // namespace aqelio
