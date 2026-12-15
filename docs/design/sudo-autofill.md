# Sudo password auto-fill (issue #59) — design & phase plan

Status: phases 1–2 shipped; explicit "Run as sudo" action remains future work.
Phase 1 was config plumbing only, and phase 2 (prompt detection + auto-fill)
has landed; everything below the config knob is gated on review of this document.
Upstream request: timhartmann7/omnyssh #154.

## Feature

In integrated terminal (PTY) tabs, when a remote host presents a `sudo` password
prompt, ValkyrieSSH offers to fill in the stored credential for that host so the
user does not have to retype it.

## Threat model

The credential is an SSH *login* password that would be typed into a *privilege-
escalation* prompt on a remote machine. Risks:

1. **Prompt spoofing / false-positive detection.** A shell prompt, MOTD, or a
   malicious banner could contain text resembling `[sudo] password for user:`.
   Auto-fill would then send the host password into an arbitrary remote program's
   stdin — effectively credential exfiltration to whatever is watching that PTY.
2. **Prompt-after-auth confusion.** A keyboard-interactive *login* prompt or a
   `su` prompt also asks for a password; filling there is fine only if it is the
   same host's own password, which it happens to be — but the detection must not
   fire on prompts that consume secrets into something else (e.g. GPG passphrase
   shells).
3. **Credential persistence & logging.** The password must never appear in logs,
   telemetry, session recordings, or the AI assistant context. Writes to the PTY
   must be excluded from any capture path; the value is echoed masked (the PTY
   echo of a sudo prompt is already off — `sudo` reads with echo disabled).
4. **Blast radius.** Auto-filling hands root-level execution to anything that can
   read the terminal buffer (screen sharing, shared workspaces). Default-off and
   per-host opt-in bounds this: only hosts the user explicitly trusts get it.
5. **Wrong-credential loops.** A wrong password auto-filled repeatedly could lock
   accounts; retries must be manual or bounded.

## Why default-off

- The failure mode of a false positive is credential disclosure to a remote peer,
  not a cosmetic bug — the asymmetry demands opt-in.
- Existing behavior (prompt detection for keyboard-interactive *auth*, issue #47)
  proves challenge-text heuristics can work in-app, but auth prompts and PTY
  prompts have different trust boundaries; we do not extend an existing mechanism
  implicitly to a security-sensitive one.
- Matches the project's established pattern (`forward_agent`, `tunnel_autostart`):
  agent/credential-sharing features are per-host opt-in booleans, default false,
  serialized only when set so old configs stay byte-identical.

## UX options

### A. Prompt-detection heuristics (automatic)
Watch PTY output for sudo challenge text before auto-filling:
- Match against a conservative pattern set: `[sudo] password for <user>:`,
  `[sudo] password:`, `[sudo] password from <host>:` (the `<host>:` variant is
  the strongest signal — it names the remote host).
- Require the flag on the host (`sudo_autofill = true`) AND a session-level master
  switch, AND that this session's own login used a password/agent (not cert-only)
  so a stored secret actually exists.
- Fill exactly once per detected prompt; never log; mask echoes; cap retries.
- Pros: zero friction, matches the upstream request. Cons: heuristic fragility —
  localization (`sudo` is translated), custom PAM messages, and the spoofing risk
  above all require a curated pattern list and conservative matching (e.g. the
  line must end with the prompt, appear early in output, and match an anchored
  regex, never a substring anywhere).

### B. Explicit "sudo run" flow (button/command)
The user invokes something explicit: a **"Run as sudo"** action on a terminal tab
(or `/etc/sudo`-style slash command) that runs `sudo <cmd>` and answers its prompt
with the stored credential deterministically — no output scanning at all.
- Pros: no spoofing surface; detection is structurally unnecessary because we know
  we started `sudo`; works even when prompts are localized.
- Cons: does not cover interactive `sudo -i` / `sudo su` sessions typed by hand;
  more UI surface (action, confirmation dialog showing the command and host).

### C. Hybrid (recommended)
B first (deterministic, cheap to build on the existing snippet/command path), then
A behind its own opt-in with a small anchored pattern list and audit-friendly
one-shot semantics. A can be shipped as "suggest, don't fill" initially: detect
the prompt and surface an in-terminal affordance (e.g. highlighted hint + keybind)
so the human confirms before any byte is written to the PTY.

## Security requirements for any phase that fills

- Per-host `sudo_autofill = true` **and** a global `[security]` master switch;
  either missing → no fill, ever.
- Fill writes go through a single choke point that (a) refuses when the prompt was
  not matched by the anchored detector or started by us, (b) logs only metadata
  (host alias, event kind — never the challenge text or password), and (c) is
  excluded from screen-recording/session-capture paths.
- One fill per prompt; a failed auth surfaces manually, no auto-retry loop.
- Vault-first: read via `SecretStore`; plaintext in `hosts.toml` remains scrubbed
  on save (issue #100 guarantees already hold).

## Recommended phase plan

| Phase | Scope | Risk surface |
|---|---|---|
| **1 (shipped)** | `sudo_autofill` bool on `Host`, parsed from `hosts.toml`, default false, absent-on-disk when unset. No behavior change anywhere. DTO/GUI left untouched to avoid bindings drift. | none |
| **2 (shipped)** | Anchored prompt detection (`[sudo] password …:` whole-line match) + auto-fill behind double opt-in: per-host flag AND `[security] sudo_autofill_enabled` master switch AND a present vault. Fill is injected straight to the SSH channel (never through input/parser/taps/events), capped at 3 fills/session with a 10 s interval; metadata-only logging. | medium — pattern list and choke point signed off here |
| 3 (future) | "Run as sudo" explicit action in terminal tabs; deterministic fill of `sudo <cmd>` prompts; confirmation dialog naming host + command. GUI toggle for the flag. | low (explicit user intent) |

Phase 1 deliberately contained zero runtime behavior. Phase 2 ships detection +
auto-fill only behind explicit double opt-in; the default configuration fills
nothing, ever.