using System;
using System.IO;
using System.Threading;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

namespace OfflinePdf;

public partial class App : Application
{
    private ViewerWindow? window;
    public App() => InitializeComponent();

    [STAThread]
    private static int Main(string[] args)
    {
        if (args.Length == 2 && args[0] == "--internal-ocr-worker")
            return Core.reader_run_ocr_worker(args[1]);
        WinRT.ComWrappersSupport.InitializeComWrappers();
        Application.Start(p =>
        {
            var context = new DispatcherQueueSynchronizationContext(DispatcherQueue.GetForCurrentThread());
            SynchronizationContext.SetSynchronizationContext(context);
            new App();
        });
        return 0;
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var argv = Environment.GetCommandLineArgs();
        string? initialPdf = argv.Length == 2 && File.Exists(argv[1]) ? Path.GetFullPath(argv[1]) : null;
        window = new ViewerWindow(initialPdf);
        window.Activate();
        if (initialPdf != null && Core.reader_has_bundled_model() != 0)
            window.Open(initialPdf);
    }
}
