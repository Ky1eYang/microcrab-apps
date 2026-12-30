import {
  BARE_SECRET_TOKEN_PATTERN,
  parseSecretDestination,
} from "../../client/vault-cipher-box";

type MdastNode = {
  type?: string;
  value?: unknown;
  url?: unknown;
  identifier?: string;
  data?: {
    hName?: string;
    hProperties?: Record<string, unknown>;
    [key: string]: unknown;
  };
  children?: MdastNode[];
};

const BARE_SECRET_SKIP_TYPES = new Set([
  "code",
  "inlineCode",
  "link",
  "linkReference",
  "math",
  "inlineMath",
  "html",
  "yaml",
  "definition",
]);

/** Mark Markdown `[label](secret:<token>)` links and reference links with `data-secret-ref`. */
export function secretDestinations() {
  return (tree: MdastNode) => {
    const definitions = new Map<string, string>();
    const collect = (node: MdastNode | null | undefined) => {
      if (!node) return;
      if (
        node.type === "definition" &&
        typeof node.identifier === "string" &&
        typeof node.url === "string"
      ) {
        definitions.set(node.identifier, node.url);
      }
      node.children?.forEach(collect);
    };
    collect(tree);
    const visit = (node: MdastNode | null | undefined) => {
      if (!node) return;
      if (node.type === "link" || node.type === "linkReference") {
        const href =
          typeof node.url === "string"
            ? node.url
            : typeof node.identifier === "string"
              ? definitions.get(node.identifier)
              : undefined;
        const token =
          typeof href === "string" ? parseSecretDestination(href) : null;
        if (token) {
          node.data = {
            ...node.data,
            hProperties: {
              ...node.data?.hProperties,
              "data-secret-ref": token,
            },
          };
        }
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

function splitBareSecretNodes(text: string): MdastNode[] | null {
  if (!text.includes("mc_vault_") && !text.includes("{{secret:")) return null;
  const out: MdastNode[] = [];
  let cursor = 0;
  let matched = false;
  for (const match of text.matchAll(BARE_SECRET_TOKEN_PATTERN)) {
    const start = match.index ?? 0;
    const token = match[0];
    if (start > cursor) {
      out.push({ type: "text", value: text.slice(cursor, start) });
    }
    out.push({
      type: "secretToken",
      data: {
        hName: "span",
        hProperties: { "data-secret-token": token },
      },
      children: [{ type: "text", value: token }],
    });
    cursor = start + token.length;
    matched = true;
  }
  if (!matched) return null;
  if (cursor < text.length) {
    out.push({ type: "text", value: text.slice(cursor) });
  }
  return out;
}

/**
 * Split bare vault secret tokens in ordinary Markdown prose into `secretToken` spans.
 * Skips code blocks, inline code, all links/link references, math, HTML, YAML, and definitions
 * so interactive toggles never nest inside code or anchor elements.
 */
export function bareSecretTokens() {
  return (tree: MdastNode) => {
    const visit = (node: MdastNode | null | undefined) => {
      if (!node || (node.type && BARE_SECRET_SKIP_TYPES.has(node.type))) return;
      if (!Array.isArray(node.children)) return;
      const nextChildren: MdastNode[] = [];
      let mutated = false;
      for (const child of node.children) {
        if (child?.type === "text" && typeof child.value === "string") {
          const replacement = splitBareSecretNodes(child.value);
          if (replacement) {
            nextChildren.push(...replacement);
            mutated = true;
            continue;
          }
        }
        visit(child);
        nextChildren.push(child);
      }
      if (mutated) node.children = nextChildren;
    };
    visit(tree);
  };
}
