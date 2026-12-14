//! Follows VALORANT's own log (read-only): %LOCALAPPDATA%\VALORANT\Saved\Logs\ShooterGame.log.
//! Gives the game flow state (MainMenu, Pregame, InGame...), the map, round starts and ends and the
//! end of a match. Each game launch starts a new file; a shorter file means it was replaced.
use std::{
    fs::File, io::{Read, Seek, SeekFrom}, path::PathBuf,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The game flow moved to this state ("InGame", "MainMenu", ...).
    State(String),
    /// Map codename from the level being loaded, e.g. "Bonsai".
    Map(String),
    /// Buy phase of a new round started.
    RoundStart,
    /// The round with this 0-based index ended.
    RoundEnd(u32),
    /// The match finished ("Completed", "Surrendered", ...).
    MatchEnd(String),
}

pub fn parse(line: &str) -> Option<Event> {
    if let Some(i) = line.find("Transitioning from ") {
        let to = line[i..].split(" to ").nth(1)?;
        return Some(Event::State(word(to)));
    }
    if let Some(rest) = after(line, "Reconcile called with the current state: ") {
        return Some(Event::State(word(rest)));
    }
    if line.contains("Gameplay started at local time") {
        // "(server time 0.000000)" is the buy phase; ~30 s later the barriers drop.
        let t: f64 = line.rsplit("server time ").next()?.trim_end_matches([')', '\r', ' ']).parse().ok()?;
        return (t < 1.0).then_some(Event::RoundStart);
    }
    if let Some(rest) = after(line, "OnRoundEnded for round '") {
        let n = rest.split('\'').next()?.parse().ok()?;
        return Some(Event::RoundEnd(n));
    }
    if let Some(rest) = after(line, "Match Ended: Completion State: '") {
        return Some(Event::MatchEnd(rest.split('\'').next()?.to_string()));
    }
    if let Some(rest) = after(line, "/Game/Maps/") {
        let mut parts = rest.split('/');
        let (dir, file) = (parts.next()?, word(parts.next()?));
        if dir == file && !["Init", "Menu", "PregameV2", "Login"].contains(&dir) {
            return Some(Event::Map(dir.to_string()));
        }
    }
    None
}

fn after<'a>(line: &'a str, needle: &str) -> Option<&'a str> { line.find(needle).map(|i| &line[i + needle.len()..]) }

fn word(s: &str) -> String { s.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect() }

/// Display name for a map codename; unknown ones are shown as they are.
pub fn map_name(code: &str) -> String {
    let n = match code {
        "Ascent" => "Ascent", "Duality" => "Bind", "Triad" => "Haven", "Bonsai" => "Split", "Port" => "Icebox",
        "Foxtrot" => "Breeze", "Canyon" => "Fracture", "Pitt" => "Pearl", "Jam" => "Lotus", "Juliett" => "Sunset",
        "Infinity" => "Abyss", "Rook" => "Corrode", "Range" => "The Range",
        "HURM_Alley" => "District", "HURM_Yard" => "Piazza", "HURM_Bowl" => "Kasbah", "HURM_Helix" => "Drift",
        "HURM_HighTide" => "Glitch",
        other => other,
    };
    n.to_string()
}

pub struct Tail { path: PathBuf, offset: u64, partial: Vec<u8> }

impl Tail {
    /// Starts at the end of the current log. Returns the state the game is in now, if the log says.
    pub fn open() -> (Tail, Option<String>) {
        let path = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
            .join(r"VALORANT\Saved\Logs\ShooterGame.log");
        let mut t = Tail { path, offset: 0, partial: Vec::new() };
        let mut state = None;
        if let Ok(mut f) = t.file() {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            let from = len.saturating_sub(8 << 20);
            let mut buf = Vec::new();
            if f.seek(SeekFrom::Start(from)).is_ok() && f.read_to_end(&mut buf).is_ok() {
                for line in String::from_utf8_lossy(&buf).lines() {
                    if let Some(Event::State(s)) = parse(line) { state = Some(s); }
                }
            }
            t.offset = len;
        }
        (t, state)
    }

    fn file(&self) -> std::io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE: never get in the game's way.
        std::fs::OpenOptions::new().read(true).share_mode(7).open(&self.path)
    }

    /// New events since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        let Ok(mut f) = self.file() else { return vec![] };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset || f.seek(SeekFrom::Start(self.offset)).is_err() { return vec![]; }
        let mut buf = Vec::with_capacity((len - self.offset) as usize);
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() { return vec![]; }
        self.offset += buf.len() as u64;
        self.partial.extend_from_slice(&buf);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else { return vec![] };
        let done: Vec<u8> = self.partial.drain(..=end).collect();
        String::from_utf8_lossy(&done).lines().filter_map(parse).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_real_lines() {
        let p = |s| parse(s);
        assert_eq!(p("[2026.12.12-18.33.00:000][  1]LogGameFlowStateManager: Transitioning from TransitionToInGame to InGame"),
                   Some(Event::State("InGame".into())));
        assert_eq!(p("[..]LogGameFlowStateManager: Reconcile called with the current state: MainMenu. No action taken."),
                   Some(Event::State("MainMenu".into())));
        assert_eq!(p("[..]LogShooterGameState: Warning: Gameplay started at local time 0.023438 (server time 0.000000)"),
                   Some(Event::RoundStart));
        assert_eq!(p("[..]LogShooterGameState: Warning: Gameplay started at local time 30.070312 (server time 30.292187)"), None);
        assert_eq!(p("[..]LogShooterGameState: Warning: AShooterGameState::OnRoundEnded for round '4'"), Some(Event::RoundEnd(4)));
        assert_eq!(p("[..]LogShooterGameState: Match Ended: Completion State: 'Surrendered'. Winning Team: 'Red' (Attacker)"),
                   Some(Event::MatchEnd("Surrendered".into())));
        assert_eq!(p("[..]LogStreaming: /Game/Maps/Bonsai/Bonsai loaded"), Some(Event::Map("Bonsai".into())));
        assert_eq!(p("[..] /Game/Maps/Infinity/Infinity_Audio_Spatial"), None);
        assert_eq!(p("[..] /Game/Maps/Menu/MainMenuV2"), None);
        assert_eq!(map_name("Bonsai"), "Split");
    }
}
