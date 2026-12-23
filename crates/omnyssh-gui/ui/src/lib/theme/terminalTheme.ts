// xterm renders outside the DOM/CSS-variable system, so its colours can't be CSS
// tokens — they're derived here from the brandbook's ink/paper language (§5.1) and
// pushed to every live terminal on theme toggle. Background/foreground/cursor mirror
// the `--surface`/`--text`/`--accent` tokens; the 16 ANSI colours are the terminal's
// content palette (what remote programs emit), reusing the app's server-state colours
// for red/green/yellow and cool blue/violet accents to stay on the monochrome brand
// tone. Both maps are tuned for AA-legible reading on their surface.
import type { ITheme } from '@xterm/xterm';
import type { Theme } from '$lib/stores/theme';

const dark: ITheme = {
  background: '#212121', // --surface (dark)
  foreground: '#e4e7ec', // paper, softened for sustained reading
  cursor: '#ffffff', // --accent (dark)
  cursorAccent: '#212121',
  selectionBackground: 'rgba(255, 255, 255, 0.18)',
  black: '#3a3f45',
  red: '#f07777', // --status-crit (dark)
  green: '#5fd08a', // --status-ok (dark)
  yellow: '#e8c15a', // --status-warn (dark)
  blue: '#7aa2f7',
  magenta: '#bb9af7',
  cyan: '#7dcfff',
  white: '#c8ccd4',
  brightBlack: '#5b6066', // graphite
  brightRed: '#ff8f8f',
  brightGreen: '#7fe0a3',
  brightYellow: '#f0d178',
  brightBlue: '#9ab8ff',
  brightMagenta: '#d0b8ff',
  brightCyan: '#9ee0ff',
  brightWhite: '#ffffff'
};

const light: ITheme = {
  background: '#ffffff', // --surface (light)
  foreground: '#212121', // ink
  cursor: '#212121', // --accent (light)
  cursorAccent: '#ffffff',
  selectionBackground: 'rgba(33, 33, 33, 0.15)',
  black: '#212121',
  red: '#c0392b', // --status-crit (light)
  green: '#1e824c', // --status-ok (light)
  yellow: '#b7791f', // --status-warn (light)
  blue: '#2f6feb',
  magenta: '#8250df',
  cyan: '#1b7c83',
  white: '#aeb7c2', // mist
  brightBlack: '#5b6066', // graphite
  brightRed: '#d64545',
  brightGreen: '#2a9d5c',
  brightYellow: '#c88a2a',
  brightBlue: '#4785ff',
  brightMagenta: '#9a5cf0',
  brightCyan: '#2596a0',
  brightWhite: '#212121'
};

const THEMES: Record<Theme, ITheme> = { dark, light };

/** The xterm theme object for the app theme; applied to every open terminal on toggle. */
export function xtermTheme(theme: Theme): ITheme {
  return THEMES[theme];
}

// Colour schemes the user can pick for the terminal (Settings → Appearance). A picked
// scheme is used whatever the app theme; 'default' follows the app theme as above. Each
// starts from the dark or light palette so all 16 ANSI colours stay readable on it, and
// overrides the surfaces that give the scheme its character.
const SCHEMES = {
  green: {
    label: 'Green on black',
    theme: {
      ...dark,
      background: '#000000',
      foreground: '#33ff66',
      cursor: '#33ff66',
      cursorAccent: '#000000',
      selectionBackground: 'rgba(51, 255, 102, 0.28)',
      green: '#33ff66',
      brightGreen: '#80ff9f'
    }
  },
  amber: {
    label: 'Amber on black',
    theme: {
      ...dark,
      background: '#0d0800',
      foreground: '#ffb000',
      cursor: '#ffb000',
      cursorAccent: '#0d0800',
      selectionBackground: 'rgba(255, 176, 0, 0.28)',
      yellow: '#ffb000',
      brightYellow: '#ffcc55'
    }
  },
  midnight: {
    label: 'Midnight',
    theme: {
      ...dark,
      background: '#0f1b2d',
      foreground: '#d6e2f0',
      cursor: '#7aa2f7',
      cursorAccent: '#0f1b2d',
      selectionBackground: 'rgba(122, 162, 247, 0.3)',
      black: '#24344d',
      brightBlack: '#6b7d99'
    }
  },
  paper: {
    label: 'Paper',
    theme: {
      ...light,
      background: '#f7f3e8',
      foreground: '#2b2b2b',
      cursor: '#2b2b2b',
      cursorAccent: '#f7f3e8',
      selectionBackground: 'rgba(43, 43, 43, 0.15)'
    }
  },
  contrast: {
    label: 'High contrast',
    theme: {
      ...dark,
      background: '#000000',
      foreground: '#ffffff',
      cursor: '#ffff00',
      cursorAccent: '#000000',
      selectionBackground: 'rgba(255, 255, 0, 0.35)',
      white: '#e6e6e6',
      brightBlack: '#8a8a8a'
    }
  }
} satisfies Record<string, { label: string; theme: ITheme }>;

export type TerminalScheme = 'default' | keyof typeof SCHEMES;

/** Every choice Settings offers, 'default' first, with its label. */
export const TERMINAL_SCHEMES: ReadonlyArray<{ id: TerminalScheme; label: string }> = [
  { id: 'default', label: 'Default' },
  ...(Object.keys(SCHEMES) as Array<keyof typeof SCHEMES>).map((id) => ({
    id,
    label: SCHEMES[id].label
  }))
];

/** True for a value that names a scheme, so a stored or typed value can be trusted. */
export function isTerminalScheme(value: unknown): value is TerminalScheme {
  return value === 'default' || (typeof value === 'string' && Object.hasOwn(SCHEMES, value));
}

/** The xterm theme a terminal should use: the picked scheme, or for 'default' (or
 *  anything unrecognised) the one matching the app theme. */
export function terminalColors(scheme: unknown, theme: Theme): ITheme {
  return isTerminalScheme(scheme) && scheme !== 'default'
    ? SCHEMES[scheme].theme
    : xtermTheme(theme);
}
