import { writable } from 'svelte/store';

// The terminal font size, in pixels. A UI preference persisted like the others
// (tech-gui.md §4.3): tauri-plugin-store is canonical, a localStorage mirror seeds the
// first paint. Every open terminal subscribes and resizes live.
const LOCAL_KEY = 'omnyssh-terminal-font-size';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'terminalFontSize';

/** The sizes the settings screen offers, in pixels. */
export const FONT_SIZE_OPTIONS = [11, 12, 13, 14, 16, 18] as const;
export const DEFAULT_FONT_SIZE = 13;
const MIN = 8;
const MAX = 32;

/** A stored/typed value as a usable font size, or undefined if it is junk. */
export function validFontSize(value: unknown): number | undefined {
  if (value == null || value === '') return undefined;
  const n = typeof value === 'number' ? value : Number(value);
  return Number.isFinite(n) && n >= MIN && n <= MAX ? Math.round(n) : undefined;
}

/** Coerce any stored/typed value to a usable font size; junk falls back to the default. */
export function clampFontSize(value: unknown): number {
  return validFontSize(value) ?? DEFAULT_FONT_SIZE;
}

function mirrored(): number {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return raw == null ? DEFAULT_FONT_SIZE : clampFontSize(raw);
  } catch {
    return DEFAULT_FONT_SIZE;
  }
}

function mirrorLocal(size: number): void {
  try {
    localStorage.setItem(LOCAL_KEY, String(size));
  } catch {
    // localStorage unavailable (hardened webview): the store copy is canonical.
  }
}

async function persistStore(size: number): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, size);
    await store.save();
  } catch {
    // Not under Tauri (tests, vite preview): the localStorage mirror suffices.
  }
}

function createTerminalFontSize() {
  const { subscribe, set: setStore } = writable<number>(mirrored());
  let interacted = false;

  function apply(size: unknown, user: boolean): void {
    const value = clampFontSize(size);
    setStore(value);
    mirrorLocal(value);
    if (user) {
      interacted = true;
      void persistStore(value);
    }
  }

  return {
    subscribe,
    set: (size: number) => apply(size, true),
    /** Reconcile with the canonical tauri-plugin-store value once Tauri is reachable. */
    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const store = await load(STORE_FILE);
        const saved = await store.get<number>(STORE_KEY);
        // Skip if the user already chose during the async load (no clobber).
        if (!interacted && typeof saved === 'number') apply(saved, false);
      } catch {
        // Store unreachable: keep the mirrored value.
      }
    }
  };
}

export const terminalFontSize = createTerminalFontSize();
