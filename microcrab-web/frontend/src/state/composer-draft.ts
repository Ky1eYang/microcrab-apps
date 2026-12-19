import type {
  ComposerImage,
  SlashCatalogEntry,
  SlashInvocationInput,
} from "../client/types";

/** Files become attachment references; object URLs never cross the wire. */
export function draftParts(text: string, images: ComposerImage[]) {
  return [
    ...(text.trim() ? [{ type: "text" as const, text }] : []),
    ...images.map((image) => ({
      type: "image" as const,
      source:
        image.attachment || image.file
          ? {
              type: "attachment" as const,
              attachment_id: image.attachment?.id ?? `pending-${image.id}`,
            }
          : {
              type: "data" as const,
              media_type: image.mediaType,
              data: image.data ?? [],
            },
    })),
  ];
}

export function turnFitsBudget(
  text: string,
  images: ComposerImage[],
  budget: number,
): boolean {
  // Bound the current main-Send envelope, including activation and UUID/session
  // ids. This also covers the smaller passive queue and steer envelopes.
  return (
    new TextEncoder().encode(
      JSON.stringify({
        v: 1,
        type: "command",
        request_id: "x".repeat(36),
        method: "turn.queue",
        session_id: "x".repeat(128),
        params: {
          input: { parts: draftParts(text, images) },
          operation_id: "x".repeat(36),
          activate_if_idle: true,
        },
      }),
    ).byteLength <= budget
  );
}

const SLASH_COMMAND = /^\/([^\s]*)(?:\s([\s\S]*))?$/;
const LEADING_SLASH_LINE = /^\/([A-Za-z0-9_.:-]+)(?:[ \t]+(.*))?$/;
const RESERVED_UNSUPPORTED_SLASH = new Set([
  "undo",
  "redo",
  "rollback",
  "travel",
]);

export type ComposerSlashBatch =
  | { kind: "none" }
  | { kind: "server_compact"; instruction: string }
  | { kind: "unsupported_batch"; name: string }
  | { kind: "unknown"; name: string }
  | {
      kind: "agent_batch";
      commands: SlashInvocationInput[];
      trailingText: string;
      allowWhileBusy: boolean;
    };

function normalizeSlashName(name: string): string {
  return name.trim().replace(/^\/+/, "").toLowerCase();
}

function resolveCatalogEntry(
  rawName: string,
  catalog: SlashCatalogEntry[],
): SlashCatalogEntry | undefined {
  const lower = normalizeSlashName(rawName);
  if (!lower) return undefined;
  return catalog.find((entry) => entry.name.toLowerCase() === lower);
}

/** Parse leading consecutive `/cmd [args]` lines + UI-selected chips + trailing user input. */
export function parseComposerSlashBatch(
  text: string,
  hasImages: boolean,
  selectedChips: SlashInvocationInput[],
  catalog: SlashCatalogEntry[],
): ComposerSlashBatch {
  const normalizedChips = selectedChips
    .map((chip) => ({
      command: normalizeSlashName(chip.command),
      raw_args: chip.raw_args ?? "",
    }))
    .filter((chip) => chip.command.length > 0);
  const lines = text.split(/\r?\n/);
  const lineCommands: SlashInvocationInput[] = [];
  let consumed = 0;
  for (const line of lines) {
    const match = LEADING_SLASH_LINE.exec(line);
    if (!match) break;
    lineCommands.push({
      command: match[1].toLowerCase(),
      raw_args: (match[2] ?? "").trimEnd(),
    });
    consumed += 1;
  }
  const commands = [...normalizedChips, ...lineCommands];
  if (commands.length === 0) {
    if (text.startsWith("/") && !/^\/[^\s]*\//.test(text)) {
      const bare = SLASH_COMMAND.exec(text)?.[1]?.trim() ?? "";
      if (bare && !bare.includes("/")) return { kind: "unknown", name: bare };
    }
    return { kind: "none" };
  }
  const trailingText = lines.slice(consumed).join("\n");
  const hasUserInput = trailingText.trim().length > 0 || hasImages;
  const composite = commands.length > 1 || hasUserInput;

  if (!composite) {
    const single = commands[0];
    if (single.command === "compact") {
      const entry = resolveCatalogEntry("compact", catalog);
      if (!entry || entry.owner === "server")
        return { kind: "server_compact", instruction: single.raw_args };
    }
    const entry = resolveCatalogEntry(single.command, catalog);
    if (!entry || entry.owner !== "agent")
      return { kind: "unknown", name: single.command };
    return {
      kind: "agent_batch",
      commands: [{ command: entry.name, raw_args: single.raw_args }],
      trailingText: "",
      allowWhileBusy: entry.allow_while_busy,
    };
  }

  const resolved: SlashInvocationInput[] = [];
  let allowWhileBusy = !hasUserInput;
  for (const cmd of commands) {
    if (
      RESERVED_UNSUPPORTED_SLASH.has(cmd.command) ||
      cmd.command === "compact"
    )
      return { kind: "unsupported_batch", name: cmd.command };
    const entry = resolveCatalogEntry(cmd.command, catalog);
    if (!entry || entry.owner !== "agent")
      return { kind: "unsupported_batch", name: cmd.command };
    resolved.push({ command: entry.name, raw_args: cmd.raw_args });
    if (!entry.allow_while_busy) allowWhileBusy = false;
  }
  return {
    kind: "agent_batch",
    commands: resolved,
    trailingText,
    allowWhileBusy,
  };
}
