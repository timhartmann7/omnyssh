import { get } from 'svelte/store';
import { activeEntity } from './activeEntity';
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

export function closeSession(id: number): void {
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
