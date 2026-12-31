import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import { createPortal } from "react-dom";

interface Props {
  title: string;
  /** The verb on the button that goes ahead. */
  confirm: string;
  /** Styles the confirm action as destructive, and keeps Enter in a field from going ahead. */
  destructive?: boolean;
  /** Whether going ahead is off, such as while a field in the dialog is not valid. */
  disabled?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
  children?: ReactNode;
}

/**
 * A modal that asks first. It opens when mounted; Cancel has the focus and Esc cancels. It is not
 * inside the panel that asks, as one in a closed row would block the page without being seen.
 */
export function ConfirmDialog({
  title,
  confirm,
  destructive = false,
  disabled = false,
  onConfirm,
  onCancel,
  children,
}: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  // Read before `autoFocus` moves the focus.
  const [opener] = useState(() => document.activeElement);
  useEffect(() => {
    dialog.current?.showModal();
    return () => {
      if (opener instanceof HTMLElement) opener.focus();
    };
  }, [opener]);
  const content = (
    <>
      <h2 id={titleId}>{title}</h2>
      {children}
      <div className="actions">
        <button type="button" autoFocus={destructive} onClick={onCancel}>
          Cancel
        </button>
        <button
          type={destructive ? "button" : "submit"}
          className={destructive ? "danger" : "primary"}
          disabled={disabled}
          onClick={destructive ? onConfirm : undefined}
        >
          {confirm}
        </button>
      </div>
    </>
  );
  return createPortal(
    <dialog ref={dialog} className="confirm" aria-labelledby={titleId} onClose={onCancel}>
      {destructive ? (
        content
      ) : (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            onConfirm();
          }}
        >
          {content}
        </form>
      )}
    </dialog>,
    document.body,
  );
}
