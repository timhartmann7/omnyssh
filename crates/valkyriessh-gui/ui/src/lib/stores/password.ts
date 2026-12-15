import { derived, writable } from 'svelte/store';
import type { KbdChallengeRequired, PasswordRequired } from '#lib/bindings';
import { displayHostname } from './streamer';

// Logins waiting for something typed at the dialog — a password, or a
// keyboard-interactive challenge such as a one-time code (#47) — oldest first.
// The dialog shows the first; each request is its own connection, so none is
// folded into another. A server may ask several challenges in a row; each
// arrives as its own entry and is answered in turn.
export type LoginPrompt =
  | ({ kind: 'password' } & PasswordRequired)
  | ({ kind: 'challenge' } & KbdChallengeRequired);

export const passwordQueue = writable<LoginPrompt[]>([]);

export const passwordPrompt = derived(passwordQueue, (queue) => queue[0] ?? null);

/** Drop the prompt `requestId`: answered, cancelled, or no longer waited on. */
export function settlePassword(requestId: number): void {
  passwordQueue.update((queue) => queue.filter((p) => p.requestId !== requestId));
}

/** `user@host` as the dialog shows it: the host masked in streamer mode. */
export function displayLogin(login: string, streamerOn: boolean): string {
  const at = login.lastIndexOf('@');
  return `${login.slice(0, at + 1)}${displayHostname(login.slice(at + 1), streamerOn)}`;
}
