using System;
using System.Globalization;
using System.IO;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;
using Windows.System;
using Windows.UI;

namespace OfflinePdf;

public sealed partial class ViewerWindow
{
    private enum ZoomMode { Page, Width, Manual }
    private static readonly double[] ZoomSteps = [0.05, 0.10, 0.125, 0.25, 0.33, 0.5, 0.67, 0.75, 1, 1.25, 1.5, 2, 3, 4, 6, 8, 12, 16];
    private ZoomMode zoomMode = ZoomMode.Page;
    private double paperWidth, paperHeight, pageWidthPt, pageHeightPt, manualScale = 1, actualScale = 1;
    private int rotation;

    private readonly DispatcherTimer tileTimer = new() { Interval = TimeSpan.FromMilliseconds(90) };
    private ulong tileId, searchHitId;
    private bool pendingTile;
    private Core.Rect tileRect;
    private Core.Rect[] currentSearchRects = Array.Empty<Core.Rect>();

    private bool hasPdfSelection, isSelecting, isPanning, spaceHeld;
    private nuint selectionStart, selectionEnd;
    private Point panStart;
    private double panScrollX, panScrollY;
    private bool skipNextPositionRestore;

    private double DipPerPt => actualScale * (96.0 / 72.0);

    private void InitPaperInteractions()
    {
        tileTimer.Tick += (_, _) =>
        {
            tileTimer.Stop();
            RequestHighResTile();
        };
    }

    private void SetPaper(Core.View view, bool restorePosition)
    {
        pageWidthPt = view.PageWidth;
        pageHeightPt = view.PageHeight;
        paperWidth = pageWidthPt * (96.0 / 72.0);
        paperHeight = pageHeightPt * (96.0 / 72.0);
        tileId = 0;
        pendingTile = false;
        PaperTile.Source = null;
        PaperTile.Visibility = Visibility.Collapsed;
        ClearPdfSelection();
        var bytes = view.Png.Copy();
        if (bytes.Length == 0)
        {
            Paper.Source = null;
            PaperCanvas.Visibility = Visibility.Collapsed;
            PaperPlaceholder.Visibility = Visibility.Visible;
        }
        else
        {
            using var memory = new MemoryStream(bytes);
            using var stream = memory.AsRandomAccessStream();
            var bitmap = new BitmapImage();
            bitmap.SetSource(stream);
            Paper.Source = bitmap;
            PaperCanvas.Visibility = Visibility.Visible;
            PaperPlaceholder.Visibility = Visibility.Collapsed;
        }
        UpdateZoomControls();
        UpdatePaperSize();
        if (restorePosition && !skipNextPositionRestore)
        {
            uint targetPage = view.Page;
            DispatcherQueue.TryEnqueue(() => RestorePdfScroll(targetPage));
        }
        else if (!skipNextPositionRestore)
        {
            DispatcherQueue.TryEnqueue(() => PaperScroll.ChangeView(0, 0, null, true));
        }
        skipNextPositionRestore = false;
    }

    private void SetTile(Core.View view)
    {
        pendingTile = false;
        var bytes = view.TilePng.Copy();
        if (bytes.Length == 0 || paperWidth <= 0 || paperHeight <= 0)
        {
            PaperTile.Source = null;
            PaperTile.Visibility = Visibility.Collapsed;
            return;
        }
        tileRect = view.TileRect;
        using var memory = new MemoryStream(bytes);
        using var stream = memory.AsRandomAccessStream();
        var bitmap = new BitmapImage();
        bitmap.SetSource(stream);
        PaperTile.Source = bitmap;
        PositionTile();
        PaperTile.Visibility = Visibility.Visible;
    }

    private void PositionTile()
    {
        if (PaperTile.Source is null || tileRect.Width <= 0 || tileRect.Height <= 0) return;
        double scale = DipPerPt;
        Canvas.SetLeft(PaperTile, tileRect.X * scale);
        Canvas.SetTop(PaperTile, tileRect.Y * scale);
        PaperTile.Width = tileRect.Width * scale;
        PaperTile.Height = tileRect.Height * scale;
    }

    private void ScheduleHighResTile()
    {
        if (paperWidth <= 0 || paperHeight <= 0 || count == 0 || reader == IntPtr.Zero) return;
        tileTimer.Stop();
        tileTimer.Start();
    }

    private void RequestHighResTile()
    {
        if (paperWidth <= 0 || paperHeight <= 0 || count == 0 || reader == IntPtr.Zero) return;
        double dpiScale = Root.XamlRoot?.RasterizationScale ?? 1.0;
        double rasterScale = actualScale * (96.0 / 72.0) * dpiScale;
        double baseScale = Math.Min(2048.0 / Math.Max(pageWidthPt, pageHeightPt), 3.0);
        if (rasterScale <= baseScale * 1.12)
        {
            PaperTile.Visibility = Visibility.Collapsed;
            return;
        }
        try
        {
            var transform = PaperScroll.TransformToVisual(PaperHost);
            var c0 = transform.TransformPoint(new Point(0, 0));
            var c1 = transform.TransformPoint(new Point(PaperScroll.ViewportWidth, 0));
            var c2 = transform.TransformPoint(new Point(0, PaperScroll.ViewportHeight));
            var c3 = transform.TransformPoint(new Point(PaperScroll.ViewportWidth, PaperScroll.ViewportHeight));
            double dipPerPt = DipPerPt;
            if (dipPerPt <= 0) return;
            double minX = Math.Min(Math.Min(c0.X, c1.X), Math.Min(c2.X, c3.X)) / dipPerPt;
            double maxX = Math.Max(Math.Max(c0.X, c1.X), Math.Max(c2.X, c3.X)) / dipPerPt;
            double minY = Math.Min(Math.Min(c0.Y, c1.Y), Math.Min(c2.Y, c3.Y)) / dipPerPt;
            double maxY = Math.Max(Math.Max(c0.Y, c1.Y), Math.Max(c2.Y, c3.Y)) / dipPerPt;
            double padX = (maxX - minX) * 0.15;
            double padY = (maxY - minY) * 0.15;
            double x0 = Math.Clamp(minX - padX, 0, pageWidthPt);
            double y0 = Math.Clamp(minY - padY, 0, pageHeightPt);
            double x1 = Math.Clamp(maxX + padX, x0, pageWidthPt);
            double y1 = Math.Clamp(maxY + padY, y0, pageHeightPt);
            if (x1 - x0 < 1 || y1 - y0 < 1) return;
            pendingTile = true;
            Core.reader_request_tile(reader, rasterScale, x0, y0, x1 - x0, y1 - y0);
            Poll();
        }
        catch { }
    }

    private void UpdateZoomControls()
    {
        bool available = paperWidth > 0 && paperHeight > 0;
        ZoomPercent.IsEnabled = ZoomPreset.IsEnabled = FitWidthItem.IsEnabled = FitPageItem.IsEnabled
            = RotateLeftItem.IsEnabled = RotateRightItem.IsEnabled = available;
        Smaller.IsEnabled = available && actualScale > ZoomSteps[0] + 0.001;
        Larger.IsEnabled = available && actualScale < ZoomSteps[^1] - 0.001;
        if (!available) ZoomPercent.Text = "";
    }

    private void PaperViewportChanged(object sender, SizeChangedEventArgs e) => UpdatePaperSize();

    private void PaperScrollViewChanged(object sender, ScrollViewerViewChangedEventArgs e)
    {
        if (!e.IsIntermediate)
        {
            ScheduleHighResTile();
            SaveCurrentPosition();
        }
    }

    private void HeaderResized(object sender, SizeChangedEventArgs e) => UpdatePageCount();

    private void UpdatePageCount()
    {
        if (ZoomPreset is null || PageCount is null) return;
        bool roomy = OriginalHeader.ActualWidth >= 470;
        PageCount.Text = count == 0 ? "" : roomy ? $"/ {count} ページ" : $"/ {count}";
        ZoomPreset.Width = roomy ? 128 : 88;
    }

    private void UpdatePaperSize()
    {
        if (paperWidth <= 0 || paperHeight <= 0)
        {
            PaperCanvas.Width = PaperCanvas.Height = 0;
            PaperHost.Width = PaperHost.Height = 0;
            HighlightLayer.Children.Clear();
            return;
        }
        bool sideways = rotation % 180 != 0;
        double width = sideways ? paperHeight : paperWidth;
        double height = sideways ? paperWidth : paperHeight;
        // Canvas has an 8 DIP margin. Leave an extra DIP for layout rounding.
        double fitWidth = Math.Max(1, PaperScroll.ActualWidth - 17) / width;
        double fitHeight = Math.Max(1, PaperScroll.ActualHeight - 17) / height;
        actualScale = zoomMode switch
        {
            ZoomMode.Page => Math.Min(fitWidth, fitHeight),
            ZoomMode.Width => fitWidth,
            _ => manualScale
        };
        PaperCanvas.Width = width * actualScale;
        PaperCanvas.Height = height * actualScale;
        double hostW = paperWidth * actualScale;
        double hostH = paperHeight * actualScale;
        PaperHost.Width = hostW;
        PaperHost.Height = hostH;
        Paper.Width = hostW;
        Paper.Height = hostH;
        HighlightLayer.Width = hostW;
        HighlightLayer.Height = hostH;
        Canvas.SetLeft(PaperHost, (PaperCanvas.Width - hostW) / 2);
        Canvas.SetTop(PaperHost, (PaperCanvas.Height - hostH) / 2);
        PaperAngle.Angle = rotation;
        PositionTile();
        RedrawHighlights();
        UpdateZoomControls();
        if (ZoomPercent.FocusState == FocusState.Unfocused) ShowZoomPercent();
        ScheduleHighResTile();
    }

    private void ShowZoomPercent()
    {
        ZoomPercent.Text = ZoomPercent.IsEnabled ? $"{actualScale * 100:0.#}%" : "";
    }

    private void SetZoom(ZoomMode mode, double scale = 1)
    {
        zoomMode = mode;
        if (mode == ZoomMode.Manual) manualScale = Math.Clamp(scale, ZoomSteps[0], ZoomSteps[^1]);
        if (ZoomPreset.SelectedIndex != (int)mode) ZoomPreset.SelectedIndex = (int)mode;
        UpdatePaperSize();
        if (ZoomPercent.IsEnabled) ShowZoomPercent();
    }

    private void ZoomPresetChanged(object sender, SelectionChangedEventArgs e)
    {
        if (ZoomPreset is null || ZoomPreset.SelectedIndex < 0) return;
        var selected = (ZoomMode)ZoomPreset.SelectedIndex;
        if (selected != zoomMode) SetZoom(selected, actualScale);
    }

    private void ZoomEntered(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.Enter) return;
        e.Handled = true;
        var entry = ZoomPercent.Text.Trim().TrimEnd('%', '％');
        if ((double.TryParse(entry, NumberStyles.Float, CultureInfo.CurrentCulture, out var value)
             || double.TryParse(entry, NumberStyles.Float, CultureInfo.InvariantCulture, out value))
            && double.IsFinite(value) && value > 0)
            SetZoom(ZoomMode.Manual, value / 100);
        ShowZoomPercent();
        ZoomPercent.SelectAll();
    }

    private void ZoomLostFocus(object sender, RoutedEventArgs e) => ShowZoomPercent();
    private void ZoomOut(object sender, RoutedEventArgs e) => StepZoom(false);
    private void ZoomIn(object sender, RoutedEventArgs e) => StepZoom(true);
    private void StepZoom(bool enlarge)
    {
        if (!ZoomPercent.IsEnabled) return;
        int index = enlarge
            ? Array.FindIndex(ZoomSteps, scale => scale > actualScale + 0.001)
            : Array.FindLastIndex(ZoomSteps, scale => scale < actualScale - 0.001);
        if (index >= 0) SetZoom(ZoomMode.Manual, ZoomSteps[index]);
    }

    private void ZoomWheel(object sender, PointerRoutedEventArgs e)
    {
        int delta = e.GetCurrentPoint(PaperScroll).Properties.MouseWheelDelta;
        if (delta == 0) return;
        if ((e.KeyModifiers & VirtualKeyModifiers.Control) != 0)
        {
            e.Handled = true;
            StepZoom(delta > 0);
        }
        else if ((e.KeyModifiers & VirtualKeyModifiers.Shift) != 0)
        {
            e.Handled = true;
            double next = Math.Max(0, PaperScroll.HorizontalOffset - delta * 0.5);
            PaperScroll.ChangeView(next, null, null, true);
        }
    }

    private void FitWidth(object sender, RoutedEventArgs e) => SetZoom(ZoomMode.Width);
    private void FitPage(object sender, RoutedEventArgs e) => SetZoom(ZoomMode.Page);
    private void RotateLeft(object sender, RoutedEventArgs e) => RotatePaper(-90);
    private void RotateRight(object sender, RoutedEventArgs e) => RotatePaper(90);
    private void RotatePaper(int degrees)
    {
        rotation = (rotation + degrees + 360) % 360;
        if (reader != IntPtr.Zero)
        {
            Core.reader_rotation(reader, rotation);
            Poll();
        }
        UpdatePaperSize();
    }

    private void ResizePanes(object sender, DragDeltaEventArgs e)
    {
        double total = Panes.ActualWidth - Panes.ColumnDefinitions[1].ActualWidth;
        if (total <= 0) return;
        double minimum = Math.Min(320, total / 2);
        double left = Math.Clamp(Panes.ColumnDefinitions[0].ActualWidth + e.HorizontalChange, minimum, total - minimum);
        Panes.ColumnDefinitions[0].Width = new GridLength(left, GridUnitType.Star);
        Panes.ColumnDefinitions[2].Width = new GridLength(total - left, GridUnitType.Star);
    }

    private void EqualPanes(object sender, RoutedEventArgs e)
    {
        Panes.ColumnDefinitions[0].Width = new GridLength(1, GridUnitType.Star);
        Panes.ColumnDefinitions[2].Width = new GridLength(1, GridUnitType.Star);
    }

    private bool TryPointToPdf(PointerRoutedEventArgs e, out double pdfX, out double pdfY)
    {
        pdfX = pdfY = 0;
        double dipPerPt = DipPerPt;
        if (dipPerPt <= 0 || paperWidth <= 0 || paperHeight <= 0) return false;
        var pos = e.GetCurrentPoint(PaperHost).Position;
        pdfX = pos.X / dipPerPt;
        pdfY = pos.Y / dipPerPt;
        return true;
    }

    private void PaperPointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (count == 0 || reader == IntPtr.Zero) return;
        PaperScroll.Focus(FocusState.Pointer);
        var props = e.GetCurrentPoint(PaperScroll).Properties;
        if (props.IsMiddleButtonPressed || (props.IsLeftButtonPressed && spaceHeld))
        {
            isSelecting = false;
            isPanning = true;
            panStart = e.GetCurrentPoint(PaperScroll).Position;
            panScrollX = PaperScroll.HorizontalOffset;
            panScrollY = PaperScroll.VerticalOffset;
            PaperScroll.CapturePointer(e.Pointer);
            e.Handled = true;
            return;
        }
        if (props.IsLeftButtonPressed && TryPointToPdf(e, out double pdfX, out double pdfY))
        {
            if (pdfX >= 0 && pdfY >= 0 && pdfX <= pageWidthPt && pdfY <= pageHeightPt
                && Core.reader_hit_test(reader, pdfX, pdfY, 1, out var offset) != 0)
            {
                selectionStart = selectionEnd = offset;
                hasPdfSelection = true;
                isSelecting = true;
                PaperScroll.CapturePointer(e.Pointer);
                RedrawHighlights();
                e.Handled = true;
            }
            else
            {
                ClearPdfSelection();
            }
        }
    }

    private void PaperPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (isPanning)
        {
            var current = e.GetCurrentPoint(PaperScroll).Position;
            double nx = Math.Max(0, panScrollX - (current.X - panStart.X));
            double ny = Math.Max(0, panScrollY - (current.Y - panStart.Y));
            PaperScroll.ChangeView(nx, ny, null, true);
            e.Handled = true;
            return;
        }
        if (isSelecting && reader != IntPtr.Zero && TryPointToPdf(e, out double pdfX, out double pdfY))
        {
            if (Core.reader_hit_test(reader, pdfX, pdfY, 0, out var offset) != 0 && offset != selectionEnd)
            {
                selectionEnd = offset;
                RedrawHighlights();
            }
            e.Handled = true;
        }
    }

    private void PaperPointerReleased(object sender, PointerRoutedEventArgs e)
    {
        if (isPanning || isSelecting)
        {
            isPanning = false;
            isSelecting = false;
            PaperScroll.ReleasePointerCapture(e.Pointer);
            if (hasPdfSelection && selectionStart == selectionEnd) hasPdfSelection = false;
            RedrawHighlights();
            e.Handled = true;
        }
    }

    private void PaperPointerCaptureLost(object sender, PointerRoutedEventArgs e)
    {
        isPanning = false;
        isSelecting = false;
    }

    private void PaperKeyDown(object sender, KeyRoutedEventArgs e)
    {
        const double step = 36;
        switch (e.Key)
        {
            case VirtualKey.Escape:
                ClearPdfSelection();
                e.Handled = true;
                break;
            case VirtualKey.Left:
                PaperScroll.ChangeView(Math.Max(0, PaperScroll.HorizontalOffset - step), null, null, true);
                e.Handled = true;
                break;
            case VirtualKey.Right:
                PaperScroll.ChangeView(PaperScroll.HorizontalOffset + step, null, null, true);
                e.Handled = true;
                break;
            case VirtualKey.Up:
                PaperScroll.ChangeView(null, Math.Max(0, PaperScroll.VerticalOffset - step), null, true);
                e.Handled = true;
                break;
            case VirtualKey.Down:
                PaperScroll.ChangeView(null, PaperScroll.VerticalOffset + step, null, true);
                e.Handled = true;
                break;
            case VirtualKey.PageUp:
                PaperScroll.ChangeView(null, Math.Max(0, PaperScroll.VerticalOffset - PaperScroll.ViewportHeight * 0.9), null, true);
                e.Handled = true;
                break;
            case VirtualKey.PageDown:
                PaperScroll.ChangeView(null, PaperScroll.VerticalOffset + PaperScroll.ViewportHeight * 0.9, null, true);
                e.Handled = true;
                break;
            case VirtualKey.Home:
                PaperScroll.ChangeView(null, 0, null, true);
                e.Handled = true;
                break;
            case VirtualKey.End:
                PaperScroll.ChangeView(null, PaperScroll.ScrollableHeight, null, true);
                e.Handled = true;
                break;
        }
    }

    private void PaperRightTapped(object sender, RightTappedRoutedEventArgs e)
    {
        PaperScroll.Focus(FocusState.Pointer);
    }

    private void PaperContextMenuOpening(object sender, object e)
    {
        PaperCopyItem.IsEnabled = HasNonEmptyPdfSelection();
        PaperSelectAllItem.IsEnabled = count > 0 && currentSource.Length > 0;
    }

    private bool HasNonEmptyPdfSelection() => hasPdfSelection && selectionStart != selectionEnd;

    private void ClearPdfSelection()
    {
        hasPdfSelection = false;
        selectionStart = selectionEnd = 0;
        RedrawHighlights();
    }

    private void CopyPdfSelection(object sender, RoutedEventArgs e)
    {
        if (!HasNonEmptyPdfSelection() || reader == IntPtr.Zero) return;
        CopyText(Core.GetSelectionText(reader, selectionStart, selectionEnd));
    }

    private void SelectAllPdf(object sender, RoutedEventArgs e)
    {
        if (count == 0 || reader == IntPtr.Zero || currentSource.Length == 0) return;
        selectionStart = 0;
        selectionEnd = (nuint)System.Text.Encoding.UTF8.GetByteCount(currentSource);
        hasPdfSelection = selectionEnd > 0;
        RedrawHighlights();
    }

    private void RedrawHighlights()
    {
        HighlightLayer.Children.Clear();
        double scale = DipPerPt;
        if (scale <= 0) return;

        void DrawRects(Core.Rect[] rects, Color fill)
        {
            var brush = new SolidColorBrush(fill);
            foreach (var r in rects)
            {
                if (r.Width <= 0 || r.Height <= 0) continue;
                var box = new Rectangle
                {
                    Width = Math.Max(1, r.Width * scale),
                    Height = Math.Max(1, r.Height * scale),
                    Fill = brush
                };
                Canvas.SetLeft(box, r.X * scale);
                Canvas.SetTop(box, r.Y * scale);
                HighlightLayer.Children.Add(box);
            }
        }

        if (currentSearchRects.Length > 0)
            DrawRects(currentSearchRects, Color.FromArgb(95, 255, 190, 20));
        if (HasNonEmptyPdfSelection() && reader != IntPtr.Zero)
            DrawRects(Core.GetSelectionRects(reader, selectionStart, selectionEnd), Color.FromArgb(85, 60, 130, 245));
    }

    private void ScrollToSearchHit()
    {
        if (currentSearchRects.Length == 0 || paperWidth <= 0 || paperHeight <= 0) return;
        var r = currentSearchRects[0];
        double scale = DipPerPt;
        var targetInHost = new Point((r.X + r.Width / 2) * scale, (r.Y + r.Height / 2) * scale);
        DispatcherQueue.TryEnqueue(() =>
        {
            try
            {
                var pt = PaperHost.TransformToVisual(PaperCanvas).TransformPoint(targetInHost);
                double targetX = Math.Max(0, pt.X + 8 - PaperScroll.ViewportWidth / 2);
                double targetY = Math.Max(0, pt.Y + 8 - PaperScroll.ViewportHeight / 2);
                PaperScroll.ChangeView(targetX, targetY, null, true);
            }
            catch { }
        });
    }

    private void SaveCurrentPosition()
    {
        if (page == 0 || count == 0 || reader == IntPtr.Zero) return;
        double pdfX = PaperScroll.ScrollableWidth > 0 ? PaperScroll.HorizontalOffset / PaperScroll.ScrollableWidth : 0;
        double pdfY = PaperScroll.ScrollableHeight > 0 ? PaperScroll.VerticalOffset / PaperScroll.ScrollableHeight : 0;
        var textScroll = TextScroller(Translation);
        double textOffset = textScroll?.VerticalOffset ?? 0;
        Core.reader_save_position(reader, page, pdfX, pdfY, 1, textOffset, textScroll != null ? 1u : 0u);
    }

    private void RestorePdfScroll(uint targetPage)
    {
        if (targetPage != page || reader == IntPtr.Zero) return;
        if (Core.reader_get_position(reader, targetPage, out double pdfX, out double pdfY, out uint hasPdf, out double textOffset, out uint hasText) != 0)
        {
            if (hasPdf != 0)
            {
                double x = Math.Clamp(pdfX, 0, 1) * PaperScroll.ScrollableWidth;
                double y = Math.Clamp(pdfY, 0, 1) * PaperScroll.ScrollableHeight;
                PaperScroll.ChangeView(x, y, null, true);
            }
            if (hasText != 0)
                TextScroller(Translation)?.ChangeView(null, textOffset, null, true);
        }
        else
        {
            PaperScroll.ChangeView(0, 0, null, true);
        }
    }
}
