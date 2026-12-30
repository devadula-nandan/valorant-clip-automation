using System;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using ValorantClipper_UI.Pages;

namespace ValorantClipper_UI;

public sealed partial class MainWindow : Window
{
    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        // The minimize/maximize/close buttons don't follow the theme by themselves, and any state
        // left unset is drawn in the accent color. These are the Windows 11 greys (close stays red).
        var root = (FrameworkElement)Content;
        void ThemeCaption()
        {
            var dark = root.ActualTheme == ElementTheme.Dark;
            static Windows.UI.Color Grey(byte v) => Windows.UI.Color.FromArgb(255, v, v, v);
            var b = AppWindow.TitleBar;
            b.ButtonBackgroundColor = b.ButtonInactiveBackgroundColor = Microsoft.UI.Colors.Transparent;
            b.ButtonForegroundColor = b.ButtonHoverForegroundColor = Grey(dark ? (byte)255 : (byte)0);
            b.ButtonInactiveForegroundColor = b.ButtonPressedForegroundColor = Grey(dark ? (byte)0x78 : (byte)0x90);
            b.ButtonHoverBackgroundColor = Grey(dark ? (byte)0x2D : (byte)0xE9);
            b.ButtonPressedBackgroundColor = Grey(dark ? (byte)0x29 : (byte)0xED);
        }
        root.ActualThemeChanged += (_, _) => ThemeCaption();
        root.Loaded += (_, _) => ThemeCaption();
        AppWindow.SetIcon("Assets/AppIcon.ico");
        // Opens at its narrowest: the pages are laid out for this width.
        const int width = 729;
        AppWindow.Resize(new Windows.Graphics.SizeInt32(width, 820));
        // Created here: under Native AOT, casting AppWindow.Presenter to OverlappedPresenter fails.
        var presenter = OverlappedPresenter.Create();
        presenter.PreferredMinimumWidth = width;
        AppWindow.SetPresenter(presenter);
        // Mouse back/forward side buttons (also when a list or button already handled the click).
        ((UIElement)Content).AddHandler(UIElement.PointerPressedEvent, new Microsoft.UI.Xaml.Input.PointerEventHandler((_, e) =>
        {
            var p = e.GetCurrentPoint(null).Properties;
            if (p.IsXButton1Pressed && NavFrame.CanGoBack) NavFrame.GoBack();
            else if (p.IsXButton2Pressed && NavFrame.CanGoForward) NavFrame.GoForward();
            else return;
            e.Handled = true;
        }), true);
        // When VALORANT starts, get out of the way: the window closes and the app carries on in the
        // tray. Only on the change to "game", so opening the window mid-match keeps it open.
        bool? wasGame = null;
        var t = new DispatcherTimer { Interval = TimeSpan.FromSeconds(2) };
        t.Tick += (_, _) =>
        {
            var game = Core.Status().S("state") is "game" or "recording";
            if (wasGame == false && game) { t.Stop(); Close(); }
            wasGame = game;
        };
        t.Start();
    }

    void TitleBar_PaneToggleRequested(TitleBar sender, object args) => NavView.IsPaneOpen = !NavView.IsPaneOpen;

    void TitleBar_BackRequested(TitleBar sender, object args) => NavFrame.GoBack();

    void NavView_SelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        var page = args.IsSettingsSelected ? typeof(SettingsPage)
            : (args.SelectedItem as NavigationViewItem)?.Tag as string == "matches" ? typeof(MatchesPage)
            : typeof(HomePage);
        NavFrame.Navigate(page);
    }
}
