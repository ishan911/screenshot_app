<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import Images from './Images.svelte'
  import { app, call, fmtAgo, imagesOnly, toast, type GameRow } from './state.svelte'

  let { onopen }: { onopen: (id: number) => void } = $props()

  type Sort = 'screenshots' | 'captured' | 'name' | 'last_run' | 'id'
  let sort = $state<Sort>('screenshots')
  let dir = $state<'asc' | 'desc'>('asc')
  let q = $state('')
  let engine = $state('')
  let mirrored = $state('')
  let neverRun = $state(false)
  let lastFailed = $state(false)
  // games with at most this many screenshots ('' = any)
  let maxShots = $state('')
  // published / approved games too (the queue never plays them; Play now does)
  let withApproved = $state(false)

  let rows = $state<GameRow[]>([])
  let page = $state(0)
  let lastPage = $state(1)
  let total = $state(0)
  let loading = $state(false)
  let preparing = $state(false)
  let selected = $state<Set<number>>(new Set())
  let sentinel: HTMLDivElement | undefined = $state()

  // games skipped because their original is missing game files too (a run that did
  // not play flagged them on the server); "Play again" clears one
  type Broken = { game_id: number; name: string; missing: string[]; reason: string | null; runs: number; flagged_at: string | null }
  let broken = $state<Broken[]>([])
  let showBroken = $state(false)
  // the "Images only" list (its games' names: a selection may span pages)
  let showImages = $state(false)
  let imagesCount = $state(0)
  async function loadBroken() {
    try {
      broken = (await invoke<{ data: Broken[] }>('broken')).data
    } catch {
      // an older server without the list: nothing to show
    }
  }
  $effect(() => {
    void app.played
    loadBroken()
  })
  async function unbreak(b: Broken) {
    await call('unbreak', { id: b.game_id })
    toast(`${b.name} will be played again.`)
    broken = broken.filter((x) => x.game_id !== b.game_id)
    want('refresh', 0)
  }

  function query(p: number, perPage = 60): [string, string][] {
    const out: [string, string][] = [['sort', sort], ['dir', dir], ['page', String(p)], ['per_page', String(perPage)]]
    if (q.trim()) out.push(['q', q.trim()])
    if (engine) out.push(['engine', engine])
    if (mirrored) out.push(['mirrored', mirrored])
    if (neverRun) out.push(['never_run', '1'])
    if (lastFailed) out.push(['last_failed', '1'])
    if (maxShots !== '') out.push(['max_screenshots', maxShots])
    if (withApproved) out.push(['approved', '1'])
    return out
  }

  // One list request at a time. Every trigger (filters, search, a finished game, the
  // end of the list) asks for what it wants; a request in flight is never joined by a
  // second, and only the newest wish runs after it (the server's list is heavy).
  type Want = 'reset' | 'more' | 'refresh'
  let wanted: Want | null = null
  // when finished games' own rows were last fetched
  let refreshedAt = Date.now()
  let inFlight = false
  let timer: ReturnType<typeof setTimeout> | undefined
  let retry: ReturnType<typeof setTimeout> | undefined

  function want(w: Want, delay = 250) {
    // a reset outranks anything waiting; "more" never replaces a pending reset
    if (wanted === 'reset' && w !== 'reset') return
    wanted = w
    clearTimeout(timer)
    timer = setTimeout(pump, delay)
  }

  async function pump() {
    if (inFlight || !wanted) return
    const w = wanted
    wanted = null
    if (w === 'more' && page >= lastPage) return
    inFlight = true
    loading = true
    // refresh: the first page only, merged into the rows shown by id (re-fetching every
    // row scrolled so far after each finished game redrew the whole table)
    const params = w === 'more' ? query(page + 1) : query(1)
    let res: { data: GameRow[]; meta: { page: number; last_page: number; total: number } } | undefined
    try {
      res = await invoke('games', { query: params })
      preparing = false
    } catch (e) {
      if (String(e) === 'preparing') {
        // the server builds its list the first time: ask again shortly, no error
        preparing = true
        clearTimeout(retry)
        retry = setTimeout(() => want('reset', 0), 20000)
      } else {
        toast(String(e))
      }
    }
    inFlight = false
    loading = false
    if (res) {
      // a newer reset is waiting: this answer is out of date
      if (wanted !== 'reset') {
        if (w === 'refresh') {
          const fresh = new Map(res.data.map((r) => [r.id, r]))
          rows = rows.length > res.data.length ? [...res.data, ...rows.slice(res.data.length).filter((r) => !fresh.has(r.id))] : res.data
          // games that finished since the last refresh, further down than page 1: their
          // own rows (their counts showed "0 +14" until the list was reloaded)
          const ids = Object.entries(app.done)
            .filter(([id, d]) => d.at > refreshedAt && !fresh.has(Number(id)) && rows.some((r) => r.id === Number(id)))
            .map(([id]) => id)
          refreshedAt = Date.now()
          if (ids.length) {
            try {
              const got: { data: GameRow[] } = await invoke('games', { query: [['ids', ids.slice(0, 100).join(',')]] })
              const byId = new Map(got.data.map((r) => [r.id, r]))
              rows = rows.map((r) => byId.get(r.id) ?? r)
            } catch {
              // an older server without `ids`: the row updates on the next reload
            }
          }
        } else {
          rows = w === 'more' ? [...rows, ...res.data] : res.data
          page = res.meta.page
        }
        lastPage = res.meta.last_page
        total = res.meta.total
      }
    }
    if (wanted) pump()
  }

  $effect(() => {
    void [sort, dir, engine, mirrored, neverRun, lastFailed, q, maxShots, withApproved]
    want('reset', q ? 300 : 0)
  })
  // a finished game: its counts changed
  $effect(() => {
    void app.played
    if (app.played) want('refresh', 1000)
  })

  $effect(() => {
    if (!sentinel) return
    const io = new IntersectionObserver((e) => { if (e[0].isIntersecting && rows.length) want('more', 0) }, { rootMargin: '400px' })
    io.observe(sentinel)
    return () => io.disconnect()
  })

  function setSort(s: Sort) {
    if (sort === s) dir = dir === 'asc' ? 'desc' : 'asc'
    else { sort = s; dir = s === 'last_run' ? 'desc' : 'asc' }
  }

  function toggle(id: number) {
    const s = new Set(selected)
    s.has(id) ? s.delete(id) : s.add(id)
    selected = s
  }

  const allShown = $derived(rows.length > 0 && rows.every((r) => selected.has(r.id)))
  function toggleAll() {
    selected = allShown ? new Set() : new Set(rows.map((r) => r.id))
  }

  async function queueSel() {
    const n = await call<number>('queue', { ids: [...selected] })
    if (n !== undefined) {
      toast(`${n} game(s) queued: any connected app plays them next.`)
      selected = new Set()
      want('reset', 0)
    }
  }

  async function playNow() {
    if ((await call('play_now', { ids: [...selected] })) === undefined) return
    toast(`${selected.size} game(s) will play next on this computer.`)
    app.running = true
    app.imagesOnly = false
    selected = new Set()
  }

  async function imagesSel() {
    const names = new Map(rows.map((r) => [r.id, r.name]))
    if (await imagesOnly([...selected].map((id) => ({ id, name: names.get(id) ?? `Game #${id}` })))) selected = new Set()
  }

  const arrow = (s: Sort) => (sort === s ? (dir === 'asc' ? '↑' : '↓') : '')
  const engines = ['renpy', 'rpgm', 'html5', 'unity', 'godot', 'twine', 'flash', 'iframe']
</script>

<div class="flex min-h-0 flex-1 flex-col">
  <div class="flex flex-wrap items-center gap-2 border-b border-zinc-800 px-4 py-2.5">
    <input class="input w-64" placeholder="Search games…" bind:value={q} />
    <select class="input" bind:value={engine}>
      <option value="">All engines</option>
      {#each engines as e}<option value={e}>{e}</option>{/each}
    </select>
    <select class="input" bind:value={mirrored}>
      <option value="">Any host</option>
      <option value="1">On our CDN (repairable)</option>
      <option value="0">Hosted elsewhere</option>
    </select>
    <select class="input" bind:value={maxShots} title="Only games with at most this many screenshots in their gallery">
      <option value="">Any number of screenshots</option>
      <option value="0">No screenshots</option>
      {#each [1, 2, 3, 4, 5, 8, 10, 15] as n}<option value={String(n)}>At most {n} screenshot{n > 1 ? 's' : ''}</option>{/each}
    </select>
    <label class="flex items-center gap-1.5 text-sm text-zinc-300"><input type="checkbox" bind:checked={neverRun} /> Never played</label>
    <label class="flex items-center gap-1.5 text-sm text-zinc-300"><input type="checkbox" bind:checked={lastFailed} /> Last run failed</label>
    <label class="flex items-center gap-1.5 text-sm text-zinc-300" title="Published and approved games too. The queue never plays them; Play now does, and its shots replace the gallery only when the run is better.">
      <input type="checkbox" bind:checked={withApproved} /> Approved too</label>
    <button
      class="rounded px-2 py-1 text-sm {showBroken ? 'bg-rose-500/20 text-rose-200' : broken.length ? 'text-rose-300 hover:bg-zinc-800' : 'text-zinc-500 hover:bg-zinc-800'}"
      title="Games skipped because their original is missing game files too"
      onclick={() => { showBroken = !showBroken; showImages = false }}>Broken at the source ({broken.length})</button>
    <button
      class="rounded px-2 py-1 text-sm {showImages ? 'bg-brand-600/20 text-brand-100' : 'text-zinc-400 hover:bg-zinc-800'}"
      title="Games whose own images are fetched without playing them; send them to a full run from here"
      onclick={() => { showImages = !showImages; showBroken = false }}>Images only ({imagesCount})</button>
    <span class="ml-auto text-sm text-zinc-500">{total.toLocaleString()} games</span>
    {#if selected.size && !showImages && !showBroken}
      <span class="text-sm text-zinc-300">{selected.size} selected</span>
      <button class="btn-ghost" title="Fetch the games' own art (Ren'Py web, RPG Maker, Twine) on this computer, without playing them. A separate queue: each can still be queued for a full run." onclick={imagesSel}>🖼 Images only</button>
      <button class="btn-ghost" onclick={queueSel}>Queue</button>
      <button class="btn-primary" onclick={playNow}>▶ Play now</button>
    {/if}
  </div>

  <Images shown={showImages} {onopen} bind:count={imagesCount} />
  {#if showImages}
    <!-- the list above -->
  {:else if showBroken}
  <div class="min-h-0 flex-1 overflow-auto p-4">
    <p class="mb-3 text-xs text-zinc-400">Not played: auto-repair asked the original for these files and it does not have them either, and the run did not play. Re-upload the game, then Play again.</p>
    {#each broken as b (b.game_id)}
      <div class="mb-2 rounded border border-zinc-800 p-3">
        <div class="flex items-center gap-3">
          <button class="min-w-0 flex-1 truncate text-left font-medium hover:text-brand-100" onclick={() => onopen(b.game_id)}>{b.name}</button>
          <span class="text-xs text-zinc-500">{b.runs} run{b.runs > 1 ? 's' : ''} · {fmtAgo(b.flagged_at)}</span>
          <button class="btn-ghost" onclick={() => unbreak(b)}>↻ Play again</button>
        </div>
        {#if b.reason}<div class="mt-1 text-xs text-zinc-400">{b.reason}</div>{/if}
        <div class="mt-1 break-all font-mono text-[11px] text-rose-300">{b.missing.length} missing: {b.missing.slice(0, 8).join(', ')}{b.missing.length > 8 ? ' …' : ''}</div>
      </div>
    {:else}
      <p class="text-sm text-zinc-500">None: every game's original has its files.</p>
    {/each}
  </div>
  {:else}
  <div class="min-h-0 flex-1 overflow-auto">
    <table class="w-full table-fixed text-sm">
      <thead class="sticky top-0 z-10 bg-zinc-950 text-left text-xs uppercase tracking-wide text-zinc-500">
        <tr>
          <th class="w-10 px-4 py-2"><input type="checkbox" checked={allShown} onchange={toggleAll} /></th>
          <th class="w-20 py-2"></th>
          <th class="cursor-pointer py-2 hover:text-zinc-300" onclick={() => setSort('name')}>Game {arrow('name')}</th>
          <th class="w-24 py-2">Engine</th>
          <th class="w-32 cursor-pointer py-2 hover:text-zinc-300" onclick={() => setSort('screenshots')}>Screenshots {arrow('screenshots')}</th>
          <th class="w-28 cursor-pointer py-2 hover:text-zinc-300" onclick={() => setSort('captured')}>Captured {arrow('captured')}</th>
          <th class="w-52 cursor-pointer py-2 hover:text-zinc-300" onclick={() => setSort('last_run')}>Last run {arrow('last_run')}</th>
          <th class="w-56 py-2">Now</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as g (g.id)}
          {@const live = app.live[g.id]}
          {@const done = app.done[g.id]}
          <tr class="border-b border-zinc-900 hover:bg-zinc-900/60 {selected.has(g.id) ? 'bg-brand-600/10' : ''}">
            <td class="px-4"><input type="checkbox" checked={selected.has(g.id)} onchange={() => toggle(g.id)} /></td>
            <td class="py-1.5">
              <button class="block h-10 w-16 overflow-hidden rounded bg-zinc-800" onclick={() => onopen(g.id)}>
                {#if live?.frame}<img src={live.frame} alt="" class="h-full w-full object-cover" />
                {:else if g.thumb}<img src={g.thumb} alt="" loading="lazy" class="h-full w-full object-cover" />{/if}
              </button>
            </td>
            <td class="py-1.5 pr-2">
              <button class="text-left font-medium hover:text-brand-100" onclick={() => onopen(g.id)}>{g.name}</button>
              <div class="mt-0.5 flex gap-1">
                {#if g.repairable}<span class="chip bg-emerald-500/15 text-emerald-300" title="Missing files are copied from the original">repairable</span>
                {:else if g.mirrored}<span class="chip bg-zinc-800 text-zinc-400">our CDN</span>
                {:else}<span class="chip bg-zinc-800 text-zinc-500">elsewhere</span>{/if}
                {#if g.approved}<span class="chip bg-violet-500/15 text-violet-300" title="Published or approved: played only by Play now">approved</span>{/if}
                {#if g.queue}<span class="chip {g.queue.status === 'claimed' ? 'bg-amber-500/15 text-amber-300' : 'bg-brand-600/20 text-brand-100'}">{g.queue.status === 'claimed' ? 'playing somewhere' : g.queue.picked ? 'queued' : 'next up'}</span>{/if}
              </div>
            </td>
            <td class="text-zinc-400">{g.engine ?? '—'}</td>
            <td>
              <span class="font-semibold {g.screenshots === 0 ? 'text-rose-400' : g.screenshots < 8 ? 'text-amber-300' : 'text-zinc-200'}">{g.screenshots}</span>
              {#if done && done.uploaded}<span class="ml-1 text-xs text-emerald-400">+{done.uploaded}</span>{/if}
            </td>
            <td class="text-zinc-400">{g.captured}</td>
            <td class="text-xs text-zinc-400">
              {#if g.last_run}
                <span class={g.last_run.status === 'failed' ? 'text-rose-400' : g.last_run.status === 'running' ? 'text-amber-300' : 'text-zinc-300'}>{g.last_run.status}</span>
                · {g.last_run.kept} kept{g.last_run.kept_existing ? ' (kept existing)' : ''} · {fmtAgo(g.last_run.at)}
              {:else}<span class="text-zinc-600">never</span>{/if}
            </td>
            <td class="text-xs">
              {#if live}
                <span class="chip bg-emerald-500/15 text-emerald-300">{live.phase}</span>
                <span class="ml-1 text-zinc-400">📷 {live.distinct} · 🛠 {live.restored} · ✨ {live.aiCalls}</span>
              {:else if done}
                <span class="text-zinc-400">{done.kept_existing ? 'kept the existing gallery' : `${done.uploaded} uploaded`} · {done.reason}</span>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    <div bind:this={sentinel} class="py-6 text-center text-xs text-zinc-600">{preparing ? 'The server is preparing the games list (first time only, about a minute)…' : loading ? 'Loading…' : page >= lastPage && rows.length ? 'End of the list' : ''}</div>
  </div>
  {/if}
</div>
