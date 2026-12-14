//! Own-kill detection from the killfeed (top right), on a small 5 fps strip ffmpeg sends us.
//!
//! VALORANT marks every killfeed row that involves you: your kills read "Me -> victim" with a
//! yellow tab and yellow-edged portrait on the left, at full row height. Teammates' kills have no
//! yellow; an assist shows your small icon (yellow, but half the row's height) beside the killer;
//! your deaths have the yellow on the right and an ally-coloured victim. The killfeed is global, so
//! this works the same whether you're alive or spectating.
//!
//! Measured on recorded matches: 16/16 own kills, 2/2 in a round with two, no teammate kills,
//! assists, deaths or duplicates.

pub const DET_FPS: f64 = 5.0;
pub const KW: usize = 520; // killfeed area at 1080p: right 520 px, rows 80..359
pub const KH: usize = 280;
pub const KY: usize = 80;
pub const FRAME_BYTES: usize = KW * KH * 3;
const PITCH: i32 = 39; // killfeed rows sit at y 96 + 39k (1080p)
const ROW0: i32 = 96 - KY as i32;
const VX: (usize, usize, usize) = (370, 446, 5); // victim name section (screen x 1770..1845)
const WX: (usize, usize, usize) = (200, 446, 6); // most of a row's width (screen x 1600..1845)

fn steps(r: (usize, usize, usize)) -> impl Iterator<Item = usize> { (r.0..r.1).step_by(r.2) }
fn count(r: (usize, usize, usize)) -> usize { (r.1 - r.0).div_ceil(r.2) }

/// Screen area (x, y, width, height) detection captures, scaled for any 16:9 screen.
pub fn region(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let s = h as f64 / 1080.0;
    let rw = ((KW as f64 * s).round() as u32) & !1;
    let rh = ((KH as f64 * s).round() as u32) & !1;
    (w - rw, (KY as f64 * s).round() as u32, rw, rh)
}

/// ffmpeg filtergraph piece: CPU frames of region() [src] -> KWxKH rgb24 strip [out].
pub fn strip_filter(src: &str, out: &str) -> String {
    format!("[{src}]scale={KW}:{KH},format=rgb24[{out}]")
}

type Px = (i32, i32, i32);
fn red((r, g, b): Px) -> bool { r > 120 && r - g > 60 && r - b > 60 } // enemy (victim)
fn ally((r, g, b): Px) -> bool { g > 120 && g - r > 35 && b > 80 } // ally (killer)
fn tab((r, g, b): Px) -> bool { r > 185 && g > 185 && b < 160 && (r + g) / 2 - b > 60 } // "you" yellow

/// [(y, victim-name signature)] of killfeed rows that are your kills.
pub fn own_rows(buf: &[u8]) -> Vec<(i32, Vec<u8>)> {
    let px = |x: usize, y: usize| -> Px {
        let i = (y * KW + x) * 3;
        (buf[i] as i32, buf[i + 1] as i32, buf[i + 2] as i32)
    };
    // A row line has the feed's red/ally colour across most of its width; names and weapon icons
    // (white) cover less than half, the gaps between rows have none.
    let need = count(WX) / 4;
    let rowline: Vec<bool> = (0..KH)
        .map(|y| steps(WX).filter(|&x| { let c = px(x, y); red(c) || ally(c) }).count() >= need)
        .collect();
    let mut out = Vec::new();
    let mut y = 0;
    while y < KH {
        if !rowline[y] {
            y += 1;
            continue;
        }
        let y0 = y;
        while y < KH && rowline[y] {
            y += 1;
        }
        let y1 = y - 1;
        if !(24..=40).contains(&(y1 - y0)) {
            continue; // not a row
        }
        let reds = steps(VX).map(|x| red(px(x, y0 + 2)) as usize + red(px(x, y0 + 3)) as usize).sum::<usize>();
        if reds < count(VX) {
            continue; // victim isn't an enemy
        }
        let d = y0 as i32 - ROW0;
        if (d - PITCH * (d as f64 / PITCH as f64).round() as i32).abs() > 4 {
            continue; // not on a row slot
        }
        // killer section: walk left from the victim section along a line above the text
        let (mut xg, mut xr) = (None, 0usize);
        for yy in [y0 + 2, y0 + 3] {
            let (mut x, mut in_ally, mut gap) = (445usize, false, 0);
            xg = None;
            while x > 0 {
                let c = px(x, yy);
                if !in_ally {
                    if ally(c) {
                        in_ally = true;
                        xg = Some(x);
                        xr = x;
                    }
                } else if ally(c) {
                    xg = Some(x);
                    gap = 0;
                } else {
                    gap += 1;
                    if gap > 14 {
                        break;
                    }
                }
                x -= 1;
            }
            if xg.is_some() {
                break;
            }
        }
        let Some(xg) = xg else { continue };
        let ys = y0 + 4..y1 - 3;
        let tabs = (xg.saturating_sub(170)..xg.saturating_sub(10))
            .map(|x| ys.clone().filter(|&yy| tab(px(x, yy))).count())
            .max()
            .unwrap_or(0);
        if tabs as f64 / ys.len() as f64 >= 0.8 {
            let sig = (xr + 6..KW.min(xr + 100))
                .map(|x| (y0 + 8..y1 - 7).filter(|&yy| { let (r, g, b) = px(x, yy); r.min(g).min(b) > 190 }).count() as u8)
                .collect();
            out.push((y0 as i32, sig));
        }
    }
    out
}

fn same(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len());
    let diff: i32 = (0..n).map(|i| (a[i] as i32 - b[i] as i32).abs()).sum();
    let tot: i32 = a[..n].iter().chain(&b[..n]).map(|&v| v as i32).sum();
    diff as f64 <= 0.35 * tot.max(1) as f64 / 2.0
}

#[derive(Debug)]
pub struct Track { pub y: i32, sig: Vec<u8>, pub missed: u32, pub hits: u32, born: u64 }

/// Feed strips in order; feed() returns how many of YOUR kills just appeared.
/// Rows only move up (old rows expire from the top) or vanish, so a row with no track at or just
/// below it is new; the victim-name signature tells rows apart. A kill counts once its row is seen
/// in CONFIRM frames in a row (0.6 s: rows stay ~5 s; a 2-frame rule miscounted twice in a live
/// match on brief look-alikes); a counted row's track survives 2 s unseen (overlays).
#[derive(Default)]
pub struct KillDetector { pub tracks: Vec<Track>, frame: u64 }

const KEEP: u32 = 2 * DET_FPS as u32;
/// A killfeed row stays up ~5 s (measured 4.9 s) unless rows slide up, and a new kill can only take
/// a slot after its row expired: so a row back in the same slot within this many frames of first
/// appearing is the same row, however its name reads, and a counted row's track lives at least
/// that long (live match: a death-cam background changed a row's name read after a 4-frame gap,
/// and a full-screen transition hid the feed for 2.6 s; both were counted twice).
const MIN_LIFE: u64 = 4 * DET_FPS as u64;
/// Frames a row must be seen in a row before it counts as a kill.
pub const CONFIRM: u32 = 3;

impl KillDetector {
    pub fn feed(&mut self, buf: &[u8]) -> usize {
        let mut new = 0;
        let mut used = vec![false; self.tracks.len()];
        let rows = own_rows(buf);
        let ys: Vec<i32> = rows.iter().map(|r| r.0).collect();
        for (y, sig) in rows {
            // Slid up a slot: always the same row (new rows only appear at the bottom), even if an
            // overlay over one slot changed how its name reads; it wins when its old slot is empty
            // now (the row above it expired). Same slot, seen last frame: the same row (a
            // replacement must fade in after the old one fades out; a fading row above can blur the
            // name). Same slot after a gap: only if the victim name matches.
            let slid = |i: usize, t: &Track| !used[i] && y + 6 < t.y && t.y <= y + 46;
            let m = self.tracks.iter().enumerate()
                .position(|(i, t)| slid(i, t) && !ys.iter().any(|&o| (o - t.y).abs() <= 6))
                .or_else(|| self.tracks.iter().enumerate().position(|(i, t)| {
                    slid(i, t) || (!used[i] && (y - t.y).abs() <= 6
                        && (t.missed == 0 || self.frame - t.born < MIN_LIFE || same(&sig, &t.sig)))
                }));
            match m {
                None => {
                    self.tracks.push(Track { y, sig, missed: 0, hits: 1, born: self.frame });
                    used.push(true);
                }
                Some(i) => {
                    let t = &mut self.tracks[i];
                    if t.hits < CONFIRM {
                        t.sig = sig; // keep the name read when confirmed
                    }
                    t.y = y;
                    t.missed = 0;
                    t.hits += 1;
                    used[i] = true;
                    new += (t.hits == CONFIRM) as usize;
                }
            }
        }
        for (t, u) in self.tracks.iter_mut().zip(&used) {
            if !u {
                t.missed += 1;
            }
        }
        let f = self.frame;
        self.tracks.retain(|t| if t.hits >= CONFIRM { t.missed < KEEP || f - t.born < MIN_LIFE } else { t.missed < 1 });
        self.frame += 1;
        new
    }
}

pub fn selftest() {
    type Row<'a> = (i32, &'a str, &'a str);
    fn strip(rows: &[Row]) -> Vec<u8> {
        let mut b: Vec<u8> = [60u8, 70, 75].repeat(KW * KH);
        let mut fill = |x0: usize, x1: usize, y0: usize, y1: usize, c: [u8; 3]| {
            for yy in y0..y1 {
                for x in x0..x1 {
                    b[(yy * KW + x) * 3..(yy * KW + x) * 3 + 3].copy_from_slice(&c);
                }
            }
        };
        for &(slot, kind, name) in rows {
            let y = (ROW0 + PITCH * slot) as usize;
            let (vic, kil) = if kind == "death" { ([100, 190, 165], [225, 90, 85]) } else { ([225, 90, 85], [100, 190, 165]) };
            fill(350, 450, y, y + 33, vic);
            fill(240, 350, y, y + 33, kil);
            fill(180, 240, y, y + 33, [150, 120, 110]);
            for (i, ch) in name.bytes().enumerate() {
                fill(360 + 9 * i, 360 + 9 * i + 2 + (ch % 4) as usize, y + 10, y + 24, [250, 250, 250]);
            }
            if kind == "own" || kind == "death" {
                fill(170, 180, y, y + 33, [230, 232, 120]);
            }
            if kind == "assist" {
                fill(160, 170, y + 8, y + 25, [230, 232, 120]);
            }
        }
        b
    }
    let ys = |r: Vec<(i32, Vec<u8>)>| r.into_iter().map(|x| x.0).collect::<Vec<_>>();
    assert_eq!(ys(own_rows(&strip(&[(0, "own", "abc")]))), vec![ROW0]);
    assert!(own_rows(&strip(&[(0, "mate", "abc"), (1, "assist", "xyz"), (2, "death", "q")])).is_empty());
    assert!(own_rows(&strip(&[])).is_empty());
    let mut seq = vec![strip(&[(0, "own", "abc")]); 3];
    seq.extend(vec![strip(&[]); 3]);
    seq.extend(vec![strip(&[(0, "own", "abc"), (1, "own", "zzzz")]); 2]);
    seq.extend(vec![strip(&[(0, "own", "zzzz")]); 2]);
    seq.extend(vec![strip(&[(1, "own", "q")]); 2]); // two-frame look-alike
    seq.push(strip(&[]));
    let mut d2 = KillDetector::default();
    let mut seq2 = vec![strip(&[(0, "own", "abc")]); 4];
    seq2.extend(vec![strip(&[]); 13]); // hidden 2.6 s (full-screen transition)
    seq2.extend(vec![strip(&[(0, "own", "wxyzwxyz")]); 4]); // same row, name reads differently
    assert_eq!(seq2.iter().map(|s| d2.feed(s)).sum::<usize>(), 1);
    let mut d = KillDetector::default();
    let got: Vec<usize> = seq.iter().map(|s| d.feed(s)).collect();
    assert_eq!(got, vec![0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
}

#[cfg(test)]
#[test]
fn detect() { selftest() }
