import { type ReactNode, useEffect, useRef } from "react";

export function Header({ title, onBack, children }: { title: string; onBack?: () => void; children?: ReactNode }) {
  const heading = useRef<HTMLHeadingElement>(null);
  // A view opened from the fleet replaces what had the focus. This also has it read out.
  const opened = onBack !== undefined;
  useEffect(() => {
    if (opened) heading.current?.focus();
  }, [opened]);
  return (
    <header className="header">
      {onBack && (
        <button type="button" className="icon-button" aria-label="Back" onClick={onBack}>
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M10 3 5 8l5 5" />
          </svg>
        </button>
      )}
      <h1 ref={heading} tabIndex={opened ? -1 : undefined}>
        {title}
      </h1>
      {children}
    </header>
  );
}
