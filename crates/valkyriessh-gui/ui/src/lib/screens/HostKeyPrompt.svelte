<script lang="ts">
  // Explicit trust confirmation for unknown SSH host keys before authentication (issue 3).
  import Modal from '$lib/components/Modal.svelte';
  import { Button, Icon } from '$lib/theme';
  import { hostKeyPrompt, settleHostKey } from '$lib/stores/hostKey';
  import { lastError } from '$lib/stores/notifications';
  import { answerHostKey, type HostKeyDecision } from '$lib/ipc/commands';

  async function decide(decision: HostKeyDecision): Promise<void> {
    const prompt = $hostKeyPrompt;
    if (!prompt) return;
    settleHostKey(prompt.requestId);
    await answerHostKey(prompt.requestId, decision).catch(() =>
      lastError.set('That connection stopped waiting for host-key confirmation.')
    );
  }
</script>

{#if $hostKeyPrompt}
  {@const prompt = $hostKeyPrompt}
  {@const target = prompt.port === 22 ? prompt.host : `${prompt.host}:${prompt.port}`}
  <Modal label="Unknown SSH host key" onClose={() => void decide('reject')} backdropCloses={false}>
    <div class="space-y-4 px-5 py-4">
      <div class="space-y-1">
        <div class="flex items-center gap-2.5">
          <Icon name="shield" size={16} />
          <h2 class="min-w-0 truncate text-sm font-semibold">Verify SSH host key</h2>
        </div>
        <p class="text-xs text-muted">
          The authenticity of host <span class="font-mono font-medium text-fg">{target}</span> cannot
          be established yet. Verify the fingerprint below before connecting.
        </p>
      </div>

      <div class="space-y-1.5 rounded-lg border border-default bg-surface-inset p-3 text-xs">
        <div class="flex items-center justify-between gap-2">
          <span class="text-muted">Host</span>
          <span class="font-mono text-fg">{target}</span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-muted">Algorithm</span>
          <span class="font-mono text-fg">{prompt.algorithm}</span>
        </div>
        <div class="space-y-1 pt-1">
          <div class="text-muted">SHA-256 Fingerprint</div>
          <div class="break-all rounded bg-surface px-2 py-1.5 font-mono text-[11px] text-fg select-all">
            {prompt.fingerprint}
          </div>
        </div>
      </div>

      <p class="text-[11px] text-faint">
        Trust &amp; Save records this key in <code class="font-mono">~/.ssh/known_hosts</code>.
        Trust Once allows it for this session only.
      </p>

      <div class="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" type="button" onclick={() => void decide('reject')}>Cancel</Button>
        <Button variant="ghost" type="button" onclick={() => void decide('trust_once')}>
          Trust once
        </Button>
        <Button variant="primary" type="button" onclick={() => void decide('trust_save')}>
          Trust &amp; save
        </Button>
      </div>
    </div>
  </Modal>
{/if}
