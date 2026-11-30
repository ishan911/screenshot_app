//! Claude's part in choosing the gallery (spec/screens-jev-rules.md, section H):
//! - `rate`: Claude Haiku rates every candidate, 10 per call, each image its own labelled
//!   block at 640 px; every tag is answered for what is visible only
//! - `group_women`: Claude Sonnet groups the women of a 3D game by character from one
//!   numbered sheet (with CCIP: 92% precision, 85% recall on the reviewed set)
//! - `final_pick`: Claude Sonnet looks at the finalists, drops repeats and wrong tags, and
//!   orders them best first with alt text
//! All through `AiClient` (direct key or the server's proxy; counted against the caps).

use crate::ai::tidy_alt;
use crate::ai_client::AiClient;
use crate::Log;
use base64::Engine;
use image::{imageops::FilterType, DynamicImage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const RATE_MODEL: &str = "claude-haiku-5-5";

/// The owner's tags with what must be visible for each (also in the spec and the explainer).
pub const SHOT_TAGS: &[(&str, &str)] = &[
    ("female_face", "a woman's face is visible"),
    ("close_up_face", "a woman's face fills most of the frame"),
    ("female_portrait", "a woman shown from the chest up"),
    ("full_body_female", "a woman visible from her head to at least her knees"),
    ("multiple_female_characters", "two or more women are visible"),
    ("anime_girl", "a woman drawn in an anime / 2D style"),
    ("female_3d", "a woman as a 3D render"),
    ("female_posing", "a woman in a deliberate pose facing the viewer"),
    ("breasts", "breasts are visible (clothed shape or bare)"),
    ("large_breasts", "visibly large breasts"),
    ("cleavage", "the gap between the breasts is visible"),
    ("buttocks", "buttocks are visible"),
    ("curvy_figure", "a visibly curvy figure"),
    ("hips", "hips are visible"),
    ("thighs", "thighs are visible"),
    ("nude_female", "bare breasts or genitals of a woman are visible"),
    ("sex_act", "sexual activity is visible: intercourse, oral sex, masturbation, groping or a sex toy in use"),
    ("lingerie", "a woman wearing lingerie, visible"),
    ("bikini", "a woman wearing a bikini, visible"),
    ("female_centred", "a woman is in the centre of the frame"),
    ("face_clearly_visible", "a woman's face is clearly visible, not cut off or hidden"),
    ("full_body_visible", "a woman's whole body is in frame"),
    ("high_res_artwork", "detailed, high-resolution artwork"),
    ("good_lighting", "well lit, not murky or overexposed"),
    ("sharp_image", "sharp, not blurred or mid-transition"),
];

/// Claude's answer for one shot.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Rating {
    pub women: u32,
    pub men: u32,
    pub kind: String,
    pub framing: String,
    pub dialogue_box: bool,
    pub text_heavy: bool,
    pub minor_risk: bool,
    pub place: String,
    pub alt: String,
    pub tags: HashMap<String, bool>,
}

fn rate_system() -> String {
    format!(
        r#"You rate screenshots from adult visual novels for a game catalogue's gallery. Each image comes after its label "Image N". Describe ONLY what is visible in that image. When unsure, answer false or the more conservative value. Never infer from the story, the genre, the clothes or text you cannot read.

For each image:
- women, men: how many women / men are visible (partly visible too; 0 if none).
- kind: cg (full-screen event/scene art), character (character art over a background), location (a place, nobody or only background people), gameplay (map, UI-driven play), dialogue (a story frame dominated by its text box), menu, loading, ui, other.
- framing: close-up (a face fills the frame), portrait (chest up), upper_body (waist up), thigh_up, full_body, group (2+ people fill the frame), wide (people small or none).
- dialogue_box: a text box or speech window is visible. text_heavy: text covers much of the image.
- minor_risk: a character clearly looks like a child (a child's face and body proportions). A youthful-looking adult, a petite woman or a young-looking art style is not a child.
- place: where it is, 1-3 plain words ("bedroom", "beach", "car park"), or "".
- alt: 4-6 plain words describing the action or setting; never the words gameplay, game, screenshot, scene, porn, sex, sexual, xxx, adult, nsfw.
- tags: each tag true only when its criterion is visibly met:
{}"#,
        SHOT_TAGS.iter().map(|(k, v)| format!("  - {k}: {v}")).collect::<Vec<_>>().join("\n")
    )
}

fn rate_schema() -> Value {
    let tags: serde_json::Map<String, Value> = SHOT_TAGS.iter().map(|(k, _)| (k.to_string(), json!({"type": "boolean"}))).collect();
    json!({"type": "object", "properties": {"images": {"type": "array", "items": {"type": "object", "properties": {
        "image": {"type": "integer"},
        "women": {"type": "integer"}, "men": {"type": "integer"},
        "kind": {"type": "string", "enum": ["cg", "character", "location", "gameplay", "dialogue", "menu", "loading", "ui", "other"]},
        "framing": {"type": "string", "enum": ["close-up", "portrait", "upper_body", "thigh_up", "full_body", "group", "wide"]},
        "dialogue_box": {"type": "boolean"}, "text_heavy": {"type": "boolean"}, "minor_risk": {"type": "boolean"},
        "place": {"type": "string"}, "alt": {"type": "string"},
        "tags": {"type": "object", "properties": tags, "required": SHOT_TAGS.iter().map(|(k, _)| *k).collect::<Vec<_>>(), "additionalProperties": false}},
        "required": ["image", "women", "men", "kind", "framing", "dialogue_box", "text_heavy", "minor_risk", "place", "alt", "tags"], "additionalProperties": false}}},
        "required": ["images"], "additionalProperties": false})
}

fn jpeg_b64(img: &DynamicImage, max_w: u32) -> String {
    let img = if img.width() > max_w { img.resize(max_w, max_w * 4, FilterType::Triangle) } else { img.clone() };
    let mut out = Vec::new();
    let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82).encode_image(&img.to_rgb8());
    base64::engine::general_purpose::STANDARD.encode(out)
}

fn answer(resp: &Value) -> Option<Value> {
    if resp["stop_reason"].as_str() != Some("end_turn") {
        return None;
    }
    let text = resp["content"].as_array()?.iter().find(|b| b["type"] == "text")?["text"].as_str()?;
    serde_json::from_str(text).ok()
}

const CHILD_SYSTEM: &str = "You check screenshots from adult games before they are published. The games' characters are adults, but a shot must never show a character who clearly looks like a child. For each image answer clearly_child: true only when a character clearly looks like a child: a child's face and body proportions (a small child-like body, a round child's face, a child's height next to adults). False for adults who look youthful, petite women, school-style clothes on an adult body, cute or anime art styles, or when the character is too small or unclear to tell. Judge only what is visible.";

/// The second look at a shot the rating or the local tagger flagged as possibly a child
/// (Haiku's minor_risk was a false positive on all 19 flags in the owner's 201-shot set,
/// and "under 18" rejected 1,534 of 3D Ren'Py candidates in Nov 16-20). Sonnet, larger
/// images, one narrow question. Per image: Some(true) a child (rejected), Some(false) not,
/// None no answer (the caller keeps the shot out).
pub async fn child_check(ai: &AiClient, run_id: Option<u64>, images: &[DynamicImage], log: &Log) -> Vec<Option<bool>> {
    type Fut<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = (usize, Vec<Option<bool>>)> + Send + 'a>>;
    let futs: Vec<Fut<'_>> = images
        .chunks(8)
        .enumerate()
        .map(|(b, chunk)| -> Fut<'_> { Box::pin(async move { (b, child_call(ai, run_id, chunk, log).await) }) })
        .collect();
    use futures::StreamExt;
    let results: Vec<(usize, Vec<Option<bool>>)> = futures::stream::iter(futs).buffer_unordered(4).collect().await;
    let mut out = vec![None; images.len()];
    for (b, rs) in results {
        for (i, r) in rs.into_iter().enumerate() {
            if let Some(slot) = out.get_mut(b * 8 + i) {
                *slot = r;
            }
        }
    }
    out
}

async fn child_call(ai: &AiClient, run_id: Option<u64>, images: &[DynamicImage], log: &Log) -> Vec<Option<bool>> {
    let mut content = Vec::new();
    for (i, img) in images.iter().enumerate() {
        content.push(json!({"type": "text", "text": format!("Image {}", i + 1)}));
        content.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpeg_b64(img, 1024)}}));
    }
    content.push(json!({"type": "text", "text": format!("Check each of these {} images, one entry per image number.", images.len())}));
    let schema = json!({"type": "object", "properties": {"images": {"type": "array", "items": {"type": "object", "properties": {
        "image": {"type": "integer"}, "clearly_child": {"type": "boolean"}, "why": {"type": "string"}},
        "required": ["image", "clearly_child", "why"], "additionalProperties": false}}},
        "required": ["images"], "additionalProperties": false});
    let request = json!({
        "max_tokens": 4000, "system": CHILD_SYSTEM,
        "messages": [{"role": "user", "content": content}],
        "output_config": {"effort": "medium", "format": {"type": "json_schema", "schema": schema}},
    });
    let mut out = vec![None; images.len()];
    let resp = match ai.claude(run_id, "child check", request, Duration::from_secs(180)).await {
        Ok((r, _)) => r,
        Err(e) => {
            log(format!("[pick] child check not answered: {e}"));
            return out;
        }
    };
    let Some(parsed) = answer(&resp) else { return out };
    for r in parsed["images"].as_array().into_iter().flatten() {
        let Some(i) = r["image"].as_u64().map(|i| i as usize).filter(|i| *i >= 1 && *i <= images.len()) else { continue };
        out[i - 1] = r["clearly_child"].as_bool();
        if out[i - 1] == Some(true) {
            log(format!("[pick] child check: image {i}: {}", r["why"].as_str().unwrap_or("")));
        }
    }
    out
}

/// Claude Haiku's rating of each image (same order); None for an image it did not answer.
/// One call per `batch` images; a call answered with the wrong count is asked once more.
pub async fn rate(ai: &AiClient, run_id: Option<u64>, title: &str, images: &[DynamicImage], width: u32, log: &Log) -> Vec<Option<Rating>> {
    // several batches at a time: one after another, a 37-shot game spent most of 3 minutes here.
    // (Boxed futures: a borrowing stream combinator is not Send for every lifetime.)
    type Fut<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = (usize, Vec<Option<Rating>>)> + Send + 'a>>;
    let mut futs: Vec<Fut<'_>> = images
        .chunks(10)
        .enumerate()
        .map(|(b, chunk)| -> Fut<'_> {
            Box::pin(async move {
                for attempt in 0..2 {
                    match rate_call(ai, run_id, title, chunk, width).await {
                        Ok(rs) if rs.len() == chunk.len() => return (b, rs),
                        Ok(rs) => log(format!("[rate] batch {}: {} answers for {} images{}", b + 1, rs.len(), chunk.len(), if attempt == 0 { ", asking again" } else { "" })),
                        Err(e) => {
                            log(format!("[rate] batch {} not rated: {e}", b + 1));
                            break;
                        }
                    }
                }
                (b, vec![None; chunk.len()])
            })
        })
        .collect();
    // 6 in flight, the next starting as soon as one ends (waves of 4 waited for each
    // wave's slowest call)
    use futures::StreamExt;
    let results: Vec<(usize, Vec<Option<Rating>>)> = futures::stream::iter(futs.drain(..)).buffer_unordered(6).collect().await;
    let mut out: Vec<Option<Rating>> = vec![None; images.len()];
    for (b, rs) in results {
        for (i, r) in rs.into_iter().enumerate() {
            if let Some(slot) = out.get_mut(b * 10 + i) {
                *slot = r;
            }
        }
    }
    out
}

async fn rate_call(ai: &AiClient, run_id: Option<u64>, title: &str, images: &[DynamicImage], width: u32) -> anyhow::Result<Vec<Option<Rating>>> {
    let mut content = Vec::new();
    for (i, img) in images.iter().enumerate() {
        content.push(json!({"type": "text", "text": format!("Image {}", i + 1)}));
        content.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpeg_b64(img, width)}}));
    }
    content.push(json!({"type": "text", "text": format!("Rate each of these {} images, one entry per image number.", images.len())}));
    let request = json!({
        "model": RATE_MODEL, "max_tokens": 16000, "system": rate_system(),
        "messages": [{"role": "user", "content": content}],
        "output_config": {"format": {"type": "json_schema", "schema": rate_schema()}},
    });
    let (resp, _) = ai.claude(run_id, "rate", request, Duration::from_secs(180)).await?;
    if resp["stop_reason"] == "refusal" {
        anyhow::bail!("refused");
    }
    let parsed = answer(&resp).ok_or_else(|| anyhow::anyhow!("no usable answer ({})", resp["stop_reason"]))?;
    let mut out: Vec<Option<Rating>> = vec![None; images.len()];
    let list = parsed["images"].as_array().cloned().unwrap_or_default();
    for r in &list {
        let Some(i) = r["image"].as_u64().map(|i| i as usize).filter(|i| *i >= 1 && *i <= images.len()) else { continue };
        out[i - 1] = Some(Rating {
            women: r["women"].as_u64().unwrap_or(0) as u32,
            men: r["men"].as_u64().unwrap_or(0) as u32,
            kind: r["kind"].as_str().unwrap_or("other").into(),
            framing: r["framing"].as_str().unwrap_or("wide").into(),
            dialogue_box: r["dialogue_box"].as_bool().unwrap_or(false),
            text_heavy: r["text_heavy"].as_bool().unwrap_or(false),
            minor_risk: r["minor_risk"].as_bool().unwrap_or(false),
            place: r["place"].as_str().unwrap_or("").to_lowercase(),
            alt: tidy_alt(r["alt"].as_str().unwrap_or(""), title).unwrap_or_default(),
            tags: SHOT_TAGS.iter().map(|(k, _)| (k.to_string(), r["tags"][*k].as_bool().unwrap_or(false))).collect(),
        });
    }
    let answered = out.iter().filter(|o| o.is_some()).count();
    if answered < images.len() {
        return Ok(out.into_iter().flatten().map(Some).take(answered).collect());
    }
    Ok(out)
}

/// A numbered sheet of pictures (the number in a yellow box at each picture's top left).
pub fn contact_sheet(pics: &[DynamicImage], cols: u32, cell: (u32, u32)) -> DynamicImage {
    let rows = (pics.len() as u32).div_ceil(cols).max(1);
    let mut sheet = image::RgbImage::from_pixel(cols * cell.0, rows * cell.1, image::Rgb([15, 15, 15]));
    for (i, p) in pics.iter().enumerate() {
        let (x, y) = ((i as u32 % cols) * cell.0, (i as u32 / cols) * cell.1);
        let t = p.resize(cell.0 - 8, cell.1 - 34, FilterType::Triangle).to_rgb8();
        image::imageops::overlay(&mut sheet, &t, (x + 4) as i64, (y + 30) as i64);
        draw_number(&mut sheet, x + 4, y + 2, i + 1);
    }
    DynamicImage::ImageRgb8(sheet)
}

/// A number in black on a yellow box, from a 3x5 pixel font scaled 4x.
fn draw_number(img: &mut image::RgbImage, x: u32, y: u32, n: usize) {
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111], [0b010, 0b110, 0b010, 0b010, 0b111], [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111], [0b101, 0b101, 0b111, 0b001, 0b001], [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111], [0b111, 0b001, 0b010, 0b010, 0b010], [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
    ];
    let s = n.to_string();
    let w = s.len() as u32 * 16 + 8;
    for dy in 0..26 {
        for dx in 0..w {
            if x + dx < img.width() && y + dy < img.height() {
                img.put_pixel(x + dx, y + dy, image::Rgb([255, 220, 0]));
            }
        }
    }
    for (ci, ch) in s.chars().enumerate() {
        let d = DIGITS[ch.to_digit(10).unwrap_or(0) as usize];
        for (row, bits) in d.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    for py in 0..4 {
                        for px in 0..4 {
                            let (xx, yy) = (x + 4 + ci as u32 * 16 + col * 4 + px, y + 3 + row as u32 * 4 + py);
                            if xx < img.width() && yy < img.height() {
                                img.put_pixel(xx, yy, image::Rgb([0, 0, 0]));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Claude Sonnet groups pictures of women by character (3D games): the group number of
/// each picture, same order; None when it gave no usable answer.
pub async fn group_women(ai: &AiClient, run_id: Option<u64>, crops: &[DynamicImage], log: &Log) -> Option<Vec<usize>> {
    if crops.len() < 2 {
        return Some(vec![0; crops.len()]);
    }
    let sheet = contact_sheet(crops, 6, (200, 240));
    let schema = json!({"type": "object", "properties": {"groups": {"type": "array", "items": {"type": "array", "items": {"type": "integer"}}}}, "required": ["groups"], "additionalProperties": false});
    let request = json!({
        "max_tokens": 2000,
        "system": "You compare characters across screenshots of one adult visual novel. Group the numbered pictures by character: pictures of the same woman share a group, even with different clothes, pose, expression or lighting. A woman who appears once is her own group. Judge only by what is visible (face, hair, skin, body); do not guess.",
        "messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpeg_b64(&sheet, 1600)}},
            {"type": "text", "text": format!("There are {} numbered pictures. Group them by character; every number appears exactly once.", crops.len())}]}],
        "output_config": {"effort": "medium", "format": {"type": "json_schema", "schema": schema}},
    });
    let resp = match ai.claude(run_id, "group", request, Duration::from_secs(180)).await {
        Ok((r, _)) => r,
        Err(e) => {
            log(format!("[group] not grouped: {e}"));
            return None;
        }
    };
    let parsed = answer(&resp)?;
    let mut out = vec![usize::MAX; crops.len()];
    for (g, members) in parsed["groups"].as_array()?.iter().enumerate() {
        for n in members.as_array()?.iter().filter_map(Value::as_u64) {
            if (1..=crops.len() as u64).contains(&n) {
                out[n as usize - 1] = g;
            }
        }
    }
    // a picture it left out is its own woman
    let mut next = out.iter().filter(|g| **g != usize::MAX).max().map(|g| g + 1).unwrap_or(0);
    for g in out.iter_mut().filter(|g| **g == usize::MAX) {
        *g = next;
        next += 1;
    }
    Some(out)
}

/// Fixed, so it is cached with the schema (~740 tokens, over the 512 minimum; in the user
/// message after the pictures it could not be). The numbers go in the user message.
const FINAL_PICK_SYSTEM: &str = "You choose the gallery screenshots for adult visual novels on a game catalogue. Judge only what is visible.

You get the finalists for one game's gallery, numbered, each with notes (its tags and character). Choose the best, best first: the first becomes the cover. This is an adult site: prefer the most explicit pictures (sex acts first, then nudity) over clothed ones whenever they are as clear and well framed, and the cover may be explicit. Prefer clear, attractive, well-framed artwork of the women and CG scenes; a variety of different women, places and framings. Leave out: a near-repeat of another chosen picture (same woman in the same pose or framing, same CG), a picture whose notes do not match what is visible, a visible dialogue box when a clean picture shows the same, text pages, menus, and anyone who clearly looks like a child (a youthful-looking adult or a young-looking art style is fine). Give each chosen picture 4-6 plain words of alt text describing the action or setting (never: game, gameplay, screenshot, scene, porn, sex, sexual, xxx, adult, nsfw).";

/// Sonnet's look at the finalists: which to keep, best first, with alt text. `notes` per
/// finalist: its tags and character, so it can check them. None: keep the local order.
pub async fn final_pick(ai: &AiClient, run_id: Option<u64>, title: &str, finalists: &[DynamicImage], notes: &[String], want: usize, log: &Log) -> Option<Vec<(usize, String)>> {
    let mut content = Vec::new();
    for (i, img) in finalists.iter().enumerate() {
        content.push(json!({"type": "text", "text": format!("Image {}: {}", i + 1, notes.get(i).map(String::as_str).unwrap_or(""))}));
        content.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": jpeg_b64(img, 512)}}));
    }
    content.push(json!({"type": "text", "text": format!(
        "These are the finalists for the gallery. Choose up to {want} (at least {} if that many are good).",
        want.min(10).min(finalists.len()))}));
    let schema = json!({"type": "object", "properties": {"chosen": {"type": "array", "items": {"type": "object", "properties": {
        "image": {"type": "integer"}, "alt": {"type": "string"}}, "required": ["image", "alt"], "additionalProperties": false}},
        "left_out": {"type": "array", "items": {"type": "object", "properties": {"image": {"type": "integer"}, "why": {"type": "string"}}, "required": ["image", "why"], "additionalProperties": false}}},
        "required": ["chosen", "left_out"], "additionalProperties": false});
    let request = json!({
        "max_tokens": 4000,
        "system": FINAL_PICK_SYSTEM,
        "messages": [{"role": "user", "content": content}],
        "output_config": {"effort": "medium", "format": {"type": "json_schema", "schema": schema}},
    });
    let resp = match ai.claude(run_id, "final pick", request, Duration::from_secs(240)).await {
        Ok((r, _)) => r,
        Err(e) => {
            log(format!("[pick] Claude's final look skipped: {e}"));
            return None;
        }
    };
    let parsed = answer(&resp)?;
    for l in parsed["left_out"].as_array().into_iter().flatten() {
        log(format!("[pick] #{} left out: {}", l["image"], l["why"].as_str().unwrap_or("")));
    }
    let mut seen = std::collections::HashSet::new();
    let chosen: Vec<(usize, String)> = parsed["chosen"]
        .as_array()?
        .iter()
        .filter_map(|c| {
            let i = c["image"].as_u64()? as usize;
            ((1..=finalists.len()).contains(&i) && seen.insert(i)).then(|| (i - 1, tidy_alt(c["alt"].as_str().unwrap_or(""), title).unwrap_or_default()))
        })
        .collect();
    (!chosen.is_empty()).then_some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_lists_every_tag() {
        let s = rate_schema();
        let req = s["properties"]["images"]["items"]["properties"]["tags"]["required"].as_array().unwrap();
        assert_eq!(req.len(), SHOT_TAGS.len());
        assert!(rate_system().contains("cleavage: the gap between the breasts is visible"));
    }

    #[test]
    fn contact_sheet_numbers_each_picture() {
        let pics: Vec<DynamicImage> = (0..7).map(|_| DynamicImage::new_rgb8(300, 400)).collect();
        let s = contact_sheet(&pics, 3, (200, 240));
        assert_eq!((s.width(), s.height()), (600, 720));
        // the yellow number box of picture 7 (row 2, col 0)
        assert_eq!(s.to_rgb8().get_pixel(6, 2 * 240 + 4), &image::Rgb([255, 220, 0]));
    }
}
