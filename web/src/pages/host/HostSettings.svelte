<script lang="ts">
  import { TriangleAlert, ArrowDownToLine, BellOff, BellRing, Clock3, EyeOff, Infinity, CircleCheck, CircleX, Link, LoaderCircle, Plug, Save, Terminal, Trash } from "@lucide/svelte";
  import { api } from "../../lib/api";
  import type { HostDetail, Target } from "../../lib/types";
  import { hostName, toLocalInput, urlSourceLabel } from "../../lib/format";
  import { confirm, toast, toastError } from "../../lib/state.svelte";
  import { router } from "../../lib/router.svelte";
  import Switch from "../../lib/components/Switch.svelte";

  let { host, target = null, onsaved }: { host: HostDetail; target?: Target | null; onsaved: (h: HostDetail) => void } = $props();

  // svelte-ignore state_referenced_locally
  const initial = host;
  let display_name = $state(initial.display_name ?? "");
  let description = $state(initial.description ?? "");
  let override_url = $state(initial.override_url ?? "");
  let override_username = $state(initial.override_username ?? "");
  let override_password = $state("");
  let use_ssh = $state(!!initial.override_ssh);
  let ssh_destination = $state(initial.override_ssh?.destination ?? "");
  let ssh_port = $state<number | null>(initial.override_ssh?.port ?? null);
  let tls_skip_verify = $state(initial.tls_skip_verify);
  let ignored = $state(initial.ignored);
  let muted_forever = $state(initial.muted_until === "forever");
  let muted_until = $state(toLocalInput(typeof initial.muted_until === "number" ? initial.muted_until : null));
  let saving = $state(false);
  let testing = $state(false);
  let test = $state<{ ok: boolean; message: string; latency_ms: number | null } | null>(null);

  async function save(e?: SubmitEvent) {
    e?.preventDefault();
    saving = true;
    try {
      const patch: Record<string, unknown> = {
        display_name,
        description,
        ignored,
        muted_until: muted_forever ? "forever" : muted_until ? Math.floor(new Date(muted_until).getTime() / 1000) : null,
      };
      // Pulled hosts are reached through their connection; overrides only apply to push hosts.
      if (host.source !== "pull") {
        Object.assign(patch, {
          override_url,
          override_username,
          override_ssh: use_ssh && ssh_destination.trim() ? { destination: ssh_destination.trim(), port: ssh_port || null } : null,
          tls_skip_verify,
        });
        if (override_password) patch.override_password = override_password;
      }
      const h = await api.updateHost(host.id, patch);
      override_password = "";
      onsaved(h);
      toast("ok", "Host settings saved");
    } catch (err) {
      toastError(err, "Could not save");
    } finally {
      saving = false;
    }
  }

  async function mute(hours: number) {
    muted_forever = false;
    muted_until = toLocalInput(Date.now() / 1000 + hours * 3600);
    await save();
  }

  async function muteForever() {
    muted_forever = true;
    muted_until = "";
    await save();
  }

  async function runTest() {
    testing = true;
    test = null;
    try {
      test = await api.testHost(host.id);
    } catch (err) {
      test = { ok: false, message: err instanceof Error ? err.message : String(err), latency_ms: null };
    } finally {
      testing = false;
    }
  }

  async function remove() {
    const ok = await confirm({
      title: `Remove ${hostName(host)}?`,
      body: "All services, metrics and events for this host are deleted. If Monit keeps reporting, the host will re-appear as new.",
      confirm: "Remove host",
      confirmIcon: "delete",
      danger: true,
    });
    if (!ok) return;
    try {
      await api.deleteHost(host.id);
      toast("ok", `${hostName(host)} removed`);
      router.go("/hosts");
    } catch (err) {
      toastError(err, "Could not remove host");
    }
  }
</script>

<form class="grid gap-6 lg:grid-cols-[minmax(0,1fr)_340px]" onsubmit={save}>
  <div class="space-y-6">
    <section class="card space-y-4 p-5 sm:p-6">
      <div>
        <h3 class="card-title">General</h3>
        <p class="mt-1 text-xs text-fg-3">How this host appears in Monarch.</p>
      </div>
      <div class="tone-warn flex items-center justify-between gap-4 rounded-xl border px-4 py-3 {ignored ? 'border-tone-soft bg-tone-soft' : 'border-line'}">
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-2 text-[13px] font-medium {ignored ? 'text-tone' : 'text-fg'}"><EyeOff size={15} /> Ignore host{#if ignored}<span class="rounded-md border border-tone-soft bg-tone-soft px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide">Ignored</span>{/if}</div>
          <div class="mt-1 text-xs text-fg-3">Exclude this host from fleet health and notifications. Its status and events remain available.</div>
          {#if ignored !== host.ignored}<div class="mt-1 text-xs text-tone">Save changes to apply.</div>{/if}
        </div>
        <Switch bind:checked={ignored} label="Ignore host" />
      </div>
      <div class="grid gap-4 sm:grid-cols-2">
        <div>
          <label class="label" for="dn">Display name</label>
          <input id="dn" class="input" placeholder={host.hostname} bind:value={display_name} />
        </div>
        <div>
          <label class="label" for="hn">Reported hostname</label>
          <input id="hn" class="input num opacity-70" value={host.hostname} disabled />
        </div>
      </div>
      <div>
        <label class="label" for="desc">Description</label>
        <textarea id="desc" class="input" rows="2" placeholder="What runs here, who owns it…" bind:value={description}></textarea>
      </div>
    </section>

    {#if host.source === "pull"}
      <section class="card space-y-4 p-5 sm:p-6">
        <div class="flex items-start gap-3">
          <span class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-line-strong bg-surface-2 text-accent">
            {#if target?.ssh}<Terminal size={16} />{:else}<ArrowDownToLine size={16} />{/if}
          </span>
          <div class="min-w-0">
            <h3 class="card-title">Pulled by Monarch</h3>
            <p class="mt-1 text-xs text-fg-3">This host is polled through a connection. Its URL, credentials and SSH tunnel are also used for service actions.</p>
          </div>
        </div>
        {#if target}
          <div class="grid gap-3 rounded-xl border border-line bg-surface-2/50 p-3 text-xs sm:grid-cols-3">
            <div class="min-w-0"><div class="eyebrow">Monit URL</div><div class="num mt-1 truncate text-fg-2" title={target.url}>{target.url}</div></div>
            <div class="min-w-0"><div class="eyebrow">Via</div><div class="num mt-1 truncate text-fg-2">{target.ssh ? `ssh ${target.ssh.destination}${target.ssh.port && target.ssh.port !== 22 ? `:${target.ssh.port}` : ""}` : "direct"}</div></div>
            <div class="min-w-0"><div class="eyebrow">Last poll</div><div class="mt-1 truncate {target.last_status && target.last_status !== 'ok' ? 'text-bad' : 'text-fg-2'}" title={target.last_status ?? ""}>{target.last_status === "ok" ? `OK · every ${target.interval}s` : (target.last_status ?? "pending")}</div></div>
          </div>
        {/if}
        <a class="btn" href="/settings/hosts"><Link size={14} /> Manage connection{target?.managed ? " (managed by config)" : ""}</a>
      </section>
    {:else}
    <section class="card space-y-4 p-5 sm:p-6">
        <div>
          <h3 class="card-title">Monit HTTP interface</h3>
          <p class="mt-1 text-xs text-fg-3">
            Used to start, stop and restart services. By default Monarch uses the address and credentials Monit registers (<code class="num">set httpd</code> +
            <code class="num">register credentials</code>).
          </p>
        </div>
        <div class="grid gap-3 rounded-xl border border-line bg-surface-2/50 p-3 text-xs sm:grid-cols-3">
          <div><div class="eyebrow">Reported httpd</div><div class="num mt-1 text-fg-2">{host.httpd ? `${host.httpd.ssl ? "https" : "http"}://${host.httpd.address ?? "?"}:${host.httpd.port ?? "?"}` : "not enabled"}</div></div>
          <div><div class="eyebrow">Credentials</div><div class="mt-1 text-fg-2">{host.has_reported_credentials ? "registered by Monit" : "not registered"}</div></div>
          <div class="min-w-0">
            <div class="eyebrow">Effective URL</div>
            <div class="num mt-1 truncate text-fg-2" title={host.monit_url ?? ""}>{host.monit_url ?? "—"}</div>
            {#if host.override_ssh}
              <div class="num mt-0.5 truncate text-[11px] text-accent" title="ssh -W via {host.override_ssh.destination}">via ssh {host.override_ssh.destination}{host.override_ssh.port && host.override_ssh.port !== 22 ? `:${host.override_ssh.port}` : ""}</div>
            {:else if host.monit_url_source}
              <div class="mt-0.5 text-[11px] {host.monit_url_source === 'remote_addr' ? 'text-warn' : 'text-fg-3'}">{urlSourceLabel[host.monit_url_source]}</div>
            {/if}
          </div>
        </div>
        <div>
          <label class="label" for="url">URL override</label>
          <input id="url" class="input num" placeholder={use_ssh ? "http://127.0.0.1:2812" : "https://host.example.com:2812"} bind:value={override_url} />
          <p class="hint">
            {#if use_ssh}As seen from the SSH jump host (must be <code class="num">http://</code>).{:else}Leave empty to use the <a class="underline" href="/settings/hosts">action URL template</a> or the reported address.{/if}
          </p>
        </div>
        <div class="grid gap-4 sm:grid-cols-2">
          <div>
            <label class="label" for="ou">Username override</label>
            <input id="ou" class="input" autocomplete="off" bind:value={override_username} />
          </div>
          <div>
            <label class="label" for="op">Password override</label>
            <input id="op" class="input" type="password" autocomplete="new-password" placeholder={host.has_override_password ? "•••••••• (unchanged)" : ""} bind:value={override_password} />
          </div>
        </div>
        <div class="rounded-xl border border-line {use_ssh ? 'bg-surface-2/40' : ''} transition-colors">
          <label class="flex cursor-pointer items-center justify-between gap-4 px-4 py-3">
            <span class="flex items-center gap-3">
              <span class="flex h-8 w-8 items-center justify-center rounded-lg border border-line-strong bg-surface-2 text-accent"><Terminal size={15} /></span>
              <span>
                <span class="block text-[13px] font-medium text-fg">Connect via SSH</span>
                <span class="block text-xs text-fg-3">Tunnel actions through <code class="num">ssh -W</code> using Monarch's SSH key</span>
              </span>
            </span>
            <Switch bind:checked={use_ssh} label="Connect via SSH" />
          </label>
          {#if use_ssh}
            <div class="grid gap-3 border-t border-line px-4 py-3 sm:grid-cols-[minmax(0,1fr)_120px] animate-in">
              <div>
                <label class="label" for="hs-ssh-dest">Jump host</label>
                <input id="hs-ssh-dest" class="input num" placeholder="user@jump.example.com" bind:value={ssh_destination} autocomplete="off" />
              </div>
              <div>
                <label class="label" for="hs-ssh-port">Port</label>
                <input id="hs-ssh-port" class="input num" type="number" min="1" max="65535" placeholder="22" bind:value={ssh_port} />
              </div>
            </div>
          {/if}
        </div>
        <div class="flex items-center justify-between gap-4 rounded-xl border border-line px-4 py-3">
          <div>
            <div class="text-[13px] font-medium text-fg">Skip TLS verification</div>
            <div class="text-xs text-fg-3">Monit's httpd commonly uses a self-signed certificate.</div>
          </div>
          <Switch bind:checked={tls_skip_verify} label="Skip TLS verification" />
        </div>
        <div class="flex flex-wrap items-center gap-3">
          <button type="button" class="btn" onclick={runTest} disabled={testing}>
            {#if testing}<LoaderCircle size={15} class="animate-spin" />{:else}<Plug size={15} />{/if} Test connection
          </button>
          {#if test}
            <span class="tone-{test.ok ? 'ok' : 'bad'} flex items-center gap-1.5 text-xs text-tone animate-in">
              {#if test.ok}<CircleCheck size={14} />{:else}<CircleX size={14} />{/if}
              {test.message}{test.latency_ms !== null ? ` (${test.latency_ms.toFixed(0)} ms)` : ""}
            </span>
          {/if}
        </div>
      </section>
    {/if}

    <div class="flex justify-end">
      <button class="btn btn-primary" disabled={saving}>{#if saving}<LoaderCircle size={15} class="animate-spin" />{:else}<Save size={15} />{/if} Save changes</button>
    </div>
  </div>

  <aside class="space-y-6">
    <section class="card tone-warn space-y-4 border-tone-soft p-5">
      <div class="flex items-center gap-2">
        <BellOff size={15} class="text-warn" />
        <h3 class="card-title text-warn">Mute notifications</h3>
      </div>
      {#if ignored}
        <p class="rounded-lg border border-tone-soft bg-tone-soft px-3 py-2 text-xs text-tone">Ignoring this host suppresses notifications. Its mute setting is preserved and will apply again when the host is no longer ignored.</p>
      {:else}
        <p class="text-xs text-fg-3">Events are still recorded. Choose a duration or mute forever until you unmute this host.</p>
      {/if}
      <div class="flex flex-wrap gap-2">
        {#each [[1, "1h", "1 hour"], [8, "8h", "8 hours"], [24, "1d", "1 day"], [168, "1w", "1 week"]] as [h, label, description] (h)}
          <button type="button" class="btn btn-sm" aria-label={`Mute for ${description}`} disabled={ignored} onclick={() => mute(h as number)}>{label}</button>
        {/each}
        <button type="button" class="btn btn-sm tone-warn border-tone-soft bg-tone-soft text-tone" disabled={ignored} onclick={muteForever}><Infinity size={14} /> Forever</button>
      </div>
      <div>
        <label class="label flex items-center gap-1.5" for="mu"><Clock3 size={13} /> Muted until</label>
        {#if muted_forever}
          <div id="mu" class="input num text-fg-2" aria-live="polite">Forever · until manually unmuted</div>
        {:else}
          <input id="mu" type="datetime-local" class="input num" disabled={ignored} bind:value={muted_until} oninput={() => (muted_forever = false)} />
        {/if}
      </div>
      {#if muted_until || muted_forever}
        <button
          type="button"
          class="btn btn-sm tone-ok border-tone-soft bg-tone-soft text-tone"
          disabled={ignored}
          onclick={() => {
            muted_forever = false;
            muted_until = "";
            save();
          }}><BellRing size={14} /> Unmute now</button
        >
      {/if}
    </section>

    <section class="card tone-bad space-y-3 border-tone-soft p-5">
      <div class="flex items-center gap-2 text-bad"><TriangleAlert size={15} /><h3 class="card-title text-bad">Danger zone</h3></div>
      <p class="text-xs text-fg-3">Remove the host together with its history. Useful for decommissioned machines.</p>
      <button type="button" class="btn btn-danger" onclick={remove}><Trash size={15} /> Remove host</button>
    </section>
  </aside>
</form>
