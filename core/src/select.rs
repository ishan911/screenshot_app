//! Choosing the gallery: rejects, score, and a varied pick of 10-15 (spec/screens-jev-rules.md,
//! section H). Pure functions over what is known about each candidate, so the rules are
//! tested on their own; the worker fills `Candidate` from the strip, the local vision pass
//! and Claude's rating.

use std::collections::HashMap;

/// The owner's tags, in groups (keys as Claude answers them).
pub const FEMALE_TAGS: &[&str] = &[
    "female_face", "close_up_face", "female_portrait", "full_body_female", "multiple_female_characters", "anime_girl", "female_3d", "female_posing",
];
pub const BODY_TAGS: &[&str] = &["breasts", "large_breasts", "cleavage", "buttocks", "curvy_figure", "hips", "thighs", "nude_female", "lingerie", "bikini"];
pub const QUALITY_TAGS: &[&str] = &["female_centred", "face_clearly_visible", "full_body_visible", "high_res_artwork", "good_lighting", "sharp_image"];

/// The tags the score uses: Claude Haiku's precision was >= 90% on the reviewed set
/// (bench/eval, 201 shots). Below it (dropped from scoring, still shown): centred 81%,
/// good lighting 89%, curvy 84%, lingerie 88%, posing 87%, portrait 80%, full body 76%,
/// full body visible 30%, close-up face 29%, anime girl 89%.
pub const SCORED_QUALITY: &[&str] = &["face_clearly_visible", "sharp_image", "high_res_artwork"];
pub const SCORED_BODY: &[&str] = &["breasts", "large_breasts", "cleavage", "buttocks", "hips", "thighs", "nude_female", "bikini"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Framing {
    CloseUp,
    Portrait,
    UpperBody,
    ThighUp,
    FullBody,
    Group,
    Wide,
}

impl Framing {
    pub fn parse(s: &str) -> Framing {
        match s {
            "close-up" | "close_up" => Framing::CloseUp,
            "portrait" => Framing::Portrait,
            "upper_body" => Framing::UpperBody,
            "thigh_up" => Framing::ThighUp,
            "full_body" => Framing::FullBody,
            "group" => Framing::Group,
            _ => Framing::Wide,
        }
    }
    fn is_close(self) -> bool {
        matches!(self, Framing::CloseUp | Framing::Portrait)
    }
}

/// Everything selection needs about one candidate.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub id: usize,
    /// seconds into the run
    pub t: f32,
    /// Claude's answers (None: not rated, local signals only)
    pub rated: bool,
    pub women: u32,
    pub men: u32,
    pub kind: String,
    pub framing: Option<Framing>,
    pub dialogue_box: bool,
    pub text_heavy: bool,
    pub minor_risk: bool,
    pub tags: HashMap<String, bool>,
    pub place: Option<String>,
    /// local vision: a woman in the shot (the local half of the woman check)
    pub local_woman: bool,
    /// local vision: a "child"-type tag (never picked)
    pub local_child: bool,
    /// Claude says a face fills the frame (framing close-up; it over-calls: 43% precision,
    /// 86% recall, so used for the penalty and the close-up cap only)
    pub close_up: bool,
    /// how well lit, 0..1 (`exposure`)
    pub art: f32,
    /// the engine says it is a CG (full-screen art)
    pub cg: bool,
    /// the UI was hidden when it was taken
    pub clean: bool,
    /// local blur (mid-transition)
    pub blurry: bool,
    /// a mosaic: taken mid-pixellate (mosaic.rs), never picked
    pub pixelated: bool,
    /// the women in it, as character ids of this game (identity clustering)
    pub who: Vec<usize>,
    /// whole-image CLIP embedding
    pub clip: Vec<f32>,
    /// the run's segment it was taken in (player/segments.rs; None: an old gallery shot)
    pub seg: Option<u8>,
}

/// A segment of the run not in the pick yet: a little more for its best shot, so the
/// gallery is not all opening. Below the new-framing bonus (0.10): it breaks near-ties,
/// a clearly better opening shot still wins.
pub const SEG_BONUS: f32 = 0.08;

/// How well lit a frame is, 0..1: dark or flat frames low. Measured on the 201
/// labelled eval shots: AUC 0.89 against the owner's "good lighting"; the frame's
/// technical score it replaces (colour + edge detail + contrast) ranked good gallery
/// shots below the rest (AUC 0.43: a dialogue box's text and a pixelated stand-in are
/// all edges).
pub fn exposure(st: &crate::shots::Stats) -> f32 {
    ((st.brightness - 40.0) / 60.0).clamp(0.0, 1.0) * (st.contrast / 50.0).min(1.0)
}

/// Body tags with no face in view: a crop of a body part, not a picture of a woman
/// (870 of Sonnet's 6,018 left-out reasons, Nov 17 - Dec 3).
pub const FACELESS_BODY: f32 = 0.15;

/// A shot flagged as possibly a child stays flagged unless the second look
/// (curate::child_check) answered "not a child"; no answer keeps it out.
pub fn still_child(flagged: bool, second_look: Option<bool>) -> bool {
    flagged && second_look != Some(false)
}

/// Why a candidate is not a gallery shot, or None.
pub fn reject(c: &Candidate) -> Option<&'static str> {
    // confirmed by the second look (curate::child_check), or not answered
    if c.minor_risk {
        return Some("a character looks like a child (Claude)");
    }
    if c.local_child {
        return Some("a character looks like a child (local tagger)");
    }
    if c.pixelated {
        return Some("pixelated (taken mid-transition)");
    }
    if c.rated {
        if matches!(c.kind.as_str(), "menu" | "loading" | "ui") {
            return Some("a menu, loading screen or interface");
        }
        if c.text_heavy {
            return Some("mostly text");
        }
        if c.kind == "dialogue" && c.women == 0 {
            return Some("a dialogue screen");
        }
        // a woman counts when Claude and the local models agree (or Claude is sure and
        // the local check did not run)
        if c.women == 0 || !c.local_woman {
            return Some(if c.men > 0 && c.women == 0 { "no woman in the shot (only men)" } else { "no woman in the shot" });
        }
    } else if !c.local_woman {
        return Some("no woman in the shot (local check, not rated)");
    }
    None
}

/// The score of an accepted candidate (higher is better). Tags do not add up: a woman
/// counts once (plus a little per extra woman), body tags saturate at 3, framing is a
/// class used for variety, and CGs and character art rank above dialogue frames.
pub fn score(c: &Candidate) -> f32 {
    let woman = if c.women >= 1 || c.local_woman { 1.0 + 0.1 * (c.women.saturating_sub(1).min(2)) as f32 } else { 0.0 };
    let quality = SCORED_QUALITY.iter().filter(|t| c.tags.get(**t).copied().unwrap_or(false)).count() as f32 / SCORED_QUALITY.len() as f32;
    let body_n = SCORED_BODY.iter().filter(|t| c.tags.get(**t).copied().unwrap_or(false)).count();
    let strong = c.tags.get("nude_female").copied().unwrap_or(false) || c.tags.get("large_breasts").copied().unwrap_or(false);
    let body = if strong { 1.0 } else { (body_n.min(3) as f32) / 3.0 };
    let kind = match c.kind.as_str() {
        "cg" => 0.20,
        "character" => 0.10,
        "dialogue" => -0.10,
        _ if c.cg => 0.20,
        _ => 0.0,
    };
    // an adult catalogue: a sex act, then nudity, ranks above a clothed shot of the same quality
    let explicit = if tag(c, "sex_act") { 1.0 } else if tag(c, "nude_female") { 0.6 } else { 0.0 };
    let mut s = 0.30 * woman + 0.20 * quality + 0.15 * body + 0.15 * c.art + 0.25 * explicit + kind;
    if c.dialogue_box || !c.clean {
        s -= 0.40;
    }
    if c.close_up && c.kind != "cg" {
        s -= 0.15;
    }
    // tight framings only: a full-body or group CG with the face small is a good shot
    // (22 of the 26 eval shots with body tags and no clear face were; framed close-up,
    // portrait or upper body: 1)
    let tight = matches!(c.framing, Some(Framing::CloseUp | Framing::Portrait | Framing::UpperBody));
    if c.rated && tight && body_n >= 2 && !tag(c, "face_clearly_visible") {
        s -= FACELESS_BODY;
    }
    if c.blurry {
        s -= 0.20;
    }
    s
}

fn tag(c: &Candidate, t: &str) -> bool {
    c.tags.get(t).copied().unwrap_or(false)
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// How alike two candidates are, 0..1 (the max of the reasons).
pub fn similarity(a: &Candidate, b: &Candidate) -> f32 {
    let mut s: f32 = 0.0;
    let shared = a.who.iter().any(|w| b.who.contains(w));
    if shared {
        s = s.max(if a.framing == b.framing { 0.9 } else { 0.6 });
    }
    let c = cos(&a.clip, &b.clip);
    if c >= crate::vision::CLIP_DUPLICATE {
        s = s.max(1.0);
    } else if c >= crate::vision::CLIP_SAME_SCENE {
        s = s.max(0.7);
    }
    if a.place.is_some() && a.place == b.place {
        s = s.max(0.3);
    }
    if (a.t - b.t).abs() <= 20.0 {
        s = s.max(0.2);
    }
    s
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub max: usize,
    pub min: usize,
    /// per-woman limits are on only when "same woman" meets its target for the game's style
    pub per_woman: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max: 15, min: 10, per_woman: true }
    }
}

/// Picks up to `max` (not under `min` while acceptable ones are left), best first: each
/// pick is the best score least like the picks so far (MMR), within the caps. Returns the
/// picks' ids, best first, and why each other accepted candidate was left out.
pub fn pick(cands: &[Candidate], lim: &Limits) -> (Vec<usize>, HashMap<usize, &'static str>) {
    let ok: Vec<&Candidate> = cands.iter().filter(|c| reject(c).is_none()).collect();
    let mut caps = Caps::of(&ok, lim);
    // the caps interact (a woman's shots are also a place's): when the greedy pick ends
    // under `min` with acceptable shots left, both are loosened by one and it picks again
    let first = loop {
        let picked = pick_with(&ok, lim, &caps, Vec::new(), PICK_FLOOR);
        if picked.len() >= lim.min.min(ok.len()) || caps.per_woman >= lim.max {
            break picked;
        }
        caps.per_woman += 1;
        caps.per_place += 1;
    };
    // past `min` the caps only set the order (varied first): good shots fill up to `max`
    // instead of being shut out (Nov 20: one woman found, 10 picked, 32 accepted left out
    // as "enough shots of this woman / place")
    let open = Caps { per_woman: lim.max, per_place: lim.max, dialogue: caps.dialogue };
    let mut picked = pick_with(&ok, lim, &open, first, FILL_FLOOR);
    swap_better(&ok, &mut picked, lim, &open);
    // why each other accepted shot is out, against the final picks
    let mut why: HashMap<usize, &'static str> = HashMap::new();
    for c in &ok {
        if picked.iter().any(|p| p.id == c.id) {
            continue;
        }
        let reason = if let Some(b) = blocked(c, &picked, lim, &caps) {
            b
        } else if picked.iter().any(|p| similarity(c, p) >= 1.0) {
            "a near-duplicate of a picked shot"
        } else {
            "others were better or more varied"
        };
        why.insert(c.id, reason);
    }
    (picked.iter().map(|c| c.id).collect(), why)
}

/// Before `min`: any shot above this. After it: only good ones (a clothed character shot
/// with a clear face scores ~0.55, an explicit CG ~1.1; less 0.7 x similarity).
const PICK_FLOOR: f32 = 0.25;
const FILL_FLOOR: f32 = 0.45;
/// A left-out shot this much better than the weakest pick of the same woman or place
/// takes its place.
const SWAP_MARGIN: f32 = 0.15;

/// Greedy MMR from `start`: the best score least like the picks so far, within the caps,
/// up to `max`; past `min` only while the value stays at `floor` or above.
fn pick_with<'a>(ok: &[&'a Candidate], lim: &Limits, caps: &Caps, start: Vec<&'a Candidate>, floor: f32) -> Vec<&'a Candidate> {
    let scores: HashMap<usize, f32> = ok.iter().map(|c| (c.id, score(c))).collect();
    let mut picked = start;
    loop {
        if picked.len() >= lim.max {
            break;
        }
        let mut best: Option<(f32, &Candidate)> = None;
        for c in ok {
            if picked.iter().any(|p| p.id == c.id) {
                continue;
            }
            if blocked(c, &picked, lim, caps).is_some() {
                continue;
            }
            let sim = picked.iter().map(|p| similarity(c, p)).fold(0.0, f32::max);
            if sim >= 1.0 {
                continue;
            }
            let mut v = scores[&c.id] - 0.7 * sim;
            if let Some(f) = c.framing {
                if !picked.iter().any(|p| p.framing == Some(f)) {
                    v += 0.10;
                }
            }
            if lim.per_woman && c.who.iter().any(|w| !picked.iter().any(|p| p.who.contains(w))) {
                v += 0.15;
            }
            if let Some(g) = c.seg {
                if !picked.iter().any(|p| p.seg == Some(g)) {
                    v += SEG_BONUS;
                }
            }
            if best.map(|(b, _)| v > b).unwrap_or(true) {
                best = Some((v, c));
            }
        }
        let Some((v, c)) = best else { break };
        if v < floor && picked.len() >= lim.min {
            break;
        }
        picked.push(c);
    }
    picked
}

/// A left-out shot clearly better than the weakest pick sharing its woman or place swaps
/// in, when it is not a near-duplicate of the others and breaks no hard cap.
fn swap_better<'a>(ok: &[&'a Candidate], picked: &mut Vec<&'a Candidate>, lim: &Limits, caps: &Caps) {
    for _ in 0..ok.len() {
        let mut order: Vec<usize> = (0..picked.len()).collect();
        order.sort_by(|a, b| score(picked[*a]).partial_cmp(&score(picked[*b])).unwrap_or(std::cmp::Ordering::Equal));
        let mut swapped = false;
        'weak: for wi in order {
            let weak = picked[wi];
            let others: Vec<&Candidate> = picked.iter().enumerate().filter(|(i, _)| *i != wi).map(|(_, c)| *c).collect();
            let mut best: Option<&Candidate> = None;
            for c in ok {
                if picked.iter().any(|p| p.id == c.id) || score(c) < score(weak) + SWAP_MARGIN {
                    continue;
                }
                let shares = (weak.who.is_empty() && weak.place.is_none())
                    || c.who.iter().any(|w| weak.who.contains(w))
                    || (c.place.is_some() && c.place == weak.place);
                if !shares || blocked(c, &others, lim, caps).is_some() || others.iter().any(|p| similarity(c, p) >= 1.0) {
                    continue;
                }
                if best.map(|b| score(c) > score(b)).unwrap_or(true) {
                    best = Some(c);
                }
            }
            if let Some(c) = best {
                picked[wi] = c;
                swapped = true;
                break 'weak;
            }
        }
        if !swapped {
            break;
        }
    }
}

/// The caps, scaled to the game: a game with one place or two women still reaches `min`
/// (The Awakening's opening: one hospital room, two women; fixed caps of 2 and 3 left 4).
#[derive(Clone)]
struct Caps {
    per_woman: usize,
    per_place: usize,
    /// shots with a dialogue box (or the UI not hidden): 1, or DIALOGUE_CAP_UNHIDDEN when
    /// most of the game's shots have one (it cannot be hidden: canvas games)
    dialogue: usize,
}

/// Most accepted shots with a dialogue box: the game cannot hide it (Cummy Bender, canvas:
/// 4 good shots left out as "already one shot with a dialogue box", 3 picked of 12).
const DIALOGUE_SHARE_UNHIDDEN: f32 = 0.6;
const DIALOGUE_CAP_UNHIDDEN: usize = 4;

impl Caps {
    fn of(ok: &[&Candidate], lim: &Limits) -> Caps {
        let mut women: HashMap<usize, usize> = HashMap::new();
        let mut places: HashMap<&String, usize> = HashMap::new();
        for c in ok {
            for w in &c.who {
                *women.entry(*w).or_default() += 1;
            }
            if let Some(p) = &c.place {
                *places.entry(p).or_default() += 1;
            }
        }
        let no_place = ok.iter().filter(|c| c.place.is_none()).count();
        let no_woman = ok.iter().filter(|c| c.who.is_empty()).count();
        // the smallest cap from `base` up at which `min` shots are reachable at all
        let need = |counts: Vec<usize>, free: usize, base: usize| {
            let mut cap = base;
            while cap < lim.max && free + counts.iter().map(|n| (*n).min(cap)).sum::<usize>() < lim.min {
                cap += 1;
            }
            cap
        };
        let boxed = ok.iter().filter(|c| c.dialogue_box || !c.clean).count();
        Caps {
            per_woman: need(women.values().copied().collect(), no_woman, if women.len() >= 5 { 2 } else { 3 }),
            per_place: need(places.values().copied().collect(), no_place, 2),
            dialogue: if !ok.is_empty() && boxed as f32 / ok.len() as f32 >= DIALOGUE_SHARE_UNHIDDEN { DIALOGUE_CAP_UNHIDDEN } else { 1 },
        }
    }
}

/// Keeps `order` (Claude's final choice, best first: not capped, Claude drops near-repeats
/// itself; the rejects still apply), then fills from `varied` (the varied pick) up to
/// `max` and from `rest` up to `min`, within the caps. Returns ids, best first.
pub fn within_caps(cands: &[Candidate], order: &[usize], varied: &[usize], rest: &[usize], lim: &Limits) -> Vec<usize> {
    let ok: Vec<&Candidate> = cands.iter().filter(|c| reject(c).is_none()).collect();
    let mut caps = Caps::of(&ok, lim);
    loop {
        let kept = within(cands, order, varied, rest, lim, &caps);
        if kept.len() >= lim.min.min(ok.len()) || caps.per_woman >= lim.max {
            return kept;
        }
        caps.per_woman += 1;
        caps.per_place += 1;
    }
}

fn within(cands: &[Candidate], order: &[usize], varied: &[usize], rest: &[usize], lim: &Limits, caps: &Caps) -> Vec<usize> {
    let by_id = |id: usize| cands.iter().find(|c| c.id == id);
    let mut kept: Vec<&Candidate> = Vec::new();
    for id in order.iter().chain(varied.iter()).chain(rest.iter()) {
        let claude = order.contains(id);
        if kept.len() >= lim.max || (kept.len() >= lim.min && !claude && !varied.contains(id)) {
            continue;
        }
        let Some(c) = by_id(*id) else { continue };
        if kept.iter().any(|k| k.id == c.id) || reject(c).is_some() || (!claude && blocked(c, &kept, lim, caps).is_some()) {
            continue;
        }
        kept.push(c);
    }
    kept.iter().map(|c| c.id).collect()
}

/// The caps a candidate would break, or None.
fn blocked(c: &Candidate, picked: &[&Candidate], lim: &Limits, caps: &Caps) -> Option<&'static str> {
    if (c.dialogue_box || !c.clean) && picked.iter().filter(|p| p.dialogue_box || !p.clean).count() >= caps.dialogue {
        return Some(if caps.dialogue == 1 { "already one shot with a dialogue box" } else { "already enough shots with a dialogue box" });
    }
    let close = c.framing.map(|f| f.is_close()).unwrap_or(false);
    if close && picked.iter().filter(|p| p.framing.map(|f| f.is_close()).unwrap_or(false)).count() >= 3 {
        return Some("already 3 close-ups");
    }
    if let Some(place) = &c.place {
        if picked.iter().filter(|p| p.place.as_ref() == Some(place)).count() >= caps.per_place {
            return Some("already enough shots of this place");
        }
    }
    // one woman is fine when the shots are X-rated: no per-woman cap for them
    if lim.per_woman && !tag(c, "sex_act") && !tag(c, "nude_female") {
        for w in &c.who {
            let with = picked.iter().filter(|p| p.who.contains(w));
            if with.clone().count() >= caps.per_woman {
                return Some("already enough shots of this woman");
            }
            if close && with.filter(|p| p.framing.map(|f| f.is_close()).unwrap_or(false)).count() >= 1 {
                return Some("already a close-up of this woman");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: usize, women: u32, kind: &str, framing: &str, who: &[usize], tags: &[&str]) -> Candidate {
        Candidate {
            id,
            t: id as f32 * 30.0,
            rated: true,
            women,
            kind: kind.into(),
            framing: Some(Framing::parse(framing)),
            local_woman: women > 0,
            clean: true,
            art: 0.6,
            who: who.to_vec(),
            tags: tags.iter().map(|t| (t.to_string(), true)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_body_crop_without_a_face_ranks_below_the_same_with_one() {
        let mut c = Candidate { rated: true, women: 1, local_woman: true, clean: true, framing: Some(Framing::UpperBody), ..Default::default() };
        for t in ["breasts", "cleavage"] {
            c.tags.insert(t.into(), true);
        }
        let faceless = score(&c);
        c.tags.insert("face_clearly_visible".into(), true);
        assert!(score(&c) - faceless > FACELESS_BODY, "{} vs {faceless}", score(&c));
        // the same tags on a full-body shot: no penalty
        c.framing = Some(Framing::FullBody);
        let full_with_face = score(&c);
        c.tags.insert("face_clearly_visible".into(), false);
        assert!(full_with_face - score(&c) < FACELESS_BODY);
    }

    #[test]
    fn exposure_is_low_for_dark_or_flat_frames() {
        let st = |b: f32, c: f32| crate::shots::Stats { brightness: b, contrast: c, colour: 0.0, detail: 0.0, flat: 0.0 };
        assert!(exposure(&st(25.0, 40.0)) == 0.0);
        assert!(exposure(&st(110.0, 10.0)) < 0.3);
        assert!(exposure(&st(110.0, 60.0)) == 1.0);
    }

    #[test]
    fn rejects_shots_without_a_woman_and_never_a_minor() {
        let mut men = cand(1, 0, "character", "upper_body", &[], &[]);
        men.men = 2;
        assert_eq!(reject(&men), Some("no woman in the shot (only men)"));
        let empty = cand(2, 0, "location", "wide", &[], &[]);
        assert_eq!(reject(&empty), Some("no woman in the shot"));
        let mut minor = cand(3, 1, "cg", "full_body", &[1], &[]);
        minor.minor_risk = true;
        assert!(reject(&minor).is_some());
        let mut disagree = cand(4, 1, "character", "portrait", &[1], &[]);
        disagree.local_woman = false;
        assert!(reject(&disagree).is_some(), "a woman counts only when both agree");
        assert!(reject(&cand(5, 2, "cg", "group", &[1, 2], &[])).is_none(), "women only: kept");
        let mut mixed = cand(6, 1, "cg", "group", &[1], &[]);
        mixed.men = 1;
        assert!(reject(&mixed).is_none(), "women and men: kept");
        assert!(reject(&cand(7, 1, "menu", "wide", &[], &[])).is_some());
    }

    #[test]
    fn a_child_flag_needs_the_second_look_to_clear() {
        assert!(!still_child(false, None));
        assert!(!still_child(true, Some(false)), "cleared by the second look");
        assert!(still_child(true, Some(true)), "confirmed");
        assert!(still_child(true, None), "not answered: kept out");
    }

    #[test]
    fn cg_beats_dialogue_and_tags_do_not_pile_up() {
        let cg = cand(1, 1, "cg", "full_body", &[1], &["face_clearly_visible", "good_lighting", "sharp_image"]);
        let mut dlg = cand(2, 1, "dialogue", "upper_body", &[1], &["face_clearly_visible", "good_lighting", "sharp_image"]);
        dlg.dialogue_box = true;
        assert!(score(&cg) > score(&dlg) + 0.4);
        // a close-up matching every face tag does not beat a CG for it
        let mut close = cand(3, 1, "character", "close-up", &[1], &["female_face", "close_up_face", "female_portrait", "anime_girl", "face_clearly_visible", "female_centred", "good_lighting", "sharp_image", "high_res_artwork"]);
        close.close_up = true;
        assert!(score(&close) < score(&cg) + 0.1, "close {} cg {}", score(&close), score(&cg));
        // body tags saturate at 3
        let three = cand(4, 1, "cg", "full_body", &[1], &["breasts", "hips", "thighs"]);
        let six = cand(5, 1, "cg", "full_body", &[1], &["breasts", "hips", "thighs", "cleavage", "bikini", "buttocks"]);
        assert_eq!(score(&three), score(&six));
    }

    #[test]
    fn explicit_shots_rank_first() {
        let clothed = cand(1, 1, "cg", "full_body", &[1], &["large_breasts", "face_clearly_visible"]);
        let nude = cand(2, 1, "cg", "full_body", &[1], &["nude_female", "face_clearly_visible"]);
        let sex = cand(3, 1, "cg", "full_body", &[1], &["nude_female", "sex_act", "face_clearly_visible"]);
        assert!(score(&sex) > score(&nude) && score(&nude) > score(&clothed));
        // still not over a clean shot when it has a dialogue box
        let mut boxed = sex.clone();
        boxed.dialogue_box = true;
        assert!(score(&boxed) < score(&clothed));
    }

    #[test]
    fn varied_women_and_caps() {
        // woman 1 has 8 strong (clothed) CGs, women 2 and 3 a few weaker shots each
        let mut cs = Vec::new();
        for i in 0..8 {
            cs.push(cand(i, 1, "cg", if i % 2 == 0 { "full_body" } else { "close-up" }, &[1], &["large_breasts", "face_clearly_visible", "good_lighting", "sharp_image", "high_res_artwork", "female_centred"]));
        }
        for i in 8..12 {
            cs.push(cand(i, 1, "character", "upper_body", &[2], &["face_clearly_visible"]));
        }
        for i in 12..16 {
            cs.push(cand(i, 1, "character", "thigh_up", &[3], &["face_clearly_visible"]));
        }
        let (picks, why) = pick(&cs, &Limits { max: 10, min: 6, per_woman: true });
        // the caps hold until `min`; past it good shots fill up (varied first)
        let first: Vec<usize> = picks.iter().take(6).copied().collect();
        let of = |w: usize| first.iter().filter(|id| cs[**id].who.contains(&w)).count();
        assert!(of(1) <= 3, "woman 1 has {} of the first 6", of(1));
        assert!(of(2) >= 1 && of(3) >= 1, "every woman gets a shot: {picks:?}");
        let close_of_1 = picks.iter().filter(|id| cs[**id].who.contains(&1) && cs[**id].framing.unwrap().is_close()).count();
        assert!(close_of_1 <= 1);
        assert!(why.values().any(|w| *w == "already enough shots of this woman"));
    }

    #[test]
    fn a_small_game_still_reaches_the_minimum() {
        // one place, two women: the caps grow so 10 can be picked
        let mut cs = Vec::new();
        for i in 0..14 {
            let mut c = cand(i, 1, "cg", if i % 3 == 0 { "full_body" } else if i % 3 == 1 { "thigh_up" } else { "upper_body" }, &[i % 2], &["face_clearly_visible"]);
            c.place = Some("hospital room".into());
            cs.push(c);
        }
        let lim = Limits { max: 15, min: 10, per_woman: true };
        let (picks, _) = pick(&cs, &lim);
        assert!(picks.len() >= 10, "{}", picks.len());
        // Claude's order is kept whole (not capped) and filled from the pick
        let order: Vec<usize> = (0..14).filter(|i| i % 2 == 0).collect();
        let kept = within_caps(&cs, &order, &picks, &[], &lim);
        assert!(kept.len() >= 10);
        assert!(order.iter().all(|o| kept.contains(o)), "{kept:?}");
    }

    /// 30 varied explicit shots of one woman in one place (3D, per-woman limits on)
    fn one_woman_explicit() -> Vec<Candidate> {
        (0..30)
            .map(|i| {
                let mut c = cand(i, 1, "cg", ["full_body", "thigh_up", "upper_body"][i % 3], &[1], &["nude_female", "sex_act", "face_clearly_visible", "sharp_image", "high_res_artwork"]);
                c.place = Some("bedroom".into());
                c.clip = vec![(i as f32 * 0.21).cos(), (i as f32 * 0.21).sin()];
                c.t = i as f32 * 60.0;
                c
            })
            .collect()
    }

    #[test]
    fn a_later_part_of_the_game_wins_a_near_tie() {
        let mk = |id: usize, seg: u8, angle: f32| {
            let mut c = cand(id, 1, "character", "full_body", &[id + 1], &[]);
            c.seg = Some(seg);
            c.clip = vec![angle.cos(), angle.sin()];
            c
        };
        let lim = Limits { max: 2, min: 1, per_woman: true };
        // equal shots: one from the opening, one from later (not two openings)
        let cs = vec![mk(0, 0, 0.0), mk(1, 0, 1.5), mk(2, 1, 3.0)];
        let (picks, _) = pick(&cs, &lim);
        assert!(picks.contains(&2), "{picks:?}");
        // a clearly better opening shot still wins (the best one first, then the second
        // opening shot over the later one)
        let mut cs = cs;
        cs[0].tags.insert("sex_act".into(), true);
        cs[1].tags.insert("nude_female".into(), true);
        assert!(score(&cs[1]) - score(&cs[2]) > SEG_BONUS);
        let (picks, _) = pick(&cs, &lim);
        assert!(picks.contains(&1) && !picks.contains(&2), "{picks:?}");
    }

    #[test]
    fn good_shots_fill_up_to_max_not_min() {
        let cs = one_woman_explicit();
        let (picks, why) = pick(&cs, &Limits { max: 15, min: 10, per_woman: true });
        assert_eq!(picks.len(), 15, "{why:?}");
        // weak ones do not fill: 30 clothed, faceless, blurry shots stop near `min`
        let weak: Vec<Candidate> = (0..30)
            .map(|i| {
                let mut c = cand(i, 1, "location", "wide", &[1], &[]);
                c.art = 0.0;
                c.blurry = true;
                c.clip = vec![(i as f32 * 0.21).cos(), (i as f32 * 0.21).sin()];
                c
            })
            .collect();
        let (picks, _) = pick(&weak, &Limits { max: 15, min: 10, per_woman: true });
        assert!(picks.len() < 15, "{}", picks.len());
    }

    #[test]
    fn a_better_shot_replaces_a_weaker_one() {
        // a full gallery of clothed shots; a left-out explicit shot of the same woman swaps in
        let mut cs: Vec<Candidate> = (0..15)
            .map(|i| {
                let mut c = cand(i, 1, "character", ["full_body", "thigh_up", "upper_body"][i % 3], &[1], &["face_clearly_visible"]);
                c.clip = vec![(i as f32 * 0.4).cos(), (i as f32 * 0.4).sin()];
                c
            })
            .collect();
        let lim = Limits { max: 15, min: 10, per_woman: false };
        let mut better = cand(99, 1, "cg", "full_body", &[1], &["nude_female", "sex_act", "face_clearly_visible", "sharp_image"]);
        better.clip = Vec::new(); // not like any of them
        better.t = 5000.0;
        cs.push(better);
        let ok: Vec<&Candidate> = cs.iter().collect();
        let mut picked: Vec<&Candidate> = ok[..15].to_vec();
        let open = Caps { per_woman: 15, per_place: 15, dialogue: 1 };
        swap_better(&ok, &mut picked, &lim, &open);
        assert_eq!(picked.len(), 15);
        assert!(picked.iter().any(|c| c.id == 99), "the explicit shot swapped in");
    }

    #[test]
    fn claude_choice_is_not_capped_but_rejects_still_apply() {
        let mut cs = one_woman_explicit();
        cs[3].minor_risk = true;
        let order: Vec<usize> = (0..15).collect();
        let kept = within_caps(&cs, &order, &[], &[], &Limits { max: 15, min: 10, per_woman: true });
        assert_eq!(kept.len(), 14);
        assert!(!kept.contains(&3));
    }

    #[test]
    fn a_game_that_cannot_hide_its_dialogue_box_gets_more_of_them() {
        let mk = |n: usize, boxed: usize| -> Vec<Candidate> {
            (0..n)
                .map(|i| {
                    let mut c = cand(i, 1, "cg", ["full_body", "thigh_up", "upper_body"][i % 3], &[i % 4], &["face_clearly_visible", "nude_female"]);
                    c.dialogue_box = i < boxed;
                    c.clean = !c.dialogue_box;
                    c.clip = vec![(i as f32 * 0.5).cos(), (i as f32 * 0.5).sin()];
                    c
                })
                .collect()
        };
        let lim = Limits { max: 15, min: 10, per_woman: false };
        let with_box = |cs: &[Candidate], picks: &[usize]| picks.iter().filter(|i| cs[**i].dialogue_box).count();
        // 10 of 12 boxed: up to 4 of them
        let cs = mk(12, 10);
        let (picks, _) = pick(&cs, &lim);
        assert_eq!(with_box(&cs, &picks), 4, "{picks:?}");
        // 3 of 12 boxed: still 1
        let cs = mk(12, 3);
        let (picks, _) = pick(&cs, &lim);
        assert_eq!(with_box(&cs, &picks), 1);
    }

    #[test]
    fn x_rated_shots_skip_the_per_woman_cap() {
        let caps = Caps { per_woman: 2, per_place: 15, dialogue: 1 };
        let lim = Limits { max: 15, min: 10, per_woman: true };
        let a = cand(1, 1, "cg", "full_body", &[1], &[]);
        let b = cand(2, 1, "cg", "thigh_up", &[1], &[]);
        let clothed = cand(3, 1, "cg", "upper_body", &[1], &[]);
        let nude = cand(4, 1, "cg", "upper_body", &[1], &["nude_female"]);
        assert_eq!(blocked(&clothed, &[&a, &b], &lim, &caps), Some("already enough shots of this woman"));
        assert_eq!(blocked(&nude, &[&a, &b], &lim, &caps), None);
    }

    #[test]
    fn one_big_place_does_not_starve_the_gallery() {
        // 12 shots in the hospital room, one each in 3 other places (Claude's place names)
        let mut cs = Vec::new();
        for i in 0..15 {
            let mut c = cand(i, 1, "cg", if i % 2 == 0 { "full_body" } else { "thigh_up" }, &[i % 2], &["face_clearly_visible"]);
            c.place = Some(if i < 12 { "hospital room".into() } else { format!("place {i}") });
            c.clip = vec![(i as f32 * 0.4).cos(), (i as f32 * 0.4).sin()];
            cs.push(c);
        }
        let (picks, why) = pick(&cs, &Limits { max: 15, min: 10, per_woman: true });
        assert!(picks.len() >= 10, "{} {:?}", picks.len(), why);
    }

    #[test]
    fn one_dialogue_box_at_most_and_no_near_duplicates() {
        let mut cs = Vec::new();
        for i in 0..4 {
            let mut c = cand(i, 1, "character", "upper_body", &[i], &["face_clearly_visible"]);
            c.dialogue_box = true;
            cs.push(c);
        }
        let mut a = cand(10, 1, "cg", "full_body", &[7], &["nude_female"]);
        a.clip = vec![1.0, 0.0];
        let mut b = cand(11, 1, "cg", "full_body", &[8], &["nude_female"]);
        b.clip = vec![0.99, 0.141];
        cs.push(a);
        cs.push(b);
        // most shots clean (the game can hide its box): 4 boxed of 10
        for i in 20..24 {
            let mut c = cand(i, 1, "character", "thigh_up", &[i], &["face_clearly_visible"]);
            c.clip = vec![0.0, if i % 2 == 0 { 1.0 } else { -1.0 }];
            cs.push(c);
        }
        let (picks, _) = pick(&cs, &Limits { max: 10, min: 1, per_woman: true });
        assert_eq!(picks.iter().filter(|id| cs.iter().find(|c| c.id == **id).unwrap().dialogue_box).count(), 1);
        assert!(!(picks.contains(&10) && picks.contains(&11)), "near-duplicates: one of them");
    }
}
