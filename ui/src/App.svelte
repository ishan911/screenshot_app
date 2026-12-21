<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import { onMount } from 'svelte'
  import Connect from './lib/Connect.svelte'
  import Drawer from './lib/Drawer.svelte'
  import Games from './lib/Games.svelte'
  import Settings from './lib/Settings.svelte'
  import Workers from './lib/Workers.svelte'
  import { app, call, IMAGE_SLOT, imagesAuto, listenAll, loadUsage, refresh } from './lib/state.svelte'

  let drawer = $state<number | null>(null)
  let settings = $state(false)
  let starting = $state(false)
  let adding = $state(false)

  async function images() {
    adding = true
    await imagesAuto()
    adding = false
  }

  onMount(() => {
    listenAll().then(refresh)
    const t = setInterval(loadUsage, 60000)
    return () => clearInterval(t)
  })

  async function start() {
    starting = true
    app.startError = ''
    try {
      await invoke('start')
      app.running = true
      app.imagesOnly = false
      // Start on a paused images-only run resumes it
      if (app.paused) await call('pause', { paused: false })
      app.paused = false
    } catch (e) {
      // stays on screen (a toast went away before anyone read it)
      app.startError = String(e)
      app.running = false
    }
    starting = false
  }

  async function pause() {
    app.paused = !app.paused
    await call('pause', { paused: app.paused })
  }

  async function stop() {
    starting = true
    await call('stop')
    starting = false
    app.running = false
    app.imagesOnly = false
    app.workers = {}
  }
</script>

<div class="flex h-screen flex-col">
  {#if !app.ready}
    <div class="grid h-full place-items-center text-zinc-500">…</div>
  {:else if !app.connected}
    <Connect />
  {:else}
    <header class="flex items-center gap-3 border-b border-zinc-800 px-4 py-3">
      <div class="grid h-8 w-8 place-items-center rounded-lg bg-brand-600">📷</div>
      <div class="leading-tight">
        <div class="text-sm font-semibold">bsfg Screens</div>
        <div class="text-[11px] text-zinc-500">{app.config?.server.replace(/^https?:\/\//, '')} · {app.config?.user}</div>
      </div>

      <div class="ml-6 flex items-center gap-2">
        {#if !app.running || app.imagesOnly}
          <button class="btn-primary" disabled={starting} onclick={start}>{starting ? 'Starting…' : '▶ Start'}</button>
        {/if}
        {#if !app.imagesOnly}
          <button class="btn-ghost" disabled={adding || starting} title="Every Ren'Py, RPG Maker, Twine and HTML game with fewer than 8 screenshots: its images are fetched from its own files, one after another, without playing it" onclick={images}>{adding ? 'Adding games…' : '🖼 Images only'}</button>
        {/if}
        {#if app.running}
          <button class="btn-ghost" onclick={pause}>{app.paused ? '▶ Resume' : '⏸ Pause'}</button>
          <button class="btn-danger" disabled={starting} onclick={stop}>{starting ? 'Finishing games…' : '■ Stop'}</button>
        {/if}
        <span class="text-xs text-zinc-400">
          {#if app.running}
            <span class="mr-1 inline-block h-2 w-2 rounded-full {app.paused ? 'bg-amber-400' : 'animate-pulse bg-emerald-400'}"></span>
            {app.paused ? 'paused' : app.imagesOnly ? 'images only' : `${Object.keys(app.workers).filter((s) => Number(s) < IMAGE_SLOT).length} playing`}{!app.imagesOnly && app.config?.workers === null ? ` · ${app.target} workers (auto)` : ''}
          {:else}idle{/if}
          {#if app.played} · {app.played} done this session{/if}
          {#if app.models?.error} · <span class="text-rose-300" title={app.models.error}>vision models unavailable: score-only pick</span>
          {:else if app.models} · <span class="text-zinc-300">vision models {Math.round(app.models.done / 1048576)} / {Math.round(app.models.total / 1048576)} MB</span>{/if}
          {#if app.running && app.memory} · <span class={app.memory.used > app.memory.limit ? 'text-rose-300' : app.memory.used > app.memory.limit * 0.8 ? 'text-amber-300' : ''} title="What the games take (their Chrome and this app) and the limit set in Settings">memory {app.memory.used.toFixed(1)} / {app.memory.limit.toFixed(0)} GB</span>{/if}
        </span>
      </div>

      <div class="ml-auto flex items-center gap-3 text-xs text-zinc-400">
        {#if app.usage}
          {@const jev = app.aiKeys.jev || app.usage.jev_ready}
          {@const claude = app.aiKeys.claude || app.usage.claude_ready}
          {#if !jev || !claude}
            <button class="chip bg-zinc-800 text-zinc-400 hover:text-zinc-200" title="No {!jev ? 'Jev' : ''}{!jev && !claude ? ' or ' : ''}{!claude ? 'Claude' : ''} key on this computer or the site: the player uses its rules only. Add a key in Settings." onclick={() => (settings = true)}>AI off{jev || claude ? ' (partly)' : ''}: add a key</button>
          {:else if app.aiKeys.jev || app.aiKeys.claude}
            <span class="chip bg-emerald-500/10 text-emerald-300" title="Calls go straight to {app.aiKeys.jev ? 'Jev' : ''}{app.aiKeys.jev && app.aiKeys.claude ? ' and ' : ''}{app.aiKeys.claude ? 'Claude' : ''} with this computer's key">AI direct</span>
          {/if}
        {/if}
        {#if app.usage}
          <span title="Jev calls today (all machines) / daily cap">Jev {app.usage.jev_calls}/{app.usage.jev_daily_calls}</span>
          <span title="Claude spend today (all machines) / daily cap">Claude ${app.usage.claude_usd.toFixed(2)}/${app.usage.claude_daily_usd.toFixed(0)}</span>
        {/if}
        <button class="btn-ghost" onclick={() => (settings = true)}>⚙ Settings</button>
      </div>
    </header>

    {#if app.claudeDown}
      <div class="flex items-center gap-3 border-b border-rose-900/60 bg-rose-950/60 px-4 py-2 text-sm text-rose-200">
        <span class="font-semibold">Claude is off:</span>
        <span>{app.claudeDown}.</span>
        <span class="text-rose-300/80">Games still play; galleries are picked by the local models only. Top up or fix the account, or save a new key: it is tried again every 30 minutes.</span>
        <button class="btn-ghost ml-auto shrink-0" onclick={() => (settings = true)}>⚙ Settings</button>
      </div>
    {/if}

    <section class="pt-3">
      <Workers selected={drawer} onopen={(id) => (drawer = id)} />
    </section>

    <Games onopen={(id) => (drawer = id)} />
  {/if}

  {#if drawer !== null}
    <Drawer gameId={drawer} onclose={() => (drawer = null)} />
  {/if}
  {#if settings}
    <Settings onclose={() => (settings = false)} />
  {/if}
  {#if app.toast}
    <div class="fixed bottom-4 left-1/2 z-50 -translate-x-1/2 rounded-lg bg-zinc-800 px-4 py-2 text-sm shadow-xl">{app.toast}</div>
  {/if}
</div>
