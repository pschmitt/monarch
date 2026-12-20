<script lang="ts">
  import { ChevronRight, History } from "@lucide/svelte";
  import { api } from "../api";
  import type { CheckinPing } from "../types";
  import { ago, datetime, duration } from "../format";
  import { clock, toastError } from "../state.svelte";
  import Badge from "./Badge.svelte";

  let { checkinId, version = 0 }: { checkinId: number; version?: number } = $props();

  let pings = $state<CheckinPing[]>([]);
  let loaded = $state(false);
  let open = $state<Record<number, boolean>>({});

  async function load() {
    try {
      pings = await api.checkinPings(checkinId, 50);
    } catch (e) {
      toastError(e, "Failed to load the ping history");
    }
    loaded = true;
  }

  $effect(() => {
    void checkinId;
    void version;
    load();
  });

  const tones = { success: "ok", fail: "bad", start: "muted", log: "muted", meta: "muted" } as const;
  const kindLabel = { success: "Success", fail: "Failure", start: "Start", log: "Log", meta: "Metadata" } as const;
</script>

<section class="card overflow-x-auto">
  <div class="flex items-center gap-2 border-b border-line px-5 py-3">
    <History size={14} class="text-fg-3" />
    <h3 class="card-title">Ping history</h3>
  </div>
  {#if loaded && !pings.length}
    <p class="px-5 py-6 text-[13px] text-fg-3">No pings recorded yet.</p>
  {:else}
    <table class="table min-w-[560px]">
      <thead><tr><th class="pl-5">Time</th><th>Kind</th><th>Exit code</th><th>Duration</th><th>From</th><th class="pr-5">Body</th></tr></thead>
      <tbody>
        {#each pings as p (p.id)}
          <tr>
            <td class="num pl-5 text-xs text-fg" title={datetime(p.ts)}>{ago(p.ts, clock.now)}</td>
            <td><Badge tone={tones[p.kind] ?? "muted"}>{kindLabel[p.kind] ?? p.kind}</Badge></td>
            <td class="num text-xs text-fg-2">{p.exit_code ?? "—"}</td>
            <td class="num text-xs text-fg-2">{p.duration !== null ? duration(p.duration, 2) : "—"}</td>
            <td class="num text-xs text-fg-3">{p.remote ?? "—"}</td>
            <td class="pr-5 text-xs">
              {#if p.body}
                <button class="inline-flex items-center gap-1 text-fg-2 hover:text-fg" onclick={() => (open[p.id] = !open[p.id])} aria-expanded={!!open[p.id]}>
                  <ChevronRight size={12} class="transition-transform {open[p.id] ? 'rotate-90' : ''}" />{open[p.id] ? "Hide" : "Show"}
                </button>
              {:else}<span class="text-fg-3">—</span>{/if}
            </td>
          </tr>
          {#if p.body && open[p.id]}
            <tr><td colspan="6" class="p-0"><pre class="num max-h-72 overflow-auto bg-[var(--mn-glass)] px-5 py-3 text-[12px] leading-relaxed whitespace-pre-wrap text-fg">{p.body}</pre></td></tr>
          {/if}
        {/each}
      </tbody>
    </table>
  {/if}
</section>
