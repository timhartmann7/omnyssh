// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

// A fake Tauri store: Vitest has no runtime. A fresh module per test resets the
// singleton's `interacted` flag.
const backend = { get: vi.fn(), set: vi.fn(), save: vi.fn() };
vi.mock('@tauri-apps/plugin-store', () => ({ load: vi.fn(async () => backend) }));

async function fresh() {
  vi.resetModules();
  return import('./terminalFontSize');
}

beforeEach(() => {
  localStorage.clear();
  backend.get.mockReset();
  backend.set.mockReset().mockResolvedValue(undefined);
  backend.save.mockReset().mockResolvedValue(undefined);
});

describe('clampFontSize', () => {
  it('accepts sizes in range and rounds them', async () => {
    const { clampFontSize } = await fresh();
    expect(clampFontSize(16)).toBe(16);
    expect(clampFontSize('18')).toBe(18);
    expect(clampFontSize(12.6)).toBe(13);
  });

  it('falls back to 13 for junk or out-of-range values', async () => {
    const { clampFontSize } = await fresh();
    for (const junk of ['abc', null, undefined, 0, -4, 7, 33, 500, Number.NaN]) {
      expect(clampFontSize(junk)).toBe(13);
    }
  });

  it('offers only sizes that survive the clamp', async () => {
    const { clampFontSize, FONT_SIZE_OPTIONS } = await fresh();
    for (const size of FONT_SIZE_OPTIONS) expect(clampFontSize(size)).toBe(size);
  });
});

describe('terminalFontSize persistence', () => {
  it('defaults to 13 with nothing saved', async () => {
    const { terminalFontSize } = await fresh();
    expect(get(terminalFontSize)).toBe(13);
  });

  it('starts from the localStorage mirror', async () => {
    localStorage.setItem('omnyssh-terminal-font-size', '16');
    const { terminalFontSize } = await fresh();
    expect(get(terminalFontSize)).toBe(16);
  });

  it('writes the canonical store and the mirror on a user choice', async () => {
    const { terminalFontSize } = await fresh();
    terminalFontSize.set(18);
    expect(get(terminalFontSize)).toBe(18);
    expect(localStorage.getItem('omnyssh-terminal-font-size')).toBe('18');
    await vi.waitFor(() => {
      expect(backend.set).toHaveBeenCalledWith('terminalFontSize', 18);
      expect(backend.save).toHaveBeenCalled();
    });
  });

  it('hydrate applies the saved value and refreshes the mirror', async () => {
    backend.get.mockResolvedValue(14);
    const { terminalFontSize } = await fresh();
    await terminalFontSize.hydrate();
    expect(get(terminalFontSize)).toBe(14);
    expect(localStorage.getItem('omnyssh-terminal-font-size')).toBe('14');
  });

  it('hydrate clamps a corrupt saved value', async () => {
    backend.get.mockResolvedValue(999);
    const { terminalFontSize } = await fresh();
    await terminalFontSize.hydrate();
    expect(get(terminalFontSize)).toBe(13);
  });

  it('hydrate does not clobber a fresh user choice', async () => {
    backend.get.mockResolvedValue(11);
    const { terminalFontSize } = await fresh();
    terminalFontSize.set(16);
    await terminalFontSize.hydrate();
    expect(get(terminalFontSize)).toBe(16);
  });
});
