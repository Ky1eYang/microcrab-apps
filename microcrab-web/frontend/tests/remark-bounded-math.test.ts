import assert from "node:assert/strict";
import { describe, it } from "node:test";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";
import {
  bareSecretTokens,
  secretDestinations,
} from "../src/features/views/secret-markdown-ast";
import { isAdmittedSingleDollarMath } from "../src/features/visualizers/policy";
import { remarkBoundedMath } from "../src/features/visualizers/remark-bounded-math";

type MdastNode = {
  type: string;
  value?: string;
  url?: string;
  data?: { hName?: string; hProperties?: Record<string, unknown> };
  children?: MdastNode[];
};

const parser = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkBoundedMath);

function parseTree(source: string): MdastNode {
  const tree = parser.parse(source) as unknown as MdastNode;
  secretDestinations()(tree);
  bareSecretTokens()(tree);
  return tree;
}

function collectNodes(root: MdastNode, type: string): MdastNode[] {
  const out: MdastNode[] = [];
  const visit = (node: MdastNode) => {
    if (node.type === type) out.push(node);
    node.children?.forEach(visit);
  };
  visit(root);
  return out;
}

function textOf(node: MdastNode): string {
  if (typeof node.value === "string") return node.value;
  return (node.children ?? []).map(textOf).join("");
}

describe("remarkBoundedMath single-dollar disambiguation", () => {
  it("preserves bold currency amounts from the screenshot without swallowing **", () => {
    const cases: Array<{ source: string; strongs: string[] }> = [
      {
        source:
          "- BTC closed the Dec 29 UTC day around **$48,042**, down about **2.1%**, after a range of roughly **$47,697–$49,200**. By late Dec 29 it was near **$47,915–$47,966**.",
        strongs: ["$48,042", "2.1%", "$47,697–$49,200", "$47,915–$47,966"],
      },
      {
        source:
          "- One data desk counted **1,083** large transfers, with exchange deposits about **$1.2B** versus withdrawals about **$1.0B**.",
        strongs: ["1,083", "$1.2B", "$1.0B"],
      },
      {
        source:
          "- One report said US spot Bitcoin ETFs took in about **$449 million** over three sessions and **$147.8 million** on Dec 28;",
        strongs: ["$449 million", "$147.8 million"],
      },
    ];

    for (const { source, strongs } of cases) {
      const tree = parseTree(source);
      assert.deepEqual(
        collectNodes(tree, "strong").map(textOf),
        strongs,
      );
      assert.equal(collectNodes(tree, "inlineMath").length, 0);
      assert.equal(
        collectNodes(tree, "text").some((n) => (n.value ?? "").includes("**")),
        false,
      );
    }
  });

  it("handles backslashes, escaped asterisks, inline code, and secret links next to currency", () => {
    const backslashTree = parseTree(
      "Price is **$48,042** (with C:\\temp) and formula is $E=mc^2$.",
    );
    assert.deepEqual(
      collectNodes(backslashTree, "strong").map(textOf),
      ["$48,042"],
    );
    assert.deepEqual(
      collectNodes(backslashTree, "inlineMath").map((n) => n.value),
      ["E=mc^2"],
    );

    const escapedTree = parseTree(
      "Price is **$48,042** (escaped \\* note) and bold math **$\\alpha$**.",
    );
    assert.deepEqual(
      collectNodes(escapedTree, "strong").map(textOf),
      ["$48,042", "\\alpha"],
    );
    assert.deepEqual(
      collectNodes(escapedTree, "inlineMath").map((n) => n.value),
      ["\\alpha"],
    );

    const codeTree = parseTree(
      "Costs $50 and inline code `$100` and formula $E=mc^2$.",
    );
    assert.deepEqual(
      collectNodes(codeTree, "inlineCode").map((n) => n.value),
      ["$100"],
    );
    assert.deepEqual(
      collectNodes(codeTree, "inlineMath").map((n) => n.value),
      ["E=mc^2"],
    );

    const secretTree = parseTree(
      "Secrets: **$48,042** and [KEY](secret:mc_vault_sec_0123abcd) and **$49,000**.",
    );
    assert.deepEqual(
      collectNodes(secretTree, "strong").map(textOf),
      ["$48,042", "$49,000"],
    );
    assert.equal(
      collectNodes(secretTree, "link")[0]?.data?.hProperties?.[
        "data-secret-ref"
      ],
      "mc_vault_sec_0123abcd",
    );
    assert.equal(collectNodes(secretTree, "inlineMath").length, 0);
  });

  it("admits valid single-dollar and display math expressions", () => {
    const tree = parseTree(
      "Valid: $E=mc^2$, $x_1 + x_2$, $\\frac{a}{b}$, $ \\alpha + 1 $, $2\\pi$, $100\\%$, $$1 + 2 = 3$$.",
    );
    assert.deepEqual(
      collectNodes(tree, "inlineMath").map((n) => n.value),
      ["E=mc^2", "x_1 + x_2", "\\frac{a}{b}", "\\alpha + 1", "2\\pi", "100\\%", "1 + 2 = 3"],
    );

    const blockTree = parseTree("$$\n\\frac{a}{b} = c\n$$");
    assert.deepEqual(
      collectNodes(blockTree, "math").map((n) => n.value),
      ["\\frac{a}{b} = c"],
    );

    assert.equal(isAdmittedSingleDollarMath("48,042**, down **2.1%"), false);
    assert.equal(isAdmittedSingleDollarMath("x + y", 48), false);
    assert.equal(isAdmittedSingleDollarMath(" \\alpha + 1 "), true);
    assert.equal(isAdmittedSingleDollarMath(" \\alpha + 1"), false);
  });

  it("keeps markdown-interleaved reference linking intact alongside currency", () => {
    const tree = parseTree(
      "BTC was **$48,042**; see [doc][ref1] near **$49,000**.\n\n[ref1]: https://example.test",
    );
    assert.deepEqual(
      collectNodes(tree, "strong").map(textOf),
      ["$48,042", "$49,000"],
    );
    assert.equal(collectNodes(tree, "linkReference").length, 1);
    assert.equal(collectNodes(tree, "definition").length, 1);
    assert.equal(collectNodes(tree, "inlineMath").length, 0);
  });
});
