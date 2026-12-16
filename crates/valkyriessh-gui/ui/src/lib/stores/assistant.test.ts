import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import type { AiHealthDto, AiProposalDto } from '#lib/bindings';

// Fake the IPC wrappers so the assistant store's transitions are asserted without
// a Tauri runtime — same pattern as commands.test.ts (fresh module per test).
const getAiHealth = vi.fn();
const askAssistant = vi.fn();
const getAiDiagnostics = vi.fn();
const saveAiProviderSettings = vi.fn();
const checkAssistantProposals = vi.fn();
const applyApprovedProposal = vi.fn();
vi.mock('#lib/ipc/commands', () => ({
  getAiHealth,
  askAssistant,
  getAiDiagnostics,
  saveAiProviderSettings,
  checkAssistantProposals,
  applyApprovedProposal
}));

async function fresh() {
  vi.resetModules();
  return await import('./assistant');
}

function health(overrides: Partial<AiHealthDto> = {}): AiHealthDto {
  return {
    enabled: true,
    endpointLoopback: true,
    privacyWarning: null,
    capabilities: { chat: true, timeoutSecs: 60, maxOutputTokens: 1024 },
    // Issue #148 re-seed fields ride along on every health snapshot.
    endpointDisplay: 'http://127.0.0.1:8080/v1',
    model: 'llama3',
    ...overrides
  };
}

describe('isUsable — mirrors the foundation\'s configured predicate', () => {
  it('is false before the first health fetch', async () => {
    const { isUsable } = await fresh();
    expect(isUsable(null)).toBe(false);
  });

  it('is false while [ai] is disabled, even with capabilities present', async () => {
    const { isUsable } = await fresh();
    expect(isUsable(health({ enabled: false }))).toBe(false);
  });

  it('is false when enabled but no model is configured (capabilities null)', async () => {
    const { isUsable } = await fresh();
    expect(isUsable(health({ capabilities: null }))).toBe(false);
  });

  it('is true only when enabled and a provider exists', async () => {
    const { isUsable } = await fresh();
    expect(isUsable(health())).toBe(true);
  });
});

describe('assistant store lifecycle', () => {
  beforeEach(() => {
    getAiHealth.mockReset();
    askAssistant.mockReset();
    getAiDiagnostics.mockReset();
    saveAiProviderSettings.mockReset();
  });

  it('refreshHealth stores the snapshot and clears a previous fetch error', async () => {
    const { assistant } = await fresh();
    getAiHealth.mockResolvedValue(health({ privacyWarning: 'Endpoint is not loopback.' }));
    await assistant.refreshHealth();
    expect(get(assistant).health).toEqual(health({ privacyWarning: 'Endpoint is not loopback.' }));
    expect(get(assistant).healthError).toBeNull();
  });

  it('refreshHealth records the failure message when the command errors', async () => {
    const { assistant } = await fresh();
    getAiHealth.mockRejectedValue(new Error('config broken'));
    await assistant.refreshHealth();
    expect(get(assistant).healthError).toBe('config broken');
  });

  it('send ignores empty input and never reaches the backend', async () => {
    const { assistant } = await fresh();
    await expect(assistant.send('   ')).resolves.toBe(false);
    expect(askAssistant).not.toHaveBeenCalled();
    expect(get(assistant).messages).toEqual([]);
  });

  it('a successful turn appends user + assistant messages with the model', async () => {
    const { assistant } = await fresh();
    askAssistant.mockResolvedValue({ status: 'ok', data: { reply: 'Use id_file.', model: 'gpt-x' } });
    await assistant.send('how do keys work?');
    expect(get(assistant)).toMatchObject({
      pending: false,
      failure: null,
      messages: [
        { role: 'user', text: 'how do keys work?' },
        { role: 'assistant', text: 'Use id_file.', model: 'gpt-x' }
      ]
    });
  });

  it('a typed refusal lands in failure with its kind intact — never string-matched', async () => {
    const { assistant } = await fresh();
    askAssistant.mockResolvedValue({
      status: 'error',
      error: { kind: 'disabled', message: 'The AI assistant is disabled.' }
    });
    await assistant.send('hello');
    const s = get(assistant);
    expect(s.pending).toBe(false);
    expect(s.failure).toEqual({ kind: 'disabled', message: 'The AI assistant is disabled.' });
    // The user turn stays visible so the transcript shows what was refused.
    expect(s.messages.map((m) => m.role)).toEqual(['user']);
  });

  it('a concurrent send while one is pending is dropped, not queued', async () => {
    const { assistant } = await fresh();
    let release: ((v: unknown) => void) | undefined;
    askAssistant.mockImplementation(
      () => new Promise((resolve) => {
        release = resolve;
      })
    );
    const first = assistant.send('one');
    await Promise.resolve(); // let the store flip `pending`
    expect(get(assistant).pending).toBe(true);
    await expect(assistant.send('two')).resolves.toBe(false);
    release?.({ status: 'ok', data: { reply: 'r', model: 'm' } });
    await first;
    expect(get(assistant).messages.map((m) => m.text)).toEqual(['one', 'r']);
  });

  it('clearMessages drops the transcript but keeps health', async () => {
    const { assistant } = await fresh();
    getAiHealth.mockResolvedValue(health());
    askAssistant.mockResolvedValue({ status: 'ok', data: { reply: 'r', model: 'm' } });
    await assistant.refreshHealth();
    await assistant.send('hi');
    assistant.clearMessages();
    const s = get(assistant);
    expect(s.messages).toEqual([]);
    expect(s.health).not.toBeNull();
    expect(s.failure).toBeNull();
  });
});

describe('pure reducers', () => {
  it('reduceChatStart trims nothing, flags pending, and clears the last failure', async () => {
    const { initialState, reduceChatStart } = await fresh();
    const s = reduceChatStart({ ...initialState(), failure: { kind: 'provider', message: 'x' } }, 'hi');
    expect(s).toEqual({
      health: null,
      healthError: null,
      pending: true,
      failure: null,
      messages: [{ role: 'user', text: 'hi' }],
      diagnostics: null,
      diagnosticsError: null,
      proposals: [],
      proposalsError: null
    });
  });

  it('reduceChatSuccess clears pending and failure, appending the reply', async () => {
    const { initialState, reduceChatStart, reduceChatSuccess } = await fresh();
    const started = reduceChatStart(initialState(), 'q');
    const done = reduceChatSuccess(started, { status: 'ok', data: { reply: 'a', model: 'm' } });
    expect(done.pending).toBe(false);
    expect(done.messages.map((msg) => msg.role)).toEqual(['user', 'assistant']);
  });
});

// Issue 107 provider controls: deterministic help + settings persistence ride the
// same store, so their transitions are asserted with the same fake-IPC pattern.
describe('issue 107 provider controls — diagnostics and settings', () => {
  beforeEach(() => {
    getAiHealth.mockReset();
    askAssistant.mockReset();
    getAiDiagnostics.mockReset();
    saveAiProviderSettings.mockReset();
  });

  it('refreshDiagnostics stores the deterministic checks and clears a previous error', async () => {
    const { assistant } = await fresh();
    getAiDiagnostics.mockResolvedValue({
      sshAvailable: true,
      agentAvailable: false,
      configOk: true,
      configError: null
    });
    await assistant.refreshDiagnostics();
    expect(get(assistant).diagnostics).toEqual({
      sshAvailable: true,
      agentAvailable: false,
      configOk: true,
      configError: null
    });
    expect(get(assistant).diagnosticsError).toBeNull();
  });

  it('refreshDiagnostics records the failure message when the command errors', async () => {
    const { assistant } = await fresh();
    getAiDiagnostics.mockRejectedValue(new Error('checks unavailable'));
    await assistant.refreshDiagnostics();
    expect(get(assistant).diagnosticsError).toBe('checks unavailable');
  });

  it('the health snapshot exposes the re-seed fields for the reopened panel (#148)', async () => {
    const { assistant } = await fresh();
    getAiHealth.mockResolvedValue(
      health({ endpointDisplay: 'http://127.0.0.1:9090/v1', model: 'mistral' })
    );
    await assistant.refreshHealth();
    expect(get(assistant).health?.endpointDisplay).toBe('http://127.0.0.1:9090/v1');
    expect(get(assistant).health?.model).toBe('mistral');
  });

  it('saveProviderSettings persists through the wrapper and folds the health snapshot in', async () => {
    const { assistant } = await fresh();
    const savedHealth = health({ enabled: false, capabilities: null });
    saveAiProviderSettings.mockResolvedValue(savedHealth);
    const returned = await assistant.saveProviderSettings(false, 'http://127.0.0.1:8080/v1', '', 30, 2048);
    expect(returned).toEqual(savedHealth);
    expect(saveAiProviderSettings).toHaveBeenCalledWith(
      false,
      'http://127.0.0.1:8080/v1',
      '',
      30,
      2048
    );
    expect(get(assistant).health).toEqual(savedHealth);
    expect(get(assistant).healthError).toBeNull();
  });

  it('saveProviderSettings rejects with the backend message and leaves health untouched', async () => {
    const { assistant } = await fresh();
    getAiHealth.mockResolvedValue(health());
    await assistant.refreshHealth();
    saveAiProviderSettings.mockRejectedValue(new Error('failed to save AI settings: disk full'));
    await expect(
      assistant.saveProviderSettings(true, 'ftp://x/v1', 'm', 30, 512)
    ).rejects.toThrow('failed to save AI settings: disk full');
    // The failed save must not pretend the config changed.
    expect(get(assistant).health).toEqual(health());
  });
});

// Issue 107 proposal review rows: display-side block parser, pure row reducers,
// and the per-change approval lifecycle — all asserted without a Tauri runtime.
function proposalDto(overrides: Partial<AiProposalDto> = {}): AiProposalDto {
  return {
    path: 'server.port',
    currentValue: '22',
    proposedValue: '2222',
    reason: 'avoid conflicts with the running service',
    risk: 'low',
    valid: true,
    rejection: null,
    ...overrides
  };
}

describe('parseProposalBlocks — display mirror of the core parser', () => {
  it('parses a fenced json block into path/proposed/reason', async () => {
    const { parseProposalBlocks } = await fresh();
    const text = [
      'Sure — here is the change:',
      '```json',
      '{"path": "server.port", "proposed": 2222, "reason": "avoid conflicts"}',
      '```',
      'Let me know if you want it.'
    ].join('\n');
    expect(parseProposalBlocks(text)).toEqual([
      { path: 'server.port', proposed: 2222, reason: 'avoid conflicts' }
    ]);
  });

  it('accepts the proposal fence alias alongside json fences', async () => {
    const { parseProposalBlocks } = await fresh();
    const text = '```proposal\n{"path": "log.level", "proposed": "debug"}\n```';
    expect(parseProposalBlocks(text)).toEqual([
      { path: 'log.level', proposed: 'debug', reason: '' }
    ]);
  });

  it('skips blocks that are not proposal-shaped, including invalid JSON', async () => {
    const { parseProposalBlocks } = await fresh();
    const text = [
      '```json',
      '[1, 2, 3]', // an array is not a proposal object
      '```',
      '```json',
      '{"reason": "no path field"}',
      '```',
      '```json',
      '"just a string"',
      '```',
      '```json',
      '{not valid json,}',
      '```'
    ].join('\n');
    expect(parseProposalBlocks(text)).toEqual([]);
  });

  it('strips control characters and caps notes at the core parser limit', async () => {
    const { parseProposalBlocks } = await fresh();
    const dirtyPath = '\u0007' + 'server.\u001bport';
    const longReason = '\u0001\u007f' + 'a'.repeat(300);
    const text = '```json\n' + JSON.stringify({ path: dirtyPath, reason: longReason }) + '\n```';
    const [row] = parseProposalBlocks(text);
    expect(row.path).toBe('server.port');
    expect(row.reason).toHaveLength(240);
    // No C0/C1/DEL control character survives sanitisation.
    expect(/[\u0000-\u001f\u007f-\u009f]/.test(row.reason)).toBe(false);
  });

  it('caps collection at twenty proposal blocks per reply', async () => {
    const { parseProposalBlocks } = await fresh();
    const blocks = Array.from({ length: 25 }, (_, i) => '```json\n{"path": "k.' + i + '"}\n```');
    const rows = parseProposalBlocks(blocks.join('\n'));
    expect(rows).toHaveLength(20);
    expect(rows.map((r) => r.path)).toEqual(Array.from({ length: 20 }, (_, i) => 'k.' + i));
  });

  it('returns nothing for prose with no fences — never an error surface', async () => {
    const { parseProposalBlocks } = await fresh();
    expect(parseProposalBlocks('No changes here, just prose.')).toEqual([]);
    expect(parseProposalBlocks('')).toEqual([]);
  });
});

describe('issue 107 proposal reducers and approval lifecycle', () => {
  beforeEach(() => {
    askAssistant.mockReset();
    checkAssistantProposals.mockReset();
    applyApprovedProposal.mockReset();
  });

  it('reduceProposalDismiss removes exactly the dismissed row', async () => {
    const { initialState, reduceProposals, reduceProposalDismiss } = await fresh();
    const s = reduceProposals(initialState(), [proposalDto({ path: 'a.x' }), proposalDto({ path: 'b.y' })]);
    const after = reduceProposalDismiss(s, 0);
    expect(after.proposals.map((row) => row.dto.path)).toEqual(['b.y']);
  });

  it('reduceProposalSaving marks the in-flight row only', async () => {
    const { initialState, reduceProposals, reduceProposalSaving } = await fresh();
    const s = reduceProposalSaving(
      reduceProposals(initialState(), [proposalDto({ path: 'a.x' }), proposalDto({ path: 'b.y' })]),
      1
    );
    expect(s.proposals.map((row) => row.status)).toEqual(['review', 'saving']);
    expect(s.proposals[1].error).toBeNull();
  });

  it('reduceProposalResult lands saved and failed with the refusal message', async () => {
    const { initialState, reduceProposals, reduceProposalSaving, reduceProposalResult } = await fresh();
    let s = reduceProposals(initialState(), [proposalDto({ path: 'a.x' })]);
    s = reduceProposalResult(reduceProposalSaving(s, 0), 0, true);
    expect(s.proposals[0]).toMatchObject({ status: 'saved', error: null });
    s = reduceProposalResult(
      reduceProposalSaving(s, 0),
      0,
      false,
      'the current value changed since review'
    );
    expect(s.proposals[0]).toMatchObject({ status: 'failed', error: 'the current value changed since review' });
  });

  it('a successful reply auto-triggers the backend proposal check; rows land as review', async () => {
    const { assistant } = await fresh();
    const reply = 'Change:\n```json\n{"path": "server.port", "proposed": 2222}\n```\n';
    askAssistant.mockResolvedValue({ status: 'ok', data: { reply, model: 'gpt-x' } });
    checkAssistantProposals.mockResolvedValue([proposalDto()]);
    await assistant.send('apply it');
    await new Promise((resolve) => setTimeout(resolve, 0)); // let the fire-and-forget review run
    expect(checkAssistantProposals).toHaveBeenCalledWith(reply);
    const s = get(assistant);
    expect(s.proposals).toHaveLength(1);
    expect(s.proposals[0]).toMatchObject({ status: 'review', error: null });
  });

  it('a reply without proposal-shaped blocks never costs a backend round-trip', async () => {
    const { assistant } = await fresh();
    askAssistant.mockResolvedValue({ status: 'ok', data: { reply: 'No changes needed.', model: 'gpt-x' } });
    await assistant.send('hello');
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(checkAssistantProposals).not.toHaveBeenCalled();
    expect(get(assistant).proposals).toEqual([]);
  });

  it('a failed proposal check surfaces the backend message in proposalsError', async () => {
    const { assistant } = await fresh();
    checkAssistantProposals.mockRejectedValue(new Error('reply exceeded limits'));
    await assistant.reviewProposals('```json\n{"path": "server.port"}\n```');
    expect(get(assistant).proposalsError).toBe('reply exceeded limits');
  });

  it('approveProposal applies one row with the review-time value and lands saved', async () => {
    const { assistant } = await fresh();
    checkAssistantProposals.mockResolvedValue([proposalDto()]);
    applyApprovedProposal.mockResolvedValue({ path: 'server.port', saved: true });
    await assistant.reviewProposals('```json\n{"path": "server.port"}\n```');
    const attempted = await assistant.approveProposal(0);
    expect(attempted).toBe(true);
    expect(applyApprovedProposal).toHaveBeenCalledWith('server.port', '2222', '22');
    expect(get(assistant).proposals[0]).toMatchObject({ status: 'saved' });
  });

  it('a drift refusal from the backend lands as a failed row with its message', async () => {
    const { assistant } = await fresh();
    checkAssistantProposals.mockResolvedValue([proposalDto()]);
    applyApprovedProposal.mockRejectedValue(
      new Error('the current value changed since review — refusing the apply')
    );
    await assistant.reviewProposals('```json\n{"path": "server.port"}\n```');
    const attempted = await assistant.approveProposal(0);
    expect(attempted).toBe(false);
    const row = get(assistant).proposals[0];
    expect(row.status).toBe('failed');
    expect(row.error).toBe('the current value changed since review — refusing the apply');
  });

  it('an invalid proposal is never applied', async () => {
    const { assistant } = await fresh();
    checkAssistantProposals.mockResolvedValue([
      proposalDto({ valid: false, proposedValue: null, rejection: 'path outside the allowlist' })
    ]);
    applyApprovedProposal.mockResolvedValue({ path: 'server.port', saved: true });
    await assistant.reviewProposals('```json\n{"path": "server.port"}\n```');
    expect(await assistant.approveProposal(0)).toBe(false);
    expect(applyApprovedProposal).not.toHaveBeenCalled();
  });

  it('dismissProposal removes the row without applying anything', async () => {
    const { assistant } = await fresh();
    checkAssistantProposals.mockResolvedValue([proposalDto({ path: 'a.x' }), proposalDto({ path: 'b.y' })]);
    applyApprovedProposal.mockResolvedValue({ path: 'a.x', saved: true });
    await assistant.reviewProposals('```json\n{"path": "a.x"}\n```');
    assistant.dismissProposal(0);
    expect(get(assistant).proposals.map((row) => row.dto.path)).toEqual(['b.y']);
    expect(applyApprovedProposal).not.toHaveBeenCalled();
  });
});