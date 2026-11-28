#include "petal/petal_ffi_bridge.h"

#include <map>
#include <memory>
#include <tuple>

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

using Key = std::tuple<uint64_t, uint64_t, uint64_t>;
struct Binding {
  raw_ptr<const PetalWebContentsDelegate> owner;
  base::WeakPtr<content::WebContents> contents;
};

std::map<Key, Binding>& LiveContents() {
  static base::NoDestructor<std::map<Key, Binding>> bindings;
  return *bindings;
}

content::WebContents* FindLiveContents(uint64_t token,
                                      uint64_t tab,
                                      uint64_t generation) {
  auto& bindings = LiveContents();
  const auto it = bindings.find({token, tab, generation});
  return it == bindings.end() ? nullptr : it->second.contents.get();
}

void ReleaseRequest(content::WebContents* web_contents) {
  if (web_contents) {
    if (auto* state = WebAccessibility::FromWebContents(web_contents))
      state->EnableWebAccessibility(false);
  }
}

}  // namespace

void BindLiveWebContents(uint64_t token,
                         uint64_t tab,
                         uint64_t generation,
                         const PetalWebContentsDelegate* owner,
                         content::WebContents* web_contents) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!web_contents)
    return;
  auto& bindings = LiveContents();
  const Key key{token, tab, generation};
  base::WeakPtr<content::WebContents> previous;
  if (const auto it = bindings.find(key); it != bindings.end()) {
    if (it->second.contents.get() == web_contents && it->second.owner == owner)
      return;
    if (it->second.contents.get() != web_contents)
      previous = it->second.contents;
  }
  bindings.insert_or_assign(key, Binding{owner, web_contents->GetWeakPtr()});
  ReleaseRequest(previous.get());
}

void UnbindLiveWebContents(uint64_t token,
                           uint64_t tab,
                           uint64_t generation,
                           const PetalWebContentsDelegate* owner) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
  if (!token)
    return;
  auto& bindings = LiveContents();
  const auto it = bindings.find({token, tab, generation});
  if (it != bindings.end() && it->second.owner == owner) {
    auto contents = it->second.contents;
    bindings.erase(it);
    ReleaseRequest(contents.get());
  }
}

bool SetWebAccessibilityForTab(uint64_t token,
                               uint64_t tab,
                               uint64_t generation,
                               bool enabled) {
  DCHECK_CURRENTLY_ON(content::BrowserThread::UI);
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
