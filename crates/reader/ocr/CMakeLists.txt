# No codecs, network client, OpenMP runtime, training tools or GUI server.
cmake_minimum_required(VERSION 3.24)
project(pdf_reader_ocr LANGUAGES C CXX)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED TRUE)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
if(MSVC)
    set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
endif()
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
find_package(Git REQUIRED)
get_filename_component(READER_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../.." ABSOLUTE)
set(OPT_DEPENDENCIES "${READER_ROOT}/.work/src")

# Build patched upstream files from copies, leaving the pinned checkouts intact.
function(patched_source output upstream patch)
    get_filename_component(name "${upstream}" NAME)
    set(dir "${CMAKE_CURRENT_BINARY_DIR}/patched")
    set(source "${dir}/${name}")
    set(patch "${READER_ROOT}/deps/patches/${patch}")
    file(MAKE_DIRECTORY "${dir}")
    add_custom_command(OUTPUT "${source}"
        COMMAND "${CMAKE_COMMAND}" -E copy "${upstream}" "${source}"
        COMMAND "${CMAKE_COMMAND}" -E env "GIT_CEILING_DIRECTORIES=${CMAKE_CURRENT_BINARY_DIR}"
            "${GIT_EXECUTABLE}" apply --no-index --ignore-space-change "${patch}"
        WORKING_DIRECTORY "${dir}"
        DEPENDS "${upstream}" "${patch}" VERBATIM)
    set(${output} "${source}" PARENT_SCOPE)
endfunction()
foreach(dep Leptonica Tesseract)
    if(NOT EXISTS "${OPT_DEPENDENCIES}/${dep}/CMakeLists.txt")
        message(FATAL_ERROR "Missing ${dep}: run python scripts/bootstrap_image_reading.py")
    endif()
endforeach()
foreach(codec ZLIB PNG GIF JPEG TIFF WEBP OPENJPEG)
    set(ENABLE_${codec} OFF CACHE BOOL "Disabled for memory-only image reading" FORCE)
endforeach()
set(SW_BUILD OFF CACHE BOOL "" FORCE)
set(BUILD_PROG OFF CACHE BOOL "" FORCE)
add_subdirectory("${OPT_DEPENDENCIES}/Leptonica" third_party/image-lept EXCLUDE_FROM_ALL)

# Tesseract consumes a Leptonica config when both are built in the same graph.
set(image_lept_inc "${CMAKE_CURRENT_BINARY_DIR}/image-lept-include")
set(image_lept_config "${CMAKE_CURRENT_BINARY_DIR}/image-lept-config")
file(MAKE_DIRECTORY "${image_lept_inc}/leptonica" "${image_lept_config}")
file(GLOB image_lept_headers "${OPT_DEPENDENCIES}/Leptonica/src/*.h")
file(COPY ${image_lept_headers} DESTINATION "${image_lept_inc}/leptonica")
file(COPY "${CMAKE_CURRENT_BINARY_DIR}/third_party/image-lept/src/endianness.h" DESTINATION "${image_lept_inc}/leptonica")
file(WRITE "${image_lept_config}/LeptonicaConfig.cmake"
    "set(Leptonica_VERSION 1.85.0)\nset(Leptonica_INCLUDE_DIRS \"${image_lept_inc};${image_lept_inc}/leptonica\")\nset(Leptonica_LIBRARIES leptonica)\n")
include(CMakePackageConfigHelpers)
write_basic_package_version_file("${image_lept_config}/LeptonicaConfigVersion.cmake"
    VERSION 1.85.0 COMPATIBILITY AnyNewerVersion)
set(Leptonica_DIR "${image_lept_config}" CACHE PATH "" FORCE)
foreach(flag DISABLE_TIFF DISABLE_ARCHIVE DISABLE_CURL GRAPHICS_DISABLED)
    set(${flag} ON CACHE BOOL "" FORCE)
endforeach()
if(WIN32)
    set(WIN32_MT_BUILD ON CACHE BOOL "" FORCE)
endif()
foreach(flag DISABLED_LEGACY_ENGINE OPENMP_BUILD BUILD_TRAINING_TOOLS BUILD_TESTS ENABLE_NATIVE ENABLE_LTO INSTALL_CONFIGS)
    set(${flag} OFF CACHE BOOL "" FORCE)
endforeach()
add_subdirectory("${OPT_DEPENDENCIES}/Tesseract" third_party/image-tess EXCLUDE_FROM_ALL)
patched_source(tess_zones "${OPT_DEPENDENCIES}/Tesseract/src/ccstruct/blread.cpp"
    tesseract-disable-unlv-zones.patch)
get_target_property(tess_sources libtesseract SOURCES)
list(REMOVE_ITEM tess_sources src/ccstruct/blread.cpp src/api/capi.cpp)
set_property(TARGET libtesseract PROPERTY SOURCES "${tess_sources}")
add_custom_target(tesseract_zone_source DEPENDS "${tess_zones}")
add_dependencies(libtesseract tesseract_zone_source)
set_source_files_properties("${tess_zones}" TARGET_DIRECTORY libtesseract PROPERTIES GENERATED ON)
target_sources(libtesseract PRIVATE "${tess_zones}")
if(MSVC)
    # Tesseract passes a char buffer to GetModuleFileName in this file.
    set_property(SOURCE "${OPT_DEPENDENCIES}/Tesseract/src/ccutil/ccutil.cpp"
        TARGET_DIRECTORY libtesseract APPEND PROPERTY COMPILE_OPTIONS /UUNICODE /U_UNICODE)
    if(CMAKE_CXX_COMPILER_ID STREQUAL "Clang")
        # Parse clang-cl's vector types before Tesseract defines __attribute__ away.
        target_compile_options(libtesseract PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:/FIintrin.h>")
    endif()
endif()

patched_source(tess_capi "${OPT_DEPENDENCIES}/Tesseract/src/api/capi.cpp"
    tesseract-memory-models.patch)
add_library(pdf_ocr SHARED "${tess_capi}")
target_link_libraries(pdf_ocr PRIVATE libtesseract)
target_include_directories(pdf_ocr PRIVATE "${CMAKE_CURRENT_BINARY_DIR}/third_party/image-tess/include")
if(WIN32)
    # Expose the C API used by Rust from the bundled static Tesseract library.
    foreach(symbol TessBaseAPICreate TessBaseAPIDelete TessBaseAPIGetLoadedLanguagesAsVector
            TessBaseAPISetImage TessBaseAPISetPageSegMode TessBaseAPISetSourceResolution
            TessBaseAPIDetectOrientationScript TessBaseAPIRecognize TessBaseAPIGetUTF8Text
            TessDeleteText TessDeleteTextArray TessMonitorCreate TessMonitorDelete
            TessMonitorSetCancelFunc TessMonitorSetCancelThis TessMonitorSetDeadlineMSecs
            TessBaseAPIInitWithModelReader CLD2_DetectChecked CLD2_Tag)
        target_link_options(pdf_ocr PRIVATE "LINKER:/EXPORT:${symbol}")
    endforeach()
else()
    # Pull the C entry points out of the static CLD2 archive.
    target_link_options(pdf_ocr PRIVATE "LINKER:-u,_CLD2_DetectChecked")
endif()
if(MSVC)
    target_compile_options(pdf_ocr PRIVATE /utf-8)
endif()

set(cld_root "${OPT_DEPENDENCIES}/CLD2")
if(NOT EXISTS "${cld_root}/public/compact_lang_det.h")
    message(FATAL_ERROR "Missing CLD2: run python scripts/bootstrap_image_reading.py")
endif()
# Upstream compile_libs.sh, full statically linked language tables.
set(cld_sources cldutil cldutil_shared compact_lang_det compact_lang_det_hint_code
    debug fixunicodevalue generated_entities generated_language generated_ulscript
    getonescriptspan lang_script offsetmap scoreonescriptspan tote utf8statetable
    cld_generated_cjk_uni_prop_80 cld2_generated_cjk_compatible cld_generated_cjk_delta_bi_32
    generated_distinct_bi_0 cld2_generated_quad0122 cld2_generated_deltaocta0122
    cld2_generated_distinctocta0122 cld_generated_score_quad_octa_0122)
list(TRANSFORM cld_sources PREPEND "${cld_root}/internal/")
list(TRANSFORM cld_sources APPEND ".cc")
# Skip empty score slots before converting their 0xffff sentinel to Language.
patched_source(cld_impl "${cld_root}/internal/compact_lang_det_impl.cc"
    cld2-skip-empty-language-slots.patch)
patched_source(cld_capi "${cld_root}/internal/compact_lang_det.cc" cld2-c-api.patch)
list(REMOVE_ITEM cld_sources "${cld_root}/internal/compact_lang_det.cc")
add_library(opt_cld2 STATIC ${cld_sources} "${cld_impl}" "${cld_capi}")
set_target_properties(opt_cld2 PROPERTIES CXX_STANDARD 14)
if(MSVC)
    target_compile_options(opt_cld2 PRIVATE /utf-8)
endif()
if(MSVC AND CMAKE_CXX_COMPILER_ID STREQUAL "Clang")
    target_compile_options(opt_cld2 PRIVATE /clang:-Wno-c++11-narrowing)
elseif(CMAKE_CXX_COMPILER_ID STREQUAL "GNU")
    target_compile_options(opt_cld2 PRIVATE -Wno-narrowing)
elseif(CMAKE_CXX_COMPILER_ID MATCHES "Clang")
    target_compile_options(opt_cld2 PRIVATE -Wno-c++11-narrowing)
endif()
target_include_directories(opt_cld2 PRIVATE "${cld_root}/internal")
target_include_directories(opt_cld2 INTERFACE "${cld_root}")
target_link_libraries(pdf_ocr PRIVATE opt_cld2)

if(WIN32)
    set_target_properties(pdf_ocr PROPERTIES
        RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_CURRENT_BINARY_DIR}/bin"
        ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_CURRENT_BINARY_DIR}/bin")
else()
    set_target_properties(pdf_ocr PROPERTIES
        LIBRARY_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/bin"
        INSTALL_NAME_DIR "@rpath"
        BUILD_WITH_INSTALL_RPATH ON)
endif()
