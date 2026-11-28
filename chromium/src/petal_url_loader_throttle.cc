// Copyright (c) 2026 Romeu Couto — Petal Browser (MIT License)

#include "petal/petal_url_loader_throttle.h"

#include <utility>

#include "net/base/net_errors.h"
#include "net/url_request/redirect_info.h"
#include "petal/crates/petal-ffi/src/bridge.rs.h"
#include "services/network/public/cpp/resource_request.h"
#include "services/network/public/mojom/url_response_head.mojom.h"
#include "url/gurl.h"

namespace petal {

namespace {

bool IsFilterableUrl(const GURL& url) {
  return url.is_valid() && (url.SchemeIsHTTPOrHTTPS() || url.SchemeIsWSOrWSS());
}

}  // namespace

PetalUrlLoaderThrottle::PetalUrlLoaderThrottle(uint64_t bridge_token,
                                               uint64_t tab_id,
                                               std::string document_url)
    : bridge_token_(bridge_token),
      tab_id_(tab_id),
      document_url_(std::move(document_url)) {}

PetalUrlLoaderThrottle::~PetalUrlLoaderThrottle() = default;

std::string_view PetalUrlLoaderThrottle::ResourceTypeToAdblockString(
    blink::mojom::ResourceType resource_type) {
  using blink::mojom::ResourceType;
  switch (resource_type) {
    case ResourceType::kMainFrame:
      return "document";
    case ResourceType::kSubFrame:
      return "subdocument";
    case ResourceType::kStylesheet:
      return "stylesheet";
    case ResourceType::kScript:
    case ResourceType::kWorker:
    case ResourceType::kSharedWorker:
    case ResourceType::kServiceWorker:
      return "script";
    case ResourceType::kImage:
    case ResourceType::kFavicon:
      return "image";
    case ResourceType::kFontResource:
      return "font";
    case ResourceType::kObject:
    case ResourceType::kPluginResource:
      return "object";
    case ResourceType::kMedia:
      return "media";
    case ResourceType::kXhr:
      return "xmlhttprequest";
    case ResourceType::kPing:
    case ResourceType::kNavigationPreloadMainFrame:
    case ResourceType::kNavigationPreloadSubFrame:
      return "ping";
    case ResourceType::kCspReport:
      return "csp_report";
    case ResourceType::kSubResource:
    case ResourceType::kPrefetch:
    case ResourceType::kXslt:
      return "other";
  }
  return "other";
}

std::string PetalUrlLoaderThrottle::ResolveSourceUrl(
    const network::ResourceRequest& request,
    const std::string& fallback_document_url) {
  if (!fallback_document_url.empty()) {
    return fallback_document_url;
  }
  if (request.request_initiator.has_value() &&
      !request.request_initiator->opaque()) {
    return request.request_initiator->Serialize();
  }
  if (request.site_for_cookies.site().scheme().length() > 0 &&
      !request.site_for_cookies.site().opaque()) {
    return request.site_for_cookies.site().Serialize();
  }
  if (request.referrer.is_valid()) {
    return request.referrer.spec();
  }
  return {};
}

void PetalUrlLoaderThrottle::WillStartRequest(network::ResourceRequest* request,
                                              bool* defer) {
  *defer = false;
  if (request == nullptr || !IsFilterableUrl(request->url)) {
    return;
  }

  const auto resource_type = static_cast<blink::mojom::ResourceType>(
      request->resource_type);
  const std::string_view resource_type_str =
      ResourceTypeToAdblockString(resource_type);
  const std::string url_spec = request->url.spec();
  const std::string source_url = ResolveSourceUrl(*request, document_url_);

  last_source_url_ = source_url;
  last_resource_type_.assign(resource_type_str.data(),
                             resource_type_str.size());

  const petal::ffi::FfiThrottleDecision decision =
      petal::ffi::ffi_on_adblock_check_request(
          bridge_token_, tab_id_,
          rust::Str(url_spec.data(), url_spec.size()),
          rust::Str(source_url.data(), source_url.size()),
          rust::Str(resource_type_str.data(), resource_type_str.size()));

  if (decision == petal::ffi::FfiThrottleDecision::Cancel && delegate_) {
    delegate_->CancelWithError(net::ERR_BLOCKED_BY_CLIENT, "PetalAdblock");
  }
}

void PetalUrlLoaderThrottle::WillRedirectRequest(
    net::RedirectInfo* redirect_info,
    const network::mojom::URLResponseHead& response_head,
    bool* defer,
    std::vector<std::string>* to_be_removed_request_headers,
    net::HttpRequestHeaders* modified_request_headers,
    net::HttpRequestHeaders* modified_cors_exempt_request_headers) {
  (void)response_head;
  (void)to_be_removed_request_headers;
  (void)modified_request_headers;
  (void)modified_cors_exempt_request_headers;
  *defer = false;

  if (redirect_info == nullptr || !IsFilterableUrl(redirect_info->new_url)) {
    return;
  }

  const std::string redirect_url = redirect_info->new_url.spec();
  const std::string_view rtype = last_resource_type_.empty()
                                     ? std::string_view("other")
                                     : std::string_view(last_resource_type_);

  const petal::ffi::FfiThrottleDecision decision =
      petal::ffi::ffi_on_adblock_check_request(
          bridge_token_, tab_id_,
          rust::Str(redirect_url.data(), redirect_url.size()),
          rust::Str(last_source_url_.data(), last_source_url_.size()),
          rust::Str(rtype.data(), rtype.size()));

  if (decision == petal::ffi::FfiThrottleDecision::Cancel && delegate_) {
    delegate_->CancelWithError(net::ERR_BLOCKED_BY_CLIENT, "PetalAdblock");
  }
}

void PetalUrlLoaderThrottle::DetachFromCurrentSequence() {
  // All throttle state consists of value-copied scalars and std::string
  // values with zero sequence-bound pointers or observers.
}

}  // namespace petal
