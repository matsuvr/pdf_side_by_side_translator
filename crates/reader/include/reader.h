#ifndef PDF_READER_H
#define PDF_READER_H
#include <stdint.h>
#include <stddef.h>
typedef struct Reader Reader;
typedef struct ReaderSnapshot ReaderSnapshot;
typedef struct ReaderString ReaderString;
typedef struct ReaderRectList ReaderRectList;
typedef struct ReaderBytes { const uint8_t *data; size_t len; } ReaderBytes;
typedef struct ReaderRect { double x, y, width, height; } ReaderRect;
typedef struct ReaderRects { const ReaderRect *data; size_t len; } ReaderRects;
typedef struct ReaderComment {
    ReaderBytes source, translated_label;
    ReaderRects rects;
    uint32_t phase;
} ReaderComment;
typedef struct ReaderView {
    uint64_t revision, image_id, tile_id, search_hit_id;
    uint32_t page, count, phase;
    uint32_t ocr_flags; /**< bit 0: enabled, bit 1: script_detected, bit 2: pending_language */
    ReaderBytes source, translation, message, png, tile_png;
    double page_width, page_height; /**< PDF points, independent of raster resolution. */
    ReaderRect tile_rect; /**< PDF points in unrotated display space. */
    ReaderBytes ocr_language; /**< BCP 47 tag used by OCR, or und when automatically detected and unreported. */
    ReaderBytes ocr_candidates; /**< Comma-separated candidate BCP 47 tags in priority order. */
    ReaderRects search_rects; /**< Highlight rectangles in unrotated PDF points. */
} ReaderView;
/** All calls originate on the UI thread. Paths and queries are borrowed UTF-8.
   Page numbers start at one. A snapshot owns its strings, PNGs and rects until freed.
   poll returns NULL if unchanged. PNG is omitted when image_id/tile_id is already drawn. */
Reader *reader_new(void);
void reader_free(Reader *);
void reader_use_ocr_worker(Reader *, uint32_t enabled);
int32_t reader_run_ocr_worker(const char *argument);
uint32_t reader_has_bundled_model(void);
ReaderString *reader_bundled_model_path(ReaderBytes *out);
ReaderString *reader_ocr_languages(ReaderBytes *out);
ReaderString *reader_diagnostics(Reader *, const char *platform, ReaderBytes *out);
void reader_string_free(ReaderString *);
void reader_open(Reader *, const char *path, const char *password);
void reader_close(Reader *);
void reader_image_reading(Reader *, uint32_t enabled);
void reader_ocr_language(Reader *, const char *language); /**< Empty selects automatic detection. */
void reader_rotation(Reader *, int32_t degrees); /**< 0, 90, 180, or 270 clockwise. */
void reader_request_tile(Reader *, double scale, double x, double y, double width, double height);
void reader_page(Reader *, uint32_t page);
void reader_find(Reader *, const char *query);
void reader_find_matching(Reader *, const char *query, uint32_t backwards, uint32_t match_case);
void reader_cancel_find(Reader *);
void reader_translation_options(Reader *, uint32_t automatic, uint32_t easy);
void reader_model(Reader *, const char *path);
uint32_t reader_hit_test(Reader *, double x, double y, uint32_t require_near, size_t *out_offset);
ReaderRectList *reader_selection_rects(Reader *, size_t start, size_t end, ReaderRects *out);
void reader_rect_list_free(ReaderRectList *);
ReaderString *reader_selection_text(Reader *, size_t start, size_t end, ReaderBytes *out);
void reader_save_position(Reader *, uint32_t page, double pdf_x, double pdf_y, uint32_t has_pdf, double text_offset, uint32_t has_text);
uint32_t reader_get_position(Reader *, uint32_t page, double *pdf_x, double *pdf_y, uint32_t *has_pdf, double *text_offset, uint32_t *has_text);
ReaderSnapshot *reader_poll(Reader *, uint64_t after_revision, uint64_t drawn_image, uint64_t drawn_tile, ReaderView *out);
/** Zero-based index. Strings and rectangles are borrowed until the snapshot is freed. */
uint32_t reader_snapshot_comment(const ReaderSnapshot *, size_t index, ReaderComment *out);
void reader_snapshot_free(ReaderSnapshot *);
enum ReaderPhase { ReaderIdle, ReaderLoading, ReaderReadingImage, ReaderTranslating,
                   ReaderReady, ReaderEmpty, ReaderError, ReaderPassword, ReaderPaused, ReaderPartial };
#endif
