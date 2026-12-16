# Screens app: Jev, Claude and shot rules

Every rule the screens app's tester follows: who decides the next move (rules,
play memory, Jev, Claude, the doctor), what Jev is asked and how its answers become
one action, Claude's rules, the stop rules, and the rules for capturing and choosing
gallery shots. Code: `screens-app/core/src/ai.rs` (Jev, Claude, memory, namer),
`player/mod.rs` (the play loop), `player/state.rs` (progress), `health.rs`.
Sections G-J (owner's request 2026-11-17) are built in screens-app/core (`curate.rs`, `select.rs`, `vision.rs`, `player/strip.rs`) and measured on the owner-reviewed set (bench/eval). Change a
rule here in the same commit as the code. Explainer with diagrams:
[../docs/screens-explainer.html](../docs/screens-explainer.html). See also
[browser-screens.md](browser-screens.md).

## A. Who decides what, in order (today)
1. **Rules first**, with no AI:
   - engine-specific play (Ren'Py bridge, RPG Maker engine reads, DOM, generic keys and clicks)
   - choices (green highlighted options), dialogue bursts
2. **Play memory** (`recall`): a click that got past this same screen before (warning, popup, main menu, sub-menu, language, other), shared by every machine.
   - Matched by a coarse 32x18 grey fingerprint (mean difference < 5).
   - Scaled to the window size.
   - Forgotten after 2 failures that outnumber its successes.
3. **Jev** (`jev_look`), when the rules make no progress:
   - after 60 s with nothing new (20 s on Unity/Godot; never on RPG Maker)
   - when the tracker escalates (2 steps without progress and ≥60 s)
4. **Claude** (`claude_look`):
   - Jev is unsure (no action)
   - Jev's last 2 moves changed nothing
   - Jev chose the same click spot a 3rd time
5. **Doctor** (`doctor`): after a run that kept fewer than 5 shots, one Claude look at where it stopped. Its click is saved to memory and the game is replayed.
6. **Off switches**:
   - Jev is switched off for the run when it hits the cap (429), has no key (503 "not set up") or gets a 401.
   - Claude is switched off on the cap, a 503 or a refusal.

## B. What Jev is asked about each screen (one call, 1280x720 JPEG)
**`screen_kind`**, one of:
- **warning**: a content warning, disclaimer or age check
- **language**: picking the game's language
- **loading**: a splash, logo, loading screen or progress bar
- **name_prompt**: a field for a name
- **main_menu**: the title menu
- **sub_menu**: settings, save/load, gallery, extras, credits
- **popup**: a small window over the game
- **dialogue**: story art with a text box
- **choice**: story options
- **map**: a place, person or door to click
- **game_scene**: story art without a text box
- **other**

**Yes/no questions** (YES means confidence > 0.7):
- **scene**: the game's own art (characters, places, story picture), even with a dialogue box
- **pregame**: disclaimers, credits or developer notes before the story
- **ending**: game over, The End, "to be continued", end of version
- **optional**: offers an optional feature (loading screens, effects, a tutorial)
- **error_shown**: a crash, "failed to load" or script error
- **progress_shown**: a loading bar or percentage

**Buttons**, each a yes/no plus a box:
- **adult**: "I am 18+" / Enter / I agree / Accept; never "under 18" or leave
- **start**: New Game / Start / Play / Begin; not Load / Continue / Settings / Gallery / Quit
- **choice**: two or more story choices
- **next**: Next / Continue / OK / Got it / Close / forward arrow; not Settings / Save / Load / Skip / Auto / Log / Quit / Patreon / Discord
- **skip**: a Skip button
- **place**: a place, person or door to click

Also the boxes of the name field and of the button that declines an optional feature.

## C. How Jev's answers become one action (`truth_table`)
1. **Optional feature offered**: click the decline button. If Jev's box covers both buttons, it is cut in two and Jev picks the half that refuses.
2. **Loading screen with no buttons**: wait.
3. **Name prompt**: type the name and press Enter.
4. **Pregame text with a Skip button**: click Skip. Skip is *never* pressed in the story; that is the quick menu.
5. **Click the first button found**, in this order:
   - adult → choice → start → next
   - on a popup: adult → next → choice → start (close the popup before the menu behind it)
6. **Dialogue, or a story scene**: press Enter.
7. **A place to click**: click it.
8. **Otherwise**: unsure, so Claude decides.

## D. Claude's rules when it drives (`look_system`)
**Goals, in order:**
1. Get past pre-game screens: confirm warnings ("18+", never "under 18" or leave), pick English, "click to start", wait out loading, type a name.
2. On the main menu, start a new game, preferring the latest episode or chapter.
3. Keep the story moving: advance dialogue, pick a sensible choice, next / continue, close blocking popups.
4. On a map, click a place, person or door that leads to a new scene.

**Never:**
- the quick-menu buttons (Hide, Skip, Auto, Log, History, Back, Save, Q.Save, Q.Load, Prefs)
- settings, load, save, gallery, extras, credits, achievements
- Patreon or external links, quit / exit

If its last action did nothing, it must try something different.

**Actions:** click (x, y), a key (Enter, Space, Escape, the arrows, z, x), type a name, or wait. It also reports `scene` and every visible button with its role (story / menu / avoid).

## E. After any AI action
- **Act, then judge**: the screen must change within 3 s (4 s for wait), or the action "did nothing".
- **Note it**: the action goes into the history that Claude sees next time (the last 5 actions).
- **Remember it**: a click on a warning / popup / menu screen goes to memory.
- **Snap**: if the screen changed and the AI said `scene`, a screenshot is taken.

## F. Stop rules
- **Health gate**: an error page, or an HTTP 4xx/5xx document, ends the run as `broken_load`, without retries.
- **No progress for 2 steps and ≥60 s**: the AI gets one closer look, then a backtrack to an untried choice.
- **4 steps and ≥150 s without progress**: the run ends `unresponsive` (one screen) or `loop` (2–3 screens).
- **Broken at the source**: missing files that the original lacks too, and a run that did not play, flag the game.

## G. Capture rules
- Jev and the rules capture up to **120 candidate screenshots** per game while progressing (`worker::POOL`; 200 made almost every run play to the time limit, 2026-11-17 logs). A slow game reaches fewer in the time limit: The Awakening, 28 in 5 minutes.
  - RPG Maker no longer shoots *because* a message is up; a picture (CG) is still worth a shot.
- **UI hidden at every grab** (`Session::hide_ui`), and put back after:
  - Ren'Py: H (the game's own hide_windows), then the bridge checks `_windows_hidden` or that no say/nvl window is up. Setting `_windows_hidden` from the bridge did *not* hide the box (The Awakening), so H it is. A shot whose box would not hide is marked not clean.
  - Without the bridge: H, and clean when the bottom of the screen changed.
  - RPG Maker MV/MZ: `SceneManager._scene._windowLayer` and the touch buttons hidden, two frames drawn, then the shot. A game that draws its message box as a *picture* (House Chores: "1Msg_Box") is not caught by this.
  - HTML: side bars and menus hidden by CSS (`#ui-bar`, `tw-sidebar`, `#menu`...).
  - Unity / canvas: nothing to hide; Claude's `dialogue_box` answer and the penalty handle it.
- **Engine tags per shot:** Ren'Py master-layer names (a `bg ...` image is the place; `cg`/`event` images and code-named pictures like `a11_003` are CGs; other tags are people), RPG Maker map id and name (pictures are CGs unless they are UI: msg, text, box, button...).
- **The run stops** (`Session::check_time`, inside the bursts too):
  - at 120 candidates
  - **dry:** 60 or more kept and no new one for 90 s (the game gives no more)
  - nothing new at all for 240 s, whatever was kept (a run once clicked a gallery's tabs for its whole time)
  - at the time limit, or when the content ends
- **Segments** (`player/segments.rs`, setting "Play later parts too", on by default): a run is the opening (40% of the play time and of the 120 candidates), then 3 later parts (20% each). Each later part first plays on **without shots** for 60% of its time (skip stretch: no grabs, so the game moves faster and further), then shoots. Times are split again from what is left when a part ends early.
  - **Ren'Py skip stretches use the engine's own skip mode** (`Session::renpy_skip`, with the bridge): "slow" skip (each line drawn; "fast" skip kept Ren'Py too busy to answer the bridge, which then went silent), unseen text and past choices skipped, games that turn skipping off get it back, in chunks of at most 20 s. It stops at menus and at pauses or screens of the game's own; the play loop takes its usual step there, then skipping starts again. Before 2026-12-16 a skip stretch was plain play with the shots off: 2,410 of 4,329 stretches reached no line, the rest a median 36 lines (The Awakening, one stretch now: 110 statements in 4 s). Skip mode is turned off before any shot. A game where it moves nothing 5 times in a row plays plainly in its skip stretches.
- **Choices into the scene first:** a choice or free-roam button whose words retreat (back, return, leave, cancel, exit, later, no...) is tried only after the others (`renpy::retreats`; Nov 16 - Dec 15 the first untried option went first: Back 1,222 times, Return 598, Leave 404).
- **Pixelated frames are dropped** (`shots::blockiness` >= 0.65, in the strip): a web build's low-res stand-in for an image still downloading. Stand-ins measure 0.74-0.86, real frames at most 0.50 (201 eval shots).
  - The opening runs on until its first new shot plus 30 s, never past 60% of the run; no shot at all: the empty stop ends the run.
  - A part ends at its time, at its share of the candidates, or dry; play then goes on in the next part. Only the last part's stops end the run, and only it gets the 4 extra minutes. Any other stop (game error, loop, unresponsive, stopped) ends the run in any part.
  - Choices saved in an earlier part are dropped at the start of a later one (backtracking would play that part again). A skip stretch ends early when play had to be got going again (a backtrack, or the tester moved it on): that is new ground, so it is shot (House Chores: a backtrack's branch went by unshot). In a skip stretch the dry stop and the "no new shot" AI hand-over do not count.
- **When a Ren'Py shot is taken** (bridge bursts): a new background or CG (the bottom image's whole name), a character coming or going (the other images' tags; a change of expression is not a new picture), or every 16 lines. A black or white screen (a fade) is never shot.
- **A Ren'Py "Start" into the gallery, replays or extras** is not the story; 25 buttons without a line of story back out with Escape.
- **Waits per shot** with fast mode on (transitions off): 100 ms and two drawn frames before, then H and the bridge asked every 30 ms until the box is hidden (was a fixed 300 ms + 300 ms). RPG Maker: two drawn frames once.
- **Ren'Py web downloads before a shot** (`Session::renpy_downloads`): a web build draws a blocky low-res stand-in until an image has downloaded (Altered Destiny: whole shots, or half of one, pixelated in the gallery). Before each Ren'Py shot the bridge reads `renpy.webloader.queue`; while it is not empty the shot waits (at most 4 s), then two frames are drawn.
- **The game's own frame is cut off the picks** (`border.rs`, at upload, and in `try`): some games draw their art smaller than the screen (Altered Destiny, 1920x1080, shows 1600x900 renders at the bottom centre: a 107 px band each side and 120 px on top, black or the game's frame such as a checkerboard). A pick's edge columns and rows that match at least 3 other candidates of the run are the frame; the box they agree on is refined on the full shots and cut when it keeps the view's shape (within 4%) and 40% of it. Full-screen shots and shots of one room that only share edges are left alone. Measured on run 3383: the 17 inset frames cut to 1062x598, the 16 full-screen CGs untouched. Choosing still sees the uncut shots.
- **The local models run during play:** each kept shot (or a better twin that replaced one) is analysed on a thread of its own (`strip::Background`); choosing reuses what is done.
- **Storage:**
  - Each full-size shot (~0.5–1 MB) goes to disk as it is captured, in `<app data>/runs/<run_id>/`.
  - Memory keeps only a 480 px preview (~25 KB), the model results and the tags: ~4 MB per game at 120 candidates, against ~120 MB if the full shots stayed in memory.
  - Only the 10–15 picked files are read back, for the upload.
  - The folder is deleted after the upload, a failure or a stop. Folders older than a day are removed when the app starts.

## H. Shot rules
Claude Haiku rates every candidate; local models cross-check; Sonnet makes the final pick.

### Which shots are dropped, and which are kept
- **Dropped: no woman in the shot at all.** That means only men, or nobody (empty rooms, car parks, plain locations).
- **Kept and preferred: only women.**
- **Kept: women and men together.**
- **Dropped, always:**
  - dialogue-only screens and text-heavy pages
  - menus, loading screens and interface
  - any character who clearly looks like a child. Haiku's `minor_risk` or a local child tag (≥ `CHILD_TAG` 0.35) only flags a shot; Sonnet's second look at 1024 px (`curate::child_check`) decides: "clearly a child" or no answer keeps it out, "not a child" clears it (youthful adults, petite women and young-looking art styles are not children). Haiku's flag was a false positive on all 19 of its flags in the 201-shot set, and "under 18" rejected 1,534 3D Ren'Py candidates in Nov 16-20. The log shows flagged / cleared / confirmed, and the two reject reasons are separate (Claude / local tagger).

### Tags (true only when visible)
Each tag is answered true only when what it describes can be seen in the image. When unsure, it's false. Nothing is inferred from the story, the clothes or the genre.

**Female characters**

| Tag | True when |
|---|---|
| Female face | a woman's face is visible |
| Close-up face | a woman's face fills most of the frame |
| Female portrait | a woman from the chest up |
| Full body female | a woman from her head to at least her knees is in frame |
| Multiple female characters | two or more women are visible |
| Anime girl | a woman drawn in an anime or 2D style |
| 3D female character | a woman as a 3D render |
| Female character posing | a deliberate pose facing the viewer |

**Body features**

| Tag | True when |
|---|---|
| Breasts | breasts are visible (clothed shape or bare) |
| Large breasts | visibly large |
| Cleavage | the gap between the breasts is visible |
| Buttocks / ass | visible |
| Curvy figure | visible |
| Hips | visible |
| Thighs | visible |
| Nude female | bare breasts or genitals are visible |
| Lingerie | worn and visible |
| Bikini | worn and visible |

**Screenshot quality**
- female character centred
- face clearly visible
- full body visible
- high-resolution artwork
- good lighting
- sharp image

### Checks that the tags are right
- Each image is sent as its own labelled block: 10 per call at 640 px, Claude Haiku (`curate::rate`, output up to 16k tokens: at 6k, 9 of 21 batches were cut off).
- The answer must have one entry per image; otherwise the call is redone once.
- **A woman is in the shot** only when Claude and the local models agree. When they disagree the shot is asked again at 1024 px, still as its own labelled image (at most 10 a game, in one call); still disagreeing, it is not counted as having a woman. Only the case where the local models find a woman and Claude none is asked again (the other way round, the local check rejects it anyway). Shots the local models find no woman in (or a child-type tag) are not sent to Claude at all: they are rejected whatever it says. Rating batches run 6 at a time, the next starting as one ends. The old gallery (section K) is judged at the same time as the new one is chosen.
- **Body tags:** a tag Claude gave that the local tagger finds no trace of (< 0.05) is dropped.
- Sonnet's final look gets each finalist's tags and character and leaves out a picture whose notes do not match what is visible.
- **Measured** (Haiku, 201 reviewed shots): a woman in the shot agrees with the owner on 195/201; framing class 131/201 (65%); kind 145/201; dialogue box 196/201; Haiku raised `minor_risk` on 19 shots the owner passed (they are dropped: the safe side).
- **Tags used for the score** (precision >= 90%): face clearly visible 94%, sharp 98%, high-res 99%, breasts 100%, large breasts 96%, cleavage 100%, buttocks 100%, hips 95%, thighs 93%, nude female 98%, bikini 100%. **Not used** (still recorded): centred 81%, good lighting 89%, curvy 84%, lingerie 88%, posing 87%, portrait 80%, full body 76%, full body visible 30%, close-up face 29%, anime girl 89%.

### Score
Artwork and CGs rank above ordinary dialogue shots. Matching many similar tags does not add up.

**Main components**

| Part | Weight | Rule |
|---|---|---|
| woman present | 0.30 | 1 if a woman is in the shot, +0.1 per extra woman (max 2); not a count of face, portrait or close-up tags |
| visual quality | 0.20 | the share of: face clearly visible, sharp, high-res (the precise ones) |
| body | 0.15 | breasts, large breasts, cleavage, buttocks, hips, thighs, nude, bikini: capped at 3; nude female or large breasts fills it alone |
| lighting | 0.15 | `select::exposure`: brightness and contrast, 0-1; dark or flat frames low (AUC 0.89 against the owner's good-lighting label). It replaced the frame's technical score (colour, edge detail, contrast), which ranked good gallery shots below the rest (AUC 0.43 on the 201 eval shots: a dialogue box's text and pixelation are all edges) |
| explicit | 0.25 | 1 for a sex act (Claude's `sex_act` tag), 0.6 for nude female, 0 otherwise: an adult catalogue prefers explicit shots; Claude's final pick is told the same, and the cover may be explicit |

**Kind of shot**

| Kind | Adjustment |
|---|---|
| CG | +0.20 |
| character art | +0.10 |
| gameplay or location with a woman | 0 |
| dialogue frame without a box | −0.10 |
| dialogue box visible | −0.40 more |

**Body crop penalty:** −0.15 (`select::FACELESS_BODY`) for 2 or more body tags with no clearly visible face, framed close-up, portrait or upper body (870 of Sonnet's left-out reasons were such crops; on full-body and group CGs a small face is fine: 22 of the 26 eval shots with body tags and no clear face were good ones).

**Close-up penalty:** −0.15 when Claude calls the framing a close-up and the shot isn't a CG. (The person detector's box is the whole body, not the face: no use for this. Claude over-calls close-ups, 43% precision / 86% recall, which only makes the cap stricter.)

**Framing** is one class per shot: close-up, portrait, upper body, thigh-up, full body, group or wide. It is used for variety, not added to the score.

### Variety
- **Similarity to the shots already picked:**
  - same character: 0.6, or 0.9 when the framing is also the same
  - same scene (CLIP): 0.7
  - same place: 0.3
  - close in time: 0.2
- **Next pick:** the highest `score − 0.7 × similarity + 0.1 for a new framing + 0.15 for a character not yet picked + 0.08 for a part of the run (segment) not yet picked` (`select::SEG_BONUS`: it breaks near-ties toward later parts; a clearly better opening shot still wins).
- **Caps** (`select::Caps`, scaled so a small game still reaches 10):
  - per woman: 3, or 2 when the game shows 5 or more, but at least 10 ÷ number of women (The Awakening's opening: 2 women, so 5 each)
  - per place: 2, but at least 10 ÷ number of places
  - ≤3 close-ups or portraits in total, ≤1 per woman
  - ≤1 shot with a dialogue box (or not clean); ≤4 when 60% or more of the accepted shots have one (the game cannot hide it: canvas games)
  - per-woman limits only on 3D games, where "same woman" met its target (section J), and never for an X-rated shot (sex act or nude female): one woman is fine when the shots are explicit
- **Past 10 the caps only set the order:** once 10 are picked, good shots (value ≥ 0.45; before 10 the floor is 0.25) keep filling up to 15 with the per-woman and per-place caps lifted. The similarity penalty, near-duplicates, the close-up and dialogue-box caps still hold. Then a left-out shot scoring 0.15 or more above the weakest pick that shares its woman or place takes its place (Nov 20: one woman found, 10 picked, 32 accepted shots left out as "enough of this woman / place").
- **Sonnet's final look** orders the picks and up to 10 runners-up (25 pictures at most) best first. Its choice is kept whole (only the rejects apply; it drops near-repeats itself), then topped up from the varied pick to 15 and from the rest by score to 10, within the caps (`select::within_caps`).
- **Coverage, when the game has them:** every woman the game showed gets a shot (up to 15), plus at least 1 full body, 1 group and 1 CG.
- **How many:** 10–15, best first; #1 is the cover.

## K. Replacing an older gallery
A run with 10–15 picks may meet a gallery that already has more captured shots. Size alone doesn't decide: an old gallery of repeats or weak shots is replaced.
- **Judge the old shots** (`worker::judge_gallery`): download the gallery's captured shots (the app's and the scraper's, never an admin's), run the local models and Haiku on them, and apply the same rejects as section H.
- **Good shot:** passes the rejects and shows no dialogue box.
- **Repeat:** a good shot too like one already counted (similarity ≥ 0.7: the same scene by CLIP, or a near-duplicate). Counted best first.
- **Rule:** replace when the run's picks ≥ the old gallery's good, distinct shots. Otherwise the old gallery stays.
- **Can't judge** (models not ready, Claude off, or the download fails): the old count rule (the run must have at least as many shots).
- The run summary records the old gallery's numbers (total, good, repeats, rejected by reason).

## I. Local models (`core/src/vision.rs`)
Downloaded once into `<app data>/models` (~680 MB, pinned revisions, sha256 checked), loaded in the background at Start; games played before they are ready use the score-only pick. Run on the CPU: CoreML refused the tagger and CCIP (MPS assertion, "unable to compute").

| Need | Model | Speed (M3 Pro, CPU) |
|---|---|---|
| Find characters | deepghs anime person detector v1.3 s (YOLO) | ~60 ms |
| Woman in the shot; visible tags | WD tagger v3 **ConvNeXt** (girls/boys tags at 0.35, once per shot) | ~0.4-0.75 s |
| Each character: woman or man | CLIP ViT-B/32 on the crop vs fixed "woman"/"man" prompts (agrees with the tagger on 92% of crops) | ~15 ms |
| Anime or 3D (per game, by majority of shots) | CLIP vs fixed "anime illustration"/"3D render" prompts (85% per shot; 8 of 9 games, the miss being a Koikatsu game, anime-styled 3D) | (same pass) |
| Same scene / near-duplicate | CLIP whole image (>= 0.95 duplicate, >= 0.85 same scene) | ~15 ms |
| Same character | CCIP (deepghs), only for the women of shots that pass the rejects | ~0.5 s a crop |

Dropped after measuring: the SwinV2 tagger (3x slower, about as good), YuNet + SFace faces (added nothing to the best rules), an aesthetic model (not needed for the targets), anime_classification (CLIP's prompts do the job). Licences: deepghs detector (MIT, trained with AGPL Ultralytics: to confirm), CCIP (OpenRAIL: to confirm), WD tagger (Apache-2.0), CLIP (MIT).

## J. Proof (bench/eval, `screens-app eval`, `screens-app rate-eval`)
**Gate and feedback:**
- `screens-app eval --baseline bench/eval-baseline.json` fails when a number (resting on 10 cases or more) is more than 3 points worse than the committed baseline. `--save-baseline` writes it after a change meant to move the numbers.
- On the server, `php artisan screens:learn` (Mondays 04:30, `storage/app/screens-learn/<date>.json`) reports kept shots per run per engine against the week before (an alarm below 80%), and what admins did with the picks: `screen_candidates` joined to the audit log, counting only an admin's own deletes, reorders, cover stars and approvals. It also reports the share of reviewed picks deleted per tag, kind and framing, the child check (flagged / cleared / confirmed, and cleared shots an admin then deleted), and the rejects. From those it writes proposals. It changes no setting: a proposal becomes a code change after a look.

**The set:** ~300 screenshots from ~10 games, half anime and half 3D. Claude drafts the labels, and the owner reviews them in a local page.

**Targets**, for anime and for 3D:

| Measure | Target |
|---|---|
| women found | ≥ 90% |
| men let through as women | ≤ 3% |
| same-character precision / recall | ≥ 90% / ≥ 75% |
| tag precision | ≥ 90% per tag used |
| bench galleries | no two picks of one character in one framing; ≥ min(characters, 5) different women; ≤ 3 close-ups; ≤ 1 dialogue box; no shot without a woman |

**Gate:** if 3D same-character recognition misses its target, 3D games use scene and framing variety without per-character caps, and the run report says so. `screens-app eval` prints the numbers.

**Measured on the owner-reviewed set** (201 shots, 9 games: 5 drawn, 4 3D; 175 women cut out and grouped by the owner, 120 pairs checked; 4 games and 18 other shots removed first because Claude flagged a character as possibly under 18):

| Measure | Drawn | 3D |
|---|---|---|
| a woman in the shot found (local) | 99% | 100% |
| a shot without one counted (local; Claude's count then filters) | 0% | 11% |
| same woman: CCIP <= 0.10 and CLIP crop >= 0.90 (drawn) / Sonnet's grouping or CCIP <= 0.10 (3D) | 90% precision, 33% recall: **target missed**, used only to avoid repeats it is sure of; no per-woman limits | 92% precision, 85% recall: **met**; per-woman limits on |

CCIP was trained on Japanese-style anime; two of the drawn games (Academy34, Seeds of Chaos) are Western comic style, where it rarely recognises a character.
