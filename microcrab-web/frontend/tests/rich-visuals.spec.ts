import { expect, test, type Page } from "@playwright/test";
import {
  chartOption,
  closedFence,
  safeMath,
  safeMermaid,
  LIMITS,
} from "../src/features/visualizers/policy";

const spec = JSON.stringify({
  xAxis: { type: "category", data: ["A", "B"] },
  yAxis: { type: "value" },
  legend: { data: ["Count"] },
  dataZoom: [{ type: "inside" }],
  tooltip: { trigger: "axis" },
  series: [{ name: "Count", type: "bar", data: [2, 4] }],
});
const fence = (language: string, source: string) =>
  `\`\`\`${language}\n${source}\n\`\`\``;
async function mount(
  page: Page,
  text: string,
  rich: { streaming: boolean } | null = { streaming: false },
) {
  page.on("pageerror", (error) =>
    console.error("Visual fixture page error:", error.message),
  );
  await page.addInitScript(() => {
    localStorage.setItem("microcrab.ui.locale", "en");
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (value: string) => {
          (window as any).__copied = value;
        },
      },
    });
  });
  await page.route("**/rich-visual-fixture", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: `<html data-theme="light"><body><div id="root"></div><script type="module">
import RefreshRuntime from '/@react-refresh'; RefreshRuntime.injectIntoGlobalHook(window); window.$RefreshReg$=()=>{}; window.$RefreshSig$=()=>type=>type; window.__vite_plugin_react_preamble_installed__=true;
const {default: React}=await import('/node_modules/.vite/deps/react.js');
const {default: ReactDOM}=await import('/node_modules/.vite/deps/react-dom_client.js');
const {Markdown}=await import('/src/features/views.tsx');
const {AppProvider,AppStore}=await import('/src/state/index.ts');
AppStore.prototype.start=()=>{};
const {setActiveLocale}=await import('/src/i18n/index.ts'); setActiveLocale('en');
await import('/src/styles/tokens.css'); await import('/src/styles/components.css');
const root=ReactDOM.createRoot(document.getElementById('root'));
window.__props=${JSON.stringify({ text, ...(rich ? { rich } : {}) }).replace(/</g, "\\u003c")};
window.__render=(props={})=>{Object.assign(window.__props,props);root.render(React.createElement(AppProvider,null,React.createElement(Markdown,window.__props)));};window.__render();
</script></body></html>`,
    }),
  );
  await page.goto("/rich-visual-fixture");
  await expect(page.locator(".markdown-body")).toBeVisible();
}
async function update(page: Page, props: Record<string, unknown>) {
  await page.evaluate((props) => (window as any).__render(props), props);
}

test("data-only chart admission rejects executable/resource surfaces and bounded work", () => {
  expect(chartOption(spec)).not.toBeNull();
  for (const patch of [
    { graphic: { type: "image", style: { image: "https://evil.test/a" } } },
    { tooltip: { formatter: "<img src=x>" } },
    {
      series: [
        { type: "line", data: [1], symbol: "image://https://evil.test/x" },
      ],
    },
    { title: { text: "https://evil.test" } },
    { series: [{ type: "custom", data: [1] }] },
    { series: [{ type: "line", data: Array(LIMITS.points + 1).fill(0) }] },
    { constructor: {} },
    { xAxis: { data: [{}] } },
  ])
    expect(
      chartOption(JSON.stringify({ ...JSON.parse(spec), ...patch })),
    ).toBeNull();
  expect(chartOption("{")).toBeNull();
  expect(chartOption(" ".repeat(LIMITS.bytes + 1))).toBeNull();
  expect(
    chartOption('{"series":' + "[".repeat(20) + "0" + "]".repeat(20) + "}"),
  ).toBeNull();
  expect(safeMath("\\href{https://evil.test}{x}")).toBe(false);
});

test("chart admission preserves complete data or rejects the entire preview", () => {
  const series = { type: "line", data: [1] };
  for (const patch of [
    { series: Array.from({ length: LIMITS.series + 1 }, () => series) },
    { series: [{ type: "line", data: [1, "invalid", 2] }] },
    {
      series: [
        { type: "line", data: Array(2001).fill(0) },
        { type: "bar", data: Array(2000).fill(1) },
      ],
    },
    { yAxis: [{}, {}, {}] },
    { xAxis: { data: Array(LIMITS.points + 1).fill("A") } },
    { dataZoom: Array.from({ length: 3 }, () => ({ type: "inside" })) },
  ])
    expect(
      chartOption(JSON.stringify({ series: [series], ...patch })),
    ).toBeNull();
  const axes = chartOption(
    JSON.stringify({
      yAxis: [{}, { name: "Secondary", type: "value" }],
      series: [{ ...series, yAxisIndex: 1, unsupportedStyle: "passive" }],
    }),
  );
  expect(axes?.yAxis).toEqual([{}, { name: "Secondary", type: "value" }]);
  expect(axes?.series[0]).toMatchObject({ data: [1], yAxisIndex: 1 });
  expect(axes?.series[0]).not.toHaveProperty("unsupportedStyle");
});

test("Mermaid source admission locks configuration, directives, HTML and complexity", () => {
  expect(safeMermaid("flowchart TD\nA[Start] --> B[End]")).toBe(true);
  expect(safeMermaid("flowchart LR\nA <-->|events| B")).toBe(true);
  expect(safeMermaid("graph TD\nA --- B")).toBe(true);
  expect(
    safeMermaid("classDiagram\nclass Animal {\n+name\n}\nAnimal --> Food"),
  ).toBe(true);
  expect(safeMermaid('flowchart TD\nA["x<10"] --> B')).toBe(true);
  // Ordinary words, %% comments, <br/>, comparisons (x < 10) and // labels remain admitted.
  expect(
    safeMermaid(
      [
        "flowchart TD",
        "%% Leading comment mentioning config style init link",
        'Config[Load Config] -->|"x < 10"| Init["Init // Setup<br/>Link & Style Icon"]',
        "Init --> Link[Links]",
        "Link --> Style[Apply Style]",
      ].join("\n"),
    ),
  ).toBe(true);
  expect(
    safeMermaid('flowchart TD\nA@{ shape: rect, label: "safe } text" } --> B'),
  ).toBe(true);
  expect(
    safeMermaid("flowchart TD\nA@{ shape: rect, label: User's Profile } --> B"),
  ).toBe(true);
  expect(
    safeMermaid('flowchart TD\nA@{ shape: rect, label: "a #1 & *safe*?" } --> B'),
  ).toBe(true);
  expect(
    safeMermaid("classDiagram\nLink --> Node\nCallback ..> Handler"),
  ).toBe(true);
  expect(
    safeMermaid("sequenceDiagram\nLink ->> Bob: hi\nDetails --> Bob: ok"),
  ).toBe(true);
  expect(
    safeMermaid(
      'classDiagram\nStyle ..> Node\nStyle *-- Node\nStyle <|-- Node\nLink "1" --> "n" Node',
    ),
  ).toBe(true);
  expect(
    safeMermaid(
      'stateDiagram-v2\nstate "click here" as A\nA --> B : apply style here',
    ),
  ).toBe(true);
  expect(
    safeMermaid("sequenceDiagram\nLink->>Bob: hi\nDetails-->Bob: ok"),
  ).toBe(true);
  expect(safeMermaid("classDiagram\nLink-->Node\nStyle : +int size")).toBe(true);
  expect(safeMath("a".repeat(LIMITS.mathBytes + 1))).toBe(false);
  expect(safeMath("\\\\def\\\\x{\\\\x}\\\\x")).toBe(false);
  for (const source of [
    "%%{init: {'securityLevel':'loose'}}%%\ngraph TD\nA-->B",
    "---\nconfig: {}\n---\ngraph TD\nA-->B",
    'graph TD\nclick A "https://evil.test"',
    "graph TD\nstyle A fill:#f00",
    "graph TD\nclassDef bad fill:#f00",
    "graph TD\nlinkStyle 0 stroke:#f00",
    'graph TD\nA@{ img: "https://evil.test/x.png" }',
    'flowchart TD\nA@{\n  img: "//evil.test/x.png"\n}',
    'flowchart TD\nA@{\n  icon: "fa:user"\n}',
    'flowchart TD\nA@{ label: "}", img: "//evil.test/x.png" }',
    'flowchart TD\nA@{ "img": "//evil.test/x.png" }',
    "flowchart TD\nA@{ 'icon': \"fa:user\" }",
    "flowchart TD\nA@{ label: 'can\\'t }', img: \"//evil.test/x.png\" }",
    'flowchart TD\nA@{ a: \'1\\\', img: "//evil.test/x.png" }',
    'flowchart TD\nA@{ "\\u0069mg": "//evil.test/x.png" }',
    'flowchart TD\nA@{ label: "unclosed',
    "flowchart TD\nA@{ a: can't, img: \"//evil.test/x.png\", b: won't }",
    "flowchart TD\nA@{ a: '1\\\\', img: \"//evil.test/x.png\" # ' }",
    "flowchart TD\nA@{\n  # '\n  img: \"//evil.test/x.png\"\n  # '\n}",
    'flowchart TD\nA@{ x: &k img, *k : "//evil.test/x.png" }',
    'flowchart TD\nB["hello @{"] --> A@{ img: //evil.test/x.png } --> C["}"]',
    "flowchart TD\nA@{ label: foo 'a, img: //example.test/x.png, b: c' }",
    "flowchart TD\nA@{\n  label: foo 'bar\n  img: //example.test/x.png\n  other: baz'\n}",
    "flowchart TD\nA@{\n  label: foo\n    'bar\n  img: //example.test/x.png\n  other: baz'\n}",
    'flowchart TD\nA@{ label: foo "a, img: //example.test/x.png, b: c" }',
    "flowchart TD\nA@{ label: foo 'a, x: &k img, *k : //example.test/x.png, b: c' }",
    "flowchart TD\nA@{ label: '<_ a=\", img: //evil.test/x.png, form: \"y>' }",
    "flowchart TD\nA@{ label: '<_ a=\", icon: fa:user, form: \"y>' }",
    "flowchart TD\nB[\"<_ \"]\nA@{ label: 'a=\", img: //evil.test/x.png, form: \"y' }\nC[\">\"]",
    'flowchart TD\n%% <x\nB[a="]\nA@{ label: "x\', img: //evil.test/new1a.png, form: \'y=" }\nC["] --> D',
    '%% <0\nflowchart TD\nB[a="]\nA@{ label: "x\', icon: fa:user, form: \'y=" }\nC["] --> D',
    "flowchart TD\nA@{ label: '<0 a=\", img: //evil.test/x.png, form: \"y>' }",
    'flowchart TD\rA[hi]\rclick A "/target"',
    'flowchart TD\n%% comment\rclick A "/target"',
    'sequenceDiagram\rparticipant Alice\rdetails Alice: secret-id',
    'classDiagram\rclass Animal\rlink Animal "/target"',
    'stateDiagram-v2\rA-->B\rstyle A fill:#f00',
    'flowchart TD' + '\rA-->B'.repeat(200),
    'sequenceDiagram\nparticipant Alice\nproperties Alice: {"icon": "//evil.test/x.png"}',
    'sequenceDiagram\nparticipant .a\ndetails.a: secret-id',
    'sequenceDiagram\nparticipant .a\nproperties.a: {"icon": "//evil.test/new2b.png"}',
    'sequenceDiagram\nparticipant .a\nproperties.a: {"class": "injected-cls"}',
    'sequenceDiagram\nparticipant .a\nlink.a: Dash @ //evil.test/new2d',
    'sequenceDiagram\nparticipant $a\nlinks$a: {"Dash": "//evil.test/new2e"}',
    'flowchart TD\nA[hi]\naccDescr { hi } click A "/target"',
    'flowchart TD\nA[hi]\naccDescr {\nhi\n} style A fill:#f00',
    'sequenceDiagram\nparticipant Alice\naccDescr { hi } details Alice: secret-id',
    'sequenceDiagram\nparticipant Alice\naccDescr {\nhi\n} properties Alice: {"icon": "//evil.test/x.png"}',
    'stateDiagram-v2\nA --> B style A fill:#f00',
    'stateDiagram-v2\nA --> B classDef bad fill:#f00',
    'stateDiagram-v2\nA --> B click A href "/target"',
    'stateDiagram-v2\nhide empty description style A fill:#f00',
    'stateDiagram-v2\nscale 100 width style A fill:#f00',
    'stateDiagram-v2\nnote right of A\nhi\nend note style A fill:#f00',
    'stateDiagram-v2\nA" --> B classDef bad fill:url(//evil.test/cd.svg#p) /* " */\nclass B bad',
    'stateDiagram-v2\nA" --> B style B fill:#f00 /* " */',
    'stateDiagram-v2\nA" --> B click B href "/target"',
    'stateDiagram-v2\nA:::c style A fill:url(//evil.test/s.svg#p)',
    'stateDiagram-v2\nA:::c style A fill:#f00',
    'stateDiagram-v2\nA:::c classDef bad fill:#f00\nclass A bad',
    'stateDiagram-v2\nA:::c click A href "/target"',
    'stateDiagram-v2\n.a\nclick.a "/target" "tip"',
    'stateDiagram-v2\n$a\nclick$a "/target" "tip"',
    'flowchart TD\n.a[hi]\nclick.a "/target"',
    'flowchart TD\n.a[hi]\nstyle.a fill:#f00',
    'flowchart TD\n.a --> B\nclick .a "//evil.test"',
    'flowchart TD\n-a --> B\nclick -a "//evil.test"',
    'flowchart TD\n.a --> B\nstyle .a fill:#f00',
    'flowchart TD\nclassDef .bad fill:#f00',
    'flowchart TD\n-x[Node]\nclick -x "/target"',
    'flowchart TD\n-x[Node]\nstyle -x fill:#f00',
    'flowchart TD\nA:::-x\nclassDef -x fill:#f00',
    'classDiagram\nclass `-x`\nclick -x href "/target"',
    'classDiagram\nclass `a`\nclick`a` href "/target"',
    'classDiagram\nclass `a`\nlink`a` "//evil.test/new3b"',
    'classDiagram\nclass `a`\ncallback`a` "fn"',
    'classDiagram\nclass -a\nclick-a href "/target"',
    'classDiagram\nclass -a\nlink-a "//evil.test/new3e"',
    'flowchart TD\nsubgraph s1\nA\nend click A "/target"',
    'flowchart TD\nsubgraph s1\nA\nend style A fill:#f00',
    'flowchart TD\nsubgraph s1\nA\nend classDef bad fill:#f00',
    'flowchart TD\nA --> B\nsubgraph s1\nC\nend linkStyle 0 stroke:#f00',
    'stateDiagram-v2 style A fill:#f00',
    'stateDiagram-v2\nstate A {\nB\n} classDef bad fill:#f00',
    "sequenceDiagram\nlink Alice: Dash @ //evil.test",
    "sequenceDiagram\ndetails Alice: secret-dom-node",
    "sequenceDiagram details Alice: secret-id",
    "sequenceDiagram link Alice: Dash @ //example.test",
    'sequenceDiagram links Alice: {"Dash": "//example.test"}',
    "sequenceDiagram\nparticipant Alice\nloop x\nAlice->>Bob: hi\nend details Alice: secret-id",
    "sequenceDiagram\nlink -x: Dash @ //example.test",
    'classDiagram\nlink Animal "//evil.test" "tip"',
    'classDiagram\ncallback Animal "fn"',
    'graph TD\nA["x<10"] --> B[<img src=x>]',
    "graph TD\nA[<img src=x>]",
    "graph TD\nA[javascript:alert(1)]",
    "graph TD\n" + "A-->B\n".repeat(200),
  ])
    expect(safeMermaid(source), source.slice(0, 120)).toBe(false);
  expect(closedFence("```mermaid\nA-->B")).toBe(false);
  expect(closedFence("```mermaid\nA-->B\n```")).toBe(true);
  expect(closedFence("````mermaid\nA-->B\n```")).toBe(false);
  expect(closedFence("~~~chart\r\n{}\r\n~~~")).toBe(true);
});

test("Mermaid renders flowcharts with ordinary Config/Init/Style/Link labels, comments, <br/> and x < 10", async ({
  page,
}) => {
  const source = [
    "flowchart TD",
    "%% Pipeline overview mentioning config and init",
    'Config[Config Loader] -->|"x < 10"| Init["Init // Boot<br/>Step"]',
    "Init --> Style[Style Check] --> Link[Link Output]",
  ].join("\n");
  await mount(page, fence("mermaid", source));
  const preview = page.getByTestId("mermaid-preview");
  await expect(preview).toBeVisible({ timeout: 30000 });
  await expect(preview.locator("svg")).toContainText("Config Loader");
  await expect(preview.locator("svg")).toContainText("x < 10");
  await expect(preview.locator("svg")).toContainText("Link Output");
});

test("Mermaid renders bidirectional edges in the architecture flowchart", async ({
  page,
}) => {
  const source = `flowchart LR
    UI["React / TypeScript 前端"] <-->|"HTTP + WebSocket"| Server["Apps · Server"]
    Server <--> Session["Core · Session"]
    Session <-->|"模型请求和流式响应"| Model["Transport / 模型提供商"]
    Session <-->|"会话记录与恢复"| Storage["Storage / Journal"]
    Session <-->|"Agent WIT"| Agent["WASM Agent"]
    Agent -->|"工具调用由 Session 准入"| Host["Host 接口"]
    Host --> Bridge["Apps · Local Bridge / 原生工作区"]
    Host --> Sandbox["浏览器 Sandbox"]
    UI <--> Plugins["浏览器客户端插件"]`;
  await mount(page, fence("mermaid", source));
  const preview = page.getByTestId("mermaid-preview");
  await expect(preview).toBeVisible({ timeout: 30000 });
  await expect(preview.locator("svg path[marker-start][marker-end]")).toHaveCount(6);
});

test("generic Markdown stays raw; streaming renders closed fences immediately without remounting and defers math", async ({
  page,
}) => {
  const requests: string[] = [];
  page.on("request", (request) => requests.push(request.url()));
  const closedDiagram = fence("mermaid", "flowchart TD\nA-->B");
  const text = closedDiagram + "\n\n$E=mc^2$";
  await mount(page, text, null);
  await expect(page.getByTestId("code-block")).toBeVisible();
  expect(
    requests.filter((url) =>
      /MermaidBlock|EChartsBlock|math-engine|katex|mermaid\/|\.woff/.test(url),
    ),
  ).toEqual([]);

  // Unclosed fence during streaming stays raw without loading Mermaid or math.
  await update(page, {
    text: "```mermaid\nflowchart TD\nA-->B",
    rich: { streaming: true },
  });
  await expect(page.getByTestId("mermaid-preview")).toHaveCount(0);
  expect(
    requests.filter((url) => /MermaidBlock|math-engine|\.woff/.test(url)),
  ).toEqual([]);

  // Closing the fence renders Mermaid immediately during streaming, while math stays deferred.
  await update(page, { text, rich: { streaming: true } });
  await expect(page.getByTestId("mermaid-preview")).toBeVisible({
    timeout: 30000,
  });
  await expect(page.getByTestId("math-preview")).toHaveCount(0);
  expect(requests.some((url) => /math-engine/.test(url))).toBe(false);

  // Appending trailing streaming prose preserves the rendered Mermaid SVG element without remounting.
  await page.evaluate(() => {
    (window as any).__mermaidSvg = document.querySelector(
      '[data-testid="mermaid-preview"] svg',
    );
  });
  await update(page, {
    text: text + "\n\nMore streaming prose...",
    rich: { streaming: true },
  });
  expect(
    await page.evaluate(
      () =>
        document.querySelector('[data-testid="mermaid-preview"] svg') ===
        (window as any).__mermaidSvg,
    ),
  ).toBe(true);

  // Finalizing the stream enables math rendering.
  await update(page, { text, rich: { streaming: false } });
  await expect(page.getByTestId("math-preview")).toBeVisible();
  expect(requests.some((url) => /math-engine/.test(url))).toBe(true);
});

test("Mermaid modal IDs are unique, theme reacts, raw copy preserves CRLF and invalid stays quiet", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const source = "flowchart TD\r\nA[Start] --> B[End]\r\n";
  await mount(page, "```mermaid\r\n" + source + "```");
  await expect(page.getByTestId("mermaid-preview")).toBeVisible({
    timeout: 30000,
  });
  await page
    .getByTestId("code-block")
    .getByRole("button", { name: "Copy", exact: true })
    .click();
  expect(await page.evaluate(() => (window as any).__copied)).toBe(source);
  await page
    .getByRole("button", { name: "Expand content", exact: true })
    .click();
  await expect(page.getByTestId("mermaid-preview")).toHaveCount(2);
  const ids = await page
    .locator('[data-testid="mermaid-preview"] svg')
    .evaluateAll((elements) => elements.map((element) => element.id));
  expect(new Set(ids).size).toBe(2);
  await page.keyboard.press("Escape");
  await page.evaluate(() => (document.documentElement.dataset.theme = "dark"));
  await expect(page.getByTestId("mermaid-preview")).toBeVisible();
  await update(page, { text: fence("mermaid", "flowchart TD\nA[broken") });
  await expect(page.getByTestId("mermaid-preview")).toHaveCount(0);
  await expect(page.getByTestId("mermaid-fallback-notice")).toBeVisible();
  await expect(page.locator(".code-block-pre")).toContainText("A[broken");
  expect(await page.locator(".visual-mermaid-temporary").count()).toBe(0);
  expect(errors).toEqual([]);
});

test("ECharts retains container and interactions through updates and invalid recovery; resizes", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await mount(page, fence("echarts", spec));
  await expect(page.getByTestId("echarts-preview")).toHaveAttribute(
    "data-valid",
    "true",
    { timeout: 30000 },
  );
  await page.evaluate(async () => {
    const engine = await import(
      /* @vite-ignore */ "/tests/echarts-instance.ts"
    );
    const element = document.querySelector<HTMLElement>('[data-testid="echarts-preview"]')!;
    (window as any).__chartElement = element;
    const chart = engine.getInstanceByDom(element)!;
    chart.dispatchAction({ type: "legendUnSelect", name: "Count" });
    chart.dispatchAction({ type: "dataZoom", start: 20, end: 80 });
    (window as any).__chart = chart;
  });
  await update(page, {
    text: fence("echarts", spec.replace("[2,4]", "[5,7]")),
  });
  await expect(page.getByTestId("echarts-preview")).toHaveAttribute(
    "data-valid",
    "true",
  );
  expect(
    await page.evaluate(
      () => (window as any).__chart.getOption().legend[0].selected.Count,
    ),
  ).toBe(false);
  expect(
    await page.evaluate(
      () => (window as any).__chart.getOption().dataZoom[0].start,
    ),
  ).toBe(20);
  await update(page, { text: fence("echarts", "{invalid") });
  await expect(page.getByTestId("echarts-preview")).toHaveAttribute(
    "data-valid",
    "false",
  );
  await expect(page.getByTestId("code-block")).toContainText("{invalid");
  await expect(page.getByTestId("echarts-error")).toBeVisible();
  await update(page, { text: fence("echarts", spec) });
  await expect(page.getByTestId("echarts-preview")).toHaveAttribute(
    "data-valid",
    "true",
  );
  expect(
    await page.evaluate(
      () =>
        (window as any).__chartElement ===
        document.querySelector('[data-testid="echarts-preview"]'),
    ),
  ).toBe(true);
  await page.setViewportSize({ width: 390, height: 800 });
  await expect
    .poll(() => page.evaluate(() => (window as any).__chart.getWidth()))
    .toBeLessThan(400);
  expect(errors).toEqual([]);
});

test("ECharts shares bounded legend and zoom choices across theme, modal and Raw without crossing identities", async ({
  page,
}) => {
  await mount(page, fence("echarts", spec));
  await expect(page.getByTestId("echarts-preview")).toHaveAttribute(
    "data-valid",
    "true",
    { timeout: 30000 },
  );
  await page.evaluate(async () => {
    (window as any).__chartEngine = await import(
      /* @vite-ignore */ "/tests/echarts-instance.ts"
    );
    const chart = (window as any).__chartEngine.getInstanceByDom(
      document.querySelector('[data-testid="echarts-preview"]'),
    );
    (window as any).__beforeTheme = chart;
    chart.dispatchAction({ type: "legendUnSelect", name: "Count" });
    chart.dispatchAction({ type: "dataZoom", start: 20, end: 80 });
  });
  const states = () =>
    page.evaluate(() =>
      [...document.querySelectorAll('[data-testid="echarts-preview"]')].map(
        (element) => {
          const chart = (window as any).__chartEngine.getInstanceByDom(element);
          const option = chart?.getOption();
          return option?.legend && option?.dataZoom
            ? {
                selected: option.legend[0].selected.Count !== false,
                start: option.dataZoom[0].start,
                end: option.dataZoom[0].end,
              }
            : null;
        },
      ),
    );
  const selected = (value: boolean, start: number, end: number) => ({
    selected: value,
    start,
    end,
  });
  await expect.poll(states).toEqual([selected(false, 20, 80)]);
  await update(page, {
    text: fence("echarts", spec.replace("[2,4]", "[7,9]")),
  });
  await expect.poll(states).toEqual([selected(false, 20, 80)]);
  await page.evaluate(() => (document.documentElement.dataset.theme = "dark"));
  await expect
    .poll(() => page.evaluate(() => (window as any).__beforeTheme.isDisposed()))
    .toBe(true);
  await expect.poll(states).toEqual([selected(false, 20, 80)]);
  await page
    .getByRole("button", { name: "Expand content", exact: true })
    .click();
  await expect
    .poll(states)
    .toEqual([selected(false, 20, 80), selected(false, 20, 80)]);
  await page.evaluate(() => {
    const chart = (window as any).__chartEngine.getInstanceByDom(
      document.querySelector('dialog [data-testid="echarts-preview"]'),
    );
    chart.dispatchAction({ type: "legendSelect", name: "Count" });
    chart.dispatchAction({ type: "dataZoom", start: 35, end: 70 });
  });
  await expect
    .poll(states)
    .toEqual([selected(true, 35, 70), selected(true, 35, 70)]);
  await page.keyboard.press("Escape");
  await expect.poll(states).toEqual([selected(true, 35, 70)]);
  await page
    .getByRole("combobox", { name: "Display format" })
    .selectOption("raw");
  await expect(page.getByTestId("echarts-preview")).toHaveCount(0);
  await page
    .getByRole("combobox", { name: "Display format" })
    .selectOption("preview");
  await expect.poll(states).toEqual([selected(true, 35, 70)]);
  await update(page, {
    text: fence("echarts", spec.replaceAll("Count", "Other")),
  });
  await expect
    .poll(() =>
      page.evaluate(() => {
        const chart = (window as any).__chartEngine.getInstanceByDom(
          document.querySelector('[data-testid="echarts-preview"]'),
        );
        const option = chart?.getOption();
        return option?.legend && option?.dataZoom
          ? {
              selected: option.legend[0].selected.Other !== false,
              start: option.dataZoom[0].start,
              end: option.dataZoom[0].end,
            }
          : null;
      }),
    )
    .toEqual(selected(true, 0, 100));
});

test("currency, ambiguous dollars, malformed math and untrusted math fall back quietly", async ({
  page,
}) => {
  const requests: string[] = [];
  page.on("request", (r) => requests.push(r.url()));
  await mount(page, "Costs $5 and $10. Also $word$ and $ x $.");
  await expect(page.getByTestId("math-preview")).toHaveCount(0);
  expect(requests.filter((url) => /math-engine|\.woff/.test(url))).toEqual([]);
  await update(page, { text: "$\\href{https://evil.test}{x}$" });
  await expect(page.getByTestId("math-preview")).toHaveCount(0);
  await update(page, { text: "$$\n\\frac{a}{b} = c\n$$" });
  await expect(page.getByTestId("math-preview")).toBeVisible();
  await update(page, { text: "$$\n\\frac{a}{b}" });
  await expect(page.getByTestId("math-preview")).toHaveCount(0);
  await update(page, { text: "$$\\rule{999em}{999em}$$" });
  await expect(page.getByTestId("math-preview")).toBeVisible();
  expect(await page.getByTestId("math-preview").innerHTML()).not.toContain(
    "width:999em",
  );
  await update(page, { text: "$\\frac{$" });
  await expect(page.getByTestId("math-preview")).toHaveCount(0);
});
