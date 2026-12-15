// Tiny typed i18n (#63) — no external dependencies, same shape as the theme store:
// a `writable` language store plus derived helpers. The manual override persists to
// `localStorage['vsk.lang']` (the localStorage-mirror role the theme store plays);
// otherwise the browser language decides (`zh*` → Simplified Chinese, else English).
// English (`dicts/en.ts`) is the pivot: its keys define the `MessageKey` union and
// every other dictionary falls back to it per key, so adding a string is one line
// in en.ts plus optionally one line per language.
import { derived, writable, type Readable } from 'svelte/store';
import { en } from './dicts/en';
import { zhCN } from './dicts/zh-CN';

export type Lang = 'en' | 'zhCN';

/** Display names for the Settings language selector. */
export const LANG_LABELS: Record<Lang, string> = { en: 'EN', zhCN: '中文' };

/** localStorage key holding the manual override (see LANG_LABELS docs above). */
export const LANG_STORAGE_KEY = 'vsk.lang';

const dictionaries: Record<Lang, Partial<Record<string, string>>> = { en, zhCN };

/** Every message id the app may reference — derived from the English pivot. */
export type MessageKey = keyof typeof en;

function isLang(value: unknown): value is Lang {
  return value === 'en' || value === 'zhCN';
}

/** Browser preference: any `zh*` locale selects Simplified Chinese, else English. */
export function detectLang(): Lang {
  if (typeof navigator !== 'undefined' && typeof navigator.language === 'string') {
    return navigator.language.toLowerCase().startsWith('zh') ? 'zhCN' : 'en';
  }
  return 'en';
}

function storedLang(): Lang | null {
  try {
    const raw = localStorage.getItem(LANG_STORAGE_KEY);
    return isLang(raw) ? raw : null;
  } catch {
    // localStorage unavailable (hardened webview, non-browser tests): detect instead.
    return null;
  }
}

const initialLang: Lang = storedLang() ?? detectLang();

/** The active language. A manual override wins over browser detection until cleared. */
export const lang = writable<Lang>(initialLang);

/** Switch the language and persist it as the manual override. */
export function setLang(next: Lang): void {
  try {
    localStorage.setItem(LANG_STORAGE_KEY, next);
  } catch {
    // Persisting failed; the in-memory store still switches for this session.
  }
  lang.set(next);
}

/** A translate function bound to one language (English fallback per key). */
export type Translate = (key: MessageKey) => string;

/** Reactive translate function: `$t` re-evaluates whenever `lang` changes. In a
 *  component bind it once (`const tr = $derived($t)` or `$: tr = $t`) and call
 *  `tr(key)` — the template re-renders on language change. */
export const t: Readable<Translate> = derived(lang, (current) => {
  const dict = dictionaries[current];
  return (key: MessageKey): string => dict[key] ?? en[key] ?? key;
});