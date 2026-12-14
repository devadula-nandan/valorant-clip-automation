using System.Text.Json.Nodes;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Navigation;
using Microsoft.UI.Xaml.Shapes;
using Windows.Media.Core;
using Windows.Media.Playback;

namespace ValorantClipper_UI.Pages;

public sealed class ClipItem
{
    public int Index { get; init; }
    public string Tag { get; init; } = "";
    public string Name { get; init; } = "";
    public string Span { get; init; } = "";
    public double Start { get; init; }
    public double End { get; init; }
    public string File { get; init; } = "";
    public Brush TagBrush { get; init; } = new SolidColorBrush(Colors.Gray);
}

public sealed partial class MatchPage : Page
{
    string _dir = "";
    List<ClipItem> _clips = [];
    JsonObject _m = new();
    bool _full;               // playing the whole match (match.mp4) rather than single clips
    double _trimStart = -1, _trimEnd = -1;
    readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromMilliseconds(250) };

    static readonly Brush Kill = new SolidColorBrush(ColorHelper.FromArgb(255, 0xFF, 0xD5, 0x4A));
    static readonly Brush Death = new SolidColorBrush(ColorHelper.FromArgb(255, 0xB0, 0x2E, 0x2E));
    static readonly Brush Accent = new SolidColorBrush(ColorHelper.FromArgb(255, 0x4C, 0xC2, 0xFF));
    static readonly Brush Quick = new SolidColorBrush(ColorHelper.FromArgb(255, 0xC8, 0xC8, 0xC8));

    public MatchPage()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => MoveHead();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        _dir = (string)e.Parameter;
        Load();
        var full = System.IO.Path.Combine(_dir, "match.mp4");
        var hl = _m.S("highlights") is { Length: > 0 } h ? System.IO.Path.Combine(_dir, h) : "";
        _full = File.Exists(full);
        TimelinePanel.Visibility = _full ? Visibility.Visible : Visibility.Collapsed;
        var src = _full ? full : File.Exists(hl) ? hl : "";
        if (src.Length > 0) Player.Source = MediaSource.CreateFromUri(new Uri(src));
        else if (_m["upload"].S("url") is { Length: > 0 } url && url.Split('/').Last() is { Length: > 0 } id)
        {
            // Uploaded and cleaned up: only the YouTube player, full width.
            Player.Visibility = Side.Visibility = Visibility.Collapsed;
            Yt.Visibility = Visibility.Visible;
            ShowYoutube(id);
        }
        _timer.Start();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e) => Release();

    void Release()
    {
        _timer.Stop();
        Player.MediaPlayer?.Pause();
        Player.Source = null;   // release the file so the core can re-cut or delete it
        Yt.Close();
    }

    /// YouTube refuses embeds without a referring site (error 153), so the player lives in a tiny
    /// local page served from a virtual https origin.
    async void ShowYoutube(string id)
    {
        var dir = System.IO.Path.Combine(Core.Data, "player");
        Directory.CreateDirectory(dir);
        File.WriteAllText(System.IO.Path.Combine(dir, "yt.html"), """
            <!doctype html><html><head><meta name="referrer" content="strict-origin-when-cross-origin">
            <style>html,body{margin:0;height:100%;background:#000;overflow:hidden}iframe{border:0;width:100%;height:100%}</style></head>
            <body><script>
            const v = new URLSearchParams(location.search).get('v');
            document.body.innerHTML = `<iframe src="https://www.youtube.com/embed/${v}?rel=0&modestbranding=1&origin=${location.origin}"
              allow="autoplay; encrypted-media; picture-in-picture; fullscreen" allowfullscreen
              referrerpolicy="strict-origin-when-cross-origin"></iframe>`;
            </script></body></html>
            """);
        await Yt.EnsureCoreWebView2Async();
        Yt.CoreWebView2.SetVirtualHostNameToFolderMapping("player.valorantclipper", dir,
            Microsoft.Web.WebView2.Core.CoreWebView2HostResourceAccessKind.Allow);
        Yt.Source = new Uri($"https://player.valorantclipper/yt.html?v={Uri.EscapeDataString(id)}");
    }

    void Load()
    {
        _m = Core.Read(System.IO.Path.Combine(_dir, "match.json"));
        var item = MatchItem.From(_dir, _m);
        Title.Text = item.Title;
        Sub.Text = $"{item.Sub} · {item.Kills}";
        var clips = _m.A("clips").Select((c, i) =>
        {
            var tag = c.S("tag");
            return new ClipItem
            {
                Index = i, Tag = tag, Start = c.D("start"), End = c.D("end"), File = c.S("file"),
                Name = $"Round {c.D("round")}",
                Span = $"{Core.Clock(c.D("start"))} – {Core.Clock(c.D("end"))} · {c.D("end") - c.D("start"):0} s",
                TagBrush = tag == "Quick" ? Quick : tag == "Kill" ? Accent : Kill,
            };
        }).ToList();
        _clips = clips;
        Clips.Items.Clear();
        foreach (var c in clips) Clips.Items.Add(Row(c));

        var up = _m["upload"];
        (UploadBar.IsOpen, UploadBar.Severity, UploadBar.Title, UploadBar.Message) = up.S("state") switch
        {
            "done" => (true, InfoBarSeverity.Success, "On YouTube", up.S("url")),
            "uploading" => (true, InfoBarSeverity.Informational, "Uploading…", "See Home for progress."),
            "failed" => (true, InfoBarSeverity.Error, "Upload failed", up.S("error")),
            _ => _m.S("state") == "processing" ? (true, InfoBarSeverity.Informational, "Making clips…", "")
               : _m.S("state") == "failed" ? (true, InfoBarSeverity.Error, "Clipping failed", "The full recording is kept in the folder.")
               : (false, InfoBarSeverity.Informational, "", ""),
        };
        UploadBtn.IsEnabled = _m.S("highlights").Length > 0 && up.S("state") is not ("done" or "uploading");
        DrawMarks();
    }

    static Grid Row(ClipItem c)
    {
        var g = new Grid { Padding = new Thickness(0, 8, 0, 8), ColumnSpacing = 12 };
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        g.ColumnDefinitions.Add(new ColumnDefinition());
        g.Children.Add(new Border { Background = c.TagBrush, CornerRadius = new CornerRadius(4), Padding = new Thickness(8, 2, 8, 2), VerticalAlignment = VerticalAlignment.Center,
            Child = new TextBlock { Text = c.Tag, Foreground = new SolidColorBrush(Colors.Black), FontWeight = Microsoft.UI.Text.FontWeights.SemiBold } });
        var t = new StackPanel();
        t.Children.Add(new TextBlock { Text = c.Name });
        t.Children.Add(new TextBlock { Text = c.Span, FontSize = 12, Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"] });
        Grid.SetColumn(t, 1);
        g.Children.Add(t);
        return g;
    }

    ClipItem? Selected => Clips.SelectedIndex >= 0 && Clips.SelectedIndex < _clips.Count ? _clips[Clips.SelectedIndex] : null;

    double Duration => _m.D("duration") is > 0 and var d ? d : Player.MediaPlayer?.NaturalDuration.TotalSeconds ?? 0;

    void DrawMarks()
    {
        Marks.Children.Clear();
        var dur = Duration;
        var w = Timeline.ActualWidth;
        if (dur <= 0 || w <= 0 || !_full) return;
        double X(double t) => Math.Clamp(t / dur, 0, 1) * w;
        foreach (var c in _m.A("clips"))
            Add(new Rectangle { Width = Math.Max(2, X(c.D("end")) - X(c.D("start"))), Height = 6, Fill = Accent, RadiusX = 3, RadiusY = 3 }, X(c.D("start")), 28);
        foreach (var k in _m.A("kills")) Add(new Rectangle { Width = 3, Height = 20, Fill = Kill }, X(k.D("t")) - 1, 6);
        foreach (var d in _m.A("deaths")) Add(new Rectangle { Width = 3, Height = 20, Fill = Death }, X(d.D("t")) - 1, 6);
    }

    void Add(UIElement e, double x, double y) { Canvas.SetLeft(e, x); Canvas.SetTop(e, y); Marks.Children.Add(e); }

    void MoveHead()
    {
        if (!_full || Player.MediaPlayer is not MediaPlayer p || Duration <= 0) { Head.Visibility = Visibility.Collapsed; return; }
        Head.Visibility = Visibility.Visible;
        Head.Margin = new Thickness(p.Position.TotalSeconds / Duration * Timeline.ActualWidth, 0, 0, 0);
    }

    void Seek(double t)
    {
        if (Player.MediaPlayer is not MediaPlayer p) return;
        p.Position = TimeSpan.FromSeconds(Math.Max(0, t));
        p.Play();
    }

    void Timeline_SizeChanged(object sender, SizeChangedEventArgs e) => DrawMarks();

    void Timeline_PointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (_full && Duration > 0) Seek(e.GetCurrentPoint(Timeline).Position.X / Timeline.ActualWidth * Duration);
    }

    void Clips_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (Selected is not ClipItem c) { TrimPanel.Visibility = Visibility.Collapsed; return; }
        if (_full) Seek(c.Start);
        else if (File.Exists(System.IO.Path.Combine(_dir, c.File)))
            Player.Source = MediaSource.CreateFromUri(new Uri(System.IO.Path.Combine(_dir, c.File)));
        // Trimming needs the full recording, which is kept for a few days.
        TrimPanel.Visibility = _full ? Visibility.Visible : Visibility.Collapsed;
        (_trimStart, _trimEnd) = (c.Start, c.End);
        ShowTrim();
    }

    void ShowTrim()
    {
        StartText.Text = $"Start {Core.Clock(_trimStart)} ← playhead";
        EndText.Text = $"End {Core.Clock(_trimEnd)} ← playhead";
        RecutBtn.IsEnabled = Selected is ClipItem c && _trimEnd > _trimStart + 0.5 && (_trimStart != c.Start || _trimEnd != c.End);
    }

    double Playhead => Player.MediaPlayer?.Position.TotalSeconds ?? 0;
    void SetStart_Click(object sender, RoutedEventArgs e) { _trimStart = Math.Round(Playhead, 2); ShowTrim(); }
    void SetEnd_Click(object sender, RoutedEventArgs e) { _trimEnd = Math.Round(Playhead, 2); ShowTrim(); }

    void Recut_Click(object sender, RoutedEventArgs e)
    {
        if (Selected is not ClipItem c) return;
        Core.Send("trim", ("id", System.IO.Path.GetFileName(_dir)), ("clip", c.Index), ("start", _trimStart), ("end", _trimEnd));
        RecutBtn.IsEnabled = false;
        RecutBtn.Content = "Re-cutting…";
    }

    void Upload_Click(object sender, RoutedEventArgs e)
    {
        if (Core.Status()["youtube"]?.GetValue<bool>() != true)
        {
            (UploadBar.IsOpen, UploadBar.Severity, UploadBar.Title, UploadBar.Message) =
                (true, InfoBarSeverity.Warning, "Connect YouTube first", "Settings → YouTube → Connect.");
            return;
        }
        Core.Send("upload", ("id", System.IO.Path.GetFileName(_dir)));
        UploadBtn.IsEnabled = false;
        (UploadBar.IsOpen, UploadBar.Severity, UploadBar.Title, UploadBar.Message) = (true, InfoBarSeverity.Informational, "Upload queued", "See Home for progress.");
    }

    void Short_Click(object sender, RoutedEventArgs e)
    {
        Core.Send("short", ("id", System.IO.Path.GetFileName(_dir)));
        (UploadBar.IsOpen, UploadBar.Severity, UploadBar.Title, UploadBar.Message) = (true, InfoBarSeverity.Informational, "Making a Short", "It appears in this match's folder.");
    }

    void Folder_Click(object sender, RoutedEventArgs e) => Core.Open(_dir);

    async void Delete_Click(object sender, RoutedEventArgs e)
    {
        if (!await MatchItem.ConfirmDelete(XamlRoot, "this match")) return;
        Release();
        Core.Delete(_dir);
        Frame.GoBack();
    }
}
