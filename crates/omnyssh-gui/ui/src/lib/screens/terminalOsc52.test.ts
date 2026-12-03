import { describe, expect, it } from 'vitest';
import { MAX_OSC52_PAYLOAD, parseOsc52Write } from './terminalOsc52';

const encodeUtf8Base64 = (text: string): string => {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary);
};

describe('parseOsc52Write — OSC 52 clipboard writes from remote TUI apps', () => {
  it('decodes standard clipboard (`c`) and default (empty target) UTF-8 payloads', () => {
    expect(parseOsc52Write(`c;${encodeUtf8Base64('hello world')}`)).toBe('hello world');
    expect(parseOsc52Write(`;${encodeUtf8Base64('default clipboard')}`)).toBe('default clipboard');
    expect(parseOsc52Write(`cp;${encodeUtf8Base64('both targets')}`)).toBe('both targets');
  });

  it('preserves multi-byte UTF-8 characters (emoji, accented letters, box drawing)', () => {
    const sample = 'café — 日本語 — 🚀 ──▶';
    expect(parseOsc52Write(`c;${encodeUtf8Base64(sample)}`)).toBe(sample);
  });

  it('strips embedded whitespace from wrapped base64 payloads', () => {
    const b64 = encodeUtf8Base64('wrapped payload');
    const wrapped = `${b64.slice(0, 6)}\r\n ${b64.slice(6)}\t`;
    expect(parseOsc52Write(`c;${wrapped}`)).toBe('wrapped payload');
  });

  it('ignores clipboard read queries (`?`) so remote hosts cannot read local clipboard', () => {
    expect(parseOsc52Write('c;?')).toBeNull();
    expect(parseOsc52Write(';?')).toBeNull();
  });

  it('ignores primary-only (`p`) writes to avoid duplicate writes alongside `c`', () => {
    expect(parseOsc52Write(`p;${encodeUtf8Base64('primary only')}`)).toBeNull();
  });

  it('ignores missing separators, empty payloads, oversized payloads, and invalid base64', () => {
    expect(parseOsc52Write('c')).toBeNull();
    expect(parseOsc52Write('c;')).toBeNull();
    expect(parseOsc52Write('c;   \r\n')).toBeNull();
    expect(parseOsc52Write('c;!!!not-base64!!!')).toBeNull();
    expect(parseOsc52Write(`c;${'A'.repeat(MAX_OSC52_PAYLOAD + 1)}`)).toBeNull();
  });
});
