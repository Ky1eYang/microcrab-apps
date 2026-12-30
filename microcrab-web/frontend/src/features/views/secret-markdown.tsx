import { isValidElement, type ReactNode } from "react";
import type { Components } from "react-markdown";
import { VaultSecretSpan } from "./VaultSecretSpan";
import {
  bareSecretTokens,
  secretDestinations,
} from "./secret-markdown-ast";

export { bareSecretTokens, secretDestinations };

export function extractNodeText(node: unknown): string {
  if (typeof node === "string") return node;
  if (typeof node === "number") return String(node);
  if (!node) return "";
  if (Array.isArray(node)) return node.map(extractNodeText).join("");
  if (isValidElement(node)) {
    const children = (node.props as { children?: unknown } | null)?.children;
    if (children !== undefined) return extractNodeText(children);
  }
  return "";
}

type SecretElementProps = Record<string, unknown> & {
  children?: ReactNode;
  node?: { properties?: Record<string, unknown> };
};

/** Wrap Markdown `a` (`secret:` links) and `span` (bare prose tokens) with `VaultSecretSpan`. */
export function withSecretComponents(base: Components): Components {
  const BaseLink = base.a as ((props: SecretElementProps) => unknown) | undefined;
  const BaseSpan = base.span as ((props: SecretElementProps) => unknown) | undefined;
  return {
    ...base,
    a: (props: SecretElementProps) => {
      const secretToken =
        props["data-secret-ref"] ?? props.node?.properties?.["data-secret-ref"];
      if (typeof secretToken === "string") {
        const label = extractNodeText(props.children).trim();
        return <VaultSecretSpan token={secretToken} label={label || undefined} />;
      }
      if (BaseLink) return BaseLink(props);
      const { node: _node, ...rest } = props;
      return <a {...rest} />;
    },
    span: (props: SecretElementProps) => {
      const secretToken =
        props["data-secret-token"] ??
        props.node?.properties?.["data-secret-token"];
      if (typeof secretToken === "string") {
        return <VaultSecretSpan token={secretToken} />;
      }
      if (BaseSpan) return BaseSpan(props);
      const { node: _node, ...rest } = props;
      return <span {...rest} />;
    },
  } as Components;
}
