import { type ReactNode, useEffect, useId, useRef } from "react";

interface Props {
  title: string;
  /** The verb on the button that goes ahead. */
  confirm: string;
  onConfirm: () => void;
  onCancel: () => void;
  children?: ReactNode;
}

/** A modal that asks first. It opens when mounted; Cancel has the focus and Esc cancels. */
export function ConfirmDialog({ title, confirm, onConfirm, onCancel, children }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => dialog.current?.showModal(), []);
  return (
    <dialog ref={dialog} className="confirm" aria-labelledby={titleId} onClose={onCancel}>
      <h2 id={titleId}>{title}</h2>
      {children}
      <div className="actions">
        <button type="button" onClick={onCancel}>
          Cancel
        </button>
        <button type="button" className="primary" onClick={onConfirm}>
          {confirm}
        </button>
      </div>
    </dialog>
  );
}
