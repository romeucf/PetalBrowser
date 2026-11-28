// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Public `content::WebContentsDelegate` subclass forwarding tab lifecycle,
// loading, title, audio-mute, and find-in-page events back to Rust (`petal::ffi`)
// via opaque `(bridge_token, tab_id, generation)` value payloads (zero raw Rust
// pointers; callbacks enqueue onto Rust's bounded non-blocking MPSC channel).

#ifndef PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_
#define PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_

#include <cstdint>

#include "content/public/browser/web_contents_delegate.h"

namespace content {
class WebContents;
}

namespace petal {

class PetalWebContentsDelegate final : public content::WebContentsDelegate {
 public:
  explicit PetalWebContentsDelegate(uint64_t tab_id,
                                    uint64_t bridge_token = 0,
                                    uint64_t generation = 0);
  ~PetalWebContentsDelegate() override;

  PetalWebContentsDelegate(const PetalWebContentsDelegate&) = delete;
  PetalWebContentsDelegate& operator=(const PetalWebContentsDelegate&) = delete;

  bool TakeFocus(content::WebContents* source, bool reverse) override;
  content::KeyboardEventProcessingResult PreHandleKeyboardEvent(
      content::WebContents* source,
      const input::NativeWebKeyboardEvent& event) override;

  void NavigationStateChanged(content::WebContents* source,
                              content::InvalidateTypes changed_flags) override;
  void LoadingStateChanged(content::WebContents* source,
                           bool should_show_loading_ui) override;
  void CloseContents(content::WebContents* source) override;
  void FindReply(content::WebContents* web_contents,
                 int request_id,
                 int number_of_matches,
                 const gfx::Rect& selection_rect,
                 int active_match_ordinal,
                 bool final_update) override;

  // Transitions `source` to hidden (0 MB tile policy via `cc::ManagedMemoryPolicy`),
  // optionally freezes background timers, and runs PartitionAlloc reclamation.
  void EvictTilesWhenHidden(content::WebContents* source, bool freeze_page);

  uint64_t tab_id() const { return tab_id_; }
  uint64_t bridge_token() const { return bridge_token_; }
  uint64_t generation() const { return generation_; }

 private:
  uint64_t tab_id_;
  uint64_t bridge_token_;
  uint64_t generation_;
  bool closed_ = false;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_
