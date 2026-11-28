// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)

#include "petal/petal_main_delegate.h"

#include "base/command_line.h"
#include "petal/include/petal_content_abi.h"

extern "C" uint32_t petal_content_abi_version(void) {
  return PETAL_CONTENT_ABI_VERSION;
}

namespace petal {

PetalMainDelegate::PetalMainDelegate(PetalBrowserClientConfig config)
    : config_(std::move(config)) {}

PetalMainDelegate::~PetalMainDelegate() = default;

std::optional<int> PetalMainDelegate::BasicStartupComplete() {
  // Apply audited Chromium 159 //content browser-process switches and
  // `--enable-features` / `--disable-features` BEFORE `base::FeatureList`
  // initializes (so browser-side features like `SpareRendererForSitePerProcess`,
  // `BackForwardCache`, `NetworkServiceInProcess`, and `--renderer-process-limit`
  // take effect in the browser process with zero ignored //chrome switches).
  if (auto* cmd = base::CommandLine::ForCurrentProcess()) {
    PetalContentBrowserClient::ApplyBrowserProcessStartupSwitches(cmd, config_);
  }
  return std::nullopt;
}

content::ContentBrowserClient* PetalMainDelegate::CreateContentBrowserClient() {
  if (!browser_client_) {
    browser_client_ = std::make_unique<PetalContentBrowserClient>(config_);
  }
  return browser_client_.get();
}

content::ContentRendererClient*
PetalMainDelegate::CreateContentRendererClient() {
  if (!renderer_client_) {
    renderer_client_ = std::make_unique<PetalContentRendererClient>();
  }
  return renderer_client_.get();
}

}  // namespace petal
