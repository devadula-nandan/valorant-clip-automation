using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

namespace ValorantClipper_UI.Pages;

/// Every row edits one key of settings.json; the core picks changes up within 2 s.
public sealed partial class SettingsPage : Page
{
    JsonObject _s = new();
    TextBlock? _yt;
    Button? _ytBtn;
    readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(2) };

    public SettingsPage()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => ShowYoutube();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        _s = Core.Settings();
        while (Root.Children.Count > 1) Root.Children.RemoveAt(1);

        Section("Clipping");
        Number("before", "Seconds before a kill", "How much lead-up each clip keeps.", 1, 30, 0.5, 6);
        Number("after", "Seconds after a kill", null, 0.5, 15, 0.5, 3);
        Number("gap", "Join kills closer than (seconds)", "Kills this close become one 2K/3K/4K/ACE clip.", 0, 30, 1, 8);
        Toggle("slowmo", "Slow-motion on each kill", null, false);
        Combo("slow_speed", "Slow-motion speed", ["0.25", "0.5", "0.75"], "0.5", number: true);
        Number("slow_len", "Slow-motion length (seconds)", null, 0.5, 3, 0.5, 1);
        Toggle("clip_deaths", "Also clip my deaths", null, false);
        Toggle("quick_clip", "Quick clip with Insert", "Saves the last seconds whenever you press Insert. Ctrl+Insert drops a bookmark.", true);
        Number("quick_secs", "Quick clip length (seconds)", null, 5, 120, 5, 30);

        Section("Recording");
        Combo("quality", "Quality", ["High", "Balanced", "Small files"], "High", desc: "1080p · 60 fps · game audio only. High is 22 Mbps, Balanced 14, Small files 8.");
        Folder();
        Number("keep_matches_days", "Keep full recordings (days)", "Clips stay; the full match video is deleted after this.", 0, 60, 1, 3);
        Number("min_free_gb", "Keep at least this much free space (GB)", "Oldest recordings are removed first when the disk gets full.", 2, 500, 1, 20);

        Section("YouTube");
        Youtube();
        Toggle("bulk_upload", "Upload highlights as", "One video per match uploads right after each match. One video for all matches uploads when you close VALORANT.", false,
            on: "One video for all matches", off: "One video per match");
        Combo("privacy", "Visibility", ["private", "unlisted", "public"], "private");
        Text("playlist", "Playlist", "VALORANT");
        Toggle("delete_after_upload", "Delete a match from this PC after it uploads", null, false);

        Section("In-game overlay");
        Combo("overlay", "Overlay", ["Full", "Minimal", "Off"], "Minimal", desc: "Minimal shows only kill toasts and problems. It never appears in your recordings.");
        Combo("overlay_pos", "Position", ["Left", "Right"], "Left");
        Toggle("notifications", "Windows notifications", "When clips are ready or uploaded.", true);

        Section("System");
        Toggle("start_with_windows", "Start with Windows", "Runs quietly in the tray.", true);
        Toggle("launch_game", "Open VALORANT when Valorant Clipper starts", null, true);
        Toggle("keep_awake", "Keep the PC awake while recording or uploading", null, true);
        Toggle("shutdown", "Shut down when everything is done", "After you close VALORANT and every upload is finished. You get 60 s to cancel. If an upload fails, the PC stays on.", false);

        Section("About");
        Root.Children.Add(new SettingsCard
        {
            Header = "Valorant Clipper 2.0",
            Description = "Open source (GPL-2.0). Kill detection adapted from Segra. Recording by OBS (libobs).",
            Content = Link("Open data folder", () => Core.Open(Core.Data)),
        });

        ShowYoutube();
        _timer.Start();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e) => _timer.Stop();

    void Save() => Core.SaveSettings(_s);

    void Section(string title) => Root.Children.Add(new TextBlock
    {
        Text = title, Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"], Margin = new Thickness(1, 24, 0, 6),
    });

    void Card(string header, string? desc, FrameworkElement content) =>
        Root.Children.Add(new SettingsCard { Header = header, Description = desc, Content = content });

    void Toggle(string key, string header, string? desc, bool def, string? on = null, string? off = null)
    {
        var t = new ToggleSwitch { IsOn = _s[key] is JsonValue v && v.TryGetValue(out bool b) ? b : def };
        if (on is not null) (t.OnContent, t.OffContent) = (on, off);
        t.Toggled += (_, _) => { _s[key] = t.IsOn; Save(); };
        Card(header, desc, t);
    }

    void Number(string key, string header, string? desc, double min, double max, double step, double def)
    {
        var n = new NumberBox
        {
            Minimum = min, Maximum = max, SmallChange = step, LargeChange = step * 5, MinWidth = 140,
            SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline,
            Value = _s[key] is JsonValue v && v.TryGetValue(out double d) ? d : def,
        };
        n.ValueChanged += (_, a) =>
        {
            if (double.IsNaN(a.NewValue)) return;
            _s[key] = key is "keep_matches_days" or "min_free_gb" ? (int)a.NewValue : a.NewValue;
            Save();
        };
        Card(header, desc, n);
    }

    void Combo(string key, string header, string[] options, string def, string? desc = null, bool number = false)
    {
        var cur = number ? (_s[key] is JsonValue v && v.TryGetValue(out double d) ? d.ToString("0.##") : def) : _s.S(key) is { Length: > 0 } x ? x : def;
        var c = new ComboBox { MinWidth = 160 };
        foreach (var o in options) c.Items.Add(o);
        c.SelectedItem = options.Contains(cur!) ? cur : def;
        c.SelectionChanged += (_, _) =>
        {
            var s = (string)c.SelectedItem;
            _s[key] = number ? double.Parse(s, System.Globalization.CultureInfo.InvariantCulture) : s;
            Save();
        };
        Card(header, desc, c);
    }

    void Text(string key, string header, string def)
    {
        var t = new TextBox { Text = _s.S(key) is { Length: > 0 } x ? x : def, MinWidth = 200 };
        t.LostFocus += (_, _) => { if (t.Text.Trim().Length > 0) { _s[key] = t.Text.Trim(); Save(); } };
        Card(header, null, t);
    }

    void Folder()
    {
        var path = new TextBlock { Text = Core.ClipsDir, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 12, 0), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 380 };
        var pick = new Button { Content = "Change…" };
        pick.Click += async (_, _) =>
        {
            var picker = new Windows.Storage.Pickers.FolderPicker();
            picker.FileTypeFilter.Add("*");
            WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(App.Window!));
            if (await picker.PickSingleFolderAsync() is { } f) { _s["clips_dir"] = f.Path; path.Text = f.Path; Save(); }
        };
        var row = new StackPanel { Orientation = Orientation.Horizontal };
        row.Children.Add(path);
        row.Children.Add(pick);
        Card("Clips folder", "New matches are saved here.", row);
    }

    void Youtube()
    {
        _yt = new TextBlock();
        _ytBtn = new Button();
        _ytBtn.Click += (_, _) =>
        {
            var on = Core.Status()["youtube"]?.GetValue<bool>() == true;
            Core.Send(on ? "youtube_disconnect" : "youtube_connect");
            _ytBtn.IsEnabled = false;
            _yt.Text = on ? "Disconnecting…" : "Finish signing in in your browser…";
        };
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12 };
        _yt.VerticalAlignment = VerticalAlignment.Center;
        row.Children.Add(_yt);
        row.Children.Add(_ytBtn);
        Card("YouTube account", "Valorant Clipper only asks to upload videos and manage its playlist.", row);
    }

    void ShowYoutube()
    {
        if (_yt is null || _ytBtn is null) return;
        var on = Core.Status()["youtube"]?.GetValue<bool>() == true;
        var label = on ? "Disconnect" : "Connect";
        if (_ytBtn.Content as string != label) { _ytBtn.Content = label; _ytBtn.IsEnabled = true; _yt.Text = on ? "Connected" : "Not connected"; }
    }

    static HyperlinkButton Link(string text, Action a)
    {
        var b = new HyperlinkButton { Content = text };
        b.Click += (_, _) => a();
        return b;
    }
}
