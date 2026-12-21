<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import { app, call, imagesOnly, toast } from './state.svelte'

  // the "Images only" queue (core/src/images.rs): waiting, fetched and failed games;
  // the fetched ones stay until their full run is done or they are removed
  let { shown, onopen, count = $bindable(0) }: { shown: boolean; onopen: (id: number) => void; count?: number } = $props()

  type Item = { id: number; name: string; status: 'waiting' | 'running' | 'done' | 'no_images' | 'failed'; note: string; full_queued: boolean }
  let items = $state<Item[]>([])
  let picked = $state<Set<number>>(new Set())

  async function load() {
    try {
      items = await invoke<Item[]>('images_list')
      count = items.length
      const ids = new Set(items.map((i) => i.id))
      if ([...picked].some((id) => !ids.has(id))) picked = new Set([...picked].filter((id) => ids.has(id)))
    } catch (e) {
      toast(String(e))
    }
  }
  $effect(() => {
    void [app.played, app.running]
    load()
    const t = setInterval(load, shown ? 2000 : 10000)
    return () => clearInterval(t)
  })

  const label: Record<Item['status'], [string, string]> = {
    waiting: ['waiting', 'bg-zinc-800 text-zinc-300'],
    running: ['fetching', 'bg-amber-500/15 text-amber-300'],
    done: ['images done', 'bg-emerald-500/15 text-emerald-300'],
    no_images: ['no image list', 'bg-zinc-800 text-zinc-400'],
    failed: ['failed', 'bg-rose-500/15 text-rose-300'],
  }
  const finished = (i: Item) => i.status !== 'waiting' && i.status !== 'running'
  const finishedItems = $derived(items.filter(finished))
  const waiting = $derived(items.length - finishedItems.length)
  const allPicked = $derived(finishedItems.length > 0 && finishedItems.every((i) => picked.has(i.id)))

  function toggle(id: number) {
    const s = new Set(picked)
    s.has(id) ? s.delete(id) : s.add(id)
    picked = s
  }

  async function fullRun() {
    const n = await call<number>('images_full_run', { ids: [...picked] })
    if (n === undefined) return
    const left = picked.size - n
    toast(`${n} game(s) queued for a full run.${left > 0 ? ` ${left} not: already queued, or approved (use Play now).` : ''}`)
    picked = new Set()
    load()
  }

  async function playNow() {
    const n = picked.size
    if ((await call('play_now', { ids: [...picked] })) === undefined) return
    toast(`${n} game(s) will play next on this computer.`)
    app.running = true
    app.imagesOnly = false
    picked = new Set()
  }

  async function again() {
    if (await imagesOnly(items.filter((i) => picked.has(i.id)))) picked = new Set()
    load()
  }

  async function remove() {
    await call('images_remove', { ids: [...picked] })
    picked = new Set()
    load()
  }
</script>

{#if shown}
  <div class="min-h-0 flex-1 overflow-auto p-4">
    <p class="mb-3 text-xs text-zinc-400">
      Images taken from the game's own files, without playing it (Ren'Py web games). Nothing is repaired here: send a game to a full run for that. It leaves this list once its full run is done on this computer.
    </p>
    <div class="mb-3 flex items-center gap-2 text-sm">
      <label class="flex items-center gap-1.5 text-zinc-300">
        <input type="checkbox" checked={allPicked} disabled={!finishedItems.length} onchange={() => (picked = allPicked ? new Set() : new Set(finishedItems.map((i) => i.id)))} />
        All finished ({finishedItems.length})
      </label>
      <span class="text-zinc-500">{waiting} to go{waiting && !app.running ? ': press Start' : ''}</span>
      {#if picked.size}
        <span class="ml-auto text-zinc-300">{picked.size} selected</span>
        <button class="btn-ghost" onclick={remove}>Remove</button>
        <button class="btn-ghost" onclick={again}>🖼 Fetch again</button>
        <button class="btn-ghost" title="Through the shared queue: played and repaired by any connected app" onclick={fullRun}>Queue full run</button>
        <button class="btn-primary" title="Played and repaired next on this computer" onclick={playNow}>▶ Play now</button>
      {/if}
    </div>
    {#each items as i (i.id)}
      <div class="flex items-center gap-3 border-b border-zinc-900 py-2 text-sm">
        <input type="checkbox" checked={picked.has(i.id)} disabled={i.status === 'running'} onchange={() => toggle(i.id)} />
        <button class="min-w-0 max-w-[40%] truncate text-left font-medium hover:text-brand-100" onclick={() => onopen(i.id)}>{i.name}</button>
        <span class="chip shrink-0 {label[i.status][1]}">{label[i.status][0]}</span>
        {#if i.full_queued}<span class="chip shrink-0 bg-brand-600/20 text-brand-100">full run queued</span>{/if}
        <span class="min-w-0 flex-1 truncate text-xs text-zinc-400" title={i.note}>{i.note}</span>
      </div>
    {:else}
      <p class="text-sm text-zinc-500">None. Tick games in the list and press Images only.</p>
    {/each}
  </div>
{/if}
