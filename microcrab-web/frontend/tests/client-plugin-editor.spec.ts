import { expect, test, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { stateInspection } from "./state-inspection-fixture";
import type { Json } from "../src/plugins/types";

type ScopedWrite = {
  name: string;
  value: Json;
  visibility: string;
  persistence: string;
  editors: string[];
};
type Patch = {
  operation_id: string;
  expected: ReturnType<typeof stateInspection>["witness"];
  change: {
    set?: Record<string, Json>;
    scoped_set?: ScopedWrite[];
    remove?: string[];
  };
};

// Zig Variables Injector submits one field per checked write. The dedicated Zig
// Worker suite covers late receipts, conflicts and queued or unknown outcomes.
// Repeat the core editing flow on the emitted UI.
async function openEditor(page: Page, saved = false) {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const values: Record<string, Json> = {
    owned: { initial: true },
    hidden: "preserved",
    delegated: 7,
    editable: 7,
    framework: "runtime fact",
  };
  const metadata: Record<string, Record<string, Json>> = {
    owned: {
      visibility: "visible",
      persistence: "persisted",
      editors: ["client"],
    },
    hidden: { visibility: "invisible", persistence: "ephemeral" },
    editable: {
      visibility: "visible",
      persistence: "persisted",
      editors: ["client", "agent"],
    },
    delegated: {
      visibility: "visible",
      persistence: "persisted",
      owner: "agent",
      editors: ["agent", "client"],
    },
  };
  const writes: Patch[] = [];
  const inspection = () =>
    stateInspection(values, metadata, String(writes.length + 1));
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
    const current = inspection();
    return route.fulfill({
      json: saved
        ? { ...current, witness: { checkpoint_id: "retained" } }
        : current,
    });
  });
  await page.route("**/api/v1/sessions/s1/variables", async (route) => {
    const body = route.request().postDataJSON() as Patch;
    const before = inspection().witness;
    expect(body.expected).toEqual(before);
    expect(
      writes.some((write) => write.operation_id === body.operation_id),
    ).toBe(false);
    writes.push(body);
    Object.assign(values, body.change.set);
    for (const { name, value, ...policy } of body.change.scoped_set ?? []) {
      values[name] = value;
      metadata[name] = { ...policy, owner: "client" };
    }
    for (const key of body.change.remove ?? []) {
      delete values[key];
      delete metadata[key];
    }
    await route.fulfill({
      json: {
        operation_id: body.operation_id,
        status: "applied",
        boundary: "next_state_patch",
        commit: { before, after: inspection().witness, changed: true },
      },
    });
  });
  await page.goto("/#/session/s1/plugins/microcrab.variables-injector");
  const frame = page
    .getByTestId("expanded-plugin-page")
    .getByTestId("plugin-webview")
    .contentFrame();
  const card = (key: string) =>
    frame.locator('.var-card[data-key="' + key + '"]');
  await expect(card("owned")).toContainText('"initial": true');
  return { frame, card, writes, values };
}

test("checked field edits preserve filtered values and reject unauthorized controls", async ({
  page,
}) => {
  const { frame, card, writes, values } = await openEditor(page);
  for (const key of ["framework", "delegated", "hidden"])
    await expect(card(key)).toHaveCount(0);
  await frame.getByRole("searchbox").fill("editable");
  await expect(card("owned")).toHaveCount(0);
  await card("editable").locator(".op-edit").click();
  await frame.locator("#modal-val").fill("42");
  await frame.locator("#modal-save").click();
  await expect(card("editable").locator(".val-preview")).toHaveText("42");
  await frame.getByRole("searchbox").clear();
  await frame.locator("#btn-new").click();
  await frame.locator("#modal-key").fill("created");
  await frame.locator("#modal-val").fill("[null,false,42]");
  await frame.locator("#modal-save").click();
  await expect(card("created")).toBeVisible();
  await card("owned").locator(".op-del").click();
  await frame.locator("#delete-cancel").click();
  expect(writes).toHaveLength(2);
  await card("owned").locator(".op-del").click();
  await frame.locator("#delete-confirm").click();
  await expect(card("owned")).toHaveCount(0);
  expect(writes.map(({ change }) => change)).toEqual([
    { set: { editable: 42 } },
    {
      scoped_set: [
        {
          name: "created",
          value: [null, false, 42],
          visibility: "visible",
          persistence: "persisted",
          editors: ["agent", "client", "runtime"],
        },
      ],
    },
    { remove: ["owned"] },
  ]);
  expect(values).toMatchObject({
    hidden: "preserved",
    delegated: 7,
    framework: "runtime fact",
  });
  await page.reload();
  await expect(card("created")).toContainText("42");
  await expect(card("owned")).toHaveCount(0);
});

test("saved checkpoint inspection has no live write authority", async ({
  page,
}) => {
  const { frame, card, writes } = await openEditor(page, true);
  await expect(frame.locator("#btn-new")).toBeDisabled();
  await expect(card("owned").locator(".op-edit")).toBeDisabled();
  await expect(card("owned").locator(".op-del")).toBeDisabled();
  await expect(card("hidden")).toHaveCount(0);
  await expect(card("delegated")).toHaveCount(0);
  expect(writes).toHaveLength(0);
});
