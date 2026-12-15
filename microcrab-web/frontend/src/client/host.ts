export type HostConnectionState =
  "detached" | "connecting" | "pairing" | "reconciling" | "ready" | "suspended";
export interface HostDescriptor {
  readonly protocol_version: number;
  readonly host_id: string;
  readonly workspace_id: string;
  readonly bridge_instance_id: string;
  readonly workspace_root: string;
  readonly platform: string;
  readonly info: Readonly<Record<string, unknown>>;
  readonly tool_capabilities: readonly string[];
  readonly supported_primitives: readonly string[];
  readonly descriptor_digest: string;
}
export type ObservedHostDescriptor = Pick<HostDescriptor,
  "host_id" | "workspace_id" | "workspace_root" | "platform" |
  "tool_capabilities" | "supported_primitives"
>;
export type ProjectHostCarrier =
  | "server_direct_grpc"
  | "server_direct_outbound"
  | "server_direct_ssh"
  | "browser_relay"
  | "embedded"
  | "detached";
export type ProjectHostCarrierMode =
  | Exclude<ProjectHostCarrier, "browser_relay">
  | "browser_relay_active" | "browser_relay_passive";

export interface SshHopParams {
  readonly host: string;
  readonly port?: number;
  readonly username?: string;
  readonly vault_key_id?: string;
  readonly inline_private_key?: string;
  readonly passphrase?: string;
}

export interface SshApprovedHostKey {
  readonly host: string;
  readonly port: number;
  readonly fingerprint_sha256: string;
}

export interface SshConnectParams {
  readonly host: string;
  readonly preset_alias?: string;
  readonly port?: number;
  readonly username?: string;
  readonly vault_key_id?: string;
  readonly inline_private_key?: string;
  readonly passphrase?: string;
  readonly proxy_jump?: readonly SshHopParams[];
  readonly approved_host_keys?: readonly SshApprovedHostKey[];
  readonly workspace_root?: string;
  readonly remote_state_dir?: string;
}

export interface SshMaskedServerPreset {
  readonly alias: string;
  readonly has_identity_file: boolean;
  readonly has_proxy_jump: boolean;
}

export interface SshOwnerKeyMeta {
  readonly key_id: string;
  readonly label: string;
  readonly fingerprint_sha256: string;
  readonly encrypted: boolean;
  readonly created_at_ms: number;
}

export interface SshOwnerHop {
  readonly host: string;
  readonly port?: number | null;
  readonly username?: string | null;
  readonly vault_key_id?: string | null;
}

export interface SshOwnerProfile {
  readonly id: string;
  readonly label: string;
  readonly host: string;
  readonly port?: number | null;
  readonly username?: string | null;
  readonly vault_key_id?: string | null;
  readonly proxy_jump: readonly SshOwnerHop[];
  readonly workspace_root?: string | null;
  readonly remote_state_dir?: string | null;
  readonly updated_at_ms: number;
}

export interface SshConfigCatalog {
  readonly server_presets: readonly SshMaskedServerPreset[];
  readonly owner_profiles: readonly SshOwnerProfile[];
  readonly owner_keys: readonly SshOwnerKeyMeta[];
}

export interface SshSaveVaultProfileRequest {
  readonly id?: string;
  readonly label?: string;
  readonly host: string;
  readonly port?: number;
  readonly username?: string;
  readonly vault_key_id?: string;
  readonly private_key_pem?: string;
  readonly key_label?: string;
  readonly proxy_jump?: readonly SshOwnerHop[];
  readonly workspace_root?: string;
  readonly remote_state_dir?: string;
}

export interface SshManagedKeypair {
  readonly public_key_openssh: string;
  readonly fingerprint_sha256: string;
}

export interface SshHostKeyChallenge {
  readonly host: string;
  readonly port: number;
  readonly hop_index: number;
  readonly hop_role: string;
  readonly key_type: string;
  readonly fingerprint_sha256: string;
}

export interface SshHostKeyMismatch {
  readonly host: string;
  readonly port: number;
  readonly hop_index: number;
  readonly hop_role: string;
  readonly key_type: string;
  readonly fingerprint_sha256: string;
}

export interface SshAuthFailureDetails {
  readonly host: string;
  readonly port: number;
  readonly username: string;
  readonly password_auth_unsupported: boolean;
  readonly tried_sources: readonly string[];
  readonly suggested_public_key_openssh?: string | null;
  readonly install_guidance: string;
}

export interface SshHostBinaryMissingDetails {
  readonly target_triple: string;
  readonly expected_path: string;
}
export interface HostReadinessCause {
  readonly code: string;
  readonly message: string;
  readonly operation_id?: string;
  readonly request_id?: string;
}
export interface HostReadiness {
  readonly connection_generation: string;
  readonly connected: boolean;
  readonly ready: boolean;
  readonly reconciling: boolean;
  readonly phase:
    | "disconnected"
    | "awaiting_reconciliation"
    | "reconciling"
    | "ready"
    | "unready";
  readonly cause: HostReadinessCause | null;
  readonly transport_warning?: HostReadinessCause | null;
}
export interface HostStateDetails {
  readonly connection_generation?: string | null;
  readonly observed_existing?: boolean;
  readonly readiness?: HostReadiness;
  readonly reconciliation_error?: HostReadinessCause | null;
  readonly code?: string;
  readonly message?: string;
}
