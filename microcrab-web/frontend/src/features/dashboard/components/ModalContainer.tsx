import React, { useId } from "react";
import { t } from "../../../i18n";
import { NativeDialog } from "../../../ui/Dialog";

export interface ModalContainerProps {
  isOpen: boolean;
  onClose: () => void;
  title: string;
  children: React.ReactNode;
  footer?: React.ReactNode;
  onConfirm?: () => void;
  confirmText?: string;
  cancelText?: string;
  confirmDisabled?: boolean;
  maxWidth?: string;
}

export const ModalContainer: React.FC<ModalContainerProps> = ({
  isOpen,
  onClose,
  title,
  children,
  footer,
  onConfirm,
  confirmText,
  cancelText,
  confirmDisabled = false,
  maxWidth = "max-w-lg",
}) => {
  const titleId = useId();
  const resolvedConfirmText = confirmText ?? t("modal.confirm");
  const resolvedCancelText = cancelText ?? t("modal.cancel");

  return (
    <NativeDialog open={isOpen} onClose={onClose} labelledBy={titleId}>
      <div className={`sb-modal-box sb-card ${maxWidth}`}>
        <div className="sb-modal-header">
          <h3 id={titleId} className="sb-modal-title">
            {title}
          </h3>
          <button
            type="button"
            className="sb-modal-close"
            onClick={onClose}
            aria-label={resolvedCancelText}
          >
            ✕
          </button>
        </div>

        <div className="sb-modal-body">{children}</div>

        <div className="sb-modal-footer">
          {footer ? (
            footer
          ) : (
            <div className="sb-modal-btn-row">
              <button
                type="button"
                className="sb-btn sb-btn-ghost"
                onClick={onClose}
              >
                {resolvedCancelText}
              </button>
              {onConfirm && (
                <button
                  type="button"
                  className="sb-btn sb-btn-primary"
                  onClick={onConfirm}
                  disabled={confirmDisabled}
                >
                  {resolvedConfirmText}
                </button>
              )}
            </div>
          )}
        </div>
      </div>
    </NativeDialog>
  );
};
