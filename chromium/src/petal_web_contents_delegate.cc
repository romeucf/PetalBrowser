// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Bridges public `content::WebContentsDelegate` callbacks into Rust's bounded
// non-blocking MPSC queue (`petal::ffi::on_engine_event`) strictly on
// `content::BrowserThread::UI` with zero raw Rust pointers and zero re-entrancy.

#include "petal/petal_web_contents_delegate.h"

#include <string>
#include <utility>

#include "base/check.h"
#include "components/input/native_web_keyboard_event.h"
#include "content/public/browser/browser_thread.h"
#include "content/public/browser/keyboard_event_processing_result.h"
#include "content/public/browser/navigation_handle.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_observer.h"
#include "petal/crates/petal-ffi/src/bridge.rs.h"
#include "petal/petal_ffi_bridge.h"
#include "petal/petal_memory_reclaim.h"
#include "ui/events/keycodes/keyboard_codes.h"
#include "url/gurl.h"

namespace petal {

namespace {

petal::ffi::FfiEngineEvent MakeDelegateEvent(petal::ffi::FfiEventKind kind,
                                             uint64_t bridge_token,
                                             uint64_t tab_id,
                                             uint64_t generation) {
  petal::ffi::FfiEngineEvent ev{};
  ev.bridge_token = bridge_token;
  ev.kind = kind;
  ev.tab_id = tab_id;
  ev.generation = generation;
  ev.profile = petal::ffi::FfiProfileMode::Normal;
  ev.nav_kind = petal::ffi::FfiNavigationKind::WebUrl;
  ev.from_lifecycle = petal::ffi::FfiTabLifecycleState::Active;
  ev.to_lifecycle = petal::ffi::FfiTabLifecycleState::Active;
  ev.reload_mode = petal::ffi::FfiReloadMode::Normal;
  ev.pressure_level = petal::ffi::FfiMemoryPressureLevel::Moderate;
  ev.zoom_factor = 1.0;
  return ev;
}

}  // namespace

class PetalWebContentsDelegate::ContentsObserver final
    : public content::WebContentsObserver {
 public:
  ContentsObserver(content::WebContents* web_contents,
                   uint64_t bridge_token,
                   uint64_t tab_id,
                   uint64_t generation)
      : content::WebContentsObserver(web_contents),
        bridge_token_(bridge_token),
        tab_id_(tab_id),
        generation_(generation) {}

  void DidFinishNavigation(content::NavigationHandle* navigation) override {
    DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
    if (!navigation->IsInPrimaryMainFrame() || !navigation->HasCommitted() ||
        !bridge_token_ || !ffi::is_bridge_token_active(bridge_token_)) {
      return;
    }
    auto event = MakeDelegateEvent(ffi::FfiEventKind::NavigationCommitted,
                                   bridge_token_, tab_id_, generation_);
    event.text_primary = rust::String::lossy(navigation->GetURL().spec());
    ffi::on_engine_event(std::move(event));
  }

  void DidReceiveFindReply(int request_id,
                           int number_of_matches,
                           const gfx::Rect& selection_rect,
                           int active_match_ordinal,
                           bool final_update) override {
    DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
    (void)request_id;
    (void)selection_rect;
    auto* wc = web_contents();
    if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
        (wc != nullptr && wc->IsBeingDestroyed()) || !final_update ||
        bridge_token_ == 0 || !petal::ffi::is_bridge_token_active(bridge_token_)) {
      return;
    }
    auto ev = MakeDelegateEvent(petal::ffi::FfiEventKind::FindReply,
                                bridge_token_, tab_id_, generation_);
    ev.total_matches =
        number_of_matches > 0 ? static_cast<uint32_t>(number_of_matches) : 0u;
    ev.match_ordinal = active_match_ordinal > 0
                           ? static_cast<uint32_t>(active_match_ordinal)
                           : 0u;
    petal::ffi::on_engine_event(std::move(ev));
  }

 private:
  uint64_t bridge_token_;
  uint64_t tab_id_;
  uint64_t generation_;
};

PetalWebContentsDelegate::PetalWebContentsDelegate(uint64_t tab_id,
                                                   uint64_t bridge_token,
                                                   uint64_t generation,
                                                   std::function<void()> request_close)
    : tab_id_(tab_id),
      bridge_token_(bridge_token),
      generation_(generation),
      request_close_(std::move(request_close)) {}

PetalWebContentsDelegate::~PetalWebContentsDelegate() {
  closed_ = true;
  observer_.reset();
  if (bridge_token_)
    UnbindLiveWebContents(bridge_token_, tab_id_, generation_, this);
}

std::unique_ptr<content::WebContents>
PetalWebContentsDelegate::CreateContents(content::BrowserContext& context) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  auto contents = content::WebContents::Create(
      content::WebContents::CreateParams(&context));
  contents->SetDelegate(this);
  BindLiveWebContents(bridge_token_, tab_id_, generation_, this, contents.get());
  EnsureObserver(contents.get());
  return contents;
}

void PetalWebContentsDelegate::EnsureObserver(
    content::WebContents* source) {
  if (source == nullptr || source->IsBeingDestroyed()) {
    return;
  }
  if (!observer_ || observer_->web_contents() != source) {
    observer_ = std::make_unique<ContentsObserver>(
        source, bridge_token_, tab_id_, generation_);
  }
}

bool PetalWebContentsDelegate::TakeFocus(content::WebContents* source,
                                         bool reverse) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      closed_ || (source != nullptr && source->IsBeingDestroyed()) ||
      !bridge_token_ || !ffi::is_bridge_token_active(bridge_token_))
    return false;
  BindLiveWebContents(bridge_token_, tab_id_, generation_, this, source);
  EnsureObserver(source);
  auto event = MakeDelegateEvent(ffi::FfiEventKind::ChromeFocusRequested,
                                 bridge_token_, tab_id_, generation_);
  event.flag = reverse;
  event.focus_through_tab = true;
  ffi::on_engine_event(std::move(event));
  return true;
}

content::KeyboardEventProcessingResult
PetalWebContentsDelegate::PreHandleKeyboardEvent(
    content::WebContents* source,
    const input::NativeWebKeyboardEvent& event) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  using Result = content::KeyboardEventProcessingResult;
  using Type = blink::WebInputEvent::Type;
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      closed_ || (source != nullptr && source->IsBeingDestroyed()) ||
      (event.GetType() != Type::kRawKeyDown && event.GetType() != Type::kKeyDown) ||
      event.windows_key_code != ui::VKEY_F6 ||
      (event.GetModifiers() & (blink::WebInputEvent::kControlKey |
                               blink::WebInputEvent::kAltKey |
                               blink::WebInputEvent::kMetaKey)) ||
      !bridge_token_ || !ffi::is_bridge_token_active(bridge_token_)) {
    return Result::NOT_HANDLED;
  }
  BindLiveWebContents(bridge_token_, tab_id_, generation_, this, source);
  EnsureFindObserver(source);
  auto forwarded = MakeDelegateEvent(ffi::FfiEventKind::ChromeFocusRequested,
                                     bridge_token_, tab_id_, generation_);
  ffi::on_engine_event(std::move(forwarded));
  return Result::HANDLED;
}

void PetalWebContentsDelegate::LoadingStateChanged(
    content::WebContents* source,
    bool should_show_loading_ui) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      closed_ || (source != nullptr && source->IsBeingDestroyed()) ||
      bridge_token_ == 0 || !petal::ffi::is_bridge_token_active(bridge_token_)) {
    return;
  }
  BindLiveWebContents(bridge_token_, tab_id_, generation_, this, source);
  EnsureObserver(source);
  auto ev = MakeDelegateEvent(petal::ffi::FfiEventKind::LoadingStateChanged,
                              bridge_token_, tab_id_, generation_);
  ev.flag = should_show_loading_ui;
  petal::ffi::on_engine_event(std::move(ev));
}

void PetalWebContentsDelegate::CloseContents(content::WebContents* source) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  (void)source;
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI)) {
    return;
  }
  if (closed_) {
    return;
  }
  closed_ = true;
  observer_.reset();
  // Always unbind live WebContents / ScopedAccessibilityMode even when the Rust
  // bridge token was already unregistered during shutdown.
  if (bridge_token_ != 0) {
    UnbindLiveWebContents(bridge_token_, tab_id_, generation_, this);
  }
  if (request_close_) {
    request_close_();
    return;
  }
  if (bridge_token_ == 0 || !petal::ffi::is_bridge_token_active(bridge_token_)) {
    return;
  }
  // Copy identifiers by value before enqueuing so teardown cannot UaF.
  auto ev = MakeDelegateEvent(petal::ffi::FfiEventKind::TabDestroyed,
                              bridge_token_, tab_id_, generation_);
  petal::ffi::on_engine_event(std::move(ev));
}

void PetalWebContentsDelegate::EvictTilesWhenHidden(
    content::WebContents* source,
    bool freeze_page) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI)) {
    return;
  }
  EvictHiddenTabTilesAndReclaim(source, freeze_page);
}

}  // namespace petal
