import { useRef, useState } from "react";
import type {
  SshAuthFailureDetails,
  SshConnectParams,
  SshHostBinaryMissingDetails,
  SshHostKeyChallenge,
  SshHostKeyMismatch,
  SshHopParams,
  SshManagedKeypair,
  SshMaskedServerPreset,
  SshOwnerKeyMeta,
  SshOwnerProfile,
} from "../../client/host";
import {
  inspectOpenSshPrivateKey,
  type LocalSshKeyMeta,
  type LocalSshProfile,
} from "../../client/ssh-local-store";
import type { NativeProject } from "../../client/types";
import { t } from "../../i18n";
import { referenceLabels } from "../referenceLabels";

export type SshStorageMode = "browser_local" | "server_vault";

export interface SshHopDraft {
  readonly id: string;
  readonly host: string;
  readonly port: string;
  readonly username: string;
  readonly vaultKeyId: string;
}

export interface SshFormState {
  readonly presetAlias: string;
  readonly profileId: string;
  readonly profileLabel: string;
  readonly storageMode: SshStorageMode;
  readonly host: string;
  readonly port: string;
  readonly username: string;
  readonly vaultKeyId: string;
  readonly localKeyId: string;
  readonly privateKeyPem: string;
  readonly keyLabel: string;
  readonly saveEncryptedKeyToBrowser: boolean;
  readonly passphrase: string;
  readonly workspaceRoot: string;
  readonly remoteStateDir: string;
  readonly proxyJump: readonly SshHopDraft[];
}

export function createEmptySshForm(): SshFormState {
  return {
    presetAlias: "",
    profileId: "",
    profileLabel: "",
    storageMode: "browser_local",
    host: "",
    port: "",
    username: "",
    vaultKeyId: "",
    localKeyId: "",
    privateKeyPem: "",
    keyLabel: "",
    saveEncryptedKeyToBrowser: true,
    passphrase: "",
    workspaceRoot: "",
    remoteStateDir: "",
    proxyJump: [],
  };
}

export function parseSshUrlToDraft(rawUrl: string): Partial<SshFormState> {
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== "ssh:") return {};
    return {
      host: parsed.hostname.replace(/^\[|\]$/g, ""),
      port: parsed.port || "",
      username: parsed.username ? decodeURIComponent(parsed.username) : "",
    };
  } catch {
    return {};
  }
}

export function newHopDraft(host = ""): SshHopDraft {
  return {
    id: crypto.randomUUID(),
    host,
    port: "",
    username: "",
    vaultKeyId: "",
  };
}

function toHopPayload(hop: SshHopDraft): SshHopParams {
  const portNum = Number.parseInt(hop.port.trim(), 10);
  return {
    host: hop.host.trim(),
    ...(Number.isInteger(portNum) && portNum > 0 && portNum <= 65535
      ? { port: portNum }
      : {}),
    ...(hop.username.trim() ? { username: hop.username.trim() } : {}),
    ...(hop.vaultKeyId.trim() ? { vault_key_id: hop.vaultKeyId.trim() } : {}),
  };
}

export function buildSshPayload(
  form: SshFormState,
  creating: boolean,
  approvedHostKeys: readonly {
    readonly host: string;
    readonly port: number;
    readonly fingerprint_sha256: string;
  }[],
  overrides?: {
    readonly vaultKeyId?: string;
    readonly inlinePrivateKey?: string;
  },
): SshConnectParams {
  const workspaceRoot = form.workspaceRoot.trim();
  const baseWorkspace = workspaceRoot
    ? { workspace_root: workspaceRoot }
    : creating
      ? { workspace_root: "~" }
      : {};
  const stateDir = form.remoteStateDir.trim()
    ? { remote_state_dir: form.remoteStateDir.trim() }
    : {};
  const approved =
    approvedHostKeys.length > 0
      ? { approved_host_keys: approvedHostKeys }
      : {};
  const passphrase = form.passphrase ? { passphrase: form.passphrase } : {};

  if (form.presetAlias.trim()) {
    return {
      host: form.presetAlias.trim(),
      preset_alias: form.presetAlias.trim(),
      ...passphrase,
      ...approved,
      ...baseWorkspace,
      ...stateDir,
    };
  }

  const portNum = Number.parseInt(form.port.trim(), 10);
  const vaultKeyId = overrides?.vaultKeyId ?? form.vaultKeyId.trim();
  const inlineKey = overrides?.inlinePrivateKey?.trim();
  return {
    host: form.host.trim(),
    ...(Number.isInteger(portNum) && portNum > 0 && portNum <= 65535
      ? { port: portNum }
      : {}),
    ...(form.username.trim() ? { username: form.username.trim() } : {}),
    ...(vaultKeyId ? { vault_key_id: vaultKeyId } : {}),
    ...(inlineKey ? { inline_private_key: inlineKey } : {}),
    ...passphrase,
    ...(form.proxyJump.some((h) => h.host.trim())
      ? {
          proxy_jump: form.proxyJump
            .filter((h) => h.host.trim())
            .map(toHopPayload),
        }
      : {}),
    ...approved,
    ...baseWorkspace,
    ...stateDir,
  };
}

interface SshConnectSectionProps {
  readonly creating: boolean;
  readonly busy: boolean;
  readonly project?: NativeProject;
  readonly projects: readonly NativeProject[];
  readonly name: string;
  readonly setName: (value: string) => void;
  readonly form: SshFormState;
  readonly setForm: (updater: (prev: SshFormState) => SshFormState) => void;
  readonly serverPresets: readonly SshMaskedServerPreset[];
  readonly ownerProfiles: readonly SshOwnerProfile[];
  readonly ownerKeys: readonly SshOwnerKeyMeta[];
  readonly localProfiles: readonly LocalSshProfile[];
  readonly localKeys: readonly LocalSshKeyMeta[];
  readonly loadingConfigHosts: boolean;
  readonly onReloadConfigHosts: () => void;
  readonly onDeleteVaultProfile: (id: string) => void;
  readonly onDeleteVaultKey: (id: string) => void;
  readonly onDeleteLocalProfile: (id: string) => void;
  readonly onDeleteLocalKey: (id: string) => void;
  readonly onClearLocalCache: () => void;
  readonly managedKeypair: SshManagedKeypair | null;
  readonly loadingKeypair: boolean;
  readonly onEnsureKeypair: () => void;
  readonly hostKeyChallenge: SshHostKeyChallenge | null;
  readonly hostKeyMismatch: SshHostKeyMismatch | null;
  readonly authFailure: SshAuthFailureDetails | null;
  readonly binaryMissing: SshHostBinaryMissingDetails | null;
  readonly onApproveHostKey: (challenge: SshHostKeyChallenge) => void;
  readonly onCancelHostKey: () => void;
  readonly onRemoveKnownHost: (host: string, port: number) => void;
  readonly onRetryConnect: () => void;
}

export function SshConnectSection({
  creating,
  busy,
  project,
  projects,
  name,
  setName,
  form,
  setForm,
  serverPresets,
  ownerProfiles,
  ownerKeys,
  localProfiles,
  localKeys,
  loadingConfigHosts,
  onReloadConfigHosts,
  onDeleteVaultProfile,
  onDeleteVaultKey,
  onDeleteLocalProfile,
  onDeleteLocalKey,
  onClearLocalCache,
  managedKeypair,
  loadingKeypair,
  onEnsureKeypair,
  hostKeyChallenge,
  hostKeyMismatch,
  authFailure,
  binaryMissing,
  onApproveHostKey,
  onCancelHostKey,
  onRemoveKnownHost,
  onRetryConnect,
}: SshConnectSectionProps) {
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [selectedPreset, setSelectedPreset] = useState("");
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const copyText = async (id: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedId(id);
      setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 2000);
    } catch {
      setCopiedId(null);
    }
  };

  const applyPreset = (selection: string) => {
    setSelectedPreset(selection);
    if (!selection) return;
    if (selection.startsWith("server:")) {
      const alias = selection.slice("server:".length);
      const entry = serverPresets.find((item) => item.alias === alias);
      if (!entry) return;
      setForm((prev) => ({
        ...prev,
        presetAlias: entry.alias,
        profileId: "",
        profileLabel: "",
        host: entry.alias,
        port: "",
        username: "",
        vaultKeyId: "",
        localKeyId: "",
        privateKeyPem: "",
        passphrase: "",
        proxyJump: [],
      }));
      return;
    }
    if (selection.startsWith("vault:")) {
      const id = selection.slice("vault:".length);
      const profile = ownerProfiles.find((item) => item.id === id);
      if (!profile) return;
      setForm((prev) => ({
        ...prev,
        presetAlias: "",
        profileId: profile.id,
        profileLabel: profile.label,
        storageMode: "server_vault",
        host: profile.host,
        port: profile.port && profile.port !== 22 ? String(profile.port) : "",
        username: profile.username ?? "",
        vaultKeyId: profile.vault_key_id ?? "",
        localKeyId: "",
        privateKeyPem: "",
        workspaceRoot: profile.workspace_root ?? prev.workspaceRoot,
        remoteStateDir: profile.remote_state_dir ?? prev.remoteStateDir,
        proxyJump: profile.proxy_jump.map((hop) => ({
          id: crypto.randomUUID(),
          host: hop.host,
          port: hop.port && hop.port !== 22 ? String(hop.port) : "",
          username: hop.username ?? "",
          vaultKeyId: hop.vault_key_id ?? "",
        })),
      }));
      return;
    }
    if (selection.startsWith("local:")) {
      const id = selection.slice("local:".length);
      const profile = localProfiles.find((item) => item.id === id);
      if (!profile) return;
      setForm((prev) => ({
        ...prev,
        presetAlias: "",
        profileId: profile.id,
        profileLabel: profile.label,
        storageMode: "browser_local",
        host: profile.host,
        port: profile.port && profile.port !== 22 ? String(profile.port) : "",
        username: profile.username ?? "",
        vaultKeyId: "",
        localKeyId: profile.local_key_id ?? "",
        privateKeyPem: "",
        workspaceRoot: profile.workspace_root ?? prev.workspaceRoot,
        remoteStateDir: profile.remote_state_dir ?? prev.remoteStateDir,
        proxyJump: profile.proxy_jump.map((hop) => ({
          id: crypto.randomUUID(),
          host: hop.host,
          port: hop.port && hop.port !== 22 ? String(hop.port) : "",
          username: hop.username ?? "",
          vaultKeyId: "",
        })),
      }));
    }
  };

  const handleKeyFilePick = async (file: File | undefined) => {
    if (!file) return;
    if (file.size > 256 * 1024) return;
    const text = await file.text();
    setForm((prev) => ({
      ...prev,
      privateKeyPem: text,
      keyLabel: prev.keyLabel.trim() || file.name,
      vaultKeyId: "",
      localKeyId: "",
    }));
  };

  const isServerPresetSelected = Boolean(form.presetAlias.trim());
  const selectedServerPreset = serverPresets.find(
    (item) => item.alias === form.presetAlias.trim(),
  );
  const keyInspection = form.privateKeyPem.trim()
    ? inspectOpenSshPrivateKey(form.privateKeyPem)
    : null;
  const hasPresets =
    serverPresets.length > 0 ||
    ownerProfiles.length > 0 ||
    localProfiles.length > 0;

  const suggestedPubKey =
    authFailure?.suggested_public_key_openssh ??
    managedKeypair?.public_key_openssh ??
    null;
  const authInstallSnippet = suggestedPubKey
    ? `mkdir -p ~/.ssh && chmod 700 ~/.ssh && printf '%s\\n' '${suggestedPubKey.replace(/'/g, "'\\''")}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys`
    : null;

  return (
    <>
      <div className="host-connect-note">{t("hostDlg.sshNote")}</div>
      <div className="host-connect-fields">
        <div className="host-connect-field">
          {creating ? (
            <div className="host-connect-create">
              <label htmlFor="ssh-project-name">
                {t("hostDlg.projectName")}
              </label>
              <input
                id="ssh-project-name"
                className="settings-input"
                value={name}
                onChange={(e) => setName(e.target.value)}
                disabled={busy}
                autoFocus
              />
            </div>
          ) : (
            <>
              <span className="host-connect-label">{t("hostDlg.project")}</span>
              <strong data-testid="host-fixed-project">
                {project?.name ?? t("hostDlg.projectUnavailable")}
              </strong>
              {project && (
                <>
                  <code>{project.root || "."}</code>
                  {project.host_id && (
                    <code data-testid="host-fixed-identity">
                      {referenceLabels(
                        "host",
                        projects.map((row) => row.host_id),
                      )(project.host_id)}
                    </code>
                  )}
                </>
              )}
            </>
          )}
        </div>

        <div className="host-connect-field">
          <div className="host-connect-field-heading">
            <label htmlFor="ssh-config-preset">
              {t("hostDlg.ssh.presetLabel")}
            </label>
            <button
              type="button"
              className="ghost-btn"
              disabled={busy || loadingConfigHosts}
              onClick={onReloadConfigHosts}
            >
              {loadingConfigHosts
                ? t("hostDlg.ssh.loadingPresets")
                : t("hostDlg.ssh.reloadPresets")}
            </button>
          </div>
          <select
            id="ssh-config-preset"
            className="settings-input"
            value={selectedPreset}
            disabled={busy || !hasPresets}
            onChange={(e) => applyPreset(e.target.value)}
          >
            <option value="">
              {hasPresets
                ? t("hostDlg.ssh.presetPlaceholder")
                : t("hostDlg.ssh.presetEmpty")}
            </option>
            {serverPresets.length > 0 && (
              <optgroup label={t("hostDlg.ssh.groupServer")}>
                {serverPresets.map((entry) => (
                  <option
                    key={`server:${entry.alias}`}
                    value={`server:${entry.alias}`}
                  >
                    {entry.alias} (••••••)
                  </option>
                ))}
              </optgroup>
            )}
            {ownerProfiles.length > 0 && (
              <optgroup label={t("hostDlg.ssh.groupVault")}>
                {ownerProfiles.map((profile) => (
                  <option key={`vault:${profile.id}`} value={`vault:${profile.id}`}>
                    {profile.label} ({profile.host}
                    {profile.port && profile.port !== 22
                      ? `:${profile.port}`
                      : ""}
                    )
                  </option>
                ))}
              </optgroup>
            )}
            {localProfiles.length > 0 && (
              <optgroup label={t("hostDlg.ssh.groupLocal")}>
                {localProfiles.map((profile) => (
                  <option key={`local:${profile.id}`} value={`local:${profile.id}`}>
                    {profile.label} ({profile.host}
                    {profile.port && profile.port !== 22
                      ? `:${profile.port}`
                      : ""}
                    )
                  </option>
                ))}
              </optgroup>
            )}
          </select>
          {selectedPreset.startsWith("vault:") && (
            <div className="ssh-actions-row">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => {
                  const id = selectedPreset.slice("vault:".length);
                  onDeleteVaultProfile(id);
                  setSelectedPreset("");
                }}
              >
                {t("hostDlg.ssh.deleteProfile")}
              </button>
            </div>
          )}
          {selectedPreset.startsWith("local:") && (
            <div className="ssh-actions-row">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => {
                  const id = selectedPreset.slice("local:".length);
                  onDeleteLocalProfile(id);
                  setSelectedPreset("");
                }}
              >
                {t("hostDlg.ssh.deleteProfile")}
              </button>
            </div>
          )}
        </div>

        {isServerPresetSelected ? (
          <div
            className="ssh-preset-masked-box"
            data-testid="ssh-server-preset-masked"
          >
            <div className="ssh-masked-row">
              <strong>{form.presetAlias}</strong>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy}
                onClick={() => {
                  setSelectedPreset("");
                  setForm((prev) => ({
                    ...prev,
                    presetAlias: "",
                    host: "",
                    port: "",
                    username: "",
                  }));
                }}
              >
                {t("hostDlg.ssh.switchCustom")}
              </button>
            </div>
            <div className="ssh-masked-row">
              <span>{t("hostDlg.ssh.hostLabel")}</span>
              <code>••••••</code>
            </div>
            <div className="ssh-masked-row">
              <span>{t("hostDlg.ssh.identityLabel")}</span>
              <code>
                {selectedServerPreset?.has_identity_file
                  ? "•••••• (~/.ssh/config)"
                  : "••••••"}
              </code>
            </div>
            <small className="host-connect-hint">
              {t("hostDlg.ssh.serverPresetHint")}
            </small>
          </div>
        ) : (
          <>
            <div className="host-connect-field">
              <span className="host-connect-label">
                {t("hostDlg.ssh.storageModeLabel")}
              </span>
              <div className="ssh-storage-toggle">
                <button
                  type="button"
                  className="auth-tab-btn"
                  data-active={form.storageMode === "browser_local"}
                  data-testid="ssh-storage-browser"
                  disabled={busy}
                  onClick={() =>
                    setForm((prev) => ({
                      ...prev,
                      storageMode: "browser_local",
                      vaultKeyId: "",
                    }))
                  }
                >
                  {t("hostDlg.ssh.storageBrowser")}
                </button>
                <button
                  type="button"
                  className="auth-tab-btn"
                  data-active={form.storageMode === "server_vault"}
                  data-testid="ssh-storage-vault"
                  disabled={busy}
                  onClick={() =>
                    setForm((prev) => ({
                      ...prev,
                      storageMode: "server_vault",
                      localKeyId: "",
                    }))
                  }
                >
                  {t("hostDlg.ssh.storageVault")}
                </button>
              </div>
              <small className="host-connect-hint">
                {form.storageMode === "server_vault"
                  ? t("hostDlg.ssh.storageVaultHint")
                  : t("hostDlg.ssh.storageBrowserHint")}
              </small>
            </div>

            <div className="ssh-grid">
              <div className="host-connect-field">
                <label htmlFor="ssh-target-host">
                  {t("hostDlg.ssh.hostLabel")}
                </label>
                <input
                  id="ssh-target-host"
                  className="settings-input"
                  value={form.host}
                  onChange={(e) =>
                    setForm((prev) => ({ ...prev, host: e.target.value }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.hostPlaceholder")}
                  autoComplete="off"
                  spellCheck={false}
                />
              </div>
              <div className="host-connect-field ssh-port-col">
                <label htmlFor="ssh-target-port">
                  {t("hostDlg.ssh.portLabel")}
                </label>
                <input
                  id="ssh-target-port"
                  className="settings-input"
                  value={form.port}
                  onChange={(e) =>
                    setForm((prev) => ({ ...prev, port: e.target.value }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.portPlaceholder")}
                  inputMode="numeric"
                />
              </div>
              <div className="host-connect-field">
                <label htmlFor="ssh-target-user">
                  {t("hostDlg.ssh.userLabel")}
                </label>
                <input
                  id="ssh-target-user"
                  className="settings-input"
                  value={form.username}
                  onChange={(e) =>
                    setForm((prev) => ({ ...prev, username: e.target.value }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.userPlaceholder")}
                  autoComplete="off"
                  spellCheck={false}
                />
              </div>
            </div>
          </>
        )}

        <div className="host-connect-field">
          <label htmlFor="ssh-workspace-root">
            {t("hostDlg.ssh.workspaceLabel")}
          </label>
          <input
            id="ssh-workspace-root"
            className="settings-input"
            value={form.workspaceRoot}
            onChange={(e) =>
              setForm((prev) => ({ ...prev, workspaceRoot: e.target.value }))
            }
            disabled={busy}
            placeholder={
              creating
                ? t("hostDlg.ssh.workspacePlaceholder")
                : (project?.root ?? t("hostDlg.ssh.workspacePlaceholder"))
            }
            autoComplete="off"
            spellCheck={false}
          />
          <small className="host-connect-hint">
            {t("hostDlg.ssh.workspaceHint")}
          </small>
        </div>

        {!isServerPresetSelected && (
          <div className="host-connect-field">
            <div className="host-connect-field-heading">
              <label htmlFor="ssh-saved-key-select">
                {t("hostDlg.ssh.identityLabel")}
              </label>
              <div className="ssh-actions-row">
                <input
                  ref={fileInputRef}
                  type="file"
                  hidden
                  onChange={(e) => {
                    const file = e.target.files?.[0];
                    e.target.value = "";
                    void handleKeyFilePick(file);
                  }}
                />
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy}
                  onClick={() => fileInputRef.current?.click()}
                >
                  {t("hostDlg.ssh.pickKeyFile")}
                </button>
                {form.storageMode === "browser_local" && (
                  <button
                    type="button"
                    className="ghost-btn"
                    data-testid="ssh-clear-local-cache"
                    disabled={busy}
                    onClick={() => {
                      onClearLocalCache();
                      setSelectedPreset("");
                    }}
                  >
                    {t("hostDlg.ssh.clearLocalCache")}
                  </button>
                )}
              </div>
            </div>

            {form.storageMode === "server_vault" && ownerKeys.length > 0 && (
              <div className="ssh-actions-row">
                <select
                  id="ssh-saved-key-select"
                  className="settings-input"
                  value={form.vaultKeyId}
                  disabled={busy}
                  onChange={(e) =>
                    setForm((prev) => ({
                      ...prev,
                      vaultKeyId: e.target.value,
                      privateKeyPem: e.target.value ? "" : prev.privateKeyPem,
                    }))
                  }
                >
                  <option value="">{t("hostDlg.ssh.savedKeyNone")}</option>
                  {ownerKeys.map((k) => (
                    <option key={k.key_id} value={k.key_id}>
                      {k.label} · {k.fingerprint_sha256.slice(0, 18)}
                      {k.encrypted ? " (encrypted)" : ""}
                    </option>
                  ))}
                </select>
                {form.vaultKeyId && (
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => onDeleteVaultKey(form.vaultKeyId)}
                  >
                    {t("hostDlg.ssh.deleteKey")}
                  </button>
                )}
              </div>
            )}

            {form.storageMode === "browser_local" && localKeys.length > 0 && (
              <div className="ssh-actions-row">
                <select
                  id="ssh-saved-key-select"
                  className="settings-input"
                  value={form.localKeyId}
                  disabled={busy}
                  onChange={(e) =>
                    setForm((prev) => ({
                      ...prev,
                      localKeyId: e.target.value,
                      privateKeyPem: e.target.value ? "" : prev.privateKeyPem,
                    }))
                  }
                >
                  <option value="">{t("hostDlg.ssh.savedKeyNone")}</option>
                  {localKeys.map((k) => (
                    <option key={k.key_id} value={k.key_id}>
                      {k.label} (IndexedDB)
                    </option>
                  ))}
                </select>
                {form.localKeyId && (
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => onDeleteLocalKey(form.localKeyId)}
                  >
                    {t("hostDlg.ssh.deleteKey")}
                  </button>
                )}
              </div>
            )}

            {form.privateKeyPem.trim() && keyInspection?.valid && !keyInspection.encrypted ? (
              <div
                className="ssh-preset-masked-box"
                data-testid="ssh-plaintext-key-masked"
              >
                <div className="ssh-masked-row">
                  <code>
                    •••••• ({form.keyLabel || t("hostDlg.ssh.plaintextKeyMasked")})
                  </code>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() =>
                      setForm((prev) => ({
                        ...prev,
                        privateKeyPem: "",
                        keyLabel: "",
                      }))
                    }
                  >
                    {t("hostDlg.ssh.clearKeyInput")}
                  </button>
                </div>
                <small className="host-connect-hint">
                  {form.storageMode === "browser_local"
                    ? t("hostDlg.ssh.plaintextPolicy2aHint")
                    : t("hostDlg.ssh.vaultUploadMaskedHint")}
                </small>
              </div>
            ) : (
              <textarea
                id="ssh-private-key-pem"
                className="settings-input ssh-key-textarea"
                value={form.privateKeyPem}
                onChange={(e) =>
                  setForm((prev) => ({
                    ...prev,
                    privateKeyPem: e.target.value,
                    vaultKeyId: "",
                    localKeyId: "",
                  }))
                }
                disabled={busy}
                placeholder={t("hostDlg.ssh.keyPemPlaceholder")}
                spellCheck={false}
                autoComplete="off"
              />
            )}

            {keyInspection && !keyInspection.valid && (
              <small className="host-connect-error">
                {t("hostDlg.ssh.invalidKeyPem")}
              </small>
            )}
            {keyInspection?.valid &&
              keyInspection.encrypted &&
              form.storageMode === "browser_local" && (
                <label className="ssh-masked-row">
                  <span>{t("hostDlg.ssh.saveEncryptedLocalLabel")}</span>
                  <input
                    type="checkbox"
                    checked={form.saveEncryptedKeyToBrowser}
                    disabled={busy}
                    onChange={(e) =>
                      setForm((prev) => ({
                        ...prev,
                        saveEncryptedKeyToBrowser: e.target.checked,
                      }))
                    }
                  />
                </label>
              )}
          </div>
        )}

        <div className="host-connect-field">
          <label htmlFor="ssh-key-passphrase">
            {t("hostDlg.ssh.passphraseLabel")}
          </label>
          <input
            id="ssh-key-passphrase"
            className="settings-input"
            type="password"
            value={form.passphrase}
            onChange={(e) =>
              setForm((prev) => ({ ...prev, passphrase: e.target.value }))
            }
            disabled={busy}
            placeholder={t("hostDlg.ssh.passphrasePlaceholder")}
            autoComplete="off"
          />
        </div>
        <small className="host-connect-hint">
          {t("hostDlg.ssh.authPolicyHint")}
        </small>

        {!isServerPresetSelected && (
          <div className="host-connect-field">
            <div className="host-connect-field-heading">
              <span className="host-connect-label">
                {t("hostDlg.ssh.proxyJumpLabel")}
              </span>
              <button
                type="button"
                className="ghost-btn"
                disabled={busy || form.proxyJump.length >= 8}
                onClick={() =>
                  setForm((prev) => ({
                    ...prev,
                    proxyJump: [...prev.proxyJump, newHopDraft()],
                  }))
                }
              >
                {t("hostDlg.ssh.addJump")}
              </button>
            </div>
            {form.proxyJump.map((hop, idx) => (
              <div key={hop.id} className="ssh-hop-row">
                <input
                  aria-label={t("hostDlg.ssh.jumpHostAria", { index: idx + 1 })}
                  className="settings-input"
                  value={hop.host}
                  onChange={(e) =>
                    setForm((prev) => ({
                      ...prev,
                      proxyJump: prev.proxyJump.map((item) =>
                        item.id === hop.id
                          ? { ...item, host: e.target.value }
                          : item,
                      ),
                    }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.jumpHostPlaceholder")}
                  spellCheck={false}
                />
                <input
                  aria-label={t("hostDlg.ssh.jumpUserAria", { index: idx + 1 })}
                  className="settings-input"
                  value={hop.username}
                  onChange={(e) =>
                    setForm((prev) => ({
                      ...prev,
                      proxyJump: prev.proxyJump.map((item) =>
                        item.id === hop.id
                          ? { ...item, username: e.target.value }
                          : item,
                      ),
                    }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.userPlaceholder")}
                  spellCheck={false}
                />
                <input
                  aria-label={t("hostDlg.ssh.jumpPortAria", { index: idx + 1 })}
                  className="settings-input ssh-hop-port"
                  value={hop.port}
                  onChange={(e) =>
                    setForm((prev) => ({
                      ...prev,
                      proxyJump: prev.proxyJump.map((item) =>
                        item.id === hop.id
                          ? { ...item, port: e.target.value }
                          : item,
                      ),
                    }))
                  }
                  disabled={busy}
                  placeholder={t("hostDlg.ssh.portPlaceholder")}
                  inputMode="numeric"
                />
                {form.storageMode === "server_vault" && ownerKeys.length > 0 ? (
                  <select
                    aria-label={t("hostDlg.ssh.jumpKeyAria", {
                      index: idx + 1,
                    })}
                    className="settings-input"
                    value={hop.vaultKeyId}
                    disabled={busy}
                    onChange={(e) =>
                      setForm((prev) => ({
                        ...prev,
                        proxyJump: prev.proxyJump.map((item) =>
                          item.id === hop.id
                            ? { ...item, vaultKeyId: e.target.value }
                            : item,
                        ),
                      }))
                    }
                  >
                    <option value="">{t("hostDlg.ssh.savedKeyNone")}</option>
                    {ownerKeys.map((k) => (
                      <option key={k.key_id} value={k.key_id}>
                        {k.label}
                      </option>
                    ))}
                  </select>
                ) : (
                  <span />
                )}
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy}
                  onClick={() =>
                    setForm((prev) => ({
                      ...prev,
                      proxyJump: prev.proxyJump.filter(
                        (item) => item.id !== hop.id,
                      ),
                    }))
                  }
                >
                  {t("hostDlg.ssh.removeJump")}
                </button>
              </div>
            ))}
          </div>
        )}

        <details className="ssh-advanced-details">
          <summary>{t("hostDlg.ssh.advancedSummary")}</summary>
          <div className="host-connect-fields ssh-advanced-body">
            <div className="host-connect-field">
              <label htmlFor="ssh-remote-state-dir">
                {t("hostDlg.ssh.stateDirLabel")}
              </label>
              <input
                id="ssh-remote-state-dir"
                className="settings-input"
                value={form.remoteStateDir}
                onChange={(e) =>
                  setForm((prev) => ({
                    ...prev,
                    remoteStateDir: e.target.value,
                  }))
                }
                disabled={busy}
                placeholder={t("hostDlg.ssh.stateDirPlaceholder")}
                spellCheck={false}
              />
            </div>

            <div className="host-connect-field">
              <div className="host-connect-field-heading">
                <span className="host-connect-label">
                  {t("hostDlg.ssh.managedKeyTitle")}
                </span>
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy || loadingKeypair}
                  onClick={onEnsureKeypair}
                >
                  {loadingKeypair
                    ? t("hostDlg.ssh.loadingKeypair")
                    : t("hostDlg.ssh.ensureKeypair")}
                </button>
              </div>
              {managedKeypair && (
                <div className="ssh-keypair-box">
                  <div className="host-connect-hint">
                    <code>{managedKeypair.fingerprint_sha256}</code>
                  </div>
                  <pre className="ssh-code-block">
                    {managedKeypair.public_key_openssh}
                  </pre>
                  <div className="ssh-actions-row">
                    <button
                      type="button"
                      className="ghost-btn"
                      onClick={() =>
                        void copyText(
                          "managed-pub",
                          managedKeypair.public_key_openssh,
                        )
                      }
                    >
                      {copiedId === "managed-pub"
                        ? t("hostDlg.ssh.copied")
                        : t("hostDlg.ssh.copyPublicKey")}
                    </button>
                  </div>
                </div>
              )}
            </div>
          </div>
        </details>
      </div>

      {hostKeyChallenge && (
        <div
          className="ssh-notice-bar"
          data-tone="warn"
          role="alertdialog"
          aria-labelledby="ssh-tofu-title"
          data-testid="ssh-tofu-challenge"
        >
          <strong id="ssh-tofu-title">{t("hostDlg.ssh.tofuTitle")}</strong>
          <p className="host-connect-hint">
            {t("hostDlg.ssh.tofuDesc", {
              role:
                hostKeyChallenge.hop_role === "jump"
                  ? t("hostDlg.ssh.hopJump")
                  : t("hostDlg.ssh.hopTarget"),
              hop: hostKeyChallenge.hop_index + 1,
              host: hostKeyChallenge.host,
              port: hostKeyChallenge.port,
              keyType: hostKeyChallenge.key_type,
            })}
          </p>
          <pre className="ssh-code-block">
            {hostKeyChallenge.fingerprint_sha256}
          </pre>
          <div className="ssh-actions-row">
            <button
              type="button"
              className="primary-btn"
              disabled={busy}
              onClick={() => onApproveHostKey(hostKeyChallenge)}
            >
              {t("hostDlg.ssh.trustAndContinue")}
            </button>
            <button
              type="button"
              className="ghost-btn"
              disabled={busy}
              onClick={onCancelHostKey}
            >
              {t("hostDlg.ssh.cancelTrust")}
            </button>
          </div>
        </div>
      )}

      {hostKeyMismatch && (
        <div
          className="ssh-notice-bar"
          data-tone="danger"
          role="alert"
          data-testid="ssh-host-key-mismatch"
        >
          <strong>{t("hostDlg.ssh.mismatchTitle")}</strong>
          <p className="host-connect-hint">
            {t("hostDlg.ssh.mismatchDesc", {
              host: hostKeyMismatch.host,
              port: hostKeyMismatch.port,
              keyType: hostKeyMismatch.key_type,
            })}
          </p>
          <pre className="ssh-code-block">
            {hostKeyMismatch.fingerprint_sha256}
          </pre>
          <div className="ssh-actions-row">
            <button
              type="button"
              className="ghost-btn"
              disabled={busy}
              onClick={() =>
                onRemoveKnownHost(hostKeyMismatch.host, hostKeyMismatch.port)
              }
            >
              {t("hostDlg.ssh.removeKnownHost")}
            </button>
          </div>
        </div>
      )}

      {authFailure && (
        <div
          className="ssh-notice-bar"
          data-tone="danger"
          role="alert"
          data-testid="ssh-auth-guidance"
        >
          <strong>{t("hostDlg.ssh.authFailedTitle")}</strong>
          <p className="host-connect-hint">
            {t("hostDlg.ssh.authFailedDesc", {
              user: authFailure.username,
              host: authFailure.host,
              port: authFailure.port,
            })}
          </p>
          {authFailure.tried_sources.length > 0 && (
            <div className="host-connect-hint">
              {t("hostDlg.ssh.triedSources", {
                sources: authFailure.tried_sources.join(", "),
              })}
            </div>
          )}
          <div className="host-connect-hint">{authFailure.install_guidance}</div>
          {suggestedPubKey ? (
            <>
              <pre className="ssh-code-block">{suggestedPubKey}</pre>
              <div className="ssh-actions-row">
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => void copyText("auth-pub", suggestedPubKey)}
                >
                  {copiedId === "auth-pub"
                    ? t("hostDlg.ssh.copied")
                    : t("hostDlg.ssh.copyPublicKey")}
                </button>
                {authInstallSnippet && (
                  <button
                    type="button"
                    className="ghost-btn"
                    onClick={() =>
                      void copyText("auth-cmd", authInstallSnippet)
                    }
                  >
                    {copiedId === "auth-cmd"
                      ? t("hostDlg.ssh.copied")
                      : t("hostDlg.ssh.copyInstallCmd")}
                  </button>
                )}
                <button
                  type="button"
                  className="primary-btn"
                  disabled={busy}
                  onClick={onRetryConnect}
                >
                  {t("hostDlg.ssh.retryAfterKeySetup")}
                </button>
              </div>
            </>
          ) : (
            <div className="ssh-actions-row">
              <button
                type="button"
                className="ghost-btn"
                disabled={busy || loadingKeypair}
                onClick={onEnsureKeypair}
              >
                {t("hostDlg.ssh.ensureKeypair")}
              </button>
            </div>
          )}
        </div>
      )}

      {binaryMissing && (
        <div
          className="ssh-notice-bar"
          data-tone="danger"
          role="alert"
          data-testid="ssh-binary-missing"
        >
          <strong>{t("hostDlg.ssh.binaryMissingTitle")}</strong>
          <p className="host-connect-hint">
            {t("hostDlg.ssh.binaryMissingDesc", {
              triple: binaryMissing.target_triple,
              path: binaryMissing.expected_path,
            })}
          </p>
        </div>
      )}
    </>
  );
}
