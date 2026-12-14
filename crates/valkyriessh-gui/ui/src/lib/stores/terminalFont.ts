import { get, writable } from 'svelte/store';

// Custom terminal font family & size preferences (upstream #121 / #156).
// Persisted via tauri-plugin-store (`settings.json`) and mirrored to localStorage.

export const DEFAULT_TERMINAL_FONT_SIZE = 13;
export const MIN_TERMINAL_FONT_SIZE = 10;
export const MAX_TERMINAL_FONT_SIZE = 24;

export const DEFAULT_MONO_CHAIN =
  'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace, ' +
  '"Symbols Nerd Font Mono", "Symbols Nerd Font", "MesloLGS NF", ' +
  '"JetBrainsMono Nerd Font Mono", "JetBrainsMono Nerd Font", ' +
  '"Hack Nerd Font Mono", "Hack Nerd Font", ' +
  '"FiraCode Nerd Font Mono", "FiraCode Nerd Font"';

export const FONT_PRESETS = [
  { label: 'Default', value: '' },
  { label: 'JetBrains Mono', value: 'JetBrains Mono' },
  { label: 'Fira Code', value: 'Fira Code' },
  { label: 'Cascadia Code', value: 'Cascadia Code' },
  { label: 'Consolas', value: 'Consolas' }
] as const;

export interface TerminalFontPrefs {
  /** Custom primary font family name; empty string uses the built-in default chain. */
  fontFamily: string;
  /** Terminal font size in px (10..24, default 13). */
  fontSize: number;
}

const LOCAL_KEY = 'valkyriessh-terminal-font';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'terminalFont';

export function clampFontSize(raw: unknown): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return DEFAULT_TERMINAL_FONT_SIZE;
  return Math.max(MIN_TERMINAL_FONT_SIZE, Math.min(MAX_TERMINAL_FONT_SIZE, Math.round(raw)));
}

export function sanitizeFontFamily(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  return raw.replace(/[\r\n;{}]/g, '').trim().slice(0, 120);
}

/**
 * Build the effective CSS `fontFamily` string for xterm.js.
 * Prepends the user's custom font ahead of the default monospace + Nerd Font chain
 * so Private Use Area icons continue to fall back cleanly.
 */
export function resolveTerminalFontFamily(customFamily: string): string {
  const clean = sanitizeFontFamily(customFamily);
  if (!clean) return DEFAULT_MONO_CHAIN;
  const quoted =
    clean.includes(',') || (clean.startsWith('"') && clean.endsWith('"'))
      ? clean
      : `"${clean.replace(/"/g, '')}"`;
  return `${quoted}, ${DEFAULT_MONO_CHAIN}`;
}

function parsePrefs(raw: unknown): TerminalFontPrefs {
  const v = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  return {
    fontFamily: sanitizeFontFamily(v.fontFamily),
    fontSize: clampFontSize(v.fontSize)
  };
}

function readLocal(): TerminalFontPrefs {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return parsePrefs(raw ? JSON.parse(raw) : null);
  } catch {
    return { fontFamily: '', fontSize: DEFAULT_TERMINAL_FONT_SIZE };
  }
}

function mirrorLocal(prefs: TerminalFontPrefs): void {
  try {
    localStorage.setItem(LOCAL_KEY, JSON.stringify(prefs));
  } catch {
    // localStorage unavailable
  }
}

async function persistStore(prefs: TerminalFontPrefs): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, prefs);
    await store.save();
  } catch {
    // Not under Tauri
  }
}

function createTerminalFont() {
  const initial = readLocal();
  const store = writable<TerminalFontPrefs>(initial);
  let interacted = false;

  function apply(next: TerminalFontPrefs, user: boolean): void {
    store.set(next);
    mirrorLocal(next);
    if (user) {
      interacted = true;
      void persistStore(next);
    }
  }

  return {
    subscribe: store.subscribe,
    get: (): TerminalFontPrefs => get(store),
    setFontFamily(fontFamily: string): void {
      apply({ ...get(store), fontFamily: sanitizeFontFamily(fontFamily) }, true);
    },
    setFontSize(fontSize: number): void {
      apply({ ...get(store), fontSize: clampFontSize(fontSize) }, true);
    },
    reset(): void {
      apply({ fontFamily: '', fontSize: DEFAULT_TERMINAL_FONT_SIZE }, true);
    },
    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const handle = await load(STORE_FILE);
        const saved = await handle.get<unknown>(STORE_KEY);
        if (!interacted && saved !== undefined && saved !== null) {
          apply(parsePrefs(saved), false);
        }
      } catch {
        // Not under Tauri
      }
    }
  };
}

export const terminalFont = createTerminalFont();
