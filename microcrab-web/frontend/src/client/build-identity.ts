declare const __MICROCRAB_FRONTEND_VERSION__: string;
declare const __MICROCRAB_DISABLE_PLUGINS__: boolean;

export const frontendVersion =
  typeof __MICROCRAB_FRONTEND_VERSION__ !== "undefined"
    ? __MICROCRAB_FRONTEND_VERSION__
    : "0.0.0";
export const pluginsDisabled =
  typeof __MICROCRAB_DISABLE_PLUGINS__ !== "undefined" &&
  __MICROCRAB_DISABLE_PLUGINS__;

export function buildSha256(value: unknown): string | undefined {
  return typeof value === "string" && /^[a-f0-9]{64}$/.test(value)
    ? value
    : undefined;
}

export function frontendSha256(): string | undefined {
  return buildSha256(
    document.querySelector<HTMLMetaElement>('meta[name="microcrab-frontend-sha256"]')?.content,
  );
}
