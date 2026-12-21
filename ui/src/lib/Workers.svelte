<script lang="ts">
  import { app, IMAGE_SLOT } from './state.svelte'

  let { onopen, selected = null }: { onopen: (id: number) => void; selected?: number | null } = $props()

  const workers = $derived(Object.values(app.workers).sort((a, b) => a.slot - b.slot))
  const budget = $derived((app.config?.minutes ?? 5) * 60)

  // the time on the current game (play, choosing and upload), ticking once a second
  let now = $state(Date.now())
  $effect(() => {
    const t = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(t)
  })
  const clock = (ms: number) => {
    const s = Math.max(0, Math.floor(ms / 1000))
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`
  }

  const phaseColor: Record<string, string> = {
    'starting run': 'bg-sky-500/20 text-sky-300',
    'opening window': 'bg-sky-500/20 text-sky-300',
    preparing: 'bg-sky-500/20 text-sky-300',
    'loading game': 'bg-sky-500/20 text-sky-300',
    'waiting for a game': 'bg-zinc-800 text-zinc-400',
    playing: 'bg-emerald-500/20 text-emerald-300',
    healing: 'bg-amber-500/20 text-amber-300',
    naming: 'bg-fuchsia-500/20 text-fuchsia-300',
    'fetching art': 'bg-emerald-500/20 text-emerald-300',
    choosing: 'bg-fuchsia-500/20 text-fuchsia-300',
    uploading: 'bg-brand-500/20 text-brand-100',
  }
</script>

<div class="flex gap-3 overflow-x-auto px-4 pb-3">
  {#each workers as w (w.slot)}
    <button
      class="group w-72 shrink-0 overflow-hidden rounded-xl border bg-zinc-900 text-left transition {w.gameId ? 'border-zinc-800 hover:border-brand-600' : 'cursor-default border-zinc-800/60'} {w.gameId && w.gameId === selected ? 'border-brand-500 ring-1 ring-brand-500' : ''}"
      disabled={!w.gameId}
      title={w.gameId ? 'Open this game' : 'Waiting for a game'}
      onclick={() => w.gameId && onopen(w.gameId)}
    >
      <div class="relative aspect-video bg-zinc-950">
        {#if w.frame}
          <img src={w.frame} alt="" class="h-full w-full object-cover" />
        {:else}
          <div class="grid h-full place-items-center text-xs text-zinc-600">{(w.slot >= IMAGE_SLOT && w.segment) || w.phase || 'starting'}</div>
        {/if}
        {#if !w.phase.startsWith('failed')}
          <span class="chip absolute left-2 top-2 {phaseColor[w.phase] ?? 'bg-zinc-800 text-zinc-300'}">{w.phase}</span>
        {/if}
        <span class="chip absolute right-2 top-2 bg-black/60 text-zinc-300">{w.slot >= IMAGE_SLOT ? 'images only' : `worker ${w.slot + 1}`}</span>
        {#if w.gameId}
          <span class="chip absolute bottom-2 right-2 bg-black/70 font-mono tabular-nums text-zinc-100" title={w.slot >= IMAGE_SLOT ? 'time on this game: downloading, checking, choosing and uploading its images (it is not played)' : 'time on this game'}>⏱ {clock(now - w.startedAt)}</span>
        {/if}
      </div>
      <div class="p-2.5">
        <div class="truncate text-sm font-medium">{w.game ?? 'Waiting for a game'}</div>
        <div class="mt-1 flex gap-3 text-[11px] text-zinc-400">
          <span title="new screenshots">📷 {w.distinct}</span>
          <span title="dialogue lines">💬 {w.lines}</span>
          <span title="files restored">🛠 {w.restored}</span>
          <span title="AI calls">✨ {w.aiCalls}</span>
          {#if w.segment && w.slot < IMAGE_SLOT}<span title="the run's part: the opening, then later parts (skip: playing on without shots)">⏩ {w.segment}</span>{/if}
        </div>
        {#if w.phase.startsWith('failed')}
          <p class="mt-1.5 line-clamp-3 text-[11px] leading-snug text-rose-300">{w.phase}</p>
        {/if}
        {#if w.phase === 'playing'}
          <div class="mt-2 h-1 overflow-hidden rounded bg-zinc-800">
            <div class="h-full bg-brand-500 transition-all" style="width: {Math.max(2, 100 - (w.secondsLeft / budget) * 100)}%"></div>
          </div>
        {/if}
      </div>
    </button>
  {:else}
    <div class="w-full rounded-xl border border-dashed border-zinc-800 p-5 text-center text-sm text-zinc-500">
      {#if app.startError}
        <div class="text-left text-rose-300">
          <div class="mb-1 font-medium">Could not start</div>
          <div class="whitespace-pre-wrap break-words font-mono text-xs">{app.startError}</div>
          <div class="mt-2 text-xs text-zinc-400">Press Start to try again. Details are in Settings → App log → Open log folder.</div>
        </div>
      {:else if app.chrome}
        {@const pct = app.chrome.total ? (app.chrome.got / app.chrome.total) * 100 : 0}
        <div class="mx-auto max-w-md">
          <div class="mb-2 flex justify-between text-xs">
            <span class="text-zinc-300">Getting the app's own Chrome (once)</span>
            <span class="tabular-nums text-zinc-400">{Math.round(app.chrome.got / 1048576)} / {Math.round(app.chrome.total / 1048576)} MB</span>
          </div>
          <div class="h-1.5 overflow-hidden rounded-full bg-zinc-800">
            <div class="h-full rounded-full bg-brand-500 transition-[width] duration-300 ease-out" style="width: {pct}%"></div>
          </div>
        </div>
      {:else if app.imagesOnly}
        Fetching images only: no game is played. Press <b class="text-zinc-300">Start</b> to play the queue too.
      {:else if app.running}
        Starting Chrome and the first game…
      {:else}
        Not playing. Press <b class="text-zinc-300">Start</b> to work through the queue, or pick games below and press <b class="text-zinc-300">Play now</b>.
      {/if}
    </div>
  {/each}
</div>
