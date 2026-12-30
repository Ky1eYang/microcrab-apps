import remarkMath from "remark-math";
import type { Processor } from "unified";
import { isAdmittedSingleDollarMath } from "./policy";

type MathSpanRange = { start: unknown; end: unknown };
type MathToken = MathSpanRange & { type: string };
type MathEvent = ["enter" | "exit", MathToken, unknown];
type MathTokenizeContext = {
  events: MathEvent[];
  sliceSerialize: (token: MathSpanRange) => string;
};
type MathState = (code: number | null) => MathState | undefined;
type MathConstruct = {
  name?: string;
  previous?: unknown;
  resolve?: unknown;
  tokenize: (
    this: MathTokenizeContext,
    effects: unknown,
    ok: MathState,
    nok: MathState,
  ) => MathState;
};
type MicromarkMathExtension = {
  text?: Record<string, MathConstruct | MathConstruct[] | undefined>;
};

/**
 * Wraps `remark-math` so single-dollar `$...$` spans that fail currency/prose
 * disambiguation backtrack (`nok`) during Micromark tokenization instead of
 * swallowing CommonMark emphasis, code, links, or `secret:` tokens.
 */
export function remarkBoundedMath(this: Processor): void {
  (remarkMath as unknown as (this: Processor) => void).call(this);
  const data = this.data() as {
    micromarkExtensions?: MicromarkMathExtension[];
  };
  const ext = data.micromarkExtensions?.at(-1);
  const base = ext?.text?.[36];
  if (!ext?.text || !base) return;
  const construct = Array.isArray(base) ? base[0] : base;
  if (!construct) return;
  const bounded: MathConstruct = {
    ...construct,
    tokenize(effects, ok, nok) {
      const startIndex = this.events.length;
      return construct.tokenize.call(
        this,
        effects,
        (code) => {
          let openSeq: MathToken | undefined;
          let closeSeq: MathToken | undefined;
          for (let i = startIndex; i < this.events.length; i++) {
            const [kind, tok] = this.events[i];
            if (kind === "exit" && tok.type === "mathTextSequence") {
              if (!openSeq) openSeq = tok;
              else closeSeq = tok;
            }
          }
          if (
            openSeq &&
            closeSeq &&
            this.sliceSerialize(openSeq).length === 1
          ) {
            const interior = this.sliceSerialize({
              start: openSeq.end,
              end: closeSeq.start,
            });
            if (!isAdmittedSingleDollarMath(interior, code)) {
              return nok(code);
            }
          }
          return ok(code);
        },
        nok,
      );
    },
  };
  ext.text[36] = Array.isArray(base) ? [bounded, ...base.slice(1)] : bounded;
}
