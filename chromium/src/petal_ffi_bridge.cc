#include "petal/petal_ffi_bridge.h"

#include <map>
#include <memory>
#include <tuple>
#include <vector>

#include "base/check.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "base/no_destructor.h"
#include "content/public/browser/browser_accessibility_state.h"
#include "content/public/browser/browser_thread.h"
#include "content/public/browser/scoped_accessibility_mode.h"
#include "content/public/browser/web_contents.h"
#include "content/public/browser/web_contents_user_data.h"
#include "petal/petal_web_contents_delegate.h"
#include "ui/accessibility/ax_mode.h"

namespace petal {
namespace {

class WebAccessibility final
    : public content::WebContentsUserData<WebAccessibility> {
 public:
  void EnableWebAccessibility(bool enabled) {
    if (!enabled) {
      mode_.reset();
      return;
    }
    if (mode_)
      return;

    auto& web_contents = GetWebContents();
    mode_ = content::BrowserAccessibilityState::GetInstance()
                ->CreateScopedModeForWebContents(&web_contents,
                                                 ui::kAXModeWebContentsOnly);
  }

 private:
  friend class content::WebContentsUserData<WebAccessibility>;
  explicit WebAccessibility(content::WebContents* web_contents)
      : WebContentsUserData(*web_contents) {}

  std::unique_ptr<content::ScopedAccessibilityMode> mode_;
  WEB_CONTENTS_USER_DATA_KEY_DECL();
};

WEB_CONTENTS_USER_DATA_KEY_IMPL(WebAccessibility);

// RTTI-free per-WebContents tab binding metadata so `CreateURLLoaderThrottles`
// can resolve `tab_id` safely without unchecked `static_cast` on `GetDelegate()`.
class TabBindingMetadata final
    : public content::WebContentsUserData<TabBindingMetadata> {
 public:
  void SetTabId(uint64_t tab_id) { tab_id_ = tab_id; }
  uint64_t tab_id() const { return tab_id_; }

 private:
  friend class content::WebContentsUserData<TabBindingMetadata>;
  explicit TabBindingMetadata(content::WebContents* web_contents)
      : WebContentsUserData(*web_contents) {}

  uint64_t tab_id_ = 0;
  WEB_CONTENTS_USER_DATA_KEY_DECL();
};

WEB_CONTENTS_USER_DATA_KEY_IMPL(TabBindingMetadata);

using Key = std::tuple<uint64_t, uint64_t, uint64_t>;
struct Binding {
  raw_ptr<const PetalWebContentsDelegate> owner;
  base::WeakPtr<content::WebContents> contents;
};

std::map<Key, Binding>& LiveContents() {
  static base::NoDestructor<std::map<Key, Binding>> bindings;
  return *bindings;
}

bool CanUnbindOnCurrentThread() {
  if (!content::BrowserThread::IsThreadInitialized(
          content::BrowserThread::UI)) {
    // Late browser teardown after UI thread task runner shutdown: still allow
    // map erasure so `raw_ptr<const PetalWebContentsDelegate>` never dangles.
    return true;
  }
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  return content::BrowserThread::CurrentlyOn(content::BrowserThread::UI);
}

content::WebContents* FindLiveContents(uint64_t token,
                                      uint64_t tab,
                                      uint64_t generation) {
  auto& bindings = LiveContents();
  const auto it = bindings.find({token, tab, generation});
  if (it == bindings.end()) {
    return nullptr;
  }
  content::WebContents* web_contents = it->second.contents.get();
  if (!web_contents) {
    // Prune dead WeakPtr entry so stale `raw_ptr<const PetalWebContentsDelegate>`
    // cannot outlive a destroyed WebContents.
    bindings.erase(it);
    return nullptr;
  }
  if (web_contents->IsBeingDestroyed()) {
    return nullptr;
  }
  return web_contents;
}

void ReleaseRequest(content::WebContents* web_contents) {
  if (web_contents && !web_contents->IsBeingDestroyed()) {
    if (auto* state = WebAccessibility::FromWebContents(web_contents))
      state->EnableWebAccessibility(false);
    if (auto* meta = TabBindingMetadata::FromWebContents(web_contents))
      meta->SetTabId(0);
  }
}

}  // namespace

void BindLiveWebContents(uint64_t token,
                         uint64_t tab,
                         uint64_t generation,
                         const PetalWebContentsDelegate* owner,
                         content::WebContents* web_contents) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      !token || !owner || !web_contents || web_contents->IsBeingDestroyed()) {
    return;
  }
  auto& bindings = LiveContents();
  const Key key{token, tab, generation};
  base::WeakPtr<content::WebContents> previous;
  if (const auto it = bindings.find(key); it != bindings.end()) {
    if (it->second.contents.get() == web_contents && it->second.owner == owner) {
      TabBindingMetadata::CreateForWebContents(web_contents);
      TabBindingMetadata::FromWebContents(web_contents)->SetTabId(tab);
      return;
    }
    if (it->second.contents.get() != web_contents)
      previous = it->second.contents;
  }
  bindings.insert_or_assign(key, Binding{owner, web_contents->GetWeakPtr()});
  TabBindingMetadata::CreateForWebContents(web_contents);
  TabBindingMetadata::FromWebContents(web_contents)->SetTabId(tab);
  ReleaseRequest(previous.get());
}

void UnbindLiveWebContents(uint64_t token,
                           uint64_t tab,
                           uint64_t generation,
                           const PetalWebContentsDelegate* owner) {
  if (!token || !CanUnbindOnCurrentThread()) {
    return;
  }
  const bool ui_active =
      content::BrowserThread::IsThreadInitialized(content::BrowserThread::UI);
  auto& bindings = LiveContents();
  const auto it = bindings.find({token, tab, generation});
  if (it != bindings.end() && it->second.owner == owner) {
    auto contents = it->second.contents;
    bindings.erase(it);
    if (ui_active) {
      ReleaseRequest(contents.get());
    }
  }
}

void UnbindTabWebContents(uint64_t token, uint64_t tab, uint64_t generation) {
  if (!token || !CanUnbindOnCurrentThread()) {
    return;
  }
  const bool ui_active =
      content::BrowserThread::IsThreadInitialized(content::BrowserThread::UI);
  auto& bindings = LiveContents();
  const auto it = bindings.find({token, tab, generation});
  if (it != bindings.end()) {
    auto contents = it->second.contents;
    bindings.erase(it);
    if (ui_active) {
      ReleaseRequest(contents.get());
    }
  }
}

void UnbindAllWebContentsForBridge(uint64_t token) {
  if (!token || !CanUnbindOnCurrentThread()) {
    return;
  }
  const bool ui_active =
      content::BrowserThread::IsThreadInitialized(content::BrowserThread::UI);
  auto& bindings = LiveContents();
  std::vector<base::WeakPtr<content::WebContents>> released;
  for (auto it = bindings.begin(); it != bindings.end();) {
    if (std::get<0>(it->first) == token) {
      released.push_back(it->second.contents);
      it = bindings.erase(it);
    } else {
      ++it;
    }
  }
  // Release scoped accessibility modes strictly AFTER erasing map entries so
  // re-entrant delegate callbacks cannot observe or invalidate iterators.
  if (ui_active) {
    for (const auto& contents : released) {
      ReleaseRequest(contents.get());
    }
  }
}

uint64_t LookupBoundTabId(content::WebContents* web_contents) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      !web_contents || web_contents->IsBeingDestroyed()) {
    return 0;
  }
  if (auto* meta = TabBindingMetadata::FromWebContents(web_contents)) {
    return meta->tab_id();
  }
  return 0;
}

bool SetWebAccessibilityForTab(uint64_t token,
                               uint64_t tab,
                               uint64_t generation,
                               bool enabled) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      !token) {
    return false;
  }
  auto* web_contents = FindLiveContents(token, tab, generation);
  if (!enabled) {
    ReleaseRequest(web_contents);
    return true;
  }
  if (!web_contents)
    return false;

  WebAccessibility::CreateForWebContents(web_contents);
  WebAccessibility::FromWebContents(web_contents)->EnableWebAccessibility(true);
  return true;
}

bool FocusWebContentsForTab(uint64_t token,
                            uint64_t tab,
                            uint64_t generation,
                            bool through_tab,
                            bool reverse) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!content::BrowserThread::CurrentlyOn(content::BrowserThread::UI) ||
      !token) {
    return false;
  }
  auto* web_contents = FindLiveContents(token, tab, generation);
  if (!web_contents)
    return false;
  if (through_tab)
    web_contents->FocusThroughTabTraversal(reverse);
  else
    web_contents->Focus();
  return true;
}

}  // namespace petal
