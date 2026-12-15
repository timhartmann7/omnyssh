<script lang="ts">
  // AI assistant selector screen (#17, Phase-2b). The chat view over the foundation's
  // two commands: `ai_health` drives the status header and the disabled state, and
  // each turn goes through `ai_chat` (at most one bounded request per send — no
  // streaming, no background work anywhere in this screen). While `[ai]` is disabled
  // or has no model configured the screen stays visible but is clearly disabled:
  // the composer refuses input and a banner explains why. Nothing here re-derives
  // config state beyond what `AiHealthDto` already reports.
  import { onMount } from 'svelte';
  import type { AiErrorKindDto } from '#lib/bindings';
  import { Button, Chip, Icon } from '#lib/theme';
  import { assistant, isUsable } from '#lib/stores/assistant';

  let draft = $state('');
  let transcriptEl: HTMLDivElement | undefined = $state();

  onMount(() => void assistant.refreshHealth());

  // Keep the newest line visible as the conversation grows.
  $effect(() => {
    const messages = $assistant.messages;
    void messages.length; // re-run on every append
    transcriptEl?.scrollTo({ top: transcriptEl.scrollHeight });
  });

  // Exactly the foundation's own predicate: enabled *and* a model configured.
  const usable = $derived(isUsable($assistant.health));
  const caps = $derived($assistant.health?.capabilities ?? null);

  function submit(): void {
    const text = draft.trim();
    if (text === '' || !usable) return;
    draft = '';
    void assistant.send(text);
  }

  function onKeydown(e: KeyboardEvent): void {
    // Enter sends, Shift+Enter inserts a newline (chat convention).
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submit();
    }
  }

  /** Human framing for the typed refusal `kind` — the UI switches on the kind,
   * never string-matches the message (#17's obligation). */
  const failureHeadline: Record<AiErrorKindDto, string> = {
    disabled: 'Assistant is disabled',
    notConfigured: 'No model configured',
    invalidInput: 'Message rejected',
    provider: 'Provider request failed'
  };

  /** Why the composer is disabled, derived from the health snapshot. */
  function disabledReason(): string {
    if ($assistant.healthError !== null) return $assistant.healthError;
    const h = $assistant.health;
    if (h === null) return 'Checking assistant status…';
    if (!h.enabled) return 'The AI assistant is disabled. Enable it in your config ([ai] section), then refresh.';
    if (h.capabilities === null) return 'The assistant has no model configured yet. Set a model in the [ai] section, then refresh.';
    return '';
  }
</script>

<section class="flex h-full flex-col px-6 pb-6 pt-3">
  <div class="mb-4 flex items-center gap-3">
    <h1 class="text-lg font-semibold tracking-tight">AI Assistant</h1>
    {#if $assistant.health !== null}
      {@const h = $assistant.health}
      <Chip variant={usable ? 'solid' : 'outline'}>
        {usable ? 'Ready' : 'Disabled'}
      </Chip>
      {#if h.endpointLoopback}
        <Chip variant="outline">local endpoint</Chip>
      {:else if h.endpointLoopback === false && usable}
        <Chip variant="outline">remote endpoint</Chip>
      {/if}
      {#if caps !== null}
        <Chip variant="outline">{caps.timeoutSecs}s timeout · {caps.maxOutputTokens} max tokens</Chip>
      {/if}
    {/if}
    <div class="ml-auto flex items-center gap-1.5">
      {#if $assistant.messages.length > 0}
        <Button variant="ghost" title="Clear conversation" onclick={() => assistant.clearMessages()}>
          Clear
        </Button>
      {/if}
      <button
        type="button"
        class="grid h-9 w-9 place-items-center rounded-full text-muted transition hover:bg-surface-inset hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus"
        title="Refresh assistant status"
        aria-label="Refresh assistant status"
        onclick={() => void assistant.refreshHealth()}
      >
        <Icon name="refresh" />
      </button>
    </div>
  </div>

  <!-- Privacy warning for a non-loopback endpoint, straight from `ai_health`. -->
  {#if $assistant.health?.privacyWarning !== null && $assistant.health?.privacyWarning !== undefined}
    <div
      role="alert"
      class="mb-3 rounded-lg border border-status-warn/40 bg-status-warn/10 px-4 py-2.5 text-sm text-status-warn"
    >
      {$assistant.health.privacyWarning}
    </div>
  {/if}

  <!-- Clearly-disabled state while `[ai]` is off or unconfigured (default posture). -->
  {#if !usable}
    <div role="status" class="mb-3 rounded-lg border border-default bg-surface-inset px-4 py-2.5 text-sm text-muted">
      {disabledReason()}
    </div>
  {/if}

  <!-- Transcript -->
  <div
    bind:this={transcriptEl}
    class="min-h-0 flex-1 space-y-3 overflow-y-auto rounded-lg border border-default bg-surface-inset/40 p-4"
    aria-label="Conversation"
  >
    {#if $assistant.messages.length === 0}
      <p class="text-sm text-muted">
        Ask about SSH configuration, key setup, or connection errors. Your input is scrubbed of
        secrets before it reaches the model{usable ? '.' : ' once the assistant is enabled.'}
      </p>
    {/if}
    {#each $assistant.messages as msg, i (i)}
      <div class="flex {msg.role === 'user' ? 'justify-end' : 'justify-start'}">
        <div
          class="max-w-[80%] rounded-lg px-3.5 py-2 text-sm"
          class:bg-accent={msg.role === 'user'}
          class:text-accent-fg={msg.role === 'user'}
          class:border={msg.role === 'assistant'}
          class:border-default={msg.role === 'assistant'}
          class:bg-surface={msg.role === 'assistant'}
        >
          <div class="whitespace-pre-wrap break-words">{msg.text}</div>
          {#if msg.model !== undefined && msg.role === 'assistant'}
            <div class="mt-1 text-[11px] opacity-60">{msg.model}</div>
          {/if}
        </div>
      </div>
    {/each}
    {#if $assistant.pending}
      <p class="text-sm text-muted" role="status">Thinking…</p>
    {/if}
  </div>

  <!-- Typed refusal from the last turn, switched on `kind`. -->
  {#if $assistant.failure !== null}
    <div role="alert" class="mt-3 rounded-lg border border-status-crit/40 bg-status-crit/10 px-4 py-2.5 text-sm">
      <span class="font-medium text-status-crit">{failureHeadline[$assistant.failure.kind]}</span>
      <span class="text-muted"> — {$assistant.failure.message}</span>
    </div>
  {/if}

  <!-- Composer -->
  <form
    class="mt-3 flex items-end gap-2"
    onsubmit={(e) => {
      e.preventDefault();
      submit();
    }}
  >
    <textarea
      bind:value={draft}
      rows="2"
      disabled={!usable || $assistant.pending}
      onkeydown={onKeydown}
      placeholder={usable ? 'Describe your SSH problem…' : 'Assistant disabled — see status above'}
      aria-label="Message the assistant"
      class="min-h-0 flex-1 resize-none rounded-lg border border-default bg-surface px-3.5 py-2.5 text-sm text-fg placeholder:text-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus disabled:cursor-not-allowed disabled:opacity-50"
    ></textarea>
    <Button variant="primary" type="submit" disabled={!usable || $assistant.pending} title="Send message">
      Send
    </Button>
  </form>
</section>