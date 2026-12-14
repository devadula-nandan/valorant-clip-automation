//! User settings, JSON in %APPDATA%\ValorantClipper\settings.json (same file as the Python version).
use serde_json::{json, Map, Value};
use std::{fs, path::PathBuf};

pub const QUALITY: [(&str, u32); 3] = [("High", 19), ("Balanced", 23), ("Small files", 27)];
pub const PRIVACY: [&str; 3] = ["private", "unlisted", "public"];
pub const SLOW_SPEEDS: [&str; 3] = ["0.25", "0.5", "0.75"];
pub const CORNERS: [&str; 5] = ["Top center", "Top left", "Top right", "Bottom left", "Bottom right"];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub before: f64,
    pub after: f64,
    pub gap: f64,
    pub slowmo: bool,
    pub slow_speed: f64,
    pub slow_len: f64,
    pub quality: String,
    pub clips_dir: String,
    pub upload: bool,
    pub bulk_upload: bool,
    pub privacy: String,
    pub playlist: String,
    pub delete_after_upload: bool,
    pub keep_awake: bool,
    pub shutdown: bool,
    pub start_with_windows: bool,
    pub launch_game: bool,
    pub notifications: bool,
    pub quick_clip: bool,
    pub quick_secs: f64,
    pub overlay: bool,
    pub overlay_pos: String,
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir()).join("ValorantClipper")
}
pub fn data_dir() -> PathBuf { env_dir("APPDATA") }
pub fn cache_dir() -> PathBuf { env_dir("LOCALAPPDATA") }
fn path() -> PathBuf { data_dir().join("settings.json") }

impl Default for Settings {
    fn default() -> Self {
        let videos = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Videos").join("ValorantClipper");
        Settings {
            before: 5.0, after: 4.0, gap: 10.0, slowmo: false, slow_speed: 0.5, slow_len: 1.0,
            quality: "High".into(), clips_dir: videos.to_string_lossy().into(), upload: true, bulk_upload: false,
            privacy: "private".into(), playlist: "VALORANT".into(), delete_after_upload: true,
            keep_awake: true, shutdown: false, start_with_windows: true, launch_game: true, notifications: true,
            quick_clip: true, quick_secs: 30.0, overlay: true, overlay_pos: "Top center".into(),
        }
    }
}

fn num(v: Option<&Value>, d: f64, lo: f64, hi: f64) -> f64 {
    let x = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    };
    x.filter(|x| x.is_finite()).map(|x| x.clamp(lo, hi)).unwrap_or(d)
}
fn flag(v: Option<&Value>, d: bool) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|x| x != 0.0).unwrap_or(d),
        _ => d,
    }
}
fn text(v: Option<&Value>, d: &str) -> String {
    match v { Some(Value::String(s)) => s.clone(), _ => d.into() }
}

impl Settings {
    /// Any JSON object -> valid settings (unknown keys dropped, numbers clamped, bad values defaulted).
    pub fn from_json(m: &Map<String, Value>) -> Self {
        let d = Settings::default();
        let mut s = Settings {
            before: num(m.get("before"), d.before, 0.0, 30.0),
            after: num(m.get("after"), d.after, 0.0, 30.0),
            gap: num(m.get("gap"), d.gap, 0.0, 60.0),
            slowmo: flag(m.get("slowmo"), d.slowmo),
            slow_speed: num(m.get("slow_speed"), d.slow_speed, 0.25, 0.9),
            slow_len: num(m.get("slow_len"), d.slow_len, 0.2, 5.0),
            quality: text(m.get("quality"), &d.quality),
            clips_dir: text(m.get("clips_dir"), &d.clips_dir),
            upload: flag(m.get("upload"), d.upload),
            bulk_upload: flag(m.get("bulk_upload"), d.bulk_upload),
            privacy: text(m.get("privacy"), &d.privacy),
            playlist: text(m.get("playlist"), &d.playlist),
            delete_after_upload: flag(m.get("delete_after_upload"), d.delete_after_upload),
            keep_awake: flag(m.get("keep_awake"), d.keep_awake),
            shutdown: flag(m.get("shutdown"), d.shutdown),
            start_with_windows: flag(m.get("start_with_windows"), d.start_with_windows),
            launch_game: flag(m.get("launch_game"), d.launch_game),
            notifications: flag(m.get("notifications"), d.notifications),
            quick_clip: flag(m.get("quick_clip"), d.quick_clip),
            quick_secs: num(m.get("quick_secs"), d.quick_secs, 5.0, 120.0),
            overlay: flag(m.get("overlay"), d.overlay),
            overlay_pos: text(m.get("overlay_pos"), &d.overlay_pos),
        };
        if !QUALITY.iter().any(|q| q.0 == s.quality) { s.quality = d.quality; }
        if !PRIVACY.contains(&s.privacy.as_str()) { s.privacy = d.privacy; }
        if !CORNERS.contains(&s.overlay_pos.as_str()) { s.overlay_pos = d.overlay_pos; }
        if s.clips_dir.trim().is_empty() { s.clips_dir = d.clips_dir; }
        s
    }

    pub fn to_json(&self) -> Value {
        json!({
            "before": self.before, "after": self.after, "gap": self.gap, "slowmo": self.slowmo,
            "slow_speed": self.slow_speed, "slow_len": self.slow_len, "quality": self.quality,
            "clips_dir": self.clips_dir, "upload": self.upload, "bulk_upload": self.bulk_upload, "privacy": self.privacy,
            "playlist": self.playlist, "delete_after_upload": self.delete_after_upload,
            "keep_awake": self.keep_awake, "shutdown": self.shutdown,
            "start_with_windows": self.start_with_windows, "launch_game": self.launch_game,
            "notifications": self.notifications, "quick_clip": self.quick_clip, "quick_secs": self.quick_secs,
            "overlay": self.overlay, "overlay_pos": self.overlay_pos,
        })
    }

    pub fn crf(&self) -> u32 { QUALITY.iter().find(|q| q.0 == self.quality).map(|q| q.1).unwrap_or(19) }

    pub fn load() -> Self {
        fs::read(path()).ok()
            .and_then(|b| {
                let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b);   // tolerate a BOM (PowerShell writes one)
                serde_json::from_slice::<Value>(b).ok()
            })
            .and_then(|v| v.as_object().map(Settings::from_json))
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        fs::create_dir_all(data_dir())?;
        let tmp = path().with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&self.to_json()).unwrap())?;
        fs::rename(tmp, path())
    }
}

pub fn selftest() {
    let v: Value = serde_json::from_str(r#"{"before":"99","slowmo":1,"quality":"Ultra","junk":1,"gap":"x"}"#).unwrap();
    let s = Settings::from_json(v.as_object().unwrap());
    assert!(s.before == 30.0 && s.slowmo && s.quality == "High" && s.gap == 10.0);
    let back = Settings::from_json(s.to_json().as_object().unwrap());
    assert_eq!(back, s);
}

#[cfg(test)]
#[test]
fn settings() { selftest() }

static CURRENT: std::sync::Mutex<Option<Settings>> = std::sync::Mutex::new(None);

/// The live settings (the UI edits them, the engine reads them).
pub fn current() -> Settings {
    CURRENT.lock().unwrap().get_or_insert_with(Settings::load).clone()
}

/// Validate, store and save. Returns the cleaned settings.
pub fn set(s: Settings) -> Settings {
    let s = Settings::from_json(s.to_json().as_object().unwrap());
    *CURRENT.lock().unwrap() = Some(s.clone());
    let _ = s.save();
    s
}
