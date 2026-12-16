// Thin typed wrappers over the generated command bindings (tech-gui.md §3.5).
// Components call these, never `invoke` directly.

import type { Channel } from "@tauri-apps/api/core";
import { invoke } from "@tauri-apps/api/core";
import { commands } from "#lib/bindings";
import type {
  ContainerListDto,
  AddressProbeDto,
  AiChatDto,
  AiCommandError,
  AiConnectionTestDto,
  AiDiagnosticsDto,
  AiHealthDto,
  AiProposalApplyDto,
  AiProposalDto,
  ConfirmationsConfigDto,
  CloudSyncStatusDto,
  DiagnosticsReportDto,
  FileEntryDto,
  GeneralConfigDto,
  GenerationMetaDto,
  HostDto,
  HostInputDto,
  PuttySessionDto,
  SnippetDto,
  SyncFileInputDto,
  SyncImportReportDto,
  SyncPlanDto,
  SyncPreviewDto,
  SystemdListDto,
  ThresholdConfigDto,
  TerminalBytes,
  TraySupportDto,
  UpdateConfigDto,
  UpdateInfoDto,
} from "#lib/bindings";

export async function listHosts(): Promise<HostDto[]> {
  const res = await commands.listHosts();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Reload hosts from disk and (re)start the pollers; broadcasts `hosts-loaded`. */
export async function reloadHosts(): Promise<void> {
  const res = await commands.reloadHosts();
  if (res.status === "error") throw new Error(res.error.message);
}

/** Add or edit a manual host in `hosts.toml`. Call `reloadHosts` after to refresh. */
export async function saveHost(input: HostInputDto): Promise<void> {
  const res = await commands.saveHost(input);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Delete a manual host by name. A missing / SSH-config name is a no-op success. */
export async function deleteHost(name: string): Promise<void> {
  const res = await commands.deleteHost(name);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Parse a PuTTY saved-session registry export (`*.reg`) for preview (issue #88). */
export async function importPuttyPreview(path: string): Promise<PuttySessionDto[]> {
  const res = await commands.importPuttyPreview(path);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Adopt one PuTTY session as a manual host in `hosts.toml`. Call `reloadHosts` after. */
export async function importPuttyHost(path: string, name: string): Promise<void> {
  const res = await commands.importPuttyHost(path, name);
  if (res.status === "error") throw new Error(res.error.message);
}
/** Read the saved snippets from the shared `snippets.toml`. */
export async function listSnippets(): Promise<SnippetDto[]> {
  const res = await commands.listSnippets();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Upsert one snippet by name and persist the whole list. */
export async function saveSnippet(snippet: SnippetDto): Promise<void> {
  const res = await commands.saveSnippet(snippet);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Delete the snippet named `name` and persist. */
export async function deleteSnippet(name: string): Promise<void> {
  const res = await commands.deleteSnippet(name);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Run a snippet on one or more hosts; results arrive as `snippet-result` events.
 *  With `stream`, each completed stdout line also arrives live as a `snippet-output`
 *  event and the run can be halted with `stopSnippetRun`. Returns the backend run id. */
export async function executeSnippet(
  snippetName: string,
  hostNames: string[],
  params: Record<string, string>,
  confirmProduction = false,
  stream = false,
): Promise<number> {
  const res = await commands.executeSnippet(
    snippetName,
    hostNames,
    params,
    confirmProduction,
    stream,
  );
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Stop a streaming snippet run by id (issue #153). Each host task notices within
 *  ~250 ms and reports through `snippet-result`. Errors if the run already ended. */
export async function stopSnippetRun(runId: number): Promise<void> {
  const res = await commands.stopSnippetRun(runId);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Open a terminal for `hostName`, streaming raw output into `onOutput`; returns the
 *  public session id used by the write/resize/close wrappers (tech-gui.md §3.3/§4.2). */
export async function terminalOpen(
  hostName: string,
  cols: number,
  rows: number,
  onOutput: Channel<TerminalBytes>,
): Promise<number> {
  const res = await commands.terminalOpen(hostName, cols, rows, onOutput);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Send keystrokes (UTF-8 bytes) to a terminal. */
export async function terminalWrite(
  sessionId: number,
  data: number[],
): Promise<void> {
  const res = await commands.terminalWrite(sessionId, data);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Reflow a terminal to `cols` x `rows`. */
export async function terminalResize(
  sessionId: number,
  cols: number,
  rows: number,
): Promise<void> {
  const res = await commands.terminalResize(sessionId, cols, rows);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Close a terminal and its connection. Idempotent for an already-closed id. */
export async function terminalClose(sessionId: number): Promise<void> {
  const res = await commands.terminalClose(sessionId);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Open an SFTP session for `hostName`; returns the public session id the sftp_*
 *  wrappers use, and the tab's `sftp-*` events carry (tech-gui.md §3.4/§4.2). */
export async function sftpOpen(hostName: string): Promise<number> {
  const res = await commands.sftpOpen(hostName);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** List a remote directory; the result arrives as `sftp-dir-listed`. */
export async function sftpList(sessionId: number, path: string): Promise<void> {
  const res = await commands.sftpList(sessionId, path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Upload a local file to a remote path; progress arrives as `transfer-progress`. */
export async function sftpUpload(
  sessionId: number,
  local: string,
  remote: string,
): Promise<void> {
  const res = await commands.sftpUpload(sessionId, local, remote);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Download a remote file or folder to a local path; progress arrives as
 *  `transfer-progress`. */
export async function sftpDownload(
  sessionId: number,
  local: string,
  remote: string,
): Promise<void> {
  const res = await commands.sftpDownload(sessionId, local, remote);
  if (res.status === "error") throw new Error(res.error.message);
}
/** Upload a remote Directory to a local path; progress arrives as `transfer-progress`. */
export const sftpUploadDir = async (
  sessionId: number,
  local: string,
  remote: string,
): Promise<void> => {
  const result = await commands.sftpUploadDir(sessionId, local, remote);
  if (result.status === "error") throw new Error(result.error.message);
};
/** Download a remote Directory to a local path; progress arrives as `transfer-progress`. */
export const sftpDownloadDir = async (
  sessionId: number,
  remote: string,
  local: string,
): Promise<void> => {
  const result = await commands.sftpDownloadDir(sessionId, remote, local);
  if (result.status === "error") throw new Error(result.error.message);
};

// Allocate a unique temporary file path for an external edit. The Rust backend
// creates the empty file inside the system temp directory and preserves the
// original filename so editors display a meaningful tab name.
export const sftpPrepareExternalEdit = async (remotePath: string) => {
  const result = await commands.sftpPrepareExternalEdit(remotePath);
  if (result.status === "error") throw new Error(result.error.message);
  return result.data;
};

// Launch the user's external editor and wait for it to exit.
// The editor command comes from Settings (e.g. "zed --wait", "nano").
// the file was modified while it was open.

export const sftpOpenExternalEditor = async (
  path: string,
  editor: string,
): Promise<boolean> => {
  const result = await commands.sftpOpenExternalEditor(path, editor);
  if (result.status === "error") throw new Error(result.error.message);
  return result.data;
};

// Remove the temporary file created for an external edit. Cleanup is
// idempotent, so calling this on an already-deleted file is safe.
export const sftpRemoveTempFile = async (path: string) => {
  const result = await commands.sftpRemoveTempFile(path);
  if (result.status === "error") throw new Error(result.error.message);
};

/** Create a remote directory; completion arrives as `sftp-op-done`. */
export async function sftpMkdir(
  sessionId: number,
  path: string,
): Promise<void> {
  const res = await commands.sftpMkdir(sessionId, path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Rename / move a remote path; completion arrives as `sftp-op-done`. */
export async function sftpRename(
  sessionId: number,
  from: string,
  to: string,
): Promise<void> {
  const res = await commands.sftpRename(sessionId, from, to);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Delete a remote file (or empty directory); completion arrives as `sftp-op-done`. */
export async function sftpDelete(
  sessionId: number,
  path: string,
): Promise<void> {
  const res = await commands.sftpDelete(sessionId, path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Request a remote file preview; the bytes arrive as `file-preview`. */
export async function sftpPreview(
  sessionId: number,
  path: string,
): Promise<void> {
  const res = await commands.sftpPreview(sessionId, path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Prepare the external editor for local files. */
export async function localPrepareExternalEdit(path: string): Promise<string> {
  return await invoke("local_prepare_external_edit", { path });
}

/** Cancel the session's running transfer; its `sftp-op-done` says it was cancelled. */
export async function sftpCancel(sessionId: number): Promise<void> {
  const res = await commands.sftpCancel(sessionId);
  if (res.status === 'error') throw new Error(res.error.message);
}

/** Close an SFTP session and its connection. Idempotent for an already-closed id. */
export async function sftpClose(sessionId: number): Promise<void> {
  const res = await commands.sftpClose(sessionId);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Cancels one file transfer without stopping other transfers in the session. */
export async function sftpCancelTransfer(
  sessionId: number,
  transferId: number,
): Promise<void> {
  const result = await commands.sftpCancelTransfer(sessionId, transferId);

  if (result.status === "error") {
    throw new Error(result.error.message);
  }
}

/** List a local directory (returns directly — no event). */
export async function listLocalDir(path: string): Promise<FileEntryDto[]> {
  const res = await commands.listLocalDir(path);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** The roots the local pane can switch to: drive letters on Windows, `/` elsewhere. */
export async function listLocalRoots(): Promise<string[]> {
  return commands.listLocalRoots();
}

/** Read up to 4 KiB of a local file as UTF-8 for preview. */
export async function previewLocalFile(path: string): Promise<string> {
  const res = await commands.previewLocalFile(path);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Create a local directory. */
export async function localMkdir(path: string): Promise<void> {
  const res = await commands.localMkdir(path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Rename or move a local file/folder. */
export async function localRename(from: string, to: string): Promise<void> {
  const res = await commands.localRename(from, to);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Delete a local file or directory recursively. */
export async function localDelete(path: string): Promise<void> {
  const res = await commands.localDelete(path);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Read a local UTF-8 text file. */
export async function localReadFile(path: string): Promise<string> {
  const res = await commands.localReadFile(path);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Write a local UTF-8 text file. */
export async function localWriteFile(
  path: string,
  content: string,
): Promise<void> {
  const res = await commands.localWriteFile(path, content);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Start auto SSH-key setup for a host; progress + the outcome arrive as `key-setup-*`
 *  events (tech-gui.md §4.2). Fire-and-forget — only an unknown host rejects here. */
export async function startKeySetup(hostName: string): Promise<void> {
  const res = await commands.startKeySetup(hostName);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Start (or restart) a host's tunnel; its progress arrives as `tunnel-status-changed`
 *  (tech-gui.md §4.2). Rejects an unknown host or one without port forwards. */
export async function tunnelStart(hostName: string): Promise<void> {
  const res = await commands.tunnelStart(hostName);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Stop a host's tunnel; a no-op when none runs. */
export async function tunnelStop(hostName: string): Promise<void> {
  const res = await commands.tunnelStop(hostName);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Paste into the focused terminal through the webview's own paste, for the Ctrl+Shift+V
 *  WebKitGTK misses under a non-Latin layout. */
export async function terminalPaste(): Promise<void> {
  const res = await commands.terminalPaste();
  if (res.status === "error") throw new Error(res.error.message);
}

/** Write `text` to the host clipboard via the native backend (used for OSC 52). */
export async function terminalCopy(text: string): Promise<void> {
  const res = await commands.terminalCopy(text);
  if (res.status === 'error') throw new Error(res.error.message);
}

/** The system clipboard as text, read natively (not through `navigator.clipboard`, which
 *  WebKit allows only inside a gesture and WebView2 may gate behind a prompt). */
export async function clipboardReadText(): Promise<string> {
  const res = await commands.clipboardReadText();
  if (res.status === 'error') throw new Error(res.error.message);
  return res.data;
}

/** Put `text` on the system clipboard, natively — so copy-on-select works outside a
 *  key gesture. */
export async function clipboardWriteText(text: string): Promise<void> {
  const res = await commands.clipboardWriteText(text);
  if (res.status === 'error') throw new Error(res.error.message);
}

/** Minimize and close to the tray, or not; resolves to what this desktop allows. */
export async function setTrayBehavior(
  minimizeToTray: boolean,
  closeToTray: boolean,
): Promise<TraySupportDto> {
  const res = await commands.setTrayBehavior(minimizeToTray, closeToTray);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Force an immediate metric poll of every host (tech-gui.md §4.2). */
export async function refreshMetrics(): Promise<void> {
  const res = await commands.refreshMetrics();
  if (res.status === "error") throw new Error(res.error.message);
}

/** Check GitHub for a newer release; `null` means up to date (tech-gui.md §4.2). */
export async function checkUpdate(): Promise<UpdateInfoDto | null> {
  const res = await commands.checkUpdate();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Download and install the latest desktop bundle (tech-gui.md §4.3). Fully wired once
 *  Stage 5 configures the updater endpoints; until then it reports "not available yet". */
export async function installUpdate(): Promise<void> {
  const res = await commands.installUpdate();
  if (res.status === "error") throw new Error(res.error.message);
}

/** Read the update-checker preferences from the shared config (tech-gui.md §4.3). */
export async function loadUpdateConfig(): Promise<UpdateConfigDto> {
  const res = await commands.loadUpdateConfig();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Persist the update-checker preferences to the shared config (tech-gui.md §4.3). */
export async function saveUpdateConfig(config: UpdateConfigDto): Promise<void> {
  const res = await commands.saveUpdateConfig(config);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Decrypt an identity file with `passphrase` and cache it for this process. */
export async function unlockIdentity(
  keyPath: string,
  passphrase: string,
): Promise<void> {
  const res = await commands.unlockIdentity(keyPath, passphrase);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Answer a login's password prompt; `null` cancels the login. */
export async function answerPassword(
  requestId: number,
  password: string | null,
): Promise<void> {
  const res = await commands.answerPassword(requestId, password);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Answer a keyboard-interactive challenge (#47); `null` cancels the login. */
export async function answerKbdChallenge(
  requestId: number,
  answer: string | null,
): Promise<void> {
  const res = await commands.answerKbdChallenge(requestId, answer);
  if (res.status === "error") throw new Error(res.error.message);
}

export type HostKeyDecision = "trust_save" | "trust_once" | "reject";

/** Answer an unknown SSH host-key verification prompt. */
export async function answerHostKey(
  requestId: number,
  decision: HostKeyDecision,
): Promise<void> {
  const res = await commands.answerHostKey(requestId, decision);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Read the general application preferences from the shared config. */
export async function loadGeneralConfig(): Promise<GeneralConfigDto> {
  const res = await commands.loadGeneralConfig();

  if (res.status === "error") throw new Error(res.error.message);

  return res.data;
}

/** Persist the general application preferences. */
export async function saveGeneralConfig(
  config: GeneralConfigDto,
): Promise<void> {
  const res = await commands.saveGeneralConfig(config);

  if (res.status === "error") throw new Error(res.error.message);
}

/** Read the confirmation preferences from the shared config's `[confirmations]` section. */
export async function loadConfirmationsConfig(): Promise<ConfirmationsConfigDto> {
  const res = await commands.loadConfirmationsConfig();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Persist the confirmation preferences to the shared config's `[confirmations]` section. */
export async function saveConfirmationsConfig(
  config: ConfirmationsConfigDto,
): Promise<void> {
  const res = await commands.saveConfirmationsConfig(config);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Read the metric warning/critical thresholds from the shared config's `[thresholds]` section. */
export async function loadThresholdConfig(): Promise<ThresholdConfigDto> {
  const res = await commands.loadThresholdConfig();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Persist the metric warning/critical thresholds to the shared config's `[thresholds]` section. */
export async function saveThresholdConfig(
  config: ThresholdConfigDto,
): Promise<void> {
  const res = await commands.saveThresholdConfig(config);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Detect Docker/Podman and list containers on `hostName` (issue 9). */
export async function listContainers(hostName: string): Promise<ContainerListDto> {
  const res = await commands.listContainers(hostName);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Start, stop, or restart a container on `hostName` (issue 9). */
export async function containerAction(
  hostName: string,
  runtime: string,
  containerId: string,
  action: "start" | "stop" | "restart",
): Promise<string> {
  const res = await commands.containerAction(hostName, runtime, containerId, action);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Fetch bounded recent logs for a container on `hostName` (issue 9). */
export async function containerLogs(
  hostName: string,
  runtime: string,
  containerId: string,
  tail = 200,
): Promise<string> {
  const res = await commands.containerLogs(hostName, runtime, containerId, tail);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** List systemd service units on `hostName` (issue 10). */
export async function listSystemdUnits(hostName: string): Promise<SystemdListDto> {
  const res = await commands.listSystemdUnits(hostName);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Run a systemctl action on a unit (issue 10). */
export async function systemdUnitAction(
  hostName: string,
  unitName: string,
  action: "start" | "stop" | "restart" | "enable" | "disable",
): Promise<string> {
  const res = await commands.systemdUnitAction(hostName, unitName, action);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Fetch bounded journalctl entries for a systemd unit (issue 10). */
export async function fetchSystemdJournal(
  hostName: string,
  unitName: string,
  lines = 200,
  priority: string | null = null,
): Promise<string> {
  const res = await commands.fetchSystemdJournal(hostName, unitName, lines, priority);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Build an immutable dry-run SFTP one-way directory sync plan (issue 11). */
export async function sftpPlanSync(
  direction: "localToRemote" | "remoteToLocal",
  localRoot: string,
  remoteRoot: string,
  localFiles: SyncFileInputDto[],
  remoteFiles: SyncFileInputDto[],
  compareHashes?: boolean | null,
): Promise<SyncPlanDto> {
  const res = await commands.sftpPlanSync(
    direction,
    localRoot,
    remoteRoot,
    localFiles,
    remoteFiles,
    compareHashes ?? null
  );
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/**
 * Credential vault (issue #100): host passwords live in an encrypted store on disk,
 * guarded by a master password. The five commands are not yet in the generated
 * bindings (tauri-specta), so they invoke directly — same as
 * `localPrepareExternalEdit` above; once the bindings regenerate these move onto
 * the `commands` import and this layer thins out to match its neighbours.
 */
export interface VaultState {
  exists: boolean;
  unlocked: boolean;
}

/** Backend rejects vault commands with a plain string message; normalize to Error. */
async function vaultInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (e) {
    throw new Error(typeof e === "string" ? e : e instanceof Error ? e.message : String(e));
  }
}

/** Whether a vault exists and is unlocked in this session. */
export async function vaultState(): Promise<VaultState> {
  return vaultInvoke<VaultState>("vault_state");
}

/** Unlock the vault with `master`; rejects with the backend's message on a wrong one. */
export async function vaultUnlock(master: string): Promise<VaultState> {
  return vaultInvoke<VaultState>("vault_unlock", { master });
}

/** Create the vault; the backend rejects a master shorter than 8 characters. */
export async function vaultCreate(master: string): Promise<VaultState> {
  return vaultInvoke<VaultState>("vault_create", { master });
}

/** Lock the vault again, dropping the in-memory master secret. */
export async function vaultLock(): Promise<VaultState> {
  return vaultInvoke<VaultState>("vault_lock");
}

/** Record that the user declined the prompt; no state change beyond that record. */
export async function vaultDecline(): Promise<void> {
  await vaultInvoke<void>("vault_decline");
}

// ---------------------------------------------------------------------------
// AI assistant (#17, Phase-2b). Both commands exist since the foundation wave;
// these wrappers are its first frontend callers. `ai_health` is deterministic
// (no network), so it can be refreshed at any time.
// ---------------------------------------------------------------------------

/** Health snapshot for the assistant screen; rejects with the backend's message. */
export async function getAiHealth(): Promise<AiHealthDto> {
  const res = await commands.aiHealth();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** One chat turn, preserving the typed `AiCommandError` so the UI can switch on
 * `kind` ("assistant is off" vs "endpoint failed") without string-matching. */
export async function askAssistant(message: string): Promise<AiChatOutcome> {
  try {
    const res = await commands.aiChat(message);
    return res.status === "ok"
      ? { status: "ok", data: res.data }
      : { status: "error", error: res.error };
  } catch (e) {
    // The generated wrapper rethrows real Errors before reporting structured ones.
    return {
      status: "error",
      error: { kind: "provider", message: e instanceof Error ? e.message : String(e) },
    };
  }
}

export type AiChatOutcome =
  | { status: "ok"; data: AiChatDto }
  | { status: "error"; error: AiCommandError };

// ---------------------------------------------------------------------------
// AI provider controls (issue 107). The provider-settings wrappers carry no
// credential parameter — the optional API key (#149) has its own dedicated
// surface (`saveAiApiKey` / `clearAiApiKey` / `getAiApiKeyConfigured`) that never
// echoes the value back. The panel persists the [ai] section through
// `saveAiProviderSettings`, probes it with one bounded `testAiConnection` call, and
// falls back to model-free help via `getAiDiagnostics` when no model is configured.
// ---------------------------------------------------------------------------

/** Persist the `[ai]` section from the settings panel; rejects with the backend's message. */
export async function saveAiProviderSettings(
  enabled: boolean,
  endpoint: string,
  model: string,
  timeoutSecs: number,
  maxTokens: number,
): Promise<AiHealthDto> {
  const res = await commands.aiSaveConfig(enabled, endpoint, model, timeoutSecs, maxTokens);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** One bounded connectivity probe; always resolves (unreachable is a rendered outcome). */
export async function testAiConnection(
  endpoint: string,
  model: string,
  timeoutSecs: number,
): Promise<AiConnectionTestDto> {
  const res = await commands.aiTestConnection(endpoint, model, timeoutSecs);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Deterministic built-in help — every check derives locally, no model needed. */
export async function getAiDiagnostics(): Promise<AiDiagnosticsDto> {
  const res = await commands.aiDiagnostics();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

// Optional API key (#149): stored by the backend in an owner-only file beside
// config.toml and injected only as a Bearer header at request time. These wrappers
// never receive or display the stored value — status is yes/no only.

/** Store the optional endpoint API key; rejects with the backend's message. */
export async function saveAiApiKey(apiKey: string): Promise<void> {
  const res = await commands.aiSetApiKey(apiKey);
  if (res.status === "error") throw new Error(res.error.message);
}

/** Clear the stored optional API key; idempotent, rejects with the backend's message. */
export async function clearAiApiKey(): Promise<void> {
  const res = await commands.aiClearApiKey();
  if (res.status === "error") throw new Error(res.error.message);
}

/** Whether an API key is configured — yes/no only, never the value itself. */
export async function getAiApiKeyConfigured(): Promise<boolean> {
  const res = await commands.aiApiKeyConfigured();
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

// ---------------------------------------------------------------------------
// Proposed changes with a per-change approval gate (issue 107). Model output never
// writes settings: `checkAssistantProposals` turns fenced proposal blocks in one
// reply into allowlist-validated review rows, and `applyApprovedProposal` persists
// exactly ONE row after the backend re-reads config and re-validates. The apply
// call carries the current value shown at review time so a drifted setting is
// refused server-side — the gate cannot be steered from the model side.
// ---------------------------------------------------------------------------

/** Review rows for the proposal blocks in one reply; rejects with the backend's message. */
export async function checkAssistantProposals(replyText: string): Promise<AiProposalDto[]> {
  const res = await commands.aiCheckProposals(replyText);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Persist ONE approved proposal. `expectedCurrent` is the value shown at review, so
 * a setting that changed since review refuses the apply. Never batch — one path per
 * call. Rejects with the backend's message. */
export async function applyApprovedProposal(
  path: string,
  proposedJson: string,
  expectedCurrent: string | null,
): Promise<AiProposalApplyDto> {
  const res = await commands.aiApplyApproved(path, proposedJson, expectedCurrent);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

// ---------------------------------------------------------------------------
// Cloud sync (#66, phase 3). The session sync key is a per-call argument — it is
// never persisted anywhere in the frontend; components hold it only for the
// duration of one preview/apply/push and drop it afterwards.
// ---------------------------------------------------------------------------

/** Current `[cloud-sync]` configuration; safe to call any time, no sync key needed. */
export async function loadSyncStatus(): Promise<CloudSyncStatusDto> {
  const res = await commands.syncStatus();
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/** Persist the cloud-sync preferences (enable toggle, backend, URL, username, selected entries). */
export async function saveSyncConfig(
  enabled: boolean,
  backend: string,
  url: string,
  username: string,
  syncEntries: string[],
  backgroundSync: boolean,
  syncIntervalMins: number,
): Promise<CloudSyncStatusDto> {
  const res = await commands.syncConfigure(
    enabled,
    backend,
    url,
    username,
    syncEntries,
    backgroundSync,
    syncIntervalMins
  );
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/** Preview what an import would do locally — pure, nothing is written. */
export async function previewSync(masterKey: string): Promise<SyncPreviewDto> {
  const res = await commands.syncPreview(masterKey);
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/** Apply a previewed import; `confirmConflicts` must be true when the plan has conflicts. */
export async function applySync(
  masterKey: string,
  confirmConflicts: boolean,
): Promise<SyncImportReportDto> {
  const res = await commands.syncApply(masterKey, confirmConflicts);
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/**
 * Push this machine's allowlisted state (hosts, settings, vault host-name refs).
 * Issue #122: a push that partially landed or missed its restore point is NOT an
 * error — `warnings` carries those outcomes so the caller can show them beside
 * the success notice instead of masking a diverged-but-durable result.
 */
export async function pushSync(masterKey: string): Promise<{ pushed: string[]; warnings: string[] }> {
  const res = await commands.syncPush(masterKey);
  if (res.status === "error") throw new Error(res.error);
  return { pushed: res.data.pushed, warnings: res.data.warnings };
}

// ---------------------------------------------------------------------------
// Sync restore history (issue 106). Generations are sealed after each push;
// listing is metadata-only (no key), preview is pure, and apply is gated on an
// explicit confirmation that the backend also enforces for destructive plans.
// ---------------------------------------------------------------------------

/** List sealed restore generations — metadata only, no sync key needed. */
export async function listSyncHistory(): Promise<GenerationMetaDto[]> {
  const res = await commands.syncHistoryList();
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/** Preview what restoring a generation would do locally — pure, nothing is written. */
export async function previewRestore(
  generationId: string,
  masterKey: string,
): Promise<SyncPreviewDto> {
  const res = await commands.syncHistoryPreview(generationId, masterKey);
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

/** Apply a restore; `confirmed` gates destructive plans at the backend too. */
export async function applyRestore(
  generationId: string,
  masterKey: string,
  confirmed: boolean,
): Promise<SyncImportReportDto> {
  const res = await commands.syncHistoryApply(generationId, masterKey, confirmed);
  if (res.status === "error") throw new Error(res.error);
  return res.data;
}

// ---------------------------------------------------------------------------
// Connection diagnostics (#105). Both commands run only because the user asked:
// `test_connection` walks DNS, TCP, handshake and auth as far as it can without
// prompting; `quick_check` is the reachability-only pre-flight (no authentication).
// The panel renders the backend's stage results verbatim — hints included.
// ---------------------------------------------------------------------------

/** Full connection health check for a saved host (#105); returns the report with
 *  one result per stage, the headline verdict (when something failed) and the
 *  redacted shareable text. */
export async function testConnection(hostName: string): Promise<DiagnosticsReportDto> {
  const res = await commands.testConnection(hostName);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}

/** Reachability-only pre-flight (#105): DNS + TCP per candidate address, never
 *  authenticates. Cheap enough to run whenever a detail view opens. */
export async function quickCheck(hostName: string): Promise<AddressProbeDto[]> {
  const res = await commands.quickCheck(hostName);
  if (res.status === "error") throw new Error(res.error.message);
  return res.data;
}
