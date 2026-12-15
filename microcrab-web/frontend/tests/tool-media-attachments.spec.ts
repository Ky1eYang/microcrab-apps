import { readFile } from "node:fs/promises";
import { expect, test } from "@playwright/test";
import {
  applySnapshot,
  replayDisplayObservations,
} from "../src/client/projector";
import type { NativeAttachmentPart, NativeMessage } from "../src/client/types";
import {
  canonical,
  graphRows,
  message,
  snapshot,
} from "./display-graph-inputs";
import { nativeBackend } from "./native-fixture";

function media(
  attachment_type: NativeAttachmentPart["attachment_type"],
  media_type: string,
  data: readonly number[],
): NativeAttachmentPart {
  return { type: "attachment", attachment_type, media_type, data };
}

const assistant = message("call", "assistant", "", {
  tool_calls: [{ id: "call-1", name: "produce_media", arguments: {} }],
});
function result(parts: NativeMessage["parts"]): NativeMessage {
  return {
    ...message("result", "tool", ""),
    call_id: "call-1",
    tool_name: "produce_media",
    parts,
  };
}

test("projects only valid inline Tool media in snapshot and display-graph result merges", () => {
  const audio = media("audio", "audio/wav", [0, 255]);
  const binary = media("binary", "application/octet-stream", []);
  const tool = result([
    audio,
    {
      type: "image",
      source: { type: "url", url: "/api/v1/sessions/s1/images/result/4" },
    },
    media("video", "video/webm", [, 255] as number[]),
    media("audio", "audio/wav", [256]),
    media("video", "video/webm\n", [1]),
    media("audio", "text/html", [1]),
    media("binary", "video/webm", [1]),
    {
      type: "attachment",
      attachment_type: "video",
      media_type: "video/webm",
      url: "https://example.invalid/video",
    } as unknown as NativeAttachmentPart,
    binary,
  ]);
  const paired = applySnapshot(snapshot([assistant, tool]));
  const orphaned = applySnapshot(snapshot([tool]));
  const replay = applySnapshot(snapshot());
  replayDisplayObservations(replay, "s1", [
    canonical(1, "display-call", null, assistant),
    canonical(2, "display-result", "display-call", tool),
  ]);
  for (const rows of [paired.blocks, orphaned.blocks, graphRows(replay)]) {
    const cards = rows.filter((row) => row.kind === "tool");
    expect(cards).toHaveLength(1);
    const payload = cards[0].payload;
    expect(payload.attachments).toEqual([
      expect.objectContaining({
        partId: "image-1",
        url: expect.stringContaining("/images/result/4"),
      }),
    ]);
    expect(payload.mediaAttachments).toEqual([
      { ...audio, partIndex: 0 },
      { ...binary, partIndex: 8 },
    ]);
    expect(payload.mediaAttachments?.[0].data).toBe(audio.data);
  }
  const user = { ...tool, role: "user" } as const;
  expect(
    applySnapshot(snapshot([user])).blocks[0].payload.mediaAttachments,
  ).toBeUndefined();
});

function wavBytes(): number[] {
  const samples = 800;
  const wav = Buffer.alloc(44 + samples, 128);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(wav.length - 8, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(8000, 24);
  wav.writeUInt32LE(8000, 28);
  wav.writeUInt16LE(1, 32);
  wav.writeUInt16LE(8, 34);
  wav.write("data", 36);
  wav.writeUInt32LE(samples, 40);
  return [...wav];
}

test("Tool cards preview safe media and download exact original bytes with a scoped URL lifetime", async ({
  page,
}) => {
  await page.addInitScript(() => {
    localStorage.setItem("microcrab.ui.locale", "en");
    const events: { created: [string, string][]; revoked: string[] } = {
      created: [],
      revoked: [],
    };
    Object.assign(window, { toolBlobEvents: events });
    const create = URL.createObjectURL;
    const revoke = URL.revokeObjectURL;
    URL.createObjectURL = (blob) => {
      const url = create(blob);
      if (blob instanceof Blob) events.created.push([url, blob.type]);
      return url;
    };
    URL.revokeObjectURL = (url) => {
      events.revoked.push(url);
      revoke(url);
    };
  });
  const backend = await nativeBackend(page);
  const binary = [
    ...Buffer.from("<!doctype html><title>Tool data</title>"),
    0,
    255,
  ];
  const metadataRequests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("attachment-metadata.invalid"))
      metadataRequests.push(request.url());
  });
  backend.snapshot().messages = [
    message("user", "user", "Show tool media"),
    assistant,
    result([
      media("audio", "audio/wav", wavBytes()),
      { type: "image", source_omitted: true },
      media("video", "video/webm", [0]),
      {
        ...media("binary", "text/html", binary),
        url: "https://attachment-metadata.invalid/document",
      } as NativeAttachmentPart,
      media("audio", "audio/x-mpegurl", [
        ...Buffer.from("https://attachment-metadata.invalid/playlist"),
      ]),
    ]),
  ];
  const blobEvents = () =>
    page.evaluate(
      () =>
        (
          window as unknown as {
            toolBlobEvents: { created: [string, string][]; revoked: string[] };
          }
        ).toolBlobEvents,
    );
  await page.goto("/#session/s1");
  await page.getByRole("button", { name: "1 tool calls" }).click();
  const row = page.getByTestId("tool-row");
  await expect(row).toHaveCount(1);
  const attachments = page.getByTestId("tool-media-attachment");
  await expect(attachments).toHaveCount(0);
  expect((await blobEvents()).created).toEqual([]);
  await row.click();
  await expect(attachments).toHaveCount(4);
  await expect(page.getByTestId("conversation-images")).toBeVisible();
  const player = attachments.nth(0).locator("audio");
  await expect(player).toHaveAttribute("src", /^blob:/);
  await expect
    .poll(() => player.evaluate((audio: HTMLAudioElement) => audio.duration))
    .toBeCloseTo(0.1);
  await expect(attachments.nth(1)).toContainText("Preview unavailable");
  await expect(attachments.nth(2)).toContainText(
    "Binary attachment · text/html",
  );
  await expect(attachments.nth(3)).toContainText("Preview unavailable");
  await expect(page.locator("audio, video")).toHaveCount(1);
  const downloadLink = attachments
    .nth(2)
    .getByRole("link", { name: "Download original bytes" });
  const byteUrl = await downloadLink.getAttribute("href");
  const urls = (await blobEvents()).created;
  expect(urls).toContainEqual([byteUrl, "application/octet-stream"]);
  expect(urls.map(([, type]) => type).sort()).toEqual([
    ...Array(4).fill("application/octet-stream"),
    "audio/wav",
    "video/webm",
  ]);
  const downloadPromise = page.waitForEvent("download");
  await downloadLink.click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe("attachment-4.bin");
  expect(await readFile((await download.path())!)).toEqual(Buffer.from(binary));
  expect(metadataRequests).toEqual([]);

  await row.click();
  await expect(attachments).toHaveCount(0);
  await expect
    .poll(async () => (await blobEvents()).revoked)
    .toEqual(expect.arrayContaining(urls.map(([url]) => url)));
});
