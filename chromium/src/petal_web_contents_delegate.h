// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Public `content::WebContentsDelegate` subclass forwarding tab lifecycle,
// loading, title, audio-mute, and find-in-page events back to Rust (`petal::ffi`)
// via opaque `(bridge_token, tab_id, generation)` value payloads (zero raw Rust
// pointers; callbacks enqueue onto Rust's bounded non-blocking MPSC channel).

#ifndef PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_
#define PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_

#include <cstdint>
#include <functional>
#include <memory>

#include "content/public/browser/web_contents_delegate.h"

namespace content {
class BrowserContext;
class WebContents;
}

namespace petal {

class PetalWebContentsDelegate final : public content::WebContentsDelegate {
 public:
  explicit PetalWebContentsDelegate(uint64_t tab_id,
                                    uint64_t bridge_token = 0,
                                    uint64_t generation = 0,
                                    std::function<void()> request_close = {});
  ~PetalWebContentsDelegate() override;

  PetalWebContentsDelegate(const PetalWebContentsDelegate&) = delete;
  PetalWebContentsDelegate& operator=(const PetalWebContentsDelegate&) = delete;

  std::unique_ptr<content::WebContents> CreateContents(
      content::BrowserContext& context);

  bool TakeFocus(content::WebContents* source, bool reverse) override;
  content::KeyboardEventProcessingResult PreHandleKeyboardEvent(
      content::WebContents* source,
      const input::NativeWebKeyboardEvent& event) override;

  void LoadingStateChanged(content::WebContents* source,
                           bool should_show_loading_ui) override;
  void CloseContents(content::WebContents* source) override;

  // Transitions `source` to hidden (0 MB tile policy via `cc::ManagedMemoryPolicy`),
  // optionally freezes background timers, and runs PartitionAlloc reclamation.
  void EvictTilesWhenHidden(content::WebContents* source, bool freeze_page);

  uint64_t tab_id() const { return tab_id_; }
  uint64_t bridge_token() const { return bridge_token_; }
  uint64_t generation() const { return generation_; }
  bool close_requested() const { return closed_; }

 private:
  class ContentsObserver;

  void EnsureObserver(content::WebContents* source);

  uint64_t tab_id_;
  uint64_t bridge_token_;
  uint64_t generation_;
  std::function<void()> request_close_;
  bool closed_ = false;
  std::unique_ptr<ContentsObserver> observer_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_WEB_CONTENTS_DELEGATE_H_
