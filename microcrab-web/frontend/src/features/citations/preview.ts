import type { ContentFormat } from "../content-inspection/format";

export const MAX_TEXT_PREVIEW_BYTES = 2 * 1024 * 1024;

export type CitationPreviewPlan =
  | { kind: "image" }
  | { kind: "markdown" }
  | { kind: "code"; defaultFormat: ContentFormat; language: string }
  | { kind: "download" };

const IMAGE_MIME_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
]);

const MARKDOWN_EXTENSIONS = new Set(["md", "markdown", "mdx"]);

const JSON_EXTENSIONS = new Set(["json", "jsonc"]);
const XML_EXTENSIONS = new Set(["xml", "html", "htm", "xhtml", "svg"]);
const DIFF_EXTENSIONS = new Set(["diff", "patch"]);

const PLAIN_TEXT_AND_CODE_EXTENSIONS = new Set([
  "txt",
  "log",
  "rs",
  "zig",
  "ts",
  "tsx",
  "js",
  "jsx",
  "mjs",
  "cjs",
  "py",
  "go",
  "c",
  "cc",
  "cpp",
  "h",
  "hpp",
  "java",
  "kt",
  "kts",
  "swift",
  "rb",
  "php",
  "sh",
  "bash",
  "zsh",
  "ps1",
  "bat",
  "cmd",
  "yaml",
  "yml",
  "toml",
  "ini",
  "conf",
  "cfg",
  "env",
  "css",
  "scss",
  "less",
  "sql",
  "graphql",
  "gql",
  "proto",
  "wit",
  "csv",
  "tsv",
  "cmake",
  "gradle",
  "nix",
  "lua",
  "r",
  "scala",
  "dart",
  "ex",
  "exs",
  "erl",
  "hs",
  "ml",
  "mli",
  "vue",
  "svelte",
  "astro",
  "prisma",
  "tf",
  "hcl",
  "dockerfile",
  "makefile",
  "gitignore",
  "gitattributes",
  "editorconfig",
  "lock",
]);

const KNOWN_TEXT_FILENAMES = new Set([
  "dockerfile",
  "makefile",
  "license",
  "readme",
  "changelog",
  "agents",
  "notice",
  "authors",
  "gemfile",
  "rakefile",
  "justfile",
  "procfile",
]);

export function classifyCitationPreview(
  filename: string,
  mimeType: string,
): CitationPreviewPlan {
  const mime = mimeType.split(";", 1)[0].trim().toLowerCase();
  if (IMAGE_MIME_TYPES.has(mime)) return { kind: "image" };

  const base = filename.split(/[\\/]/).pop()?.toLowerCase() ?? "";
  const dot = base.lastIndexOf(".");
  const ext = dot >= 0 && dot < base.length - 1 ? base.slice(dot + 1) : "";

  if (MARKDOWN_EXTENSIONS.has(ext) || mime === "text/markdown") {
    return { kind: "markdown" };
  }
  if (JSON_EXTENSIONS.has(ext)) {
    return { kind: "code", defaultFormat: "json", language: ext };
  }
  if (XML_EXTENSIONS.has(ext)) {
    return { kind: "code", defaultFormat: "xml", language: ext };
  }
  if (DIFF_EXTENSIONS.has(ext)) {
    return { kind: "code", defaultFormat: "diff", language: ext };
  }
  if (
    PLAIN_TEXT_AND_CODE_EXTENSIONS.has(ext) ||
    KNOWN_TEXT_FILENAMES.has(base) ||
    mime.startsWith("text/")
  ) {
    return {
      kind: "code",
      defaultFormat: "raw",
      language: ext || base || "text",
    };
  }
  return { kind: "download" };
}

export async function decodePreviewText(blob: Blob): Promise<string | null> {
  if (blob.size > MAX_TEXT_PREVIEW_BYTES) return null;
  const bytes = new Uint8Array(await blob.arrayBuffer());
  if (bytes.includes(0)) return null;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}
