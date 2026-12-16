import { writable } from 'svelte/store';
import type { AiDiagnosticsDto, AiErrorKindDto, AiHealthDto } from '#lib/bindings';
import {
  askAssistant,
  applyApprovedProposal,
  checkAssistantProposals,
  getAiDiagnostics,
  getAiHealth,
  saveAiProviderSettings,
  type AiChatOutcome
} from '#lib/ipc/commands';
import type { AiProposalDto } from '#lib/bindings';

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
  /** Proposal review rows for the latest reply (issue 107); empty when none. */
  proposals: ProposalRow[];
  /** Why the last proposal check failed, if it did. */
  proposalsError: string | null;
}

export function initialState(): AssistantState {
  return {
    health: null,
    healthError: null,
    messages: [],
    pending: false,
    failure: null,
    diagnostics: null,
    diagnosticsError: null,
    proposals: [],
    proposalsError: null
  };
}

/** Whether a chat could actually get an answer right now: enabled *and* a model
 * configured (`capabilities` non-null). This is precisely the foundation's own
 * "configured" predicate — no re-derivation. */
export function isUsable(health: AiHealthDto | null): boolean {
  return health !== null && health.enabled && health.capabilities !== null;
}

const messageOf = (e: unknown): string => (e instanceof Error ? e.message : String(e));

// -- Proposal review (issue 107 remainder) -----------------------------------
//
// `parseProposalBlocks` mirrors the core parser's semantics for DISPLAY purposes
// only (crates/valkyriessh-core/src/ai/proposals.rs): a fenced ```json / ```proposal
// block that parses as a JSON object with a string `path`. Junk is skipped, never an
// error surface. The authoritative validation still happens server-side in
// `ai_check_proposals` — this helper only decides whether a reply carries anything
// proposal-shaped worth a review round-trip.

/** Mirrors the core parser's caps: notes truncate here, blocks cap per reply. */
const NOTE_LIMIT = 240;
const MAX_PROPOSALS_PER_REPLY = 20;

/** Control characters (C0 + DEL + C1 range), stripped like Rust's `is_control` filter. */
const CONTROL_CHARS = /[\u0000-\u001F\u007F-\u009F]/g;

function sanitizeNote(text: string): string {
  return text.replace(CONTROL_CHARS, '').slice(0, NOTE_LIMIT).trim();
}

/** One proposal-shaped block as the display-side parser sees it. */
export interface ParsedProposal {
  path: string;
  /** The raw JSON value under `proposed` (null when absent), unvalidated. */
  proposed: unknown;
  reason: string;
}

/** Extract proposal-shaped fenced JSON blocks, mirroring the core parser's
 * semantics for display purposes. Pure, bounded, never throws: malformed or
 * injected content yields nothing rather than an error surface. */
export function parseProposalBlocks(text: string): ParsedProposal[] {
  const proposals: ParsedProposal[] = [];
  const lines = text.split(/\r?\n/);
  let i = 0;
  while (i < lines.length && proposals.length < MAX_PROPOSALS_PER_REPLY) {
    const trimmed = lines[i].trim();
    if (!(trimmed.startsWith('```json') || trimmed.startsWith('```proposal'))) {
      i += 1;
      continue;
    }
    let body = '';
    let j = i + 1;
    while (j < lines.length && !lines[j].trim().startsWith('```')) {
      body += lines[j] + '\n';
      j += 1;
    }
    // Mirror the core parser's consumed region: past the closing fence (or the end).
    i = j + 1;
    let parsed: unknown;
    try {
      parsed = JSON.parse(body.trim());
    } catch {
      continue; // Not valid JSON — skip, never an error surface.
    }
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) continue;
    const obj = parsed as Record<string, unknown>;
    if (typeof obj.path !== 'string') continue; // No string path: not a proposal shape.
    proposals.push({
      path: sanitizeNote(obj.path),
      proposed: obj.proposed ?? null,
      reason: typeof obj.reason === 'string' ? sanitizeNote(obj.reason) : ''
    });
  }
  return proposals;
}

/** One review row: the backend-validated DTO plus this row's apply lifecycle. */
export interface ProposalRow {
  dto: AiProposalDto;
  status: 'review' | 'saving' | 'saved' | 'failed';
  /** The refusal message when `status` is 'failed'; null otherwise. */
  error: string | null;
}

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

export const reduceProposals = (s: AssistantState, dtos: AiProposalDto[]): AssistantState => ({
  ...s,
  proposals: dtos.map((dto) => ({ dto, status: 'review', error: null })),
  proposalsError: null
});

export const reduceProposalsFailure = (s: AssistantState, message: string): AssistantState => ({
  ...s,
  proposalsError: message
});

/** Dismiss removes the row from review entirely — a pure display decision. */
export const reduceProposalDismiss = (s: AssistantState, index: number): AssistantState => ({
  ...s,
  proposals: s.proposals.filter((_, i) => i !== index)
});

/** Mark one row's apply outcome; `saving` is the transient in-flight status. */
export const reduceProposalSaving = (s: AssistantState, index: number): AssistantState => ({
  ...s,
  proposals: s.proposals.map((row, i) => (i === index ? { ...row, status: 'saving', error: null } : row))
});

export const reduceProposalResult = (
  s: AssistantState,
  index: number,
  saved: boolean,
  error: string | null = null
): AssistantState => ({
  ...s,
  proposals: s.proposals.map((row, i) =>
    i === index ? { ...row, status: saved ? 'saved' : 'failed', error } : row
  )
});

function createAssistant() {
  const { subscribe, set, update } = writable<AssistantState>(initialState());
  // Local mirror of the latest state so methods can read rows without a race.
  let snapshot: AssistantState = initialState();
  subscribe((s) => {
    snapshot = s;
  });
  // One turn at a time: the backend bounds each request by a wall-clock timeout,
  // so overlapping sends would only confuse the transcript.
  let busy = false;

  // Proposal review helpers (issue 107). Declared outside the returned object so
  // `send` can trigger a review of every successful reply through the same path.

  /** Turn the proposal blocks in one reply into review rows. Display-side detection
   * first (mirror of the core parser): a reply with nothing proposal-shaped never
   * costs a backend round-trip. Validation itself is the backend's, always. */
  async function reviewProposals(replyText: string): Promise<void> {
    if (parseProposalBlocks(replyText).length === 0) {
      update((s) => reduceProposals(s, []));
      return;
    }
    try {
      const dtos = await checkAssistantProposals(replyText);
      update((s) => reduceProposals(s, dtos));
    } catch (e) {
      update((s) => reduceProposalsFailure(s, messageOf(e)));
    }
  }

  /** Apply ONE reviewed row through the approval gate. Invalid rows and repeat
   * clicks are no-ops; a drift refusal from the backend lands as a failed row with
   * its message. Returns whether an apply was actually attempted. */
  async function approveProposal(index: number): Promise<boolean> {
    const row = snapshot.proposals[index];
    if (row === undefined || row.status === 'saving' || row.status === 'saved') return false;
    if (!row.dto.valid || row.dto.proposedValue === null) return false;
    update((s) => reduceProposalSaving(s, index));
    try {
      await applyApprovedProposal(row.dto.path, row.dto.proposedValue, row.dto.currentValue);
      update((s) => reduceProposalResult(s, index, true));
      return true;
    } catch (e) {
      update((s) => reduceProposalResult(s, index, false, messageOf(e)));
      return false;
    }
  }

  /** Remove one row from review without applying anything. */
  function dismissProposal(index: number): void {
    update((s) => reduceProposalDismiss(s, index));
  }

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
        if (outcome.status === 'ok') void reviewProposals(outcome.data.reply);
      } finally {
        busy = false;
      }
      return true;
    },
    reviewProposals,
    approveProposal,
    dismissProposal
  };
}

export const assistant = createAssistant();