import { type ReactNode, useEffect, useId, useRef } from "react";

interface Props {
  title: string;
  /** The verb on the button that goes ahead. */
  confirm: string;
  /** Styles the confirm action as destructive and keeps initial focus on Cancel. */
  destructive?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
  children?: ReactNode;
}

/** A modal that asks first. It opens when mounted; Cancel has the focus and Esc cancels. */
export function ConfirmDialog({ title, confirm, destructive = false, onConfirm, onCancel, children }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => dialog.current?.showModal(), []);
  return (
    <dialog ref={dialog} className="confirm" aria-labelledby={titleId} onClose={onCancel}>
      <h2 id={titleId}>{title}</h2>
      {children}
      <div className="actions">
        <button type="button" autoFocus={destructive} onClick={onCancel}>
          Cancel
        </button>
        <button type="button" className={destructive ? "danger" : "primary"} onClick={onConfirm}>
          {confirm}
        </button>
      </div>
    </dialog>
  );
}
