//! Finds the local player's kills (and deaths) in the killfeed, top right of the screen.
//!
//! Ported from Segra's ValorantIntegration.cs (https://github.com/Segergren/Segra, GPL-2.0),
//! by Segergren and contributors. Same rules:
//! - Every killfeed entry with the local player has a yellow outline round the player's portrait,
//!   found by colour, so the player's name is not needed.
//! - Kill: the yellow portrait is on the left (killer side) and the victim's name box is enemy red.
//!   Teamkills and the spike have the team's teal there.
//! - Death: the yellow portrait is on the right (victim side) with a teal name box and no killer
//!   portrait. Entries with the player on both sides (spike, Clove's ultimate) are skipped.
//! - Entries stay up about 5 s, new ones are added at the bottom and old ones move up. A kill entry
//!   is followed by the distance of its left edge from the right side of the screen.
//! - An entry counts after showing in 4 polls in a row (Killjoy's portrait and yellow scenery can
//!   show edges for a frame or two). A frame that is mostly yellow (a flash) is skipped.
//!
//! Positions are measured from the top right corner at 1080p and scaled by the screen height.

// Killfeed at 1080p: top of the first entry, distance between entries and how many rows are read
const ROW_TOP: f64 = 96.0;
const ROW_HEIGHT: f64 = 39.0;
const ROWS: usize = 5;
// Read area, measured from the right edge, wide enough for entries with two long names
pub const FEED_WIDTH: f64 = 800.0;
pub const FEED_TOP: f64 = 76.0;
pub const FEED_BOTTOM: f64 = 300.0;
// Yellow edges further from the right edge than this are the killer's portrait, closer than VICTIM_OFFSET the victim's
const KILLER_OFFSET: i32 = 134;
const VICTIM_OFFSET: i32 = 96;
// Victim's name box, left of the victim's portrait
const NAME_BOX_LEFT: f64 = 134.0;
const NAME_BOX_RIGHT: f64 = 80.0;

/// The crop of the screen the detector reads, for a screen of the given size: (x, y, w, h).
pub fn crop_rect(screen_w: u32, screen_h: u32) -> (u32, u32, u32, u32) {
    let scale = screen_h as f64 / 1080.0;
    let left = (screen_w as f64 - FEED_WIDTH * scale).max(0.0) as u32;
    let top = (FEED_TOP * scale) as u32;
    let h = ((FEED_BOTTOM - FEED_TOP) * scale) as u32;
    (left, top, screen_w - left, h)
}

#[derive(Clone, Copy, Debug, Default)]
struct FeedRow { killer_offset: i32, enemy_victim: bool, player_died: bool }

/// Reads one BGRA crop (from `crop_rect`). None when a yellow flash covers the feed.
fn read_feed(px: &[u8], width: usize, height: usize, scale: f64) -> Option<[FeedRow; ROWS]> {
    let mut yellow = vec![false; width * height];
    let mut count = 0;
    for (i, y) in yellow.iter_mut().enumerate() {
        let (b, g, r) = (px[i * 4] as i32, px[i * 4 + 1] as i32, px[i * 4 + 2] as i32);
        // Pale yellow; Killjoy's portrait is a deeper yellow with less blue
        if r >= 170 && g >= 170 && b >= 70 && g >= r - 15 && r.min(g) - b >= 50 {
            *y = true;
            count += 1;
        }
    }
    if count > yellow.len() / 25 { return None; }

    let mut killers = [0i32; ROWS];
    let mut victims = [false; ROWS];
    for x in 0..width {
        let offset = ((width - x) as f64 / scale) as i32;
        let mut y = 0;
        while y < height {
            if !yellow[y * width + x] { y += 1; continue; }
            let top = y;
            while y < height && yellow[y * width + x] { y += 1; }
            // A portrait edge spans most of the entry's height, assist icons are smaller
            let length = (y - top) as f64 / scale;
            let row_top = top as f64 / scale + FEED_TOP - ROW_TOP;
            let row = (row_top / ROW_HEIGHT).round();
            if !(20.0..=40.0).contains(&length) || row < 0.0 || row >= ROWS as f64
                || (row_top - row * ROW_HEIGHT).abs() > 4.0 { continue; }
            let row = row as usize;
            if offset > KILLER_OFFSET { killers[row] = killers[row].max(offset); }
            else if offset <= VICTIM_OFFSET { victims[row] = true; }
        }
    }

    let mut rows = [FeedRow::default(); ROWS];
    for (row, out) in rows.iter_mut().enumerate() {
        // Name box colour: red for an enemy, teal for the player's team
        let (mut red, mut teal, mut total) = (0, 0, 0);
        let base = ROW_TOP + row as f64 * ROW_HEIGHT - FEED_TOP;
        let (y0, y1) = (((base + 8.0) * scale) as i64, ((base + 26.0) * scale) as i64);
        let (x0, x1) = ((width as f64 - NAME_BOX_LEFT * scale) as i64, (width as f64 - NAME_BOX_RIGHT * scale) as i64);
        for y in y0.max(0)..y1.min(height as i64) {
            for x in x0.max(0)..x1 {
                let i = (y as usize * width + x as usize) * 4;
                let (b, g, r) = (px[i] as i32, px[i + 1] as i32, px[i + 2] as i32);
                if r >= 150 && r - g >= 60 && r - b >= 50 { red += 1; } else if g >= 120 && g - r >= 40 { teal += 1; }
                total += 1;
            }
        }
        // Long names fill most of the box with white text
        let enemy = red > teal && red * 20 >= total;
        let team = teal > red && teal * 20 >= total * 3;
        // The player on both sides is the spike or Clove's ultimate, not a death on the scoreboard
        *out = FeedRow { killer_offset: killers[row], enemy_victim: enemy, player_died: victims[row] && team && killers[row] == 0 };
    }
    Some(rows)
}

const LIFETIME: f64 = 5.25;
const DROPOUT: f64 = 1.0;
const STREAK: u32 = 4;

#[derive(Debug)]
struct Entry { offset: i32, row: usize, streak: u32, first: f64, last: f64, counted: bool }

/// Follows the player's entries through the feed. Times are seconds on any steady clock.
#[derive(Default)]
pub struct Tracker { kills: Vec<Entry>, deaths: Vec<Entry> }

pub struct Found { pub kills: Vec<f64>, pub deaths: Vec<f64> }

impl Tracker {
    /// Feeds one crop taken at `now`; returns the first-seen time of each newly counted kill/death.
    pub fn feed(&mut self, bgra: &[u8], width: usize, height: usize, screen_h: u32, now: f64) -> Found {
        let mut found = Found { kills: vec![], deaths: vec![] };
        let Some(rows) = read_feed(bgra, width, height, screen_h as f64 / 1080.0) else { return found };
        let mut seen_k = vec![false; self.kills.len()];
        let mut seen_d = vec![false; self.deaths.len()];
        for (row, r) in rows.iter().enumerate() {
            if r.killer_offset > 0 {
                let i = follow(&mut self.kills, &mut seen_k, row, r.killer_offset, now);
                let e = &mut self.kills[i];
                e.streak = if r.enemy_victim { e.streak + 1 } else { 0 };
                if !e.counted && e.streak >= STREAK {
                    e.counted = true;
                    found.kills.push(e.first);
                }
            }
            if r.player_died {
                let i = follow(&mut self.deaths, &mut seen_d, row, 0, now);
                let e = &mut self.deaths[i];
                e.streak += 1;
                if !e.counted && e.streak >= STREAK {
                    e.counted = true;
                    found.deaths.push(e.first);
                }
            }
        }
        for (e, s) in self.kills.iter_mut().zip(&seen_k) { if !s { e.streak = 0; } }
        for (e, s) in self.deaths.iter_mut().zip(&seen_d) { if !s { e.streak = 0; } }
        let gone = |e: &Entry| now - e.last > DROPOUT && now - e.first > LIFETIME;
        // A death entry that did not show in a row from its start was a new entry's flash in another row
        self.deaths.retain(|e| !(gone(e) || (!e.counted && e.streak == 0)));
        self.kills.retain(|e| !gone(e));
        found
    }
}

/// Finds the entry this row continues, or starts a new one. Entries only move up the feed.
fn follow(entries: &mut Vec<Entry>, seen: &mut Vec<bool>, row: usize, offset: i32, now: f64) -> usize {
    let alive = |e: &Entry| now - e.last <= DROPOUT || now - e.first <= LIFETIME;
    // Established (counted) entries first: a new entry's flash can show yellow in another row
    let mut pick = None;
    for (i, e) in entries.iter().enumerate() {
        if seen[i] || (e.offset - offset).abs() > 6 || row > e.row || !alive(e) { continue; }
        if pick.is_none_or(|p: usize| e.counted && !entries[p].counted) { pick = Some(i); }
    }
    // Yellow scenery left of an entry moves its left edge. A row only gets a new entry after the one
    // in it has moved up or expired, so a young entry in the same row is the same one.
    if pick.is_none() {
        pick = entries.iter().enumerate().position(|(i, e)| {
            !seen[i] && e.row == row && now - e.last <= DROPOUT && now - e.first <= LIFETIME - DROPOUT
        });
        if let Some(i) = pick { entries[i].offset = offset; }
    }
    let i = pick.unwrap_or_else(|| {
        entries.push(Entry { offset, row, streak: 0, first: now, last: now, counted: false });
        seen.push(false);
        entries.len() - 1
    });
    seen[i] = true;
    entries[i].row = row;
    entries[i].last = now;
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1080p crop with one killfeed entry in `row`: the player's yellow portrait edge at
    /// `edge` px from the right and a victim name box in `name` colour (BGR).
    fn frame(row: usize, edge: usize, name: [u8; 3]) -> (Vec<u8>, usize, usize) {
        let (_, _, w, h) = crop_rect(1920, 1080);
        let (w, h) = (w as usize, h as usize);
        let mut px = vec![40u8; w * h * 4];
        let top = (ROW_TOP + row as f64 * ROW_HEIGHT - FEED_TOP) as usize;
        let mut put = |x: usize, y: usize, c: [u8; 3]| { let i = (y * w + x) * 4; px[i..i + 3].copy_from_slice(&c); };
        for y in top + 4..top + 32 { put(w - edge, y, [90, 230, 235]); }
        for y in top + 8..top + 26 { for x in w - 134..w - 80 { put(x, y, name); } }
        (px, w, h)
    }

    #[test]
    fn counts_a_kill_after_four_polls_only() {
        let mut t = Tracker::default();
        let (px, w, h) = frame(0, 300, [60, 60, 220]);
        let n: usize = (0..3).map(|i| t.feed(&px, w, h, 1080, i as f64 * 0.25).kills.len()).sum();
        assert_eq!(n, 0);
        assert_eq!(t.feed(&px, w, h, 1080, 0.75).kills, vec![0.0]);
        // Same entry on later polls is not counted again
        assert!(t.feed(&px, w, h, 1080, 1.0).kills.is_empty());
    }

    #[test]
    fn ignores_teamkills_and_flashes() {
        let mut t = Tracker::default();
        let (px, w, h) = frame(1, 300, [200, 200, 40]); // teal victim: teamkill
        for i in 0..8 { assert!(t.feed(&px, w, h, 1080, i as f64 * 0.25).kills.is_empty()); }
        let flash = vec![120u8; w * h * 4].chunks(4).flat_map(|_| [90u8, 230, 235, 255]).collect::<Vec<_>>();
        for i in 0..8 { assert!(t.feed(&flash, w, h, 1080, i as f64 * 0.25).kills.is_empty()); }
    }
}
