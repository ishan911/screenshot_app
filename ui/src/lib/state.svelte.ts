// The app's state, fed by the engine's events (worker::Event) and the window's own
// calls to it (Tauri commands in app/src/main.rs).

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

export type Config = {
  server: string
  user: string | null
  minutes: number
  keep: number
  workers: number | null
  memory_limit_gb: number | null
  show: boolean
  jev: boolean
  claude: boolean
  doctor: boolean
  namer: boolean
  autostart: boolean
  curate: boolean
  keep_awake: boolean
  segments: boolean
  art_first: boolean
  games_per_chrome: number | null
  claude_model: string | null
}

export type GameRow = {
  id: number
  name: string
  slug: string
  engine: string | null
  thumb: string | null
  screenshots: number
  captured: number
  mirrored: boolean
  repairable: boolean
  last_run: { status: string; kept: number; kept_existing: boolean; at: string } | null
  queue: { id: number; status: string; picked: boolean } | null
  /** published or approved: listed with "Approved too", played only by Play now */
  approved?: boolean
}

export type Worker = {
  slot: number
  gameId: number | null
  game: string | null
  phase: string
  lines: number
  distinct: number
  secondsLeft: number
  segment?: string | null
  restored: number
  aiCalls: number
  frame: string | null
  startedAt: number
}

export type Live = {
  phase: string
  slot: number
  distinct: number
  restored: number
  aiCalls: number
  frame: string | null
}

export type Done = { kept: number; uploaded: number; kept_existing: boolean; reason: string; at: number; outcome: string; summary: Record<string, unknown> }

export const app = $state({
  ready: false,
  connected: false,
  running: false,
  // running for the images queue alone: no game is played
  imagesOnly: false,
  paused: false,
  version: '',
  config: null as Config | null,
  workers: {} as Record<number, Worker>,
  target: 0,
  memory: null as { used: number; limit: number } | null,
  live: {} as Record<number, Live>,
  done: {} as Record<number, Done>,
  // bumped when a game's log changes; the lines live outside the $state proxy (see pushLog)
  logVersion: {} as Record<number, number>,
  // shots kept as new during this session's runs, per game (small JPEGs)
  // `key` is unique in the session: `n` starts again at 1 when a game is replayed (a
  // crash, the doctor's round), and duplicate keys in a keyed {#each} throw in Svelte
  shots: {} as Record<number, { key: number; round: number; n: number; score: number; src: string }[]>,
  generalVersion: 0,
  chrome: null as null | { got: number; total: number },
  // Claude off for the account (no credit, a spend cap, the key refused): why, or null
  claudeDown: null as null | string,
  // the local vision models' first download (null: ready or not started)
  models: null as null | { done: number; total: number; error: string | null },
  usage: null as null | { jev_calls: number; jev_daily_calls: number; claude_usd: number; claude_daily_usd: number; jev_ready: boolean; claude_ready: boolean; claude_models?: string[] },
  toast: '' as string,
  startError: '' as string,
  aiKeys: { jev: false, claude: false },
  played: 0,
})

const slotGame: Record<number, number> = {}
let shotSeq = 0
// per game: the last shot number and the round (a replay restarts the numbering)
const shotRound: Record<number, { lastN: number; round: number }> = {}

// Logs are plain arrays outside the $state proxy, with a version number in `app` to
// redraw: trimming a proxied 800-line array rewrote every index's signal for each new
// line (about 100 lines a minute with 6 workers), which kept the window busy and tabs
// slow to answer. Only the last lines are kept; the log files on disk have them all.
export type LogLine = { id: number; text: string; cls: string }
export const LOG_KEEP = 100
const GENERAL_KEEP = 200
const logStore: Record<number, LogLine[]> = {}
let generalStore: LogLine[] = []
let lineSeq = 0

function lineClass(l: string) {
  return /error|failed|missing/i.test(l) ? 'text-rose-300'
    : /restored|Uploaded/i.test(l) ? 'text-emerald-300'
    : /\[(jev|claude|doctor|namer|memory)\]/i.test(l) ? 'text-fuchsia-300' : ''
}

function pushLog(gameId: number | undefined, line: string) {
  const text = `${new Date().toLocaleTimeString()} ${line}`
  const entry = { id: ++lineSeq, text, cls: lineClass(text) }
  if (gameId === undefined) {
    generalStore.push(entry)
    // trimmed in chunks: one cut every 50 lines, not one per line
    if (generalStore.length > GENERAL_KEEP + 50) generalStore = generalStore.slice(-GENERAL_KEEP)
    app.generalVersion++
    return
  }
  const l = (logStore[gameId] ??= [])
  l.push(entry)
  if (l.length > LOG_KEEP + 50) logStore[gameId] = l.slice(-LOG_KEEP)
  app.logVersion[gameId] = (app.logVersion[gameId] ?? 0) + 1
}

/** A game's last log lines (read `app.logVersion[gameId]` first to redraw on change). */
export function gameLog(gameId: number): LogLine[] {
  void app.logVersion[gameId]
  return (logStore[gameId] ?? []).slice(-LOG_KEEP)
}

export function generalLog(): LogLine[] {
  void app.generalVersion
  return generalStore.slice(-GENERAL_KEEP)
}

export function toast(text: string) {
  app.toast = text
  setTimeout(() => { if (app.toast === text) app.toast = '' }, 4000)
}

export async function refresh() {
  const s = await invoke<{ config: Config; connected: boolean; running: boolean; images_only: boolean; paused: boolean; version: string; ai_keys: { jev: boolean; claude: boolean } }>('load')
  Object.assign(app, { config: s.config, connected: s.connected, running: s.running, imagesOnly: s.running && s.images_only, paused: s.paused, version: s.version, aiKeys: s.ai_keys, ready: true })
  if (s.connected) loadUsage()
}

export async function loadUsage() {
  try {
    app.usage = await invoke('ai_usage')
  } catch {
    app.usage = null
  }
}

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T | undefined> {
  try {
    return await invoke<T>(cmd, args)
  } catch (e) {
    toast(String(e))
    return undefined
  }
}

// Finished games whose log, shots and report the window keeps (newest): with 6
// workers all day the window held every game's shots and grew to gigabytes. The log
// files on disk keep everything.
const KEEP_GAMES = 30
const finishedOrder: number[] = []
function forgetOld(gameId: number) {
  const i = finishedOrder.indexOf(gameId)
  if (i >= 0) finishedOrder.splice(i, 1)
  finishedOrder.push(gameId)
  while (finishedOrder.length > KEEP_GAMES) {
    const old = finishedOrder.shift()!
    if (app.live[old]) continue
    delete app.shots[old]
    delete logStore[old]
    delete app.logVersion[old]
    delete app.done[old]
    delete shotRound[old]
  }
}

let listening = false
export async function listenAll() {
  if (listening) return
  listening = true
  // events are applied once per screen refresh, in order: six workers' logs and
  // progress arriving one by one re-rendered the window for each
  let pending: any[] = []
  let scheduled = false
  await listen<any>('screens', ({ payload }) => {
    pending.push(payload)
    if (!scheduled) {
      scheduled = true
      requestAnimationFrame(() => {
        scheduled = false
        const batch = pending
        pending = []
        for (const e of batch) apply(e)
      })
    }
  })
  function apply(e: any) {
    switch (e.type) {
      case 'phase': {
        if (e.game_id != null) slotGame[e.slot] = e.game_id
        if (e.phase === 'stopped') {
          delete app.workers[e.slot]
          break
        }
        const old = app.workers[e.slot]
        if (!old || old.gameId !== e.game_id) {
          // a new run of this game: "this run" shots start empty
          if (e.game_id != null) {
            delete app.shots[e.game_id]
            delete shotRound[e.game_id]
          }
          app.workers[e.slot] = { slot: e.slot, gameId: e.game_id, game: e.game, phase: e.phase, lines: 0, distinct: 0, secondsLeft: 0, restored: 0, aiCalls: 0, frame: null, startedAt: Date.now() }
        } else {
          app.workers[e.slot].game = e.game
          app.workers[e.slot].phase = e.phase
        }
        if (e.game_id != null) {
          if (!app.live[e.game_id]) app.live[e.game_id] = { phase: e.phase, slot: e.slot, distinct: 0, restored: 0, aiCalls: 0, frame: null }
          else app.live[e.game_id].phase = e.phase
        }
        pushLog(e.game_id ?? undefined, `[${e.phase}]`)
        break
      }
      case 'progress': {
        const w = app.workers[e.slot]
        if (w) Object.assign(w, { lines: e.progress.lines, distinct: e.progress.distinct, secondsLeft: e.progress.seconds_left, segment: e.progress.segment, restored: e.restored, aiCalls: e.ai_calls })
        const l = app.live[e.game_id]
        if (l) Object.assign(l, { distinct: e.progress.distinct, restored: e.restored, aiCalls: e.ai_calls })
        break
      }
      case 'frame': {
        const src = `data:image/jpeg;base64,${e.jpeg_b64}`
        if (app.workers[e.slot]) app.workers[e.slot].frame = src
        if (app.live[e.game_id]) app.live[e.game_id].frame = src
        break
      }
      case 'shot': {
        if (!app.shots[e.game_id]) app.shots[e.game_id] = []
        const r = (shotRound[e.game_id] ??= { lastN: 0, round: 0 })
        if (e.n <= r.lastN) r.round++
        r.lastN = e.n
        app.shots[e.game_id].push({ key: ++shotSeq, round: r.round, n: e.n, score: e.score, src: `data:image/jpeg;base64,${e.jpeg_b64}` })
        if (app.shots[e.game_id].length > 40) app.shots[e.game_id] = app.shots[e.game_id].slice(-30)
        break
      }
      case 'log':
        pushLog(app.workers[e.slot]?.gameId ?? slotGame[e.slot], e.line)
        break
      case 'finished':
        pushLog(e.game_id, `[finished] ${e.outcome}: ${e.kept} kept, ${e.uploaded} uploaded (${e.reason})`)
        app.done[e.game_id] = { kept: e.kept, uploaded: e.uploaded, kept_existing: e.kept_existing, reason: e.reason, at: Date.now(), outcome: e.outcome ?? '', summary: e.summary ?? {} }
        delete app.live[e.game_id]
        forgetOld(e.game_id)
        app.played++
        loadUsage()
        break
      case 'workers':
        app.target = e.target
        break
      case 'models':
        app.models = e.error ? { done: 0, total: 0, error: e.error } : e.done >= e.total ? null : { done: e.done, total: e.total, error: null }
        break
      case 'memory':
        app.memory = { used: e.used_gb, limit: e.limit_gb }
        break
      case 'idle':
        app.workers[e.slot] = { slot: e.slot, gameId: null, game: null, phase: 'waiting for a game', lines: 0, distinct: 0, secondsLeft: 0, restored: 0, aiCalls: 0, frame: null, startedAt: Date.now() }
        break
    }
  }
  await listen<any>('account', ({ payload }) => {
    app.claudeDown = payload.claude ?? null
  })
  await listen<any>('chrome', ({ payload }) => {
    app.chrome = payload.got >= payload.total ? null : payload
  })
  await listen('stopped', () => {
    app.running = false
    app.imagesOnly = false
    app.workers = {}
  })
  await listen<any>('connected', ({ payload }) => {
    if (payload.ok) {
      toast('Connected.')
      refresh()
    } else {
      toast(`Could not connect: ${payload.error}`)
    }
  })
}

/** Slot numbers from here are the images lanes (worker.rs IMAGE_SLOT), not players. */
export const IMAGE_SLOT = 1000

/** The header's Images only: every Ren'Py, RPG Maker, Twine and HTML game short on screenshots, no play. */
export async function imagesAuto() {
  const wasRunning = app.running
  const r = await call<[number, number]>('images_auto')
  if (!r) return
  const [added, waiting] = r
  if (!waiting) {
    toast('No Ren\'Py, RPG Maker, Twine or HTML game is short on screenshots that was not fetched already (see the Images only list).')
    return
  }
  if (!wasRunning) Object.assign(app, { imagesOnly: true, paused: false, startError: '' })
  app.running = true
  toast(`${added} game(s) added, ${waiting} to fetch: images only, no play.`)
}

/** "Images only": the games' own art, no play. Starts the app for it when nothing runs. */
export async function imagesOnly(games: { id: number; name: string }[]) {
  const wasRunning = app.running
  const n = await call<number>('images_add', { games: games.map((g) => [g.id, g.name]) })
  if (n === undefined) return false
  if (!wasRunning) Object.assign(app, { imagesOnly: true, paused: false, startError: '' })
  app.running = true
  toast(`${n} game(s) added to Images only: fetched on this computer, not played.`)
  return true
}

export function fmtAgo(iso: string | null | undefined) {
  if (!iso) return ''
  const s = (Date.now() - new Date(iso).getTime()) / 1000
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.floor(s / 60)} min ago`
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`
  return `${Math.floor(s / 86400)} d ago`
}
