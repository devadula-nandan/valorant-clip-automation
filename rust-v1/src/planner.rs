//! Turns kill times into clip windows. Pure logic, all times in epoch seconds.
//!
//! - A clip is `before` s before a kill to `after` s after it.
//! - Kills closer than `gap` seconds are one clip (a multi-kill), up to `max_len` s long.
//! - A clip never starts before the previous one ended (no repeated footage).
//! - A clip is released once no further kill can extend it and its end is safely recorded.

#[derive(Clone, Debug, PartialEq)]
pub struct Job { pub start: f64, pub end: f64, pub kills: Vec<f64> }

pub struct Planner {
    before: f64, after: f64, gap: f64, max_len: f64, settle: f64,
    pending: Option<(f64, Vec<f64>)>, // (start, kills)
    saved_end: f64,
}

impl Planner {
    pub fn new(before: f64, after: f64, gap: f64) -> Self {
        Planner { before, after, gap, max_len: 60.0, settle: 3.0, pending: None, saved_end: 0.0 }
    }

    /// Returns a finished clip, if this kill closed one.
    pub fn kill(&mut self, t: f64) -> Option<Job> {
        if let Some((start, kills)) = &mut self.pending {
            if t - kills.last().unwrap() <= self.gap && t + self.after - *start <= self.max_len {
                kills.push(t);
                return None;
            }
        }
        let done = self.flush();
        self.pending = Some(((t - self.before).max(self.saved_end), vec![t]));
        done
    }

    pub fn poll(&mut self, now: f64) -> Option<Job> {
        match &self.pending {
            Some((_, k)) if now >= k.last().unwrap() + self.gap.max(self.after + self.settle) => self.flush(),
            _ => None,
        }
    }

    pub fn flush(&mut self) -> Option<Job> {
        let (start, kills) = self.pending.take()?;
        self.saved_end = kills.last().unwrap() + self.after;
        Some(Job { start, end: self.saved_end, kills })
    }

    pub fn last_pending_kill(&self) -> Option<f64> { self.pending.as_ref().map(|p| *p.1.last().unwrap()) }

    /// Footage older than this is never needed again.
    pub fn keep_from(&self, now: f64) -> f64 {
        self.pending.as_ref().map(|p| p.0).unwrap_or(now - self.before - 2.0)
    }
}

pub fn selftest() {
    fn run(kills: &[f64], end: f64) -> Vec<(f64, f64)> {
        let (mut p, mut out, mut k) = (Planner::new(5.0, 4.0, 10.0), vec![], kills.to_vec());
        for i in 0..(end * 5.0) as usize {
            let now = i as f64 / 5.0;
            while !k.is_empty() && now >= k[0] {
                out.push(p.kill(k.remove(0)));
            }
            out.push(p.poll(now));
        }
        out.push(p.flush());
        out.into_iter().flatten().map(|j| (j.start, j.end)).collect()
    }
    assert_eq!(run(&[10., 15., 22., 60., 64.4], 100.), vec![(5., 26.), (55., 68.4)]);
    assert_eq!(run(&[10., 21.], 60.), vec![(5., 14.), (16., 25.)]);
    assert_eq!(run(&[10., 200., 270.], 400.), vec![(5., 14.), (195., 204.), (265., 274.)]);
    let clips = run(&(0..25).map(|i| i as f64 * 8.0).collect::<Vec<_>>(), 300.);
    assert!(clips.iter().all(|(s, e)| e - s <= 60.0) && clips.len() == 4, "{clips:?}");
    assert!(clips.windows(2).all(|w| w[0].1 <= w[1].0));
    let mut p = Planner::new(5.0, 4.0, 10.0);
    p.kill(10.0);
    assert!(p.poll(19.0).is_none());
    assert_eq!(p.poll(20.0), Some(Job { start: 5.0, end: 14.0, kills: vec![10.0] }));
    assert_eq!(Planner::new(5.0, 4.0, 10.0).keep_from(100.0), 93.0);
}

#[cfg(test)]
#[test]
fn planner() { selftest() }
