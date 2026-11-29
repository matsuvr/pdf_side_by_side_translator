#include "image_reading.hpp"
#include "image_reading_assets.hpp"
#include <chrono>
#include <cstddef>
#include <exception>
#include <span>
#include <string>

#ifdef _WIN32
#define PDF_OCR_EXPORT __declspec(dllexport)
#else
#define PDF_OCR_EXPORT __attribute__((visibility("default")))
#endif

namespace {
struct BridgeCancel {
    int (*fn)(void*);
    void* ctx;
};
bool check_bridge_cancel(void* raw) {
    auto* bridge = static_cast<BridgeCancel*>(raw);
    return bridge && bridge->fn && bridge->fn(bridge->ctx) != 0;
}
} // namespace

extern "C" {
using ReceiveOcr = void (*)(
    void*,
    const char*, std::size_t,
    const char*, std::size_t,
    const char*, std::size_t,
    int);
using CancelCheck = int (*)(void*);
using ReceiveLanguage = void (*)(void*, const char*, std::size_t, const char*, std::size_t);

PDF_OCR_EXPORT int pdf_ocr_read(
    const unsigned char* pixels,
    std::size_t length,
    int width,
    int height,
    int dpi,
    const char* language,
    std::size_t language_length,
    int use_worker,
    CancelCheck cancelled,
    void* cancel_context,
    ReceiveOcr receive,
    void* context) noexcept {
    try {
        BridgeCancel bridge{cancelled, cancel_context};
        opt::ImageCancelCheck cancel_fn = cancelled ? check_bridge_cancel : nullptr;
        void* cancel_arg = cancelled ? &bridge : nullptr;
        const auto deadline = std::chrono::steady_clock::now() + opt::image_reading_timeout;
        const opt::GrayPage page{std::span(pixels, length), width, height, width, dpi};
        const std::string_view lang{language, language_length};
        const auto result = use_worker
            ? opt::read_page_image_worker(page, lang, cancel_fn, cancel_arg, deadline)
            : opt::recognize_page_image(page, lang, opt::read_bundled_image_model, deadline, cancel_fn, cancel_arg);

        const auto tag = result.language ? result.language->tag : std::string_view("und");
        std::string candidates;
        for (const auto* alt : result.alternatives) {
            if (!alt) continue;
            if (!candidates.empty()) candidates.push_back(',');
            candidates.append(alt->tag);
        }
        const int script_detected = (result.script_reader != nullptr || result.language != nullptr) ? 1 : 0;
        receive(
            context,
            result.text.data(), result.text.size(),
            tag.data(), tag.size(),
            candidates.data(), candidates.size(),
            script_detected);
        return 1;
    } catch (const opt::ImageReadingCanceled&) {
        return 2;
    } catch (const std::exception& error) {
        const std::string_view message(error.what());
        receive(context, message.data(), message.size(), "", 0, "", 0, 0);
        return 0;
    } catch (...) {
        return 0;
    }
}

PDF_OCR_EXPORT int pdf_ocr_run_worker(const char* argument) noexcept {
    if (!argument) return 1;
    return opt::run_image_worker(argument, opt::read_bundled_image_model);
}

PDF_OCR_EXPORT void pdf_ocr_languages(ReceiveLanguage receive, void* context) noexcept {
    if (!receive) return;
    for (const auto& lang : opt::image_languages) {
        receive(context, lang.tag.data(), lang.tag.size(), lang.label.data(), lang.label.size());
    }
}
}
