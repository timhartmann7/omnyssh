import { derived, writable } from 'svelte/store';
import type { HostKeyVerificationRequired } from '$lib/bindings';

// Unknown SSH host keys waiting for explicit user trust confirmation (issue 3).
export const hostKeyQueue = writable<HostKeyVerificationRequired[]>([]);

export const hostKeyPrompt = derived(hostKeyQueue, (queue) => queue[0] ?? null);

export function settleHostKey(requestId: number): void {
  hostKeyQueue.update((queue) => queue.filter((p) => p.requestId !== requestId));
}
