#pragma once
#include <chrono>
#include <span>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace opt {
using ImageModelReader = bool (*)(const char*,std::vector<char>*);
inline constexpr int image_reading_max_side = 4096;
inline constexpr int image_reading_max_area = 8*1024*1024;
inline constexpr std::size_t image_reading_max_text = 256*1024;
inline constexpr auto image_reading_timeout = std::chrono::seconds(20);
struct ImageReadingTimeout : std::runtime_error {
    ImageReadingTimeout():std::runtime_error("画像の読み取りが時間上限に達しました。"){}
};
struct GrayPage {
    std::span<const unsigned char> pixels;
    int width,height,stride,dpi;
    void validate() const;
};
struct ImageLanguage;
struct ImageScriptReader {std::string_view script,model;};
inline constexpr ImageScriptReader image_script_readers[]{
    {"Latin","script/Latin"}, {"Cyrillic","script/Cyrillic"},
    {"Arabic","script/Arabic"}, {"Devanagari","script/Devanagari"},
    {"Han","chi_sim+chi_tra"}
};
// Only the model which produced the returned text is reported. Catalog entries
// have static lifetime; a script-only read never claims a specific language.
struct ImageReadingResult {
    std::string text;
    const ImageLanguage* language=nullptr;
};
bool read_bundled_image_model(const char* name, std::vector<char>* data);
ImageReadingResult recognize_page_image(GrayPage image, std::string_view language_tag,
    ImageModelReader models, std::chrono::steady_clock::time_point deadline);
}
