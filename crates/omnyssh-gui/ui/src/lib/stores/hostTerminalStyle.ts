import { writable } from 'svelte/store';
import type { ITheme } from '@xterm/xterm';
import type { Theme } from './theme';
import { validFontSize } from './terminalFontSize';
import { isTerminalScheme, terminalColors, type TerminalScheme } from '$lib/theme/terminalTheme';

// Per-host terminal look: a host may pick its own colour scheme and/or font size; what
// it leaves unset follows the app settings. A UI preference, so it lives with the other
// UI prefs in tauri-plugin-store (keyed by host name) with a localStorage mirror, not in
// hosts.toml: that keeps it off the shared core config, and works for hosts imported
// from ~/.ssh/config too. Host names are fixed once saved (rename = delete + re-add), so
// the name is a stable key; deleting a host drops its entry.
const LOCAL_KEY = 'omnyssh-host-terminal-styles';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'hostTerminalStyles';

export type HostTerminalStyle = { scheme?: TerminalScheme; fontSize?: number };
export type HostTerminalStyles = Record<string, HostTerminalStyle>;

/** One host's style with junk fields dropped; undefined if nothing valid is left. */
export function cleanStyle(raw: unknown): HostTerminalStyle | undefined {
  if (typeof raw !== 'object' || raw === null) return undefined;
  const { scheme, fontSize } = raw as Record<string, unknown>;
  const style: HostTerminalStyle = {};
  if (isTerminalScheme(scheme)) style.scheme = scheme;
  const size = validFontSize(fontSize);
  if (size !== undefined) style.fontSize = size;
  return style.scheme === undefined && style.fontSize === undefined ? undefined : style;
}

/** A whole stored map with junk entries dropped. */
export function cleanStyles(raw: unknown): HostTerminalStyles {
  const out: HostTerminalStyles = {};
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return out;
  for (const [name, value] of Object.entries(raw)) {
    const style = cleanStyle(value);
    if (name && style) out[name] = style;
  }
  return out;
}

/** The colours a host's terminal uses: its own scheme, else the app's. */
export function hostColors(
  style: HostTerminalStyle | undefined,
  appScheme: TerminalScheme,
  theme: Theme
): ITheme {
  return terminalColors(style?.scheme ?? appScheme, theme);
}

/** The font size a host's terminal uses: its own, else the app's. */
export function hostFontSize(style: HostTerminalStyle | undefined, appSize: number): number {
  return style?.fontSize ?? appSize;
}

function mirrored(): HostTerminalStyles {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return raw == null ? {} : cleanStyles(JSON.parse(raw));
  } catch {
    return {}; // localStorage unavailable or a corrupt mirror.
  }
}

function mirrorLocal(styles: HostTerminalStyles): void {
  try {
    localStorage.setItem(LOCAL_KEY, JSON.stringify(styles));
  } catch {
    // localStorage unavailable (hardened webview): the store copy is canonical.
  }
}

async function persistStore(styles: HostTerminalStyles): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, styles);
    await store.save();
  } catch {
    // Not under Tauri (tests, vite preview): the localStorage mirror suffices.
  }
}

/** A copy of `styles` without `name`'s entry. */
function without(styles: HostTerminalStyles, name: string): HostTerminalStyles {
  const copy = { ...styles };
  delete copy[name];
  return copy;
}

function createHostTerminalStyles() {
  let current = mirrored();
  const { subscribe, set: setStore } = writable<HostTerminalStyles>(current);
  let interacted = false;

  function apply(styles: HostTerminalStyles, user: boolean): void {
    current = styles;
    setStore(styles);
    mirrorLocal(styles);
    if (user) {
      interacted = true;
      void persistStore(styles);
    }
  }

  return {
    subscribe,
    /** Set one host's style; an empty style removes the host's entry. */
    setHost(name: string, style: HostTerminalStyle): void {
      const clean = cleanStyle(style);
      const rest = without(current, name);
      apply(clean ? { ...rest, [name]: clean } : rest, true);
    },
    /** Forget a host's style (the host was deleted). */
    remove(name: string): void {
      if (!Object.hasOwn(current, name)) return;
      apply(without(current, name), true);
    },
    /** Reconcile with the canonical tauri-plugin-store value once Tauri is reachable. */
    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const store = await load(STORE_FILE);
        const saved = await store.get<unknown>(STORE_KEY);
        // Skip if the user already changed one during the async load (no clobber).
        if (!interacted && saved != null) apply(cleanStyles(saved), false);
      } catch {
        // Store unreachable: keep the mirrored value.
      }
    }
  };
}

export const hostTerminalStyles = createHostTerminalStyles();
