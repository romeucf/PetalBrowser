#include <array>
#include <cstdint>
#include <cstdio>
#include <string>
#include <string_view>
#include <utility>

#if defined(_WIN32)
#include <fcntl.h>
#include <io.h>
#endif

#if !defined(PETAL_TRANSLATION_MOCK)
#include <memory>
#include <vector>

#include "sandbox.h"
#include "translator/service.h"

#if defined(PETAL_TRANSLATION_RUY)
#include "cpuinfo.h"
#endif
#endif

namespace {

constexpr std::uint32_t kMaxTextBytes = 8192;
using Header = std::array<unsigned char, 16>;

enum class Kind : unsigned char { Ready = 1, Translate = 2, Result = 3, Error = 4 };
enum class ReadResult { Frame, Eof, Invalid };

template <typename Integer>
Integer Decode(const unsigned char* bytes) {
  Integer value = 0;
  for (std::size_t i = 0; i < sizeof(Integer); ++i)
    value |= static_cast<Integer>(bytes[i]) << (i * 8);
  return value;
}

template <typename Integer>
void Encode(unsigned char* bytes, Integer value) {
  for (std::size_t i = 0; i < sizeof(Integer); ++i)
    bytes[i] = static_cast<unsigned char>(value >> (i * 8));
}

ReadResult ReadRequest(std::uint64_t& id, std::string& text) {
  Header header{};
  const auto count = std::fread(header.data(), 1, header.size(), stdin);
  if (count == 0 && std::feof(stdin))
    return ReadResult::Eof;
  if (count != header.size() || header[0] != 'P' || header[1] != 'T' ||
      header[2] != 1 || header[3] != static_cast<unsigned char>(Kind::Translate))
    return ReadResult::Invalid;
  const auto len = Decode<std::uint32_t>(&header[4]);
  id = Decode<std::uint64_t>(&header[8]);
  if (id == 0 || len > kMaxTextBytes)
    return ReadResult::Invalid;
  text.resize(len);
  return std::fread(text.data(), 1, len, stdin) == len ? ReadResult::Frame
                                                     : ReadResult::Invalid;
}

bool WriteFrame(Kind kind, std::uint64_t id, std::string_view text) {
  if (text.size() > kMaxTextBytes)
    return false;
  Header header{'P', 'T', 1, static_cast<unsigned char>(kind)};
  Encode(&header[4], static_cast<std::uint32_t>(text.size()));
  Encode(&header[8], id);
  return std::fwrite(header.data(), 1, header.size(), stdout) == header.size() &&
         (text.empty() || std::fwrite(text.data(), 1, text.size(), stdout) == text.size()) &&
         std::fflush(stdout) == 0;
}

#if !defined(PETAL_TRANSLATION_MOCK)
using marian::bergamot::BlockingService;
using marian::bergamot::ResponseOptions;
using marian::bergamot::TranslationModel;

std::shared_ptr<TranslationModel> LoadModel(char** args) {
  // All paths come from the local browser model inventory, never the wire.
  auto options = marian::bergamot::parseOptionsFromString(
      "beam-size: 1\n"
      "mini-batch: 1\n"
      "max-length-break: 128\n"
      "max-length-factor: 2.0\n"
      "mini-batch-words: 256\n"
      "workspace: 128\n"
      "skip-cost: true\n"
      "cpu-threads: 0\n"
      "quiet: true\n"
      "quiet-translation: true\n", false);
  options->set("models", std::vector<std::string>{args[1]});
  options->set("vocabs", std::vector<std::string>{args[2], args[3]});
  options->set("shortlist", std::vector<std::string>{args[4], "false"});
  options->set("gemm-precision", std::string(args[5]));
  return std::make_shared<TranslationModel>(options, 1);
}
#endif

template <typename Translate>
int Serve(Translate&& translate) {
  if (!WriteFrame(Kind::Ready, 0, ""))
    return 2;
  std::uint64_t id = 0;
  std::string input;
  for (;;) {
    switch (ReadRequest(id, input)) {
      case ReadResult::Eof: return 0;
      case ReadResult::Invalid: return 2;
      case ReadResult::Frame: break;
    }
    try {
      const auto result = translate(std::move(input));
      if (result.size() > kMaxTextBytes) {
        if (!WriteFrame(Kind::Error, id, "translation exceeds frame limit"))
          return 2;
      } else if (!WriteFrame(Kind::Result, id, result)) {
        return 2;
      }
    } catch (...) {
      // End the process after a backend failure, leaving a fresh model on retry.
      WriteFrame(Kind::Error, id, "translation failed");
      return 2;
    }
  }
}

}  // namespace

int main(int argc, char** argv) {
#if defined(_WIN32)
  if (_setmode(_fileno(stdin), _O_BINARY) == -1 ||
      _setmode(_fileno(stdout), _O_BINARY) == -1)
    return 2;
#endif

#if defined(PETAL_TRANSLATION_MOCK)
  if (argc != 1 || argv == nullptr)
    return 2;
  return Serve([](std::string text) { return "[native mock] " + text; });
#else
  if (argc != 6 || !petal::translation::PrepareSandbox())
    return 3;
  const std::string_view precision = argv[5];
  if (precision != "int8shiftAlphaAll" && precision != "int8shiftAll")
    return 2;

  try {
    BlockingService::Config config;
    config.cacheSize = 0;
    BlockingService service(config);
    auto model = LoadModel(argv);
#if defined(PETAL_TRANSLATION_RUY)
    // Ruy inspects CPU topology through cpuinfo. Initialize it before the
    // sandbox closes the file-open surface.
    cpuinfo_initialize();
#endif
    if (!petal::translation::SealSandbox())
      return 3;
    return Serve([&](std::string text) {
      std::vector<std::string> inputs;
      inputs.push_back(std::move(text));
      auto responses = service.translateMultiple(
          model, std::move(inputs), {ResponseOptions{}});
      return responses.at(0).getTranslatedText();
    });
  } catch (...) {
    return 2;
  }
#endif
}
