// Helpers for terminal reconnection, safe tmux session reattachment, and
// non-secret tab persistence across restarts (issue 13).

export interface SavedTerminalTab {
  hostName: string;
  tmuxSession?: string;
}

const MAX_TMUX_NAME_LEN = 64;
const MAX_SAVED_TABS = 20;

/**
 * Validate and trim a tmux session name.
 * Rejects empty strings, control characters (including CR/LF/NUL), and overly long names.
 */
export function sanitizeTmuxSessionName(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_TMUX_NAME_LEN) return null;
  // Reject any ASCII control character (0x00-0x1F) or DEL (0x7F).
  for (let i = 0; i < trimmed.length; i++) {
    const code = trimmed.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return null;
  }
  return trimmed;
}

/** Escape an arbitrary string for safe embedding inside POSIX single quotes. */
export function shellSingleQuote(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

/**
 * Build the shell command sent after reconnecting to attach or create a named tmux session.
 * Returns `null` when the name is empty or invalid.
 * Uses `command -v tmux` so hosts without tmux stay in the interactive shell cleanly.
 */
export function buildTmuxAttachCommand(sessionName: string): string | null {
  const clean = sanitizeTmuxSessionName(sessionName);
  if (!clean) return null;
  return `command -v tmux >/dev/null 2>&1 && tmux new-session -A -s ${shellSingleQuote(clean)}\n`;
}

export interface ReconnectGuard {
  /** Advance the generation counter and return the new token. */
  next(): number;
  /** True only if `gen` is still the latest generation and the guard is active. */
  isCurrent(gen: number): boolean;
  /** Invalidate all pending and current generations (e.g. on unmount). */
  invalidate(): void;
}

/**
 * Monotonic generation guard so overlapping or stale async `terminalOpen` calls
 * can never overwrite or attach to a newer session or an unmounted terminal tab.
 */
export function createReconnectGuard(): ReconnectGuard {
  let current = 0;
  let active = true;
  return {
    next() {
      current += 1;
      return current;
    },
    isCurrent(gen: number) {
      return active && gen === current;
    },
    invalidate() {
      active = false;
      current += 1;
    }
  };
}

/**
 * Extract only non-secret terminal tab metadata (`hostName` and optional `tmuxSession`).
 * Never persists passwords, passphrases, keys, scrollback, or backend session ids.
 */
export function serializeSavedTabs(
  list: readonly { kind: string; hostName: string; tmuxSession?: string }[]
): SavedTerminalTab[] {
  const out: SavedTerminalTab[] = [];
  for (const item of list) {
    if (item.kind !== 'terminal') continue;
    const hostName = item.hostName.trim();
    if (!hostName) continue;
    const tmuxSession = item.tmuxSession ? sanitizeTmuxSessionName(item.tmuxSession) : null;
    out.push(tmuxSession ? { hostName, tmuxSession } : { hostName });
    if (out.length >= MAX_SAVED_TABS) break;
  }
  return out;
}

/** Parse untrusted persisted tab metadata into validated `SavedTerminalTab[]`. */
export function parseSavedTabs(raw: unknown): SavedTerminalTab[] {
  if (!Array.isArray(raw)) return [];
  const out: SavedTerminalTab[] = [];
  for (const entry of raw) {
    if (typeof entry !== 'object' || entry === null) continue;
    const rec = entry as Record<string, unknown>;
    if (typeof rec.hostName !== 'string') continue;
    const hostName = rec.hostName.trim();
    if (!hostName) continue;
    const tmuxSession =
      typeof rec.tmuxSession === 'string' ? sanitizeTmuxSessionName(rec.tmuxSession) : null;
    out.push(tmuxSession ? { hostName, tmuxSession } : { hostName });
    if (out.length >= MAX_SAVED_TABS) break;
  }
  return out;
}
