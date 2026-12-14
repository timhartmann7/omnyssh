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