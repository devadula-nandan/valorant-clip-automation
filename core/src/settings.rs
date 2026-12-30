//! Settings: %APPDATA%\ValorantClipper\settings.json. The WinUI app writes it, the core reloads it
//! when its modified time changes. Unknown or bad values fall back to the defaults.
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Settings {
    // Clips
    pub before: f64,
    pub after: f64,
    pub gap: f64,
    pub slowmo: bool,
    pub slow_speed: f64,
    pub slow_len: f64,
    pub clip_deaths: bool,
    pub quick_clip: bool,
    pub quick_secs: f64,
    // Recording
    pub quality: String,
    pub clips_dir: String,
    pub keep_matches_days: u32,
    pub min_free_gb: u32,
    // YouTube
    /// false: one video per match, right after it. true: all of the day's matches as one video
    /// when VALORANT closes. Not uploading at all = YouTube not connected.
    pub bulk_upload: bool,
    pub privacy: String,
    pub playlist: String,
    pub delete_after_upload: bool,
    // Overlay and system
    pub overlay: String,
    pub overlay_pos: String,
    pub notifications: bool,
    pub keep_awake: bool,
    pub shutdown: bool,
    pub start_with_windows: bool,
    pub launch_game: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            before: 6.0, after: 3.0, gap: 8.0, slowmo: false, slow_speed: 0.5, slow_len: 1.0,
            clip_deaths: false, quick_clip: true, quick_secs: 30.0,
            quality: "High".into(), clips_dir: videos_dir().to_string_lossy().into(),
            keep_matches_days: 3, min_free_gb: 20,
            bulk_upload: false, privacy: "private".into(), playlist: "VALORANT".into(),
            delete_after_upload: false,
            overlay: "Minimal".into(), overlay_pos: "Left".into(), notifications: true, keep_awake: true,
            shutdown: false, start_with_windows: true, launch_game: true,
        }
    }
}

impl Settings {
    /// Clamps numbers and enums to what the rest of the app can handle.
    fn sanitize(mut self) -> Self {
        let d = Settings::default();
        let clamp = |v: f64, lo: f64, hi: f64, def: f64| if v.is_finite() { v.clamp(lo, hi) } else { def };
        self.before = clamp(self.before, 1.0, 30.0, d.before);
        self.after = clamp(self.after, 0.5, 15.0, d.after);
        self.gap = clamp(self.gap, 0.0, 30.0, d.gap);
        self.slow_speed = clamp(self.slow_speed, 0.25, 0.75, d.slow_speed);
        self.slow_len = clamp(self.slow_len, 0.5, 3.0, d.slow_len);
        self.quick_secs = clamp(self.quick_secs, 5.0, 120.0, d.quick_secs);
        self.min_free_gb = self.min_free_gb.clamp(2, 500);
        if !["High", "Balanced", "Small files"].contains(&self.quality.as_str()) { self.quality = d.quality; }
        if !["private", "unlisted", "public"].contains(&self.privacy.as_str()) { self.privacy = d.privacy; }
        if !["Full", "Minimal", "Off"].contains(&self.overlay.as_str()) { self.overlay = d.overlay; }
        if !["Left", "Right"].contains(&self.overlay_pos.as_str()) {
            self.overlay_pos = d.overlay_pos;
        }
        if self.clips_dir.trim().is_empty() { self.clips_dir = d.clips_dir; }
        self
    }

    /// Video bitrate in kbit/s for 1080p60.
    pub fn bitrate(&self) -> u32 {
        match self.quality.as_str() { "Small files" => 8_000, "Balanced" => 14_000, _ => 22_000 }
    }
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("ValorantClipper")
}
pub fn data_dir() -> PathBuf { env_dir("APPDATA") }
fn videos_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Videos").join("ValorantClipper")
}
fn path() -> PathBuf { data_dir().join("settings.json") }

/// Loads settings; writes the file with defaults when it does not exist yet.
/// Keeps every field that still has the right type, so one bad or old value (v1 wrote
/// "overlay": true) can't reset everything else to defaults.
fn parse(b: &[u8]) -> Settings {
    if let Ok(s) = serde_json::from_slice::<Settings>(b) { return s; }
    let Ok(serde_json::Value::Object(old)) = serde_json::from_slice(b) else { return Settings::default() };
    let mut cur = serde_json::to_value(Settings::default()).unwrap();
    for (k, v) in old {
        let prev = cur.get(&k).cloned();
        cur[&k] = v;
        if serde_json::from_value::<Settings>(cur.clone()).is_err() {
            match prev { Some(p) => cur[&k] = p, None => { cur.as_object_mut().unwrap().remove(&k); } }
        }
    }
    serde_json::from_value(cur).unwrap_or_default()
}

pub fn load() -> Settings {
    match fs::read(path()) {
        Ok(b) => parse(&b).sanitize(),
        Err(_) => {
            let s = Settings::default();
            save(&s);
            s
        }
    }
}

pub fn save(s: &Settings) {
    let _ = write_atomic(&path(), serde_json::to_vec_pretty(s).unwrap_or_default());
}

pub fn modified() -> Option<SystemTime> { fs::metadata(path()).and_then(|m| m.modified()).ok() }

/// Writes via a temp file and rename, so a reader never sees half a file.
pub fn write_atomic(p: &std::path::Path, data: impl AsRef<[u8]>) -> std::io::Result<()> {
    if let Some(dir) = p.parent() { fs::create_dir_all(dir)?; }
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_v1_file_keeps_upload_choices() {
        let v1 = br#"{"after": 4.0, "before": 10.0, "bulk_upload": false, "clips_dir": "C:\\Users\\x\\Videos\\ValorantClipper",
            "delete_after_upload": true, "gap": 20.0, "keep_awake": true, "launch_game": true, "notifications": true, "overlay": true,
            "overlay_pos": "Top center", "playlist": "VALORANT", "privacy": "private", "quality": "High", "quick_clip": false,
            "quick_secs": 30.0, "shutdown": true, "slow_len": 1.0, "slow_speed": 0.5, "slowmo": false, "start_with_windows": true, "upload": true}"#;
        let s = parse(v1).sanitize();
        assert_eq!((s.bulk_upload, s.delete_after_upload, s.shutdown, s.gap), (false, true, true, 20.0));
    }

    #[test]
    fn keeps_good_fields_from_v1() {
        let s = parse(br#"{"before": 10.0, "overlay": true, "delete_after_upload": true, "overlay_pos": "Top center"}"#).sanitize();
        assert_eq!((s.before, s.delete_after_upload, s.overlay.as_str(), s.overlay_pos.as_str()), (10.0, true, "Minimal", "Left"));
    }

    #[test]
    fn bad_values_fall_back() {
        let s: Settings = serde_json::from_str(r#"{"before": 999, "quality": "Ultra", "bulk_upload": true, "old_key": 1}"#).unwrap();
        let s = s.sanitize();
        assert_eq!(s.before, 30.0);
        assert_eq!(s.quality, "High");
        assert!(s.bulk_upload);
    }
}
