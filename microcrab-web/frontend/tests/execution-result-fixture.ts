import { expect, type Page } from "@playwright/test";
import { createHash } from "node:crypto";

// These fixtures use ASCII JSON that fits in a single execution content page.
export async function serveExecutionResult(page: Page, callId: string, content: string) {
  await page.route("**/api/v1/sessions/s1/executions/23/content?*", async (route) => {
    const query = new URL(route.request().url()).searchParams;
    expect(route.request().method()).toBe("GET");
    const field = query.get("field");
    expect(["arguments", "result"]).toContain(field);
    const body = field === "result" ? content : "{}";
    const bytes = Buffer.from(body);
    expect(Number(query.get("cursor"))).toBe(0);
    expect(Number(query.get("max_bytes"))).toBeGreaterThanOrEqual(bytes.length);
    await route.fulfill({
      json: {
        session_id: "s1",
        execution_id: 23,
        call_id: callId,
        field,
        content: body,
        cursor: 0,
        next_cursor: bytes.length,
        end_cursor: bytes.length,
        revision: 1,
        available: true,
        source_hash: createHash("sha256").update(bytes).digest("hex"),
      },
    });
  });
}
