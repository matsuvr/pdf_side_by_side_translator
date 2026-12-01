import AppKit
import Combine
import Darwin
import SwiftUI
import UniformTypeIdentifiers
import ReaderCore

private extension ReaderBytes {
    var text: String {
        guard let data, len > 0 else { return "" }
        return String(decoding: UnsafeBufferPointer(start: data, count: len), as: UTF8.self)
    }
    var copiedData: Data {
        guard let data, len > 0 else { return Data() }
        return Data(bytes: data, count: len)
    }
}

private extension ReaderRects {
    var array: [ReaderRect] {
        guard let data, len > 0 else { return [] }
        return Array(UnsafeBufferPointer(start: data, count: len))
    }
}

private func takeOwnedString(_ handle: OpaquePointer?, _ bytes: ReaderBytes) -> String {
    guard let handle else { return "" }
    defer { reader_string_free(handle) }
    return bytes.text
}

struct OcrLanguageEntry: Identifiable, Hashable {
    let tag: String
    let label: String
    var id: String { tag }
}

enum ZoomMode: Int, CaseIterable {
    case page = 0
    case width = 1
    case manual = 2
}

struct PageComment: Identifiable, Equatable {
    let id: Int
    let source: String
    let translatedLabel: String
    let rects: [CGRect]
    let pending: Bool
}

struct InfoSheetData: Identifiable {
    let id = UUID()
    let title: String
    let body: String
    let offerCopy: Bool
}

final class Reading: ObservableObject {
    static let product = "Offline PDF Translator"
    static let zoomSteps: [CGFloat] = [0.05, 0.10, 0.125, 0.25, 0.33, 0.5, 0.67, 0.75, 1, 1.25, 1.5, 2, 3, 4, 6, 8, 12, 16]

    private(set) var core = reader_new()
    private var timer: Timer?
    private var cpuTimer: Timer?
    private var lastCpuIdle: UInt64 = 0
    private var lastCpuTotal: UInt64 = 0
    private var revision: UInt64 = 0
    private(set) var imageID: UInt64 = 0
    private(set) var tileID: UInt64 = 0
    private(set) var searchHitID: UInt64 = 0
    private var pendingTile = false
    private var file: URL?

    @Published var imageReading = false
    @Published private(set) var ocrLanguageChoice = ""
    @Published private(set) var ocrLanguage = ""
    @Published private(set) var ocrCandidates: [String] = []
    @Published private(set) var ocrScriptDetected = false
    @Published private(set) var ocrPendingLanguage = false
    let ocrLanguages: [OcrLanguageEntry]
    let ocrLanguageNames: [String: String]

    @Published var autoTranslate = true
    @Published var easyStyle = false
    @Published var zoomMode: ZoomMode = .page
    @Published var manualScale: CGFloat = 1
    @Published var actualScale: CGFloat = 1
    @Published var rotation: Int = 0
    @Published var translationFontPoints: Double = Double(NSFont.preferredFont(forTextStyle: .body).pointSize)
    @Published var customFontSize = false

    @Published var image: NSImage?
    @Published var tileImage: NSImage?
    @Published var tileRect = ReaderRect(x: 0, y: 0, width: 0, height: 0)
    @Published var searchRects: [ReaderRect] = []
    @Published private(set) var comments: [PageComment] = []
    @Published private(set) var selectedComment: Int?
    @Published private(set) var commentClick: UInt64 = 0
    private(set) var clickedTranslation = false
    @Published var source = ""
    @Published var translation = ""
    @Published var displayedBody = ""
    @Published var status = "PDFを開いてください。"
    @Published var translationStatus = ""
    @Published var cpuStatus = ""
    @Published var page: UInt32 = 0
    @Published var count: UInt32 = 0
    @Published var title = Reading.product
    @Published var needsPassword = false
    @Published var recentPaths: [URL] = []
    @Published var modelPath: String = ""

    @Published var showSearch = false
    @Published var searchQuery = ""
    @Published var matchCase = false
    @Published var focusSearchTrigger: UInt64 = 0
    @Published var focusPageTrigger: UInt64 = 0
    @Published var showModelSheet = false
    @Published var showTextSizeSheet = false
    @Published var infoSheet: InfoSheetData?

    private(set) var pageSize = CGSize.zero
    private(set) var documentRevision: UInt64 = 0
    var skipNextPositionRestore = false
    var onSavePdfPosition: (() -> Void)?
    var onSaveTextPosition: (() -> Void)?
    var onRestorePdfPosition: ((UInt32) -> Void)?
    var onRestoreTextPosition: ((UInt32) -> Void)?
    var onScrollToSearchHit: (() -> Void)?
    var onRevealComment: ((CGRect) -> Void)?

    func selectComment(_ index: Int, translated: Bool) {
        guard comments.indices.contains(index) else { return }
        selectedComment = index
        clickedTranslation = translated
        commentClick &+= 1
        if let first = comments[index].rects.first { onRevealComment?(first) }
    }

    private func savePositions() {
        onSavePdfPosition?()
        onSaveTextPosition?()
    }

    init() {
        var bytes = ReaderBytes()
        let rawLangs = takeOwnedString(reader_ocr_languages(&bytes), bytes)
        var list: [OcrLanguageEntry] = []
        var names: [String: String] = [:]
        for line in rawLangs.split(separator: "\n") {
            let parts = line.split(separator: "\t", maxSplits: 1)
            if parts.count == 2 {
                let tag = String(parts[0])
                let label = String(parts[1])
                list.append(OcrLanguageEntry(tag: tag, label: label))
                names[tag] = label
            }
        }
        self.ocrLanguages = list
        self.ocrLanguageNames = names

        if core == nil {
            status = "閲覧処理を開始できません。"
        } else {
            #if !VIEWER_UI_TEST
            reader_use_ocr_worker(core, 1)
            #endif
            var pathBytes = ReaderBytes()
            modelPath = takeOwnedString(reader_bundled_model_path(&pathBytes), pathBytes)
        }
    }

    func shutdown() {
        savePositions()
        timer?.invalidate()
        timer = nil
        cpuTimer?.invalidate()
        cpuTimer = nil
        reader_free(core)
        core = nil
    }
    deinit { shutdown() }

    func pick() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.pdf]
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url { open(url) }
    }

    func pickStartupModelIfMissing() {
        guard core != nil, reader_has_bundled_model() == 0 else { return }
        let panel = NSOpenPanel()
        panel.title = "同梱モデルが見つかりません。モデルを選択してください"
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        if let gguf = UTType(filenameExtension: "gguf"),
           let safetensors = UTType(filenameExtension: "safetensors") {
            panel.allowedContentTypes = [gguf, safetensors]
        }
        if panel.runModal() == .OK, let url = panel.url {
            selectModel(url.path)
        }
    }

    func open(_ url: URL, password: String = "") {
        guard core != nil else { return }
        savePositions()
        if password.isEmpty {
            selectedComment = nil
            comments = []
            documentRevision &+= 1
            rotation = 0
            reader_rotation(core, 0)
            zoomMode = .page
            showSearch = false
            searchQuery = ""
            searchRects = []
            searchHitID = 0
        }
        imageReading = false
        ocrLanguageChoice = ""
        ocrLanguage = ""
        ocrCandidates = []
        ocrScriptDetected = false
        ocrPendingLanguage = false
        file = url
        title = url.lastPathComponent + " — " + Self.product
        reader_open(core, url.path, password)
        startCpuMonitor()
        watch()
    }

    func closeDocument() {
        guard core != nil, file != nil else { return }
        savePositions()
        reader_close(core)
        selectedComment = nil
        comments = []
        file = nil
        title = Self.product
        showSearch = false
        searchQuery = ""
        searchRects = []
        searchHitID = 0
        tileImage = nil
        pendingTile = false
        stopCpuMonitor()
        watch()
    }

    func unlock(_ password: String) { if let file { open(file, password: password) } }

    func go(_ number: UInt32) {
        guard core != nil, number > 0, number <= count, number != page else { return }
        savePositions()
        reader_page(core, number)
        watch()
    }

    func setImageReading(_ enabled: Bool) {
        guard core != nil, count > 0 else { return }
        imageReading = enabled
        reader_image_reading(core, enabled ? 1 : 0)
        watch()
    }

    func setOcrLanguage(_ tag: String) {
        guard core != nil, imageReading, count > 0 else { return }
        ocrLanguageChoice = tag
        reader_ocr_language(core, tag)
        watch()
    }

    func rotate(_ delta: Int) {
        guard core != nil, count > 0 else { return }
        rotation = ((rotation + delta) % 360 + 360) % 360
        reader_rotation(core, Int32(rotation))
        watch()
    }

    func setZoom(_ mode: ZoomMode, scale: CGFloat? = nil) {
        zoomMode = mode
        if mode == .manual, let scale {
            manualScale = max(Self.zoomSteps[0], min(Self.zoomSteps[Self.zoomSteps.count - 1], scale))
        }
    }

    func stepZoom(enlarge: Bool) {
        guard image != nil else { return }
        if enlarge, let next = Self.zoomSteps.first(where: { $0 > actualScale + 0.001 }) {
            setZoom(.manual, scale: next)
        } else if !enlarge, let prev = Self.zoomSteps.last(where: { $0 < actualScale - 0.001 }) {
            setZoom(.manual, scale: prev)
        }
    }

    func requestTile(scale: Double, x: Double, y: Double, width: Double, height: Double) {
        guard core != nil, count > 0, width > 0, height > 0 else { return }
        pendingTile = true
        reader_request_tile(core, scale, x, y, width, height)
        watch()
    }

    func setTranslationOptions(automatic: Bool, easy: Bool) {
        autoTranslate = automatic
        easyStyle = easy
        guard core != nil else { return }
        reader_translation_options(core, automatic ? 1 : 0, easy ? 1 : 0)
        watch()
    }

    func selectModel(_ path: String) {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard core != nil, !trimmed.isEmpty else { return }
        modelPath = trimmed
        reader_model(core, trimmed)
        watch()
    }

    func openSearch() {
        guard count > 0 else { return }
        showSearch = true
        focusSearchTrigger &+= 1
    }

    func closeSearch() {
        showSearch = false
        if let core {
            reader_cancel_find(core)
        }
        searchRects = []
        refresh()
    }

    func find(_ query: String, backwards: Bool = false) {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard core != nil, count > 0 else { return }
        if trimmed.isEmpty {
            openSearch()
            return
        }
        savePositions()
        reader_find_matching(core, query, backwards ? 1 : 0, matchCase ? 1 : 0)
        watch()
    }

    func hitTest(pdfX: Double, pdfY: Double, requireNear: Bool) -> Int? {
        guard let core else { return nil }
        var offset: Int = 0
        if reader_hit_test(core, pdfX, pdfY, requireNear ? 1 : 0, &offset) != 0 {
            return offset
        }
        return nil
    }

    func selectionRects(start: Int, end: Int) -> [ReaderRect] {
        guard let core, start != end else { return [] }
        var rects = ReaderRects()
        guard let handle = reader_selection_rects(core, start, end, &rects) else { return [] }
        defer { reader_rect_list_free(handle) }
        return rects.array
    }

    func selectionText(start: Int, end: Int) -> String {
        guard let core, start != end else { return "" }
        var bytes = ReaderBytes()
        return takeOwnedString(reader_selection_text(core, start, end, &bytes), bytes)
    }

    func savePosition(page targetPage: UInt32, pdfX: Double, pdfY: Double, hasPdf: Bool, textOffset: Double, hasText: Bool) {
        guard let core, targetPage > 0 else { return }
        reader_save_position(core, targetPage, pdfX, pdfY, hasPdf ? 1 : 0, textOffset, hasText ? 1 : 0)
    }

    func getPosition(page targetPage: UInt32) -> (pdfX: Double, pdfY: Double, hasPdf: Bool, textOffset: Double, hasText: Bool)? {
        guard let core, targetPage > 0 else { return nil }
        var px: Double = 0, py: Double = 0, toff: Double = 0
        var hp: UInt32 = 0, ht: UInt32 = 0
        if reader_get_position(core, targetPage, &px, &py, &hp, &toff, &ht) != 0 {
            return (px, py, hp != 0, toff, ht != 0)
        }
        return nil
    }

    func diagnosticsText() -> String {
        guard let core else { return "\(Self.product) 0.4.2\nmacOS arm64 / SwiftUI" }
        var bytes = ReaderBytes()
        return takeOwnedString(reader_diagnostics(core, "macOS arm64 / SwiftUI", &bytes), bytes)
    }

    func bundledBaseDirectory() -> URL {
        let exeURL = Bundle.main.bundleURL
        if exeURL.pathExtension == "app" {
            return exeURL.deletingLastPathComponent()
        }
        return URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()
    }

    func readBundledText(_ filename: String, fallback: String) -> String {
        let candidates = [
            bundledBaseDirectory().appendingPathComponent(filename),
            Bundle.main.resourceURL?.appendingPathComponent(filename),
        ].compactMap { $0 }
        for url in candidates {
            if let text = try? String(contentsOf: url, encoding: .utf8) {
                return text
            }
        }
        return fallback
    }

    func showHelp() {
        infoSheet = InfoSheetData(
            title: "操作方法",
            body: """
            PDFの原文と日本語訳を並べて読む、閲覧専用のオフラインPDFビューアーです。
            原文・訳文の本文は読み取り専用で、必要な箇所を選択してコピーできます。

            ・⌘O: PDFを開く（ウィンドウへのドラッグ＆ドロップにも対応）
            ・⌘W: 文書を閉じる / ⌘Q: 終了
            ・⌘G: ページ番号へ移動 / ⌘[・⌘]: 前・次のページ
            ・⌘F: PDF内を検索（同一ページ内の複数一致も順に強調・スクロール）
            ・⌘C / ⌘A: 原文または訳文の選択コピー・全選択（原文はドラッグ選択・右クリック対応）
            ・⌘, : モデル設定（同梱モデルや対応GGUFを選択可能）
            ・F6 / Shift+F6: 原文・訳文・ツールバーのフォーカス巡回
            ・⌘+ホイール・ピンチ: 拡大・縮小 / Shift+ホイール: 横スクロール / Space+ドラッグまたは中ボタン: ドラッグ移動

            右ペイン上部の「画像から読み取り (OCR)」をオンにすると、53言語対応の同梱OCRで読み取ります。自動翻訳をオフにすると右ペインで読み取り結果を確認できます。
            原文・訳文・設定・読書位置・診断情報はこの起動中だけメモリ内に保持し、終了時に破棄します。
            """,
            offerCopy: false
        )
    }

    func showDiagnostics() {
        infoSheet = InfoSheetData(title: "診断情報をコピー", body: diagnosticsText(), offerCopy: true)
    }

    func showModelLicense() {
        let text = readBundledText(
            "PLaMo-Community-ja.txt",
            fallback: "ライセンスファイルを開けません。アプリと同じフォルダーに PLaMo-Community-ja.txt を置いてください。"
        )
        infoSheet = InfoSheetData(title: "PLaMoコミュニティライセンス契約", body: text, offerCopy: false)
    }

    func showLicenses() {
        let appLicense = readBundledText("LICENSE", fallback: "LICENSE は配布アーカイブに同梱しています。")
        let plamoLicense = readBundledText("PLaMo-Community-ja.txt", fallback: "PLaMo-Community-ja.txt は配布アーカイブに同梱しています。")
        infoSheet = InfoSheetData(title: "ライセンス", body: appLicense + "\n\n" + plamoLicense, offerCopy: false)
    }

    func showAbout() {
        infoSheet = InfoSheetData(
            title: "このアプリについて",
            body: "\(Self.product) 0.4.2\nPDFと日本語訳を並べて読むオフラインビューアー\nBuilt with PLaMo\nアプリの新規コード: MIT License\n第三者ライブラリ・フォント・モデルの条件は「ライセンス」を参照",
            offerCopy: false
        )
    }

    private func rememberCurrentDocument() {
        guard let file else { return }
        recentPaths.removeAll { $0.path == file.path }
        recentPaths.insert(file, at: 0)
        if recentPaths.count > 20 { recentPaths.removeLast() }
    }

    private func startCpuMonitor() {
        if cpuTimer != nil { return }
        sampleCpu()
        let t = Timer(timeInterval: 1.0, repeats: true) { [weak self] _ in self?.sampleCpu() }
        cpuTimer = t
        RunLoop.main.add(t, forMode: .common)
    }

    private func stopCpuMonitor() {
        cpuTimer?.invalidate()
        cpuTimer = nil
        lastCpuIdle = 0
        lastCpuTotal = 0
        cpuStatus = ""
    }

    private func sampleCpu() {
        var info = host_cpu_load_info()
        var count = mach_msg_type_number_t(MemoryLayout<host_cpu_load_info_data_t>.stride / MemoryLayout<integer_t>.stride)
        let host = mach_host_self()
        defer { mach_port_deallocate(mach_task_self_, host) }
        let kr = withUnsafeMutablePointer(to: &info) { ptr in
            ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { intPtr in
                host_statistics(host, HOST_CPU_LOAD_INFO, intPtr, &count)
            }
        }
        guard kr == KERN_SUCCESS else { return }
        let user = UInt64(info.cpu_ticks.0)
        let sys = UInt64(info.cpu_ticks.1)
        let idle = UInt64(info.cpu_ticks.2)
        let nice = UInt64(info.cpu_ticks.3)
        let total = user &+ sys &+ idle &+ nice
        if lastCpuTotal != 0 && total > lastCpuTotal && idle >= lastCpuIdle {
            let usage = 1.0 - Double(idle - lastCpuIdle) / Double(total - lastCpuTotal)
            let pct = Int((max(0.0, min(1.0, usage)) * 100.0).rounded())
            cpuStatus = "CPU \(pct)%"
        }
        lastCpuIdle = idle
        lastCpuTotal = total
    }

    private func watch() {
        if timer == nil {
            let timer = Timer(timeInterval: 0.06, repeats: true) { [weak self] _ in self?.refresh() }
            self.timer = timer
            RunLoop.main.add(timer, forMode: .common)
        }
        refresh()
    }

    private func refresh() {
        var view = ReaderView()
        guard let snapshot = reader_poll(core, revision, imageID, tileID, &view) else { return }
        defer { reader_snapshot_free(snapshot) }
        revision = view.revision

        let newHit = searchHitID != view.search_hit_id
        let latestRects = view.search_rects.array
        if newHit {
            searchHitID = view.search_hit_id
            searchRects = latestRects
            if !latestRects.isEmpty { skipNextPositionRestore = true }
        } else if latestRects.isEmpty && !searchRects.isEmpty {
            searchRects = []
        }

        var pageImageChanged = false
        if imageID != view.image_id {
            imageID = view.image_id
            tileID = 0
            pendingTile = false
            tileImage = nil
            pageSize = CGSize(width: view.page_width, height: view.page_height)
            let data = view.png.copiedData
            image = data.isEmpty ? nil : NSImage(data: data)
            pageImageChanged = true
        }
        if tileID != view.tile_id {
            tileID = view.tile_id
            pendingTile = false
            tileRect = view.tile_rect
            let data = view.tile_png.copiedData
            tileImage = data.isEmpty ? nil : NSImage(data: data)
        }

        if count == 0 && view.count > 0 { rememberCurrentDocument() }
        if page != view.page {
            selectedComment = nil
            page = view.page
        }
        var rows: [PageComment] = []
        var row = ReaderComment()
        while reader_snapshot_comment(snapshot, rows.count, &row) != 0 {
            let phase = ReaderPhase(rawValue: numericCast(row.phase))
            rows.append(PageComment(id: rows.count, source: row.source.text, translatedLabel: row.translated_label.text,
                rects: row.rects.array.map { CGRect(x: $0.x, y: $0.y, width: $0.width, height: $0.height) },
                pending: phase == ReaderLoading || phase == ReaderTranslating))
        }
        if rows != comments { comments = rows }
        if let selectedComment, !rows.indices.contains(selectedComment) { self.selectedComment = nil }
        if count != view.count { count = view.count }
        if count == 0 { imageReading = false }

        let ocrEnabled = (view.ocr_flags & 1) != 0
        let scriptDetected = (view.ocr_flags & 2) != 0
        let pendingLanguage = (view.ocr_flags & 4) != 0
        let recognizedLanguage = view.ocr_language.text
        let candidatesRaw = view.ocr_candidates.text
        let newCandidates = candidatesRaw.isEmpty ? [] : candidatesRaw.split(separator: ",").map(String.init)
        if ocrLanguage != recognizedLanguage { ocrLanguage = recognizedLanguage }
        if ocrCandidates != newCandidates { ocrCandidates = newCandidates }
        if ocrScriptDetected != scriptDetected { ocrScriptDetected = scriptDetected }
        if ocrPendingLanguage != pendingLanguage { ocrPendingLanguage = pendingLanguage }

        let newSource = view.source.text
        let newTranslation = view.translation.text
        if source != newSource { source = newSource }
        if translation != newTranslation { translation = newTranslation }

        let phase = ReaderPhase(rawValue: numericCast(view.phase))
        let message = view.message.text

        var bodyText = newTranslation
        if ocrEnabled && newTranslation.isEmpty {
            if phase == ReaderReadingImage {
                bodyText = "ページ画像を読み取っています…"
            } else if pendingLanguage {
                bodyText = message.isEmpty ? "言語の自動判定に失敗。言語を選択すれば翻訳できる可能性があります。" : message
            } else if phase == ReaderPaused && !newSource.isEmpty {
                bodyText = newSource
            }
        }
        if displayedBody != bodyText { displayedBody = bodyText }

        switch phase {
        case ReaderIdle: status = "PDFを開いてください。"
        case ReaderLoading: status = "ページを読み込み中…"
        case ReaderReadingImage: status = "OCRで本文を読み取り中…"
        case ReaderTranslating: status = "日本語に翻訳中…"
        case ReaderReady: status = "完了"
        case ReaderEmpty: status = "このページには読み取れる本文がありません。"
        case ReaderPassword: needsPassword = true; status = "パスワードが必要です。"
        case ReaderPaused: status = ""
        default: status = ""
        }
        if !message.isEmpty {
            status = status.isEmpty ? message : "\(status)　\(message)"
        }

        let newTransStatus: String
        switch phase {
        case ReaderReadingImage where ocrEnabled: newTransStatus = "読み取り中"
        case ReaderTranslating: newTransStatus = "翻訳中"
        case ReaderReady: newTransStatus = "完了"
        case ReaderPaused where pendingLanguage: newTransStatus = "読み取り終了"
        case ReaderPaused where ocrEnabled && !newSource.isEmpty: newTransStatus = "読み取り結果"
        case ReaderPaused: newTransStatus = "自動翻訳オフ"
        case ReaderError where count != 0: newTransStatus = "翻訳エラー"
        default: newTransStatus = ""
        }
        if message != "検索中…" && translationStatus != newTransStatus {
            translationStatus = newTransStatus
        }

        if pageImageChanged && view.count > 0 {
            let targetPage = view.page
            let restore = !skipNextPositionRestore
            skipNextPositionRestore = false
            if restore {
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.page == targetPage else { return }
                    if let index = self.selectedComment, let first = self.comments[index].rects.first {
                        self.onRevealComment?(first)
                    } else {
                        self.onRestorePdfPosition?(targetPage)
                    }
                    self.onRestoreTextPosition?(targetPage)
                }
            }
        }
        if newHit && !searchRects.isEmpty {
            DispatchQueue.main.async { [weak self] in
                self?.onScrollToSearchHit?()
            }
        }

        if ![ReaderLoading, ReaderReadingImage, ReaderTranslating].contains(phase)
            && !rows.contains(where: { $0.pending }) && !pendingTile {
            timer?.invalidate()
            timer = nil
        }
    }
}

// MARK: - Native AppKit PDF Canvas (Selection, Search Highlights, Pan, Tile Rendering, Drag & Drop)

final class PdfCanvasNSView: NSView, NSMenuItemValidation {
    weak var reader: Reading?
    var image: NSImage?
    var tileImage: NSImage?
    var tileRect = ReaderRect(x: 0, y: 0, width: 0, height: 0)
    var pageSize = CGSize.zero
    var scale: CGFloat = 1
    var rotation: Int = 0
    var searchRects: [ReaderRect] = []

    private var hasSelection = false
    private var selectionStart = 0
    private var selectionEnd = 0
    private var selecting = false
    private var panning = false
    private var spaceHeld = false
    private var panStartInWindow = NSPoint.zero
    private var panScrollOrigin = NSPoint.zero
    private let margin: CGFloat = 8

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        registerForDraggedTypes([.fileURL])
    }
    required init?(coder: NSCoder) { fatalError() }

    func clearSelection() {
        hasSelection = false
        selectionStart = 0
        selectionEnd = 0
        needsDisplay = true
    }

    var rotatedPageDisplaySize: CGSize {
        let sideways = rotation % 180 != 0
        let w = (sideways ? pageSize.height : pageSize.width) * scale
        let h = (sideways ? pageSize.width : pageSize.height) * scale
        return CGSize(width: w, height: h)
    }

    var pageOriginInView: CGPoint {
        let size = rotatedPageDisplaySize
        let x = max(margin, (bounds.width - size.width) / 2)
        let y = max(margin, (bounds.height - size.height) / 2)
        return CGPoint(x: x, y: y)
    }

    func updateLayout(viewport: CGSize) {
        let size = rotatedPageDisplaySize
        let w = max(viewport.width, size.width + margin * 2)
        let h = max(viewport.height, size.height + margin * 2)
        if abs(frame.size.width - w) > 0.5 || abs(frame.size.height - h) > 0.5 {
            frame.size = CGSize(width: w, height: h)
        }
        needsDisplay = true
    }

    private func pdfToView(_ pt: CGPoint) -> CGPoint {
        let origin = pageOriginInView
        let rw = pageSize.width * scale
        let rh = pageSize.height * scale
        let x = pt.x * scale
        let y = pt.y * scale
        switch ((rotation % 360) + 360) % 360 {
        case 90:
            return CGPoint(x: origin.x + (rh - y), y: origin.y + x)
        case 180:
            return CGPoint(x: origin.x + (rw - x), y: origin.y + (rh - y))
        case 270:
            return CGPoint(x: origin.x + y, y: origin.y + (rw - x))
        default:
            return CGPoint(x: origin.x + x, y: origin.y + y)
        }
    }

    private func viewToPdf(_ viewPt: CGPoint) -> CGPoint {
        let origin = pageOriginInView
        let rw = pageSize.width * scale
        let rh = pageSize.height * scale
        let lx = viewPt.x - origin.x
        let ly = viewPt.y - origin.y
        guard scale > 0 else { return .zero }
        switch ((rotation % 360) + 360) % 360 {
        case 90:
            return CGPoint(x: ly / scale, y: (rh - lx) / scale)
        case 180:
            return CGPoint(x: (rw - lx) / scale, y: (rh - ly) / scale)
        case 270:
            return CGPoint(x: (rw - ly) / scale, y: lx / scale)
        default:
            return CGPoint(x: lx / scale, y: ly / scale)
        }
    }

    func visiblePdfRect() -> CGRect {
        guard pageSize.width > 0, pageSize.height > 0, scale > 0 else { return .zero }
        let vis = visibleRect
        let p0 = viewToPdf(CGPoint(x: vis.minX, y: vis.minY))
        let p1 = viewToPdf(CGPoint(x: vis.maxX, y: vis.minY))
        let p2 = viewToPdf(CGPoint(x: vis.minX, y: vis.maxY))
        let p3 = viewToPdf(CGPoint(x: vis.maxX, y: vis.maxY))
        let minX = min(min(p0.x, p1.x), min(p2.x, p3.x))
        let maxX = max(max(p0.x, p1.x), max(p2.x, p3.x))
        let minY = min(min(p0.y, p1.y), min(p2.y, p3.y))
        let maxY = max(max(p0.y, p1.y), max(p2.y, p3.y))
        let padX = (maxX - minX) * 0.15
        let padY = (maxY - minY) * 0.15
        let x0 = max(0, min(pageSize.width, minX - padX))
        let y0 = max(0, min(pageSize.height, minY - padY))
        let x1 = max(x0, min(pageSize.width, maxX + padX))
        let y1 = max(y0, min(pageSize.height, maxY + padY))
        return CGRect(x: x0, y: y0, width: x1 - x0, height: y1 - y0)
    }

    func scrollToFirstSearchHit() {
        guard let first = searchRects.first else { return }
        reveal(CGRect(x: first.x, y: first.y, width: first.width, height: first.height))
    }

    func reveal(_ rect: CGRect) {
        guard let scroll = enclosingScrollView else { return }
        let centerPdf = CGPoint(x: rect.midX, y: rect.midY)
        let centerView = pdfToView(centerPdf)
        let clip = scroll.contentView.bounds
        let maxX = max(0, bounds.width - clip.width)
        let maxY = max(0, bounds.height - clip.height)
        let targetX = max(0, min(maxX, centerView.x - clip.width / 2))
        let targetY = max(0, min(maxY, centerView.y - clip.height / 2))
        scroll.contentView.scroll(to: CGPoint(x: targetX, y: targetY))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.controlBackgroundColor.setFill()
        dirtyRect.fill()

        guard let image, pageSize.width > 0, pageSize.height > 0 else {
            let text = "PDFを開くか、ここへドロップしてください。" as NSString
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 13),
                .foregroundColor: NSColor.secondaryLabelColor,
            ]
            let sz = text.size(withAttributes: attrs)
            let pt = CGPoint(x: max(16, (bounds.width - sz.width) / 2), y: max(16, (bounds.height - sz.height) / 2))
            text.draw(at: pt, withAttributes: attrs)
            return
        }

        let origin = pageOriginInView
        let rotSize = rotatedPageDisplaySize
        let rw = pageSize.width * scale
        let rh = pageSize.height * scale

        NSGraphicsContext.saveGraphicsState()
        let transform = NSAffineTransform()
        transform.translateX(by: origin.x + rotSize.width / 2, yBy: origin.y + rotSize.height / 2)
        transform.rotate(byDegrees: CGFloat(rotation))
        transform.translateX(by: -rw / 2, yBy: -rh / 2)
        transform.concat()

        NSColor.white.setFill()
        NSRect(x: 0, y: 0, width: rw, height: rh).fill()

        image.draw(in: NSRect(x: 0, y: 0, width: rw, height: rh), from: .zero, operation: .sourceOver, fraction: 1.0, respectFlipped: true, hints: [.interpolation: NSImageInterpolation.high])

        if let tileImage, tileRect.width > 0, tileRect.height > 0 {
            let dest = NSRect(
                x: tileRect.x * scale,
                y: tileRect.y * scale,
                width: tileRect.width * scale,
                height: tileRect.height * scale
            )
            tileImage.draw(in: dest, from: .zero, operation: .sourceOver, fraction: 1.0, respectFlipped: true, hints: [.interpolation: NSImageInterpolation.high])
        }

        if !searchRects.isEmpty {
            NSColor(srgbRed: 1.0, green: 190.0 / 255.0, blue: 20.0 / 255.0, alpha: 0.37).setFill()
            for r in searchRects {
                NSRect(x: r.x * scale, y: r.y * scale, width: max(1, r.width * scale), height: max(1, r.height * scale)).fill()
            }
        }
        if hasSelection && selectionStart != selectionEnd, let reader {
            let selRects = reader.selectionRects(start: selectionStart, end: selectionEnd)
            NSColor(srgbRed: 60.0 / 255.0, green: 130.0 / 255.0, blue: 245.0 / 255.0, alpha: 0.33).setFill()
            for r in selRects {
                NSRect(x: r.x * scale, y: r.y * scale, width: max(1, r.width * scale), height: max(1, r.height * scale)).fill()
            }
        }
        if let reader, let index = reader.selectedComment, reader.comments.indices.contains(index) {
            for rect in reader.comments[index].rects {
                let dest = CGRect(x: rect.minX * scale, y: rect.minY * scale,
                                  width: rect.width * scale, height: rect.height * scale)
                if rect.size == .zero {
                    let color = NSColor.systemOrange
                    NSGradient(starting: color.withAlphaComponent(0.8), ending: color.withAlphaComponent(0))?
                        .draw(in: NSBezierPath(ovalIn: dest.insetBy(dx: -22, dy: -22)), relativeCenterPosition: .zero)
                } else {
                    NSColor.systemOrange.withAlphaComponent(0.4).setFill()
                    dest.insetBy(dx: -0.5, dy: -0.5).fill()
                }
            }
        }
        NSGraphicsContext.restoreGraphicsState()
    }

    // MARK: Pointer & Pan & Selection

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        guard let reader, reader.count > 0 else { return }
        if spaceHeld {
            beginPan(event)
            return
        }
        let local = convert(event.locationInWindow, from: nil)
        let pdf = viewToPdf(local)
        if pdf.x >= 0, pdf.y >= 0, pdf.x <= pageSize.width, pdf.y <= pageSize.height,
           let offset = reader.hitTest(pdfX: pdf.x, pdfY: pdf.y, requireNear: true) {
            selectionStart = offset
            selectionEnd = offset
            hasSelection = true
            selecting = true
            NSCursor.iBeam.push()
            needsDisplay = true
        } else {
            clearSelection()
        }
    }

    override func otherMouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        beginPan(event)
    }

    private func beginPan(_ event: NSEvent) {
        guard let scroll = enclosingScrollView else { return }
        selecting = false
        panning = true
        panStartInWindow = event.locationInWindow
        panScrollOrigin = scroll.contentView.bounds.origin
        NSCursor.closedHand.push()
    }

    override func mouseDragged(with event: NSEvent) {
        if panning {
            continuePan(event)
            return
        }
        if selecting, let reader {
            let local = convert(event.locationInWindow, from: nil)
            let pdf = viewToPdf(local)
            if let offset = reader.hitTest(pdfX: pdf.x, pdfY: pdf.y, requireNear: false), offset != selectionEnd {
                selectionEnd = offset
                needsDisplay = true
            }
        }
    }

    override func otherMouseDragged(with event: NSEvent) {
        if panning { continuePan(event) }
    }

    private func continuePan(_ event: NSEvent) {
        guard let scroll = enclosingScrollView else { return }
        let dx = event.locationInWindow.x - panStartInWindow.x
        let dy = event.locationInWindow.y - panStartInWindow.y
        let clip = scroll.contentView.bounds
        let maxX = max(0, bounds.width - clip.width)
        let maxY = max(0, bounds.height - clip.height)
        let nx = max(0, min(maxX, panScrollOrigin.x - dx))
        let ny = max(0, min(maxY, panScrollOrigin.y + dy))
        scroll.contentView.scroll(to: CGPoint(x: nx, y: ny))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    override func mouseUp(with event: NSEvent) {
        endInteraction()
    }

    override func otherMouseUp(with event: NSEvent) {
        endInteraction()
    }

    private func endInteraction() {
        if panning || selecting {
            NSCursor.pop()
            panning = false
            selecting = false
            if hasSelection && selectionStart == selectionEnd { hasSelection = false }
            needsDisplay = true
        }
    }

    override func scrollWheel(with event: NSEvent) {
        if event.modifierFlags.contains(.command), let reader, reader.image != nil {
            if event.scrollingDeltaY != 0 {
                reader.stepZoom(enlarge: event.scrollingDeltaY > 0)
            }
            return
        }
        if event.modifierFlags.contains(.shift), let scroll = enclosingScrollView {
            let delta = event.scrollingDeltaY != 0 ? event.scrollingDeltaY : event.scrollingDeltaX
            let clip = scroll.contentView.bounds
            let maxX = max(0, bounds.width - clip.width)
            let nx = max(0, min(maxX, clip.origin.x - delta * 4))
            scroll.contentView.scroll(to: CGPoint(x: nx, y: clip.origin.y))
            scroll.reflectScrolledClipView(scroll.contentView)
            return
        }
        super.scrollWheel(with: event)
    }

    override func magnify(with event: NSEvent) {
        guard let reader, reader.image != nil else { return }
        reader.setZoom(.manual, scale: scale * (1 + event.magnification))
    }

    override func keyDown(with event: NSEvent) {
        let step: CGFloat = 36
        switch event.keyCode {
        case 49: // Space
            spaceHeld = true
        case 53: // Escape
            clearSelection()
        case 123: scrollBy(dx: -step, dy: 0) // Left
        case 124: scrollBy(dx: step, dy: 0)  // Right
        case 126: scrollBy(dx: 0, dy: -step) // Up
        case 125: scrollBy(dx: 0, dy: step)  // Down
        case 116: scrollBy(dx: 0, dy: -(enclosingScrollView?.contentView.bounds.height ?? 400) * 0.9) // PageUp
        case 121: scrollBy(dx: 0, dy: (enclosingScrollView?.contentView.bounds.height ?? 400) * 0.9)  // PageDown
        case 115: scrollToY(0) // Home
        case 119: scrollToY(bounds.height) // End
        default: super.keyDown(with: event)
        }
    }

    override func keyUp(with event: NSEvent) {
        if event.keyCode == 49 { spaceHeld = false }
        else { super.keyUp(with: event) }
    }

    override func resignFirstResponder() -> Bool {
        spaceHeld = false
        return super.resignFirstResponder()
    }

    private func scrollBy(dx: CGFloat, dy: CGFloat) {
        guard let scroll = enclosingScrollView else { return }
        let clip = scroll.contentView.bounds
        let maxX = max(0, bounds.width - clip.width)
        let maxY = max(0, bounds.height - clip.height)
        scroll.contentView.scroll(to: CGPoint(
            x: max(0, min(maxX, clip.origin.x + dx)),
            y: max(0, min(maxY, clip.origin.y + dy))
        ))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func scrollToY(_ y: CGFloat) {
        guard let scroll = enclosingScrollView else { return }
        let clip = scroll.contentView.bounds
        let maxY = max(0, bounds.height - clip.height)
        scroll.contentView.scroll(to: CGPoint(x: clip.origin.x, y: max(0, min(maxY, y))))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    // MARK: Context Menu & Responder Copy/SelectAll

    override func menu(for event: NSEvent) -> NSMenu? {
        window?.makeFirstResponder(self)
        let menu = NSMenu()
        let copyItem = NSMenuItem(title: "コピー", action: #selector(copy(_:)), keyEquivalent: "")
        copyItem.target = self
        copyItem.isEnabled = hasSelection && selectionStart != selectionEnd
        let selectAllItem = NSMenuItem(title: "全選択", action: #selector(selectAll(_:)), keyEquivalent: "")
        selectAllItem.target = self
        selectAllItem.isEnabled = !(reader?.source.isEmpty ?? true)
        menu.addItem(copyItem)
        menu.addItem(selectAllItem)
        return menu
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(copy(_:)):
            return hasSelection && selectionStart != selectionEnd
        case #selector(selectAll(_:)):
            return !(reader?.source.isEmpty ?? true)
        default:
            return true
        }
    }

    @objc func copy(_ sender: Any?) {
        guard hasSelection, selectionStart != selectionEnd, let reader else { return }
        let text = reader.selectionText(start: selectionStart, end: selectionEnd)
        guard !text.isEmpty else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    @objc override func selectAll(_ sender: Any?) {
        guard let reader, !reader.source.isEmpty else { return }
        selectionStart = 0
        selectionEnd = reader.source.utf8.count
        hasSelection = selectionEnd > 0
        needsDisplay = true
    }

    // MARK: Drag & Drop PDF

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        droppedPdfUrl(sender) != nil ? .copy : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard let url = droppedPdfUrl(sender), let reader else { return false }
        reader.open(url)
        return true
    }

    private func droppedPdfUrl(_ info: NSDraggingInfo) -> URL? {
        guard let urls = info.draggingPasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] else { return nil }
        return urls.first { $0.pathExtension.lowercased() == "pdf" }
    }
}

private struct PdfPaperRepresentable: NSViewRepresentable {
    @ObservedObject var reader: Reading

    final class Coordinator: NSObject {
        weak var reader: Reading?
        weak var scrollView: NSScrollView?
        weak var canvas: PdfCanvasNSView?
        private var tileWork: DispatchWorkItem?
        private var lastImageID: UInt64 = 0

        func computeScale(viewport: CGSize) -> CGFloat {
            guard let reader, reader.pageSize.width > 0, reader.pageSize.height > 0 else { return 1 }
            let sideways = reader.rotation % 180 != 0
            let w = sideways ? reader.pageSize.height : reader.pageSize.width
            let h = sideways ? reader.pageSize.width : reader.pageSize.height
            let fitW = max(1, viewport.width - 17) / w
            let fitH = max(1, viewport.height - 17) / h
            switch reader.zoomMode {
            case .page: return min(fitW, fitH)
            case .width: return fitW
            case .manual: return reader.manualScale
            }
        }

        func sync(_ scroll: NSScrollView, canvas: PdfCanvasNSView) {
            guard let reader else { return }
            let viewport = scroll.contentView.bounds.size
            let scale = computeScale(viewport: viewport)
            if abs(reader.actualScale - scale) > 0.0005 {
                DispatchQueue.main.async { reader.actualScale = scale }
            }
            if lastImageID != reader.imageID {
                lastImageID = reader.imageID
                canvas.clearSelection()
            }
            canvas.reader = reader
            canvas.image = reader.image
            canvas.tileImage = reader.tileImage
            canvas.tileRect = reader.tileRect
            canvas.pageSize = reader.pageSize
            canvas.scale = scale
            canvas.rotation = reader.rotation
            canvas.searchRects = reader.searchRects
            canvas.updateLayout(viewport: viewport)
            scheduleTile()
        }

        @objc func boundsChanged(_ note: Notification) {
            guard let scrollView, let canvas else { return }
            sync(scrollView, canvas: canvas)
        }

        @objc func scrollEnded(_ note: Notification) {
            scheduleTile()
            savePdfPosition()
        }

        func scheduleTile() {
            tileWork?.cancel()
            guard let reader, let canvas, reader.count > 0, reader.pageSize.width > 0 else { return }
            let backing = scrollView?.window?.backingScaleFactor ?? 2.0
            let rasterScale = Double(canvas.scale * backing)
            let baseScale = min(2048.0 / Double(max(reader.pageSize.width, reader.pageSize.height)), 3.0)
            if rasterScale <= baseScale * 1.12 {
                if reader.tileImage != nil {
                    DispatchQueue.main.async { reader.tileImage = nil }
                }
                return
            }
            let work = DispatchWorkItem { [weak self] in
                guard let self, let reader = self.reader, let canvas = self.canvas else { return }
                let rect = canvas.visiblePdfRect()
                guard rect.width >= 1, rect.height >= 1 else { return }
                let backing = self.scrollView?.window?.backingScaleFactor ?? 2.0
                reader.requestTile(
                    scale: Double(canvas.scale * backing),
                    x: Double(rect.origin.x),
                    y: Double(rect.origin.y),
                    width: Double(rect.size.width),
                    height: Double(rect.size.height)
                )
            }
            tileWork = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.09, execute: work)
        }

        func savePdfPosition() {
            guard let reader, let scroll = scrollView, let canvas, reader.page > 0 else { return }
            let clip = scroll.contentView.bounds
            let maxX = max(0, canvas.bounds.width - clip.width)
            let maxY = max(0, canvas.bounds.height - clip.height)
            let rx = maxX > 0 ? Double(clip.origin.x / maxX) : 0
            let ry = maxY > 0 ? Double(clip.origin.y / maxY) : 0
            let existing = reader.getPosition(page: reader.page)
            reader.savePosition(
                page: reader.page,
                pdfX: rx,
                pdfY: ry,
                hasPdf: true,
                textOffset: existing?.textOffset ?? 0,
                hasText: existing?.hasText ?? false
            )
        }

        func restorePdfPosition(page: UInt32) {
            guard let reader, let scroll = scrollView, let canvas, page == reader.page else { return }
            let clip = scroll.contentView.bounds
            let maxX = max(0, canvas.bounds.width - clip.width)
            let maxY = max(0, canvas.bounds.height - clip.height)
            if let pos = reader.getPosition(page: page), pos.hasPdf {
                let x = max(0, min(1, pos.pdfX)) * Double(maxX)
                let y = max(0, min(1, pos.pdfY)) * Double(maxY)
                scroll.contentView.scroll(to: CGPoint(x: x, y: y))
                scroll.reflectScrolledClipView(scroll.contentView)
            } else {
                scroll.contentView.scroll(to: .zero)
                scroll.reflectScrolledClipView(scroll.contentView)
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.hasHorizontalScroller = true
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = true
        scroll.backgroundColor = .controlBackgroundColor
        scroll.allowsMagnification = false
        let canvas = PdfCanvasNSView(frame: .zero)
        canvas.reader = reader
        scroll.documentView = canvas
        scroll.contentView.postsBoundsChangedNotifications = true
        scroll.postsFrameChangedNotifications = true

        let coord = context.coordinator
        coord.reader = reader
        coord.scrollView = scroll
        coord.canvas = canvas

        NotificationCenter.default.addObserver(coord, selector: #selector(Coordinator.boundsChanged(_:)), name: NSView.frameDidChangeNotification, object: scroll)
        NotificationCenter.default.addObserver(coord, selector: #selector(Coordinator.scrollEnded(_:)), name: NSScrollView.didEndLiveScrollNotification, object: scroll)

        reader.onRestorePdfPosition = { [weak coord] page in coord?.restorePdfPosition(page: page) }
        reader.onScrollToSearchHit = { [weak canvas] in canvas?.scrollToFirstSearchHit() }
        reader.onRevealComment = { [weak canvas] rect in canvas?.reveal(rect) }
        reader.onSavePdfPosition = { [weak coord] in coord?.savePdfPosition() }
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let canvas = scroll.documentView as? PdfCanvasNSView else { return }
        context.coordinator.sync(scroll, canvas: canvas)
    }
}

// MARK: - Selectable Read-Only Translation View

private struct SelectableText: NSViewRepresentable {
    @ObservedObject var reader: Reading
    let text: String
    let fontPoints: Double
    let customSize: Bool

    final class Coordinator: NSObject {
        weak var reader: Reading?
        weak var scrollView: NSScrollView?

        @objc func scrollEnded(_ note: Notification) { saveTextPosition() }

        func saveTextPosition() {
            guard let reader, let scroll = scrollView, reader.page > 0 else { return }
            let offset = Double(scroll.contentView.bounds.origin.y)
            let existing = reader.getPosition(page: reader.page)
            reader.savePosition(
                page: reader.page,
                pdfX: existing?.pdfX ?? 0,
                pdfY: existing?.pdfY ?? 0,
                hasPdf: existing?.hasPdf ?? false,
                textOffset: offset,
                hasText: true
            )
        }

        func restoreTextPosition(page: UInt32) {
            guard let reader, let scroll = scrollView, page == reader.page else { return }
            if let pos = reader.getPosition(page: page), pos.hasText {
                scroll.contentView.scroll(to: CGPoint(x: 0, y: pos.textOffset))
                scroll.reflectScrolledClipView(scroll.contentView)
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        let view = scroll.documentView as! NSTextView
        view.isEditable = false
        view.isSelectable = true
        view.isRichText = false
        view.allowsUndo = false
        view.usesFindPanel = false
        view.isAutomaticLinkDetectionEnabled = false
        view.textContainerInset = NSSize(width: 14, height: 10)
        view.font = .preferredFont(forTextStyle: .body)
        view.drawsBackground = false
        scroll.drawsBackground = false

        let coord = context.coordinator
        coord.reader = reader
        coord.scrollView = scroll
        NotificationCenter.default.addObserver(coord, selector: #selector(Coordinator.scrollEnded(_:)), name: NSScrollView.didEndLiveScrollNotification, object: scroll)
        reader.onRestoreTextPosition = { [weak coord] page in coord?.restoreTextPosition(page: page) }
        reader.onSaveTextPosition = { [weak coord] in coord?.saveTextPosition() }
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let view = scroll.documentView as? NSTextView else { return }
        let targetFont = customSize ? NSFont.systemFont(ofSize: CGFloat(fontPoints)) : NSFont.preferredFont(forTextStyle: .body)
        if view.font != targetFont { view.font = targetFont }
        guard view.string != text else { return }
        let previous = view.string
        if !previous.isEmpty, text.utf16.starts(with: previous.utf16), let storage = view.textStorage {
            let position = scroll.contentView.bounds.origin
            let selection = view.selectedRanges
            let suffix = String(decoding: text.utf16.dropFirst(previous.utf16.count), as: UTF16.self)
            storage.replaceCharacters(in: NSRange(location: storage.length, length: 0), with: suffix)
            if view.selectedRanges != selection { view.selectedRanges = selection }
            scroll.contentView.scroll(to: position)
            scroll.reflectScrolledClipView(scroll.contentView)
        } else {
            view.string = text
            view.scrollToBeginningOfDocument(nil)
        }
    }
}

// MARK: - Original Paper Pane

private struct WithPageComments<Content: View>: View {
    @ObservedObject var reader: Reading
    let translated: Bool
    @ViewBuilder var content: () -> Content

    var body: some View {
        GeometryReader { geometry in
            HStack(spacing: 0) {
                content().frame(maxWidth: .infinity, maxHeight: .infinity)
                if !reader.comments.isEmpty {
                    Divider()
                    VStack(alignment: .leading, spacing: 0) {
                        Text(translated ? "コメントの訳" : "原文コメント")
                            .font(.headline).padding(8)
                        ScrollViewReader { proxy in
                            ScrollView {
                                LazyVStack(alignment: .leading, spacing: 0) {
                                    ForEach(reader.comments) { row in
                                        VStack(alignment: .leading, spacing: 4) {
                                            Text("#\(row.id + 1)").font(.caption).foregroundStyle(.secondary)
                                            Text(translated ? row.translatedLabel : row.source)
                                                .font(.system(size: reader.translationFontPoints)).textSelection(.enabled)
                                        }
                                        .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                                        .background(reader.selectedComment == row.id ? Color.orange.opacity(0.23) : Color.clear)
                                        .contentShape(Rectangle())
                                        .simultaneousGesture(TapGesture().onEnded { reader.selectComment(row.id, translated: translated) })
                                        .accessibilityAction { reader.selectComment(row.id, translated: translated) }
                                        .id(row.id)
                                        Divider()
                                    }
                                }
                            }
                            .onChange(of: reader.commentClick) { _, _ in
                                if reader.clickedTranslation != translated, let index = reader.selectedComment {
                                    proxy.scrollTo(index)
                                }
                            }
                        }
                    }.frame(width: min(280, geometry.size.width * 0.34))
                }
            }
        }
    }
}

private struct OriginalPaper: View {
    @ObservedObject var reader: Reading
    @State private var entry = ""
    @State private var pageEntry = ""
    @FocusState private var editingZoom: Bool
    @FocusState private var editingPage: Bool

    private func showPercent() {
        entry = reader.image == nil ? "" : Double(reader.actualScale * 100).formatted(.number.precision(.fractionLength(0...1))) + "%"
    }

    private func submitScale() {
        let string = entry.replacingOccurrences(of: "％", with: "%")
            .trimmingCharacters(in: CharacterSet.whitespaces.union(CharacterSet(charactersIn: "%")))
        let formatter = NumberFormatter()
        formatter.numberStyle = .decimal
        if let value = formatter.number(from: string)?.doubleValue ?? Double(string), value.isFinite, value > 0 {
            reader.setZoom(.manual, scale: CGFloat(value) / 100)
        }
        showPercent()
    }

    private var smaller: CGFloat? { Reading.zoomSteps.last { $0 < reader.actualScale - 0.001 } }
    private var larger: CGFloat? { Reading.zoomSteps.first { $0 > reader.actualScale + 0.001 } }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: 6) {
                    Text("原文 —").font(.headline)
                    Button { if reader.page > 1 { reader.go(reader.page - 1) } } label: { Image(systemName: "chevron.left") }
                        .accessibilityLabel("前のページ").disabled(reader.page <= 1)
                    TextField("ページ", text: $pageEntry).frame(width: 48).multilineTextAlignment(.center)
                        .focused($editingPage)
                        .accessibilityLabel("ページ番号").disabled(reader.count == 0)
                        .onSubmit {
                            if let value = UInt32(pageEntry) { reader.go(value) }
                            pageEntry = reader.page == 0 ? "" : String(reader.page)
                        }
                    Text(reader.count == 0 ? "" : "/ \(reader.count)").monospacedDigit()
                    Button { reader.go(reader.page + 1) } label: { Image(systemName: "chevron.right") }
                        .accessibilityLabel("次のページ").disabled(reader.page >= reader.count)
                    HStack(spacing: 5) {
                        Button { if let smaller { reader.setZoom(.manual, scale: smaller) } } label: { Image(systemName: "minus") }
                            .accessibilityLabel("縮小").disabled(smaller == nil)
                            .keyboardShortcut("-", modifiers: .command)
                        TextField("倍率", text: $entry).frame(width: 62).multilineTextAlignment(.center)
                            .textFieldStyle(.roundedBorder).focused($editingZoom)
                            .accessibilityLabel("PDFの倍率").onSubmit(submitScale)
                        Button { if let larger { reader.setZoom(.manual, scale: larger) } } label: { Image(systemName: "plus") }
                            .accessibilityLabel("拡大").disabled(larger == nil)
                            .keyboardShortcut("=", modifiers: .command)
                        Menu(reader.zoomMode == .page ? "ページ全体" : reader.zoomMode == .width ? "幅に合わせる" : "倍率指定") {
                            Button("ページ全体") { reader.setZoom(.page) }
                            Button("幅に合わせる") { reader.setZoom(.width) }
                        }.fixedSize().accessibilityLabel("ページの表示方法")
                    }.disabled(reader.image == nil)
                }.padding(.horizontal, 10).frame(height: 38)
            }.frame(height: 38)
            WithPageComments(reader: reader, translated: false) {
                PdfPaperRepresentable(reader: reader)
            }
        }
        .onChange(of: reader.actualScale, initial: true) { _, _ in if !editingZoom { showPercent() } }
        .onChange(of: reader.imageID) { _, _ in if !editingZoom { showPercent() } }
        .onChange(of: reader.page, initial: true) { _, page in pageEntry = page == 0 ? "" : String(page) }
        .onChange(of: editingZoom) { _, editing in if !editing { showPercent() } }
        .onChange(of: reader.focusPageTrigger) { _, _ in
            if reader.count > 0 { editingPage = true }
        }
    }
}

// MARK: - Main Viewer

struct Viewer: View {
    @ObservedObject var reader: Reading
    @State private var password = ""
    @State private var modelInput = ""
    @State private var fontSizeInput = ""
    @FocusState private var searchFocus: Bool

    private var ocrLanguageMenu: some View {
        let recognized = reader.ocrLanguage
        let identifiedLabel = reader.ocrLanguageNames[recognized]
        let showButton = reader.count > 0 && reader.imageReading &&
            (identifiedLabel != nil || reader.ocrPendingLanguage || reader.ocrScriptDetected || !reader.ocrLanguageChoice.isEmpty)
        let candidateSet = Set(reader.ocrCandidates)
        let prioritized = reader.ocrCandidates.compactMap { tag in
            reader.ocrLanguageNames[tag].map { OcrLanguageEntry(tag: tag, label: $0) }
        }
        let others = reader.ocrLanguages.filter {
            !candidateSet.contains($0.tag) && $0.tag != recognized && $0.tag != reader.ocrLanguageChoice
        }

        return Group {
            if showButton {
                HStack(spacing: 4) {
                    Menu(identifiedLabel ?? "言語を選択") {
                        Text("別の言語で読み直す")
                        if !prioritized.isEmpty {
                            ForEach(prioritized) { entry in
                                Button(entry.label) { reader.setOcrLanguage(entry.tag) }
                                    .disabled(entry.tag == reader.ocrLanguageChoice)
                            }
                            Divider()
                            Menu("その他の言語") {
                                ForEach(others) { entry in
                                    Button(entry.label) { reader.setOcrLanguage(entry.tag) }
                                }
                            }
                        } else {
                            ForEach(reader.ocrLanguages) { entry in
                                Button(entry.label) { reader.setOcrLanguage(entry.tag) }
                                    .disabled(entry.tag == reader.ocrLanguageChoice)
                            }
                        }
                        if !reader.ocrLanguageChoice.isEmpty {
                            Divider()
                            Button("自動判別に戻す") { reader.setOcrLanguage("") }
                        }
                    }
                    .fixedSize()
                    .help("別の言語で読み直す")
                    if identifiedLabel != nil && !reader.ocrPendingLanguage {
                        Text("として読み取り").foregroundStyle(.secondary)
                    }
                }
            }
        }
    }

    private var ocrSwitch: some View {
        Toggle(isOn: Binding(get: { reader.imageReading }, set: reader.setImageReading)) {
            Text("画像から読み取り (OCR)")
        }.toggleStyle(.switch)
    }

    private var translationHeadingText: String {
        reader.translationStatus.isEmpty ? "訳文" : "訳文 — \(reader.translationStatus)"
    }

    private var translationHeader: some View {
        ViewThatFits(in: .horizontal) {
            HStack {
                Text(translationHeadingText).font(.headline).fixedSize()
                Spacer()
                if reader.count > 0 {
                    if reader.imageReading { ocrLanguageMenu.fixedSize() }
                    ocrSwitch.fixedSize()
                }
            }.frame(height: 38)
            VStack(alignment: .trailing, spacing: 4) {
                HStack {
                    Text(translationHeadingText).font(.headline)
                    Spacer()
                    if reader.imageReading { ocrLanguageMenu }
                }
                ocrSwitch
            }.padding(.vertical, 6)
        }.padding(.horizontal, 12)
    }

    private var welcomePane: some View {
        ScrollView {
            VStack(spacing: 16) {
                Spacer(minLength: 40)
                Text("Built with PLaMo")
                    .font(.title2.bold())
                Text("このアプリは株式会社Preferred Networksが提供するPLaMo-3-translate-0.8b-GGUFを利用しています")
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 420)
                Button("PLaMoコミュニティライセンス契約") {
                    reader.showModelLicense()
                }
                .buttonStyle(.link)
                Spacer(minLength: 40)
            }
            .frame(maxWidth: .infinity)
            .padding(24)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Button("PDFを開く", action: reader.pick)
                if reader.showSearch {
                    TextField("PDF内を検索", text: $reader.searchQuery)
                        .frame(maxWidth: 200)
                        .focused($searchFocus)
                        .onSubmit { reader.find(reader.searchQuery, backwards: false) }
                        .onExitCommand { reader.closeSearch() }
                    Button("前へ") { reader.find(reader.searchQuery, backwards: true) }
                    Button("次へ") { reader.find(reader.searchQuery, backwards: false) }
                    Toggle("英字の大文字・小文字を区別", isOn: $reader.matchCase)
                        .toggleStyle(.checkbox)
                    Button("×") { reader.closeSearch() }
                        .accessibilityLabel("検索を閉じる")
                }
                Spacer()
            }.padding(8)
            Divider()
            HSplitView {
                OriginalPaper(reader: reader)
                    .frame(minWidth: 220, maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                VStack(alignment: .leading, spacing: 0) {
                    translationHeader
                    if reader.count == 0 {
                        welcomePane
                    } else {
                        WithPageComments(reader: reader, translated: true) {
                            SelectableText(
                                reader: reader,
                                text: reader.displayedBody,
                                fontPoints: reader.translationFontPoints,
                                customSize: reader.customFontSize
                            )
                        }
                    }
                }.frame(minWidth: 220, maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
            Divider()
            HStack(spacing: 16) {
                Text(reader.status).font(.callout).lineLimit(2)
                Spacer()
                if !reader.cpuStatus.isEmpty {
                    Text(reader.cpuStatus)
                        .font(.callout.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .help("CPU: コンピューター全体の使用率（約1秒ごとの概算）")
                }
                if !reader.translationStatus.isEmpty {
                    Text(reader.translationStatus).font(.callout).foregroundStyle(.secondary)
                }
            }.padding(.horizontal, 10).padding(.vertical, 6)
        }
        .navigationTitle(reader.title)
        .onDrop(of: [.fileURL], isTargeted: nil) { providers in
            guard let first = providers.first else { return false }
            _ = first.loadObject(ofClass: URL.self) { url, _ in
                if let url, url.pathExtension.lowercased() == "pdf" {
                    DispatchQueue.main.async { reader.open(url) }
                }
            }
            return true
        }
        .onChange(of: reader.focusSearchTrigger) { _, _ in
            searchFocus = true
        }
        .sheet(isPresented: $reader.needsPassword) {
            VStack(alignment: .leading, spacing: 12) {
                Text("PDFのパスワードを入力してください。").font(.headline)
                SecureField("PDFのパスワード", text: $password)
                HStack {
                    Spacer()
                    Button("キャンセル") {
                        password = ""
                        reader.needsPassword = false
                        reader.closeDocument()
                    }.keyboardShortcut(.cancelAction)
                    Button("開く") {
                        let entered = password
                        password = ""
                        reader.needsPassword = false
                        reader.unlock(entered)
                    }.keyboardShortcut(.defaultAction)
                }
            }.padding().frame(minWidth: 320)
        }
        .sheet(isPresented: $reader.showModelSheet) {
            VStack(alignment: .leading, spacing: 12) {
                Text("モデル設定").font(.headline)
                Text("起動時はアプリと同じフォルダーの同梱モデルを自動で読み込みます。\nここでは別のPLaMo 3 Translate 0.8B GGUFまたは同梱形式のモデルを選択できます。利用条件は同梱のPLaMoライセンスで確認してください。")
                    .font(.callout)
                HStack {
                    TextField("モデルファイルのパス", text: $modelInput)
                    Button("ファイルを選択…") {
                        let panel = NSOpenPanel()
                        panel.allowsMultipleSelection = false
                        panel.canChooseDirectories = false
                        if let gguf = UTType(filenameExtension: "gguf"),
                           let safetensors = UTType(filenameExtension: "safetensors") {
                            panel.allowedContentTypes = [gguf, safetensors]
                        }
                        if panel.runModal() == .OK, let url = panel.url {
                            modelInput = url.path
                        }
                    }
                }
                HStack {
                    Button("ライセンス・利用条件") {
                        reader.showModelSheet = false
                        DispatchQueue.main.async { reader.showLicenses() }
                    }.buttonStyle(.link)
                    Spacer()
                    Button("キャンセル") { reader.showModelSheet = false }.keyboardShortcut(.cancelAction)
                    Button("適用") {
                        reader.showModelSheet = false
                        reader.selectModel(modelInput)
                    }.keyboardShortcut(.defaultAction)
                }
            }
            .padding()
            .frame(minWidth: 520)
            .onAppear { modelInput = reader.modelPath }
        }
        .sheet(isPresented: $reader.showTextSizeSheet) {
            VStack(alignment: .leading, spacing: 12) {
                Text("訳文の文字サイズ").font(.headline)
                Text("ポイント (4〜200)").font(.callout)
                TextField("ポイント", text: $fontSizeInput).frame(width: 120)
                HStack {
                    Spacer()
                    Button("キャンセル") { reader.showTextSizeSheet = false }.keyboardShortcut(.cancelAction)
                    Button("適用") {
                        if let v = Double(fontSizeInput), v.isFinite {
                            reader.translationFontPoints = max(4, min(200, v))
                            reader.customFontSize = true
                        }
                        reader.showTextSizeSheet = false
                    }.keyboardShortcut(.defaultAction)
                }
            }
            .padding()
            .frame(minWidth: 280)
            .onAppear {
                fontSizeInput = String(format: "%.0f", reader.translationFontPoints)
            }
        }
        .sheet(item: $reader.infoSheet) { info in
            VStack(alignment: .leading, spacing: 12) {
                Text(info.title).font(.headline)
                ScrollView {
                    Text(info.body)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(4)
                }
                .frame(minWidth: 560, minHeight: 320, maxHeight: 480)
                HStack {
                    if info.offerCopy {
                        Button("コピー") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(info.body, forType: .string)
                        }
                    }
                    Spacer()
                    Button("閉じる") { reader.infoSheet = nil }.keyboardShortcut(.defaultAction)
                }
            }.padding()
        }
    }
}

// MARK: - App Delegate, Full Menu Bar, Split Equalization, F6 Focus Cycling

final class Delegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation {
    let reader = Reading()
    var window: NSWindow?
    private var titleObservation: AnyCancellable?
    private var recentObservation: AnyCancellable?
    private var recentMenu = NSMenu(title: "この起動中に開いたPDF")
    private var keyMonitor: Any?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1120, height: 760),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.isRestorable = false
        window.minSize = NSSize(width: 600, height: 360)
        titleObservation = reader.$title.sink { [weak window] title in window?.title = title }
        recentObservation = reader.$recentPaths.sink { [weak self] paths in self?.rebuildRecentMenu(paths) }
        window.contentView = NSHostingView(rootView: Viewer(reader: reader))
        window.delegate = self
        self.window = window

        installMenus()
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if event.keyCode == 97 { // F6
                let backwards = event.modifierFlags.contains(.shift)
                self?.cyclePaneFocus(backwards: backwards)
                return nil
            }
            return event
        }

        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        let initialPdf: URL? = (CommandLine.arguments.count == 2 && CommandLine.arguments[1].lowercased().hasSuffix(".pdf"))
            ? URL(fileURLWithPath: CommandLine.arguments[1]) : nil
        #if !VIEWER_UI_TEST
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.reader.pickStartupModelIfMissing()
            if let initialPdf { self.reader.open(initialPdf) }
        }
        #else
        if let initialPdf { reader.open(initialPdf) }
        #endif
    }

    private func installMenus() {
        let bar = NSMenu()

        // App menu
        let appMenu = NSMenu()
        bar.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = appMenu
        appMenu.addItem(withTitle: "このアプリについて", action: #selector(showAbout), keyEquivalent: "").target = self
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "モデルを選択…", action: #selector(openModelSettings), keyEquivalent: ",").target = self
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "終了", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        // ファイル
        let fileMenu = NSMenu(title: "ファイル")
        bar.addItem(withTitle: "ファイル", action: nil, keyEquivalent: "").submenu = fileMenu
        fileMenu.addItem(withTitle: "PDFを開く…", action: #selector(pick), keyEquivalent: "o").target = self
        let recentItem = fileMenu.addItem(withTitle: "この起動中に開いたPDF", action: nil, keyEquivalent: "")
        recentItem.submenu = recentMenu
        fileMenu.addItem(withTitle: "文書を閉じる", action: #selector(closeDocument), keyEquivalent: "w").target = self
        fileMenu.addItem(.separator())
        fileMenu.addItem(withTitle: "終了", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        // 選択・コピー
        let edit = NSMenu(title: "選択・コピー")
        bar.addItem(withTitle: "選択・コピー", action: nil, keyEquivalent: "").submenu = edit
        edit.addItem(withTitle: "コピー", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "全選択", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        edit.addItem(.separator())
        edit.addItem(withTitle: "ページの原文をコピー", action: #selector(copySource), keyEquivalent: "").target = self
        edit.addItem(.separator())
        edit.addItem(withTitle: "PDF内を検索…", action: #selector(openSearch), keyEquivalent: "f").target = self
        edit.addItem(withTitle: "次の検索結果", action: #selector(findNext), keyEquivalent: "").target = self
        edit.addItem(withTitle: "前の検索結果", action: #selector(findPrevious), keyEquivalent: "").target = self

        // 表示
        let view = NSMenu(title: "表示")
        bar.addItem(withTitle: "表示", action: nil, keyEquivalent: "").submenu = view
        view.addItem(withTitle: "幅に合わせる", action: #selector(fitWidth), keyEquivalent: "").target = self
        view.addItem(withTitle: "ページ全体", action: #selector(fitPage), keyEquivalent: "0").target = self
        view.addItem(withTitle: "左回転", action: #selector(rotateLeft), keyEquivalent: "").target = self
        view.addItem(withTitle: "右回転", action: #selector(rotateRight), keyEquivalent: "").target = self
        view.addItem(withTitle: "左右を均等にする", action: #selector(equalPanes), keyEquivalent: "").target = self
        view.addItem(withTitle: "訳文の文字サイズ…", action: #selector(openTextSize), keyEquivalent: "").target = self
        view.addItem(.separator())
        view.addItem(withTitle: "ページ番号へ", action: #selector(focusPage), keyEquivalent: "g").target = self
        view.addItem(withTitle: "前のページ", action: #selector(prevPage), keyEquivalent: "[").target = self
        view.addItem(withTitle: "次のページ", action: #selector(nextPage), keyEquivalent: "]").target = self

        // 翻訳
        let translate = NSMenu(title: "翻訳")
        bar.addItem(withTitle: "翻訳", action: nil, keyEquivalent: "").submenu = translate
        translate.addItem(withTitle: "現在ページを自動翻訳", action: #selector(toggleAutoTranslate), keyEquivalent: "").target = self
        translate.addItem(.separator())
        translate.addItem(withTitle: "標準文体", action: #selector(selectPlainStyle), keyEquivalent: "").target = self
        translate.addItem(withTitle: "やさしい文体", action: #selector(selectEasyStyle), keyEquivalent: "").target = self

        // モデル設定
        let model = NSMenu(title: "モデル設定")
        bar.addItem(withTitle: "モデル設定", action: nil, keyEquivalent: "").submenu = model
        model.addItem(withTitle: "モデルを選択…", action: #selector(openModelSettings), keyEquivalent: ",").target = self

        // ヘルプ
        let help = NSMenu(title: "ヘルプ")
        bar.addItem(withTitle: "ヘルプ", action: nil, keyEquivalent: "").submenu = help
        help.addItem(withTitle: "操作方法", action: #selector(showHelp), keyEquivalent: "").target = self
        help.addItem(withTitle: "診断情報をコピー…", action: #selector(showDiagnostics), keyEquivalent: "").target = self
        help.addItem(withTitle: "ライセンス…", action: #selector(showLicenses), keyEquivalent: "").target = self
        help.addItem(withTitle: "このアプリについて", action: #selector(showAbout), keyEquivalent: "").target = self

        NSApp.mainMenu = bar
    }

    private func rebuildRecentMenu(_ paths: [URL]) {
        recentMenu.removeAllItems()
        if paths.isEmpty {
            let empty = NSMenuItem(title: "履歴なし", action: nil, keyEquivalent: "")
            empty.isEnabled = false
            recentMenu.addItem(empty)
            return
        }
        for (index, url) in paths.enumerated() {
            let item = NSMenuItem(title: url.lastPathComponent, action: #selector(openRecent(_:)), keyEquivalent: "")
            item.target = self
            item.tag = index
            item.toolTip = url.path
            recentMenu.addItem(item)
        }
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(closeDocument), #selector(openSearch), #selector(findNext), #selector(findPrevious),
             #selector(fitWidth), #selector(fitPage), #selector(rotateLeft), #selector(rotateRight), #selector(focusPage):
            return reader.count > 0
        case #selector(prevPage):
            return reader.page > 1
        case #selector(nextPage):
            return reader.page < reader.count
        case #selector(copySource):
            return !reader.source.isEmpty
        case #selector(toggleAutoTranslate):
            item.state = reader.autoTranslate ? .on : .off
            return true
        case #selector(selectPlainStyle):
            item.state = !reader.easyStyle ? .on : .off
            return true
        case #selector(selectEasyStyle):
            item.state = reader.easyStyle ? .on : .off
            return true
        default:
            return true
        }
    }

    @objc private func pick() { reader.pick() }
    @objc private func openRecent(_ sender: NSMenuItem) {
        guard sender.tag >= 0, sender.tag < reader.recentPaths.count else { return }
        reader.open(reader.recentPaths[sender.tag])
    }
    @objc private func closeDocument() { reader.closeDocument() }
    @objc private func copySource() {
        guard !reader.source.isEmpty else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(reader.source, forType: .string)
    }
    @objc private func openSearch() { reader.openSearch() }
    @objc private func findNext() { reader.find(reader.searchQuery, backwards: false) }
    @objc private func findPrevious() { reader.find(reader.searchQuery, backwards: true) }
    @objc private func fitWidth() { reader.setZoom(.width) }
    @objc private func fitPage() { reader.setZoom(.page) }
    @objc private func rotateLeft() { reader.rotate(-90) }
    @objc private func rotateRight() { reader.rotate(90) }
    @objc private func equalPanes() {
        guard let root = window?.contentView, let split = findView(in: root, ofType: NSSplitView.self) else { return }
        split.setPosition(split.bounds.width / 2, ofDividerAt: 0)
    }
    @objc private func openTextSize() { reader.showTextSizeSheet = true }
    @objc private func focusPage() { reader.focusPageTrigger &+= 1 }
    @objc private func prevPage() { if reader.page > 1 { reader.go(reader.page - 1) } }
    @objc private func nextPage() { reader.go(reader.page + 1) }
    @objc private func toggleAutoTranslate() { reader.setTranslationOptions(automatic: !reader.autoTranslate, easy: reader.easyStyle) }
    @objc private func selectPlainStyle() { reader.setTranslationOptions(automatic: reader.autoTranslate, easy: false) }
    @objc private func selectEasyStyle() { reader.setTranslationOptions(automatic: reader.autoTranslate, easy: true) }
    @objc private func openModelSettings() { reader.showModelSheet = true }
    @objc private func showHelp() { reader.showHelp() }
    @objc private func showDiagnostics() { reader.showDiagnostics() }
    @objc private func showLicenses() { reader.showLicenses() }
    @objc private func showAbout() { reader.showAbout() }

    private func findView<T: NSView>(in parent: NSView, ofType type: T.Type) -> T? {
        if let match = parent as? T { return match }
        for child in parent.subviews {
            if let found = findView(in: child, ofType: type) { return found }
        }
        return nil
    }

    private func findButton(in parent: NSView, titled title: String) -> NSButton? {
        if let btn = parent as? NSButton, btn.title == title { return btn }
        for child in parent.subviews {
            if let found = findButton(in: child, titled: title) { return found }
        }
        return nil
    }

    private func cyclePaneFocus(backwards: Bool) {
        guard let window, let root = window.contentView else { return }
        let canvas = findView(in: root, ofType: PdfCanvasNSView.self)
        let right: NSView? = reader.count == 0
            ? findButton(in: root, titled: "PLaMoコミュニティライセンス契約")
            : findView(in: root, ofType: NSTextView.self)
        let openBtn = findButton(in: root, titled: "PDFを開く")
        let targets: [NSView?] = [canvas, right, openBtn]
        let responder = window.firstResponder as? NSView
        var current = 2
        if let responder {
            if let canvas, responder === canvas || responder.isDescendant(of: canvas) { current = 0 }
            else if let right, responder === right || responder.isDescendant(of: right) { current = 1 }
        }
        for step in 1...3 {
            let idx = (current + (backwards ? (3 - step) : step)) % 3
            if let target = targets[idx] {
                window.makeFirstResponder(target)
                return
            }
        }
    }

    func application(_ sender: NSApplication, open urls: [URL]) { if let url = urls.first { reader.open(url) } }
    func applicationWillTerminate(_ notification: Notification) {
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        reader.shutdown()
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool { false }
}

#if !VIEWER_UI_TEST
@main
#endif
enum ViewerApp {
    static func main() {
        if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--internal-ocr-worker" {
            Foundation.exit(reader_run_ocr_worker(CommandLine.arguments[2]))
        }
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        let delegate = Delegate()
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }
}
