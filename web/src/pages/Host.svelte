<script lang="ts">
  import { Activity, EyeOff, LayoutDashboard, ListChecks, Settings, ArrowDownToLine, ArrowUpFromLine, BellOff, ChevronRight, Clock, Cpu, MemoryStick, RefreshCw, Server, ServerCrash, Tag, Terminal } from "@lucide/svelte";
  import { api, ApiError } from "../lib/api";
  import type { HostDetail, ServiceCounts, Target } from "../lib/types";
  import { ago, datetime, duration, hostName, hostStateLabel, hostTone, kb } from "../lib/format";
  import { clock, fleet, onLiveTarget, theme, toastError } from "../lib/state.svelte";
  import { hostHref } from "../lib/router.svelte";
  import Badge from "../lib/components/Badge.svelte";
  import Empty from "../lib/components/Empty.svelte";
  import EventsList from "../lib/components/EventsList.svelte";
  import StatusDot from "../lib/components/StatusDot.svelte";
  import Tabs from "../lib/components/Tabs.svelte";
  import HostOverview from "./host/HostOverview.svelte";
  import HostServices from "./host/HostServices.svelte";
  import HostSettings from "./host/HostSettings.svelte";
  import { can } from "../lib/state.svelte";

  import CharacterHero from "../lib/components/character/Hero.svelte";
  import CharacterStatus from "../lib/components/character/Status.svelte";

  let { id, tab = "overview" }: { id: number; tab?: string } = $props();

  let host = $state<HostDetail | null>(null);
  let notFound = $state(false);
  let refreshing = $state(false);
  let target = $state<Target | null>(null);

  $effect(() =>
    onLiveTarget((t) => {
      if (t.id === host?.target_id) target = t;
    }),
  );

  // Connection details are admin-only; others just see "pulled by Monarch".
  $effect(() => {
    const tid = host?.target_id;
    if (!tid || !can("admin")) {
      target = null;
      return;
    }
    api
      .targets()
      .then((ts) => (target = ts.find((t) => t.id === tid) ?? null))
      .catch(() => (target = null));
  });

  async function load() {
    refreshing = true;
    try {
      host = await api.host(id);
      notFound = false;
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) notFound = true;
      else toastError(e, "Failed to load host");
    } finally {
      refreshing = false;
    }
  }

  $effect(() => {
    void id;
    load();
  });

  // Refetch when a new report arrives for this host.
  const liveSeen = $derived(fleet.hosts[id]?.last_seen);
  $effect(() => {
    if (liveSeen && host && liveSeen > host.last_seen + 0.5) load();
  });

  const live = $derived(fleet.hosts[id]);
  const counts = $derived.by((): ServiceCounts => {
    const c = { total: 0, ok: 0, failed: 0, unmonitored: 0, pending: 0 };
    for (const s of host?.services ?? []) {
      c.total++;
      if (s.state === "ok") c.ok++;
      else if (s.state === "failed") c.failed++;
      else if (s.state === "unmonitored") c.unmonitored++;
      else c.pending++;
    }
    return c;
  });
  const hstate = $derived(live?.state ?? host?.state ?? "ok");
  const lastSeen = $derived(live?.last_seen ?? host?.last_seen ?? 0);
  const ignored = $derived(live?.ignored ?? host?.ignored ?? false);
  const muted = $derived(host?.muted_until === "forever" || (typeof host?.muted_until === "number" && host.muted_until > clock.now));

  $effect(() => {
    if (host) document.title = `${hostName(host)} · Monarch`;
  });

  const tabs = $derived([
    { id: "overview", label: "Overview", icon: LayoutDashboard },
    { id: "services", label: "Services", icon: ListChecks, count: counts.total },
    { id: "events", label: "Events", icon: Activity },
    ...(can("admin") ? [{ id: "settings", label: "Settings", icon: Settings }] : []),
  ]);
</script>

{#if notFound}
  <div class="card"><Empty icon={ServerCrash} title="Host not found" body="It may have been removed."><a class="btn btn-primary" href="/hosts">All hosts</a></Empty></div>
{:else if !host}
  <div class="space-y-4">
    <div class="skeleton h-5 w-40"></div>
    <div class="skeleton h-32 w-full rounded-2xl"></div>
    <div class="grid gap-4 lg:grid-cols-3">{#each Array(3) as _, i (i)}<div class="skeleton h-60 rounded-2xl"></div>{/each}</div>
  </div>
{:else}
  <div class="space-y-6">
    <nav class="flex items-center gap-1.5 text-xs text-fg-3" aria-label="Breadcrumb">
      <a href="/hosts" class="hover:text-fg">Hosts</a>
      <ChevronRight size={12} />
      <span class="text-fg-2">{hostName(host)}</span>
    </nav>

    {#if theme.style === "character"}
      <CharacterHero title={hostName(host)} description={`${hstate === "offline" ? "Last report" : "Reporting"} ${ago(lastSeen, clock.now)}`} icon={Server}>
        <div class="c-hero-facts">
          <CharacterStatus state={hstate} />
          <span>Kernel {host.os.release ?? "Unknown"}</span>
          {#if host.system.load}<span>{hstate === "offline" ? "Last reported load" : "Load average"} {host.system.load.map((n) => n.toFixed(2)).join("  ")}</span>{/if}
          {#if ignored}<span class="tone-warn text-tone"><EyeOff size={16} /> Ignored</span>{:else if muted}<span><BellOff size={16} /> Notifications silenced</span>{/if}
        </div>
      </CharacterHero>
      <div class="c-summary-links">
        <a href={hostHref(host.id, "services")}>{counts.total} services</a>
        {#if hstate !== "offline"}
          <a href={hostHref(host.id, "services") + "?state=failed"}>{counts.failed} failing</a>
          <a href={hostHref(host.id, "services") + "?state=unmonitored"}>{counts.unmonitored} unmonitored</a>
        {:else}<span>Service states are from the last report.</span>{/if}
        <button class="btn btn-ghost" onclick={load} disabled={refreshing}><RefreshCw size={16} /> Refresh</button>
      </div>
    {:else}
    <!-- hero -->
    <section class="card tone-{hostTone(hstate)} relative overflow-hidden p-5 sm:p-6">
      <div class="pointer-events-none absolute -top-24 -right-24 h-64 w-64 rounded-full bg-tone opacity-[0.10] blur-3xl"></div>
      <div class="relative flex flex-wrap items-start justify-between gap-5">
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-3">
            <StatusDot tone={hostTone(hstate)} pulse={hstate !== "ok"} size={10} />
            <h1 class="truncate text-2xl font-semibold tracking-tight text-fg sm:text-[28px]">{hostName(host)}</h1>
            <Badge tone={hostTone(hstate)}>{hostStateLabel[hstate]}</Badge>
            {#if ignored}<Badge tone="warn"><EyeOff size={12} /> Ignored</Badge>{/if}
            {#if muted && !ignored}
              {#if host.muted_until === "forever"}<Badge tone="muted"><BellOff size={12} /> muted forever</Badge>
              {:else if typeof host.muted_until === "number"}<Badge tone="muted"><BellOff size={12} /> muted until {datetime(host.muted_until)}</Badge>{/if}
            {/if}
            {#if host.source === "pull"}
              <a
                href={can("admin") ? "/settings/hosts" : undefined}
                class="inline-flex h-6 items-center gap-1.5 rounded-full border border-[color-mix(in_oklab,var(--mn-accent)_35%,transparent)] bg-[color-mix(in_oklab,var(--mn-accent)_10%,transparent)] px-2.5 text-xs text-fg-2 hover:text-fg"
                title={target ? `Polled from ${target.url}${target.ssh ? ` via ssh ${target.ssh.destination}` : ""}` : "Polled by Monarch"}
              >
                {#if target?.ssh}<Terminal size={12} class="text-accent" /> Pulled via SSH <span class="num">{target.ssh.destination}</span>{:else}<ArrowDownToLine size={12} class="text-accent" /> Pulled by Monarch{/if}
              </a>
            {:else}
              <span class="inline-flex h-6 items-center gap-1.5 rounded-full border border-line px-2.5 text-xs text-fg-3" title="Monit reports via set mmonit">
                <ArrowUpFromLine size={12} /> Pushes to Monarch
              </span>
            {/if}
          </div>
          {#if host.display_name && host.display_name !== host.hostname}<div class="num mt-1 text-xs text-fg-3">{host.hostname}</div>{/if}
          {#if host.description}<p class="mt-2 max-w-2xl text-[13px] text-fg-2">{host.description}</p>{/if}
          <div class="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-fg-2">
            {#if host.os.distro}<span>{host.os.distro}</span>{/if}
            {#if host.os.name || host.os.release}<span>{[host.os.name, host.os.release].filter(Boolean).join(" ")}</span>{/if}
            {#if host.os.machine}<span class="text-fg-3">{host.os.machine}</span>{/if}
            {#if host.cpu_count}<span class="flex items-center gap-1"><Cpu size={12} class="text-fg-3" />{host.cpu_count} CPU</span>{/if}
            {#if host.mem_total_kb}<span class="flex items-center gap-1"><MemoryStick size={12} class="text-fg-3" />{kb(host.mem_total_kb, 0)}</span>{/if}
            <span class="flex items-center gap-1"><Clock size={12} class="text-fg-3" />up {duration(live?.system.uptime ?? host.system.uptime)}</span>
            {#each host.hostgroups as g (g)}
              <a href="/hosts?group={encodeURIComponent(g)}" class="flex items-center gap-1 rounded-md border border-line px-1.5 py-px text-[11px] text-fg-3 hover:text-fg"><Tag size={10} />{g}</a>
            {/each}
          </div>
        </div>
        <div class="flex items-center gap-3">
          <div class="text-right">
            <div class="eyebrow">Last report</div>
            <div class="num mt-0.5 text-sm font-medium {host.online ? 'text-fg' : 'text-bad'}" title={datetime(lastSeen)}>{ago(lastSeen, clock.now)}</div>
            <div class="num text-[11px] text-fg-3">{host.agentless ? "check-ins only" : `${host.source === "pull" && target ? `polled every ${target.interval}s` : `every ${host.poll}s`} · Monit ${host.monit_version ?? "?"}`}</div>
          </div>
          <button class="btn btn-icon" onclick={load} aria-label="Refresh" disabled={refreshing}><RefreshCw size={15} class={refreshing ? "animate-spin" : ""} /></button>
        </div>
      </div>

      <div class="relative mt-5 grid grid-cols-2 gap-3 sm:grid-cols-5">
        {#each [["Services", counts.total, "fg"], ["Healthy", counts.ok, "ok"], ["Failed", counts.failed, "bad"], ["Pending", counts.pending, "warn"], ["Unmonitored", counts.unmonitored, "warn"]] as [label, n, t] (label)}
          <a href={hostHref(host.id, "services") + (t === "fg" ? "" : `?state=${label === "Unmonitored" ? "unmonitored" : t === "bad" ? "failed" : t === "warn" ? "pending" : "ok"}`)} class="{t === 'fg' ? 'col-span-2 sm:col-span-1' : ''} rounded-xl border border-line bg-surface-2/50 px-3.5 py-2.5 transition-colors hover:border-line-strong tone-{t === 'fg' ? 'info' : t}">
            <div class="text-[11px] text-fg-3">{label}</div>
            <div class="num mt-0.5 text-xl font-semibold {t !== 'fg' && (n as number) > 0 ? 'text-tone' : 'text-fg'}">{n}</div>
          </a>
        {/each}
      </div>
    </section>

    {/if}

    <Tabs {tabs} active={tab} href={(t) => hostHref(host!.id, t === "overview" ? undefined : t)} />

    {#if tab === "services"}
      <HostServices {host} onchange={load} />
    {:else if tab === "events"}
      <EventsList host={host.id} />
    {:else if tab === "settings" && can("admin")}
      <HostSettings {host} {target} onsaved={(h) => { host = h; if (fleet.hosts[h.id]) fleet.hosts[h.id].ignored = h.ignored; }} />
    {:else}
      <HostOverview {host} />
    {/if}
  </div>
{/if}
