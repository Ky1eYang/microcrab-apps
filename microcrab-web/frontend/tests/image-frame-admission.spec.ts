import { createHash } from "node:crypto";
import { expect, test } from "@playwright/test";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

const legacy = {
  attachment_images: 1,
  attachment_image_bytes: 256,
  attachment_message_bytes: 256,
  attachment_max_side: 1,
  attachment_pixels: 1,
};
const negotiated = { ...legacy, max_frame_bytes: 1024 };

test("negotiated frames remove legacy image geometry and accept late JPEG headers in bounded reads", async ({ page }) => {
  await page.route("**/image-frames-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
  await page.goto("/image-frames-fixture");
  const result = await page.evaluate(async ({ legacy, negotiated }) => {
    const { validateImageFile, validateImageBatch } = await import("/src/state/image-attachments.ts");
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 4;
    const encode = (type: string) => new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!), type));
    const png = new File([await encode("image/png")], "image.png", { type: "image/png" });
    const jpeg = await encode("image/jpeg");
    const signature = new Uint8Array(await jpeg.slice(0, 6).arrayBuffer());
    const firstSegmentEnd = 4 + ((signature[4] << 8) | signature[5]);
    const comment = new Uint8Array(60 * 1024 + 4);
    comment.set([0xff, 0xfe, (comment.length - 2) >> 8, (comment.length - 2) & 255]);
    const late = new File([jpeg.slice(0, firstSegmentEnd), ...Array(18).fill(comment), jpeg.slice(firstSegmentEnd)], "late.jpg", { type: "image/jpeg" });
    const pos: number[] = [];
    const originalSlice = late.slice.bind(late);
    late.slice = (start = 0, end = late.size, contentType) => {
      pos.push(end - start);
      return originalSlice(start, end, contentType);
    };
    const accepts = async (file: File, limits: Record<string, number>) => validateImageFile(file, limits).then(() => true, () => false);
    const modernLate = await accepts(late, negotiated);
    const maxRead = Math.max(...pos);
    const legacyLate = await accepts(late, {});
    const acceptsBatch = (limits: Record<string, number>) => {
      const image = { id: "local", file: png, mediaType: png.type, name: png.name, previewUrl: "memory" };
      try { validateImageBatch([image, image], limits); return true; } catch { return false; }
    };
    return {
      validBrowserDecode: await createImageBitmap(late).then((bitmap) => {
        const valid = bitmap.width === 4 && bitmap.height === 4;
        bitmap.close();
        return valid;
      }),
      modernLate, legacyLate, maxRead, lateBytes: late.size,
      modernGeometry: await accepts(png, negotiated), legacyGeometry: await accepts(png, legacy),
      modernBatch: acceptsBatch(negotiated), legacyBatch: acceptsBatch(legacy),
      badSignature: await accepts(new File(["false image"], "invalid.jpg", { type: "image/jpeg" }), negotiated),
      wrongMime: await accepts(new File([late], "wrong.png", { type: "image/png" }), negotiated),
      empty: await accepts(new File([], "empty.png", { type: "image/png" }), negotiated),
    };
  }, { legacy, negotiated });
  expect(result).toMatchObject({
    validBrowserDecode: true, modernLate: true, legacyLate: false, maxRead: 4096,
    modernGeometry: true, legacyGeometry: false, modernBatch: true, legacyBatch: false,
    badSignature: false, wrongMime: false, empty: false,
  });
  expect(result.lateBytes).toBeGreaterThan(1024 * 1024);
});

test("negotiated upload preserves exact File bytes and its scoped receipt beyond the old deadline", async ({ page }) => {
  const bytes = Buffer.alloc(1024 * 1024 + 32, 0xa5);
  const hash = (data: Buffer) => createHash("sha256").update(data).digest("hex");
  const observed: { digest: string; mime: string }[] = [];
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  const receipt = { attachment_id: "one-image", media_type: "image/png", bytes: bytes.length, width: 1, height: 1 };
  await page.route("**/image-frames-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
  await page.route("**/api/v1/sessions/selected/attachments", async (route) => {
    const request = route.request();
    observed.push({ digest: hash(request.postDataBuffer()!), mime: request.headers()["content-type"] });
    await released;
    await route.fulfill({ json: receipt });
  });
  await page.clock.install();
  await page.goto("/image-frames-fixture");
  await page.evaluate(async ({ negotiated, size }) => {
    const { ApiClient } = await import("/src/client/api.ts");
    const api = new ApiClient(location.origin);
    api.configureLimits(negotiated);
    const file = new File([new Uint8Array(size).fill(0xa5)], "upload.png", { type: "image/png" });
    void api.uploadImage("selected", file).then(
      (result) => Object.assign(window, { uploadResult: result }),
      (error) => Object.assign(window, { uploadResult: error.code }),
    );
  }, { negotiated, size: bytes.length });
  await expect.poll(() => observed).toEqual([{ digest: hash(bytes), mime: "image/png" }]);
  await page.clock.runFor(120_001);
  expect(await page.evaluate(() => (window as any).uploadResult)).toBeUndefined();
  release();
  await expect.poll(() => page.evaluate(() => (window as any).uploadResult)).toEqual(receipt);
  expect(observed).toHaveLength(1);
});

test("server attachment rejection keeps the negotiated draft and never submits its turn", async ({ page }) => {
  const backend = await nativeBackend(page);
  let uploads = 0;
  await page.route("**/api/v1/sessions/s1/attachments", (route) => {
    uploads++;
    return route.fulfill({ status: 422, json: { error: { code: "unsupported_image", message: "Controlled Server image rejection" } } });
  });
  await page.goto("/");
  const result = await page.evaluate(async ({ snapshot, negotiated }) => {
    const { AppStore } = await import("/src/state/store.ts");
    const store: any = new AppStore();
    store.update({
      sessionId: "s1", connection: "ws", authSession: { authenticated: true },
      capabilities: { methods: ["turn.queue"], features: { image_data: true }, limits: negotiated },
      hostConnection: { projectId: "project-1", state: "ready", catalogReady: true },
    });
    store.api.configureLimits(negotiated);
    store.snapshot(snapshot);
    const text = "Still my draft";
    store.update({ composer: text });
    const canvas = document.createElement("canvas");
    canvas.width = 16;
    canvas.height = 4;
    const image = await new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!), "image/png"));
    const file = new File([image], "wide.png", { type: "image/png" });
    await store.dispatch({ type: "PasteComposerImages", files: [file] });
    const before = store.state.composerImages[0];
    await store.dispatch({ type: "Submit" });
    const facts = {
      draft: store.state.composer,
      retained: !!before && store.state.composerImages[0]?.id === before.id,
    };
    store.stop();
    return facts;
  }, { snapshot: nativeSnapshot, negotiated });
  expect(result).toEqual({ draft: "Still my draft", retained: true });
  expect(uploads).toBe(1);
  expect(backend.commands.filter(({ method }) => method === "turn.queue")).toHaveLength(0);
});
