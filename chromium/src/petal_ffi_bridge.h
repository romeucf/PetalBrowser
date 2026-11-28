#ifndef PETAL_CONTENT_PETAL_FFI_BRIDGE_H_
#define PETAL_CONTENT_PETAL_FFI_BRIDGE_H_

#include <cstdint>

namespace content {
class WebContents;
}

namespace petal {

class PetalWebContentsDelegate;

// The native delegate owns the binding. Rust uses only its generation-checked
// numeric tab identity, and no WebContents address crosses the FFI boundary.
void BindLiveWebContents(uint64_t token,
                         uint64_t tab,
                         uint64_t generation,
                         const PetalWebContentsDelegate* owner,
                         content::WebContents* web_contents);
void UnbindLiveWebContents(uint64_t token,
                           uint64_t tab,
                           uint64_t generation,
                           const PetalWebContentsDelegate* owner);
bool SetWebAccessibilityForTab(uint64_t token,
                               uint64_t tab,
                               uint64_t generation,
                               bool enabled);
bool FocusWebContentsForTab(uint64_t token,
                            uint64_t tab,
                            uint64_t generation,
                            bool through_tab,
                            bool reverse);

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_FFI_BRIDGE_H_
