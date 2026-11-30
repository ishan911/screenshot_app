<script lang="ts">
  import { app, call, refresh, toast } from './state.svelte'

  let server = $state(app.config?.server || 'https://')
  let token = $state('')
  let busy = $state(false)

  async function connect() {
    busy = true
    const me = await call<any>('connect', { server, token })
    busy = false
    if (me) {
      toast(`Connected as ${me.user?.name ?? 'admin'}.`)
      await refresh()
    }
  }
</script>

<div class="flex h-full items-center justify-center">
  <div class="w-[440px] rounded-2xl border border-zinc-800 bg-zinc-900/70 p-8 shadow-2xl">
    <div class="mb-6 flex items-center gap-3">
      <div class="grid h-11 w-11 place-items-center rounded-xl bg-brand-600 text-xl">📷</div>
      <div>
        <h1 class="text-lg font-semibold">bsfg Screens</h1>
        <p class="text-sm text-zinc-400">Plays games, fixes missing files, screenshots them.</p>
      </div>
    </div>
    <ol class="mb-6 list-decimal space-y-1.5 pl-5 text-sm text-zinc-300">
      <li>Open the site's admin → Games → <b>Screens app</b>.</li>
      <li>Press <b>Connect app</b>: this app opens and connects by itself.</li>
    </ol>
    <details class="text-sm">
      <summary class="cursor-pointer text-zinc-400 hover:text-zinc-200">Or paste the server and token</summary>
      <div class="mt-3 space-y-2">
        <input class="input w-full" placeholder="https://bestfreesexgames.com" bind:value={server} />
        <input class="input w-full font-mono" placeholder="Token" type="password" bind:value={token} />
        <button class="btn-primary w-full justify-center" disabled={busy || !token || !server} onclick={connect}>
          {busy ? 'Connecting…' : 'Connect'}
        </button>
      </div>
    </details>
  </div>
</div>
