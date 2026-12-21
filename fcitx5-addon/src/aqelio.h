#pragma once

#include <fcitx/addoninstance.h>
#include <fcitx/instance.h>
#include <fcitx-utils/event.h>

#include <memory>
#include <string>

namespace aqelio {

/// fcitx5 addon that listens on $XDG_RUNTIME_DIR/aqelio/fcitx5.sock.
/// For each `{"text":"…"}\n` line it commits the text to the currently
/// focused input context (textCommit) and replies `ok\n`. This gives aqelio
/// a direct text delivery channel independent of the clipboard.
class AqelioCommit : public fcitx::AddonInstance {
public:
    explicit AqelioCommit(fcitx::Instance *instance);
    ~AqelioCommit() override;

private:
    void openSocket();
    void closeSocket();
    /// Invoked by the fcitx5 event loop when the listener socket is readable.
    void acceptClient();
    void readClient();
    void closeClient();

    fcitx::Instance *instance_;
    int listenFd_ = -1;
    std::unique_ptr<fcitx::EventSourceIO> ioSource_;
    int clientFd_ = -1;
    std::string clientLine_;
    std::unique_ptr<fcitx::EventSourceIO> clientSource_;
    std::unique_ptr<fcitx::EventSourceTime> clientTimer_;
};

} // namespace aqelio
