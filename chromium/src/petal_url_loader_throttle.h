// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)
//
// `blink::URLLoaderThrottle` implementation attached inside
// `PetalContentBrowserClient::CreateURLLoaderThrottles`, forwarding outbound
// network requests across `petal::ffi::ffi_on_adblock_check_request` to Rust's
// `adblock-rust` 0.13.x engine.

#ifndef PETAL_CONTENT_PETAL_URL_LOADER_THROTTLE_H_
#define PETAL_CONTENT_PETAL_URL_LOADER_THROTTLE_H_

#include <cstdint>
#include <string>
#include <string_view>

#include "third_party/blink/public/common/loader/url_loader_throttle.h"
#include "third_party/blink/public/mojom/loader/resource_load_info.mojom-shared.h"

namespace net {
struct RedirectInfo;
}  // namespace net

namespace network {
struct HttpRequestHeadersUpdateParams;
struct ResourceRequest;
namespace mojom {
class URLResponseHead;
}  // namespace mojom
}  // namespace network

namespace petal {

class PetalUrlLoaderThrottle final : public blink::URLLoaderThrottle {
 public:
  PetalUrlLoaderThrottle(uint64_t bridge_token,
                         uint64_t tab_id,
                         std::string document_url);
  ~PetalUrlLoaderThrottle() override;

  PetalUrlLoaderThrottle(const PetalUrlLoaderThrottle&) = delete;
  PetalUrlLoaderThrottle& operator=(const PetalUrlLoaderThrottle&) = delete;

  // blink::URLLoaderThrottle:
  void WillStartRequest(network::ResourceRequest* request,
                        bool* defer) override;
  void WillRedirectRequest(
      net::RedirectInfo* redirect_info,
      const network::mojom::URLResponseHead& response_head,
      bool* defer,
      network::HttpRequestHeadersUpdateParams* headers_update_params) override;
  void DetachFromCurrentSequence() override;

  static std::string_view ResourceTypeToAdblockString(
      blink::mojom::ResourceType resource_type);
  static std::string ResolveSourceUrl(const network::ResourceRequest& request,
                                      const std::string& fallback_document_url);

 private:
  uint64_t bridge_token_;
  uint64_t tab_id_;
  std::string document_url_;
  std::string last_source_url_;
  std::string last_resource_type_;
};

}  // namespace petal

#endif  // PETAL_CONTENT_PETAL_URL_LOADER_THROTTLE_H_
