import type { ApiClient } from "../client/api";
import type { ClientInvocation } from "../client/client-tool-controller";
import type { AppState, NativePart } from "../client/types";
import type { PluginRegistryAPI, VariablesChange } from "../plugins/types";

export interface PluginInput {
  parts: NativePart[];
  variables?: VariablesChange;
}

/** No-op ClientPlugins implementation used by the plugin-stripped demo build. */
export class ClientPlugins {
  registry: PluginRegistryAPI | null = null;
  readonly historyRevision = 0;
  initializing = false;
  syncedSession: string | null | undefined = null;
  bypass = false;
  error: string | null = null;

  constructor(
    _api: () => ApiClient,
    _onStateRead?: (value: unknown, sessionId: string) => void,
    _onRequestError?: (message: string) => void,
  ) {}

  isReadyFor(_sessionId: string | null) {
    return true;
  }

  retrySynchronization(_state: AppState) {}

  subscribe = (_listener: () => void) => () => {};

  getSnapshot = () => 0;

  sync(_state: AppState) {}

  settle(
    _sessionId: string,
    _part: NativePart,
    _meta?: Record<string, unknown>,
  ) {}

  resetHistory() {}

  allowBypassOnce() {}

  async execute(
    _name: string,
    _args: unknown,
    _signal: AbortSignal,
    _invocation?: ClientInvocation,
  ): Promise<never> {
    throw Error("Client plugins are disabled in this demo build");
  }

  async preprocess(
    input: PluginInput,
    _operationId: string,
    _sessionId: string,
    current: () => boolean,
  ): Promise<PluginInput | null> {
    return current() ? structuredClone(input) : null;
  }

  forget(_operationId: string) {}

  dispose() {}
}
