<script lang="ts">
  import { invoke } from '@tauri-apps/api/core'
  import { app, call, generalLog, refresh, toast, type Config } from './state.svelte'

  let { onclose }: { onclose: () => void } = $props()

  let c = $state<Config>({ ...(app.config as Config) })
  let auto = $state(c.workers === null)
  let memAuto = $state(c.memory_limit_gb == null)
  let perAuto = $state(c.games_per_chrome == null)
  const general = $derived(generalLog())

  async function save() {
    const config = {
      ...c,
      workers: auto ? null : Math.max(1, Math.min(10, Number(c.workers) || 1)),
      memory_limit_gb: memAuto ? null : Math.max(2, Math.min(256, Number(c.memory_limit_gb) || 8)),
      games_per_chrome: perAuto ? null : Math.max(1, Math.min(4, Number(c.games_per_chrome) || 2)),
    }
    const ok = await call('save_config', { config })
    if (ok !== undefined) {
      toast('Settings saved.')
      await refresh()
      onclose()
    }
  }

  let keyInput = $state<Record<string, string>>({ jev: '', claude: '' })
  let keyResult = $state<Record<string, { ok: boolean; text: string } | undefined>>({})
  let testing = $state('')

  async function saveKey(kind: string) {
    const ok = await call('save_ai_key', { kind, key: keyInput[kind] })
    if (ok !== undefined) {
      keyInput[kind] = ''
      await refresh()
      await testKey(kind)
    }
  }

  async function removeKey(kind: string) {
    await call('remove_ai_key', { kind })
    keyResult[kind] = undefined
    await refresh()
  }

  async function testKey(kind: string) {
    testing = kind
    try {
      keyResult[kind] = { ok: true, text: await invoke<string>('test_ai_key', { kind }) }
    } catch (e) {
      keyResult[kind] = { ok: false, text: String(e) }
    }
    testing = ''
  }

  async function disconnect() {
    await call('disconnect')
    await refresh()
    onclose()
  }
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && onclose()} />

<div class="fixed inset-0 z-30 flex items-center justify-center overflow-hidden bg-black/60 p-4" role="presentation">
  <div class="flex max-h-[calc(100vh-2rem)] w-[520px] max-w-full flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-900 shadow-2xl">
    <div class="flex items-center border-b border-zinc-800 px-6 py-4">
      <h2 class="text-lg font-semibold">Settings</h2>
      <button class="btn-ghost ml-auto px-2" title="Close without saving (Esc)" aria-label="Close" onclick={onclose}>✕</button>
    </div>

    <div class="min-h-0 flex-1 overflow-y-auto px-6 pb-2 pt-4">

    <div class="grid grid-cols-2 gap-4 text-sm">
      <label class="space-y-1">
        <span class="text-zinc-400">Minutes per game</span>
        <input class="input w-full" type="number" min="1" max="30" bind:value={c.minutes} />
      </label>
      <label class="space-y-1">
        <span class="text-zinc-400">Screenshots to keep</span>
        <input class="input w-full" type="number" min="1" max="40" bind:value={c.keep} />
      </label>
      <div class="col-span-2 space-y-1">
        <span class="text-zinc-400">Games at once</span>
        <div class="flex items-center gap-3">
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={auto} value={true} /> Automatic (up to 6, by this computer's speed and memory)</label>
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={auto} value={false} /> Fixed</label>
          {#if !auto}<input class="input w-16" type="number" min="1" max="10" bind:value={c.workers} />{/if}
        </div>
      </div>
      <div class="col-span-2 space-y-1">
        <span class="text-zinc-400">Memory limit for the games</span>
        <div class="flex items-center gap-3">
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={memAuto} value={true} /> This computer's memory less 5 GB</label>
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={memAuto} value={false} /> At most</label>
          {#if !memAuto}<input class="input w-20" type="number" min="2" max="256" step="1" bind:value={c.memory_limit_gb} /> GB{/if}
        </div>
        <p class="text-xs text-zinc-500">Over it, fewer games play at once. A game over its share finishes early with the shots it has; one still there a minute later goes back to the queue.</p>
      </div>
      <div class="col-span-2 space-y-1">
        <span class="text-zinc-400">Games per Chrome</span>
        <div class="flex items-center gap-3">
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={perAuto} value={true} /> Automatic (2)</label>
          <label class="flex items-center gap-1.5"><input type="radio" bind:group={perAuto} value={false} /> Fixed</label>
          {#if !perAuto}<input class="input w-16" type="number" min="1" max="4" bind:value={c.games_per_chrome} />{/if}
        </div>
        <p class="text-xs text-zinc-500">Games sharing a Chrome share its own memory (about 0.45 GB each): 2 per Chrome takes ~15% less with play as good; 4 takes ~20% less but games play slower. 1: each game in its own Chrome. Applies to games that start after saving.</p>
      </div>
    </div>

    <h3 class="mb-2 mt-5 text-sm font-semibold text-zinc-300">When the rules get stuck</h3>
    <div class="grid grid-cols-2 gap-2 text-sm text-zinc-300">
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.jev} /> Jev looks at the screen</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.claude} /> Claude when Jev is unsure</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.doctor} /> Doctor after a weak run</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.namer} /> Claude names the screenshots</label>
      <label class="col-span-2 flex items-center gap-2"><input type="checkbox" bind:checked={c.curate} /> Choose galleries with the local models and Claude (women first, no dialogue boxes, varied; ~700 MB download once)</label>
      <label class="col-span-2 flex items-center gap-2"><input type="checkbox" bind:checked={c.segments} /> Play later parts too (40% opening, then 3 parts reached by playing on without shots)</label>
      <label class="col-span-2 flex items-center gap-2"><input type="checkbox" bind:checked={c.art_first} /> Ren'Py web games: also fetch the game's own art (its full-screen images, chosen from with the shots; the game still plays 3 minutes for its repairs, 5 at most with replays)</label>
    </div>
    {#if app.usage}
      <p class="mt-2 text-xs text-zinc-500">
        Today, all machines: {app.usage.jev_calls} / {app.usage.jev_daily_calls} Jev calls, ${app.usage.claude_usd.toFixed(2)} / ${app.usage.claude_daily_usd.toFixed(2)} of Claude.
        {#if !app.usage.jev_ready || !app.usage.claude_ready}The server has no {!app.usage.jev_ready ? 'Jev' : ''}{!app.usage.jev_ready && !app.usage.claude_ready ? ' or ' : ''}{!app.usage.claude_ready ? 'Claude' : ''} key yet.{/if}
      </p>
    {/if}

    <h3 class="mb-1 mt-5 text-sm font-semibold text-zinc-300">AI keys on this computer</h3>
    <p class="mb-2 text-xs text-zinc-500">With a key here the app calls Jev / Claude directly (faster, no trip through the site). Kept in this computer's keychain. Without one, calls go through the site's own keys. Usage still counts toward the site's daily caps.</p>
    <div class="space-y-2 text-sm">
      {#each [{ kind: 'jev', label: 'TypeSafe (Jev) API key' }, { kind: 'claude', label: 'Anthropic (Claude) API key' }] as k (k.kind)}
        {@const saved = k.kind === 'jev' ? app.aiKeys.jev : app.aiKeys.claude}
        {@const res = keyResult[k.kind]}
        <div class="rounded-md border border-zinc-800 p-2">
          <div class="mb-1 flex items-center gap-2">
            <span class="text-zinc-300">{k.label}</span>
            <span class="chip {saved ? 'bg-emerald-500/15 text-emerald-300' : 'bg-zinc-800 text-zinc-500'}">{saved ? 'saved' : 'not set'}</span>
            {#if res}<span class="ml-auto truncate text-xs {res.ok ? 'text-emerald-300' : 'text-rose-300'}" title={res.text}>{res.text}</span>{/if}
          </div>
          <div class="flex gap-2">
            <input class="input flex-1 font-mono" type="password" placeholder={saved ? '•••••••• (saved: paste to replace)' : 'Paste the key'} bind:value={keyInput[k.kind]} />
            <button class="btn-ghost" disabled={!keyInput[k.kind]} onclick={() => saveKey(k.kind)}>Save</button>
            <button class="btn-ghost" disabled={!saved || testing === k.kind} onclick={() => testKey(k.kind)}>{testing === k.kind ? 'Testing…' : 'Test'}</button>
            {#if saved}<button class="btn-ghost" onclick={() => removeKey(k.kind)}>Remove</button>{/if}
          </div>
        </div>
      {/each}
      <label class="flex items-center gap-2 text-zinc-300">
        Claude model
        <select class="input" bind:value={c.claude_model}>
          <option value={null}>claude-sonnet-5-5 (default)</option>
          {#each (app.usage?.claude_models ?? ['claude-sonnet-5-5', 'claude-opus-5-5', 'claude-haiku-5-5']).filter((m) => m !== 'claude-sonnet-5-5') as m}<option value={m}>{m}</option>{/each}
        </select>
      </label>
    </div>

    <h3 class="mb-2 mt-5 text-sm font-semibold text-zinc-300">This computer</h3>
    <div class="space-y-2 text-sm text-zinc-300">
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.show} /> Watch the games in Chrome windows (otherwise no browser window opens; applies on the next Start)</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.autostart} /> Start playing when the app opens</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={c.keep_awake} /> Keep this computer awake while games play</label>
      <p class="text-xs text-zinc-500">The screen may still turn off. With the lid closed a Mac sleeps anyway, unless it is on power with a display attached; on power, <code>sudo pmset -c disablesleep 1</code> in Terminal keeps it awake (<code>0</code> undoes it). After a sleep the games that were playing finish with their shots or go back to the queue.</p>
    </div>

    <details class="mt-5 text-sm">
      <summary class="cursor-pointer text-zinc-400 hover:text-zinc-200">App log (last {general.length} lines)</summary>
      <div class="mt-2 max-h-48 overflow-auto rounded bg-zinc-950 p-2 font-mono text-[11px] text-zinc-400">
        {#each general as line (line.id)}<div>{line.text}</div>{:else}<div>Nothing yet.</div>{/each}
      </div>
      <button class="btn-ghost mt-2" onclick={() => call('open_logs')}>Open log folder</button>
    </details>

    </div>

    <div class="flex items-center gap-2 border-t border-zinc-800 px-6 py-4">
      <span class="text-xs text-zinc-500">{c.server} · {c.user ?? ''}</span>
      <button class="btn-ghost ml-auto" onclick={disconnect}>Disconnect</button>
      <button class="btn-ghost" onclick={onclose}>Cancel</button>
      <button class="btn-primary" onclick={save}>Save</button>
    </div>
  </div>
</div>
