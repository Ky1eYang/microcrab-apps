import ReactMarkdown, { defaultUrlTransform } from "react-markdown";
import remarkGfm from "remark-gfm";
import { parseSecretDestination } from "../../client/vault-cipher-box";
import {
  bareSecretTokens,
  secretDestinations,
  withSecretComponents,
} from "../views/secret-markdown";
import { CodeText, syntaxForLanguage } from "./CodeText";

/** Inspection never loads images or interprets raw HTML. */
export default function MarkdownPreview({ text }: { text: string }) {
  return (
    <div className="markdown-body markdown-content content-markdown">
      <ReactMarkdown
        remarkPlugins={[remarkGfm, secretDestinations, bareSecretTokens]}
        skipHtml
        urlTransform={(url) =>
          parseSecretDestination(url) !== null ? url.trim() : defaultUrlTransform(url)
        }
        components={withSecretComponents({
          img: ({ alt }) => <span>{alt}</span>,
          code: ({ className, children }) => {
            const language = /(?:^|\s)language-([^\s]+)/.exec(
              className ?? "",
            )?.[1];
            return language ? (
              <CodeText
                text={String(children)}
                kind={syntaxForLanguage(language)}
              />
            ) : (
              <code>{children}</code>
            );
          },
        })}
      >
        {text}
      </ReactMarkdown>
    </div>
  );
}
