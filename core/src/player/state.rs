//! Is the play getting anywhere? What a human tester notices without thinking:
//! nothing I do changes anything (unresponsive), or I keep coming back to the same
//! two or three screens (a loop). From the game-testing research:
//! - TITAN: N actions with no progress -> reflect (one AI look), and a second
//!   round with still nothing -> end the run;
//! - TimeMachine / APE: a stall is recent states repeating with nothing new -> go
//!   back to a saved state (our checkpoint `backtrack`) before giving up.

use crate::shots;
use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Verdict {
    Fine,
    /// No progress for a while: one look by the AI (and a backtrack) before giving up.
    Escalate,
    /// The same 2-3 screens over and over with nothing new.
    Loop,
    /// One screen, and nothing changes it.
    Unresponsive,
}

/// Steps with no progress before the AI looks / before the run ends, and at least
/// this long (s). Mostly time: a step can take seconds (a key press) or a minute and
/// more (a hover sweep), and "nothing for two and a half minutes" is what a person
/// notices.
pub const ESCALATE_AFTER: u32 = 2;
pub const GIVE_UP_AFTER: u32 = 4;
pub const ESCALATE_SECS: u64 = 60;
pub const GIVE_UP_SECS: u64 = 150;
/// Recent steps whose screens are compared for a loop.
const RECENT: usize = 8;

#[derive(Default)]
pub struct Tracker {
    steps_without: u32,
    escalated: bool,
    recent: VecDeque<Vec<f32>>,
}

impl Tracker {
    /// One step done. `fp`: the screen's coarse fingerprint after it; `progress`: a
    /// new shot, a dialogue line or a screen never seen; `quiet_secs`: since the last
    /// progress.
    pub fn step(&mut self, fp: Option<Vec<f32>>, progress: bool, quiet_secs: u64) -> Verdict {
        if let Some(f) = fp {
            if self.recent.len() >= RECENT {
                self.recent.pop_front();
            }
            self.recent.push_back(f);
        }
        if progress {
            self.steps_without = 0;
            self.escalated = false;
            return Verdict::Fine;
        }
        self.steps_without += 1;
        if !self.escalated && self.steps_without >= ESCALATE_AFTER && quiet_secs >= ESCALATE_SECS {
            self.escalated = true;
            return Verdict::Escalate;
        }
        if self.escalated && self.steps_without >= GIVE_UP_AFTER && quiet_secs >= GIVE_UP_SECS {
            return match self.screens() {
                0 | 1 => Verdict::Unresponsive,
                2 | 3 => Verdict::Loop,
                // many different screens, none new: still exploring (a map)
                _ => Verdict::Fine,
            };
        }
        Verdict::Fine
    }

    pub fn steps_without(&self) -> u32 {
        self.steps_without
    }

    /// A fresh start (after a backtrack or a reload).
    pub fn reset(&mut self) {
        *self = Tracker::default();
    }

    /// Distinct screens among the recent steps.
    pub fn screens(&self) -> usize {
        let mut seen: Vec<&Vec<f32>> = Vec::new();
        for f in &self.recent {
            if !seen.iter().any(|s| shots::mean_diff(s, f) < 6.0) {
                seen.push(f);
            }
        }
        seen.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(v: f32) -> Option<Vec<f32>> {
        Some(vec![v; 576])
    }

    #[test]
    fn one_screen_that_never_changes_is_unresponsive() {
        let mut t = Tracker::default();
        let mut got = Vec::new();
        for i in 0..10u64 {
            got.push(t.step(fp(50.0), false, 40 * (i + 1)));
        }
        assert!(got.contains(&Verdict::Escalate));
        assert_eq!(*got.last().unwrap(), Verdict::Unresponsive);
    }

    #[test]
    fn two_screens_back_and_forth_is_a_loop() {
        let mut t = Tracker::default();
        let mut last = Verdict::Fine;
        for i in 0..10u64 {
            last = t.step(fp(if i % 2 == 0 { 20.0 } else { 200.0 }), false, 40 * (i + 1));
        }
        assert_eq!(last, Verdict::Loop);
    }

    #[test]
    fn progress_resets_and_quick_steps_are_not_judged() {
        let mut t = Tracker::default();
        for i in 0..20u64 {
            // fast steps with no progress: under the time floor, never a verdict
            assert_eq!(t.step(fp(50.0), false, i), Verdict::Fine);
        }
        // progress every other step never lets the count reach the limits
        let mut t = Tracker::default();
        for i in 0..10u64 {
            assert_eq!(t.step(fp(50.0), i % 2 == 0, 200), Verdict::Fine);
        }
    }

    #[test]
    fn many_screens_with_nothing_new_is_still_exploring() {
        let mut t = Tracker::default();
        let mut last = Verdict::Fine;
        for i in 0..10u64 {
            last = t.step(fp(i as f32 * 20.0), false, 30 * (i + 1));
        }
        assert_eq!(last, Verdict::Fine);
    }
}
