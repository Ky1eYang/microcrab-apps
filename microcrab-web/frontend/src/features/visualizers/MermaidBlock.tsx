import { useEffect, useId, useRef, useState } from "react";
import { t } from "../../i18n";
import { LIMITS, safeMermaid } from "./policy";
import { useVisualTheme } from "./theme";
let queue: Promise<unknown> = Promise.resolve();
let serial = 0;
/** Serialized initialization/parse/render: Mermaid owns module-global configuration. */
export default function MermaidBlock({
  source,
  fallback,
}: {
  source: string;
  fallback: React.ReactNode;
}) {
  const theme = useVisualTheme();
  const id = useId().replace(/[^a-zA-Z0-9]/g, "");
  const [result, setResult] = useState<{
    source: string;
    theme: string;
    svg?: SVGSVGElement;
    failed?: boolean;
  } | null>(null);
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let stale = false;
    if (!safeMermaid(source)) return;
    const renderId = `visual-${id}-${++serial}`;
    queue = queue
      .catch(() => {})
      .then(async () => {
        if (stale) return;
        let temporary: HTMLDivElement | undefined;
        try {
          const mermaid = (await import("mermaid")).default;
          if (stale) return;
          mermaid.initialize({
            startOnLoad: false,
            securityLevel: "strict",
            suppressErrorRendering: true,
            theme: theme === "dark" ? "dark" : "neutral",
            fontFamily: "system-ui",
            htmlLabels: false,
            maxTextSize: LIMITS.mermaidBytes,
            maxEdges: 240,
            flowchart: { htmlLabels: false },
            secure: [
              "securityLevel",
              "startOnLoad",
              "maxTextSize",
              "maxEdges",
              "htmlLabels",
              "dompurifyConfig",
              "dompurify",
              "themeCSS",
              "suppressErrorRendering",
              "theme",
              "fontFamily",
              "secure",
            ],
          });
          if (
            !(await mermaid.parse(source, { suppressErrors: true })) ||
            stale
          ) {
            if (!stale) setResult({ source, theme, failed: true });
            return;
          }
          temporary = document.createElement("div");
          temporary.className = "visual-mermaid-temporary";
          document.body.append(temporary);
          const { svg } = await mermaid.render(renderId, source, temporary);
          if (svg.length > 1024 * 1024) {
            if (!stale) setResult({ source, theme, failed: true });
            return;
          }
          const graphic = readGraphic(svg);
          if (!stale)
            setResult(
              graphic
                ? { source, theme, svg: graphic }
                : { source, theme, failed: true },
            );
        } catch {
          if (!stale) setResult({ source, theme, failed: true });
        } finally {
          temporary?.remove();
          document.getElementById(`d${renderId}`)?.remove();
        }
      });
    return () => {
      stale = true;
    };
  }, [source, theme, id]);
  const current =
    result?.source === source && result.theme === theme ? result : null;
  useEffect(() => {
    if (current?.svg) host.current?.replaceChildren(current.svg);
  }, [current]);
  if (current?.svg) {
    return (
      <div
        ref={host}
        className="visual-mermaid"
        data-testid="mermaid-preview"
      />
    );
  }
  return (
    <>
      {current?.failed && (
        <div
          className="visual-fallback-notice"
          role="status"
          data-testid="mermaid-fallback-notice"
        >
          {t("visual.mermaid.renderFallback")}
        </div>
      )}
      {fallback}
    </>
  );
}

// Strict Mermaid already applies DOMPurify. Parse its HTML serialization once
// in an inert template (including xlink and journey XHTML), then adopt nodes
// directly. Never reparse the checked tree or call diagram bindFunctions.
function readGraphic(markup: string): SVGSVGElement | null {
  const template = document.createElement("template");
  template.innerHTML = markup;
  const root = template.content.firstElementChild;
  if (
    !(root instanceof SVGSVGElement) ||
    template.content.childElementCount !== 1
  )
    return null;
  if (
    root.querySelector(
      "script,iframe,object,embed,animate,animateMotion,animateTransform,set,form,base,meta,link,template",
    )
  )
    return null;
  for (const el of [root, ...root.querySelectorAll("*")]) {
    if (
      el.namespaceURI === "http://www.w3.org/1999/xhtml" &&
      !/^(div|span|p|br|b|i|strong|em|small|sub|sup|code|img|a|label|ul|ol|li|s|u|pre)$/.test(
        el.localName,
      )
    )
      return null;
    for (const attr of [...el.attributes]) {
      if (/^on/i.test(attr.localName)) return null;
      if (!/^(href|src|srcset|action|formaction|srcdoc)$/i.test(attr.localName))
        continue;
      if (attr.value.startsWith("#") && attr.localName === "href") continue;
      const image = el.localName === "image" || el.localName === "img";
      if (
        (!image && el.localName !== "a") ||
        !/^(href|src)$/.test(attr.localName)
      )
        return null;
      const url = URL.parse(attr.value, document.baseURI);
      if (
        !url ||
        (!/^(https?:|ftp:)$/.test(url.protocol) &&
          !(image && /^data:image\//i.test(attr.value)) &&
          !(el.localName === "a" && /^(mailto:|tel:)$/.test(url.protocol)))
      )
        el.removeAttributeNode(attr);
    }
    if (el.localName === "a") el.setAttribute("rel", "noopener noreferrer");
  }
  return root;
}
