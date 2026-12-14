<script lang="ts">
  // systemd service controls & bounded journal viewer modal (issue 10).
  import { onMount } from 'svelte';
  import Modal from '#lib/components/Modal.svelte';
  import { Button } from '#lib/theme';
  import type { SystemdUnitDto } from '#lib/bindings';
  import {
    fetchSystemdJournal,
    listSystemdUnits,
    systemdUnitAction
  } from '#lib/ipc/commands';

  let { hostName, onClose }: { hostName: string; onClose: () => void } = $props();

  let loading = $state(true);
  let available = $state(false);
  let units = $state<SystemdUnitDto[]>([]);
  let error = $state<string | null>(null);
  let feedback = $state<string | null>(null);
  let query = $state('');
  let failedOnly = $state(false);
  let busyUnit = $state<string | null>(null);
  let confirmAction = $state<{
    unit: SystemdUnitDto;
    action: 'stop' | 'restart' | 'disable';
  } | null>(null);

  let journalUnit = $state<SystemdUnitDto | null>(null);
  let journalText = $state('');
  let journalLoading = $state(false);
  let journalPriority = $state<string>('');
  let journalQuery = $state('');

  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return units.filter((u) => {
      if (failedOnly && u.activeState !== 'failed') return false;
      if (!q) return true;
      return u.name.toLowerCase().includes(q) || u.description.toLowerCase().includes(q);
    });
  });

  const filteredJournal = $derived.by(() => {
    const q = journalQuery.trim().toLowerCase();
    if (!q) return journalText;
    return journalText
      .split('\n')
      .filter((line) => line.toLowerCase().includes(q))
      .join('\n');
  });

  async function refresh(): Promise<void> {
    loading = true;
    error = null;
    try {
      const res = await listSystemdUnits(hostName);
      available = res.available;
      units = res.units;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  async function runAction(
    unit: SystemdUnitDto,
    action: 'start' | 'stop' | 'restart' | 'enable' | 'disable'
  ): Promise<void> {
    confirmAction = null;
    busyUnit = unit.name;
    feedback = null;
    error = null;
    try {
      await systemdUnitAction(hostName, unit.name, action);
      feedback = `${action} succeeded for ${unit.name}`;
      await refresh();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busyUnit = null;
    }
  }

  async function openJournal(unit: SystemdUnitDto): Promise<void> {
    journalUnit = unit;
    journalLoading = true;
    journalText = '';
    try {
      journalText = await fetchSystemdJournal(
        hostName,
        unit.name,
        200,
        journalPriority || null
      );
    } catch (e) {
      journalText = `Failed to load journal: ${e instanceof Error ? e.message : String(e)}`;
    } finally {
      journalLoading = false;
    }
  }

  onMount(() => {
    void refresh();
  });
</script>

<Modal label="systemd services on {hostName}" {onClose}>
  <div class="w-full max-w-2xl space-y-4 px-5 py-4">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-default pb-3">
      <div>
        <h2 class="text-sm font-semibold text-fg">systemd Services — {hostName}</h2>
        <p class="text-xs text-muted">
          {#if loading}
            Querying systemd…
          {:else if !available}
            systemd is not running on this host
          {:else}
            {units.length} service units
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

    {#if !loading && !available}
      <div class="rounded-lg bg-surface-inset p-4 text-center text-xs text-muted">
        This host does not appear to run <span class="font-mono">systemd</span> (missing <span class="font-mono">/run/systemd/system</span> or <span class="font-mono">systemctl</span>).
      </div>
    {:else if !loading}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <label class="flex cursor-pointer items-center gap-2 text-xs text-fg">
          <input type="checkbox" bind:checked={failedOnly} />
          <span>Failed services only</span>
        </label>
        <input
          bind:value={query}
          placeholder="Search services…"
          class="w-56 rounded-lg bg-surface-inset px-2.5 py-1 text-xs text-fg outline-none placeholder:text-faint"
        />
      </div>

      {#if confirmAction}
        {@const u = confirmAction.unit}
        {@const act = confirmAction.action}
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-status-warn/40 bg-status-warn/10 px-3 py-2 text-xs">
          <span class="text-fg">
            Confirm <strong class="uppercase">{act}</strong> unit <span class="font-mono">{u.name}</span>?
          </span>
          <div class="flex gap-1.5">
            <Button variant="ghost" onclick={() => (confirmAction = null)}>Cancel</Button>
            <Button variant="primary" onclick={() => void runAction(u, act)}>Confirm {act}</Button>
          </div>
        </div>
      {/if}

      {#if filtered.length === 0}
        <p class="rounded-lg bg-surface-inset px-3 py-4 text-center text-xs text-muted">
          No systemd services match this filter.
        </p>
      {:else}
        <ul class="max-h-64 space-y-1.5 overflow-y-auto">
          {#each filtered as u (u.name)}
            <li class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-default bg-surface-raised/60 px-3 py-2 text-xs">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  <span
                    class="h-2 w-2 shrink-0 rounded-full"
                    class:bg-status-ok={u.activeState === 'active'}
                    class:bg-status-crit={u.activeState === 'failed'}
                    class:bg-status-off={u.activeState !== 'active' && u.activeState !== 'failed'}
                  ></span>
                  <span class="truncate font-mono font-semibold text-fg">{u.name}</span>
                  <span class="shrink-0 rounded bg-surface-inset px-1.5 py-0.5 text-[10px] text-muted">
                    {u.activeState}/{u.subState}
                  </span>
                </div>
                {#if u.description}
                  <div class="mt-0.5 truncate text-[11px] text-faint">{u.description}</div>
                {/if}
              </div>
              <div class="flex shrink-0 items-center gap-1">
                {#if u.activeState !== 'active'}
                  <button
                    type="button"
                    disabled={busyUnit === u.name}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-accent hover:text-accent-fg disabled:opacity-40"
                    onclick={() => void runAction(u, 'start')}
                  >
                    Start
                  </button>
                {:else}
                  <button
                    type="button"
                    disabled={busyUnit === u.name}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-status-warn hover:text-surface disabled:opacity-40"
                    onclick={() => (confirmAction = { unit: u, action: 'stop' })}
                  >
                    Stop
                  </button>
                  <button
                    type="button"
                    disabled={busyUnit === u.name}
                    class="rounded bg-surface-inset px-2 py-1 text-[11px] text-fg hover:bg-accent hover:text-accent-fg disabled:opacity-40"
                    onclick={() => (confirmAction = { unit: u, action: 'restart' })}
                  >
                    Restart
                  </button>
                {/if}
                <button
                  type="button"
                  class="rounded border border-default px-2 py-1 text-[11px] text-muted hover:text-fg"
                  onclick={() => void openJournal(u)}
                >
                  Journal
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}

      {#if journalUnit}
        <div class="space-y-2 rounded-lg border border-default bg-surface-inset p-3">
          <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
            <span class="font-medium text-fg">Journal — {journalUnit.name} (last 200 lines)</span>
            <div class="flex flex-wrap items-center gap-1.5">
              <div class="flex items-center gap-1">
                {#each [['', 'All'], ['err', 'Err+'], ['warning', 'Warn+']] as const as [val, lbl] (val)}
                  <button
                    type="button"
                    class="rounded px-1.5 py-0.5 text-[10px] {journalPriority === val
                      ? 'bg-accent text-accent-fg'
                      : 'bg-surface text-muted hover:text-fg'}"
                    onclick={() => {
                      journalPriority = val;
                      if (journalUnit) void openJournal(journalUnit);
                    }}
                  >
                    {lbl}
                  </button>
                {/each}
              </div>
              <input
                bind:value={journalQuery}
                placeholder="Search journal…"
                class="w-32 rounded bg-surface px-2 py-0.5 text-xs text-fg outline-none placeholder:text-faint"
              />
              <button
                type="button"
                class="rounded bg-surface px-2 py-0.5 text-[11px] text-muted hover:text-fg"
                onclick={() => journalUnit && void openJournal(journalUnit)}
              >
                Refresh
              </button>
              <button
                type="button"
                class="rounded bg-surface px-2 py-0.5 text-[11px] text-muted hover:text-fg"
                onclick={() => (journalUnit = null)}
              >
                Close
              </button>
            </div>
          </div>
          <pre class="max-h-48 overflow-auto whitespace-pre-wrap break-all rounded bg-surface p-2 font-mono text-[11px] text-fg">{journalLoading ? 'Loading journal…' : filteredJournal || '(no journal entries)'}</pre>
        </div>
      {/if}
    {/if}
  </div>
</Modal>
