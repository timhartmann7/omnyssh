import { describe, expect, it } from 'vitest';
import {
  buildTmuxAttachCommand,
  createReconnectGuard,
  parseSavedTabs,
  sanitizeTmuxSessionName,
  serializeSavedTabs,
  shellSingleQuote
} from './terminalReconnect';

describe('sanitizeTmuxSessionName', () => {
  it('trims valid names', () => {
    expect(sanitizeTmuxSessionName('  dev-work  ')).toBe('dev-work');
  });

  it('rejects empty, whitespace, and control characters', () => {
    expect(sanitizeTmuxSessionName('')).toBeNull();
    expect(sanitizeTmuxSessionName('   ')).toBeNull();
    expect(sanitizeTmuxSessionName('foo\nbar')).toBeNull();
    expect(sanitizeTmuxSessionName('foo\rbar')).toBeNull();
    expect(sanitizeTmuxSessionName('foo\x00bar')).toBeNull();
    expect(sanitizeTmuxSessionName('a'.repeat(65))).toBeNull();
  });
});

describe('shellSingleQuote & buildTmuxAttachCommand', () => {
  it('safely single-quotes shell metacharacters and embedded single quotes', () => {
    expect(shellSingleQuote(`a'b;rm -rf /`)).toBe(`'a'\\''b;rm -rf /'`);
  });

  it('builds a safe tmux new-session -A command guarded by command -v tmux', () => {
    expect(buildTmuxAttachCommand('main')).toBe(
      `command -v tmux >/dev/null 2>&1 && tmux new-session -A -s 'main'\n`
    );
    expect(buildTmuxAttachCommand(`o'ne; $(id)`)).toBe(
      `command -v tmux >/dev/null 2>&1 && tmux new-session -A -s 'o'\\''ne; $(id)'\n`
    );
    expect(buildTmuxAttachCommand('bad\nname')).toBeNull();
  });
});

describe('createReconnectGuard', () => {
  it('invalidates previous generations when a newer attempt starts', () => {
    const guard = createReconnectGuard();
    const g1 = guard.next();
    expect(guard.isCurrent(g1)).toBe(true);
    const g2 = guard.next();
    expect(guard.isCurrent(g1)).toBe(false);
    expect(guard.isCurrent(g2)).toBe(true);
    guard.invalidate();
    expect(guard.isCurrent(g2)).toBe(false);
  });
});

describe('serializeSavedTabs & parseSavedTabs', () => {
  it('keeps only non-secret terminal tab metadata', () => {
    const saved = serializeSavedTabs([
      { kind: 'terminal', hostName: 'prod-1', tmuxSession: 'ops' },
      { kind: 'sftp', hostName: 'prod-1' },
      { kind: 'terminal', hostName: 'dev-2', tmuxSession: 'bad\nname' }
    ]);
    expect(saved).toEqual([{ hostName: 'prod-1', tmuxSession: 'ops' }, { hostName: 'dev-2' }]);
  });

  it('parses untrusted persisted values safely', () => {
    expect(parseSavedTabs(null)).toEqual([]);
    expect(
      parseSavedTabs([
        { hostName: 'web-1', tmuxSession: 'work', password: 'secret' },
        { hostName: '   ' },
        'invalid'
      ])
    ).toEqual([{ hostName: 'web-1', tmuxSession: 'work' }]);
  });
});
