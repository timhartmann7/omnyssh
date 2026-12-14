<script lang="ts">
  // Previewable one-way SFTP directory comparison and sync modal (issue 11).
  // Default mode NEVER deletes target-only files and requires explicit confirmation
  // before overwriting any changed files.
  import Modal from '#lib/components/Modal.svelte';
  import { Button } from '#lib/theme';
  import type { FileEntryDto, SyncPlanDto } from '#lib/bindings';
  import { sftpPlanSync } from '#lib/ipc/commands';

  let {
    localPath,
    remotePath,
    localEntries,
    remoteEntries,
    onExecuteSync,
    onClose
  }: {
    localPath: string;
    remotePath: string;
    localEntries: FileEntryDto[];
    remoteEntries: FileEntryDto[];
    onExecuteSync: (direction: 'localToRemote' | 'remoteToLocal', relativePaths: string[]) => void;
    onClose: () => void;
  } = $props();

  let direction = $state<'localToRemote' | 'remoteToLocal'>('localToRemote');
  let plan = $state<SyncPlanDto | null>(null);
  let error = $state<string | null>(null);
  let overwriteConfirmed = $state(false);
  let includeChanged = $state(true);

  async function recompute(): Promise<void> {
    error = null;
    overwriteConfirmed = false;
    try {
      const localFiles = localEntries
        .filter((e) => !e.isDir && e.name !== '..')
        .map((e) => ({ relativePath: e.name, size: e.size, mtime: e.modified ?? null }));
      const remoteFiles = remoteEntries
        .filter((e) => !e.isDir && e.name !== '..')
        .map((e) => ({ relativePath: e.name, size: e.size, mtime: e.modified ?? null }));
      plan = await sftpPlanSync(direction, localPath, remotePath, localFiles, remoteFiles);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    void direction;
    void recompute();
  });

  const toTransfer = $derived.by(() => {
    if (!plan) return [];
    return plan.entries
      .filter((e) => e.kind === 'new' || (includeChanged && e.kind === 'changed'))
      .map((e) => e.relativePath);
  });

  const needsOverwriteConfirm = $derived(
    (plan?.changedCount ?? 0) > 0 && includeChanged
  );

  const canRun = $derived(
    toTransfer.length > 0 && (!needsOverwriteConfirm || overwriteConfirmed)
  );
</script>

<Modal label="Compare and sync directories" {onClose}>
  <div class="w-full max-w-xl space-y-4 px-5 py-4">
    <div class="flex flex-wrap items-center justify-between gap-2 border-b border-default pb-3">
      <div>
        <h2 class="text-sm font-semibold text-fg">Directory Compare &amp; One-Way Sync</h2>
        <p class="text-xs text-muted">Dry-run diff preview. Target-only files are never deleted.</p>
      </div>
      <div class="flex items-center gap-1">
        <button
          type="button"
          class="rounded px-2.5 py-1 text-xs font-medium transition {direction === 'localToRemote'
            ? 'bg-accent text-accent-fg'
            : 'bg-surface-inset text-muted hover:text-fg'}"
          onclick={() => (direction = 'localToRemote')}
        >
          Local → Remote
        </button>
        <button
          type="button"
          class="rounded px-2.5 py-1 text-xs font-medium transition {direction === 'remoteToLocal'
            ? 'bg-accent text-accent-fg'
            : 'bg-surface-inset text-muted hover:text-fg'}"
          onclick={() => (direction = 'remoteToLocal')}
        >
          Remote → Local
        </button>
      </div>
    </div>

    <div class="grid grid-cols-2 gap-2 rounded-lg bg-surface-inset p-2.5 text-[11px]">
      <div class="min-w-0">
        <div class="uppercase text-faint">Local</div>
        <div class="truncate font-mono text-fg" title={localPath}>{localPath}</div>
      </div>
      <div class="min-w-0">
        <div class="uppercase text-faint">Remote</div>
        <div class="truncate font-mono text-fg" title={remotePath}>{remotePath}</div>
      </div>
    </div>

    {#if error}
      <div role="alert" class="rounded-lg border border-status-crit/40 bg-status-crit/10 px-3 py-2 text-xs text-status-crit">
        {error}
      </div>
    {:else if plan}
      <div class="grid grid-cols-4 gap-2 text-center text-xs">
        <div class="rounded bg-surface-inset px-2 py-1.5">
          <div class="text-[10px] uppercase text-faint">New</div>
          <div class="font-mono font-semibold text-status-ok">{plan.newCount}</div>
        </div>
        <div class="rounded bg-surface-inset px-2 py-1.5">
          <div class="text-[10px] uppercase text-faint">Changed</div>
          <div class="font-mono font-semibold text-status-warn">{plan.changedCount}</div>
        </div>
        <div class="rounded bg-surface-inset px-2 py-1.5">
          <div class="text-[10px] uppercase text-faint">Unchanged</div>
          <div class="font-mono font-semibold text-muted">{plan.unchangedCount}</div>
        </div>
        <div class="rounded bg-surface-inset px-2 py-1.5">
          <div class="text-[10px] uppercase text-faint">Target only</div>
          <div class="font-mono font-semibold text-faint">{plan.targetOnlyCount}</div>
        </div>
      </div>

      {#if plan.entries.length === 0}
        <p class="rounded-lg bg-surface-inset px-3 py-4 text-center text-xs text-muted">
          No files to compare in the current directories.
        </p>
      {:else}
        <ul class="max-h-56 space-y-1 overflow-y-auto rounded-lg bg-surface-inset p-2 text-xs">
          {#each plan.entries as entry (entry.relativePath)}
            <li class="flex items-center justify-between gap-2 rounded bg-surface px-2.5 py-1.5">
              <span class="truncate font-mono text-fg">{entry.relativePath}</span>
              <span
                class="shrink-0 rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase {entry.kind === 'new'
                  ? 'bg-status-ok/15 text-status-ok'
                  : entry.kind === 'changed'
                    ? 'bg-status-warn/15 text-status-warn'
                    : entry.kind === 'unchanged'
                      ? 'bg-surface-inset text-muted'
                      : 'bg-surface-inset text-faint'}"
              >
                {entry.kind === 'targetOnly' ? 'kept on target' : entry.kind}
              </span>
            </li>
          {/each}
        </ul>
      {/if}

      {#if plan.changedCount > 0}
        <div class="space-y-2 rounded-lg border border-status-warn/40 bg-status-warn/10 px-3 py-2.5 text-xs">
          <label class="flex cursor-pointer items-center gap-2 text-fg">
            <input type="checkbox" bind:checked={includeChanged} />
            <span>Include {plan.changedCount} changed file{plan.changedCount === 1 ? '' : 's'} (overwrite target)</span>
          </label>
          {#if includeChanged}
            <label class="flex cursor-pointer items-center gap-2 font-medium text-status-warn">
              <input type="checkbox" bind:checked={overwriteConfirmed} />
              <span>I confirm overwriting {plan.changedCount} existing file{plan.changedCount === 1 ? '' : 's'} on the target.</span>
            </label>
          {/if}
        </div>
      {/if}
    {/if}

    <div class="flex justify-end gap-2">
      <Button variant="ghost" onclick={onClose}>Cancel</Button>
      <Button
        variant="primary"
        disabled={!canRun}
        onclick={() => {
          onExecuteSync(direction, toTransfer);
          onClose();
        }}
      >
        Sync {toTransfer.length} file{toTransfer.length === 1 ? '' : 's'}
      </Button>
    </div>
  </div>
</Modal>
