<script lang="ts">
  // PuTTY saved-session import (issue #88): point at a registry export (`*.reg`),
  // preview the sessions it carries, then adopt them one by one or all at once.
  // Adopted sessions land in `hosts.toml` as manual hosts; the parent reloads.
  import Modal from '#lib/components/Modal.svelte';
  import { Button } from '#lib/theme';
  import type { PuttySessionDto } from '#lib/bindings';
  import { importPuttyHost, importPuttyPreview } from '#lib/ipc/commands';

  let { onClose, onImported }: { onClose: () => void; onImported: () => void } = $props();

  let path = $state('');
  let sessions = $state<PuttySessionDto[]>([]);
  // The file the preview belongs to; imports are only offered against it.
  let previewedPath = $state<string | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  const field =
    'w-full rounded-lg bg-surface-inset px-3 py-2 text-sm text-fg outline-none ' +
    'focus-visible:ring-2 focus-visible:ring-focus placeholder:text-faint';

  async function preview(): Promise<void> {
    if (!path.trim() || busy) return;
    busy = true;
    error = null;
    try {
      sessions = await importPuttyPreview(path.trim());
      previewedPath = path.trim();
      if (sessions.length === 0) {
        error = 'No importable sessions found in that file.';
      }
    } catch (e) {
      sessions = [];
      previewedPath = null;
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function importSession(name: string): Promise<void> {
    if (!previewedPath || busy) return;
    busy = true;
    error = null;
    try {
      await importPuttyHost(previewedPath, name);
      onImported();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  // Import everything the preview shows, sequentially: a failure keeps the modal
  // open with the sessions already adopted intact.
  async function importAll(): Promise<void> {
    if (!previewedPath || busy) return;
    busy = true;
    error = null;
    let importedAny = false;
    for (const session of sessions) {
      try {
        await importPuttyHost(previewedPath, session.name);
        importedAny = true;
      } catch (e) {
        error = e instanceof Error ? e.message : String(e);
        break;
      }
    }
    busy = false;
    if (importedAny) onImported();
  }
</script>

<Modal label="Import PuTTY sessions" {onClose}>
  <div class="flex w-[560px] max-w-full flex-col gap-4 p-5">
    <p class="text-sm text-muted">
      Point at a PuTTY registry export (Session → Saved Sessions → Export) to adopt its
      sessions as hosts. Nothing is written until you press Import.
    </p>

    <div class="flex items-center gap-2">
      <input
        type="text"
        class={field}
        placeholder="C:\Users\you\Documents\putty-sessions.reg"
        bind:value={path}
        aria-label="Path to the PuTTY .reg export"
        onkeydown={(e) => {
          if (e.key === 'Enter') void preview();
        }}
      />
      <Button variant="secondary" disabled={busy || !path.trim()} onclick={() => void preview()}>
        {busy && !previewedPath ? 'Preview…' : 'Preview'}
      </Button>
    </div>

    {#if sessions.length > 0}
      <ul class="flex max-h-64 flex-col gap-1 overflow-y-auto" aria-label="PuTTY sessions">
        {#each sessions as session (session.name)}
          <li class="flex items-center gap-3 rounded-lg border border-default bg-surface-inset/60 px-3 py-2">
            <div class="min-w-0 flex-1">
              <p class="truncate text-sm font-medium text-fg">{session.name}</p>
              <p class="truncate text-xs text-muted">
                {session.username ?? 'root'}@{session.hostname}:{session.port}
              </p>
            </div>
            <Button variant="ghost" disabled={busy} onclick={() => void importSession(session.name)}>
              Import
            </Button>
          </li>
        {/each}
      </ul>
      <Button variant="primary" disabled={busy} onclick={() => void importAll()}>
        Import all ({sessions.length})
      </Button>
    {:else if previewedPath !== null && !busy && error === null}
      <p class="text-sm text-muted">No sessions to import.</p>
    {/if}

    {#if error}
      <p class="text-xs text-status-crit">{error}</p>
    {/if}

    <footer class="flex justify-end">
      <Button variant="ghost" onclick={onClose}>Close</Button>
    </footer>
  </div>
</Modal>