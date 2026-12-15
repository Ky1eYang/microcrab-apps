import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const frontendDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const srcDir = path.join(frontendDir, "src");
const baselinePath = path.join(frontendDir, "scripts", "arch-baseline.json");
const updateBaseline = process.argv.includes("--update-baseline");

function walk(dir, extFilter) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walk(full, extFilter));
    } else if (!extFilter || extFilter(full)) {
      results.push(full);
    }
  }
  return results.sort();
}

function flattenKeys(obj, prefix = "") {
  const keys = [];
  for (const [k, v] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${k}` : k;
    if (v && typeof v === "object" && !Array.isArray(v)) {
      keys.push(...flattenKeys(v, next));
    } else {
      keys.push(next);
    }
  }
  return keys;
}

const failures = [];

// 1. i18n key parity (en.json vs zh-CN.json)
const enJson = JSON.parse(fs.readFileSync(path.join(srcDir, "i18n/locales/en.json"), "utf8"));
const zhJson = JSON.parse(fs.readFileSync(path.join(srcDir, "i18n/locales/zh-CN.json"), "utf8"));
const enKeys = new Set(flattenKeys(enJson));
const zhKeys = new Set(flattenKeys(zhJson));
const missingInZh = [...enKeys].filter((k) => !zhKeys.has(k));
const missingInEn = [...zhKeys].filter((k) => !enKeys.has(k));
if (missingInZh.length > 0 || missingInEn.length > 0) {
  failures.push(
    `i18n key parity failed: missingInZh=${missingInZh.length} (${missingInZh.slice(0, 5).join(", ")}), missingInEn=${missingInEn.length} (${missingInEn.slice(0, 5).join(", ")})`,
  );
}

// 2. tokens.css must precede all other CSS imports in src/main.tsx
const mainTsx = fs.readFileSync(path.join(srcDir, "main.tsx"), "utf8");
const cssImports = [...mainTsx.matchAll(/import\s+["']([^"']+\.css)["']\s*;/g)].map((m) => m[1]);
if (cssImports.length === 0 || cssImports[0] !== "./styles/tokens.css") {
  failures.push(
    `src/main.tsx must import "./styles/tokens.css" before any other CSS (found first: ${cssImports[0] ?? "none"})`,
  );
}

// 3. Scan TS/TSX sources
const tsFiles = walk(srcDir, (f) => f.endsWith(".ts") || f.endsWith(".tsx"));
let eslintDisableCount = 0;
let anyIndexSignatures = 0;
let rawFetchOutsideClient = 0;
let hardcodedCjkLines = 0;

for (const file of tsFiles) {
  const rel = path.relative(srcDir, file).replace(/\\/g, "/");
  const lines = fs.readFileSync(file, "utf8").split(/\r?\n/);
  const inI18n = rel.startsWith("i18n/");
  const inClient = rel.startsWith("client/");

  for (const line of lines) {
    if (line.includes("eslint-disable")) {
      eslintDisableCount++;
    }
    if (/\[[^\]]+:\s*string\s*\]\s*:\s*any\b/.test(line)) {
      anyIndexSignatures++;
    }
    if (!inClient && /\bfetch\s*\(/.test(line)) {
      rawFetchOutsideClient++;
    }
    if (!inI18n && /[\u4e00-\u9fff]/.test(line)) {
      const trimmed = line.trim();
      if (!trimmed.startsWith("//") && !trimmed.startsWith("/*") && !trimmed.startsWith("*")) {
        hardcodedCjkLines++;
      }
    }
  }
}

if (eslintDisableCount > 0) {
  failures.push(`Found ${eslintDisableCount} eslint-disable comment(s) in src/ (must be 0)`);
}

// 4. Dashboard undefined utility classes (classes in features/dashboard/ missing from CSS)
const cssFiles = walk(srcDir, (f) => f.endsWith(".css"));
const definedCssClasses = new Set();
for (const file of cssFiles) {
  const css = fs.readFileSync(file, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  for (const m of css.matchAll(/\.((?:\\[!"#$%&'()*+,./:;<=>?@[\\\]^`{|}~]|[\w-])+)/g)) {
    definedCssClasses.add(m[1].replace(/\\(.)/g, "$1"));
  }
}

const dashDir = path.join(srcDir, "features/dashboard");
const dashFiles = fs.existsSync(dashDir) ? walk(dashDir, (f) => f.endsWith(".ts") || f.endsWith(".tsx")) : [];
const undefinedDashClasses = new Set();
for (const file of dashFiles) {
  const text = fs.readFileSync(file, "utf8");
  for (const m of text.matchAll(/\bclassName\s*=\s*"([^"]+)"/g)) {
    for (const token of m[1].trim().split(/\s+/)) {
      if (token && !definedCssClasses.has(token)) {
        undefinedDashClasses.add(token);
      }
    }
  }
}

const metrics = {
  anyIndexSignatures,
  rawFetchOutsideClient,
  hardcodedCjkLines,
  undefinedDashboardClasses: undefinedDashClasses.size,
};

if (updateBaseline) {
  fs.writeFileSync(baselinePath, `${JSON.stringify(metrics, null, 2)}\n`, "utf8");
  console.log("Updated arch-baseline.json:", metrics);
} else {
  if (!fs.existsSync(baselinePath)) {
    failures.push("Missing scripts/arch-baseline.json (run with --update-baseline)");
  } else {
    const baseline = JSON.parse(fs.readFileSync(baselinePath, "utf8"));
    for (const [key, value] of Object.entries(metrics)) {
      const limit = baseline[key];
      if (typeof limit !== "number") {
        failures.push(`Missing ratchet baseline key: ${key}`);
      } else if (value > limit) {
        failures.push(`Ratchet regression for ${key}: current ${value} > baseline ${limit}`);
      }
    }
  }
}

// 5. Enforce zero value import cycles in src/ (prevents Rollup bundle TDZ crashes)
const sourceFiles = walk(
  srcDir,
  (f) => (f.endsWith(".ts") || f.endsWith(".tsx")) && !f.endsWith(".d.ts"),
).map((f) => f.replaceAll("\\", "/"));
const sourceFileSet = new Set(sourceFiles);
const resolveRelativeImport = (fromFile, spec) => {
  if (!spec.startsWith(".")) return null;
  const base = path.resolve(path.dirname(fromFile), spec).replaceAll("\\", "/");
  for (const cand of [
    base,
    `${base}.ts`,
    `${base}.tsx`,
    `${base}/index.ts`,
    `${base}/index.tsx`,
  ]) {
    if (sourceFileSet.has(cand)) return cand;
  }
  return null;
};
const valueGraph = new Map();
const valueImportRe =
  /^\s*(?:import|export)\s+(?!type\s)[^;]*?\bfrom\s+["']([^"']+)["']/gm;
for (const file of sourceFiles) {
  const text = fs.readFileSync(file, "utf8");
  const deps = [];
  let match;
  valueImportRe.lastIndex = 0;
  while ((match = valueImportRe.exec(text)) !== null) {
    const resolved = resolveRelativeImport(file, match[1]);
    if (resolved) deps.push(resolved);
  }
  valueGraph.set(file, deps);
}
const cycleVisited = new Set();
const cycleStack = [];
const cycleInStack = new Set();
const valueCycles = [];
const detectValueCycles = (node) => {
  cycleVisited.add(node);
  cycleInStack.add(node);
  cycleStack.push(node);
  for (const dep of valueGraph.get(node) ?? []) {
    if (cycleInStack.has(dep)) {
      const start = cycleStack.indexOf(dep);
      valueCycles.push(
        cycleStack
          .slice(start)
          .concat(dep)
          .map((p) => path.relative(srcDir, p).replace(/\\/g, "/")),
      );
    } else if (!cycleVisited.has(dep)) {
      detectValueCycles(dep);
    }
  }
  cycleStack.pop();
  cycleInStack.delete(node);
};
for (const file of valueGraph.keys()) {
  if (!cycleVisited.has(file)) detectValueCycles(file);
}
if (valueCycles.length > 0) {
  failures.push(
    `Found ${valueCycles.length} circular value import(s) in src/: ${valueCycles.slice(0, 5).map((c) => c.join(" -> ")).join("; ")}`,
  );
}

if (failures.length > 0) {
  console.error("Frontend architecture check FAILED:");
  for (const failure of failures) {
    console.error(` - ${failure}`);
  }
  process.exit(1);
}

console.log(
  `Frontend architecture check PASSED (i18n=${enKeys.size} keys, tokensFirst=true, eslintDisable=0, valueCycles=${valueCycles.length}, metrics=${JSON.stringify(metrics)})`,
);
