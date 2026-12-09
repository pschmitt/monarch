<script lang="ts">
  import { onMount } from "svelte";
  import type { MonarchEvent, Overview } from "../../lib/types";
  import { api } from "../../lib/api";
  import { fleet, onLiveEvent, toastError } from "../../lib/state.svelte";
  import { hostHref } from "../../lib/router.svelte";

  // M/Monit's dashboard: hosts pie, 24-hour event bars and "Messages", the
  // unacknowledged failure events. Dismissing a message acknowledges it.

  let data = $state<Overview | null>(null);
  let issues = $state<MonarchEvent[] | null>(null);
  let generation = 0;

  async function load() {
    const current = ++generation;
    try {
      const [overview, unacked] = await Promise.all([api.overview(), api.events({ unacked: true, limit: 50 })]);
      if (current !== generation) return;
      data = overview;
      issues = unacked.events;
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

  async function dismiss(event: MonarchEvent) {
    issues = issues?.filter((e) => e.id !== event.id) ?? null;
    try {
      await api.ackEvent(event.id);
    } catch (error) {
      toastError(error, "Failed to dismiss the message");
      void load();
    }
  }

  const messages = $derived((issues ?? []).filter((e) => e.host_id == null || !fleet.hosts[e.host_id]?.ignored));

  // ------------------------------------------------------------ hosts pie

  const hosts = $derived(Object.values(fleet.hosts).filter((h) => !h.ignored));
  const slices = $derived.by(() => {
    const failed = hosts.filter((h) => !h.online).length;
    const degraded = hosts.filter((h) => h.online && h.state === "degraded").length;
    const parts = [
      { key: "bad", label: "failed", count: failed },
      { key: "warn", label: "some services failed/unmonitored", count: degraded },
      { key: "ok", label: "ok", count: hosts.length - failed - degraded },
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

  const R = 150;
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

  const W = 460;
  const H = 400;
  const pad = { top: 16, right: 16, bottom: 30, left: 30 };
  const activity = $derived(data?.activity ?? []);
  const yMax = $derived.by(() => {
    const max = Math.max(1, ...activity.map((a) => a.ok + a.failed));
    const raw = max / 8;
    const mag = 10 ** Math.floor(Math.log10(raw));
    const step = Math.max(1, [1, 2, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? raw);
    return { step, top: Math.ceil(max / step) * step };
  });
  const ticks = $derived(Array.from({ length: Math.floor(yMax.top / yMax.step) + 1 }, (_, i) => i * yMax.step));
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;
  const y = (v: number) => pad.top + plotH - (v / yMax.top) * plotH;
  const slot = $derived(plotW / Math.max(1, activity.length));
  const barW = $derived(Math.max(2, Math.min(4, slot * 0.3)));
  const hhmm = (ts: number) => new Date(ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
  const labelEvery = $derived(Math.max(1, Math.ceil(activity.length / 8)));

  const stamp = (ts: number) => {
    const d = new Date(ts * 1000);
    const date = d.toLocaleDateString("en-US", { month: "short", day: "2-digit", year: "numeric" }).replace(",", "");
    return `[${date} ${d.toLocaleTimeString([], { hour12: false })}]`;
  };
</script>

<div class="mmonit-page">
  <div class="mmonit-page-head">
    <h1>Latest status</h1>
    <a href="/settings/about" class="mmonit-help" aria-label="About Monarch" title="About Monarch">?</a>
  </div>

  <div class="mmonit-row">
    <a href="/hosts" class="mmonit-box mmonit-link-box" aria-label="Hosts: {slices.map((s) => `${s.count} ${s.label}`).join(', ') || 'none'}">
      <div class="mmonit-box-title"><h2>Hosts Status</h2></div>
      <div class="mmonit-chart-wrap">
        {#if !fleet.loaded}
          <p class="mmonit-muted">Loading…</p>
        {:else if !slices.length}
          <p class="mmonit-muted">No hosts yet</p>
        {:else}
          <svg viewBox="0 0 400 400" class="mmonit-chart" aria-hidden="true">
            {#each slices as s (s.key)}
              {#if s.share >= 1}
                <circle cx="200" cy="200" r={R} class="fill-{s.key}" />
              {:else}
                <path d={arc(s.start, s.end)} class="fill-{s.key}" />
              {/if}
            {/each}
            {#each slices as s (s.key)}
              {@const [lx, ly] = s.share >= 1 ? [200, 200] : point((s.start + s.end) / 2, R * 0.6)}
              {#if s.share >= 0.04}
                <text x={lx} y={ly - 4} text-anchor="middle">{s.label}</text>
                <text x={lx} y={ly + 16} text-anchor="middle">{Math.round(s.share * 100)}%</text>
              {/if}
            {/each}
          </svg>
        {/if}
      </div>
    </a>

    <a href="/events" class="mmonit-box mmonit-link-box" aria-label="{data?.events_24h ?? 0} events in the last 24 hours">
      <div class="mmonit-box-title"><h2>Events in last 24-hours</h2></div>
      <div class="mmonit-chart-wrap">
        {#if !data}
          <p class="mmonit-muted">Loading…</p>
        {:else}
          <svg viewBox="0 0 {W} {H}" class="mmonit-chart" aria-hidden="true">
            {#each ticks as t (t)}
              <line x1={pad.left} x2={W - pad.right} y1={y(t)} y2={y(t)} class="grid" />
              <text x={pad.left - 8} y={y(t) + 4} text-anchor="end" class="axis">{t}</text>
            {/each}
            {#each activity as a, i (a.ts)}
              {@const x = pad.left + i * slot + (slot - barW) / 2}
              {#if a.failed}<rect {x} y={y(a.failed)} width={barW} height={y(0) - y(a.failed)} class="bar-bad" />{/if}
              {#if a.ok}<rect {x} y={y(a.failed + a.ok)} width={barW} height={y(a.failed) - y(a.failed + a.ok)} class="bar-ok" />{/if}
              {#if i % labelEvery === 0}
                <text x={pad.left + i * slot + slot / 2} y={H - 8} text-anchor="middle" class="axis">{hhmm(a.ts)}</text>
              {/if}
            {/each}
          </svg>
        {/if}
      </div>
    </a>
  </div>

  {#if messages.length}
    <section class="mmonit-box">
      <div class="mmonit-box-title"><h2>Messages</h2></div>
      <div class="mmonit-box-content">
        {#each messages as e (e.id)}
          <div class="mmonit-alert error">
            <button class="mmonit-alert-close" title="Dismiss" aria-label="Dismiss" onclick={() => dismiss(e)}>×</button>
            {stamp(e.created_at)}
            {#if e.host_id != null}
              Host <strong><a href={hostHref(e.host_id)}>{e.host}</a></strong>
              {#if e.service && e.service !== e.host}reported a problem with <strong>{e.service}</strong>:{:else}reported a problem:{/if}
            {/if}
            {e.message}
          </div>
        {/each}
      </div>
    </section>
  {/if}
</div>
