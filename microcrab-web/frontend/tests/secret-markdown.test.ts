import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  bareSecretTokens,
  secretDestinations,
} from "../src/features/views/secret-markdown-ast";

type TestNode = {
  type?: string;
  value?: string;
  url?: string;
  identifier?: string;
  data?: { hName?: string; hProperties?: Record<string, unknown> };
  children?: TestNode[];
};

function runPlugins(tree: TestNode): TestNode {
  secretDestinations()(tree);
  bareSecretTokens()(tree);
  return tree;
}

describe("secret-markdown AST transforms", () => {
  it("marks [label](secret:token) and reference links without double-wrapping children", () => {
    const token = "mc_vault_sec_0123abcd";
    const tree = runPlugins({
      type: "root",
      children: [
        {
          type: "paragraph",
          children: [
            {
              type: "link",
              url: `secret:${token}`,
              children: [{ type: "text", value: token }],
            },
            { type: "text", value: " and " },
            {
              type: "linkReference",
              identifier: "s1",
              children: [{ type: "text", value: "SECRET_TXT" }],
            },
          ],
        },
        {
          type: "definition",
          identifier: "s1",
          url: `secret:${token}`,
        },
      ],
    });
    const para = tree.children?.[0];
    const inlineLink = para?.children?.[0];
    const refLink = para?.children?.[2];
    const definition = tree.children?.[1];
    assert.equal(inlineLink?.data?.hProperties?.["data-secret-ref"], token);
    assert.equal(inlineLink?.children?.[0]?.type, "text");
    assert.equal(inlineLink?.children?.[0]?.value, token);
    assert.equal(refLink?.data?.hProperties?.["data-secret-ref"], token);
    assert.equal(definition?.data?.hProperties, undefined);
  });

  it("splits bare secret tokens in ordinary prose, lists, and table cells", () => {
    const token = "mc_vault_sec_0123abcd";
    const placeholder = "{{secret:API_KEY}}";
    const tree = runPlugins({
      type: "root",
      children: [
        {
          type: "paragraph",
          children: [{ type: "text", value: `Use ${token} here.` }],
        },
        {
          type: "list",
          children: [
            {
              type: "listItem",
              children: [
                {
                  type: "paragraph",
                  children: [{ type: "text", value: `Ref ${placeholder}` }],
                },
              ],
            },
          ],
        },
        {
          type: "table",
          children: [
            {
              type: "tableRow",
              children: [
                {
                  type: "tableCell",
                  children: [{ type: "text", value: token }],
                },
              ],
            },
          ],
        },
      ],
    });

    const paraChildren = tree.children?.[0]?.children ?? [];
    assert.deepEqual(
      paraChildren.map((n) => n.type),
      ["text", "secretToken", "text"],
    );
    assert.equal(paraChildren[1]?.data?.hProperties?.["data-secret-token"], token);

    const listChildren = tree.children?.[1]?.children?.[0]?.children?.[0]?.children ?? [];
    assert.deepEqual(
      listChildren.map((n) => n.type),
      ["text", "secretToken"],
    );
    assert.equal(listChildren[1]?.data?.hProperties?.["data-secret-token"], placeholder);

    const cellChildren = tree.children?.[2]?.children?.[0]?.children?.[0]?.children ?? [];
    assert.equal(cellChildren[0]?.type, "secretToken");
    assert.equal(cellChildren[0]?.data?.hProperties?.["data-secret-token"], token);
  });

  it("keeps inline code, fenced code blocks, and regular links untouched", () => {
    const token = "mc_vault_sec_0123abcd";
    const tree = runPlugins({
      type: "root",
      children: [
        {
          type: "paragraph",
          children: [
            { type: "inlineCode", value: `[SECRET_TXT](secret:${token})` },
            { type: "text", value: " " },
            {
              type: "link",
              url: "https://example.com",
              children: [{ type: "text", value: token }],
            },
          ],
        },
        {
          type: "code",
          value: `echo ${token} && echo {{secret:API_KEY}}`,
        },
      ],
    });

    const inlineCode = tree.children?.[0]?.children?.[0];
    const regularLink = tree.children?.[0]?.children?.[2];
    const codeBlock = tree.children?.[1];
    assert.equal(inlineCode?.data?.hProperties, undefined);
    assert.equal(regularLink?.data?.hProperties, undefined);
    assert.equal(regularLink?.children?.[0]?.type, "text");
    assert.equal(regularLink?.children?.[0]?.value, token);
    assert.equal(codeBlock?.data?.hProperties, undefined);
  });
});
