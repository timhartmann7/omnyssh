// OSC 52 clipboard-write parser for xterm.js (`term.parser.registerOscHandler(52, ...)`).
// Remote TUI apps over SSH emit `\x1b]52;<targets>;<base64>\x07` (or ST `\x1b\\`) to copy
// text to the local host clipboard. Read queries (`?`) are intentionally ignored so a
// remote session can never exfiltrate the local clipboard.

/** Cap the encoded OSC 52 payload at 1 MiB to guard against runaway remote streams. */
export const MAX_OSC52_PAYLOAD = 1024 * 1024;

const DECODER = new TextDecoder('utf-8');

/**
 * Parse the body of an OSC 52 sequence (`<targets>;<base64>`).
 * Returns the decoded UTF-8 text to write to the system clipboard, or `null` if the
 * sequence should be ignored (clipboard read query `?`, non-clipboard target such as
 * primary-only `p`, empty payload, oversized payload, or malformed base64).
 */
export function parseOsc52Write(data: string): string | null {
  const sep = data.indexOf(';');
  if (sep < 0) return null;

  const targets = data.slice(0, sep);
  // Empty targets mean the default clipboard; `c` explicitly targets the system clipboard.
  // Primary-only (`p`) writes are skipped because desktop clipboards have no separate
  // primary selection and apps like Ariadne emit `c` followed immediately by `p`.
  if (targets.length > 0 && !targets.includes('c')) return null;

  const rawPayload = data.slice(sep + 1);
  if (rawPayload.length === 0 || rawPayload === '?' || rawPayload.length > MAX_OSC52_PAYLOAD) {
    return null;
  }

  // Some emitters wrap base64 lines with whitespace; strip ASCII whitespace before decoding.
  const b64 = rawPayload.replace(/[\r\n\t ]+/g, '');
  if (b64.length === 0) return null;

  let binary: string;
  try {
    binary = atob(b64);
  } catch {
    return null;
  }

  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return DECODER.decode(bytes);
}
