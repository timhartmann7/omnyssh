<!-- Content follows the active entity (tech-gui.md §2): Dashboard, Snippets,
     Assistant, Settings, SFTP, or the Terminal Workspace (single or split-pane: side-by-side,
     stacked, 2x2). Terminal and SFTP tabs live in a persistent layer so their
     scrollback / byte stream and pane state survive switching layouts or tabs. -->
<script lang="ts">
  import { onMount } from 'svelte';
  import { listHosts } from '#lib/ipc/commands';
  import { hosts } from '#lib/stores/hosts';
  import { lastError } from '#lib/stores/notifications';
  import { activeEntity } from '#lib/stores/activeEntity';
  import { sessions } from '#lib/stores/sessions';
  import { spawnSession } from '#lib/stores/navigation';
  import {
    paneCount,
    workspaceLayout,
    type LayoutMode
  } from '#lib/stores/workspaceLayout';
  import AppShell from '#lib/components/AppShell.svelte';
  import Dashboard from '#lib/screens/Dashboard.svelte';
  import Snippets from '#lib/screens/Snippets.svelte';
  import Assistant from '#lib/screens/Assistant.svelte';
  import Settings from '#lib/screens/Settings.svelte';
  import TerminalView from '#lib/screens/TerminalView.svelte';
  import SftpView from '#lib/screens/SftpView.svelte';

  onMount(async () => {
    try {
      hosts.set(await listHosts());
    } catch (err) {
      lastError.set(err instanceof Error ? err.message : String(err));
    }
  });

  const activeSessionId = $derived($activeEntity.kind === 'session' ? $activeEntity.id : null);
  const activeSession = $derived(
    activeSessionId !== null ? $sessions.find((s) => s.id === activeSessionId) ?? null : null
  );
  const terminalWorkspaceActive = $derived(activeSession?.kind === 'terminal');

  // Keep workspace pane assignment synced whenever a terminal session is activated from
  // the sidebar or command palette.
  $effect(() => {
    if (activeSession?.kind === 'terminal') {
      workspaceLayout.onSessionActivated(activeSession.id);
    }
  });

  const selectorActive = $derived(
    $activeEntity.kind === 'dashboard' ||
      $activeEntity.kind === 'snippets' ||
      $activeEntity.kind === 'assistant' ||
      $activeEntity.kind === 'settings'
  );

  const layoutMode = $derived($workspaceLayout.mode);
  const inSplit = $derived(terminalWorkspaceActive && layoutMode !== 'single');
  const visiblePaneCount = $derived(paneCount(layoutMode));
  const visiblePanes = $derived($workspaceLayout.panes.slice(0, visiblePaneCount));
  const splitPct = $derived(Math.round($workspaceLayout.splitRatio * 1000) / 10);
  const visibleTerminalSessions = $derived(
    visiblePanes.filter((id): id is number => id !== null).length
  );
  const unassignedTerminals = $derived(
    $sessions.filter((s) => s.kind === 'terminal' && !visiblePanes.includes(s.id))
  );

  function paneStyleFor(mode: LayoutMode, idx: number, pct: number): string {
    const gap = 3;
    if (mode === 'side-by-side') {
      return idx === 0
        ? `top: 0; bottom: 0; left: 0; width: calc(${pct}% - ${gap}px);`
        : `top: 0; bottom: 0; right: 0; width: calc(${100 - pct}% - ${gap}px);`;
    }
    if (mode === 'stacked') {
      return idx === 0
        ? `left: 0; right: 0; top: 0; height: calc(${pct}% - ${gap}px);`
        : `left: 0; right: 0; bottom: 0; height: calc(${100 - pct}% - ${gap}px);`;
    }
    if (mode === 'grid') {
      const top = idx < 2;
      const left = idx % 2 === 0;
      return `${top ? 'top: 0;' : 'bottom: 0;'} ${left ? 'left: 0;' : 'right: 0;'} width: calc(${left ? pct : 100 - pct}% - ${gap}px); height: calc(50% - ${gap}px);`;
    }
    return 'inset: 0;';
  }

  let workspaceEl: HTMLDivElement | undefined = $state();
  let draggingDivider = $state(false);

  function startDividerDrag(e: PointerEvent): void {
    if (!workspaceEl) return;
    e.preventDefault();
    draggingDivider = true;
    const axis = layoutMode === 'stacked' ? 'y' : 'x';
    const rect = workspaceEl.getBoundingClientRect();

    const onMove = (ev: PointerEvent): void => {
      if (axis === 'x' && rect.width > 0) {
        workspaceLayout.setSplitRatio((ev.clientX - rect.left) / rect.width);
      } else if (axis === 'y' && rect.height > 0) {
        workspaceLayout.setSplitRatio((ev.clientY - rect.top) / rect.height);
      }
    };
    const onUp = (): void => {
      draggingDivider = false;
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
  }

  function openHostInPane(paneIndex: number, hostName: string): void {
    workspaceLayout.focusPane(paneIndex);
    const created = spawnSession('terminal', hostName);
    workspaceLayout.assignPane(paneIndex, created.id);
    activeEntity.activateSession(created.id);
  }

  function assignExistingToPane(paneIndex: number, sessionId: number): void {
    workspaceLayout.assignPane(paneIndex, sessionId);
    activeEntity.activateSession(sessionId);
  }

  const LAYOUT_OPTIONS: { mode: LayoutMode; label: string; title: string }[] = [
    { mode: 'single', label: '1×1', title: 'Single pane' },
    { mode: 'side-by-side', label: '1×2', title: 'Side-by-side split' },
    { mode: 'stacked', label: '2×1', title: 'Stacked split' },
    { mode: 'grid', label: '2×2', title: '2×2 grid' }
  ];
</script>

<AppShell>
  <div class="relative flex h-full flex-col bg-surface">
    {#if terminalWorkspaceActive}
      <!-- Compact terminal workspace toolbar (layout switcher + broadcast toggle). -->
      <div
        class="z-20 flex shrink-0 items-center justify-between gap-2 border-b border-default bg-surface-raised/90 px-3 py-1.5 text-xs"
        style="padding-top: max(var(--titlebar-h), 0.375rem);"
      >
        <div class="flex items-center gap-1.5">
          <span class="mr-1 text-[11px] font-medium text-muted">Layout</span>
          {#each LAYOUT_OPTIONS as opt (opt.mode)}
            <button
              type="button"
              title={opt.title}
              aria-pressed={layoutMode === opt.mode}
              class="rounded px-2 py-0.5 font-mono text-[11px] transition {layoutMode === opt.mode
                ? 'bg-accent text-accent-fg'
                : 'text-muted hover:bg-surface-inset hover:text-fg'}"
              onclick={() => workspaceLayout.setMode(opt.mode, activeSessionId)}
            >
              {opt.label}
            </button>
          {/each}
        </div>

        <div class="flex items-center gap-2">
          {#if layoutMode !== 'single'}
            {#if $workspaceLayout.broadcast}
              <span
                role="status"
                class="rounded-full bg-status-warn/20 px-2.5 py-0.5 text-[11px] font-medium text-status-warn"
              >
                Broadcast ON — typing sends to all {visibleTerminalSessions} visible panes
              </span>
            {/if}
            <button
              type="button"
              disabled={visibleTerminalSessions < 2}
              aria-pressed={$workspaceLayout.broadcast}
              title="Send keystrokes to all visible split panes simultaneously (off by default)"
              class="rounded px-2.5 py-0.5 text-[11px] font-medium transition disabled:pointer-events-none disabled:opacity-40 {$workspaceLayout.broadcast
                ? 'bg-status-warn text-surface'
                : 'border border-default bg-surface text-muted hover:bg-surface-inset hover:text-fg'}"
              onclick={() => workspaceLayout.toggleBroadcast()}
            >
              {$workspaceLayout.broadcast ? 'Stop broadcast' : 'Broadcast input'}
            </button>
          {/if}
        </div>
      </div>
    {/if}

    <div
      bind:this={workspaceEl}
      class="relative min-h-0 flex-1"
      class:m-1.5={inSplit}
      class:select-none={draggingDivider}
    >
      {#each $sessions as s (s.id)}
        {#if s.kind === 'terminal'}
          {@const paneIdx = inSplit ? visiblePanes.indexOf(s.id) : -1}
          {@const isVisible =
            terminalWorkspaceActive && (inSplit ? paneIdx !== -1 : activeSessionId === s.id)}
          {@const isFocused = inSplit ? paneIdx === $workspaceLayout.focusedPane : isVisible}
          <TerminalView
            session={s}
            active={isVisible}
            focused={isFocused}
            {inSplit}
            paneStyle={inSplit && paneIdx !== -1 ? paneStyleFor(layoutMode, paneIdx, splitPct) : ''}
            broadcastActive={inSplit && $workspaceLayout.broadcast}
            onFocusPane={() => {
              if (paneIdx !== -1) {
                workspaceLayout.focusPane(paneIdx);
                activeEntity.activateSession(s.id);
              }
            }}
          />
        {:else}
          <SftpView session={s} active={activeSessionId === s.id} />
        {/if}
      {/each}

      {#if inSplit}
        <!-- Empty pane placeholders for unassigned split slots -->
        {#each visiblePanes as assignedId, idx (idx)}
          {#if assignedId === null}
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div
              class="absolute flex flex-col items-center justify-center gap-3 overflow-auto rounded-lg border border-dashed bg-surface-inset/50 p-4 text-center"
              class:border-accent={idx === $workspaceLayout.focusedPane}
              class:border-default={idx !== $workspaceLayout.focusedPane}
              style={paneStyleFor(layoutMode, idx, splitPct)}
              onmousedown={() => workspaceLayout.focusPane(idx)}
            >
              <div class="text-xs font-medium text-muted">Pane {idx + 1} — Empty</div>

              {#if unassignedTerminals.length > 0}
                <div class="flex flex-wrap items-center justify-center gap-1.5">
                  <span class="text-[11px] text-muted">Attach open tab:</span>
                  {#each unassignedTerminals as tab (tab.id)}
                    <button
                      type="button"
                      class="rounded-md border border-default bg-surface px-2 py-1 text-xs text-fg transition hover:border-accent hover:bg-surface-raised"
                      onclick={() => assignExistingToPane(idx, tab.id)}
                    >
                      {tab.hostName}
                    </button>
                  {/each}
                </div>
              {/if}

              {#if $hosts.length > 0}
                <div class="flex max-w-sm flex-wrap items-center justify-center gap-1.5">
                  <span class="w-full text-[11px] text-muted">Open host terminal:</span>
                  {#each $hosts as host (host.name)}
                    <button
                      type="button"
                      class="rounded-md bg-surface-raised px-2.5 py-1 text-xs text-fg transition hover:bg-accent hover:text-accent-fg"
                      onclick={() => openHostInPane(idx, host.name)}
                    >
                      {host.name}
                    </button>
                  {/each}
                </div>
              {:else}
                <p class="text-[11px] text-muted">Add a host on the Dashboard to open a terminal here.</p>
              {/if}
            </div>
          {/if}
        {/each}

        <!-- Resizable split divider handle -->
        {#if layoutMode === 'side-by-side' || layoutMode === 'grid'}
          <button
            type="button"
            aria-label="Resize split panes horizontally"
            title="Drag to resize panes (double-click to reset)"
            class="absolute top-0 bottom-0 z-10 w-1.5 -translate-x-1/2 cursor-col-resize rounded bg-transparent transition hover:bg-accent/50"
            style="left: {splitPct}%;"
            onpointerdown={startDividerDrag}
            ondblclick={() => workspaceLayout.setSplitRatio(0.5)}
          ></button>
        {:else if layoutMode === 'stacked'}
          <button
            type="button"
            aria-label="Resize split panes vertically"
            title="Drag to resize panes (double-click to reset)"
            class="absolute left-0 right-0 z-10 h-1.5 -translate-y-1/2 cursor-row-resize rounded bg-transparent transition hover:bg-accent/50"
            style="top: {splitPct}%;"
            onpointerdown={startDividerDrag}
            ondblclick={() => workspaceLayout.setSplitRatio(0.5)}
          ></button>
        {/if}
      {/if}
    </div>

    {#if selectorActive}
      <!-- Inset the scroll container (not the content) below the macOS title-bar strip,
           so selector content scrolls within its pane and never under the traffic lights. -->
      <div class="absolute inset-0 z-30 bg-surface pt-[var(--titlebar-h)]">
        <div class="h-full overflow-auto overscroll-contain">
          {#if $activeEntity.kind === 'dashboard'}
            <Dashboard />
          {:else if $activeEntity.kind === 'snippets'}
            <Snippets />
          {:else if $activeEntity.kind === 'assistant'}
            <Assistant />
          {:else if $activeEntity.kind === 'settings'}
            <Settings />
          {/if}
        </div>
      </div>
    {/if}
  </div>
</AppShell>
