#include "image_worker_catalog.hpp"
#include <windows.h>
#include <psapi.h>
#include <algorithm>
#include <charconv>
#include <cstdint>
#include <cstring>
#include <memory>
#include <stdexcept>
#include <system_error>
#include <type_traits>

namespace opt {
using Clock = std::chrono::steady_clock;
namespace {
using Handle = std::unique_ptr<void, decltype(&CloseHandle)>;

struct SharedPage {
    int width, height, dpi;
    int language;
    ImageWorkerResult result;
    char text[image_reading_max_text];
    unsigned char pixels[image_reading_max_area];
};

void check_windows(bool success, const char* operation) {
    if (!success)
        throw std::system_error(static_cast<int>(GetLastError()), std::system_category(), operation);
}

auto map_page(HANDLE mapping) {
    auto* page = static_cast<SharedPage*>(MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, sizeof(SharedPage)));
    check_windows(page != nullptr, "Map OCR page");
    return std::unique_ptr<SharedPage, decltype(&UnmapViewOfFile)>(page, UnmapViewOfFile);
}

Handle launch_worker(HANDLE mapping, HANDLE job) {
    SIZE_T bytes = 0;
    InitializeProcThreadAttributeList(nullptr, 2, 0, &bytes);
    std::vector<unsigned char> buffer(bytes);
    auto* list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(buffer.data());
    check_windows(InitializeProcThreadAttributeList(list, 2, 0, &bytes), "Initialize OCR process attributes");
    std::unique_ptr<std::remove_pointer_t<LPPROC_THREAD_ATTRIBUTE_LIST>, decltype(&DeleteProcThreadAttributeList)>
        attributes(list, DeleteProcThreadAttributeList);
    check_windows(
        UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &mapping, sizeof(mapping), nullptr, nullptr),
        "Inherit OCR page");
    check_windows(
        UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST, &job, sizeof(job), nullptr, nullptr),
        "Assign OCR job");
    std::wstring executable(32768, L'\0');
    const auto size = GetModuleFileNameW(nullptr, executable.data(), static_cast<DWORD>(executable.size()));
    check_windows(size && size < executable.size(), "Locate OCR executable");
    executable.resize(size);
    std::wstring command = L"\"" + executable + L"\" " +
                           std::wstring(image_worker_switch, image_worker_switch + sizeof(image_worker_switch) - 1) +
                           L" " + std::to_wstring(reinterpret_cast<std::uintptr_t>(mapping));
    STARTUPINFOEXW startup{};
    startup.StartupInfo.cb = sizeof(startup);
    startup.lpAttributeList = list;
    PROCESS_INFORMATION child{};
    check_windows(
        CreateProcessW(
            executable.c_str(), command.data(), nullptr, nullptr, TRUE,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW, nullptr, nullptr, &startup.StartupInfo, &child),
        "Start OCR worker");
    CloseHandle(child.hThread);
    return Handle(child.hProcess, CloseHandle);
}
} // namespace

ImageReadingResult read_page_image_worker(
    GrayPage page,
    std::string_view language,
    ImageCancelCheck cancelled,
    void* cancel_context,
    Clock::time_point deadline) {
    page.validate();
    if (cancelled && cancelled(cancel_context)) throw ImageReadingCanceled{};
    const auto requested = image_language_index(language);
    SECURITY_ATTRIBUTES inherit{sizeof(inherit), nullptr, TRUE};
    Handle mapping(CreateFileMappingW(INVALID_HANDLE_VALUE, &inherit, PAGE_READWRITE, 0, sizeof(SharedPage), nullptr), CloseHandle);
    check_windows(bool(mapping), "Create OCR page");
    auto shared = map_page(mapping.get());
    shared->width = page.width;
    shared->height = page.height;
    shared->dpi = page.dpi;
    shared->language = requested;
    for (int row = 0; row < page.height; ++row)
        std::memcpy(shared->pixels + row * page.width, page.pixels.data() + std::size_t(row) * page.stride, page.width);

    Handle job(CreateJobObjectW(nullptr, nullptr), CloseHandle);
    check_windows(bool(job), "Create OCR job");
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    check_windows(
        SetInformationJobObject(job.get(), JobObjectExtendedLimitInformation, &limits, sizeof(limits)),
        "Bound OCR worker lifetime");
    if (cancelled && cancelled(cancel_context)) throw ImageReadingCanceled{};
    if (Clock::now() >= deadline) throw ImageReadingTimeout{};
    auto process = launch_worker(mapping.get(), job.get());
    for (;;) {
        if (cancelled && cancelled(cancel_context)) throw ImageReadingCanceled{};
        const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(deadline - Clock::now()).count();
        if (remaining <= 0) throw ImageReadingTimeout{};
        const auto slice = static_cast<DWORD>(std::clamp<long long>(remaining, 1, 20));
        const auto wait = WaitForSingleObject(process.get(), slice);
        if (wait == WAIT_OBJECT_0) break;
        if (wait != WAIT_TIMEOUT) check_windows(false, "Wait for OCR worker");
    }
    if (cancelled && cancelled(cancel_context)) throw ImageReadingCanceled{};
    DWORD status = 1;
    check_windows(GetExitCodeProcess(process.get(), &status), "Read OCR exit status");
    if (status != 0 || shared->result.text_size > sizeof(shared->text))
        throw std::runtime_error("このページの画像から文字を読み取れませんでした。");
    return shared->result.decode(std::string(shared->text, shared->result.text_size));
}

int run_image_worker(std::string_view handle, ImageModelReader models) {
    try {
        std::uintptr_t value = 0;
        const auto [end, error] = std::from_chars(handle.data(), handle.data() + handle.size(), value);
        if (error != std::errc{} || end != handle.data() + handle.size() || !value || !models) return 1;
        Handle mapping(reinterpret_cast<HANDLE>(value), CloseHandle);
        auto shared = map_page(mapping.get());
        // The worker may publish results only into an anonymous section.
        wchar_t mapped_name[MAX_PATH];
        if (K32GetMappedFileNameW(GetCurrentProcess(), shared.get(), mapped_name, MAX_PATH) != 0 ||
            GetLastError() != ERROR_FILE_INVALID)
            return 1;
        const auto* requested = image_entry_at(image_languages, shared->language);
        GrayPage page{shared->pixels, shared->width, shared->height, shared->width, shared->dpi};
        auto result = recognize_page_image(
            page, requested ? requested->tag : std::string_view{}, models, Clock::now() + image_reading_timeout);
        if (result.text.size() > sizeof(shared->text)) return 1;
        std::memcpy(shared->text, result.text.data(), result.text.size());
        shared->result = ImageWorkerResult(result);
        return 0;
    } catch (const std::exception&) {
        return 1;
    }
}
}
