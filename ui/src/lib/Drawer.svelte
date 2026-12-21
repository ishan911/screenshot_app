<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import { app, call, gameLog, imagesOnly, LOG_KEEP, toast } from './state.svelte'

  let { gameId, onclose }: { gameId: number; onclose: () => void } = $props()

  const live = $derived(app.live[gameId])
  const done = $derived(app.done[gameId])
  const name = $derived(Object.values(app.workers).find((w) => w.gameId === gameId)?.game ?? `Game #${gameId}`)
  let box: HTMLDivElement | undefined = $state()
  let filter = $state<'all' | 'errors' | 'ai' | 'repair'>('all')
  let tab = $state<'shots' | 'log'>('shots')

  type GalleryShot = { id: number; thumb: string; url: string; alt: string | null; source: string | null; file: string; at: string | null }
  let gallery = $state<GalleryShot[] | null>(null)
  let galleryError = $state('')
  let big = $state<{ src: string; caption: string } | null>(null)
  const runShots = $derived(app.shots[gameId] ?? [])

  async function loadGallery() {
    galleryError = ''
    try {
      gallery = ((await invoke<{ data: GalleryShot[] }>('screenshots', { id: gameId })).data)
    } catch (e) {
      galleryError = String(e)
    }
  }
  // on open, and when another game is shown
  $effect(() => {
    void gameId
    loadGallery()
  })

  // the shown game finishing while the panel is open closes it (a panel opened on an
  // already finished game stays: only a finish after it was shown counts)
  let openedGame: number | null = null
  let doneAtOpen: number | undefined
  $effect(() => {
    const at = done?.at
    if (openedGame !== gameId) {
      openedGame = gameId
      doneAtOpen = at
    } else if (at !== undefined && at !== doneAtOpen) {
      onclose()
    }
  })

  const sourceLabel = (s: string | null) => (s === 'browser-capture' ? 'captured by the app' : s === 'pghub-capture' ? 'captured by the server' : 'uploaded by an admin')

  // the log is read only while its tab is open: the Screenshots tab does no log work
  const log = $derived(tab === 'log' ? gameLog(gameId) : [])
  const visible = $derived(
    filter === 'all' ? log
    : log.filter((l) =>
      filter === 'errors' ? /error|failed|missing|404|stuck/i.test(l.text)
      : filter === 'ai' ? /\[(jev|claude|memory|doctor|namer|ai)\]/i.test(l.text)
      : /repair|restored/i.test(l.text)),
  )

  // follow new lines only while the view is at the bottom (reading earlier lines is
  // not interrupted)
  let atBottom = true
  function onScroll() {
    if (box) atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40
  }
  $effect(() => {
    void visible.length
    if (box && atBottom) requestAnimationFrame(() => box && (box.scrollTop = box.scrollHeight))
  })

  async function replay() {
    if ((await call('play_now', { ids: [gameId] })) === undefined) return
    app.imagesOnly = false
    app.running = true
    toast('It will play again next on this computer.')
  }

  function openAdmin() {
    if (app.config?.server) window.open(`${app.config.server}/filament-admin/games/${gameId}/edit`, '_blank')
  }
</script>

<svelte:window onkeydown={(e) => { if (e.key === 'Escape') { if (big) big = null; else onclose() } }} />
<!-- a side panel, not a modal: a click on another card or game row switches it to
     that game (a backdrop swallowed those clicks and only closed the panel) -->
<aside class="fixed right-0 top-0 z-40 flex h-full w-[620px] flex-col border-l border-zinc-800 bg-zinc-950 shadow-[-24px_0_48px_rgba(0,0,0,0.6)]">
  <header class="flex items-center gap-3 border-b border-zinc-800 p-4">
    <div class="min-w-0 flex-1">
      <h2 class="truncate text-base font-semibold">{name}</h2>
      <p class="text-xs text-zinc-400">
        {#if live}{live.phase} · {live.distinct} new shots · {live.restored} files restored · {live.aiCalls} AI calls
        {:else if done}finished: {done.kept_existing ? 'the existing gallery was better' : `${done.uploaded} uploaded`} ({done.reason})
        {:else}not played in this session{/if}
      </p>
    </div>
    <button class="btn-ghost" title="Fetch the game's own art (Ren'Py web, RPG Maker, Twine) without playing it" onclick={() => imagesOnly([{ id: gameId, name }])}>🖼 Images only</button>
    <button class="btn-ghost" onclick={replay}>↻ Play again</button>
    <button class="btn-ghost" onclick={openAdmin}>Open in admin</button>
    <button class="btn-ghost" title="Close (Esc)" onclick={onclose}>✕</button>
  </header>
  {#if live?.frame}
    <img src={live.frame} alt="" class="max-h-48 w-full border-b border-zinc-800 bg-black object-contain" />
  {/if}
  {#if done}
    {@const bad = ['broken_load', 'unresponsive', 'loop', 'error'].includes(done.outcome)}
    <div class="border-b border-zinc-800 p-4 text-xs">
      <div class="mb-2 flex items-center gap-2">
        <span class="chip {bad ? 'bg-rose-500/15 text-rose-300' : 'bg-emerald-500/15 text-emerald-300'}">{done.outcome.replace('_', ' ')}</span>
        <span class="text-zinc-300">{done.reason}</span>
      </div>
      <dl class="grid grid-cols-[9rem_1fr] gap-x-3 gap-y-1 text-zinc-400">
        {#each Object.entries(done.summary) as [k, v]}
          {#if k !== 'why it stopped'}
            <dt class="text-zinc-500">{k}</dt>
            <dd class="break-words text-zinc-300">{Array.isArray(v) ? (v.length ? v.join(' · ') : 'none') : v && typeof v === 'object' ? Object.entries(v).map(([a, b]) => `${a}: ${b && typeof b === 'object' ? Object.entries(b).map(([x, y]) => `${x} ${y}`).join(', ') || 'none' : b}`).join(' · ') : String(v ?? '—')}</dd>
          {/if}
        {/each}
      </dl>
    </div>
  {/if}
  <div class="flex gap-1 border-b border-zinc-800 px-4 pt-2 text-sm">
    <button class="rounded-t px-3 py-1.5 {tab === 'shots' ? 'bg-zinc-800 text-white' : 'text-zinc-400 hover:text-zinc-200'}" onclick={() => (tab = 'shots')}>
      Screenshots <span class="text-xs text-zinc-500">{(gallery?.length ?? 0)}{runShots.length ? ` · ${runShots.length} this run` : ''}</span>
    </button>
    <button class="rounded-t px-3 py-1.5 {tab === 'log' ? 'bg-zinc-800 text-white' : 'text-zinc-400 hover:text-zinc-200'}" onclick={() => (tab = 'log')}>
      Log
    </button>
  </div>

  {#if tab === 'shots'}
    <div class="min-h-0 flex-1 overflow-auto p-4">
      {#if runShots.length}
        <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-zinc-400">Kept during this run <span class="font-normal normal-case text-zinc-500">(best are picked and uploaded at the end)</span></h3>
        <div class="mb-5 grid grid-cols-3 gap-2">
          {#each runShots as s (s.key)}
            {@const label = s.round ? `#${s.n} (replay ${s.round})` : `#${s.n}`}
            <button class="group relative overflow-hidden rounded border border-zinc-800 hover:border-brand-500" onclick={() => (big = { src: s.src, caption: `Run shot ${label} · score ${s.score.toFixed(1)}` })}>
              <img src={s.src} alt="" decoding="async" class="aspect-video w-full object-cover" />
              <span class="absolute left-1 top-1 rounded bg-black/60 px-1 text-[10px] text-zinc-300">{label}</span>
            </button>
          {/each}
        </div>
      {/if}
      <h3 class="mb-2 flex items-center text-xs font-semibold uppercase tracking-wide text-zinc-400">
        Gallery on the site
        <button class="ml-auto font-normal normal-case text-zinc-500 hover:text-zinc-300" onclick={loadGallery}>↻ refresh</button>
      </h3>
      {#if galleryError}
        <p class="text-xs text-rose-300">{galleryError}</p>
      {:else if gallery === null}
        <p class="text-xs text-zinc-500">Loading…</p>
      {:else if !gallery.length}
        <p class="text-xs text-zinc-500">No screenshots yet.</p>
      {:else}
        <div class="grid grid-cols-3 gap-2">
          {#each gallery as g (g.id)}
            <button class="group overflow-hidden rounded border border-zinc-800 text-left hover:border-brand-500" onclick={() => (big = { src: g.url, caption: `${g.alt ?? g.file} · ${sourceLabel(g.source)}` })}>
              <img src={g.thumb} alt={g.alt ?? ''} loading="lazy" class="aspect-video w-full bg-zinc-900 object-cover" />
              <div class="truncate px-1.5 py-1 text-[11px] {g.alt ? 'text-zinc-300' : 'text-zinc-500'}">{g.alt ?? g.file}</div>
            </button>
          {/each}
        </div>
      {/if}
    </div>
  {:else}
  <div class="flex gap-1 border-b border-zinc-800 px-4 py-2 text-xs">
    {#each ['all', 'errors', 'repair', 'ai'] as f}
      <button class="rounded px-2 py-1 {filter === f ? 'bg-zinc-800 text-white' : 'text-zinc-400 hover:text-zinc-200'}" onclick={() => (filter = f as typeof filter)}>{f}</button>
    {/each}
    <span class="ml-auto text-zinc-500">last {LOG_KEEP} lines (the log file has them all)</span>
  </div>
  <div bind:this={box} onscroll={onScroll} class="min-h-0 flex-1 overflow-auto p-3 font-mono text-[11px] leading-relaxed text-zinc-300">
    {#each visible as line (line.id)}
      <div class="whitespace-pre-wrap {line.cls}">{line.text}</div>
    {:else}
      <div class="text-zinc-600">No log for this game in this session.</div>
    {/each}
  </div>
  {/if}

</aside>

{#if big}
  <div class="fixed inset-0 z-50 grid place-items-center bg-black/85 p-8" role="presentation" onclick={() => (big = null)}>
    <figure class="max-h-full max-w-5xl">
      <img src={big.src} alt="" class="max-h-[80vh] rounded shadow-2xl" />
      <figcaption class="mt-2 text-center text-sm text-zinc-300">{big.caption}</figcaption>
    </figure>
  </div>
{/if}
