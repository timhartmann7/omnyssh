<script lang="ts">
  // Add/edit host form (tech-gui.md §4.1). Always writes a manual entry: editing an
  // SSH-config import adopts it, leaving ~/.ssh/config untouched. Validation mirrors the TUI via
  // `formToInput`; on submit the parent persists + reloads, and a rejected save
  // surfaces inline without closing. Semantic tokens only.
  import { onMount, tick } from 'svelte';
  import type { HostInputDto } from '#lib/bindings';
  import { Button, Icon } from '#lib/theme';
  import Modal from '#lib/components/Modal.svelte';
  import Select from '#lib/components/Select.svelte';
  import { isWindows } from '#lib/platform';
  import { maskAddress, maskHostname, maskText, streamerMode } from '#lib/stores/streamer';
  import { bracketed, emptyForwardRow, formToInput, type HostFormFields } from './hostForm';

  let {
    mode,
    initial,
    previousName,
    imported = false,
    hasKey = false,
    onSubmit,
    onCancel
  }: {
    mode: 'add' | 'edit';
    initial: HostFormFields;
    previousName?: string;
    /** Editing an `~/.ssh/config` import, so the save is an adoption — say so. */
    imported?: boolean;
    /** Whether an SSH identity file is already configured backend-side (upstream issue 167). */
    hasKey?: boolean;
    onSubmit: (input: HostInputDto, previousName: string | undefined) => Promise<void>;
    onCancel: () => void;
  } = $props();

  // Seeded once from `initial`; the editor is remounted per open, so the prop never
  // changes under a live instance.
  // svelte-ignore state_referenced_locally
  let fields = $state<HostFormFields>({ ...initial });
  let error = $state<string | null>(null);
  let saving = $state(false);
  let nameEl = $state<HTMLInputElement>();
  let hostnameEl = $state<HTMLInputElement>();
  let userEl = $state<HTMLInputElement>();
  let localEls = $state<HTMLInputElement[]>([]);

  // In streamer mode an address present when the form opened shows its disguise,
  // read-only, until Reveal; a reveal lasts while this form is open (it is remounted per
  // open) and streamer mode stays on. What the user adds or types is theirs and stays
  // editable, so a field never turns read-only under their cursor, even when the mode is
  // switched on mid-edit. A field the disguise leaves as is (a bare port, localhost) is
  // not held, so editing it never takes a Reveal.
  let revealed = $state(false);
  const hide = $derived($streamerMode && !revealed);
  $effect(() => {
    if (!$streamerMode) revealed = false;
  });
  // svelte-ignore state_referenced_locally
  let heldHostname = $state(maskHostname(initial.hostname) !== initial.hostname);
  // Parallel to `fields.forwards`.
  // svelte-ignore state_referenced_locally
  let heldRows = $state(
    initial.forwards.map((r) => ({
      local: maskListen(r.local) !== r.local,
      remote: maskAddress(r.remoteHost) !== r.remoteHost
    }))
  );
  const hostnameMasked = $derived(hide && heldHostname);
  const firstHeldRow = $derived(heldRows.findIndex((r) => r.local || r.remote));

  async function reveal(target: () => HTMLInputElement | undefined): Promise<void> {
    revealed = true;
    await tick();
    target()?.focus();
  }

  /** `[address:]port` with the address disguised, as the card shows a forward. */
  function maskListen(raw: string): string {
    const i = raw.lastIndexOf(':');
    if (i < 0) return raw;
    return `${bracketed(maskAddress(raw.slice(0, i).replace(/^\[(.*)\]$/, '$1')))}${raw.slice(i)}`;
  }

  // On edit of a manual host the name is editable: submitting carries `renameFrom`, and
  // the backend moves the record plus its vault entry under the new name server-side, so
  // secrets and backend-only fields survive (§3.4, issue #55) — no delete + re-add. An
  // SSH-config import stays fixed. Focus the first editable field accordingly.
  onMount(() => (mode === 'add' ? nameEl : hostnameMasked ? userEl : hostnameEl)?.focus());

  async function save(): Promise<void> {
    const result = formToInput(fields);
    if (!result.ok) {
      error = result.error;
      return;
    }
    // Issue #55: a changed name on a manual edit is an in-place rename — the original
    // name rides along so the backend can move the vault entry with it.
    if (mode === 'edit' && !imported && previousName && result.input.name !== previousName) {
      result.input.renameFrom = previousName;
    }
    error = null;
    saving = true;
    try {
      await onSubmit(result.input, previousName);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = false;
    }
  }

  // On edit the DTO omits identity/password (§3.4), so the fields start blank and mean
  // "keep the stored value"; on add they mean "none".
  const secretHint = $derived(mode === 'edit' ? 'Leave blank to keep the current value' : undefined);

  // Issue #55: an SSH-config import keeps its `~/.ssh/config` name — ValkyrieSSH never
  // writes that file, so a rename there is not possible. Manual hosts rename in place.
  const nameImmutable = $derived(mode === 'edit' && imported);

  const label = 'block space-y-1 text-xs font-medium text-muted';
  const forwardGrid = 'grid grid-cols-[8.5rem,1fr,4.5rem,1.75rem] items-center gap-2';
  const smallBtn =
    'inline-flex items-center gap-1 rounded-full border border-default px-2 py-0.5 text-xs text-muted transition ' +
    'hover:border-strong hover:bg-accent hover:text-accent-fg ' +
    'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus';
  const field =
    'w-full rounded-lg bg-surface-inset px-3 py-2 text-sm text-fg outline-none ' +
    'focus-visible:ring-2 focus-visible:ring-focus placeholder:text-faint';
  const maskedField = 'cursor-default text-muted';
</script>

<Modal label={mode === 'add' ? 'Add host' : 'Edit host'} onClose={onCancel}>
  <form
    onsubmit={(e) => {
      e.preventDefault();
      void save();
    }}
    class="flex min-h-0 flex-col"
  >
    <header class="border-b border-default px-5 py-3.5">
      <h2 class="text-sm font-semibold">{mode === 'add' ? 'Add host' : 'Edit host'}</h2>
    </header>

    <div class="min-h-0 flex-1 space-y-3.5 overflow-y-auto px-5 py-4">
      {#if imported}
        <p class="rounded-lg bg-surface-inset px-3 py-2 text-xs text-muted">
          Imported from <span class="font-mono">~/.ssh/config</span>. Saving keeps your own copy in
          <span class="font-mono">hosts.toml</span> and ValkyrieSSH uses it from then on — your SSH config
          file is never written, and later edits to it stop showing up for this host.
        </p>
      {/if}
      <label class={label}>
        <span>Name {nameImmutable ? '(fixed)' : ''}</span>
        <input
          bind:this={nameEl}
          bind:value={fields.name}
          class="{field} {nameImmutable ? 'cursor-not-allowed text-muted' : ''}"
          placeholder="web-prod-1"
          readonly={nameImmutable}
          title={
            nameImmutable
              ? 'Imported hosts keep their ~/.ssh/config name — ValkyrieSSH never writes that file, so they cannot be renamed here.'
              : undefined
          }
        />
      </label>

      <div class="flex items-end gap-2">
        <label class="{label} min-w-0 flex-1">
          <span>Hostname / IP</span>
          <input
            bind:this={hostnameEl}
            bind:value={
              () => (hostnameMasked ? maskHostname(fields.hostname) : fields.hostname),
              (v) => {
                fields.hostname = v;
                heldHostname = false;
              }
            }
            readonly={hostnameMasked}
            class="{field} font-mono {hostnameMasked ? maskedField : ''}"
            placeholder="10.0.0.1"
          />
        </label>
        {#if hostnameMasked}
          <button type="button" class="{smallBtn} mb-1.5 shrink-0" onclick={() => reveal(() => hostnameEl)}>
            Reveal
          </button>
        {/if}
      </div>

      <div class="grid grid-cols-[1fr,7rem] gap-3">
        <label class={label}>
          <span>User</span>
          <input bind:this={userEl} bind:value={fields.user} class={field} placeholder="root" />
        </label>
        <label class={label}>
          <span>Port</span>
          <input bind:value={fields.port} inputmode="numeric" class={field} placeholder="22" />
        </label>
      </div>

      <div class="space-y-1">
        <label class={label}>
          <span class="flex items-center justify-between gap-2">
            <span>Identity file</span>
            {#if hasKey}
              <span class="rounded bg-status-ok/15 px-1.5 py-0.5 text-[10px] font-medium text-status-ok">
                Key configured
              </span>
            {/if}
          </span>
          <input
            bind:value={fields.identityFile}
            class="{field} font-mono"
            placeholder={hasKey ? 'Configured key kept if left blank' : secretHint ?? '~/.ssh/id_ed25519'}
          />
        </label>
        {#if hasKey && !fields.identityFile.trim()}
          <p class="text-xs text-faint">
            This host already has a private key configured (path kept backend-side for security). Enter a new path above only if you want to replace it.
          </p>
        {/if}
        <label class={label}>
          <span>Certificate file</span>
          <input
            bind:value={fields.certificateFile}
            class="{field} font-mono"
            placeholder="auto-discovered next to the key (~/.ssh/id_ed25519-cert.pub)"
          />
        </label>
        <p class="text-xs text-faint">
          OpenSSH certificate for this key (omnyssh issue 148). Left blank, the matching
          &lt;identity&gt;-cert.pub beside the key is used automatically.
        </p>
      </div>

      <label class={label}>
        <span>Password</span>
        <input
          type="password"
          bind:value={fields.password}
          class={field}
          placeholder={secretHint ?? 'Login password, not the key passphrase'}
          autocomplete="off"
        />
      </label>

      <div class="space-y-1">
        <label class={label}>
          <span>Tags</span>
          <input
            bind:value={fields.tags}
            class={field}
            placeholder="prod, web"
            aria-describedby="host-tags-hint"
          />
        </label>
        <p id="host-tags-hint" class="text-xs text-faint">The first tag groups the host on the dashboard.</p>
      </div>

      <label class={label}>
        <span>Notes</span>
        <textarea bind:value={fields.notes} rows="2" class="{field} resize-y" placeholder="Optional"></textarea>
      </label>

      <div class="grid grid-cols-2 gap-3">
        <label class={label}>
          <span>Monitoring</span>
          <Select bind:value={fields.monitoring} class={field}>
            <option value="ssh">SSH metrics</option>
            <option value="tcpPort">TCP port check</option>
          </Select>
        </label>
        {#if fields.monitoring === 'tcpPort'}
          <label class={label}>
            <span>Probe port</span>
            <input
              bind:value={fields.monitorPort}
              inputmode="numeric"
              class={field}
              placeholder={fields.port || '22'}
            />
          </label>
        {/if}
      </div>
      {#if fields.monitoring === 'tcpPort'}
        <p class="text-xs text-faint">Checks the port only — no login, and no metrics on the card.</p>
      {/if}

      <!-- Environment & safety policy (issue 16) -->
      <div class="grid grid-cols-2 gap-3 border-t border-default pt-3.5">
        <label class={label}>
          <span>Environment</span>
          <Select bind:value={fields.environment} class={field}>
            <option value="standard">Standard</option>
            <option value="development">Development</option>
            <option value="staging">Staging</option>
            <option value="production">Production</option>
          </Select>
        </label>
        <div class="flex flex-col justify-end pb-1">
          <div class="flex items-center justify-between gap-2">
            <span class="text-xs font-medium text-muted">Read-only policy</span>
            <button
              type="button"
              role="switch"
              aria-checked={fields.readOnly}
              aria-label="Read-only policy"
              onclick={() => (fields.readOnly = !fields.readOnly)}
              class="relative h-6 w-11 shrink-0 rounded-full transition focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus {fields.readOnly
                ? 'bg-status-warn'
                : 'bg-surface-inset'}"
            >
              <span
                class="absolute top-0.5 h-5 w-5 rounded-full bg-surface shadow-soft transition-[left] {fields.readOnly
                  ? 'left-[1.375rem]'
                  : 'left-0.5'}"
              ></span>
            </button>
          </div>
          <p class="mt-1 text-[11px] text-faint">Blocks automated snippet runs on this host.</p>
        </div>
      </div>

      <div class="space-y-1 border-t border-default pt-3.5">
        <label class={label}>
          <span>Default tmux session</span>
          <input
            bind:value={fields.defaultTmuxSession}
            class={field}
            placeholder="Optional, e.g. main"
            aria-describedby="host-tmux-hint"
          />
        </label>
        <p id="host-tmux-hint" class="text-xs text-faint">
          Automatically attaches or creates this <span class="font-mono">tmux</span> session when opening a terminal, so running work survives app restarts.
        </p>
      </div>

      <label class={label}>
        <span>Remote command</span>
        <input
          bind:value={fields.remoteCommand}
          class={field}
          placeholder="Optional, e.g. /usr/bin/htop"
          aria-describedby="host-remote-command-hint"
        />
      </label>
      <p id="host-remote-command-hint" class="text-xs text-faint">
        Open terminals by running this command directly instead of a login shell, like <span class="font-mono">ssh host 'command'</span>.
      </p>

      <div class="flex items-center justify-between gap-4 border-t border-default pt-3.5">
        <div class="min-w-0">
          <p class="text-sm text-fg">Forward SSH agent</p>
          <p class="text-xs text-faint">
            {#if isWindows}
              Not available on Windows yet.
            {:else}
              Terminals here can use your local agent's keys, like <span class="font-mono">ssh -A</span>
              — for sudo or hopping on. Anyone with root on this server can use them while a
              terminal is open.
            {/if}
          </p>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={fields.forwardAgent}
          aria-label="Forward SSH agent"
          disabled={isWindows}
          onclick={() => (fields.forwardAgent = !fields.forwardAgent)}
          class="relative h-6 w-11 shrink-0 rounded-full transition focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus disabled:opacity-50 {fields.forwardAgent
            ? 'bg-accent'
            : 'bg-surface-inset'}"
        >
          <span
            class="absolute top-0.5 h-5 w-5 rounded-full bg-surface shadow-soft transition-[left] {fields.forwardAgent
              ? 'left-[1.375rem]'
              : 'left-0.5'}"
          ></span>
        </button>
      </div>

      <div class="flex items-center justify-between gap-4 border-t border-default pt-3.5">
        <div class="min-w-0">
          <p class="text-sm text-fg">Force TTY</p>
          <p class="text-xs text-faint">
            Allocates a pseudo-terminal even when running a remote command, so full-screen programs behave as they do in an interactive shell.
          </p>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={fields.forceTty}
          aria-label="Force TTY"
          onclick={() => (fields.forceTty = !fields.forceTty)}
          class="relative h-6 w-11 shrink-0 rounded-full transition focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus disabled:opacity-50 {fields.forceTty
            ? 'bg-accent'
            : 'bg-surface-inset'}"
        >
          <span
            class="absolute top-0.5 h-5 w-5 rounded-full bg-surface shadow-soft transition-[left] {fields.forceTty
              ? 'left-[1.375rem]'
              : 'left-0.5'}"
          ></span>
        </button>
      </div>

      <!-- Port forwarding (`ssh -L`): each row listens on a local port and carries it to
           a host:port the server reaches. One tunnel per host carries every row. -->
      <div class="space-y-2 border-t border-default pt-3.5">
        <div class="flex items-center justify-between gap-3">
          <span class="text-xs font-medium text-muted">Port forwarding</span>
          <div class="flex gap-2">
            {#if hide && firstHeldRow >= 0}
              <button type="button" class={smallBtn} onclick={() => reveal(() => localEls[firstHeldRow])}>
                Reveal
              </button>
            {/if}
            <button
              type="button"
              class={smallBtn}
              onclick={() => {
                fields.forwards.push(emptyForwardRow());
                heldRows.push({ local: false, remote: false });
              }}
            >
              <Icon name="plus" size={12} />
              Add forward
            </button>
          </div>
        </div>
        {#if fields.forwards.length}
          <div class="{forwardGrid} text-[11px] text-faint">
            <span>Local port</span>
            <span>Remote host</span>
            <span>Port</span>
            <span></span>
          </div>
          {#each fields.forwards as row, i (i)}
            {@const localMasked = hide && heldRows[i].local}
            {@const remoteMasked = hide && heldRows[i].remote}
            <div class={forwardGrid}>
              <input
                bind:this={localEls[i]}
                bind:value={
                  () => (localMasked ? maskListen(row.local) : row.local),
                  (v) => {
                    row.local = v;
                    heldRows[i].local = false;
                  }
                }
                readonly={localMasked}
                class="{field} font-mono {localMasked ? maskedField : ''}"
                placeholder="9443"
                aria-label="Forward {i + 1} local port"
              />
              <input
                bind:value={
                  () => (remoteMasked ? maskAddress(row.remoteHost) : row.remoteHost),
                  (v) => {
                    row.remoteHost = v;
                    heldRows[i].remote = false;
                  }
                }
                readonly={remoteMasked}
                class="{field} font-mono {remoteMasked ? maskedField : ''}"
                placeholder="localhost"
                aria-label="Forward {i + 1} remote host"
              />
              <input
                bind:value={row.remotePort}
                inputmode="numeric"
                class="{field} font-mono"
                placeholder="9443"
                aria-label="Forward {i + 1} remote port"
              />
              <button
                type="button"
                class="grid h-7 w-7 place-items-center rounded-lg text-muted transition hover:bg-surface-inset hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus"
                title="Remove forward {i + 1}"
                aria-label="Remove forward {i + 1}"
                onclick={() => {
                  fields.forwards.splice(i, 1);
                  heldRows.splice(i, 1);
                }}
              >
                <Icon name="close" size={13} />
              </button>
            </div>
          {/each}
          <p class="text-xs text-faint">
            The local port listens on this machine only — write <span class="font-mono">0.0.0.0:8080</span>
            to share it on your network. The remote host is resolved by the server, so
            <span class="font-mono">localhost</span> is the server itself.
          </p>
          <div class="flex items-center justify-between gap-4 pt-1">
            <span class="text-sm text-fg">Start tunnel when ValkyrieSSH opens</span>
            <button
              type="button"
              role="switch"
              aria-checked={fields.tunnelAutostart}
              aria-label="Start tunnel when ValkyrieSSH opens"
              onclick={() => (fields.tunnelAutostart = !fields.tunnelAutostart)}
              class="relative h-6 w-11 shrink-0 rounded-full transition focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus {fields.tunnelAutostart
                ? 'bg-accent'
                : 'bg-surface-inset'}"
            >
              <span
                class="absolute top-0.5 h-5 w-5 rounded-full bg-surface shadow-soft transition-[left] {fields.tunnelAutostart
                  ? 'left-[1.375rem]'
                  : 'left-0.5'}"
              ></span>
            </button>
          </div>
        {:else}
          <p class="text-xs text-faint">
            Reach a service on this server — a database, a web UI — at a port on this machine,
            like <span class="font-mono">ssh -L</span>.
          </p>
        {/if}
      </div>

      {#if error}
        <p class="text-xs text-status-crit">{$maskText(error)}</p>
      {/if}
    </div>

    <footer class="flex justify-end gap-2 border-t border-default px-5 py-3">
      <Button variant="ghost" onclick={onCancel}>Cancel</Button>
      <Button variant="primary" type="submit" disabled={saving}>
        {mode === 'add' ? 'Add host' : 'Save'}
      </Button>
    </footer>
  </form>
</Modal>
