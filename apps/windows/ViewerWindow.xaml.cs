using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.System;
using WinRT.Interop;

namespace OfflinePdf;

public sealed partial class ViewerWindow : Window
{
    private const string Product = "Offline PDF Translator";
    private IntPtr reader = Core.reader_new();
    private readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(60) };
    private readonly DispatcherTimer cpuTimer = new() { Interval = TimeSpan.FromSeconds(1) };
    private readonly List<string> recent = new();
    private readonly string? initialPdfPath;
    private ulong revision, imageId, lastIdle, lastTotal;
    private uint page, count;
    private string path = "", currentSource = "", currentTranslation = "", modelPath = "";
    private bool passwordDialogOpen, startupHandled;
    private string ocrLanguageChoice = "", currentOcrLanguage = "";
    private string[] currentOcrCandidates = Array.Empty<string>();
    private bool ocrScriptDetected, ocrPendingLanguage;

    public ViewerWindow(string? initialPdf = null)
    {
        initialPdfPath = initialPdf;
        InitializeComponent();
        InitPaperInteractions();
        AppWindow.Resize(new Windows.Graphics.SizeInt32(1120, 780));
        if (reader == IntPtr.Zero)
        {
            Status.Text = "閲覧処理を開始できません。";
        }
        else
        {
            Core.reader_use_ocr_worker(reader, 1);
            modelPath = Core.GetBundledModelPath();
        }
        timer.Tick += (_, _) => Refresh();
        cpuTimer.Tick += (_, _) => UpdateCpuUse();
        Closed += (_, _) =>
        {
            SaveCurrentPosition();
            timer.Stop();
            tileTimer.Stop();
            cpuTimer.Stop();
            Core.reader_free(reader);
            reader = IntPtr.Zero;
        };
        Shortcut(VirtualKey.O, () => Pick(this, new RoutedEventArgs()));
        Shortcut(VirtualKey.W, CloseCurrentDocument);
        Shortcut(VirtualKey.Q, Close);
        Shortcut(VirtualKey.G, () => FocusPage(this, new RoutedEventArgs()));
        Shortcut(VirtualKey.F, ShowSearch);
        Shortcut((VirtualKey)0xBC, SelectModel);
        Shortcut((VirtualKey)0xDB, () => Navigate(page - 1));
        Shortcut((VirtualKey)0xDD, () => Navigate(page + 1));
        Shortcut(VirtualKey.Number0, () => SetZoom(ZoomMode.Page));
        Shortcut(VirtualKey.Add, () => StepZoom(true));
        Shortcut(VirtualKey.Subtract, () => StepZoom(false));
        Shortcut((VirtualKey)0xBB, () => StepZoom(true));
        Shortcut((VirtualKey)0xBD, () => StepZoom(false));
        PaperScroll.AddHandler(UIElement.PointerWheelChangedEvent, new PointerEventHandler(ZoomWheel), true);
    }

    private void RootLoaded(object sender, RoutedEventArgs e)
    {
        if (startupHandled) return;
        startupHandled = true;
        DispatcherQueue.TryEnqueue(HandleStartup);
    }

    private void HandleStartup()
    {
        if (reader != IntPtr.Zero && Core.reader_has_bundled_model() == 0)
        {
            var picked = FilePicker.Open(
                WindowNative.GetWindowHandle(this),
                "GGUF (*.gguf)\0*.gguf\0すべてのファイル (*.*)\0*.*\0\0",
                "同梱GGUFが見つかりません。モデルを選択してください");
            if (picked != null)
            {
                modelPath = picked;
                Core.reader_model(reader, picked);
                Poll();
            }
        }
        if (path.Length == 0 && initialPdfPath != null && File.Exists(initialPdfPath))
            Open(initialPdfPath);
    }

    private void Shortcut(VirtualKey key, Action action)
    {
        var shortcut = new KeyboardAccelerator { Key = key, Modifiers = VirtualKeyModifiers.Control };
        shortcut.Invoked += (_, e) => { e.Handled = true; action(); };
        Root.KeyboardAccelerators.Add(shortcut);
    }

    private void RootPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Space && FocusManager.GetFocusedElement(Root.XamlRoot) is not TextBox)
            spaceHeld = true;
        if (e.Key == VirtualKey.F6)
        {
            bool shift = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Shift).HasFlag(Windows.UI.Core.CoreVirtualKeyStates.Down);
            CyclePaneFocus(shift);
            e.Handled = true;
        }
    }

    private void RootPreviewKeyUp(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Space) spaceHeld = false;
    }

    private void CyclePaneFocus(bool backwards)
    {
        Control rightTarget = WelcomePane.Visibility == Visibility.Visible ? WelcomeLicense : Translation;
        Control[] targets = [PaperScroll, rightTarget, OpenButton];
        var focused = FocusManager.GetFocusedElement(Root.XamlRoot) as DependencyObject;
        int index = 2;
        if (focused != null && IsDescendantOf(focused, PaperScroll)) index = 0;
        else if (focused != null && (IsDescendantOf(focused, Translation) || IsDescendantOf(focused, WelcomePane))) index = 1;
        targets[(index + (backwards ? 2 : 1)) % 3].Focus(FocusState.Keyboard);
    }

    private static bool IsDescendantOf(DependencyObject? node, DependencyObject ancestor)
    {
        while (node != null)
        {
            if (ReferenceEquals(node, ancestor)) return true;
            node = VisualTreeHelper.GetParent(node);
        }
        return false;
    }

    private void RootDragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
            e.AcceptedOperation = DataPackageOperation.Copy;
    }

    private async void RootDrop(object sender, DragEventArgs e)
    {
        if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
        var items = await e.DataView.GetStorageItemsAsync();
        foreach (var item in items)
        {
            if (item is StorageFile file && file.Path.EndsWith(".pdf", StringComparison.OrdinalIgnoreCase))
            {
                Open(file.Path);
                return;
            }
        }
    }

    public void Open(string filename, string password = "")
    {
        if (reader == IntPtr.Zero) return;
        SaveCurrentPosition();
        if (password.Length == 0)
        {
            rotation = 0;
            Core.reader_rotation(reader, 0);
            SetZoom(ZoomMode.Page);
            SearchBar.Visibility = Visibility.Collapsed;
            Query.Text = "";
            currentSearchRects = Array.Empty<Core.Rect>();
            searchHitId = 0;
        }
        path = filename;
        Title = Path.GetFileName(path) + " — " + Product;
        CloseItem.IsEnabled = true;
        Core.reader_open(reader, path, password);
        ocrLanguageChoice = "";
        currentOcrLanguage = "";
        currentOcrCandidates = Array.Empty<string>();
        ocrScriptDetected = false;
        ocrPendingLanguage = false;
        OcrSwitch.IsOn = false;
        cpuTimer.Start();
        Poll();
    }

    private void OcrChanged(object sender, RoutedEventArgs e)
    {
        if (count == 0 || reader == IntPtr.Zero) return;
        Core.reader_image_reading(reader, OcrSwitch.IsOn ? 1u : 0u);
        Poll();
    }

    private void TranslationHeaderResized(object sender, SizeChangedEventArgs args) => LayoutOcrHeader();

    private void LayoutOcrHeader()
    {
        double controlsWidth = OcrLanguageGroup.DesiredSize.Width + OcrSwitch.DesiredSize.Width;
        bool stacked = OcrLanguageGroup.Visibility == Visibility.Visible && controlsWidth > TranslationHeader.ActualWidth;
        Grid.SetColumn(OcrSwitch, stacked ? 0 : 2);
        Grid.SetColumnSpan(OcrSwitch, stacked ? 3 : 1);
        Grid.SetRow(OcrSwitch, stacked ? 1 : 0);
    }

    private static readonly Dictionary<string, string> OcrLanguages = LoadOcrLanguages();

    private static Dictionary<string, string> LoadOcrLanguages()
    {
        using var stream = typeof(ViewerWindow).Assembly.GetManifestResourceStream("OcrLanguages")!;
        using var reader = new StreamReader(stream);
        var languages = new Dictionary<string, string>();
        while (reader.ReadLine() is string line)
        {
            if (line.Length == 0 || line.StartsWith('#')) continue;
            var fields = line.Split('\t');
            languages.Add(fields[0], fields[2]);
        }
        return languages;
    }

    private void OpenOcrLanguageMenu(object sender, object args)
    {
        OcrLanguageMenu.Items.Clear();
        OcrLanguageMenu.Items.Add(new MenuFlyoutItem { Text = "別の言語で読み直す", IsEnabled = false });

        var shownTop = new HashSet<string>(StringComparer.Ordinal);
        foreach (var tag in currentOcrCandidates)
        {
            if (!OcrLanguages.TryGetValue(tag, out var label)) continue;
            if (!shownTop.Add(tag)) continue;
            var item = new MenuFlyoutItem { Text = label, IsEnabled = tag != ocrLanguageChoice };
            AutomationProperties.SetAutomationId(item, "OcrLanguage-" + tag);
            item.Click += (_, _) => SelectOcrLanguage(tag);
            OcrLanguageMenu.Items.Add(item);
        }

        if (shownTop.Count > 0)
        {
            OcrLanguageMenu.Items.Add(new MenuFlyoutSeparator());
            var more = new MenuFlyoutSubItem { Text = "その他の言語" };
            foreach (var (tag, label) in OcrLanguages)
            {
                if (shownTop.Contains(tag) || tag == currentOcrLanguage || tag == ocrLanguageChoice) continue;
                var item = new MenuFlyoutItem { Text = label };
                AutomationProperties.SetAutomationId(item, "OcrLanguage-" + tag);
                item.Click += (_, _) => SelectOcrLanguage(tag);
                more.Items.Add(item);
            }
            OcrLanguageMenu.Items.Add(more);
        }
        else
        {
            foreach (var (tag, label) in OcrLanguages)
            {
                var item = new MenuFlyoutItem { Text = label, IsEnabled = tag != ocrLanguageChoice };
                AutomationProperties.SetAutomationId(item, "OcrLanguage-" + tag);
                item.Click += (_, _) => SelectOcrLanguage(tag);
                OcrLanguageMenu.Items.Add(item);
            }
        }

        if (ocrLanguageChoice.Length != 0)
        {
            OcrLanguageMenu.Items.Add(new MenuFlyoutSeparator());
            var automatic = new MenuFlyoutItem { Text = "自動判別に戻す" };
            AutomationProperties.SetAutomationId(automatic, "OcrLanguageDefault");
            automatic.Click += (_, _) => SelectOcrLanguage("");
            OcrLanguageMenu.Items.Add(automatic);
        }
    }

    private void SelectOcrLanguage(string tag)
    {
        if (!OcrSwitch.IsOn || count == 0 || reader == IntPtr.Zero) return;
        ocrLanguageChoice = tag;
        Core.reader_ocr_language(reader, tag);
        Poll();
    }

    private void Pick(object sender, RoutedEventArgs e)
    {
        var filename = FilePicker.Open(WindowNative.GetWindowHandle(this), "PDF (*.pdf)\0*.pdf\0\0");
        if (filename != null) Open(filename);
    }

    private void RememberDocument()
    {
        recent.RemoveAll(entry => string.Equals(entry, path, StringComparison.OrdinalIgnoreCase));
        recent.Insert(0, path);
        if (recent.Count > 20) recent.RemoveAt(20);
        Recent.Items.Clear();
        foreach (var entry in recent)
        {
            var item = new MenuFlyoutItem { Text = Path.GetFileName(entry) };
            ToolTipService.SetToolTip(item, entry);
            item.Click += (_, _) => Open(entry);
            Recent.Items.Add(item);
        }
        Recent.IsEnabled = true;
    }

    private void CloseDocument(object sender, RoutedEventArgs e) => CloseCurrentDocument();
    private void CloseCurrentDocument()
    {
        if (path.Length == 0 || reader == IntPtr.Zero) return;
        SaveCurrentPosition();
        Core.reader_close(reader);
        path = "";
        Title = Product;
        CloseItem.IsEnabled = false;
        SearchBar.Visibility = Visibility.Collapsed;
        Query.Text = "";
        currentSearchRects = Array.Empty<Core.Rect>();
        searchHitId = 0;
        pendingTile = false;
        ClearPdfSelection();
        cpuTimer.Stop();
        CpuStatus.Text = "";
        lastIdle = lastTotal = 0;
        Poll();
    }

    private void Quit(object sender, RoutedEventArgs e) => Close();

    private void Navigate(uint target)
    {
        if (target < 1 || target > count || target == page) return;
        SaveCurrentPosition();
        Core.reader_page(reader, target);
        Poll();
    }
    private void Prev(object sender, RoutedEventArgs e) => Navigate(page - 1);
    private void Forward(object sender, RoutedEventArgs e) => Navigate(page + 1);

    private void FocusPage(object sender, RoutedEventArgs e)
    {
        if (count == 0) return;
        PageNumber.Focus(FocusState.Keyboard);
        PageNumber.SelectAll();
    }

    private void PageEntered(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Enter) return;
        e.Handled = true;
        if (uint.TryParse(PageNumber.Text, out var target)) Navigate(target);
        PageNumber.Text = page.ToString(CultureInfo.CurrentCulture);
    }

    private void ShowFind(object sender, RoutedEventArgs e) => ShowSearch();
    private void ShowSearch()
    {
        if (count == 0) return;
        SearchBar.Visibility = Visibility.Visible;
        Query.Focus(FocusState.Keyboard);
        Query.SelectAll();
    }

    private void HideFind(object sender, RoutedEventArgs e)
    {
        SearchBar.Visibility = Visibility.Collapsed;
        Core.reader_cancel_find(reader);
        currentSearchRects = Array.Empty<Core.Rect>();
        RedrawHighlights();
        Refresh();
        if (count != 0) PaperScroll.Focus(FocusState.Programmatic);
    }

    private void FindNext(object sender, RoutedEventArgs e) => Search(false);
    private void FindPrevious(object sender, RoutedEventArgs e) => Search(true);
    private void Search(bool backwards)
    {
        if (count == 0) return;
        if (string.IsNullOrWhiteSpace(Query.Text)) { ShowSearch(); return; }
        SaveCurrentPosition();
        Core.reader_find_matching(reader, Query.Text, backwards ? 1u : 0u, CaseSensitive.IsChecked == true ? 1u : 0u);
        Poll();
    }

    private void SearchEntered(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Escape) { HideFind(sender, e); e.Handled = true; }
        if (e.Key == VirtualKey.Enter && Query.FocusState != FocusState.Unfocused) { Search(false); e.Handled = true; }
    }

    private void CopySelection(object sender, RoutedEventArgs e)
    {
        var focused = FocusManager.GetFocusedElement(Root.XamlRoot) as DependencyObject;
        if (focused != null && IsDescendantOf(focused, PaperScroll))
        {
            CopyPdfSelection(sender, e);
            return;
        }
        if (Translation.SelectedText.Length > 0)
            CopyText(Translation.SelectedText);
        else if (HasNonEmptyPdfSelection())
            CopyPdfSelection(sender, e);
    }

    private void SelectAll(object sender, RoutedEventArgs e)
    {
        var focused = FocusManager.GetFocusedElement(Root.XamlRoot) as DependencyObject;
        if (focused != null && IsDescendantOf(focused, PaperScroll))
        {
            SelectAllPdf(sender, e);
            return;
        }
        if (count == 0) return;
        Translation.Focus(FocusState.Programmatic);
        Translation.SelectAll();
    }

    private void CopySource(object sender, RoutedEventArgs e) => CopyText(currentSource);

    private static void CopyText(string text)
    {
        if (text.Length == 0) return;
        var data = new DataPackage();
        data.SetText(text);
        Clipboard.SetContent(data);
    }

    private void SetTranslationOptions(object sender, RoutedEventArgs e)
    {
        Core.reader_translation_options(reader, AutoTranslate.IsChecked ? 1u : 0u, EasyStyle.IsChecked ? 1u : 0u);
        Poll();
    }

    private void PickModel(object sender, RoutedEventArgs e) => SelectModel();
    private async void SelectModel()
    {
        if (reader == IntPtr.Zero) return;
        var panel = new StackPanel { Spacing = 10, MinWidth = 480 };
        panel.Children.Add(new TextBlock
        {
            Text = "起動時はアプリと同じフォルダーの同梱GGUFを自動で読み込みます。\nここでは別のPLaMo 3 Translate 0.8B GGUFを選択できます。利用条件は同梱のPLaMoライセンスで確認してください。",
            TextWrapping = TextWrapping.Wrap
        });
        var row = new Grid { ColumnDefinitions = { new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) }, new ColumnDefinition { Width = GridLength.Auto } }, ColumnSpacing = 8 };
        var pathBox = new TextBox { Text = modelPath, PlaceholderText = "GGUFファイルのパス" };
        AutomationProperties.SetName(pathBox, "GGUFファイル");
        var browse = new Button { Content = "ファイルを選択…" };
        browse.Click += (_, _) =>
        {
            var picked = FilePicker.Open(WindowNative.GetWindowHandle(this), "GGUF (*.gguf)\0*.gguf\0すべてのファイル (*.*)\0*.*\0\0", "GGUFを選択");
            if (picked != null) pathBox.Text = picked;
        };
        Grid.SetColumn(pathBox, 0);
        Grid.SetColumn(browse, 1);
        row.Children.Add(pathBox);
        row.Children.Add(browse);
        panel.Children.Add(row);

        var terms = new HyperlinkButton { Content = "ライセンス・利用条件" };
        panel.Children.Add(terms);

        bool openLicensesAfter = false;
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot,
            Title = "モデル設定",
            Content = panel,
            PrimaryButtonText = "適用",
            CloseButtonText = "キャンセル",
            DefaultButton = ContentDialogButton.Primary
        };
        terms.Click += (_, _) => { openLicensesAfter = true; dialog.Hide(); };
        var result = await dialog.ShowAsync();
        if (openLicensesAfter)
        {
            ShowLicenses(this, new RoutedEventArgs());
            return;
        }
        if (result != ContentDialogResult.Primary || string.IsNullOrWhiteSpace(pathBox.Text)) return;
        modelPath = pathBox.Text.Trim();
        Core.reader_model(reader, modelPath);
        Poll();
    }

    private async void ChangeTextSize(object sender, RoutedEventArgs e)
    {
        var input = new NumberBox { Header = "ポイント", Value = Translation.FontSize * 0.75,
            Minimum = 4, Maximum = 200, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline };
        var dialog = new ContentDialog { XamlRoot = Root.XamlRoot, Title = "訳文の文字サイズ", Content = input,
            PrimaryButtonText = "適用", CloseButtonText = "キャンセル", DefaultButton = ContentDialogButton.Primary };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary || !double.IsFinite(input.Value)) return;
        var points = Math.Clamp(input.Value, 4, 200);
        Translation.FontSize = points / 0.75;
    }

    private void ShowHelp(object sender, RoutedEventArgs e) => _ = ShowInfo("操作方法",
        "PDFの原文と日本語訳を並べて読む、閲覧専用のオフラインPDFビューアーです。\n" +
        "原文・訳文の本文は読み取り専用で、必要な箇所を選択してコピーできます。\n\n" +
        "・Ctrl+O: PDFを開く（ウィンドウへのドラッグ＆ドロップにも対応）\n" +
        "・Ctrl+G: ページ番号へ移動 / Ctrl+[・Ctrl+]: 前・次のページ\n" +
        "・Ctrl+F: PDF内を検索（同一ページ内の複数一致も順に強調・スクロール）\n" +
        "・Ctrl+C / Ctrl+A: 原文または訳文の選択コピー・全選択（原文はドラッグ選択・右クリック対応）\n" +
        "・Ctrl+, : モデル設定（対応するPLaMo 3 Translate 0.8B GGUFを選択可能）\n" +
        "・F6 / Shift+F6: 原文・訳文・ツールバーのフォーカス巡回\n" +
        "・Ctrl+ホイール: 拡大・縮小 / Shift+ホイール: 横スクロール / Space+ドラッグまたは中ボタン: ドラッグ移動\n\n" +
        "右ペイン上部の「画像から読み取り (OCR)」をオンにすると、53言語対応の同梱OCRで読み取ります。自動翻訳をオフにすると右ペインで読み取り結果を確認できます。\n" +
        "原文・訳文・設定・読書位置・診断情報はこの起動中だけメモリ内に保持し、終了時に破棄します。");

    private void ShowAbout(object sender, RoutedEventArgs e) => _ = ShowInfo("このアプリについて",
        Product + " 0.4.1\nPDFと日本語訳を並べて読むオフラインビューアー\nBuilt with PLaMo\n" +
        "アプリの新規コード: MIT License\n第三者ライブラリ・フォント・モデルの条件は「ライセンス」を参照");

    private void ShowDiagnostics(object sender, RoutedEventArgs e)
    {
        string text = reader != IntPtr.Zero
            ? Core.GetDiagnostics(reader, "Windows x64 / WinUI 3")
            : Product + " 0.4.1\nWindows x64 / WinUI 3";
        _ = ShowInfo("診断情報をコピー", text, true);
    }

    private string ReadBundledText(string filename, string fallback)
    {
        var file = Path.Combine(AppContext.BaseDirectory, filename);
        try { return File.ReadAllText(file); }
        catch (IOException) { return fallback; }
        catch (UnauthorizedAccessException) { return $"{filename} を読み取れません。"; }
    }

    private void OpenModelLicense(object sender, RoutedEventArgs e) =>
        _ = ShowInfo("PLaMoコミュニティライセンス契約",
            ReadBundledText("PLaMo-Community-ja.txt",
                "ライセンスファイルを開けません。アプリと同じフォルダーに PLaMo-Community-ja.txt を置いてください。"));

    private void ShowLicenses(object sender, RoutedEventArgs e) =>
        _ = ShowInfo("ライセンス",
            ReadBundledText("LICENSE", "LICENSE は配布 ZIP に同梱しています。") + "\n\n" +
            ReadBundledText("PLaMo-Community-ja.txt", "PLaMo-Community-ja.txt は配布 ZIP に同梱しています。"));

    private async Task ShowInfo(string title, string text, bool offerCopy = false)
    {
        var body = new TextBox { Text = text, IsReadOnly = true, TextWrapping = TextWrapping.Wrap, AcceptsReturn = true, MaxHeight = 420 };
        var dialog = new ContentDialog { XamlRoot = Root.XamlRoot, Title = title, Content = body, CloseButtonText = "閉じる" };
        if (offerCopy) dialog.PrimaryButtonText = "コピー";
        if (await dialog.ShowAsync() == ContentDialogResult.Primary) CopyText(text);
    }

    private async void AskPassword()
    {
        if (passwordDialogOpen) return;
        passwordDialogOpen = true;
        var input = new PasswordBox { Header = "PDFのパスワード" };
        var dialog = new ContentDialog { XamlRoot = Root.XamlRoot, Title = Path.GetFileName(path),
            Content = input, PrimaryButtonText = "開く", CloseButtonText = "キャンセル", DefaultButton = ContentDialogButton.Primary };
        var file = path;
        var answer = await dialog.ShowAsync();
        passwordDialogOpen = false;
        if (reader != IntPtr.Zero && path == file)
        {
            if (answer == ContentDialogResult.Primary) Open(file, input.Password);
            else CloseCurrentDocument();
        }
        input.Password = "";
    }

    private void Poll()
    {
        timer.Start();
        Refresh();
    }

    private static ScrollViewer? TextScroller(DependencyObject element)
    {
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(element); i++)
        {
            var child = VisualTreeHelper.GetChild(element, i);
            var scroll = child as ScrollViewer ?? TextScroller(child);
            if (scroll != null) return scroll;
        }
        return null;
    }

    private static void ShowBody(TextBox box, ref string displayed, string value)
    {
        if (value == displayed) return;
        bool appending = displayed.Length > 0 && value.StartsWith(displayed, StringComparison.Ordinal);
        int start = appending ? box.SelectionStart : 0;
        int length = appending ? box.SelectionLength : 0;
        var scroll = TextScroller(box);
        double offset = appending ? scroll?.VerticalOffset ?? 0 : 0;
        box.Text = value;
        if (box.SelectionStart != start || box.SelectionLength != length) box.Select(start, length);
        scroll?.ChangeView(null, offset, null, true);
        displayed = value;
    }

    private void Refresh()
    {
        var snapshot = Core.reader_poll(reader, revision, imageId, tileId, out var view);
        if (snapshot == IntPtr.Zero) return;
        try
        {
            revision = view.Revision;
            bool newSearchHit = searchHitId != view.SearchHitId;
            if (newSearchHit)
            {
                searchHitId = view.SearchHitId;
                currentSearchRects = view.SearchRects.Copy();
                if (currentSearchRects.Length > 0) skipNextPositionRestore = true;
            }
            else if (view.SearchRects.Copy().Length == 0 && currentSearchRects.Length > 0)
            {
                currentSearchRects = Array.Empty<Core.Rect>();
                RedrawHighlights();
            }

            if (imageId != view.ImageId)
            {
                imageId = view.ImageId;
                SetPaper(view, view.Count > 0);
            }
            if (tileId != view.TileId)
            {
                tileId = view.TileId;
                SetTile(view);
            }
            if (newSearchHit)
            {
                RedrawHighlights();
                if (currentSearchRects.Length > 0) ScrollToSearchHit();
            }

            if (count == 0 && view.Count > 0) RememberDocument();
            if (page != view.Page) PageNumber.Text = view.Page == 0 ? "" : view.Page.ToString(CultureInfo.CurrentCulture);
            page = view.Page;
            count = view.Count;

            WelcomePane.Visibility = count == 0 ? Visibility.Visible : Visibility.Collapsed;
            Translation.Visibility = count > 0 ? Visibility.Visible : Visibility.Collapsed;

            OcrSwitch.Visibility = count > 0 ? Visibility.Visible : Visibility.Collapsed;
            if (count == 0) OcrSwitch.IsOn = false;

            currentOcrLanguage = view.OcrLanguage.Text();
            var candidatesText = view.OcrCandidates.Text();
            currentOcrCandidates = candidatesText.Length == 0
                ? Array.Empty<string>()
                : candidatesText.Split(',', StringSplitOptions.RemoveEmptyEntries);
            ocrScriptDetected = view.OcrScriptDetected;
            ocrPendingLanguage = view.OcrPendingLanguage;

            bool identified = OcrLanguages.TryGetValue(currentOcrLanguage, out string? languageName);
            bool showLangButton = count > 0 && OcrSwitch.IsOn && (identified || ocrPendingLanguage || ocrScriptDetected || ocrLanguageChoice.Length > 0);
            OcrLanguageGroup.Visibility = showLangButton ? Visibility.Visible : Visibility.Collapsed;
            OcrLanguageLabel.Text = languageName ?? "言語を選択";
            OcrLanguageSuffix.Visibility = identified && !ocrPendingLanguage ? Visibility.Visible : Visibility.Collapsed;
            LayoutOcrHeader();

            UpdatePageCount();
            Previous.IsEnabled = PreviousItem.IsEnabled = page > 1;
            Next.IsEnabled = NextItem.IsEnabled = page < count;
            PageNumber.IsEnabled = PageItem.IsEnabled = FindItem.IsEnabled = FindNextItem.IsEnabled = FindPreviousItem.IsEnabled = count > 0;

            currentSource = view.Source.Text();
            string translationText = view.Translation.Text();
            string message = view.Message.Text();

            // When OCR is enabled and translation is paused or language detection failed,
            // display the OCR reading result or selection prompt in the right pane (v0.3.0 parity).
            string bodyText = translationText;
            if (view.OcrEnabled && translationText.Length == 0)
            {
                if (view.Phase == Phase.ReadingImage)
                    bodyText = "ページ画像を読み取っています…";
                else if (ocrPendingLanguage)
                    bodyText = message.Length > 0 ? message : "言語の自動判定に失敗。言語を選択すれば翻訳できる可能性があります。";
                else if (view.Phase == Phase.Paused && currentSource.Length > 0)
                    bodyText = currentSource;
            }
            ShowBody(Translation, ref currentTranslation, bodyText);
            CopySourceItem.IsEnabled = currentSource.Length != 0;

            Status.Text = message.Length > 0 ? message : view.Phase switch
            {
                Phase.Idle => "PDFを開いてください。",
                Phase.Loading => "ページを読み込み中…",
                Phase.ReadingImage => "OCRで本文を読み取り中…",
                Phase.Empty => "このページには読み取れる本文がありません。",
                Phase.Password => "パスワードが必要です。",
                _ => ""
            };
            var status = view.Phase switch
            {
                Phase.ReadingImage when view.OcrEnabled => "読み取り中",
                Phase.Translating => "翻訳中",
                Phase.Ready => "完了",
                Phase.Paused when ocrPendingLanguage => "読み取り終了",
                Phase.Paused when view.OcrEnabled && currentSource.Length > 0 => "読み取り結果",
                Phase.Paused => "自動翻訳オフ",
                Phase.Error when count != 0 => "翻訳エラー",
                _ => ""
            };
            if (message == "検索中…") status = TranslationStatus.Text;
            TranslationStatus.Text = status;
            TranslationHeading.Text = status.Length == 0 ? "訳文" : "訳文 — " + status;
            if (view.Phase is not (Phase.Loading or Phase.ReadingImage or Phase.Translating) && !tileTimer.IsEnabled && !pendingTile)
                timer.Stop();
            if (view.Phase == Phase.Password) AskPassword();
        }
        finally { Core.reader_snapshot_free(snapshot); }
    }

    [DllImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetSystemTimes(out ulong idle, out ulong kernel, out ulong user);

    private void UpdateCpuUse()
    {
        if (!GetSystemTimes(out var idle, out var kernel, out var user)) return;
        var total = kernel + user;
        if (lastTotal != 0 && total > lastTotal && idle >= lastIdle)
        {
            var usage = 1 - (double)(idle - lastIdle) / (total - lastTotal);
            CpuStatus.Text = $"CPU {Math.Clamp(usage, 0, 1):P0}";
        }
        lastIdle = idle;
        lastTotal = total;
    }
}

internal static class FilePicker
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct OpenFileName
    {
        public int size;
        public IntPtr owner, instance;
        public string filter;
        public IntPtr customFilter;
        public int maxCustomFilter, filterIndex;
        public IntPtr file;
        public int maxFile;
        public IntPtr fileTitle;
        public int maxFileTitle;
        public IntPtr initialDir, title;
        public int flags;
        public short fileOffset, fileExtension;
        public IntPtr defaultExt, customData, hook, template, reserved;
        public int reservedValue, flagsEx;
    }
    [DllImport("comdlg32.dll", CharSet = CharSet.Unicode)]
    private static extern bool GetOpenFileNameW(ref OpenFileName data);
    public static string? Open(IntPtr owner, string filter, string? title = null)
    {
        const int capacity = 32768;
        IntPtr buffer = Marshal.AllocHGlobal(capacity * 2);
        IntPtr titlePtr = title != null ? Marshal.StringToHGlobalUni(title) : IntPtr.Zero;
        try
        {
            Marshal.WriteInt16(buffer, 0);
            var data = new OpenFileName { size = Marshal.SizeOf<OpenFileName>(), owner = owner,
                filter = filter, file = buffer, maxFile = capacity, title = titlePtr,
                flags = 0x02000000 | 0x00001000 | 0x00000800 | 0x00000008 | 0x00080000 }; // no recent documents, existing file/path, keep cwd, Explorer
            return GetOpenFileNameW(ref data) ? Marshal.PtrToStringUni(buffer) : null;
        }
        finally
        {
            if (titlePtr != IntPtr.Zero) Marshal.FreeHGlobal(titlePtr);
            Marshal.FreeHGlobal(buffer);
        }
    }
}
