using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Navigation;

namespace ValorantClipper_UI.Pages;

public sealed partial class HomePage : Page
{
    readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(1) };
    int _tick;
    string _shown = "";

    public HomePage()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => Refresh();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e) { Refresh(); _timer.Start(); }
    protected override void OnNavigatedFrom(NavigationEventArgs e) => _timer.Stop();

    void Refresh()
    {
        var st = Core.Status();
        var running = Core.Running();
        CoreBar.IsOpen = !running;
        var state = running ? st.S("state") : "off";
        var live = st["live"];
        (Headline.Text, Detail.Text, Dot.Fill) = state switch
        {
            "recording" => ("Recording", $"{live.S("encoder")} · 1080p60 · game audio", Hex(0xFF5A5A)),
            "working" => ("Making your clips", st.S("health"), Hex(0x4CC2FF)),
            "game" => ("VALORANT is open", "Recording starts when a match does. " + st.S("health"), Hex(0x6CCB5F)),
            "idle" => ("Ready", "Open VALORANT and play. Your kills are clipped automatically.", Hex(0x6CCB5F)),
            _ => ("Not running", "Start the recorder to clip your matches.", Hex(0x7A7A7A)),
        };
        LaunchBtn.Visibility = state is "game" or "recording" ? Visibility.Collapsed : Visibility.Visible;

        LivePanel.Visibility = live is null ? Visibility.Collapsed : Visibility.Visible;
        if (live is not null)
        {
            LiveMap.Text = live.S("map") is { Length: > 0 } m ? m : "—";
            LiveRound.Text = live.D("round").ToString("0");
            LiveKills.Text = live.D("kills").ToString("0");
            LiveClock.Text = Core.Clock(live.D("clock"));
        }

        var work = st["work"];
        var label = work.S("label");
        WorkPanel.Visibility = label.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        WorkLabel.Text = work.D("queued") > 0 ? $"{label} (+{work.D("queued")} queued)" : label;
        WorkBar.Value = work.D("progress");
        WorkPct.Text = $"{work.D("progress"):P0}";

        var sd = st["shutdown_in"];
        ShutdownBar.IsOpen = sd is not null;
        if (sd is not null) ShutdownBar.Message = $"The PC shuts down in {sd} s because your matches are done.";
        Free.Text = st["free_gb"] is null ? "" : $"{st.D("free_gb"):0} GB free";

        if (_tick++ % 5 == 0)
        {
            var items = Core.Matches().Take(5).Select(x => MatchItem.From(x.Dir, x.M)).ToList();
            _shown = MatchItem.Fill(Recent, items, _shown, Delete);
            Empty.Visibility = items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        }
    }

    static Brush Hex(uint rgb) => new SolidColorBrush(Microsoft.UI.ColorHelper.FromArgb(255, (byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb));

    void Launch_Click(object sender, RoutedEventArgs e) => Core.Send("launch_game");
    void Quick_Click(object sender, RoutedEventArgs e) => Core.Send("quick_clip");
    void CancelShutdown_Click(object sender, RoutedEventArgs e) => Core.Send("cancel_shutdown");
    void StartCore_Click(object sender, RoutedEventArgs e) => Core.EnsureRunning();
    void Folder_Click(object sender, RoutedEventArgs e) { Directory.CreateDirectory(Core.ClipsDir); Core.Open(Core.ClipsDir); }
    async void Delete(MatchItem m)
    {
        if (!await MatchItem.ConfirmDelete(XamlRoot, $"“{m.Title}”")) return;
        Core.Delete(m.Dir);
        _tick = 0;
        Refresh();
    }

    void Recent_ItemClick(object sender, ItemClickEventArgs e) => Frame.Navigate(typeof(MatchPage), (string)((Grid)e.ClickedItem).Tag);
}
