<script lang="ts">
  // Unlock or create the encrypted credential vault guarding host passwords
  // (issue 100). The caller picks the mode from `vault_state()` at dashboard mount: an
  // existing locked vault asks to unlock; a missing one offers creation, whose cancel
  // records a decline via `vault_decline()`. On success the secret is dropped here and
  // the parent refreshes hosts through the usual reload path.
  import Modal from '#lib/components/Modal.svelte';
  import { Button, Icon } from '#lib/theme';
  import { vaultCreate, vaultDecline, vaultUnlock } from '#lib/ipc/commands';

  let {
    mode,
    onSuccess,
    onCancel
  }: {
    /** 'unlock' when a vault exists and is locked; 'create' when none exists yet. */
    mode: 'unlock' | 'create';
    /** Called once the backend accepted the master password. */
    onSuccess: () => void;
    /** Called when the dialog is dismissed without unlocking or creating. */
    onCancel: () => void;
  } = $props();

  const message = (e: unknown): string => (e instanceof Error ? e.message : String(e));

  let master = $state('');
  let confirm = $state('');
  let submitting = $state(false);
  let error = $state<string | null>(null);
  let input = $state<HTMLInputElement>();

  // A fresh, focused form per mode: switching between unlock and create must not
  // carry a half-typed secret over, and focus goes straight to the password field.
  $effect(() => {
    void mode;
    master = '';
    confirm = '';
    error = null;
    submitting = false;
    input?.focus();
  });

  async function submit(): Promise<void> {
    if (submitting) return;
    if (mode === 'create' && master !== confirm) {
      error = 'Passwords do not match.';
      return;
    }
    // Held across the await so a double-submit cannot race, and dropped the moment
    // it is sent — the backend keeps it in memory from there on.
    const secret = master;
    master = '';
    confirm = '';
    submitting = true;
    error = null;
    try {
      if (mode === 'create') await vaultCreate(secret);
      else await vaultUnlock(secret);
      onSuccess();
    } catch (e) {
      // Backend messages land inline: wrong master, too-short master, disk trouble.
      error = message(e);
      submitting = false;
    }
  }

  function cancel(): void {
    // Creation only: declining is a backend-side record ("stop asking this session").
    // Dismissing an unlock prompt changes nothing — it simply comes back next mount.
    if (mode === 'create') void vaultDecline().catch(() => {});
    onCancel();
  }

  const field =
    'w-full rounded-lg bg-surface-inset px-3 py-2 text-sm text-fg outline-none ' +
    'focus-visible:ring-2 focus-visible:ring-focus placeholder:text-faint';
</script>

<Modal
  label={mode === 'create' ? 'Create encrypted credential vault' : 'Unlock credential vault'}
  onClose={cancel}
>
  <form
    class="space-y-4 px-5 py-4"
    onsubmit={(e) => {
      e.preventDefault();
      void submit();
    }}
  >
    <div class="flex items-center gap-2.5">
      <Icon name="shield" size={16} />
      <h2 class="min-w-0 truncate text-sm font-semibold">
        {mode === 'create' ? 'Create encrypted credential vault' : 'Unlock credential vault'}
      </h2>
    </div>
    <p class="text-xs text-muted">
      {mode === 'create'
        ? 'Host passwords are stored encrypted on disk behind this master password. It must be at least 8 characters and cannot be recovered if lost.'
        : 'Enter the vault master password to unlock stored host passwords for this session.'}
    </p>
    <label class="block space-y-1 text-xs font-medium text-muted">
      <span>Master password</span>
      <input
        bind:this={input}
        type="password"
        bind:value={master}
        class={field}
        autocomplete="off"
      />
    </label>
    {#if mode === 'create'}
      <label class="block space-y-1 text-xs font-medium text-muted">
        <span>Confirm password</span>
        <input type="password" bind:value={confirm} class={field} autocomplete="off" />
      </label>
    {/if}
    {#if error}
      <p class="text-xs text-status-crit">{error}</p>
    {/if}
    <div class="flex justify-end gap-2">
      <Button variant="ghost" type="button" onclick={cancel}>Cancel</Button>
      <Button
        variant="primary"
        type="submit"
        disabled={submitting || !master || (mode === 'create' && !confirm)}
      >
        {submitting
          ? mode === 'create'
            ? 'Creating…'
            : 'Unlocking…'
          : mode === 'create'
            ? 'Create vault'
            : 'Unlock'}
      </Button>
    </div>
  </form>
</Modal>