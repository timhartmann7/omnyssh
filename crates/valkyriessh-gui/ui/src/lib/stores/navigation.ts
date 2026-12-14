import { get, writable } from 'svelte/store';
import { activeEntity } from './activeEntity';
import { confirmationsStore } from './confirmations';
import { hosts } from './hosts';
import { sessions, type Session, type SessionKind } from './sessions';
import { paneCount, workspaceLayout } from './workspaceLayout';

// Composed navigation actions that keep the sessions list, split workspace, and active
// entity in step (tech-gui.md §2). A spawn appends a session and makes it active;
// closing the active session activates another visible split pane if one remains, or
// falls back to the Dashboard so Content is never left pointing at a closed tab.
export function spawnSession(kind: SessionKind, hostName: string, tmuxSession?: string): Session {
  const effectiveTmux =
    tmuxSession ??
    (kind === 'terminal'
      ? get(hosts).find((h) => h.name === hostName)?.defaultTmuxSession ?? undefined
      : undefined);
  const session = sessions.spawn(kind, hostName, effectiveTmux);
  if (kind === 'terminal') {
    workspaceLayout.onSessionActivated(session.id);
  }
  activeEntity.activateSession(session.id);
  return session;
}

/**
 * The session id whose close is waiting on the confirmation dialog (issue 141),
 * or `null` when no dialog is open. Set by {@link requestCloseSession}; cleared
 * by {@link confirmCloseSession} / {@link cancelCloseSession}.
 */
export const pendingCloseSessionId = writable<number | null>(null);

/**
 * Ask to close a session (issue 141). With `confirmations.confirmCloseTab` on,
 * this only parks the id in {@link pendingCloseSessionId} for the dialog; the
 * actual close happens in {@link confirmCloseSession}. Off, it closes directly.
 */
export function requestCloseSession(id: number): void {
  // The store is null until Settings hydrates it; treat an unknown preference as off.
  if (get(confirmationsStore)?.confirmCloseTab) {
    pendingCloseSessionId.set(id);
    return;
  }
  performClose(id);
}

/** Run the close parked by {@link requestCloseSession}. */
export function confirmCloseSession(): void {
  const id = get(pendingCloseSessionId);
  pendingCloseSessionId.set(null);
  if (id !== null) performClose(id);
}

/** Dismiss the dialog without closing. */
export function cancelCloseSession(): void {
  pendingCloseSessionId.set(null);
}

/**
 * Close a session without asking (issue 141). The confirmation gate lives in
 * {@link requestCloseSession}; this is the unconditional close used by that gate,
 * by {@link confirmCloseSession}, and by backend-initiated teardowns (a dropped
 * connection or exited shell — the user asked for nothing, so no dialog).
 */
export function performClose(id: number): void {
  const wasInSplit =
    workspaceLayout.get().mode !== 'single' &&
    workspaceLayout.get().panes.slice(0, paneCount(workspaceLayout.get().mode)).includes(id);
  workspaceLayout.onSessionClosed(id);
  const active = get(activeEntity);
  if (active.kind === 'session' && active.id === id) {
    if (wasInSplit) {
      const layout = workspaceLayout.get();
      const count = paneCount(layout.mode);
      const remaining = layout.panes
        .slice(0, count)
        .find((pid): pid is number => pid !== null && pid !== id);
      if (remaining !== undefined) {
        activeEntity.activateSession(remaining);
      } else {
        activeEntity.selectDashboard();
      }
    } else {
      activeEntity.selectDashboard();
    }
  }
  sessions.close(id);
}
