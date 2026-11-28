#include "image_reading.hpp"
#include "image_reading_assets.hpp"
#include <chrono>
#include <cstddef>
#include <exception>
#include <span>

extern "C" {
using ReceiveText = void (*)(void*, const char*, std::size_t, const char*, std::size_t);

__declspec(dllexport) int pdf_ocr_read(
    const unsigned char* pixels, std::size_t length, int width, int height, int dpi,
    const char* language, std::size_t language_length, ReceiveText receive, void* context) noexcept {
    try {
        const auto result = opt::recognize_page_image(
            {std::span(pixels, length), width, height, width, dpi},
            {language, language_length}, opt::read_bundled_image_model,
            std::chrono::steady_clock::now() + opt::image_reading_timeout);
        // A script model can produce readable text without identifying a language.
        const auto tag = result.language ? result.language->tag : std::string_view("und");
        receive(context, result.text.data(), result.text.size(), tag.data(), tag.size());
        return 1;
    } catch (const std::exception& error) {
        const std::string_view message(error.what());
        receive(context, message.data(), message.size(), "", 0);
        return 0;
    } catch (...) {
        return 0;
    }
}
}
