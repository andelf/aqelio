#include "aqelio.h"

#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>

namespace aqelio {

class AqelioCommitFactory : public fcitx::AddonFactory {
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        return new AqelioCommit(manager->instance());
    }
};

} // namespace aqelio

FCITX_ADDON_FACTORY(aqelio::AqelioCommitFactory)
