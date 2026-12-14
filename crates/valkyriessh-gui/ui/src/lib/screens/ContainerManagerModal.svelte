<script lang="ts">
  // Docker & Podman container management modal (issue 9).
  import { onMount } from 'svelte';
  import Modal from '#lib/components/Modal.svelte';
  import { Button } from '#lib/theme';
  import type { ContainerInfoDto } from '#lib/bindings';
  import { containerAction, containerLogs, listContainers } from '#lib/ipc/commands';

  let { hostName, onClose }: { hostName: string; onClose: () => void } = $props();

  let loading = $state(true);
  let error = $state<string | null>(null);
  let runtime = $state<string>('none');
  let containers = $state<ContainerInfoDto[]>([]);
  let filter = $state<'all' | 'running' | 'stopped' | 'unhealthy'>('all');
  let query = $state('');
  let busyId = $state<string | null>(null);
  let feedback = $state<string | null>(null);
  let confirmAction = $state<{ container: ContainerInfoDto; action: 'stop' | 'restart' } | null>(null);

  let logsTarget = $state<ContainerInfoDto | null>(null);
  let logsText = $state('');
  let logsLoading = $state(false);
  let logsQuery = $state('');

  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return containers.filter((c) => {
      if (filter === 'running' && c.state !== 'running') return false;
      if (filter === 'stopped' && c.state === 'running') return false;
      if (filter === 'unhealthy' && !c.status.toLowerCase().includes('unhealthy')) return false;
      if (!q) return true;
      return (
        c.name.toLowerCase().includes(q) ||
        c.image.toLowerCase().includes(q) ||
        c.id.toLowerCase().includes(q)
      );
    });
  });

  const filteredLogs = $derived.by(() => {
    const q = logsQuery.trim().toLowerCase();
    if (!q) return logsText;
    return logsText
      .split('\n')
      .filter((line) => line.toLowerCase().includes(q))
      .join('\n');
  });

  async function refresh(): Promise<void> {
    loading = true;
    error = null;
    try {
      const res = await listContainers(hostName);
      runtime = res.runtime;
      containers = res.containers;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  async function runAction(container: ContainerInfoDto, action: 'start' | 'stop' | 'restart'): Promise<void> {
    confirmAction = null;
    busyId = container.id;
    feedback = null;
    error = null;
    try {
      await containerAction(hostName, runtime, container.id, action);
      feedback = `${action} succeeded for ${container.name}`;
      await refresh();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busyId = null;
    }
  }

  async function openLogs(container: ContainerInfoDto): Promise<void> {
    logsTarget = container;
    logsLoading = true;
    logsText = '';
    try {
      logsText = await containerLogs(hostName, runtime, container.id, 200);
    } catch (e) {
      logsText = `Failed to load logs: ${e instanceof Error ? e.message : String(e)}`;
    } finally {
      logsLoading = false;
    }
  }

  onMount(() => {
    void refresh();
  });
</script>

<Modal label="Containers on {hostName}" {onClose}>
  <div class="w-full max-w-2xl space-y-4 px-5 py-4">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-default pb-3">
      <div>
        <h2 class="text-sm font-semibold text-fg">Containers — {hostName}</h2>
        <p class="text-xs text-muted">
          {#if loading}
            Probing Docker / Podman…
          {:else if runtime === 'none'}
            No container runtime detected
          {:else}
            Runtime: <span class="font-mono uppercase text-fg">{runtime}</span> ({containers.length} total)
          {/if}
        </p>
      </div>
      <div class="flex items-center gap-2">
        <Button variant="ghost" onclick={() => void refresh()} disabled={loading}>Refresh</Button>
        <Button variant="primary" onclick={onClose}>Done</Button>
      </div>
    </div>

    {#if error}
      <div role="alert" class="rounded-lg border border-status-crit/40 bg-status-crit/10 px-3 py-2 text-xs text-status-crit">
        {error}
      </div>
    {/if}
    {#if feedback}
      <div role="status" class="rounded-lg border border-status-ok/40 bg-status-ok/10 px-3 py-2 text-xs text-status-ok">
        {feedback}
      </div>
    {/if}

    {#if !loading && runtime === 'none'}
      <div class="rounded-lg bg-surface-inset p-4 text-center text-xs text-muted">
        Neither <span class="font-mono">docker</span> nor <span class="font-mono">podman</span> was found on {hostName}.
      </div>
    {:else if !loading}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-1">
          {#each ['all', 'running', 'stopped', 'unhealthy'] as const as f (f)}
            <button
              type="button"
              class="rounded-full px-2.5 py-0.5 text-xs capitalize transition {filter === f
                ? 'bg-accent text-accent-fg'
                : 'bg-surface-inset text-muted hover:text-fg'}"
              onclick={() => (filter = f)}
            >
              {f}
            </button>
          {/each}
        </div>
        <input
          bind:value={query}
          placeholder="Filter containers…"
          class="w-48 rounded-lg bg-surface-inset px-2.5 py-1 text-xs text-fg outline-none placeholder:text-faint"
        />
      </div>

      {#if confirmAction}
        {@const c = confirmAction.container}
        {@const act = confirmAction.action}
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-status-warn/40 bg-status-warn/10 px-3 py-2 text-xs">
          <span class="text-fg">
            Confirm <strong class="uppercase">{act}</strong> container <span class="font-mono">{c.name}</span>?
          </span>
          <div class="flex gap-1.5">
            <Button variant="ghost" onclick={() => (confirmAction = null)}>Cancel</Button>
            <Button variant="primary" onclick={() => void runAction(c, act)}>Confirm {act}</Button>
          </div>
        </div>
      {/if}

      {#if filtered.length === 0}
        <p class="rounded-lg bg-surface-inset px-3 py-4 text-center text-xs text-muted">
          No containers match this filter.
        </p>
      {:else}
        <ul class="max-h-64 space-y-1.5 overflow-y-auto">
          {#each filtered as c (c.id)}
            <li class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-default bg-surface-raised/60 px-3 py-2 text-xs">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  <span
                    class="h-2 w-2 shrink-0 rounded-full"
                    class:bg-status-ok={c.state === 'running'}
                    class:bg-status-crit={c.status.toLowerCase().includes('unhealthy')}
                    class:bg-status-off={c.state !== 'running'}
                  ></span>
                  <span class="truncate font-semibold text-fg">{c.name}</span>
                  <span class="truncate font-mono text-[11px] text-muted">{c.image}</span>
                </div>
                <div class="mt-0.5 truncate text-[11px] text-faint">
                  {c.status}{#if c.ports} · {c.ports}{/if}
                </div>
              </div>
              <div class="flex shrink-0 items-center gap-1">
                {#if c.state !== 'running'}
                  <button
                    type="button"
                    disabled={busyId === c.id}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-accent hover:text-accent-fg disabled:opacity-40"
                    onclick={() => void runAction(c, 'start')}
                  >
                    Start
                  </button>
                {:else}
                  <button
                    type="button"
                    disabled={busyId === c.id}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-status-warn hover:text-surface disabled:opacity-40"
                    onclick={() => (confirmAction = { container: c, action: 'stop' })}
                  >
                    Stop
                  </button>
                  <button
                    type="button"
                    disabled={busyId === c.id}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-accent hover:text-accent-fg disabled:opacity-40"
                    onclick={() => (confirmAction = { container: c, action: 'restart' })}
                  >
                    Restart
                  </button>
                {/if}
                <button
                  type="button"
                  class="rounded border border-default px-2 py-1 text-[11px] text-muted hover:text-fg"
                  onclick={() => void openLogs(c)}
                >
                  Logs
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}

      {#if logsTarget}
        <div class="space-y-2 rounded-lg border border-default bg-surface-inset p-3">
          <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
            <span class="font-medium text-fg">Logs — {logsTarget.name} (last 200 lines)</span>
            <div class="flex items-center gap-1.5">
              <input
                bind:value={logsQuery}
                placeholder="Search logs…"
                class="w-36 rounded bg-surface px-2 py-0.5 text-xs text-fg outline-none placeholder:text-faint"
              />
              <button
                type="button"
                class="rounded bg-surface px-2 py-0.5 text-[11px] text-muted hover:text-fg"
                onclick={() => logsTarget && void openLogs(logsTarget)}
              >
                Refresh
              </button>
              <button
                type="button"
                class="rounded bg-surface px-2 py-0.5 text-[11px] text-muted hover:text-fg"
                onclick={() => (logsTarget = null)}
              >
                Close
              </button>
            </div>
          </div>
          <pre class="max-h-48 overflow-auto whitespace-pre-wrap break-all rounded bg-surface p-2 font-mono text-[11px] text-fg">{logsLoading ? 'Loading logs…' : filteredLogs || '(no log output)'}</pre>
        </div>
      {/if}
    {/if}
  </div>
</Modal>
