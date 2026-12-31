import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useBridge } from "../../api/bridge";
import type { Machine, PortLink } from "../../types";
import type { DetailsPanel } from "../slots";

function redactToken(text: string): string {
  return text
    .replace(/abx_[A-Za-z0-9_-]*/g, "abx_[redacted]")
    .replace(/(^|[^A-Za-z0-9_])_token=[^&#\s"')>\],;]*/g, "$1_token=[REDACTED]");
}

function displayHost(link: PortLink): string {
  if (link.subdomain) return `${link.subdomain}.bruny.link`;
  try {
    return new URL(link.url).host;
  } catch {
    return redactToken(link.url);
  }
}

function linkTarget(link: PortLink): string {
  return String(link.port);
}

function linkKey(link: PortLink): string {
  return link.id ?? `${link.vmName}:${link.port}`;
}

function PortLinks({ machine }: { machine: Machine }) {
  const bridge = useBridge();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const dialogTitleId = useId();
  const portInputId = useId();

  const [links, setLinks] = useState<PortLink[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [portInput, setPortInput] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const [renamingKey, setRenamingKey] = useState<string | null>(null);
  const [subdomainInput, setSubdomainInput] = useState("");

  const [pendingPublic, setPendingPublic] = useState<PortLink | null>(null);

  const loadLinks = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const next = await bridge.listPortLinks(machine.name);
      setLinks(next);
    } catch (reason) {
      setError(redactToken(String(reason)));
    } finally {
      setLoading(false);
    }
  }, [bridge, machine.name]);

  // Single load when Machine details opens or switches Machine. Never background-poll links.
  useEffect(() => {
    let active = true;
    setLinks([]);
    setLoading(true);
    setError(null);
    setRenamingKey(null);
    setPendingPublic(null);
    bridge.listPortLinks(machine.name).then(
      (next) => {
        if (!active) return;
        setLinks(next);
        setLoading(false);
      },
      (reason) => {
        if (!active) return;
        setError(redactToken(String(reason)));
        setLoading(false);
      },
    );
    return () => {
      active = false;
    };
  }, [bridge, machine.name]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (pendingPublic) {
      if (!dialog.open) {
        if (typeof dialog.showModal === "function") {
          dialog.showModal();
        } else {
          dialog.setAttribute("open", "");
        }
      }
    } else if (dialog.open) {
      if (typeof dialog.close === "function") {
        dialog.close();
      } else {
        dialog.removeAttribute("open");
      }
    }
  }, [pendingPublic]);

  const handleAdd = async (event: React.FormEvent) => {
    event.preventDefault();
    const parsed = Number.parseInt(portInput.trim(), 10);
    if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
      setError("Enter a port between 1 and 65535.");
      return;
    }
    setBusy("add");
    setError(null);
    try {
      const created = await bridge.createPortLink(machine.name, parsed);
      setLinks((prev) => [created, ...prev.filter((l) => l.port !== created.port)]);
      setPortInput("");
    } catch (reason) {
      setError(redactToken(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  const handleCopy = async (link: PortLink) => {
    const key = linkKey(link);
    setError(null);
    try {
      await navigator.clipboard.writeText(link.url);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((current) => (current === key ? null : current));
      }, 1500);
    } catch (reason) {
      setError(redactToken(String(reason)));
    }
  };

  const handleOpen = async (link: PortLink) => {
    setError(null);
    try {
      // Bruny leaves out the slash after the host, which the app's URL permission requires.
      await bridge.openUrl(new URL(link.url).href);
    } catch (reason) {
      setError(redactToken(String(reason)));
    }
  };

  const handleDelete = async (link: PortLink) => {
    const key = linkKey(link);
    setBusy(key);
    setError(null);
    try {
      await bridge.deletePortLink(machine.name, linkTarget(link));
      setLinks((prev) => prev.filter((l) => l.port !== link.port));
    } catch (reason) {
      setError(redactToken(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  const updateVisibility = async (link: PortLink, isPublic: boolean, confirmed: boolean) => {
    const key = linkKey(link);
    setBusy(key);
    setError(null);
    try {
      const updated = await bridge.setPortLinkPublic(
        machine.name,
        linkTarget(link),
        isPublic,
        confirmed,
      );
      setLinks((prev) => prev.map((l) => (l.port === updated.port ? updated : l)));
    } catch (reason) {
      setError(redactToken(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  const handleRenameSubmit = async (event: React.FormEvent, link: PortLink) => {
    event.preventDefault();
    const nextName = subdomainInput.trim();
    if (!/^[a-z0-9-]{3,40}$/.test(nextName)) {
      setError("Subdomain must be 3 to 40 lowercase letters, digits, or hyphens.");
      return;
    }
    const key = linkKey(link);
    setBusy(key);
    setError(null);
    try {
      const updated = await bridge.renamePortLink(machine.name, linkTarget(link), nextName);
      setLinks((prev) => prev.map((l) => (l.port === updated.port ? updated : l)));
      setRenamingKey(null);
      setSubdomainInput("");
    } catch (reason) {
      setError(redactToken(String(reason)));
    } finally {
      setBusy(null);
    }
  };

  const cancelRename = () => {
    setRenamingKey(null);
    setSubdomainInput("");
  };

  const handleDialogClose = () => {
    const dialog = dialogRef.current;
    const target = pendingPublic;
    const choice = dialog?.returnValue ?? "";
    if (dialog) dialog.returnValue = "";
    setPendingPublic(null);
    if (choice === "confirm" && target) {
      void updateVisibility(target, true, true);
    }
  };

  return (
    <div className="port-links">
      <form className="port-links-add" onSubmit={(e) => void handleAdd(e)}>
        <label htmlFor={portInputId} className="visually-hidden">
          Port
        </label>
        <input
          id={portInputId}
          type="number"
          inputMode="numeric"
          min={1}
          max={65535}
          placeholder="Port (e.g. 3000)"
          value={portInput}
          disabled={busy !== null}
          onChange={(e) => setPortInput(e.target.value)}
        />
        <button type="submit" disabled={busy !== null || portInput.trim() === ""}>
          Add Port Link
        </button>
        <button type="button" disabled={loading || busy !== null} onClick={() => void loadLinks()}>
          Refresh
        </button>
      </form>

      {error && <p role="alert">{error}</p>}

      {loading ? (
        <p className="port-links-empty">Loading…</p>
      ) : links.length === 0 ? (
        <p className="port-links-empty">No port links</p>
      ) : (
        <ul className="port-links-list" role="list" aria-label="Port Links">
          {links.map((link) => {
            const key = linkKey(link);
            const rowBusy = busy === key;
            const isRenaming = renamingKey === key;
            return (
              <li key={key} className="port-link-item">
                <div className="port-link-top">
                  <span className="port-link-port">:{link.port}</span>
                  <span className="port-link-host">{displayHost(link)}</span>
                  <span className={`port-link-badge ${link.public ? "is-public" : "is-protected"}`}>
                    {link.public ? "Public" : "Protected"}
                  </span>
                </div>

                {link.visits !== null && (
                  <p className="port-link-meta">
                    {link.visits} {link.visits === 1 ? "visit" : "visits"}
                  </p>
                )}

                {isRenaming ? (
                  <form
                    className="port-link-rename"
                    onSubmit={(e) => void handleRenameSubmit(e, link)}
                  >
                    <input
                      type="text"
                      aria-label={`Subdomain for port ${link.port}`}
                      value={subdomainInput}
                      disabled={rowBusy}
                      placeholder="my-app"
                      onChange={(e) => setSubdomainInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key !== "Escape") return;
                        // Otherwise it would leave the field, and then the Machine.
                        e.preventDefault();
                        cancelRename();
                      }}
                    />
                    <button type="submit" disabled={rowBusy}>
                      Save
                    </button>
                    <button
                      type="button"
                      disabled={rowBusy}
                      onClick={cancelRename}
                    >
                      Cancel
                    </button>
                  </form>
                ) : (
                  <div className="port-link-actions">
                    <button
                      type="button"
                      disabled={rowBusy}
                      onClick={() => void handleCopy(link)}
                    >
                      {copiedKey === key ? "Copied" : "Copy URL"}
                    </button>
                    <button
                      type="button"
                      disabled={rowBusy}
                      onClick={() => void handleOpen(link)}
                    >
                      Open URL
                    </button>
                    {link.public ? (
                      <button
                        type="button"
                        disabled={rowBusy}
                        onClick={() => void updateVisibility(link, false, true)}
                      >
                        Protect
                      </button>
                    ) : (
                      <button
                        type="button"
                        disabled={rowBusy}
                        onClick={() => setPendingPublic(link)}
                      >
                        Make public
                      </button>
                    )}
                    <button
                      type="button"
                      disabled={rowBusy}
                      onClick={() => {
                        setError(null);
                        setRenamingKey(key);
                        setSubdomainInput(link.subdomain ?? "");
                      }}
                    >
                      Rename
                    </button>
                    <button
                      type="button"
                      className="port-link-delete"
                      disabled={rowBusy}
                      aria-label={`Delete port ${link.port} link`}
                      onClick={() => void handleDelete(link)}
                    >
                      Delete
                    </button>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <dialog
        ref={dialogRef}
        className="confirm-dialog"
        aria-labelledby={dialogTitleId}
        onClose={handleDialogClose}
        onCancel={() => {
          if (dialogRef.current) dialogRef.current.returnValue = "cancel";
        }}
      >
        {pendingPublic && (
          <form method="dialog">
            <h1 id={dialogTitleId}>Make port {pendingPublic.port} public?</h1>
            <ul>
              <li>Anyone with the URL can access this port without a token.</li>
              <li>
                Visiting the public link wakes the Machine and starts billing when{" "}
                <code>auto_wake</code> is enabled.
              </li>
            </ul>
            <div className="confirm-dialog-actions">
              <button type="submit" value="cancel" autoFocus>
                Cancel
              </button>
              <button type="submit" value="confirm" className="danger">
                Make public
              </button>
            </div>
          </form>
        )}
      </dialog>
    </div>
  );
}

const portLinks: DetailsPanel = {
  order: 80,
  zone: "row",
  title: "Port Links",
  Component: PortLinks,
};

export default portLinks;
