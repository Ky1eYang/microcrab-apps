import { useEffect, useRef, type ReactNode } from "react";

export interface NativeDialogProps {
  open: boolean;
  onClose: () => void;
  labelledBy: string;
  className?: string;
  children: ReactNode;
}

/** Shared top-layer <dialog> container handling showModal/close, Escape, and backdrop clicks. */
export function NativeDialog({
  open,
  onClose,
  labelledBy,
  className = "sb-native-dialog",
  children,
}: NativeDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open]);

  return (
    <dialog
      ref={dialogRef}
      className={className}
      aria-labelledby={labelledBy}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      onClick={(event) => {
        if (event.target === dialogRef.current) onClose();
      }}
    >
      {children}
    </dialog>
  );
}

export interface ModalOverlayProps {
  ariaLabel?: string;
  labelledBy?: string;
  busy?: boolean;
  overlayTestId?: string;
  dialogTestId?: string;
  className?: string;
  children: ReactNode;
}

/** Shared centered modal overlay surface preserving ARIA modal semantics. */
export function ModalOverlay({
  ariaLabel,
  labelledBy,
  busy,
  overlayTestId,
  dialogTestId,
  className = "dialog",
  children,
}: ModalOverlayProps) {
  return (
    <div className="overlay" data-testid={overlayTestId}>
      <div
        className={className}
        role="dialog"
        aria-modal="true"
        aria-label={ariaLabel}
        aria-labelledby={labelledBy}
        aria-busy={busy}
        data-testid={dialogTestId}
      >
        {children}
      </div>
    </div>
  );
}
