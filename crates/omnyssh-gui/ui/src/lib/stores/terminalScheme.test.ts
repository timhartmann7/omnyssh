// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

// A fake Tauri store: Vitest has no runtime. A fresh module per test resets the
// singleton's `interacted` flag.
const backend = { get: vi.fn(), set: vi.fn(), save: vi.fn() };
vi.mock('@tauri-apps/plugin-store', () => ({ load: vi.fn(async () => backend) }));

async function fresh() {
  vi.resetModules();
  return (await import('./terminalScheme')).terminalScheme;
}

describe('terminalScheme persistence', () => {
  beforeEach(() => {
    localStorage.clear();
    backend.get.mockReset();
    backend.set.mockReset().mockResolvedValue(undefined);
    backend.save.mockReset().mockResolvedValue(undefined);
  });

  it('defaults to following the app theme', async () => {
    expect(get(await fresh())).toBe('default');
  });

  it('starts from the localStorage mirror, ignoring an unknown value', async () => {
    localStorage.setItem('omnyssh-terminal-scheme', 'green');
    expect(get(await fresh())).toBe('green');
    localStorage.setItem('omnyssh-terminal-scheme', 'no-such-scheme');
    expect(get(await fresh())).toBe('default');
  });

  it('writes the canonical store and the mirror on a user choice', async () => {
    const scheme = await fresh();
    scheme.set('amber');
    expect(get(scheme)).toBe('amber');
    expect(localStorage.getItem('omnyssh-terminal-scheme')).toBe('amber');
    await vi.waitFor(() => {
      expect(backend.set).toHaveBeenCalledWith('terminalScheme', 'amber');
      expect(backend.save).toHaveBeenCalled();
    });
  });

  it('hydrate applies the saved value and refreshes the mirror', async () => {
    backend.get.mockResolvedValue('paper');
    const scheme = await fresh();
    await scheme.hydrate();
    expect(get(scheme)).toBe('paper');
    expect(localStorage.getItem('omnyssh-terminal-scheme')).toBe('paper');
  });

  it('hydrate falls back to default for a corrupt saved value', async () => {
    localStorage.setItem('omnyssh-terminal-scheme', 'green');
    backend.get.mockResolvedValue('toString');
    const scheme = await fresh();
    await scheme.hydrate();
    expect(get(scheme)).toBe('default');
  });

  it('hydrate does not clobber a fresh user choice', async () => {
    backend.get.mockResolvedValue('paper');
    const scheme = await fresh();
    scheme.set('green');
    await scheme.hydrate();
    expect(get(scheme)).toBe('green');
  });
});
