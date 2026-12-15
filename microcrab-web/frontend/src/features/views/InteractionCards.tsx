import { Fragment, useEffect, useState } from "react";
import { t } from "../../i18n";
import { SecretCard } from "../questions/SecretCard";
import type { PendingQuestion, PermissionRequestView } from "../../client/types";
import { PermissionReviewPanel } from "./PermissionReviewPanel";
import { useAppDispatch } from "../../state";
import { useQuestionImageScope } from "../questions/question-images";
import { Markdown } from "./Markdown";
export function PermissionCard({
  value,
}: {
  value: { requests: PermissionRequestView[] };
}) {
  return <PermissionReviewPanel requests={value.requests ?? []} proposals={[]} />;
}
export function QuestionCard({ value }: { value: PendingQuestion }) {
  return value.secret ? (
    <SecretCard value={value} />
  ) : (
    <QuestionAnswers value={value} />
  );
}
function QuestionAnswers({ value }: { value: PendingQuestion }) {
  const dispatch = useAppDispatch();
  const questionImages = useQuestionImageScope(value);
  const questions = value.questions;
  const requestId = value.id;
  const [selected, setSelected] = useState<string[][]>(() =>
    questions.map(() => []),
  );
  const [custom, setCustom] = useState<string[]>(() => questions.map(() => ""));
  const [submitting, setSubmitting] = useState(false);
  const [budgetReached, setBudgetReached] = useState(
    value.deadline > 0 && value.deadline <= Date.now(),
  );
  useEffect(() => {
    setBudgetReached(value.deadline > 0 && value.deadline <= Date.now());
    if (!value.deadline) return;
    const timer = setTimeout(
      () => setBudgetReached(true),
      Math.max(0, value.deadline - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [value.deadline]);
  const disabled = value.disabled || submitting;
  return (
    <article className="flow-card">
      <h3>{t("question.title")}</h3>
      {value.observer && (
        <p className="inline-notice" role="status">
          {t("question.observer")}
        </p>
      )}
      {value.awaitingConfirmation && (
        <p className="inline-notice" role="status">
          {t("question.awaiting")}
        </p>
      )}
      {value.blockingMode === "deferred" ? (
        <p role="status">{t("question.deferred")}</p>
      ) : value.paused ? (
        <p role="status">{t("question.paused")}</p>
      ) : (
        <p role="status">
          {t(budgetReached ? "question.budgetReached" : "question.waiting")}
        </p>
      )}
      {questions.map((q, index) => (
        <Fragment key={q.id}>
          {q.header && <h4>{q.header}</h4>}
          <div className="question-body">
            <Markdown
              text={q.question}
              allowImages={!!questionImages}
              questionImages={questionImages}
              rich={{ streaming: false }}
            />
          </div>
          <div className="choice-list">
            {(q.options ?? []).map((o) => (
              <button
                key={o.id}
                type="button"
                disabled={disabled}
                aria-pressed={(selected[index] ?? []).includes(o.id)}
                data-selected={(selected[index] ?? []).includes(o.id)}
                onClick={() => {
                  if (!q.multiple)
                    setCustom((previous) =>
                      previous.map((v, i) => (i === index ? "" : v)),
                    );
                  setSelected((previous) =>
                    previous.map((bucket, i) =>
                      i !== index
                        ? bucket
                        : bucket.includes(o.id)
                          ? bucket.filter((x) => x !== o.id)
                          : q.multiple
                            ? [...bucket, o.id]
                            : [o.id],
                    ),
                  );
                }}
              >
                <span className="question-option-indicator" aria-hidden="true">
                  ✓
                </span>
                <span className="question-option-content">
                  {o.label}
                  {o.recommended && (
                    <span className="settings-input-hint">
                      {" "}
                      {t("question.recommended")}
                    </span>
                  )}
                  {o.description && (
                    <span className="settings-input-hint">
                      {" "}
                      {o.description}
                    </span>
                  )}
                </span>
              </button>
            ))}
          </div>
          {q.custom !== false && (
            <input
              aria-label={t("question.customLabel", {
                question: q.header ?? q.question,
              })}
              placeholder={t("question.custom")}
              disabled={disabled}
              maxLength={4000}
              value={custom[index] ?? ""}
              onChange={(e) => {
                const text = e.target.value;
                if (!q.multiple && text.trim())
                  setSelected((previous) =>
                    previous.map((bucket, i) => (i === index ? [] : bucket)),
                  );
                setCustom((previous) =>
                  previous.map((v, i) => (i === index ? text : v)),
                );
              }}
            />
          )}
        </Fragment>
      ))}
      <div className="settings-actions-row">
        <button
          className="ghost-btn"
          type="button"
          disabled={disabled}
          onClick={async () => {
            setSubmitting(true);
            await dispatch({ type: "RejectQuestion", requestId });
            setSubmitting(false);
          }}
        >
          {t("question.dismiss")}
        </button>
        <button
          className="primary-btn"
          type="button"
          disabled={
            disabled ||
            questions.some(
              (_, i) => !(selected[i]?.length || custom[i]?.trim()),
            )
          }
          onClick={async () => {
            setSubmitting(true);
            await dispatch({
              type: "ReplyQuestion",
              requestId,
              answers: questions.map((q, i) => ({
                id: q.id,
                option_ids: selected[i] ?? [],
                custom: custom[i] ?? "",
              })),
            });
            setSubmitting(false);
          }}
        >
          {t("question.submit")}
        </button>
      </div>
    </article>
  );
}
