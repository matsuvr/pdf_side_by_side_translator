#pragma once
#include <array>
#include <chrono>
#include <span>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace opt {
using ImageModelReader = bool (*)(const char*, std::vector<char>*);
using ImageCancelCheck = bool (*)(void*);

inline constexpr int image_reading_dpi = 220;
inline constexpr int image_reading_max_side = 4096;
inline constexpr int image_reading_max_area = 8 * 1024 * 1024;
inline constexpr std::size_t image_reading_max_text = 256 * 1024;
inline constexpr auto image_reading_timeout = std::chrono::seconds(20);
inline constexpr char image_worker_switch[] = "--internal-ocr-worker";

struct ImageReadingTimeout : std::runtime_error {
    ImageReadingTimeout() : std::runtime_error("画像の読み取りが時間上限に達しました。") {}
};
struct ImageReadingCanceled : std::runtime_error {
    ImageReadingCanceled() : std::runtime_error("cancelled") {}
};
struct GrayPage {
    std::span<const unsigned char> pixels;
    int width, height, stride, dpi;
    void validate() const;
};
struct ImageLanguage;
struct ImageScriptReader {
    std::string_view script, model;
};
inline constexpr ImageScriptReader image_script_readers[]{
    {"Latin", "script/Latin"},
    {"Cyrillic", "script/Cyrillic"},
    {"Arabic", "script/Arabic"},
    {"Devanagari", "script/Devanagari"},
    {"Han", "chi_sim+chi_tra"},
};
using ImageAlternatives = std::array<const ImageLanguage*, 4>;

// Only the model which produced the returned text is reported. Catalog entries
// have static lifetime; a script-only read never claims a specific language.
struct ImageReadingResult {
    std::string text;
    const ImageLanguage* language = nullptr;
    const ImageScriptReader* script_reader = nullptr;
    ImageAlternatives alternatives{};
};

bool read_bundled_image_model(const char* name, std::vector<char>* data);

ImageReadingResult recognize_page_image(
    GrayPage image,
    std::string_view language_tag,
    ImageModelReader models,
    std::chrono::steady_clock::time_point deadline,
    ImageCancelCheck cancelled = nullptr,
    void* cancel_context = nullptr);

ImageReadingResult read_page_image_worker(
    GrayPage page,
    std::string_view language_tag,
    ImageCancelCheck cancelled,
    void* cancel_context,
    std::chrono::steady_clock::time_point deadline = std::chrono::steady_clock::now() + image_reading_timeout);

int run_image_worker(std::string_view argument, ImageModelReader models);
}
