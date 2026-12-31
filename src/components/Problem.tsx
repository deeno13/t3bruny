import type { ReactNode } from "react";

/** Why something failed. It stays until dismissed, as the view it happened in may have been left. */
export function Problem({ children, onDismiss }: { children: ReactNode; onDismiss: () => void }) {
  return (
    <div className="problem">
      <p role="alert">{children}</p>
      <button type="button" className="link" onClick={onDismiss}>
        Dismiss
      </button>
    </div>
  );
}
