using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Navigation;

namespace ValorantClipper_UI.Pages;

/// One row in a match list.
public sealed class MatchItem
{
    public string Dir { get; init; } = "";
    public string Title { get; init; } = "";
    public string Sub { get; init; } = "";
    public string Kills { get; init; } = "";
    public string Badge { get; init; } = "";

    /// A ready-made list row (plain XAML elements, so nothing custom crosses into WinRT).
    public Grid Row(bool kills = true)
    {
        var g = new Grid { Padding = new Thickness(4, 12, 4, 12), ColumnSpacing = 16, Tag = Dir };
        g.ColumnDefinitions.Add(new ColumnDefinition());
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var left = new StackPanel();
        left.Children.Add(new TextBlock { Text = Title, Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"] });
        left.Children.Add(new TextBlock { Text = Sub, Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"] });
        g.Children.Add(left);
        if (kills) Put(g, new TextBlock { Text = Kills, VerticalAlignment = VerticalAlignment.Center, Foreground = (Brush)Application.Current.Resources["KillBrush"] }, 1);
        Put(g, new TextBlock { Text = Badge, VerticalAlignment = VerticalAlignment.Center, MinWidth = 120, TextAlignment = TextAlignment.Right,
            Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"] }, 2);
        return g;
    }

    static void Put(Grid g, FrameworkElement e, int col) { Grid.SetColumn(e, col); g.Children.Add(e); }

    public static MatchItem From(string dir, JsonObject m)
    {
        var map = m.S("map") is { Length: > 0 } x ? x : "Unknown map";
        var result = m.S("result");
        var kills = m.A("kills").Count;
        var clips = m.A("clips").Count;
        var up = m["upload"];
        var badge = m.S("state") switch
        {
            "recording" => "● Recording",
            "processing" => "Making clips…",
            "failed" => "Failed",
            _ => up.S("state") switch
            {
                "done" => "On YouTube",
                "uploading" => "Uploading…",
                "failed" => "Upload failed",
                _ => clips == 0 ? "No clips" : "Ready",
            },
        };
        return new MatchItem
        {
            Dir = dir,
            Title = string.IsNullOrEmpty(result) ? map : $"{map} · {result}",
            Sub = $"{(DateTime.TryParse(m.S("started"), out var t) ? t.ToString("d MMM yyyy, HH:mm") : m.S("started"))} · {m.A("rounds").Count} rounds · {clips} clips · {Core.Clock(m.D("duration"))}",
            Kills = $"{kills} kills",
            Badge = badge,
        };
    }
}

public sealed partial class MatchesPage : Page
{
    readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(3) };

    public MatchesPage()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => Refresh();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e) { Refresh(); _timer.Start(); }
    protected override void OnNavigatedFrom(NavigationEventArgs e) => _timer.Stop();

    void Refresh()
    {
        var items = Core.Matches().Select(x => MatchItem.From(x.Dir, x.M)).ToList();
        List.Items.Clear();
        foreach (var i in items) List.Items.Add(i.Row());
        Empty.Visibility = items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void Folder_Click(object sender, RoutedEventArgs e) { Directory.CreateDirectory(Core.ClipsDir); Core.Open(Core.ClipsDir); }
    void List_ItemClick(object sender, ItemClickEventArgs e) => Frame.Navigate(typeof(MatchPage), (string)((Grid)e.ClickedItem).Tag);
}
