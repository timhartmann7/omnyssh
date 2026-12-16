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

  it('saveAiProviderSettings maps to ai_save_config with camelCase arguments', async () => {
    invoke.mockResolvedValue({ enabled: false, endpointLoopback: true, privacyWarning: null, capabilities: null });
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
});
