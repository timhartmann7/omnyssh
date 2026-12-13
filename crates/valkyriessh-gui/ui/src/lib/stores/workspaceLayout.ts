import { get, writable } from 'svelte/store';

// Split-pane terminal workspace layout store (issue 15).
// Supports single, side-by-side (2 cols), stacked (2 rows), and 2x2 grid layouts.
// Broadcast input is OFF by default and never persisted as enabled.

export type LayoutMode = 'single' | 'side-by-side' | 'stacked' | 'grid';

export interface WorkspaceLayoutState {
  mode: LayoutMode;
  /** Session ids assigned to pane slots 0..3 (`null` = empty pane). */
  panes: (number | null)[];
  /** Index of the currently focused pane (0..paneCount(mode)-1). */
  focusedPane: number;
  /** Primary split ratio in [0.2, 0.8] for resizable dividers. */
  splitRatio: number;
  /** When true (and mode !== 'single'), input in the focused pane broadcasts to all visible panes. */
  broadcast: boolean;
}

const LOCAL_KEY = 'valkyriessh-workspace-layout';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'workspaceLayout';

const MODES: readonly LayoutMode[] = ['single', 'side-by-side', 'stacked', 'grid'];

export function paneCount(mode: LayoutMode): number {
  if (mode === 'single') return 1;
  if (mode === 'grid') return 4;
  return 2;
}

export function clampRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return 0.5;
  return Math.min(0.8, Math.max(0.2, ratio));
}

interface PersistedLayout {
  mode: LayoutMode;
  splitRatio: number;
}

function parsePersisted(raw: unknown): PersistedLayout {
  const v = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  return {
    mode: MODES.find((m) => m === v.mode) ?? 'single',
    splitRatio: typeof v.splitRatio === 'number' ? clampRatio(v.splitRatio) : 0.5
  };
}

function readLocalLayout(): PersistedLayout {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return parsePersisted(raw ? JSON.parse(raw) : null);
  } catch {
    return { mode: 'single', splitRatio: 0.5 };
  }
}

function mirrorLocalLayout(prefs: PersistedLayout): void {
  try {
    localStorage.setItem(LOCAL_KEY, JSON.stringify(prefs));
  } catch {
    // localStorage unavailable
  }
}

async function persistLayout(prefs: PersistedLayout): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, prefs);
    await store.save();
  } catch {
    // Not under Tauri
  }
}

function createWorkspaceLayout() {
  const initialPrefs = readLocalLayout();
  const initialState: WorkspaceLayoutState = {
    mode: initialPrefs.mode,
    panes: [null, null, null, null],
    focusedPane: 0,
    splitRatio: initialPrefs.splitRatio,
    broadcast: false
  };

  const store = writable<WorkspaceLayoutState>(initialState);
  let userInteracted = false;

  function savePrefs(state: WorkspaceLayoutState): void {
    const prefs: PersistedLayout = { mode: state.mode, splitRatio: state.splitRatio };
    mirrorLocalLayout(prefs);
    void persistLayout(prefs);
  }

  function visibleFilledCount(state: WorkspaceLayoutState): number {
    const count = paneCount(state.mode);
    let filled = 0;
    for (let i = 0; i < count; i++) {
      if (state.panes[i] !== null) filled += 1;
    }
    return filled;
  }

  return {
    subscribe: store.subscribe,
    get: (): WorkspaceLayoutState => get(store),

    setMode(mode: LayoutMode, currentSessionId?: number | null): void {
      userInteracted = true;
      store.update((s) => {
        const panes = [...s.panes];
        if (currentSessionId != null && !panes.slice(0, paneCount(mode)).includes(currentSessionId)) {
          if (panes[0] === null || mode === 'single') {
            panes[0] = currentSessionId;
          }
        }
        const count = paneCount(mode);
        const focusedPane = Math.min(s.focusedPane, count - 1);
        const next: WorkspaceLayoutState = {
          ...s,
          mode,
          panes,
          focusedPane,
          broadcast: mode === 'single' ? false : s.broadcast
        };
        savePrefs(next);
        return next;
      });
    },

    assignPane(paneIndex: number, sessionId: number | null): void {
      if (paneIndex < 0 || paneIndex >= 4) return;
      store.update((s) => {
        const panes = [...s.panes];
        if (sessionId !== null) {
          // Avoid rendering the same session in two panes at once: clear previous slot.
          const existing = panes.indexOf(sessionId);
          if (existing !== -1 && existing !== paneIndex) {
            panes[existing] = null;
          }
        }
        panes[paneIndex] = sessionId;
        const count = paneCount(s.mode);
        const focusedPane = sessionId !== null && paneIndex < count ? paneIndex : s.focusedPane;
        const next: WorkspaceLayoutState = { ...s, panes, focusedPane };
        if (next.broadcast && visibleFilledCount(next) < 2) {
          next.broadcast = false;
        }
        return next;
      });
    },

    focusPane(paneIndex: number): void {
      store.update((s) => {
        const count = paneCount(s.mode);
        const clamped = Math.max(0, Math.min(paneIndex, count - 1));
        return clamped === s.focusedPane ? s : { ...s, focusedPane: clamped };
      });
    },

    setSplitRatio(ratio: number): void {
      userInteracted = true;
      const clamped = clampRatio(ratio);
      store.update((s) => {
        const next = { ...s, splitRatio: clamped };
        savePrefs(next);
        return next;
      });
    },

    setBroadcast(enabled: boolean): void {
      store.update((s) => {
        if (s.mode === 'single') return { ...s, broadcast: false };
        return { ...s, broadcast: enabled };
      });
    },

    toggleBroadcast(): void {
      store.update((s) => {
        if (s.mode === 'single') return { ...s, broadcast: false };
        return { ...s, broadcast: !s.broadcast };
      });
    },

    /** Called when a terminal session becomes active (e.g. clicked in sidebar or spawned). */
    onSessionActivated(sessionId: number): void {
      store.update((s) => {
        const count = paneCount(s.mode);
        if (s.mode === 'single') {
          const panes = [...s.panes];
          panes[0] = sessionId;
          return { ...s, panes, focusedPane: 0 };
        }
        // Already visible in a pane? Just focus that pane.
        for (let i = 0; i < count; i++) {
          if (s.panes[i] === sessionId) {
            return { ...s, focusedPane: i };
          }
        }
        // Otherwise place into first empty visible pane, or into the focused pane.
        const panes = [...s.panes];
        const emptyIdx = panes.slice(0, count).indexOf(null);
        const target = emptyIdx !== -1 ? emptyIdx : Math.min(s.focusedPane, count - 1);
        const prev = panes.indexOf(sessionId);
        if (prev !== -1) panes[prev] = null;
        panes[target] = sessionId;
        return { ...s, panes, focusedPane: target };
      });
    },

    /** Called when a session is closed; clears its pane without disturbing sibling panes. */
    onSessionClosed(sessionId: number): void {
      store.update((s) => {
        if (!s.panes.includes(sessionId)) return s;
        const panes = s.panes.map((id) => (id === sessionId ? null : id));
        const next: WorkspaceLayoutState = { ...s, panes };
        if (next.broadcast && visibleFilledCount(next) < 2) {
          next.broadcast = false;
        }
        return next;
      });
    },

    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const storeHandle = await load(STORE_FILE);
        const stored = await storeHandle.get<unknown>(STORE_KEY);
        if (stored === undefined || stored === null || userInteracted) return;
        const parsed = parsePersisted(stored);
        store.update((s) => ({
          ...s,
          mode: parsed.mode,
          splitRatio: parsed.splitRatio,
          focusedPane: Math.min(s.focusedPane, paneCount(parsed.mode) - 1),
          broadcast: false
        }));
      } catch {
        // Not under Tauri
      }
    }
  };
}

export const workspaceLayout = createWorkspaceLayout();

// Lightweight broadcast input bus so typing in the focused pane sends raw bytes to all
// other visible panes when broadcast mode is enabled (always off by default).
type BroadcastListener = (senderSessionId: number, bytes: Uint8Array) => void;
const broadcastListeners = new Set<BroadcastListener>();

export function subscribeBroadcast(listener: BroadcastListener): () => void {
  broadcastListeners.add(listener);
  return () => {
    broadcastListeners.delete(listener);
  };
}

export function emitBroadcast(senderSessionId: number, bytes: Uint8Array): void {
  for (const listener of broadcastListeners) {
    listener(senderSessionId, bytes);
  }
}
