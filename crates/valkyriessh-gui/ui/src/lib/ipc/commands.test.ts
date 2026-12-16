import { beforeEach, describe, expect, it, vi } from 'vitest';

// Fake the Tauri IPC layer so the wrapper mapping is asserted without a runtime.
// The real bindings module still loads — its event/window imports are inert outside
// Tauri, and only `invoke` is reached by the vault wrappers (commands.test pattern:
// fresh dynamic import per test so the mock factory sees initialized state).
const invoke = vi.fn();
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

async function fresh() {
  vi.resetModules();
  return await import('./commands');
}

describe('vault command wrappers', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  it('vault_state maps to the vault_state command with no arguments', async () => {
    invoke.mockResolvedValue({ exists: true, unlocked: false });
    const { vaultState } = await fresh();
    await expect(vaultState()).resolves.toEqual({ exists: true, unlocked: false });
    expect(invoke).toHaveBeenCalledWith('vault_state', undefined);
  });

  it('vault_unlock passes the master under its backend parameter name', async () => {
    invoke.mockResolvedValue({ exists: true, unlocked: true });
    const { vaultUnlock } = await fresh();
    await expect(vaultUnlock('long-enough-secret')).resolves.toEqual({
      exists: true,
      unlocked: true
    });
    expect(invoke).toHaveBeenCalledWith('vault_unlock', { master: 'long-enough-secret' });
  });

  it('vault_create maps to vault_create with the master argument', async () => {
    invoke.mockResolvedValue({ exists: true, unlocked: true });
    const { vaultCreate } = await fresh();
    await vaultCreate('long-enough-secret');
    expect(invoke).toHaveBeenCalledWith('vault_create', { master: 'long-enough-secret' });
  });

  it('vault_lock and vault_decline map to their commands', async () => {
    invoke.mockResolvedValue({ exists: true, unlocked: false });
    const { vaultLock, vaultDecline } = await fresh();
    await vaultLock();
    expect(invoke).toHaveBeenCalledWith('vault_lock', undefined);
    invoke.mockResolvedValue(undefined);
    await vaultDecline();
    expect(invoke).toHaveBeenCalledWith('vault_decline', undefined);
  });

  it('a backend string rejection surfaces as an Error carrying the message', async () => {
    invoke.mockRejectedValue('master password must be at least 8 characters');
    const { vaultCreate } = await fresh();
    await expect(vaultCreate('short')).rejects.toThrow(
      'master password must be at least 8 characters'
    );
  });
});

// Issue 107 provider controls: same fake-invoke pattern as the vault wrappers.
// The generated bindings wrap a resolved value as { status: "ok", data } and a
// rejected non-Error as { status: "error", error }, so the failure case below
// rejects with the backend's serialized CommandError shape.
describe('AI provider-control command wrappers (issue 107)', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  it('getAiHealth returns the snapshot unchanged, including the #148 re-seed fields', async () => {
    const snapshot = {
      enabled: true,
      endpointLoopback: true,
      privacyWarning: null,
      capabilities: { chat: true, timeoutSecs: 30, maxOutputTokens: 2048 },
      endpointDisplay: 'http://127.0.0.1:8080/v1',
      model: 'llama3'
    };
    // The generated binding wraps the resolved invoke value itself; mock the raw payload.
    invoke.mockResolvedValue(snapshot);
    const { getAiHealth } = await fresh();
    await expect(getAiHealth()).resolves.toEqual(snapshot);
  });

  it('saveAiProviderSettings maps to ai_save_config with camelCase arguments', async () => {
    invoke.mockResolvedValue({
      enabled: false,
      endpointLoopback: true,
      privacyWarning: null,
      capabilities: null,
      endpointDisplay: 'http://127.0.0.1:8080/v1',
      model: ''
    });
    const { saveAiProviderSettings } = await fresh();
    await saveAiProviderSettings(false, 'http://127.0.0.1:8080/v1', '', 30, 2048);
    expect(invoke).toHaveBeenCalledWith('ai_save_config', {
      enabled: false,
      endpoint: 'http://127.0.0.1:8080/v1',
      model: '',
      timeoutSecs: 30,
      maxTokens: 2048
    });
  });

  it('saveAiProviderSettings throws the backend CommandError message on failure', async () => {
    invoke.mockRejectedValue({ kind: 'invalidInput', message: 'Endpoint must be a non-empty http:// or https:// URL' });
    const { saveAiProviderSettings } = await fresh();
    await expect(
      saveAiProviderSettings(true, 'ftp://x/v1', 'm', 30, 512)
    ).rejects.toThrow('Endpoint must be a non-empty http:// or https:// URL');
  });

  it('testAiConnection maps to ai_test_connection and returns the probe outcome as-is', async () => {
    invoke.mockResolvedValue({ reachable: false, detail: 'connection refused' });
    const { testAiConnection } = await fresh();
    await expect(testAiConnection('http://127.0.0.1:9/v1', 'llama3', 30)).resolves.toEqual({
      reachable: false,
      detail: 'connection refused'
    });
    expect(invoke).toHaveBeenCalledWith('ai_test_connection', {
      endpoint: 'http://127.0.0.1:9/v1',
      model: 'llama3',
      timeoutSecs: 30
    });
  });

  it('getAiDiagnostics maps to ai_diagnostics with no arguments', async () => {
    invoke.mockResolvedValue({ sshAvailable: true, agentAvailable: false, configOk: true, configError: null });
    const { getAiDiagnostics } = await fresh();
    await expect(getAiDiagnostics()).resolves.toEqual({
      sshAvailable: true,
      agentAvailable: false,
      configOk: true,
      configError: null
    });
    expect(invoke).toHaveBeenCalledWith('ai_diagnostics');
  });

  it('saveAiApiKey maps to ai_set_api_key with the apiKey argument', async () => {
    invoke.mockResolvedValue(undefined);
    const { saveAiApiKey } = await fresh();
    await saveAiApiKey('sk-test-123');
    expect(invoke).toHaveBeenCalledWith('ai_set_api_key', { apiKey: 'sk-test-123' });
  });

  it('saveAiApiKey throws the backend CommandError message on failure', async () => {
    invoke.mockRejectedValue({ kind: 'invalidInput', message: 'API key must be a non-empty value without whitespace.' });
    const { saveAiApiKey } = await fresh();
    await expect(saveAiApiKey('  ')).rejects.toThrow('API key must be a non-empty value without whitespace.');
  });

  it('clearAiApiKey maps to ai_clear_api_key with no arguments', async () => {
    invoke.mockResolvedValue(undefined);
    const { clearAiApiKey } = await fresh();
    await clearAiApiKey();
    expect(invoke).toHaveBeenCalledWith('ai_clear_api_key');
  });

  it('getAiApiKeyConfigured maps to ai_api_key_configured and resolves yes/no only', async () => {
    invoke.mockResolvedValue(true);
    const { getAiApiKeyConfigured } = await fresh();
    await expect(getAiApiKeyConfigured()).resolves.toBe(true);
    expect(invoke).toHaveBeenCalledWith('ai_api_key_configured');
  });
});

describe('diagnostics command wrappers', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  const report = {
    hostName: 'web-01',
    durationMs: 812,
    stages: [
      {
        stage: 'dns',
        address: null,
        outcome: { ok: true, skippedReason: null, failureLabel: null, failureHint: null },
        elapsedMs: 12,
        detail: 'resolved 2 addresses'
      }
    ],
    verdictLabel: null,
    verdictHint: null,
    rttMs: 24,
    redactedText: 'web-01: all checks passed'
  };

  it('testConnection maps to test_connection with the host name and returns the report', async () => {
    invoke.mockResolvedValue(report);
    const { testConnection } = await fresh();
    await expect(testConnection('web-01')).resolves.toEqual(report);
    expect(invoke).toHaveBeenCalledWith('test_connection', { hostName: 'web-01' });
  });

  it('quickCheck maps to quick_check and returns the address probes', async () => {
    const probes = [
      {
        address: '203.0.113.10',
        dns: { ok: true, skippedReason: null, failureLabel: null, failureHint: null },
        resolved: ['203.0.113.10'],
        tcp: { ok: false, skippedReason: null, failureLabel: 'connection-refused', failureHint: 'Is the server running?' },
        elapsedMs: 31
      }
    ];
    invoke.mockResolvedValue(probes);
    const { quickCheck } = await fresh();
    await expect(quickCheck('web-01')).resolves.toEqual(probes);
    expect(invoke).toHaveBeenCalledWith('quick_check', { hostName: 'web-01' });
  });

  it('a structured error rejection surfaces as an Error carrying the message', async () => {
    // The generated binding returns { status: "error" } for non-Error rejections;
    // the wrapper must turn that back into a thrown Error with the backend's text.
    invoke.mockRejectedValue({ message: 'Unknown host "nope"' });
    const { testConnection, quickCheck } = await fresh();
    await expect(testConnection('nope')).rejects.toThrow('Unknown host "nope"');
    await expect(quickCheck('nope')).rejects.toThrow('Unknown host "nope"');
  });
});

describe('sync history command wrappers (issue 106)', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  it('listSyncHistory calls sync_history_list with no arguments', async () => {
    const generations = [
      { generationId: 'g1', createdAtMs: 1734432000000, hosts: 3, settings: 1, vaultRefs: null },
    ];
    invoke.mockResolvedValue(generations);
    const { listSyncHistory } = await fresh();
    await expect(listSyncHistory()).resolves.toEqual(generations);
    // No arguments at all — the generated binding omits the payload entirely.
    expect(invoke).toHaveBeenCalledWith('sync_history_list');
  });

  it('previewRestore passes id and key under their backend parameter names', async () => {
    const preview = { changes: [], conflictCount: 0, hasLocalChanges: false };
    invoke.mockResolvedValue(preview);
    const { previewRestore } = await fresh();
    await expect(previewRestore('g1', 'sesskey')).resolves.toEqual(preview);
    expect(invoke).toHaveBeenCalledWith('sync_history_preview', {
      generationId: 'g1',
      masterKey: 'sesskey'
    });
  });

  it('applyRestore passes confirmed through to the backend', async () => {
    const report = { applied: ['hosts'], skipped: [] };
    invoke.mockResolvedValue(report);
    const { applyRestore } = await fresh();
    await expect(applyRestore('g1', 'sesskey', true)).resolves.toEqual(report);
    expect(invoke).toHaveBeenCalledWith('sync_history_apply', {
      generationId: 'g1',
      masterKey: 'sesskey',
      confirmed: true
    });
  });

  it('a wrong-key rejection surfaces as an Error carrying the backend text', async () => {
    invoke.mockRejectedValue(
      "restore data could not be opened — the sync key is wrong or the stored generation is corrupted"
    );
    const { previewRestore } = await fresh();
    await expect(previewRestore('g1', 'wrong')).rejects.toThrow(/sync key is wrong/);
  });
});

// Issue 107 proposal review rows: same fake-invoke pattern as the wrappers above.
// The assertions pin the exact backend command names and argument casing so the
// generated bindings stay in sync with the Rust side.
describe('proposal command wrappers (issue 107)', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  const row = {
    path: 'server.port',
    currentValue: '22',
    proposedValue: '2222',
    reason: 'avoid conflicts',
    risk: 'low',
    valid: true,
    rejection: null
  };

  it('checkAssistantProposals maps to ai_check_proposals with replyText', async () => {
    invoke.mockResolvedValue([row]);
    const { checkAssistantProposals } = await fresh();
    await expect(checkAssistantProposals('Sure — here is a fence')).resolves.toEqual([row]);
    expect(invoke).toHaveBeenCalledWith('ai_check_proposals', { replyText: 'Sure — here is a fence' });
  });

  it('applyApprovedProposal maps to ai_apply_approved with path/proposedJson/expectedCurrent', async () => {
    invoke.mockResolvedValue({ path: 'server.port', saved: true });
    const { applyApprovedProposal } = await fresh();
    await expect(applyApprovedProposal('server.port', '2222', '22')).resolves.toEqual({
      path: 'server.port',
      saved: true
    });
    expect(invoke).toHaveBeenCalledWith('ai_apply_approved', {
      path: 'server.port',
      proposedJson: '2222',
      expectedCurrent: '22'
    });
  });

  it('a drift refusal from the backend surfaces as an Error carrying its message', async () => {
    // The generated binding returns { status: "error" } for non-Error rejections;
    // the wrapper must turn that back into a thrown Error with the backend's text.
    invoke.mockRejectedValue({ kind: 'invalidInput', message: 'the current value changed since review' });
    const { applyApprovedProposal, checkAssistantProposals } = await fresh();
    await expect(applyApprovedProposal('server.port', '2222', '22')).rejects.toThrow(
      'the current value changed since review'
    );
    await expect(checkAssistantProposals('r')).rejects.toThrow(
      'the current value changed since review'
    );
  });
});

describe('pushSync warning split (issue 122)', () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  it('a clean push resolves with pushed ids and empty warnings', async () => {
    invoke.mockResolvedValue({ pushed: ['hosts'], warnings: [], historyRecorded: true });
    const { pushSync } = await fresh();
    await expect(pushSync('key')).resolves.toEqual({ pushed: ['hosts'], warnings: [] });
  });

  it('a diverged-but-durable push surfaces warnings without throwing', async () => {
    invoke.mockResolvedValue({
      pushed: ['hosts'],
      warnings: ['restore point was not sealed'],
      historyRecorded: false
    });
    const { pushSync } = await fresh();
    await expect(pushSync('key')).resolves.toEqual({
      pushed: ['hosts'],
      warnings: ['restore point was not sealed']
    });
  });

  it('a backend failure still throws', async () => {
    invoke.mockRejectedValue(new Error('backend unreachable'));
    const { pushSync } = await fresh();
    await expect(pushSync('key')).rejects.toThrow('backend unreachable');
  });
});
