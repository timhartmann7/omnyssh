import { writable } from 'svelte/store';
import { isTerminalScheme, type TerminalScheme } from '$lib/theme/terminalTheme';

// The terminal colour scheme. 'default' follows the app's light/dark theme; any other
// scheme is used whatever the theme. Persisted like the other UI prefs (tech-gui.md
// §4.3): tauri-plugin-store is canonical, a localStorage mirror seeds the first paint.
const LOCAL_KEY = 'omnyssh-terminal-scheme';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'terminalScheme';
const DEFAULT: TerminalScheme = 'default';

function mirrored(): TerminalScheme {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return isTerminalScheme(raw) ? raw : DEFAULT;
  } catch {
    return DEFAULT;
  }
}

function mirrorLocal(scheme: TerminalScheme): void {
  try {
    localStorage.setItem(LOCAL_KEY, scheme);
  } catch {
    // localStorage unavailable (hardened webview): the store copy is canonical.
  }
}

async function persistStore(scheme: TerminalScheme): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, scheme);
    await store.save();
  } catch {
    // Not under Tauri (tests, vite preview): the localStorage mirror suffices.
  }
}

function createTerminalScheme() {
  const { subscribe, set: setStore } = writable<TerminalScheme>(mirrored());
  let interacted = false;

  function apply(scheme: unknown, user: boolean): void {
    const value = isTerminalScheme(scheme) ? scheme : DEFAULT;
    setStore(value);
    mirrorLocal(value);
    if (user) {
      interacted = true;
      void persistStore(value);
    }
  }

  return {
    subscribe,
    set: (scheme: TerminalScheme) => apply(scheme, true),
    /** Reconcile with the canonical tauri-plugin-store value once Tauri is reachable. */
    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const store = await load(STORE_FILE);
        const saved = await store.get<string>(STORE_KEY);
        // Skip if the user already chose during the async load (no clobber).
        if (!interacted && typeof saved === 'string') apply(saved, false);
      } catch {
        // Store unreachable: keep the mirrored value.
      }
    }
  };
}

export const terminalScheme = createTerminalScheme();
