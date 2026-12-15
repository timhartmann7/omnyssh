<script lang="ts">
  // Run dialog (tech-gui.md §2.2): collect any declared param values, pick one or
  // more hosts to run on (broadcast), then execute. Host references show their live
  // status dot via the shared server-state palette. Semantic tokens only.
  // With streaming on (issue 153) the results panel shows each host's completed
  // stdout lines as they arrive and offers a Stop button; off keeps the one-shot,
  // buffered path.
  import { get } from 'svelte/store';
  import type { SnippetDto } from '#lib/bindings';
  import { Button, StatusDot, Icon } from '#lib/theme';
  import Modal from '#lib/components/Modal.svelte';
  import { hosts, firstOfEachName } from '#lib/stores/hosts';
  import { statuses } from '#lib/stores/statuses';
  import { streamerMode, displayHostname } from '#lib/stores/streamer';
  import { hostStatusDot } from '#lib/stores/palette';
  import { declaredParams } from './snippetForm';

  let {
    snippet,
    onExecute,
    onCancel
  }: {
    snippet: SnippetDto;
    onExecute: (
      hostNames: string[],
      params: Record<string, string>,
      confirmProduction: boolean,
      stream: boolean
    ) => void;
    onCancel: () => void;
  } = $props();

  // Seeded once from `snippet`; the runner is remounted per open, so the prop never
  // changes under a live instance.
  // svelte-ignore state_referenced_locally
  const params = declaredParams(snippet);
  let values = $state<Record<string, string>>(Object.fromEntries(params.map((p) => [p, ''])));
  // A host-scoped snippet pre-selects its own host — but only if it is actually a
  // configured host, so we never seed a target the backend can't resolve (which would
  // strand the results panel on "Running…"). Broadcast still lets the user add more.
  // svelte-ignore state_referenced_locally
  let selected = $state<Set<string>>(
    new Set(
      snippet.scope === 'host' && snippet.host && get(hosts).some((h) => h.name === snippet.host)
        ? [snippet.host]
        : []
    )
  );

  // One row per name, the first: the backend runs a name on its first host, so a
  // second row would only toggle along with it.
  const choices = $derived(firstOfEachName($hosts));
  // Search bar (issue 137): case-insensitive substring match on the host name. Filtering
  // only narrows what is *shown*; selection (and every safeguard) keeps working on
  // hosts hidden by the filter, so a filtered view can never silently drop or add
  // a target from the run.
  let query = $state('');
  const visibleChoices = $derived(
    query.trim()
      ? choices.filter((h) => h.name.toLowerCase().includes(query.trim().toLowerCase()))
      : choices
  );
  const selectedHosts = $derived(choices.filter((h) => selected.has(h.name)));
  const selectedProduction = $derived(
    selectedHosts.filter((h) => h.environment === 'production').map((h) => h.name)
  );
  const selectedReadOnly = $derived(
    selectedHosts.filter((h) => h.readOnly).map((h) => h.name)
  );
  let productionConfirmed = $state(false);
  // Live streaming is the default: it strictly adds capability (live lines + stop)
  // over the buffered path, and the final result is identical either way.
  let stream = $state(true);
  $effect(() => {
    void selectedProduction.join(',');
    productionConfirmed = false;
  });

  /** Focus the first param input on open for a keyboard-first run. */
  function autofocus(node: HTMLInputElement, active: boolean): void {
    if (active) node.focus();
  }

  function toggleHost(name: string): void {
    const next = new Set(selected);
    if (next.has(name)) next.delete(name);
    else next.add(name);
    selected = next;
  }

  /** Select every *visible* host (issue 137). Read-only hosts are deliberately skipped —
   *  they block the run, so offering them in a one-click "quick select" would only
   *  hand the user a dialog that cannot be executed. Production hosts ARE included:
   *  their safeguard is the explicit confirm checkbox, which stays authoritative. */
  function selectAllVisible(): void {
    const next = new Set(selected);
    for (const h of visibleChoices) {
      if (!h.readOnly) next.add(h.name);
    }
    selected = next;
  }

  /** Deselect every host (issue 137), not just the visible ones — "clear selection" is the
   *  unambiguous escape hatch back to an empty selection. */
  function deselectAll(): void {
    selected = new Set();
  }

  const canRun = $derived(
    selected.size > 0 &&
      selectedReadOnly.length === 0 &&
      (selectedProduction.length === 0 || productionConfirmed)
  );

  function run(): void {
    if (!canRun) return;
    onExecute(
      [...selected],
      { ...values },
      selectedProduction.length > 0 && productionConfirmed,
      stream
    );
  }

  const field =
    'w-full rounded-lg bg-surface-inset px-3 py-2 text-sm text-fg outline-none ' +
    'focus-visible:ring-2 focus-visible:ring-focus placeholder:text-faint';
</script>

<Modal label="Run snippet" onClose={onCancel}>
  <header class="border-b border-default px-5 py-3.5">
    <h2 class="truncate text-sm font-semibold">Run “{snippet.name}”</h2>
    <p class="mt-0.5 truncate font-mono text-xs text-faint">{snippet.command}</p>
  </header>

  <div class="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
    {#if params.length}
      <div class="space-y-3">
        <h3 class="text-[11px] font-medium uppercase tracking-[0.18em] text-faint">Parameters</h3>
        <!-- Keyed by position: params come from snippets.toml unchanged and the core
             never dedups them, so a name key could throw each_key_duplicate. -->
        {#each params as name, i (i)}
          <label class="block space-y-1 text-xs font-medium text-muted">
            <span class="font-mono">{'{{'}{name}{'}}'}</span>
            <input use:autofocus={i === 0} bind:value={values[name]} class={field} placeholder={name} />
          </label>
        {/each}
      </div>
    {/if}

    <div class="space-y-2">
      <h3 class="text-[11px] font-medium uppercase tracking-[0.18em] text-faint">
        Run on {selected.size} of {choices.length}
      </h3>
      {#if choices.length > 3}
        <!-- Search + quick select/deselect (issue 137). Quick-select covers the visible
             (filtered) hosts minus read-only ones; Deselect clears everything. -->
        <div class="flex items-center gap-2">
          <input
            type="search"
            bind:value={query}
            aria-label="Filter hosts"
            placeholder="Filter hosts…"
            class="{field} flex-1"
          />
          <Button variant="ghost" onclick={selectAllVisible}>Select all</Button>
          <Button variant="ghost" onclick={deselectAll}>Deselect all</Button>
        </div>
      {/if}
      {#if $hosts.length === 0}
        <p class="text-sm text-muted">No hosts configured.</p>
      {:else}
        <ul class="space-y-1">
          {#each visibleChoices as host (host.name)}
            {@const checked = selected.has(host.name)}
            <li>
              <button
                type="button"
                role="checkbox"
                aria-checked={checked}
                aria-label={host.name}
                class="flex w-full items-center gap-3 rounded-lg px-3 py-2 text-left text-sm transition
                  focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus
                  {checked ? 'bg-accent text-accent-fg' : 'text-muted hover:bg-surface-inset hover:text-fg'}"
                onclick={() => toggleHost(host.name)}
              >
                <span class="grid h-4 w-4 shrink-0 place-items-center rounded border border-current">
                  {#if checked}<Icon name="check" size={11} />{/if}
                </span>
                <StatusDot status={hostStatusDot($statuses.get(host.name))} />
                <span class="min-w-0 flex-1 truncate font-medium">{host.name}</span>
                {#if host.environment === 'production'}
                  <span
                    class="shrink-0 rounded bg-status-crit/20 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-status-crit"
                  >
                    PROD
                  </span>
                {:else if host.environment === 'staging'}
                  <span
                    class="shrink-0 rounded bg-status-warn/20 px-1.5 py-0.5 text-[10px] font-semibold uppercase text-status-warn"
                  >
                    STAGING
                  </span>
                {:else if host.environment === 'development'}
                  <span
                    class="shrink-0 rounded bg-surface-inset px-1.5 py-0.5 text-[10px] font-medium uppercase text-muted"
                  >
                    DEV
                  </span>
                {/if}
                {#if host.readOnly}
                  <span
                    class="shrink-0 rounded border border-status-warn/40 px-1.5 py-0.5 text-[10px] font-medium uppercase text-status-warn"
                  >
                    READ-ONLY
                  </span>
                {/if}
                <span class="shrink-0 truncate font-mono text-xs {checked ? '' : 'text-faint'}">
                  {host.user}@{displayHostname(host.hostname, $streamerMode)}
                </span>
              </button>
            </li>
          {/each}
        </ul>
        {#if visibleChoices.length === 0}
          <p class="text-sm text-muted">No hosts match “{query.trim()}”.</p>
        {/if}
      {/if}
    </div>

    {#if selectedReadOnly.length > 0}
      <div
        role="alert"
        class="rounded-lg border border-status-warn/40 bg-status-warn/10 px-3 py-2 text-xs text-status-warn"
      >
        Read-only host(s) selected ({selectedReadOnly.join(', ')}). Deselect them to run this snippet.
      </div>
    {/if}

    {#if selectedProduction.length > 0}
      <div
        role="alert"
        class="space-y-2 rounded-lg border border-status-crit/40 bg-status-crit/10 px-3 py-2.5 text-xs"
      >
        <p class="font-semibold text-status-crit">
          Production target{selectedProduction.length === 1 ? '' : 's'} selected:
          <span class="font-mono">{selectedProduction.join(', ')}</span>
        </p>
        <label class="flex cursor-pointer items-center gap-2 text-fg">
          <input type="checkbox" bind:checked={productionConfirmed} class="accent-current" />
          <span>I confirm running “{snippet.name}” on these production host(s).</span>
        </label>
      </div>
    {/if}

    <label class="flex cursor-pointer items-center gap-2 text-xs text-muted">
      <input type="checkbox" bind:checked={stream} class="accent-current" />
      Stream output live — lines appear as they complete, and the run can be stopped.
    </label>
  </div>

  <footer class="flex justify-end gap-2 border-t border-default px-5 py-3">
    <Button variant="ghost" onclick={onCancel}>Cancel</Button>
    <Button variant="primary" onclick={run} disabled={!canRun}>
      Run on {selected.size} {selected.size === 1 ? 'host' : 'hosts'}
    </Button>
  </footer>
</Modal>
