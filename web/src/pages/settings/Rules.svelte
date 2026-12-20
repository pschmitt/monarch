<script lang="ts">
  import { FileText, Lock, RefreshCw, TriangleAlert } from "@lucide/svelte";
  import { api } from "../../lib/api";
  import type { RulesInfo } from "../../lib/types";
  import { ago, datetime, duration } from "../../lib/format";
  import { toast, toastError } from "../../lib/state.svelte";
  import Badge from "../../lib/components/Badge.svelte";

  let rules = $state<RulesInfo | null>(null);
  let reloading = $state(false);

  function load() {
    api.rules().then((v) => (rules = v)).catch((e) => toastError(e, "Failed to load the rules"));
  }
  load();

  async function reload() {
    reloading = true;
    try {
      rules = await api.reloadRules();
      toast("ok", "Rules reloaded");
    } catch (e) {
      toastError(e, "The rules file was not applied");
      load();
    } finally {
      reloading = false;
    }
  }
</script>

<div class="space-y-6">
  <section class="card space-y-3 p-5">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="flex items-center gap-2"><FileText size={15} class="text-accent" /><h3 class="card-title">Rules file</h3></div>
      <button class="btn btn-sm" onclick={reload} disabled={reloading || !rules?.file}>
        <RefreshCw size={13} class={reloading ? "animate-spin" : ""} /> Reload
      </button>
    </div>
    {#if !rules}
      <p class="text-[13px] text-fg-3">Loading…</p>
    {:else if !rules.file}
      <p class="text-[13px] text-fg-3">
        No rules file is configured (<code class="num text-xs">rules_file</code> or <code class="num text-xs">MONARCH_RULES_FILE</code>). Every host
        uses the <b>open</b> policy and no check-in is managed.
      </p>
    {:else}
      <dl class="grid gap-x-6 gap-y-2 text-[13px] sm:grid-cols-2">
        <div><dt class="eyebrow">File</dt><dd class="num break-all text-fg-2">{rules.file}</dd></div>
        <div>
          <dt class="eyebrow">Loaded</dt>
          <dd class="text-fg-2" title={datetime(rules.loaded_at)}>{rules.loaded_at ? ago(rules.loaded_at) : "never"}{rules.source ? ` (${rules.source})` : ""}</dd>
        </div>
        <div><dt class="eyebrow">Default policy</dt><dd class="text-fg-2">{rules.policy}</dd></div>
        <div><dt class="eyebrow">Ping basic auth</dt><dd class="text-fg-2">{rules.ping_auth} (default)</dd></div>
      </dl>
      {#if rules.error}
        <div class="flex items-start gap-2 rounded-lg border border-[var(--mn-bad)] p-3 text-[13px] text-bad">
          <TriangleAlert size={15} class="mt-0.5 shrink-0" />
          <div>
            The last reload failed{rules.error_at ? ` ${ago(rules.error_at)}` : ""}; the previous rules stay active.
            <pre class="num mt-1 text-[12px] whitespace-pre-wrap">{rules.error}</pre>
          </div>
        </div>
      {/if}
    {/if}
    <p class="inline-flex items-center gap-1 text-xs text-fg-3"><Lock size={11} /> Read-only: edit the file (or the NixOS option) and reload.</p>
  </section>

  {#if rules?.file}
    <section class="card overflow-x-auto">
      <div class="border-b border-line px-5 py-3"><h3 class="card-title">Hosts</h3></div>
      {#if !rules.hosts.length}
        <p class="px-5 py-6 text-[13px] text-fg-3">No <code class="num text-xs">check host</code> blocks.</p>
      {:else}
        <table class="w-full text-[13px]">
          <thead><tr class="text-left text-fg-3"><th class="px-5 py-2">Host</th><th class="px-3 py-2">Policy</th><th class="px-3 py-2">Ping auth</th><th class="px-3 py-2">Expected services</th><th class="px-3 py-2">Platform rules</th></tr></thead>
          <tbody>
            {#each rules.hosts as h (h.name)}
              <tr class="border-t border-line align-top">
                <td class="px-5 py-2 font-medium text-fg">{h.name}</td>
                <td class="px-3 py-2">{h.policy ?? `${rules.policy} (default)`}</td>
                <td class="px-3 py-2">{h.ping_auth ?? `${rules.ping_auth} (default)`}</td>
                <td class="num px-3 py-2 text-xs">{h.expect.join(", ") || "—"}</td>
                <td class="num px-3 py-2 text-xs">{h.platform.join("; ") || "—"}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </section>

    <section class="card overflow-x-auto">
      <div class="border-b border-line px-5 py-3"><h3 class="card-title">Check-ins</h3></div>
      {#if !rules.checkins.length}
        <p class="px-5 py-6 text-[13px] text-fg-3">No <code class="num text-xs">check checkin</code> blocks.</p>
      {:else}
        <table class="w-full text-[13px]">
          <thead><tr class="text-left text-fg-3"><th class="px-5 py-2">Check-in</th><th class="px-3 py-2">Host</th><th class="px-3 py-2">Every</th><th class="px-3 py-2">Grace</th><th class="px-3 py-2">Token</th><th class="px-3 py-2">Rules</th></tr></thead>
          <tbody>
            {#each rules.checkins as c (c.host + "/" + c.name)}
              <tr class="border-t border-line align-top">
                <td class="px-5 py-2 font-medium text-fg">{c.name} <Badge tone="muted">managed</Badge></td>
                <td class="px-3 py-2">{c.host}</td>
                <td class="num px-3 py-2">{duration(c.period)}</td>
                <td class="num px-3 py-2">{duration(c.grace)}</td>
                <td class="px-3 py-2">{c.token_file ? "from file" : "generated"}</td>
                <td class="num px-3 py-2 text-xs">{[...c.body, ...c.platform].join("; ") || "—"}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </section>
  {/if}
</div>
