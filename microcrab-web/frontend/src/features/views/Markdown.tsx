import {
  questionImageComponents,
  type QuestionImageScope,
} from "../questions/question-images";
import { markdownExtensions } from "../markdown-extensions";
import SvgBlock from "../visualizers/SvgBlock";
import { citationDestinations } from "../citations/parser";
import { citationComponents } from "../citations/FileCitation";
import { libraryContentPath } from "../../client/library";
import { type CitationScope } from "../citations/context";
import { parseSecretDestination } from "../../client/vault-cipher-box";
import {
  bareSecretTokens,
  extractNodeText as extractText,
  secretDestinations,
  withSecretComponents,
} from "./secret-markdown";
import { t, activeLocale, subscribeLocale } from "../../i18n";
import {
  isValidElement,
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  createContext,
  useContext,
} from "react";
import ReactMarkdown, { defaultUrlTransform, type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { remarkBoundedMath } from "../visualizers/remark-bounded-math";
import { VisualPreview, visualLanguage } from "../visualizers/VisualPreview";
import { MathNode } from "../visualizers/MathNode";
import { closedFence } from "../visualizers/policy";
import { ChartInteractions } from "../visualizers/chart-interactions";
import { useAppSelector } from "../../state";
import { CodeText, syntaxForLanguage } from "../content-inspection/CodeText";
import { ContentViewer } from "../content-inspection/ContentViewer";
import { ContentDialog, useInContentDialog } from "../ContentDialog";
import { Icon } from "../shared";

function headingAttributes() {
  return (tree: any) => {
    const visit = (node: any) => {
      if (node.type === "heading") {
        const last = node.children?.at(-1);
        const match =
          last?.type === "text" ? /\s+\{([^{}]*)\}\s*$/.exec(last.value) : null;
        if (match) {
          const properties: Record<string, unknown> = {};
          const classes: string[] = [];
          for (const token of match[1].match(
            /(?:[^\s"']+|"[^"]*"|'[^']*')+/g,
          ) ?? []) {
            if (token.startsWith("#")) properties.id = token.slice(1);
            else if (token.startsWith(".")) classes.push(token.slice(1));
          }
          if (classes.length) properties.className = classes;
          node.data = {
            ...node.data,
            hProperties: { ...node.data?.hProperties, ...properties },
          };
          last.value = last.value.slice(0, match.index);
        }
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}
type CodeBlockProps = {
  language?: string;
  children: any;
  visual?: boolean;
  rawSource?: string;
  chartInteractions?: ChartInteractions;
};

function areCodeBlockPropsEqual(prev: CodeBlockProps, next: CodeBlockProps) {
  if (
    prev.language !== next.language ||
    prev.visual !== next.visual ||
    prev.chartInteractions !== next.chartInteractions
  ) {
    return false;
  }
  const prevText = prev.rawSource ?? extractText(prev.children);
  const nextText = next.rawSource ?? extractText(next.children);
  return prevText === nextText;
}

export const CodeBlock = memo(function CodeBlock({
  language = "text",
  children,
  visual = false,
  rawSource,
  chartInteractions,
}: CodeBlockProps) {
  const localInteractions = useRef<ChartInteractions | null>(null);
  if (!localInteractions.current)
    localInteractions.current = new ChartInteractions();
  const interactions = chartInteractions ?? localInteractions.current;
  const [format, setFormat] = useState("preview");
  const [copied, setCopied] = useState(false);
  const [inspecting, setInspecting] = useState(false);
  const inContentDialog = useInContentDialog();
  const [copyFailed, setCopyFailed] = useState(false);
  const source = rawSource ?? extractText(children);
  const text = rawSource ?? source.replace(/\n$/, "");
  const rich = visual && visualLanguage(language);
  const raw = (
    <pre
      className="code-block-pre"
      tabIndex={0}
      role="region"
      aria-label={t("code.label", { language: language || "text" })}
    >
      <CodeText text={source} kind={syntaxForLanguage(language)} />
    </pre>
  );
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1200);
    return () => clearTimeout(timer);
  }, [copied]);

  const handleCopy = async () => {
    if (copied || !text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopyFailed(false);
      setCopied(true);
    } catch {
      setCopyFailed(true);
    }
  };

  return (
    <div className="code-block-card" data-testid="code-block">
      <div className="code-block-header">
        {rich ? (
          <select
            className="visual-format"
            aria-label={t("contentViewer.format")}
            value={format}
            onChange={(event) => setFormat(event.target.value)}
          >
            <option value="preview">{t("visual.preview")}</option>
            <option value="raw">{t("contentViewer.raw")}</option>
          </select>
        ) : (
          <span className="code-block-lang">{language || "text"}</span>
        )}
        <div className="code-block-actions">
          {!inContentDialog && (
            <button
              type="button"
              className="code-block-copy-btn"
              title={t("content.expand")}
              aria-label={t("content.expand")}
              onClick={() => setInspecting(true)}
            >
              <Icon name="expand" size={12} />
            </button>
          )}
          <button
            type="button"
            className="code-block-copy-btn"
            onClick={handleCopy}
            title={t(copied ? "common.copied" : "code.copy")}
          >
            <Icon name={copied ? "check" : "copy"} className="copy-icon" />
            <span aria-live="polite">
              {t(
                copied
                  ? "common.copied"
                  : copyFailed
                    ? "common.copyFailed"
                    : "common.copy",
              )}
            </span>
          </button>
        </div>
      </div>
      {rich && format === "preview" ? (
        <VisualPreview
          language={language}
          source={source}
          fallback={raw}
          interactions={interactions}
        />
      ) : (
        raw
      )}
      {inspecting && !inContentDialog && (
        <ContentDialog
          maximizable
          title={t("code.label", { language })}
          onClose={() => setInspecting(false)}
        >
          {rich ? (
            <CodeBlock
              language={language}
              visual
              rawSource={source}
              chartInteractions={interactions}
            >
              {source}
            </CodeBlock>
          ) : (
            <ContentViewer
              source={text}
              defaultFormat={
                syntaxForLanguage(language) === "raw"
                  ? "raw"
                  : syntaxForLanguage(language)
              }
            />
          )}
        </ContentDialog>
      )}
    </div>
  );
}, areCodeBlockPropsEqual);

export type RichMarkdownContext = { streaming: boolean };
const RichContext = createContext<{
  text: string;
  richAllowed: boolean;
  streaming: boolean;
}>({
  text: "",
  richAllowed: false,
  streaming: false,
});
function mathProperties(options: { source: string }) {
  return (tree: any) => {
    const visit = (node: any) => {
      if (node.type === "math" || node.type === "inlineMath") {
        const raw = options.source.slice(
          node.position.start.offset,
          node.position.end.offset,
        );
        node.data = {
          hName: "span",
          hProperties: {
            "data-math-source": node.value,
            "data-math-raw": raw,
            "data-math-display": node.type === "math" ? "true" : "false",
          },
          hChildren: [{ type: "text", value: raw }],
        };
      } else node.children?.forEach(visit);
    };
    visit(tree);
  };
}
// ReactMarkdown uses renderer functions as element types. Recreating them during
// a parent update would remount unchanged code/details and discard native focus.
const markdownComponents: Components = {
  input: ({ node: _node, ...props }) =>
    props.type === "checkbox" ? (
      <input
        {...props}
        aria-label={t(
          props.checked ? "markdown.taskDone" : "markdown.taskOpen",
        )}
      />
    ) : (
      <input {...props} />
    ),
  table: ({ children }) => (
    <div className="table-container markdown-table-container" tabIndex={0}>
      <table>{children}</table>
    </div>
  ),
  pre: ({ children, node }) => {
    const context = useContext(RichContext);
    const start = node?.position?.start.offset;
    const end = node?.position?.end.offset;
    const fence =
      start != null && end != null ? context.text.slice(start, end) : "";
    const closed = closedFence(fence);
    const opening = /^ {0,3}(?:`{3,}|~{3,})[^\r\n]*(?:\r?\n|$)/.exec(fence);
    const body = opening
      ? fence.slice(
          opening[0].length,
          closed ? fence.lastIndexOf("\n") + 1 : undefined,
        )
      : undefined;
    let lang = "text";
    let codeContent = children;
    if (isValidElement(children)) {
      const childProps = children.props as any;
      if (childProps) {
        if (childProps.className) {
          const match = /(?:^|\s)language-(\S+)/.exec(childProps.className);
          if (match) lang = match[1];
        }
        codeContent = childProps.children ?? children;
      }
    }
    return (
      <CodeBlock
        language={lang}
        visual={context.richAllowed && closed}
        rawSource={visualLanguage(lang) ? body : undefined}
      >
        {codeContent}
      </CodeBlock>
    );
  },
  span: ({ children, ...props }) => {
    const data = props as any;
    if (typeof data["data-inline-svg"] === "string") {
      const source = data["data-inline-svg"];
      return (
        <SvgBlock
          inline
          source={source}
          fallback={<code className="inline-svg-source">{source}</code>}
        />
      );
    }
    return typeof data["data-math-source"] === "string" ? (
      <MathNode
        source={data["data-math-source"]}
        raw={data["data-math-raw"]}
        display={data["data-math-display"] === "true"}
      />
    ) : (
      <span>{children}</span>
    );
  },
};

const markdownWithoutImages: Components = {
  ...markdownComponents,
  img: ({ alt }) => <span>{alt}</span>,
};

// remark-rehype scopes footnote references, but its section heading has a fixed id.
function footnoteHeadingPrefix({ prefix }: { prefix: string }) {
  type Node = { properties?: Record<string, unknown>; children?: Node[] };
  return (tree: Node) => {
    const visit = (node: Node) => {
      const props = node.properties;
      if (props?.id === "footnote-label") props.id = `${prefix}footnote-label`;
      const describedBy = props?.ariaDescribedBy;
      if (Array.isArray(describedBy))
        props!.ariaDescribedBy = describedBy.map((value) =>
          value === "footnote-label" ? `${prefix}footnote-label` : value,
        );
      else if (typeof describedBy === "string")
        props!.ariaDescribedBy = describedBy
          .split(/\s+/)
          .map((value) =>
            value === "footnote-label" ? `${prefix}footnote-label` : value,
          )
          .join(" ");
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

const REF_DESTINATION_PATTERN = /^ref:(ref_[A-Za-z0-9_-]{16,64})$/;

function refDestinations() {
  return (tree: any) => {
    const definitions = new Map<string, string>();
    const collect = (node: any) => {
      if (node.type === "definition") definitions.set(node.identifier, node.url);
      node.children?.forEach(collect);
    };
    collect(tree);
    const visit = (node: any) => {
      if (
        ["link", "image", "linkReference", "imageReference"].includes(node.type)
      ) {
        const href = node.url ?? definitions.get(node.identifier);
        const match =
          typeof href === "string"
            ? REF_DESTINATION_PATTERN.exec(href.trim())
            : null;
        if (match) {
          node.data = {
            ...node.data,
            hProperties: {
              ...node.data?.hProperties,
              "data-ref-id": match[1],
            },
          };
        }
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

function withRefComponents(
  base: Components,
  userId: string | undefined,
  apiBase: string,
  sessionId?: string,
): Components {
  if (!userId) return base;
  const BaseLink = base.a;
  const BaseImg = base.img;
  return {
    ...base,
    a: (props: any) => {
      const refId = props.node?.properties?.["data-ref-id"];
      if (typeof refId === "string") {
        const resolved = libraryContentPath(apiBase, userId, refId, {
          sessionId,
        });
        return (
          <a href={resolved} target="_blank" rel="noopener noreferrer">
            {props.children}
          </a>
        );
      }
      return BaseLink ? <BaseLink {...props} /> : <a {...props} />;
    },
    img: (props: any) => {
      const refId = props.node?.properties?.["data-ref-id"];
      if (typeof refId === "string") {
        const resolved = libraryContentPath(apiBase, userId, refId, {
          sessionId,
        });
        return (
          <img
            src={resolved}
            alt={props.alt ?? refId}
            loading="lazy"
            className="markdown-ref-image"
          />
        );
      }
      return BaseImg ? <BaseImg {...props} /> : <img {...props} />;
    },
  };
}

export const Markdown = memo(function Markdown({
  text,
  allowImages = true,
  rich,
  citation,
  questionImages,
  idPrefix,
}: {
  text: string;
  allowImages?: boolean;
  rich?: RichMarkdownContext;
  citation?: CitationScope;
  questionImages?: QuestionImageScope;
  idPrefix?: string;
}) {
  useSyncExternalStore(subscribeLocale, activeLocale, activeLocale);
  const userId = useAppSelector((state) =>
    state.authSession?.authenticated
      ? state.authSession.principal?.owner
      : undefined,
  );
  const apiBase = useAppSelector((state) => state.apiBase);
  const sessionId = useAppSelector((state) => state.sessionId ?? undefined);
  const richAllowed = !!rich;
  const streaming = !!rich?.streaming;
  const finalizedRich = richAllowed && !streaming;
  const context = useMemo(
    () => ({ text, richAllowed, streaming }),
    [text, richAllowed, streaming],
  );
  const components = useMemo(() => {
    const base =
      questionImages && allowImages
        ? { ...markdownComponents, ...questionImageComponents(questionImages) }
        : citation && allowImages
          ? { ...markdownComponents, ...citationComponents(citation) }
          : allowImages
            ? markdownComponents
            : markdownWithoutImages;
    return withSecretComponents(
      withRefComponents(base, userId, apiBase, sessionId),
    );
  }, [citation, questionImages, allowImages, userId, apiBase, sessionId]);
  const plugins = useMemo(() => {
    const result: any[] = [
      remarkGfm,
      headingAttributes,
      refDestinations,
      secretDestinations,
      [markdownExtensions, { source: text, rich: finalizedRich }],
    ];
    if (finalizedRich)
      result.push(remarkBoundedMath, [mathProperties, { source: text }]);
    result.push(bareSecretTokens);
    if ((citation || questionImages) && allowImages)
      result.push(citationDestinations);
    return result;
  }, [finalizedRich, text, citation, questionImages, allowImages]);
  return (
    <RichContext.Provider value={context}>
      <div className="markdown-body markdown-content">
        <ReactMarkdown
          remarkPlugins={plugins}
          skipHtml
          urlTransform={(url) =>
            REF_DESTINATION_PATTERN.test(url.trim()) ||
            parseSecretDestination(url) !== null
              ? url.trim()
              : defaultUrlTransform(url)
          }
          components={components}
          {...(idPrefix === undefined
            ? {}
            : {
                remarkRehypeOptions: { clobberPrefix: idPrefix },
                rehypePlugins: [[footnoteHeadingPrefix, { prefix: idPrefix }]],
              })}
        >
          {text}
        </ReactMarkdown>
      </div>
    </RichContext.Provider>
  );
});