import { describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

// A fresh module graph per test isolates the sessions id counter and the active
// entity singleton (tech-gui.md §2). navigation, sessions and activeEntity share
// the graph, so re-importing all three keeps them consistent.
async function fresh() {
  vi.resetModules();
  const nav = await import('./navigation');
  const { sessions } = await import('./sessions');
  const { activeEntity } = await import('./activeEntity');
  const { confirmationsStore } = await import('./confirmations');
  // Issue 141: default the confirmation gate off so the close tests exercise the
  // direct path; the gate tests below flip it on.
  confirmationsStore.set({ confirmCloseTab: false });
  return { ...nav, sessions, activeEntity, confirmationsStore };
}

describe('navigation actions', () => {
  it('spawning a session appends it and makes it active', async () => {
    const { spawnSession, sessions, activeEntity } = await fresh();
    const s = spawnSession('terminal', 'web-1');
    expect(get(sessions)).toHaveLength(1);
    expect(get(activeEntity)).toEqual({ kind: 'session', id: s.id });
  });

  it('allocates unique, monotonic ids', async () => {
    const { spawnSession } = await fresh();
    const a = spawnSession('terminal', 'a');
    const b = spawnSession('sftp', 'b');
    expect(b.id).toBeGreaterThan(a.id);
  });

  it('closing the active session removes only it and falls back to the dashboard', async () => {
    const { spawnSession, requestCloseSession, sessions, activeEntity } = await fresh();
    const a = spawnSession('terminal', 'a');
    const b = spawnSession('sftp', 'b'); // b becomes the active session
    requestCloseSession(b.id);
    expect(get(sessions).map((s) => s.id)).toEqual([a.id]);
    expect(get(activeEntity)).toEqual({ kind: 'dashboard' });
  });

  it('closing an inactive session leaves the active entity untouched', async () => {
    const { spawnSession, requestCloseSession, activeEntity } = await fresh();
    const a = spawnSession('terminal', 'a');
    const b = spawnSession('sftp', 'b'); // b active
    requestCloseSession(a.id);
    expect(get(activeEntity)).toEqual({ kind: 'session', id: b.id });
  });

  it('with confirmations on, a close request only parks the id for the dialog', async () => {
    const { spawnSession, requestCloseSession, confirmationsStore, pendingCloseSessionId, sessions } =
      await fresh();
    confirmationsStore.set({ confirmCloseTab: true });
    const s = spawnSession('terminal', 'a');
    requestCloseSession(s.id);
    expect(get(pendingCloseSessionId)).toBe(s.id);
    expect(get(sessions).map((x) => x.id)).toEqual([s.id]); // still open
  });

  it('confirming the dialog runs the parked close', async () => {
    const {
      spawnSession,
      requestCloseSession,
      confirmCloseSession,
      confirmationsStore,
      pendingCloseSessionId,
      sessions,
      activeEntity
    } = await fresh();
    confirmationsStore.set({ confirmCloseTab: true });
    const s = spawnSession('terminal', 'a');
    requestCloseSession(s.id);
    confirmCloseSession();
    expect(get(pendingCloseSessionId)).toBeNull();
    expect(get(sessions)).toHaveLength(0);
    expect(get(activeEntity)).toEqual({ kind: 'dashboard' });
  });

  it('cancelling the dialog leaves the session open', async () => {
    const {
      spawnSession,
      requestCloseSession,
      cancelCloseSession,
      confirmationsStore,
      pendingCloseSessionId,
      sessions
    } = await fresh();
    confirmationsStore.set({ confirmCloseTab: true });
    const s = spawnSession('terminal', 'a');
    requestCloseSession(s.id);
    cancelCloseSession();
    expect(get(pendingCloseSessionId)).toBeNull();
    expect(get(sessions).map((x) => x.id)).toEqual([s.id]);
  });
});
