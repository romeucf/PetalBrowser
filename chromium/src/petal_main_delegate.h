// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// Minimal `content::ContentMainDelegate` subclass initializing Petal's stripped
// Chromium //content process tree with PartitionAlloc preserved untouched.

#ifndef PETAL_CONTENT_PETAL_MAIN_DELEGATE_H_
#define PETAL_CONTENT_PETAL_MAIN_DELEGATE_H_

#include <memory>

#include "content/public/app/content_main_delegate.h"
#include "petal/petal_content_browser_client.h"
#include "petal/petal_memory_reclaim.h"

namespace petal {

class PetalMainDelegate final : public content::ContentMainDelegate {
 public:
  explicit PetalMainDelegate(PetalBrowserClientConfig config);
  ~PetalMainDelegate() override;

  PetalMainDelegate(const PetalMainDelegate&) = delete;
  PetalMainDelegate& operator=(const PetalMainDelegate&) = delete;

  std::optional<int> BasicStartupComplete() override;
  content::ContentBrowserClient* CreateContentBrowserClient() override;
  content::ContentRendererClient* CreateContentRendererClient() override;

 private:
  PetalBrowserClientConfig config_;
  std::unique_ptr<PetalContentBrowserClient> browser_client_;
  std::unique_ptr<PetalContentRendererClient> renderer_client_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_MAIN_DELEGATE_H_
