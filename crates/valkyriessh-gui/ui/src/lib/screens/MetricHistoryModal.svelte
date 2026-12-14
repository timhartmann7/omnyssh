<script lang="ts">
  // Historical metric charts & actionable alert history modal (issue 14).
  import Modal from '#lib/components/Modal.svelte';
  import { Button } from '#lib/theme';
  import {
    METRIC_KEYS,
    METRIC_LABELS,
    metricThresholds,
    resolveThreshold,
    type MetricKey
  } from '#lib/stores/metricThresholds';
  import {
    alertHistory,
    alertPrefs,
    clearAlertHistory,
    filterTimeRange,
    metricSeries,
    summarizeSeries,
    type TimeRange
  } from '#lib/stores/metricAlerts';

  let { hostName, onClose }: { hostName: string; onClose: () => void } = $props();

  let selectedMetric = $state<MetricKey>('cpu');
  let selectedRange = $state<TimeRange>('1h');
  let onlyThisHostAlerts = $state(true);

  const hostSeries = $derived($metricSeries.get(hostName));
  const points = $derived(filterTimeRange(hostSeries?.[selectedMetric], selectedRange));
  const summary = $derived(summarizeSeries(points));
  const rule = $derived(resolveThreshold($metricThresholds[hostName], selectedMetric));
  const hostMuted = $derived($alertPrefs.mutedHosts.includes(hostName));

  const visibleAlerts = $derived(
    onlyThisHostAlerts
      ? $alertHistory.filter((a) => a.hostName === hostName)
      : $alertHistory
  );

  const W = 520;
  const H = 160;
  const PAD = 12;

  const polyline = $derived.by(() => {
    if (points.length === 0) return '';
    if (points.length === 1) {
      const y = H - PAD - (Math.min(100, Math.max(0, points[0].value)) / 100) * (H - PAD * 2);
      return `${PAD},${y.toFixed(1)} ${W - PAD},${y.toFixed(1)}`;
    }
    const minTs = points[0].ts;
    const span = Math.max(1, points[points.length - 1].ts - minTs);
    return points
      .map((p) => {
        const x = PAD + ((p.ts - minTs) / span) * (W - PAD * 2);
        const y = H - PAD - (Math.min(100, Math.max(0, p.value)) / 100) * (H - PAD * 2);
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(' ');
  });

  function yForPct(pct: number): number {
    return H - PAD - (Math.min(100, Math.max(0, pct)) / 100) * (H - PAD * 2);
  }

  function formatTime(ts: number): string {
    return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }
</script>

<Modal label="Metric history and alerts for {hostName}" {onClose}>
  <div class="w-full max-w-xl space-y-4 px-5 py-4">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-default pb-3">
      <div>
        <h2 class="text-sm font-semibold text-fg">Metrics &amp; Alerts — {hostName}</h2>
        <p class="text-xs text-muted">Local bounded history (no remote telemetry)</p>
      </div>
      <div class="flex items-center gap-1.5">
        {#each ['1h', '24h', '7d'] as const as range (range)}
          <button
            type="button"
            class="rounded px-2 py-0.5 font-mono text-xs transition {selectedRange === range
              ? 'bg-accent text-accent-fg'
              : 'bg-surface-inset text-muted hover:text-fg'}"
            onclick={() => (selectedRange = range)}
          >
            {range}
          </button>
        {/each}
      </div>
    </div>

    <!-- Metric selector -->
    <div class="flex flex-wrap items-center gap-1.5">
      {#each METRIC_KEYS as key (key)}
        <button
          type="button"
          class="rounded-full px-3 py-1 text-xs font-medium transition {selectedMetric === key
            ? 'bg-accent text-accent-fg'
            : 'border border-default bg-surface text-muted hover:text-fg'}"
          onclick={() => (selectedMetric = key)}
        >
          {METRIC_LABELS[key]}
        </button>
      {/each}
    </div>

    <!-- Chart -->
    <div class="rounded-lg border border-default bg-surface-inset p-3">
      {#if summary}
        <svg viewBox="0 0 {W} {H}" class="h-40 w-full overflow-visible" aria-label="{METRIC_LABELS[selectedMetric]} chart">
          {#if !rule.ignore}
            <!-- Critical threshold band -->
            <rect
              x={PAD}
              y={PAD}
              width={W - PAD * 2}
              height={Math.max(0, yForPct(rule.crit) - PAD)}
              class="fill-status-crit/10"
            />
            <!-- Warn threshold band -->
            <rect
              x={PAD}
              y={yForPct(rule.crit)}
              width={W - PAD * 2}
              height={Math.max(0, yForPct(rule.warn) - yForPct(rule.crit))}
              class="fill-status-warn/10"
            />
            <line
              x1={PAD}
              x2={W - PAD}
              y1={yForPct(rule.warn)}
              y2={yForPct(rule.warn)}
              stroke-dasharray="4 3"
              class="stroke-status-warn/60"
              stroke-width="1"
            />
            <line
              x1={PAD}
              x2={W - PAD}
              y1={yForPct(rule.crit)}
              y2={yForPct(rule.crit)}
              stroke-dasharray="4 3"
              class="stroke-status-crit/60"
              stroke-width="1"
            />
          {/if}
          <polyline
            fill="none"
            stroke-width="2"
            stroke-linejoin="round"
            stroke-linecap="round"
            class="stroke-accent"
            points={polyline}
          />
        </svg>

        <div class="mt-2 grid grid-cols-4 gap-2 text-center text-xs">
          <div class="rounded bg-surface px-2 py-1.5">
            <div class="text-[10px] uppercase text-faint">Latest</div>
            <div class="font-mono font-semibold text-fg">{summary.latest.toFixed(1)}%</div>
          </div>
          <div class="rounded bg-surface px-2 py-1.5">
            <div class="text-[10px] uppercase text-faint">Min</div>
            <div class="font-mono font-semibold text-fg">{summary.min.toFixed(1)}%</div>
          </div>
          <div class="rounded bg-surface px-2 py-1.5">
            <div class="text-[10px] uppercase text-faint">Avg</div>
            <div class="font-mono font-semibold text-fg">{summary.avg.toFixed(1)}%</div>
          </div>
          <div class="rounded bg-surface px-2 py-1.5">
            <div class="text-[10px] uppercase text-faint">Max</div>
            <div class="font-mono font-semibold text-fg">{summary.max.toFixed(1)}%</div>
          </div>
        </div>
      {:else}
        <div class="flex h-40 items-center justify-center text-xs text-muted">
          {METRIC_LABELS[selectedMetric]} metric is unavailable for {hostName} in this window.
        </div>
      {/if}
    </div>

    <!-- Alert controls -->
    <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-default bg-surface-raised/60 px-3 py-2 text-xs">
      <label class="flex cursor-pointer items-center gap-2 text-fg">
        <input
          type="checkbox"
          checked={$alertPrefs.enabled}
          onchange={(e) => alertPrefs.setEnabled((e.currentTarget as HTMLInputElement).checked)}
        />
        <span>Alerts enabled globally</span>
      </label>
      <label class="flex cursor-pointer items-center gap-2 text-fg">
        <input
          type="checkbox"
          checked={!hostMuted}
          onchange={() => alertPrefs.toggleHostMuted(hostName)}
        />
        <span>Alerts for {hostName}</span>
      </label>
    </div>

    <!-- Alert history -->
    <div class="space-y-1.5">
      <div class="flex items-center justify-between text-xs">
        <div class="flex items-center gap-2">
          <span class="font-medium text-fg">Alert history</span>
          <button
            type="button"
            class="text-[11px] text-muted underline hover:text-fg"
            onclick={() => (onlyThisHostAlerts = !onlyThisHostAlerts)}
          >
            {onlyThisHostAlerts ? 'Show all hosts' : `Only ${hostName}`}
          </button>
        </div>
        {#if $alertHistory.length > 0}
          <button
            type="button"
            class="text-[11px] text-muted hover:text-fg"
            onclick={clearAlertHistory}
          >
            Clear
          </button>
        {/if}
      </div>

      {#if visibleAlerts.length === 0}
        <p class="rounded-lg bg-surface-inset px-3 py-2 text-xs text-muted">No alerts recorded yet.</p>
      {:else}
        <ul class="max-h-36 space-y-1 overflow-y-auto rounded-lg bg-surface-inset p-2 text-xs">
          {#each visibleAlerts as item (item.id)}
            <li class="flex items-center justify-between gap-2 rounded bg-surface px-2.5 py-1.5">
              <span
                class="truncate"
                class:text-status-crit={item.severity === 'crit'}
                class:text-status-warn={item.severity === 'warn'}
                class:text-status-ok={item.severity === 'recovered'}
              >
                {item.message}
              </span>
              <span class="shrink-0 font-mono text-[10px] text-faint">{formatTime(item.ts)}</span>
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    <div class="flex justify-end">
      <Button variant="primary" onclick={onClose}>Done</Button>
    </div>
  </div>
</Modal>
