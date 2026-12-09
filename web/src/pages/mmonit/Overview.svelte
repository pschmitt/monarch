<script lang="ts">
  import { onMount } from "svelte";
  import type { Overview } from "../../lib/types";
  import { api } from "../../lib/api";
  import { hostName } from "../../lib/format";
  import { fleet, onLiveEvent, toastError } from "../../lib/state.svelte";
  import { hostHref, serviceHref } from "../../lib/router.svelte";

  let data = $state<Overview | null>(null);
  let generation = 0;

  async function load() {
    const current = ++generation;
    try {
      const overview = await api.overview();
      if (current === generation) data = overview;
    } catch (error) {
      toastError(error, "Failed to load the fleet status");
    }
  }

  onMount(() => {
    void load();
    const timer = setInterval(load, 30000);
    const unsubscribe = onLiveEvent(() => void load());
    return () => {
      clearInterval(timer);
      unsubscribe();
    };
  });

  // ------------------------------------------------------------ hosts pie

  const hosts = $derived(Object.values(fleet.hosts).filter((h) => !h.ignored));
  const offlineHosts = $derived(hosts.filter((h) => !h.online).sort((a, b) => a.last_seen - b.last_seen));
  const slices = $derived.by(() => {
    const offline = offlineHosts.length;
    const degraded = hosts.filter((h) => h.online && h.state === "degraded").length;
    const ok = hosts.length - offline - degraded;
    const parts = [
      { key: "bad", label: "offline", count: offline },
      { key: "warn", label: "some services failed", count: degraded },
      { key: "ok", label: "ok", count: ok },
    ].filter((p) => p.count > 0);
    const total = parts.reduce((sum, p) => sum + p.count, 0);
    let start = 0;
    return parts.map((p) => {
      const share = p.count / total;
      const slice = { ...p, share, start, end: start + share };
      start += share;
      return slice;
    });
  });

  const R = 180;
  const point = (turn: number, r: number) => {
    const a = turn * 2 * Math.PI;
    return [200 + Math.sin(a) * r, 200 - Math.cos(a) * r];
  };
  function arc(start: number, end: number) {
    const [x1, y1] = point(start, R);
    const [x2, y2] = point(end, R);
    return `M200 200 L${x1} ${y1} A${R} ${R} 0 ${end - start > 0.5 ? 1 : 0} 1 ${x2} ${y2} Z`;
  }

  // ------------------------------------------------------------ events bars

  const W = 640;
  const H = 400;
  const pad = { top: 14, right: 12, bottom: 34, left: 40 };
  const activity = $derived(data?.activity ?? []);
  const yMax = $derived.by(() => {
    const max = Math.max(1, ...activity.map((a) => a.ok + a.failed));
    const raw = max / 6;
    const mag = 10 ** Math.floor(Math.log10(raw));
    const step = [1, 2, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? raw;
    return { step: Math.max(1, step), top: Math.max(1, Math.ceil(max / Math.max(1, step)) * Math.max(1, step)) };
  });
  const ticks = $derived(Array.from({ length: Math.floor(yMax.top / yMax.step) + 1 }, (_, i) => i * yMax.step));
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;
  const y = (v: number) => pad.top + plotH - (v / yMax.top) * plotH;
  const slot = $derived(plotW / Math.max(1, activity.length));
  const barW = $derived(Math.max(2, Math.min(8, slot * 0.4)));
  const hhmm = (ts: number) => new Date(ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
  const labelEvery = $derived(Math.max(1, Math.ceil(activity.length / 8)));

  // ------------------------------------------------------------ messages

  const stamp = (ts: number | null) => {
    if (!ts) return "";
    const d = new Date(ts * 1000);
    const date = d.toLocaleDateString("en-US", { month: "short", day: "2-digit", year: "numeric" }).replace(",", "");
    return `[${date} ${d.toLocaleTimeString([], { hour12: false })}]`;
  };
</script>

<div class="mmonit-page">
  <div class="mmonit-page-head">
    <h1 class="mmonit-title">Latest status</h1>
    <a href="/settings/about" class="mmonit-help" aria-label="About Monarch" title="About Monarch">?</a>
  </div>

  <div class="grid gap-8 lg:grid-cols-2">
    <section class="mmonit-panel">
      <h2>Hosts Status</h2>
      <a href="/hosts" class="mmonit-panel-body flex items-center justify-center" aria-label="Hosts: {slices.map((s) => `${s.count} ${s.label}`).join(', ') || 'none'}">
        {#if !fleet.loaded}
          <p class="mmonit-muted">Loading…</p>
        {:else if !slices.length}
          <p class="mmonit-muted">No hosts yet</p>
        {:else}
          <svg viewBox="0 0 400 400" class="mmonit-chart mmonit-pie" role="img" aria-hidden="true">
            {#each slices as s (s.key)}
              {#if s.share >= 1}
                <circle cx="200" cy="200" r={R} class="fill-{s.key}" />
              {:else}
                <path d={arc(s.start, s.end)} class="fill-{s.key}" />
              {/if}
            {/each}
            {#each slices as s (s.key)}
              {@const [lx, ly] = s.share >= 1 ? [200, 200] : point((s.start + s.end) / 2, R * 0.58)}
              {#if s.share >= 0.04}
                <text x={lx} y={ly - 6} text-anchor="middle">{s.label}</text>
                <text x={lx} y={ly + 18} text-anchor="middle">{Math.round(s.share * 100)}%</text>
              {/if}
            {/each}
          </svg>
        {/if}
      </a>
    </section>

    <section class="mmonit-panel">
      <h2>Events in last 24-hours</h2>
      <a href="/events" class="mmonit-panel-body flex items-center" aria-label="{data?.events_24h ?? 0} events in the last 24 hours">
        {#if !data}
          <p class="mmonit-muted mx-auto">Loading…</p>
        {:else}
          <svg viewBox="0 0 {W} {H}" class="mmonit-chart" role="img" aria-hidden="true">
            {#each ticks as t (t)}
              <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} class="grid" />
              <text x={pad.left - 10} y={y(t) + 5} text-anchor="end" class="axis">{t}</text>
            {/each}
            {#each activity as a, i (a.ts)}
              {@const x = pad.left + i * slot + (slot - barW) / 2}
              {#if a.failed}<rect {x} y={y(a.failed)} width={barW} height={y(0) - y(a.failed)} class="fill-bad" />{/if}
              {#if a.ok}<rect {x} y={y(a.failed + a.ok)} width={barW} height={y(a.failed) - y(a.failed + a.ok)} class="fill-ok" />{/if}
              {#if i % labelEvery === 0}
                <text x={pad.left + i * slot + slot / 2} y={H - 8} text-anchor="middle" class="axis">{hhmm(a.ts)}</text>
              {/if}
            {/each}
          </svg>
        {/if}
      </a>
    </section>
  </div>

  <section class="mmonit-panel">
    <h2>Messages</h2>
    <div class="mmonit-panel-body space-y-3">
      {#if !data}
        <p class="mmonit-muted">Loading…</p>
      {:else}
        {#each offlineHosts as h (h.id)}
          <a href={hostHref(h.id)} class="mmonit-alert bad">
            {stamp(h.last_seen)} Host <b>{hostName(h)}</b> stopped reporting. No status update received since the last poll.
          </a>
        {/each}
        {#each data.failing as f (`${f.host_id}/${f.service}`)}
          <a href={serviceHref(f.host_id, f.service)} class="mmonit-alert bad">
            {stamp(f.since)} Host <b>{f.host}</b> reported a problem with <b>{f.service}</b>: {f.status_text}
          </a>
        {/each}
        {#each data.unmonitored as s (`${s.host_id}/${s.service}`)}
          <a href={serviceHref(s.host_id, s.service)} class="mmonit-alert warn">
            {stamp(s.since)} Service <b>{s.service}</b> on host <b>{s.host}</b> is not monitored: {s.status_text}
          </a>
        {/each}
        {#if !offlineHosts.length && !data.failing.length && !data.unmonitored.length}
          <div class="mmonit-alert ok">All hosts are reporting and all services are ok.</div>
        {/if}
      {/if}
    </div>
  </section>
</div>
