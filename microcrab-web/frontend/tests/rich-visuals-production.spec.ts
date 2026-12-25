import { nativeBackend } from "./native-fixture";
import { expect, test } from "@playwright/test";
import { readFileSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { gzipSync } from "node:zlib";

// Run after `npm run build -- --manifest`. This checks emitted production artifacts.
test("production static entry excludes rich engines, CSS and glyph fonts", () => {
  const dist = resolve(import.meta.dirname, "../dist");
  const manifest = JSON.parse(
    readFileSync(resolve(dist, ".vite/manifest.json"), "utf8"),
  );
  const staticKeys = new Set<string>();
  const walk = (key: string) => {
    if (staticKeys.has(key)) return;
    staticKeys.add(key);
    for (const dep of manifest[key]?.imports ?? []) walk(dep);
  };
  walk("index.html");
  const eager = [...staticKeys].flatMap((key) => [
    manifest[key].file,
    ...(manifest[key].css ?? []),
    ...(manifest[key].assets ?? []),
  ]);
  expect(
    eager.filter((file) =>
      /mermaid|echarts|math-engine|katex|\.(?:woff2?|ttf)/i.test(file),
    ),
  ).toEqual([]);
  const budgets: Record<string, number> = {
    "mermaid.core": 180000,
    "echarts-engine": 220000,
    katex: 90000,
    "math-engine": 12000,
  };
  for (const [label, limit] of Object.entries(budgets)) {
    const entry = Object.values(manifest).find((entry: any) =>
      entry.file.includes(`/` + label + "-"),
    ) as any;
    expect(entry, label).toBeTruthy();
    const file = resolve(dist, entry.file);
    const gzipBytes = gzipSync(readFileSync(file)).byteLength;
    expect(gzipBytes, label).toBeLessThan(limit);
    console.log(
      `${label}: ${statSync(file).size} raw bytes; ${gzipBytes} gzip bytes (limit ${limit})`,
    );
  }
  const math = Object.values(manifest).find(
    (entry: any) =>
      entry.file.includes("/math-engine-") && entry.file.endsWith(".js"),
  ) as any;
  expect(math.css.some((file: string) => file.includes("math-engine"))).toBe(
    true,
  );
});

test("production startup requests zero rich engine/font assets", async ({
  page,
}) => {
  const resources: string[] = [];
  page.on("request", (request) => resources.push(request.url()));
  await page.route("**/api/**", (route) =>
    route.fulfill({ status: 503, contentType: "application/json", body: "{}" }),
  );
  await page.goto("/index.html");
  await expect
    .poll(() => resources.some((url) => /assets\/index-.*\.js/.test(url)))
    .toBe(true);
  await page.waitForLoadState("networkidle");
  expect(
    resources.filter((url) =>
      /mermaid|echarts|katex|math-engine|\.(?:woff2?|ttf)(?:\?|$)/i.test(url),
    ),
  ).toEqual([]);
});

const fence = (language: string, source: string) =>
  `\`\`\`${language}\n${source}\n\`\`\``;

const diagrams: Record<string, string> = {
  "graph flowchart flowchart-elk": " TD\nA-->B",
  sequenceDiagram: "\nA->>B: metadata: x<10 ms",
  "classDiagram classDiagram-v2": "\nclass A {\n<<interface>>\n}",
  "stateDiagram stateDiagram-v2": "\nstate x <<choice>>\nx --> A",
  "xychart xychart-beta":
    '\n    title "可见大仓的强平价分布（BTC）"\n    x-axis ["39k多", "58-60k空", "62-64k空", "74-76k空", "82-84k空", "96k以上空"]\n    y-axis "BTC" 0 --> 2800\n    bar [7, 1143, 669, 19, 1071, 1026]',
  pie: '\n"A": 1',
  quadrantChart: "\nA: [0.3, 0.4]",
  "radar-beta": "\naxis a,b,c\ncurve c{1,2,3}",
  "sankey sankey-beta": "\nA,B,1",
  "treemap treemap-beta": '\n"A" : 1',
  "venn-beta": '\n set A["A"]',
  gantt: "\ntitle A\nTask :a, 2020-01-01, 1d",
  timeline: "\n2020 : A",
  journey: "\nsection A\nTest: 5: Me",
  kanban: "\n  a[A]\n    b[B]",
  mindmap: "\n root\n  A",
  "ishikawa ishikawa-beta": "\n  Problem\n    Cause",
  "wardley-beta": "\nanchor User [0.9, 0.5]",
  "cynefin-beta": '\nclear\n  "test"',
  "swimlane-beta": "\nA-->B",
  eventmodeling: "\ntf 1 cmd Create",
  erDiagram: "\nA ||--o{ B : has",
  gitGraph: "\ncommit",
  requirementDiagram:
    "\nrequirement r1 {\nid: 1\ntext: hello\nrisk: low\nverifymethod: test\n}",
  "architecture-beta": "\nservice a(server)[API]",
  "block block-beta": "\nA",
  "packet packet-beta": '\n0-7: "A"',
  "treeView-beta": "\n  A",
  "C4Context C4Container C4Component C4Dynamic C4Deployment": '\nPerson(a,"A")',
  "railroad-beta": '\nA = terminal("a");',
  "railroad-ebnf-beta railroad-abnf-beta": '\nA = "a";',
  "railroad-peg-beta": '\nA <- "a";',
  info: "",
};
test("Mermaid built-in diagrams and aliases", async ({ page }) => {
  test.setTimeout(90000);
  const cases = Object.entries(diagrams).flatMap(([names, body]) =>
    names.split(" ").map((name) => ({ name, source: name + body })),
  );
  const text = cases
    .map(({ source }, i) =>
      fence(i % 2 ? "mermaid" : "mermaid-diagram", source),
    )
    .join("\n\n");
  const snapshot = (await nativeBackend(page)).snapshot();
  snapshot.messages = [
    { id: "user", role: "user", text: "Charts", parts: [], tool_calls: [] },
    { id: "assistant", role: "assistant", text, parts: [], tool_calls: [] },
  ];
  snapshot.history_view = {
    lineage: "diagrams",
    epoch: 0,
    message_count: 2,
    start_cursor: 0,
    end_cursor: 2,
    turns: [],
  };
  await page.goto("/#session/s1");
  const blocks = page.getByTestId("code-block");
  await expect(blocks).toHaveCount(cases.length);
  await expect(
    page.locator(
      '[data-testid="mermaid-fallback-notice"], [data-testid="mermaid-preview"]',
    ),
  ).toHaveCount(cases.length, { timeout: 60000 });
  for (const [i, { name }] of cases.entries()) {
    const svg = blocks
      .nth(i)
      .getByTestId("mermaid-preview")
      .locator("svg")
      .first();
    expect
      .soft(
        await svg.locator("path,rect,text,circle,foreignObject,line").count(),
        name,
      )
      .toBeGreaterThan(0);
    if (name.startsWith("xychart")) {
      await expect(svg).toContainText("可见大仓的强平价分布（BTC）");
      const heights = await svg
        .locator(".bar-plot-0 rect")
        .evaluateAll((bars) =>
          bars.map((bar) => Number(bar.getAttribute("height"))),
        );
      expect(heights).toHaveLength(6);
      const values = [7, 1143, 669, 19, 1071, 1026];
      const scale = (heights[1] - heights[0]) / (values[1] - values[0]);
      expect(scale).toBeGreaterThan(0);
      for (const [index, value] of values.entries())
        expect((heights[index] - heights[0]) / scale).toBeCloseTo(
          value - values[0],
        );
    }
  }
});
