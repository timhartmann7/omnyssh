import { writable } from 'svelte/store';
import type { AiDiagnosticsDto, AiErrorKindDto, AiHealthDto } from '#lib/bindings';
import {
  askAssistant,
  getAiDiagnostics,
  getAiHealth,
  saveAiProviderSettings,
  type AiChatOutcome
} from '#lib/ipc/commands';

// The assistant screen's state (#17, Phase-2b). It mirrors exactly what the
// foundation exposes: `ai_health` says whether the assistant is enabled and
// whether a usable provider exists (capabilities present); `ai_chat` answers with
// one reply or a typed refusal whose `kind` the UI switches on. No new backend
// surface — nothing here re-derives config state beyond those two commands.

/** One line of the conversation, newest last. */
export interface AssistantMessage {
  role: 'user' | 'assistant';
  text: string;
  /** Model that produced an assistant reply (from `AiChatDto.model`). */
  model?: string;
}

/** A typed refusal from `ai_chat`, kept whole so the UI can switch on `kind`. */
export interface AssistantFailure {
  kind: AiErrorKindDto;
  message: string;
}

export interface AssistantState {
  /** Latest `ai_health` snapshot; null until the first fetch resolves. */
  health: AiHealthDto | null;
  /** Why the last health fetch failed (config problems), if it did. */
  healthError: string | null;
  messages: AssistantMessage[];
  /** True while exactly one chat request is in flight (one turn at a time). */
  pending: boolean;
  /** The most recent typed refusal, or null when the last turn succeeded. */
  failure: AssistantFailure | null;
  /** Latest deterministic checks from `ai_diagnostics`; null until fetched. */
  diagnostics: AiDiagnosticsDto | null;
  /** Why the last diagnostics fetch failed, if it did. */
  diagnosticsError: string | null;
}

export function initialState(): AssistantState {
  return {
    health: null,
    healthError: null,
    messages: [],
    pending: false,
    failure: null,
    diagnostics: null,
    diagnosticsError: null
  };
}

/** Whether a chat could actually get an answer right now: enabled *and* a model
 * configured (`capabilities` non-null). This is precisely the foundation's own
 * "configured" predicate — no re-derivation. */
export function isUsable(health: AiHealthDto | null): boolean {
  return health !== null && health.enabled && health.capabilities !== null;
}

const messageOf = (e: unknown): string => (e instanceof Error ? e.message : String(e));

// Pure reducers — the transitions a user drives, asserted without a runtime.
export const reduceHealth = (s: AssistantState, health: AiHealthDto): AssistantState => ({
  ...s,
  health,
  healthError: null
});

export const reduceHealthFailure = (s: AssistantState, message: string): AssistantState => ({
  ...s,
  healthError: message
});

export const reduceChatStart = (s: AssistantState, text: string): AssistantState => ({
  ...s,
  pending: true,
  failure: null,
  messages: [...s.messages, { role: 'user', text }]
});

export const reduceChatSuccess = (s: AssistantState, outcome: Extract<AiChatOutcome, { status: 'ok' }>): AssistantState => ({
  ...s,
  pending: false,
  failure: null,
  messages: [
    ...s.messages,
    { role: 'assistant', text: outcome.data.reply, model: outcome.data.model }
  ]
});

export const reduceChatFailure = (s: AssistantState, failure: AssistantFailure): AssistantState => ({
  ...s,
  pending: false,
  failure
});

export const reduceDiagnostics = (s: AssistantState, diagnostics: AiDiagnosticsDto): AssistantState => ({
  ...s,
  diagnostics,
  diagnosticsError: null
});

export const reduceDiagnosticsFailure = (s: AssistantState, message: string): AssistantState => ({
  ...s,
  diagnosticsError: message
});

function createAssistant() {
  const { subscribe, set, update } = writable<AssistantState>(initialState());
  // One turn at a time: the backend bounds each request by a wall-clock timeout,
  // so overlapping sends would only confuse the transcript.
  let busy = false;

  return {
    subscribe,
    /** Forget everything, including health — e.g. on app reset in tests. */
    reset: () => set(initialState()),
    /** Drop the transcript but keep the health snapshot. */
    clearMessages: () => update((s) => ({ ...s, messages: [], failure: null })),
    /** Re-read `ai_health` (deterministic, no network). Safe at any time. */
    async refreshHealth(): Promise<void> {
      try {
        const health = await getAiHealth();
        update((s) => reduceHealth(s, health));
      } catch (e) {
        update((s) => reduceHealthFailure(s, messageOf(e)));
      }
    },
    /** Re-read the deterministic built-in checks (issue 107): local-only, no model
     * needed — this is what the screen renders while none is configured. */
    async refreshDiagnostics(): Promise<void> {
      try {
        const diagnostics = await getAiDiagnostics();
        update((s) => reduceDiagnostics(s, diagnostics));
      } catch (e) {
        update((s) => reduceDiagnosticsFailure(s, messageOf(e)));
      }
    },
    /** Persist the settings-panel `[ai]` values and fold the returned health snapshot
     * into state. Rejects with the backend's message so the panel can show it; the
     * keyless surface accepts no credential here — or anywhere else (issue 107). */
    async saveProviderSettings(
      enabled: boolean,
      endpoint: string,
      model: string,
      timeoutSecs: number,
      maxTokens: number
    ): Promise<AiHealthDto> {
      const health = await saveAiProviderSettings(enabled, endpoint, model, timeoutSecs, maxTokens);
      update((s) => reduceHealth(s, health));
      return health;
    },
    /** Send one turn. Empty input and concurrent sends are ignored; the typed
     * refusal (if any) lands in `failure` with its `kind` intact. Returns whether
     * a request was actually made. */
    async send(text: string): Promise<boolean> {
      const trimmed = text.trim();
      if (trimmed === '' || busy) return false;
      busy = true;
      update((s) => reduceChatStart(s, trimmed));
      try {
        const outcome = await askAssistant(trimmed);
        update((s) =>
          outcome.status === 'ok'
            ? reduceChatSuccess(s, outcome)
            : reduceChatFailure(s, { kind: outcome.error.kind, message: outcome.error.message })
        );
      } finally {
        busy = false;
      }
      return true;
    }
  };
}

export const assistant = createAssistant();