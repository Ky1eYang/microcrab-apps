import type { PluginNetwork } from "../network";
import type { WorkerReply } from "../protocol";
import type { PluginResources } from "../resources";
import type {
  ToolTreeDescriptor,
  ToolTreeOperationKind,
} from "../tool-tree-schema";
import type {
  BlockSlot,
  HostEffectHandler,
  InstalledPlugin,
  Json,
  PluginContext,
  PluginEffect,
  PluginRenderOutput,
  PluginSurfaceDescriptor,
  PluginToolIdentity,
  Vars,
} from "../types";

export interface BundledPlugin {
  id: string;
  file: string;
  sha256: string;
  default_enabled: boolean;
}

export interface Live {
  worker: Worker;
  generation: number;
  vars: Vars;
  trees: Map<string, PluginRenderOutput>;
  surfaces: Map<
    string,
    { descriptor: PluginSurfaceDescriptor; visible: boolean; revision: number }
  >;
  surfaceSequence: number;
  renderTimes: number[];
  eventTimes: number[];
  queue: Promise<unknown>;
  queued: number;
  controllers: Map<AbortController, string | undefined>;
  network: PluginNetwork;
  resources: PluginResources;
  ready: boolean;
  effectIds: Set<number>;
  effectSequence: number;
}

export class StalePluginCall extends Error {}

export interface Pending {
  worker: Worker;
  generation: number;
  historyGeneration: number;
  sessionId: string | null;
  context: PluginContext;
  surfaceRevision?: number;
  isCurrent?: () => boolean;
  isToolTree?: boolean;
  resolve: (r: WorkerReply) => void;
  reject: (e: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

export interface CleanupToolEntry {
  instance: Live;
  identity: PluginToolIdentity;
  controller: AbortController;
  expires: number;
  used: boolean;
  isToolTree?: boolean;
  allowedResources?: ReadonlyMap<string, string>;
  timer?: ReturnType<typeof setTimeout>;
}

export interface ActiveToolEntry {
  pluginId: string;
  instance: Live;
  identity: PluginToolIdentity;
  context: PluginContext;
  resolve: (value: Json) => void;
  reject: (error: Error) => void;
  controller: AbortController;
}

export interface ActiveToolTreeEntry {
  pluginId: string;
  instance: Live;
  identity: PluginToolIdentity;
  context: PluginContext;
  signal: AbortSignal;
  activeOp: ToolTreeOperationKind;
  phase: "running" | "prepared";
  pendingRequests: Set<number>;
  steps: number;
  controller: AbortController;
  preparedPath?: string[];
  preparedDescriptor?: ToolTreeDescriptor;
  allowedResources?: ReadonlyMap<string, string>;
  resolveCurrent?: (value: unknown) => void;
  rejectCurrent?: (error: Error) => void;
  cancelListener: () => void;
  timer?: ReturnType<typeof setTimeout>;
}

export interface PluginEffectContext {
  isLive: (id: string, instance: Live) => boolean;
  currentContext: (instance: Live, context: PluginContext) => boolean;
  require: (id: string) => InstalledPlugin;
  getCleanupTool: (invocationId: string) => CleanupToolEntry | undefined;
  getTool: (invocationId: string) => ActiveToolEntry | undefined;
  getToolTree: (invocationId: string) => ActiveToolTreeEntry | undefined;
  registerToolTreeRequest: (invocationId: string, requestId: number) => void;
  getHistoryGeneration: () => number;
  getSessionId: () => string | null;
  markCancelOnSurfaceHide: (controller: AbortController) => void;
  readStorageKv: (id: string) => Promise<Record<string, string>>;
  writeStorageKv: (
    id: string,
    key: string,
    value: string | undefined,
    signal: AbortSignal,
  ) => Promise<Record<string, string>>;
  getSessions: () => Json[];
  getProjects: () => Json[];
  applyBlockSlots: (
    id: string,
    instance: Live,
    slots: BlockSlot[],
    context: PluginContext,
  ) => void;
  getHandler: () => HostEffectHandler | undefined;
  completion: (
    id: string,
    instance: Live,
    requestId: number,
    ok: boolean,
    value?: Json,
    error?: string,
    origin?: PluginContext,
    current?: () => boolean,
    terminal?: boolean,
  ) => void | Promise<void>;
  effectHandlerPayload?: (effect: PluginEffect) => void;
}
