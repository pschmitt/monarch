<script lang="ts">
  import { CircleCheck, CircleOff, EyeOff, TriangleAlert } from "@lucide/svelte";

  let { healthy, degraded, offline, ignored, loading }: {
    healthy: number;
    degraded: number;
    offline: number;
    ignored: number | null;
    loading: boolean;
  } = $props();

  const total = $derived(healthy + degraded + offline);
  const segments = $derived([
    { label: "Healthy", count: healthy, color: "var(--mn-pie-ok)", icon: CircleCheck },
    { label: "Degraded", count: degraded, color: "var(--mn-pie-warn)", icon: TriangleAlert },
    { label: "Offline", count: offline, color: "var(--mn-pie-bad)", icon: CircleOff },
  ]);
  const slices = $derived.by(() => {
    let end = 0;
    return segments.filter(({ count }) => count > 0).map((segment) => {
      const start = end;
      end += segment.count / total;
      const angle = (start + end) * Math.PI;
      return {
        ...segment,
        start,
        end,
        x: 50 + Math.sin(angle) * 28,
        y: 50 - Math.cos(angle) * 28,
      };
    });
  });
  const background = $derived(total
    ? `conic-gradient(${slices.map(({ color, start, end }) => `${color} ${start}turn ${end}turn`).join(", ")})`
    : "var(--mn-line-strong)");
</script>

<a href="/hosts" class="card card-hover flex flex-col overflow-hidden">
  <h2 class="mmonit-panel-title border-b border-line px-3 py-2 text-sm font-semibold">Host health</h2>
  {#if loading}
    <p class="p-3 text-xs text-fg-2">Loading hosts…</p>
  {:else}
    <div class="flex flex-1 flex-wrap items-center gap-x-4 gap-y-2 p-3">
      <div class="relative h-20 w-20 shrink-0 rounded-full" style:background aria-hidden="true">
        {#each slices as slice (slice.label)}
          {#if slice.count / total >= 0.15}
            <span class="absolute -translate-x-1/2 -translate-y-1/2 text-white" style:left={`${slices.length === 1 ? 50 : slice.x}%`} style:top={`${slices.length === 1 ? 50 : slice.y}%`}>
              <slice.icon size={14} />
            </span>
          {/if}
        {/each}
      </div>
      <ul class="space-y-1 text-xs text-fg-2">
        {#each segments as segment (segment.label)}
          <li class="flex items-center gap-1.5">
            <segment.icon size={14} class="shrink-0" aria-hidden="true" />
            <span>{segment.label}</span>
            <strong class="tabular">{segment.count}</strong>
          </li>
        {/each}
        {#if ignored}
          <li class="flex items-center gap-1.5"><EyeOff size={14} aria-hidden="true" /> Ignored <strong class="tabular">{ignored}</strong></li>
        {/if}
      </ul>
    </div>
  {/if}
</a>
