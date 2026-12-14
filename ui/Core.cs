using System.Diagnostics;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ValorantClipper_UI;

/// The window talks to the tray core only through files in %APPDATA%\ValorantClipper:
/// it reads status.json and each match.json, and writes settings.json and commands\*.json.
public static class Core
{
    public static readonly string Data = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "ValorantClipper");
    static readonly JsonSerializerOptions Pretty = new() { WriteIndented = true };

    public static JsonObject Read(string path)
    {
        try { return JsonNode.Parse(File.ReadAllText(path)) as JsonObject ?? new(); } catch { return new(); }
    }

    public static JsonObject Status() => Read(Path.Combine(Data, "status.json"));
    public static JsonObject Settings() => Read(Path.Combine(Data, "settings.json"));

    public static void SaveSettings(JsonObject s) => WriteAtomic(Path.Combine(Data, "settings.json"), s.ToJsonString(Pretty));

    /// Queues a command for the core, e.g. Send("upload", ("id", id)).
    public static void Send(string cmd, params (string Key, JsonNode? Value)[] args)
    {
        var o = new JsonObject { ["cmd"] = cmd };
        foreach (var (k, v) in args) o[k] = v;
        var dir = Path.Combine(Data, "commands");
        Directory.CreateDirectory(dir);
        WriteAtomic(Path.Combine(dir, $"{DateTime.Now.Ticks}-{Guid.NewGuid():N}.json"), o.ToJsonString());
        EnsureRunning();
    }

    static void WriteAtomic(string path, string text)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        var tmp = path + ".tmp";
        File.WriteAllText(tmp, text);
        File.Move(tmp, path, true);
    }

    public static string ClipsDir => Settings()["clips_dir"]?.GetValue<string>() is { Length: > 0 } d ? d
        : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.MyVideos), "ValorantClipper");

    /// Every match folder (newest first) with its parsed match.json.
    public static List<(string Dir, JsonObject M)> Matches()
    {
        var root = ClipsDir;
        if (!Directory.Exists(root)) return [];
        return Directory.GetDirectories(root)
            .Where(d => File.Exists(Path.Combine(d, "match.json")) && !Deleted.Contains(d))
            .OrderByDescending(Path.GetFileName)
            .Select(d => (d, Read(Path.Combine(d, "match.json"))))
            .ToList();
    }

    /// Matches deleted from the window: hidden at once, while the core removes the files.
    static readonly HashSet<string> Deleted = new(StringComparer.OrdinalIgnoreCase);

    public static void Delete(string dir)
    {
        Deleted.Add(dir);
        Send("delete", ("id", Path.GetFileName(dir)));
    }

    /// The core lives one folder up (ui\ValorantClipper.UI.exe → ValorantClipper.exe).
    public static string CoreExe => Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "ValorantClipper.exe"));

    public static bool Running()
    {
        var pid = Status()["pid"]?.GetValue<int>() ?? 0;
        try { return pid > 0 && Process.GetProcessById(pid).ProcessName.Equals("ValorantClipper", StringComparison.OrdinalIgnoreCase); }
        catch { return false; }
    }

    public static void EnsureRunning()
    {
        if (Running() || !File.Exists(CoreExe)) return;
        try { Process.Start(new ProcessStartInfo(CoreExe, "--background") { UseShellExecute = false }); } catch { }
    }

    public static void Open(string target)
    {
        try { Process.Start(new ProcessStartInfo(target) { UseShellExecute = true }); } catch { }
    }

    public static string S(this JsonNode? n, string key) => n?[key] is JsonValue v && v.TryGetValue(out string? s) ? s ?? "" : "";
    public static double D(this JsonNode? n, string key) => n?[key] is JsonValue v && v.TryGetValue(out double d) ? d : 0;
    public static JsonArray A(this JsonNode? n, string key) => n?[key] as JsonArray ?? [];

    public static string Clock(double s) => s < 0 ? "" : $"{(int)Math.Round(s) / 60}:{(int)Math.Round(s) % 60:00}";
}
