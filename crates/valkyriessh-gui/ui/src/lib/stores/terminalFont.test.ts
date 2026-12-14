import { describe, expect, it } from 'vitest';
import {
  clampFontSize,
  DEFAULT_MONO_CHAIN,
  DEFAULT_TERMINAL_FONT_SIZE,
  resolveTerminalFontFamily,
  sanitizeFontFamily
} from './terminalFont';

describe('terminalFont', () => {
  it('clamps font size between 10 and 24 with default 13', () => {
    expect(clampFontSize(undefined)).toBe(DEFAULT_TERMINAL_FONT_SIZE);
    expect(clampFontSize(4)).toBe(10);
    expect(clampFontSize(40)).toBe(24);
    expect(clampFontSize(15.6)).toBe(16);
  });

  it('prepends custom font family ahead of Nerd Font fallback chain', () => {
    expect(resolveTerminalFontFamily('')).toBe(DEFAULT_MONO_CHAIN);
    expect(resolveTerminalFontFamily('JetBrains Mono')).toBe(
      `"JetBrains Mono", ${DEFAULT_MONO_CHAIN}`
    );
    expect(sanitizeFontFamily('Fira Code;\n}')).toBe('Fira Code');
  });
});
