import { describe, expect, it } from 'vitest';
import { isTerminalScheme, terminalColors, TERMINAL_SCHEMES, xtermTheme } from './terminalTheme';

// The xterm theme is derived from the brandbook tokens and pushed to every live
// terminal on toggle (tech-gui.md §5.1). Light and dark must differ on the surfaces
// a toggle re-paints, and both must define the full colour set xterm renders from —
// otherwise a toggle would leave a terminal half-themed.
const ANSI = [
  'black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white',
  'brightBlack', 'brightRed', 'brightGreen', 'brightYellow', 'brightBlue',
  'brightMagenta', 'brightCyan', 'brightWhite'
] as const;

describe('xtermTheme', () => {
  it('light and dark differ on the load-bearing surfaces', () => {
    const light = xtermTheme('light');
    const dark = xtermTheme('dark');
    expect(dark.background).not.toBe(light.background);
    expect(dark.foreground).not.toBe(light.foreground);
    expect(dark.cursor).not.toBe(light.cursor);
  });

  it('both themes define background, foreground, cursor and all 16 ANSI colours', () => {
    for (const theme of [xtermTheme('light'), xtermTheme('dark')]) {
      expect(theme.background).toBeTruthy();
      expect(theme.foreground).toBeTruthy();
      expect(theme.cursor).toBeTruthy();
      for (const name of ANSI) expect(theme[name], `missing ${name}`).toBeTruthy();
    }
  });
});

// WCAG relative luminance of a #rrggbb colour, for the readability check below.
function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

describe('terminal colour schemes', () => {
  it('offers Default first, then the named schemes including green on black', () => {
    expect(TERMINAL_SCHEMES[0]).toEqual({ id: 'default', label: 'Default' });
    expect(TERMINAL_SCHEMES.map((s) => s.label)).toContain('Green on black');
  });

  it('Default follows the app theme', () => {
    expect(terminalColors('default', 'dark')).toBe(xtermTheme('dark'));
    expect(terminalColors('default', 'light')).toBe(xtermTheme('light'));
  });

  it('a picked scheme is the same in light and dark', () => {
    for (const { id } of TERMINAL_SCHEMES.filter((s) => s.id !== 'default')) {
      expect(terminalColors(id, 'light')).toBe(terminalColors(id, 'dark'));
    }
    expect(terminalColors('green', 'light').background).toBe('#000000');
    expect(terminalColors('green', 'light').foreground).toBe('#33ff66');
  });

  it('an unknown or junk scheme falls back to the app theme', () => {
    for (const junk of ['nope', '', null, undefined, 42, 'toString', '__proto__']) {
      expect(isTerminalScheme(junk)).toBe(false);
      expect(terminalColors(junk, 'light')).toBe(xtermTheme('light'));
    }
  });

  it('every scheme defines every colour and has readable text', () => {
    for (const { id } of TERMINAL_SCHEMES) {
      for (const appTheme of ['light', 'dark'] as const) {
        const t = terminalColors(id, appTheme);
        expect(t.cursor, `${id} cursor`).toBeTruthy();
        for (const name of ANSI) expect(t[name], `${id} missing ${name}`).toBeTruthy();
        // WCAG AA for body text.
        expect(contrast(t.foreground!, t.background!), `${id} text contrast`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });
});
