//! Keeping the computer awake while games play, and noticing when it slept anyway.
//!
//! A Mac that sleeps mid-run (this one: after 1 min idle) left workers hung: on wake
//! their Chrome would not start in 60 s, the network was not back, and slots stayed
//! silent for hours until the app was restarted (app logs, Nov 16-19).

use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Holds "no idle system sleep" while held (the display may still sleep). macOS:
/// `caffeinate -i -w <our pid>`, which also lets go by itself if the app dies.
#[derive(Default)]
pub struct Awake {
    child: Mutex<Option<Child>>,
}

impl Awake {
    /// Hold (true) or let go (false). Cheap to call again with the same value.
    pub fn set(&self, on: bool) {
        let mut c = self.child.lock().unwrap();
        // a caffeinate that ended by itself is not held
        if let Some(ch) = c.as_mut() {
            if !matches!(ch.try_wait(), Ok(None)) {
                *c = None;
            }
        }
        match (on, c.is_some()) {
            (true, false) => *c = spawn(),
            (false, true) => {
                if let Some(mut ch) = c.take() {
                    let _ = ch.kill();
                    let _ = ch.wait();
                }
            }
            _ => {}
        }
    }

    pub fn held(&self) -> bool {
        self.child.lock().unwrap().is_some()
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(target_os = "macos")]
fn spawn() -> Option<Child> {
    std::process::Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &std::process::id().to_string()])
        .spawn()
        .map_err(|e| tracing::warn!("caffeinate did not start: {e}"))
        .ok()
}

#[cfg(not(target_os = "macos"))]
fn spawn() -> Option<Child> {
    // not done yet on Windows / Linux (SetThreadExecutionState / systemd-inhibit)
    None
}

/// Notices a sleep: the wall clock moves on while asleep, `Instant` does not (macOS
/// counts it in uptime, which stops during sleep).
pub struct SleepWatch {
    wall: SystemTime,
    mono: Instant,
}

/// A jump this big between the two clocks is a sleep (a check is late by far less).
pub const SLEPT_AFTER: Duration = Duration::from_secs(60);

impl SleepWatch {
    pub fn new() -> Self {
        SleepWatch { wall: SystemTime::now(), mono: Instant::now() }
    }

    /// How long the computer slept since the last check, if it did.
    pub fn check(&mut self) -> Option<Duration> {
        self.check_at(SystemTime::now(), Instant::now())
    }

    fn check_at(&mut self, wall: SystemTime, mono: Instant) -> Option<Duration> {
        let w = wall.duration_since(self.wall).unwrap_or_default();
        let m = mono.duration_since(self.mono);
        self.wall = wall;
        self.mono = mono;
        let slept = w.saturating_sub(m);
        (slept >= SLEPT_AFTER).then_some(slept)
    }
}

impl Default for SleepWatch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wall_clock_jump_is_a_sleep_and_a_late_check_is_not() {
        let mut w = SleepWatch::new();
        let (wall, mono) = (w.wall, w.mono);
        // 5 s on both clocks: awake
        assert_eq!(w.check_at(wall + Duration::from_secs(5), mono + Duration::from_secs(5)), None);
        // a check 30 s late (a busy machine): still awake
        assert_eq!(w.check_at(wall + Duration::from_secs(40), mono + Duration::from_secs(40)), None);
        // 20 min on the wall clock, 5 s of uptime: slept ~20 min
        let slept = w.check_at(wall + Duration::from_secs(40 + 1200), mono + Duration::from_secs(45)).unwrap();
        assert_eq!(slept.as_secs(), 1195);
    }

    #[test]
    fn holds_and_lets_go() {
        let a = Awake::default();
        a.set(true);
        assert_eq!(a.held(), cfg!(target_os = "macos"));
        a.set(true);
        a.set(false);
        assert!(!a.held());
    }
}
