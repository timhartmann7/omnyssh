import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import type { AiHealthDto } from '#lib/bindings';

// Fake the IPC wrappers so the assistant store's transitions are asserted without
// a Tauri runtime — same pattern as commands.test.ts (fresh module per test).
const getAiHealth = vi.fn();
const askAssistant = vi.fn();
vi.mock('#lib/ipc/commands', () => ({ getAiHealth, askAssistant }));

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
      messages: [{ role: 'user', text: 'hi' }]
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