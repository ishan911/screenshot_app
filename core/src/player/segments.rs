//! A run in segments: the opening, then later parts of the game reached by playing on
//! without shots for a while (a skip stretch) and shooting after. Every run used to
//! shoot from the first screen to its 5 minutes, so galleries showed only the opening.
//! Pure rules here; the play loop is `Session::play_segments` (mod.rs).

/// Shares of the play time (and of the pool): the opening, then the later segments.
pub const OPENING_SHARE: f32 = 0.4;
pub const LATER: usize = 3;
/// Of a later segment, the part played without shots before it shoots.
pub const SKIP_SHARE: f32 = 0.6;
/// The opening runs on until its first new shot plus this, up to OPENING_MAX_SHARE of the run.
pub const OPENING_AFTER_FIRST: u64 = 30;
pub const OPENING_MAX_SHARE: f32 = 0.6;

/// Ended by a segment's time, pool or dry spell: play goes on in the next segment.
pub const SEG_OVER: &str = "segment over";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegKind {
    Opening,
    /// play on without shots for a stretch, then shoot
    Skip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub kind: SegKind,
    /// its share of the play time and of the pool
    pub share: f32,
}

/// The opening and LATER skip segments sharing the rest evenly.
pub fn plan(opening_share: f32) -> Vec<Segment> {
    let opening = opening_share.clamp(0.1, 1.0);
    let mut out = vec![Segment { kind: SegKind::Opening, share: opening }];
    let rest = (1.0 - opening) / LATER as f32;
    if rest > 0.0 {
        out.extend((0..LATER).map(|_| Segment { kind: SegKind::Skip, share: rest }));
    }
    out
}

/// Seconds for the next segment: the time left split by the shares still to play (a
/// segment that ended early leaves its time to the ones after it).
pub fn slice(left_s: u64, shares_left: &[f32]) -> u64 {
    let sum: f32 = shares_left.iter().sum();
    match shares_left.first() {
        Some(s) if sum > 0.0 => (left_s as f32 * s / sum).round() as u64,
        _ => left_s,
    }
}

/// New shots a segment may take: its share of the pool (the last one: the rest of it).
pub fn pool_for(pool: u32, share: f32, last: bool) -> u32 {
    if last {
        u32::MAX
    } else {
        ((pool as f32 * share).ceil() as u32).max(1)
    }
}

/// The skip stretch of a later segment of `len_s` seconds.
pub fn skip_secs(len_s: u64) -> u64 {
    (len_s as f32 * SKIP_SHARE).round() as u64
}

/// The opening is over at its time, but not before its first new shot plus
/// OPENING_AFTER_FIRST (a slow game would leave with nothing), and always at
/// OPENING_MAX_SHARE of the run. No shot at all: the empty stop ends the run instead.
pub fn opening_over(elapsed_s: u64, opening_s: u64, first_shot_s: Option<u64>, run_s: u64) -> bool {
    if elapsed_s as f32 >= run_s as f32 * OPENING_MAX_SHARE {
        return true;
    }
    if elapsed_s < opening_s {
        return false;
    }
    first_shot_s.map(|t| elapsed_s >= t + OPENING_AFTER_FIRST).unwrap_or(false)
}

/// What a segment came to, for the log and the run summary.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SegReport {
    pub kind: &'static str,
    pub seconds: u64,
    pub skipped: u64,
    pub distinct: u32,
    pub ended: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_the_opening_and_three_later_parts() {
        let p = plan(OPENING_SHARE);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].kind, SegKind::Opening);
        assert!(p[1..].iter().all(|s| s.kind == SegKind::Skip));
        let shares: Vec<f32> = p.iter().map(|s| s.share).collect();
        // 300 s: 120 / 60 / 60 / 60
        assert_eq!(slice(300, &shares), 120);
        assert_eq!(slice(180, &shares[1..]), 60);
        assert_eq!(slice(60, &shares[3..]), 60);
        // the pool of 120: 48 / 24 / 24 / the rest
        assert_eq!(pool_for(120, shares[0], false), 48);
        assert_eq!(pool_for(120, shares[1], false), 24);
        assert_eq!(pool_for(120, shares[3], true), u32::MAX);
        assert_eq!(skip_secs(60), 36);
    }

    #[test]
    fn a_segment_that_ends_early_leaves_its_time_to_the_rest() {
        let shares = [0.2, 0.2, 0.2];
        // the opening ended at 60 s of 300: 240 left for three, 80 each
        assert_eq!(slice(240, &shares), 80);
        assert_eq!(slice(160, &shares[1..]), 80);
        assert_eq!(slice(80, &shares[2..]), 80);
    }

    #[test]
    fn the_opening_waits_for_its_first_shot_but_not_forever() {
        // at its time with a shot long before: over
        assert!(opening_over(120, 120, Some(30), 300));
        // a first shot late: 30 s more
        assert!(!opening_over(120, 120, Some(110), 300));
        assert!(opening_over(140, 120, Some(110), 300));
        // no shot yet: on (the empty stop ends a run with none)
        assert!(!opening_over(150, 120, None, 300));
        // never past 60% of the run
        assert!(opening_over(180, 120, None, 300));
        assert!(!opening_over(60, 120, Some(5), 300));
    }
}
