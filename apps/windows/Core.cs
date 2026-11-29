using System;
using System.Runtime.InteropServices;

namespace OfflinePdf;

internal enum Phase : uint { Idle, Loading, ReadingImage, Translating, Ready, Empty, Error, Password, Paused }

internal static class Core
{
    [StructLayout(LayoutKind.Sequential)]
    internal readonly struct Bytes
    {
        readonly IntPtr data;
        readonly nuint length;
        public string Text() => length == 0 ? "" : Marshal.PtrToStringUTF8(data, checked((int)length))!;
        public byte[] Copy()
        {
            var bytes = new byte[checked((int)length)];
            if (bytes.Length != 0) Marshal.Copy(data, bytes, 0, bytes.Length);
            return bytes;
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct Rect
    {
        public double X, Y, Width, Height;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal readonly struct Rects
    {
        readonly IntPtr data;
        readonly nuint length;
        public Rect[] Copy()
        {
            int count = checked((int)length);
            if (count == 0 || data == IntPtr.Zero) return Array.Empty<Rect>();
            var result = new Rect[count];
            int stride = Marshal.SizeOf<Rect>();
            for (int i = 0; i < count; i++)
                result[i] = Marshal.PtrToStructure<Rect>(IntPtr.Add(data, i * stride));
            return result;
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct View
    {
        public ulong Revision, ImageId, TileId, SearchHitId;
        public uint Page, Count;
        public Phase Phase;
        public uint OcrFlags;
        public Bytes Source, Translation, Message, Png, TilePng;
        public double PageWidth, PageHeight;
        public Rect TileRect;
        public Bytes OcrLanguage, OcrCandidates;
        public Rects SearchRects;

        public bool OcrEnabled => (OcrFlags & 1) != 0;
        public bool OcrScriptDetected => (OcrFlags & 2) != 0;
        public bool OcrPendingLanguage => (OcrFlags & 4) != 0;
    }

    const string Dll = "pdf_reader";
    [DllImport(Dll)] internal static extern IntPtr reader_new();
    [DllImport(Dll)] internal static extern void reader_free(IntPtr reader);
    [DllImport(Dll)] internal static extern void reader_use_ocr_worker(IntPtr reader, uint enabled);
    [DllImport(Dll)] internal static extern int reader_run_ocr_worker([MarshalAs(UnmanagedType.LPUTF8Str)] string argument);
    [DllImport(Dll)] internal static extern uint reader_has_bundled_model();
    [DllImport(Dll)] internal static extern IntPtr reader_bundled_model_path(out Bytes output);
    [DllImport(Dll)] internal static extern IntPtr reader_ocr_languages(out Bytes output);
    [DllImport(Dll)] internal static extern IntPtr reader_diagnostics(IntPtr reader, [MarshalAs(UnmanagedType.LPUTF8Str)] string platform, out Bytes output);
    [DllImport(Dll)] internal static extern void reader_string_free(IntPtr handle);
    [DllImport(Dll)] internal static extern void reader_open(IntPtr reader, [MarshalAs(UnmanagedType.LPUTF8Str)] string path, [MarshalAs(UnmanagedType.LPUTF8Str)] string password);
    [DllImport(Dll)] internal static extern void reader_close(IntPtr reader);
    [DllImport(Dll)] internal static extern void reader_image_reading(IntPtr reader, uint enabled);
    [DllImport(Dll)] internal static extern void reader_ocr_language(IntPtr reader, [MarshalAs(UnmanagedType.LPUTF8Str)] string language);
    [DllImport(Dll)] internal static extern void reader_rotation(IntPtr reader, int degrees);
    [DllImport(Dll)] internal static extern void reader_request_tile(IntPtr reader, double scale, double x, double y, double width, double height);
    [DllImport(Dll)] internal static extern void reader_page(IntPtr reader, uint page);
    [DllImport(Dll)] internal static extern void reader_find_matching(IntPtr reader, [MarshalAs(UnmanagedType.LPUTF8Str)] string query, uint backwards, uint matchCase);
    [DllImport(Dll)] internal static extern void reader_cancel_find(IntPtr reader);
    [DllImport(Dll)] internal static extern void reader_translation_options(IntPtr reader, uint automatic, uint easy);
    [DllImport(Dll)] internal static extern void reader_model(IntPtr reader, [MarshalAs(UnmanagedType.LPUTF8Str)] string path);
    [DllImport(Dll)] internal static extern uint reader_hit_test(IntPtr reader, double x, double y, uint requireNear, out nuint offset);
    [DllImport(Dll)] internal static extern IntPtr reader_selection_rects(IntPtr reader, nuint start, nuint end, out Rects rects);
    [DllImport(Dll)] internal static extern void reader_rect_list_free(IntPtr handle);
    [DllImport(Dll)] internal static extern IntPtr reader_selection_text(IntPtr reader, nuint start, nuint end, out Bytes output);
    [DllImport(Dll)] internal static extern void reader_save_position(IntPtr reader, uint page, double pdfX, double pdfY, uint hasPdf, double textOffset, uint hasText);
    [DllImport(Dll)] internal static extern uint reader_get_position(IntPtr reader, uint page, out double pdfX, out double pdfY, out uint hasPdf, out double textOffset, out uint hasText);
    [DllImport(Dll)] internal static extern IntPtr reader_poll(IntPtr reader, ulong revision, ulong image, ulong tile, out View view);
    [DllImport(Dll)] internal static extern void reader_snapshot_free(IntPtr snapshot);

    internal static string TakeString(IntPtr handle, Bytes bytes)
    {
        if (handle == IntPtr.Zero) return "";
        try { return bytes.Text(); }
        finally { reader_string_free(handle); }
    }

    internal static string GetBundledModelPath()
    {
        var handle = reader_bundled_model_path(out var bytes);
        return TakeString(handle, bytes);
    }

    internal static string GetDiagnostics(IntPtr reader, string platform)
    {
        var handle = reader_diagnostics(reader, platform, out var bytes);
        return TakeString(handle, bytes);
    }

    internal static Rect[] GetSelectionRects(IntPtr reader, nuint start, nuint end)
    {
        var handle = reader_selection_rects(reader, start, end, out var rects);
        if (handle == IntPtr.Zero) return Array.Empty<Rect>();
        try { return rects.Copy(); }
        finally { reader_rect_list_free(handle); }
    }

    internal static string GetSelectionText(IntPtr reader, nuint start, nuint end)
    {
        var handle = reader_selection_text(reader, start, end, out var bytes);
        return TakeString(handle, bytes);
    }
}
