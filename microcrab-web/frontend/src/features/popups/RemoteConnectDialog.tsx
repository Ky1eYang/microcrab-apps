import { referenceLabels } from "../referenceLabels";
import { useEffect, useRef, useState } from "react";
import { useApp, useAppStore } from "../../state";
import { hostReadiness } from "../../state/host-readiness";
import { t } from "../../i18n";
import { hostTerminalCode } from "../../client/host-quarantine";
import { CommandError } from "../../client/errors";
import type {
  SshApprovedHostKey,
  SshAuthFailureDetails,
  SshConfigCatalog,
  SshHostBinaryMissingDetails,
  SshHostKeyChallenge,
  SshHostKeyMismatch,
  SshManagedKeypair,
  SshMaskedServerPreset,
  SshOwnerKeyMeta,
  SshOwnerProfile,
} from "../../client/host";
import {
  clearAllSshLocalCache,
  deleteLocalKey,
  deleteLocalProfile,
  deleteLocalProfilesForProject,
  getLocalKeyPem,
  inspectOpenSshPrivateKey,
  listLocalKeys,
  listLocalProfiles,
  saveLocalEncryptedKey,
  saveLocalProfile,
  type LocalSshKeyMeta,
  type LocalSshProfile,
} from "../../client/ssh-local-store";
import {
  buildSshLocator,
  hostCarrier,
  hostLocator,
  hostPreferenceScope,
} from "../../client/host-locators";
import { Icon } from "../shared";
import {
  buildSshPayload,
  createEmptySshForm,
  parseSshUrlToDraft,
  SshConnectSection,
  type SshFormState,
} from "./SshConnectSection";
import "../../styles/host-connection.css";

const hostStatusKeys = new Set<string>([
  "detached",
  "connecting",
  "pairing",
  "reconciling",
  "unready",
  "ready",
  "suspended",
  "binding_mismatch",
  "host_preflight_unsupported",
]);
/** Localized lazily so a live locale switch re-renders with the active dictionary. */
export const hostStatus: Record<string, string> = new Proxy(
  {} as Record<string, string>,
  {
    get: (_, k) =>
      typeof k === "string" && hostStatusKeys.has(k)
        ? t("host.status." + k)
        : undefined,
    has: (_, k) => typeof k === "string" && hostStatusKeys.has(k),
  },
);
/** Labels include catalog readiness while the underlying Host transport remains connected. */
export function hostStatusLabel(status: string): string {
  const labels: Record<string, string> = {
    loading_catalog: t("host.readiness.loading"),
    catalog_error: t("host.readiness.catalogError"),
    project_mismatch: t("host.readiness.projectMismatch"),
  };
  return labels[status] ?? hostStatus[status] ?? hostStatus.detached;
}
const hostReasonKeys = new Set<string>([
  "loading_catalog",
  "pairing_expired",
  "host_pairing_expired",
  "pairing_rejected",
  "resume_rejected",
  "bridge_upgrade_required",
  "pairing_required",
  "handshake_timeout",
  "workspace_conflict",
  "workspace_mismatch",
  "directory_not_allowed",
  "host_reconciliation_required",
  "binding_mismatch",
  "host_preflight_unsupported",
  "disconnected",
  "connection_failed",
  "connection_timeout",
  "timed_out",
]);
/** Localized lazily so a live locale switch re-renders with the active dictionary. */
export const hostReason: Record<string, string> = new Proxy(
  {} as Record<string, string>,
  {
    get: (_, k) =>
      typeof k === "string" && hostReasonKeys.has(k)
        ? t("host.reason." + (k === "host_pairing_expired" ? "pairing_expired" : k))
        : undefined,
    has: (_, k) => typeof k === "string" && hostReasonKeys.has(k),
  },
);
// Current bridges report pairing_denied; older records use pairing_rejected.
// Both identify the same rejected one-use code and share its existing copy.
hostReasonKeys.add("pairing_denied");
export function RemoteConnectDialog() {
  const { state, dispatch } = useApp();
  const store = useAppStore();
  const [mode, setMode] = useState("relay");
  const remotePopup =
    state.popup.type === "remoteConnect" ? state.popup : undefined;
  const creating = state.popup.type === "createProject";
  const projectId = remotePopup?.projectId ?? "";
  const readiness = hostReadiness(state, projectId);
  const terminal = hostTerminalCode(readiness.status);
  const [endpoint, setEndpoint] = useState(remotePopup?.endpoint ?? "");
  const [recover, setRecover] = useState(false);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const [error, setError] = useState(remotePopup?.error ?? "");
  const [name, setName] = useState("");
  const [directory, setDirectory] = useState(".");
  const [sshForm, setSshForm] = useState<SshFormState>(() =>
    createEmptySshForm(),
  );
  const [approvedHostKeys, setApprovedHostKeys] = useState<
    SshApprovedHostKey[]
  >([]);
  const [serverPresets, setServerPresets] = useState<SshMaskedServerPreset[]>(
    [],
  );
  const [ownerProfiles, setOwnerProfiles] = useState<SshOwnerProfile[]>([]);
  const [ownerKeys, setOwnerKeys] = useState<SshOwnerKeyMeta[]>([]);
  const [localProfiles, setLocalProfiles] = useState<LocalSshProfile[]>([]);
  const [localKeys, setLocalKeys] = useState<LocalSshKeyMeta[]>([]);
  const [loadingConfigHosts, setLoadingConfigHosts] = useState(false);
  const [managedKeypair, setManagedKeypair] =
    useState<SshManagedKeypair | null>(null);
  const [loadingKeypair, setLoadingKeypair] = useState(false);
  const [hostKeyChallenge, setHostKeyChallenge] =
    useState<SshHostKeyChallenge | null>(null);
  const [hostKeyMismatch, setHostKeyMismatch] =
    useState<SshHostKeyMismatch | null>(null);
  const [authFailure, setAuthFailure] =
    useState<SshAuthFailureDetails | null>(null);
  const [binaryMissing, setBinaryMissing] =
    useState<SshHostBinaryMissingDetails | null>(null);
  const loadedPresetsRef = useRef(false);
  const prevProjectIdRef = useRef(projectId);
  const project = state.projects.find((p) => p.id === projectId);
  const locator = hostLocator(
    hostPreferenceScope(state.apiBase, state.authSession),
    project,
  );
  const connection =
    state.hostConnection?.projectId === projectId
      ? state.hostConnection
      : undefined;
  const locatorCarrier = locator ? hostCarrier(locator) : null;
  const showAddress =
    creating ||
    recover ||
    !locator ||
    connection?.recoverAddress ||
    (mode === "grpc" && locatorCarrier !== "grpc") ||
    (mode === "relay" && locatorCarrier === "grpc");
  const connected = connection?.connected === true;
  const canControl = connection?.localControl !== false;
  useEffect(() => {
    const prevProjectId = prevProjectIdRef.current;
    prevProjectIdRef.current = projectId;
    const transitioningFromCreate = prevProjectId === "" && projectId !== "";
    setEndpoint(locator ?? remotePopup?.endpoint ?? "");
    setRecover(false);
    setError(remotePopup?.error ?? "");
    setCode("");
    if (!transitioningFromCreate) {
      setApprovedHostKeys([]);
      setHostKeyChallenge(null);
      setHostKeyMismatch(null);
      setAuthFailure(null);
      setBinaryMissing(null);
    }
    const candidateSshUrl =
      locator && hostCarrier(locator) === "ssh"
        ? locator
        : remotePopup?.endpoint && hostCarrier(remotePopup.endpoint) === "ssh"
          ? remotePopup.endpoint
          : "";
    if (candidateSshUrl) {
      const parsed = parseSshUrlToDraft(candidateSshUrl);
      setSshForm((prev) => ({
        ...(transitioningFromCreate ? prev : createEmptySshForm()),
        host: parsed.host ?? (transitioningFromCreate ? prev.host : ""),
        port: parsed.port ?? (transitioningFromCreate ? prev.port : ""),
        username:
          parsed.username ?? (transitioningFromCreate ? prev.username : ""),
      }));
    } else if (!transitioningFromCreate) {
      setSshForm(createEmptySshForm());
    }
    if (
      (locator && hostCarrier(locator) === "grpc") ||
      (!locator && remotePopup?.transport === "grpc")
    )
      setMode("grpc");
    else if (
      (locator && hostCarrier(locator) === "ssh") ||
      (!locator && remotePopup?.transport === "ssh")
    )
      setMode("ssh");
    else setMode((current) => (current === "ssh" ? "ssh" : "relay"));
  }, [projectId, locator]);

  const reloadLocalSshCache = async () => {
    try {
      const [profiles, keys] = await Promise.all([
        listLocalProfiles(),
        listLocalKeys(),
      ]);
      setLocalProfiles(profiles);
      setLocalKeys(keys);
    } catch {
      setLocalProfiles([]);
      setLocalKeys([]);
    }
  };

  const reloadConfigHosts = async () => {
    setLoadingConfigHosts(true);
    await reloadLocalSshCache();
    try {
      const res = (await dispatch({ type: "SshConfigHosts" })) as
        | Partial<SshConfigCatalog>
        | undefined;
      setServerPresets(
        Array.isArray(res?.server_presets) ? res.server_presets : [],
      );
      setOwnerProfiles(
        Array.isArray(res?.owner_profiles) ? res.owner_profiles : [],
      );
      setOwnerKeys(Array.isArray(res?.owner_keys) ? res.owner_keys : []);
      loadedPresetsRef.current = true;
    } catch {
      setServerPresets([]);
      setOwnerProfiles([]);
      setOwnerKeys([]);
    } finally {
      setLoadingConfigHosts(false);
    }
  };

  const handleDeleteVaultProfile = async (id: string) => {
    setBusy(true);
    try {
      await dispatch({ type: "SshDeleteVaultProfile", id });
      await reloadConfigHosts();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteVaultKey = async (id: string) => {
    setBusy(true);
    try {
      await dispatch({ type: "SshDeleteVaultKey", id });
      setSshForm((prev) =>
        prev.vaultKeyId === id ? { ...prev, vaultKeyId: "" } : prev,
      );
      await reloadConfigHosts();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteLocalProfile = async (id: string) => {
    setBusy(true);
    try {
      await deleteLocalProfile(id);
      await reloadLocalSshCache();
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteLocalKey = async (id: string) => {
    setBusy(true);
    try {
      await deleteLocalKey(id);
      setSshForm((prev) =>
        prev.localKeyId === id ? { ...prev, localKeyId: "" } : prev,
      );
      await reloadLocalSshCache();
    } finally {
      setBusy(false);
    }
  };

  const handleClearLocalCache = async () => {
    setBusy(true);
    try {
      await clearAllSshLocalCache();
      setSshForm((prev) => ({
        ...prev,
        localKeyId: "",
        privateKeyPem: "",
        keyLabel: "",
        passphrase: "",
      }));
      await reloadLocalSshCache();
      void dispatch({
        type: "ShowToast",
        text: t("hostDlg.ssh.localCacheCleared"),
      });
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    if (mode === "ssh" && !loadedPresetsRef.current) {
      void reloadConfigHosts();
    }
  }, [mode]);

  const ensureKeypair = async () => {
    setLoadingKeypair(true);
    try {
      const kp = (await dispatch({
        type: "SshEnsureKeypair",
      })) as SshManagedKeypair;
      setManagedKeypair(kp);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoadingKeypair(false);
    }
  };

  const removeKnownHost = async (host: string, port: number) => {
    setBusy(true);
    setError("");
    try {
      await dispatch({ type: "SshRemoveKnownHost", host, port });
      setHostKeyMismatch(null);
      setError(t("hostDlg.ssh.knownHostRemoved"));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const closeDialog = () => {
    setSshForm((prev) => ({
      ...prev,
      privateKeyPem: "",
      passphrase: "",
    }));
    dispatch({ type: "CloseRemoteConnectDialog" });
  };

  const connect = async (approvedOverride?: SshApprovedHostKey[]) => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError("");
    setHostKeyChallenge(null);
    setHostKeyMismatch(null);
    setAuthFailure(null);
    setBinaryMissing(null);
    const popup = state.popup;
    const owner = state.authSession?.principal?.owner;
    const current = () =>
      store.getSnapshot().popup === popup &&
      store.getSnapshot().authSession?.principal?.owner === owner;
    const freshCode = code.trim() || undefined;
    // Clear the one-use input before awaiting an uncertain network response.
    setCode("");
    const effectiveApproved = approvedOverride ?? approvedHostKeys;
    const sshPort = Number.parseInt(sshForm.port.trim(), 10);
    const effectiveHost = sshForm.presetAlias.trim() || sshForm.host.trim();
    const effectiveEndpoint =
      mode === "ssh"
        ? sshForm.presetAlias.trim()
          ? `ssh://${sshForm.presetAlias.trim()}`
          : buildSshLocator(
              effectiveHost,
              sshForm.username,
              Number.isInteger(sshPort) && sshPort > 0 ? sshPort : undefined,
            )
        : endpoint.trim();
    let sshPayload: import("../../client/host").SshConnectParams | undefined;
    let resolvedLocalKeyId = sshForm.localKeyId.trim();
    try {
      if (mode === "ssh") {
        let vaultKeyOverride: string | undefined;
        let inlineKeyOverride: string | undefined;
        if (!sshForm.presetAlias.trim()) {
          if (sshForm.storageMode === "server_vault") {
            const rawPem = sshForm.privateKeyPem.trim();
            if (sshForm.host.trim()) {
              const saved = (await dispatch({
                type: "SshSaveVaultProfile",
                profile: {
                  ...(sshForm.profileId ? { id: sshForm.profileId } : {}),
                  ...(sshForm.profileLabel.trim()
                    ? { label: sshForm.profileLabel.trim() }
                    : {}),
                  host: sshForm.host.trim(),
                  ...(Number.isInteger(sshPort) && sshPort > 0
                    ? { port: sshPort }
                    : {}),
                  ...(sshForm.username.trim()
                    ? { username: sshForm.username.trim() }
                    : {}),
                  ...(sshForm.vaultKeyId.trim()
                    ? { vault_key_id: sshForm.vaultKeyId.trim() }
                    : {}),
                  ...(rawPem ? { private_key_pem: rawPem } : {}),
                  ...(sshForm.keyLabel.trim()
                    ? { key_label: sshForm.keyLabel.trim() }
                    : {}),
                  proxy_jump: sshForm.proxyJump
                    .filter((h) => h.host.trim())
                    .map((h) => {
                      const hp = Number.parseInt(h.port.trim(), 10);
                      return {
                        host: h.host.trim(),
                        ...(Number.isInteger(hp) && hp > 0 ? { port: hp } : {}),
                        ...(h.username.trim()
                          ? { username: h.username.trim() }
                          : {}),
                        ...(h.vaultKeyId.trim()
                          ? { vault_key_id: h.vaultKeyId.trim() }
                          : {}),
                      };
                    }),
                  ...(sshForm.workspaceRoot.trim()
                    ? { workspace_root: sshForm.workspaceRoot.trim() }
                    : {}),
                  ...(sshForm.remoteStateDir.trim()
                    ? { remote_state_dir: sshForm.remoteStateDir.trim() }
                    : {}),
                },
              })) as
                | {
                    profile?: SshOwnerProfile;
                    key?: SshOwnerKeyMeta | null;
                  }
                | undefined;
              vaultKeyOverride =
                saved?.key?.key_id ?? saved?.profile?.vault_key_id ?? undefined;
              if (saved?.profile) {
                setSshForm((prev) => ({
                  ...prev,
                  profileId: saved.profile!.id,
                  vaultKeyId: vaultKeyOverride ?? prev.vaultKeyId,
                  privateKeyPem: "",
                }));
              }
              await reloadConfigHosts();
            }
          } else {
            const rawPem = sshForm.privateKeyPem.trim();
            resolvedLocalKeyId = sshForm.localKeyId.trim();
            if (rawPem) {
              inlineKeyOverride = rawPem;
              const info = inspectOpenSshPrivateKey(rawPem);
              if (
                info.valid &&
                info.encrypted &&
                sshForm.saveEncryptedKeyToBrowser
              ) {
                const savedKey = await saveLocalEncryptedKey(
                  sshForm.keyLabel.trim() || sshForm.host.trim() || "SSH Key",
                  rawPem,
                );
                resolvedLocalKeyId = savedKey.key_id;
                setSshForm((prev) => ({
                  ...prev,
                  localKeyId: savedKey.key_id,
                }));
              }
            } else if (resolvedLocalKeyId) {
              const cachedPem = await getLocalKeyPem(resolvedLocalKeyId);
              if (cachedPem) inlineKeyOverride = cachedPem;
            }
            if (sshForm.host.trim()) {
              await saveLocalProfile({
                ...(sshForm.profileId ? { id: sshForm.profileId } : {}),
                ...(projectId ? { project_id: projectId } : {}),
                label: sshForm.profileLabel.trim() || sshForm.host.trim(),
                host: sshForm.host.trim(),
                ...(Number.isInteger(sshPort) && sshPort > 0
                  ? { port: sshPort }
                  : {}),
                ...(sshForm.username.trim()
                  ? { username: sshForm.username.trim() }
                  : {}),
                ...(resolvedLocalKeyId
                  ? { local_key_id: resolvedLocalKeyId }
                  : {}),
                proxy_jump: sshForm.proxyJump
                  .filter((h) => h.host.trim())
                  .map((h) => {
                    const hp = Number.parseInt(h.port.trim(), 10);
                    return {
                      host: h.host.trim(),
                      ...(Number.isInteger(hp) && hp > 0 ? { port: hp } : {}),
                      ...(h.username.trim()
                        ? { username: h.username.trim() }
                        : {}),
                    };
                  }),
                ...(sshForm.workspaceRoot.trim()
                  ? { workspace_root: sshForm.workspaceRoot.trim() }
                  : {}),
                ...(sshForm.remoteStateDir.trim()
                  ? { remote_state_dir: sshForm.remoteStateDir.trim() }
                  : {}),
              });
              await reloadLocalSshCache();
            }
          }
        }
        sshPayload = buildSshPayload(sshForm, creating, effectiveApproved, {
          vaultKeyId: vaultKeyOverride,
          inlinePrivateKey: inlineKeyOverride,
        });
      }
      const result = await dispatch(
        creating
          ? {
              type: "CreateConnectedProject",
              name: name.trim(),
              root:
                mode === "ssh"
                  ? sshForm.workspaceRoot.trim() || "~"
                  : directory.trim() || ".",
              endpoint: effectiveEndpoint,
              pairingToken: mode === "ssh" ? undefined : freshCode,
              transport:
                mode === "ssh" ? "ssh" : mode === "grpc" ? "grpc" : "relay",
              ssh: sshPayload,
            }
          : {
              type: "ConnectHost",
              projectId,
              endpoint:
                mode === "ssh" || showAddress ? effectiveEndpoint : undefined,
              pairingToken: mode === "ssh" ? undefined : freshCode,
              transport:
                mode === "ssh" ? "ssh" : mode === "grpc" ? "grpc" : "relay",
              ssh: sshPayload,
            },
      );
      if (!current()) return;
      if (result) {
        const connectedProjectId =
          store.getSnapshot().hostConnection?.projectId || projectId;
        if (
          mode === "ssh" &&
          !sshForm.presetAlias.trim() &&
          sshForm.storageMode === "browser_local" &&
          sshForm.host.trim() &&
          connectedProjectId
        ) {
          await saveLocalProfile({
            ...(sshForm.profileId ? { id: sshForm.profileId } : {}),
            project_id: connectedProjectId,
            label: sshForm.profileLabel.trim() || sshForm.host.trim(),
            host: sshForm.host.trim(),
            ...(Number.isInteger(sshPort) && sshPort > 0
              ? { port: sshPort }
              : {}),
            ...(sshForm.username.trim()
              ? { username: sshForm.username.trim() }
              : {}),
            ...(resolvedLocalKeyId
              ? { local_key_id: resolvedLocalKeyId }
              : {}),
            proxy_jump: sshForm.proxyJump
              .filter((h) => h.host.trim())
              .map((h) => {
                const hp = Number.parseInt(h.port.trim(), 10);
                return {
                  host: h.host.trim(),
                  ...(Number.isInteger(hp) && hp > 0 ? { port: hp } : {}),
                  ...(h.username.trim() ? { username: h.username.trim() } : {}),
                };
              }),
            ...(sshForm.workspaceRoot.trim()
              ? { workspace_root: sshForm.workspaceRoot.trim() }
              : {}),
            ...(sshForm.remoteStateDir.trim()
              ? { remote_state_dir: sshForm.remoteStateDir.trim() }
              : {}),
          }).catch(() => {});
        } else if (
          mode === "ssh" &&
          connectedProjectId &&
          (sshForm.presetAlias.trim() || sshForm.storageMode === "server_vault")
        ) {
          await deleteLocalProfilesForProject(connectedProjectId).catch(
            () => {},
          );
        }
        setSshForm((prev) => ({
          ...prev,
          privateKeyPem: "",
          passphrase: "",
        }));
        setApprovedHostKeys([]);
        dispatch({ type: "CloseRemoteConnectDialog" });
      } else setError(t("hostDlg.incomplete"));
    } catch (e) {
      const currentPopup = store.getSnapshot().popup;
      const sameOwner =
        store.getSnapshot().authSession?.principal?.owner === owner;
      if (!sameOwner || (currentPopup.type !== "createProject" && currentPopup.type !== "remoteConnect"))
        return;
      const provisionalId = (e as { provisionalProjectId?: string })
        ?.provisionalProjectId;
      if (provisionalId) {
        await dispatch({
          type: "OpenRemoteConnectDialog",
          projectId: provisionalId,
          error:
            e instanceof CommandError &&
            [
              "ssh_host_key_confirmation_required",
              "ssh_host_key_mismatch",
              "ssh_auth_failed",
              "ssh_host_binary_missing",
            ].includes(e.code)
              ? ""
              : e instanceof Error
                ? e.message
                : String(e),
          endpoint: effectiveEndpoint,
          transport: mode === "ssh" ? "ssh" : mode === "grpc" ? "grpc" : "relay",
        });
      }
      const errorCode = e instanceof CommandError ? e.code : undefined;
      const details = e instanceof CommandError ? e.details : undefined;
      if (errorCode === "ssh_host_key_confirmation_required" && details) {
        setHostKeyChallenge(details as unknown as SshHostKeyChallenge);
      } else if (errorCode === "ssh_host_key_mismatch" && details) {
        setHostKeyMismatch(details as unknown as SshHostKeyMismatch);
      } else if (errorCode === "ssh_auth_failed" && details) {
        setAuthFailure(details as unknown as SshAuthFailureDetails);
      } else if (errorCode === "ssh_host_binary_missing" && details) {
        setBinaryMissing(details as unknown as SshHostBinaryMissingDetails);
      } else if (
        errorCode === "resume_rejected" ||
        errorCode === "pairing_required"
      ) {
        setError(hostReason[errorCode]);
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      pending.current = false;
      setBusy(false);
    }
  };
  return (
    <div className="overlay host-connect-overlay">
      <div
        className="dialog remote-connect-dialog host-connect-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="host-connect-title"
        aria-busy={busy}
      >
        <div className="dialog-header">
          <h2 id="host-connect-title">
            {t(creating ? "hostDlg.newProjectTitle" : "hostDlg.title")}
          </h2>
          <button
            className="settings-close-btn"
            type="button"
            title={t("hostDlg.close")}
            aria-label={t("hostDlg.closeDialog")}
            onClick={closeDialog}
          >
            <Icon name="close" size={18} />
          </button>
        </div>
        <div className="host-connect-body">
          <div
            className="auth-type-tabs"
            role="group"
            aria-label={t("hostDlg.method")}
          >
            {[
              ["relay", t("hostDlg.relay")],
              ["grpc", t("hostDlg.grpc")],
              ["ssh", t("hostDlg.ssh")],
            ].map(([value, label]) => (
              <button
                key={value}
                type="button"
                className="auth-tab-btn"
                disabled={busy}
                data-active={mode === value}
                aria-pressed={mode === value}
                onClick={() => {
                  setMode(value);
                  if (value === "ssh") return;
                  const current = hostCarrier(endpoint || locator || "");
                  if (
                    (value === "grpc" && current !== "grpc") ||
                    (value === "relay" && current === "grpc")
                  )
                    setEndpoint("");
                }}
              >
                {label}
              </button>
            ))}
          </div>
          {mode === "ssh" ? (
            <>
              <SshConnectSection
                creating={creating}
                busy={busy}
                project={project}
                projects={state.projects}
                name={name}
                setName={setName}
                form={sshForm}
                setForm={setSshForm}
                serverPresets={serverPresets}
                ownerProfiles={ownerProfiles}
                ownerKeys={ownerKeys}
                localProfiles={localProfiles}
                localKeys={localKeys}
                loadingConfigHosts={loadingConfigHosts}
                onReloadConfigHosts={() => void reloadConfigHosts()}
                onDeleteVaultProfile={(id) => void handleDeleteVaultProfile(id)}
                onDeleteVaultKey={(id) => void handleDeleteVaultKey(id)}
                onDeleteLocalProfile={(id) => void handleDeleteLocalProfile(id)}
                onDeleteLocalKey={(id) => void handleDeleteLocalKey(id)}
                onClearLocalCache={() => void handleClearLocalCache()}
                managedKeypair={managedKeypair}
                loadingKeypair={loadingKeypair}
                onEnsureKeypair={() => void ensureKeypair()}
                hostKeyChallenge={hostKeyChallenge}
                hostKeyMismatch={hostKeyMismatch}
                authFailure={authFailure}
                binaryMissing={binaryMissing}
                onApproveHostKey={(challenge) => {
                  const nextApproved = [
                    ...approvedHostKeys,
                    {
                      host: challenge.host,
                      port: challenge.port,
                      fingerprint_sha256: challenge.fingerprint_sha256,
                    },
                  ];
                  setApprovedHostKeys(nextApproved);
                  void connect(nextApproved);
                }}
                onCancelHostKey={() => setHostKeyChallenge(null)}
                onRemoveKnownHost={(host, port) =>
                  void removeKnownHost(host, port)
                }
                onRetryConnect={() => void connect()}
              />
              {!creating && (connection || terminal) && (
                <div
                  className="host-connect-note"
                  role="status"
                  data-testid="host-status"
                  data-ready={readiness.ready}
                >
                  <strong>
                    {t("hostDlg.status", {
                      status: hostStatusLabel(readiness.status),
                    })}
                  </strong>
                  {connection?.connected && connection.carrierMode && (
                    <div data-testid="host-carrier-mode">
                      {t(`host.carrier.${connection.carrierMode}`)}
                    </div>
                  )}
                  {connection?.workspace && (
                    <div>
                      {t("hostDlg.bridgeWorkspace")}
                      <code>{connection.workspace}</code>
                    </div>
                  )}
                </div>
              )}
              {error && (
                <div role="alert" className="host-connect-error">
                  {error}
                </div>
              )}
            </>
          ) : (
            <>
              <div className="host-connect-note">{t("hostDlg.note")}</div>
              {!creating && !connected && (
                <div className="host-connect-hint" role="status">
                  {t("hostDlg.scopedControls")}
                </div>
              )}
              {mode === "grpc" && (
                <div className="host-connect-note">{t("hostDlg.grpcNote")}</div>
              )}
              <div className="host-connect-fields">
                <div className="host-connect-field">
                  {creating ? (
                    <div className="host-connect-create">
                      <label htmlFor="host-project-name">
                        {t("hostDlg.projectName")}
                      </label>
                      <input
                        id="host-project-name"
                        className="settings-input"
                        value={name}
                        onChange={(e) => setName(e.target.value)}
                        disabled={busy}
                        autoFocus
                      />
                      <label htmlFor="host-project-root">
                        {t("hostDlg.workspace")}
                      </label>
                      <input
                        id="host-project-root"
                        className="settings-input"
                        value={directory}
                        onChange={(e) => setDirectory(e.target.value)}
                        disabled={busy}
                        placeholder={t("hostDlg.dirPlaceholder")}
                      />
                      <small className="host-connect-hint">
                        {t("hostDlg.dirHint")}
                      </small>
                    </div>
                  ) : (
                    <>
                      <span className="host-connect-label">
                        {t("hostDlg.project")}
                      </span>
                      <strong data-testid="host-fixed-project">
                        {project?.name ?? t("hostDlg.projectUnavailable")}
                      </strong>
                    </>
                  )}
                </div>
                {!creating && project && (
                  <div className="host-connect-field">
                    <span className="host-connect-label">
                      {t("hostDlg.workspace")}
                    </span>
                    <code>{project.root || "."}</code>
                    {project.host_id && (
                      <code data-testid="host-fixed-identity">
                        {referenceLabels("host", state.projects.map((row) => row.host_id))(project.host_id)}
                      </code>
                    )}
                    {project.workspace_id && (
                      <code>{project.workspace_id}</code>
                    )}
                    <small className="host-connect-hint">
                      {t("hostDlg.pinnedHint")}
                    </small>
                    {locatorCarrier && (
                      <small className="host-connect-hint" data-testid="host-saved-transport">
                        {t("hostDlg.savedTransport", {
                          transport: t(`hostDlg.${locatorCarrier}`),
                        })}
                      </small>
                    )}
                  </div>
                )}
                {showAddress ? (
                  <div className="host-connect-field">
                    <label htmlFor="host-url">
                      {mode === "grpc"
                        ? t("hostDlg.grpcUrl")
                        : t("hostDlg.url")}
                    </label>
                    <input
                      id="host-url"
                      className="settings-input"
                      value={endpoint}
                      onChange={(e) => setEndpoint(e.target.value)}
                      disabled={busy}
                      placeholder={
                        mode === "grpc"
                          ? t("hostDlg.grpcPlaceholder")
                          : t("hostDlg.relayPlaceholder")
                      }
                      autoComplete="off"
                      spellCheck={false}
                    />
                    {!creating && (
                      <small className="host-connect-hint">
                        {locator
                          ? t("hostDlg.urlUpdateHint")
                          : t("hostDlg.urlMissing")}
                      </small>
                    )}
                  </div>
                ) : (
                  <button
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() => setRecover(true)}
                  >
                    {t("hostDlg.recover")}
                  </button>
                )}
                <div className="host-connect-field">
                  <label htmlFor="host-code">{t("hostDlg.code")}</label>
                  <input
                    id="host-code"
                    className="settings-input"
                    type="password"
                    value={code}
                    onChange={(e) => setCode(e.target.value)}
                    disabled={busy}
                    autoComplete="off"
                    placeholder={t("hostDlg.codePlaceholder")}
                  />
                  <small className="host-connect-hint">
                    {t("hostDlg.codeHint")}
                  </small>
                </div>
              </div>
              <div
                className="host-connect-note"
                role="status"
                data-testid="host-status"
                data-ready={readiness.ready}
              >
                <strong>
                  {t("hostDlg.status", {
                    status: hostStatusLabel(readiness.status),
                  })}
                </strong>
                {connection?.connected && connection.carrierMode && (
                  <div data-testid="host-carrier-mode">
                    {t(`host.carrier.${connection.carrierMode}`)}
                  </div>
                )}
                {connection?.connected && !connection.carrierMode && connection.effectiveTransport && (
                  <div data-testid="host-effective-transport">
                    {t(`hostDlg.effective.${connection.effectiveTransport}`)}
                  </div>
                )}
                {connection?.workspace && (
                  <div>
                    {t("hostDlg.bridgeWorkspace")}
                    <code>{connection.workspace}</code>
                  </div>
                )}
                {connection?.readiness && (
                  <div data-testid="host-readiness-phase">
                    {t("hostDlg.phase", { phase: connection.readiness.phase })}
                  </div>
                )}
                {connection?.readiness?.transport_warning && (
                  <div
                    className="host-connect-hint"
                    data-testid="host-transport-warning"
                  >
                    <code>{connection.readiness.transport_warning.code}</code>
                    {": "}
                    {connection.readiness.transport_warning.message}
                  </div>
                )}
                {connection?.cause &&
                  connection.reason &&
                  hostReason[connection.reason] &&
                  hostReason[connection.reason] !==
                    connection.cause.message && (
                    <div
                      className="host-connect-hint"
                      data-testid="host-recovery-guidance"
                    >
                      {hostReason[connection.reason]}
                    </div>
                  )}
                {(connection?.cause || connection?.reason) && (
                  <div
                    className="host-connect-error"
                    data-testid="host-public-cause"
                  >
                    {connection.cause ? (
                      <>
                        <code>{connection.cause.code}</code>
                        {": "}
                        {connection.cause.message}
                      </>
                    ) : (
                      (hostReason[connection.reason!] ??
                      t("hostDlg.reasonFallback", {
                        reason: connection.reason!,
                      }))
                    )}
                  </div>
                )}
              </div>
              {terminal && (
                <div className="host-connect-note" data-testid="host-terminal-guidance">
                  <p>{t(readiness.status === "binding_mismatch" ? "host.readiness.bindingMismatchNotice" : "host.readiness.preflightUnsupportedNotice")}</p>
                  <p>{t("hostDlg.terminalRecovery")}</p>
                  <div className="host-connect-create-actions">
                    <label htmlFor="host-compatible-project">{t("hostDlg.switchProject")}</label>
                    <select id="host-compatible-project" className="settings-input" value="" disabled={busy}
                      onChange={(event) => {
                        const id = event.target.value;
                        if (id) void dispatch({ type: "CreateSessionInProject", value: id });
                      }}>
                      <option value="">{t("hostDlg.selectProject")}</option>
                      {state.projects.filter((item) => item.id !== projectId).map((item) => (
                        <option key={item.id} value={item.id}>{item.name}</option>
                      ))}
                    </select>
                    <button className="ghost-btn" disabled={busy} onClick={() => setRecover(true)}>
                      {t("hostDlg.configureHost")}
                    </button>
                    <button className="ghost-btn" disabled={busy}
                      onClick={() => void dispatch({ type: "OpenCreateProjectDialog" })}>
                      {t("hostDlg.differentWorkspace")}
                    </button>
                  </div>
                </div>
              )}
              {connection && (connected || connection.observeRoute) && (
                <div className="host-connect-create-actions">
                  <button
                    className="ghost-btn"
                    disabled={busy}
                    onClick={() =>
                      void dispatch({
                        type: "RefreshHostState",
                        projectId,
                        reconcile: true,
                      })
                    }
                  >
                    {t(connected && canControl ? "hostDlg.refresh" : "hostDlg.observe")}
                  </button>
                  <button
                    className="ghost-btn"
                    disabled={busy || !connected}
                    onClick={() =>
                      void dispatch({ type: "RetryHostCatalog", projectId })
                    }
                  >
                    {t("hostDlg.retryCatalog")}
                  </button>
                </div>
              )}
              {connection?.catalogError && (
                <div role="alert" className="host-connect-error">
                  {t("hostDlg.catalogError", {
                    error: connection.catalogError,
                  })}
                </div>
              )}
              {connection?.debugError && (
                <div role="alert" className="host-connect-error">
                  {t("hostDlg.debugError", { error: connection.debugError })}
                </div>
              )}
              {connection?.operations && (
                <div data-testid="host-operations">
                  <h3>{t("hostDlg.ops")}</h3>
                  <p>{t("hostDlg.opsNote")}</p>
                  {connection.operations.length === 0 ? (
                    <p>{t("hostDlg.opsEmpty")}</p>
                  ) : (
                    connection.operations.map((op) => (
                      <div key={op.operation_id}>
                        <code>{op.operation_id}</code>：
                        {typeof op.state === "string"
                          ? op.state
                          : JSON.stringify(op.state)}
                        {op.reason && (
                          <span>
                            {" "}
                            — {op.reason.code}: {op.reason.message}
                          </span>
                        )}
                        {op.effects_may_have_occurred && (
                          <strong> {t("hostDlg.effects")}</strong>
                        )}
                      </div>
                    ))
                  )}
                </div>
              )}
              {error && (
                <div role="alert" className="host-connect-error">
                  {error}
                </div>
              )}
            </>
          )}
        </div>
        <div className="dialog-actions host-connect-actions">
          <button className="ghost-btn" onClick={closeDialog}>
            {t("hostDlg.close")}
          </button>
          <button
            className="ghost-btn"
            disabled={busy || !connection || !project || !canControl}
            onClick={() =>
              void dispatch({ type: "DisconnectHost", projectId })
            }
          >
            {t("hostDlg.disconnect")}
          </button>
          <button
            className="primary-btn"
            disabled={
              busy ||
              state.connection !== "ws" ||
              (creating ? !name.trim() : !project) ||
              (mode === "ssh"
                ? !sshForm.host.trim()
                : !!showAddress && !endpoint.trim())
            }
            onClick={() => void connect()}
          >
            {busy
              ? t("hostDlg.connecting")
              : creating
                ? t("hostDlg.createConnect")
                : mode !== "ssh" && code
                  ? t("hostDlg.pairConnect")
                  : connected
                    ? t("hostDlg.reconnect")
                    : t("hostDlg.connect")}
          </button>
        </div>
      </div>
    </div>
  );
}
