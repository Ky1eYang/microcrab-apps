import { expect, test } from "@playwright/test";
import {
  allocateTokens,
  buildGroups,
  formatPercent,
  formatTokensCompact,
  groupBytes,
  occupancyLevel,
  promptMeasurement,
} from "../src/client/context-usage";

test("largest remainder allocation sums exactly to the used tokens", () => {
  const bytes = [42_100, 55_700, 72_900, 38_900, 1_400];
  const alloc = allocateTokens(86_400, bytes)!;
  expect(alloc.reduce((a, b) => a + b, 0)).toBe(86_400);
  expect(alloc).toEqual([17_239, 22_808, 29_851, 15_929, 573]);
  for (const total of [0, 1, 7, 999, 12_345, 1_000_003]) {
    for (const b of [
      [1, 1, 1],
      [5, 0, 3, 0, 1],
      [100, 200, 300, 400, 7],
      [1, 999_999, 3],
    ]) {
      const out = allocateTokens(total, b)!;
      expect(out.reduce((a, c) => a + c, 0)).toBe(total);
      expect(out.every((v) => Number.isInteger(v) && v >= 0)).toBe(true);
      out.forEach((v, i) => {
        if (b[i] === 0) expect(v).toBe(0);
      });
    }
  }
});

test("largest remainder ties prefer larger bytes, then fixed order", () => {
  // Equal remainders and equal bytes: earlier group wins.
  expect(allocateTokens(1, [1, 1])).toEqual([1, 0]);
  // Equal remainders: larger bytes wins.
  expect(allocateTokens(3, [1, 3])).toEqual([1, 2]);
});

test("B_sum === 0 returns null and buildGroups yields no breakdown", () => {
  expect(allocateTokens(100, [0, 0, 0, 0, 0])).toBeNull();
  expect(allocateTokens(100, [])).toBeNull();
  expect(buildGroups({}, 100, 1000)).toBeNull();
  expect(buildGroups(undefined, 100, 1000)).toBeNull();
  expect(
    buildGroups(
      { system: Number.NaN, tools: -1 } as never,
      100,
      1000,
    ),
  ).toBeNull();
});

test("groups merge categories, hide zero-token groups and keep the sum", () => {
  const groups = buildGroups(
    {
      system: 42_100,
      tools: 55_700,
      user: 30_000,
      assistant: 42_900,
      tool_result: 20_000,
      state: 18_900,
      framing: 1_400,
    },
    86_400,
    200_000,
  )!;
  expect(groups.map((g) => g.key)).toEqual([
    "system",
    "tools",
    "conversation",
    "toolResults",
    "framing",
  ]);
  expect(groups.reduce((a, g) => a + g.tokens, 0)).toBe(86_400);
  expect(groups[0].windowShare).toBeCloseTo(17_239 / 200_000, 10);
  const noFraming = buildGroups(
    { system: 100, tools: 100, framing: 0 },
    50,
    null,
  )!;
  expect(noFraming.map((g) => g.key)).toEqual(["system", "tools"]);
  expect(noFraming[0].windowShare).toBeNull();
  expect(groupBytes({ user: 2, assistant: 3 })[2].bytes).toBe(5);
});

test("compact token format boundaries", () => {
  const cases: [number, string][] = [
    [0, "0"],
    [573, "573"],
    [999, "999"],
    [1_000, "1k"],
    [1_200, "1.2k"],
    [12_400, "12.4k"],
    [86_400, "86.4k"],
    [99_949, "99.9k"],
    [99_950, "100k"],
    [128_000, "128k"],
    [999_499, "999k"],
    [999_500, "1M"],
    [1_200_000, "1.2M"],
    [200_000_000, "200M"],
    [1_000_000_000, "1B"],
  ];
  for (const [n, expected] of cases)
    expect(formatTokensCompact(n), String(n)).toBe(expected);
});

test("percentage format", () => {
  expect(formatPercent(0)).toBe("0.0%");
  expect(formatPercent(0.0005)).toBe("<0.1%");
  expect(formatPercent(0.432)).toBe("43.2%");
  expect(formatPercent(1.04)).toBe("104.0%");
});

test("water-level thresholds", () => {
  expect(occupancyLevel(null)).toBeNull();
  expect(occupancyLevel(0.699)).toBe("normal");
  expect(occupancyLevel(0.7)).toBe("warn");
  expect(occupancyLevel(0.849)).toBe("warn");
  expect(occupancyLevel(0.85)).toBe("critical");
  expect(occupancyLevel(1)).toBe("critical");
  expect(occupancyLevel(1.001)).toBe("over");
});

test("measurement availability matches the collapsed pill rule", () => {
  expect(
    promptMeasurement({ input_tokens: 10, freshness: "current" }).used,
  ).toBe(10);
  const last = promptMeasurement({
    input_tokens: 10,
    freshness: "stale",
    freshness_reason: "context_changed_since_request",
  });
  expect(last.used).toBe(10);
  expect(last.isStale).toBe(true);
  for (const reason of [
    "model_selection_changed",
    "epoch_changed",
    "pending_epoch",
    "request_provenance_unavailable",
  ])
    expect(
      promptMeasurement({
        input_tokens: 10,
        freshness: "stale",
        freshness_reason: reason,
      }).used,
    ).toBeNull();
  expect(
    promptMeasurement({ input_tokens: 10, freshness: "unknown" }).used,
  ).toBeNull();
  expect(promptMeasurement(null).used).toBeNull();
  expect(
    promptMeasurement({ input_tokens: null, freshness: "current" }).used,
  ).toBeNull();
});
