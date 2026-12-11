declare const RefreshRuntime: {
  injectIntoGlobalHook: (target: unknown) => void;
  register: (...args: unknown[]) => void;
  createSignatureFunctionForTransform: () => unknown;
};
export default RefreshRuntime;
