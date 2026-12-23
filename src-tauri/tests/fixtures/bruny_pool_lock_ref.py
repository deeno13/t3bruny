# The lock-store script of `bruny-pool` (REMOTE_LOCK_PY), verbatim: the reference the Rust client
# must stay wire-compatible with. Run as `python3 bruny_pool_lock_ref.py <action> ...`, with HOME
# set to where `.cache/bruny-pool/locks` should be.
import json, os, shutil, sys, time
from pathlib import Path

root = Path.home() / ".cache" / "bruny-pool" / "locks"
root.mkdir(parents=True, exist_ok=True)
action = sys.argv[1]
now = int(time.time())

def read_lease(d):
    f = d / "lease.json"
    if not f.is_file():
        return None
    try:
        return json.loads(f.read_text(encoding="utf-8"))
    except Exception:
        return None

if action == "list":
    out = {}
    for d in sorted(root.glob("*.lock")):
        if not d.is_dir():
            continue
        name = d.name[:-5]
        lease = read_lease(d) or {}
        lease["stale"] = bool(lease.get("expires_at", 0) and now > int(lease["expires_at"]))
        out[name] = lease
    print(json.dumps(out))
elif action == "acquire":
    worker, owner, host, label, ttl = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], int(sys.argv[6])
    d = root / f"{worker}.lock"
    reclaimed = False
    for _ in range(2):
        try:
            os.mkdir(d)
            lease = {
                "worker": worker,
                "owner": owner,
                "host": host,
                "label": label,
                "acquired_at": now,
                "expires_at": now + ttl,
            }
            (d / "lease.json").write_text(json.dumps(lease), encoding="utf-8")
            print(json.dumps({"acquired": True, "reclaimed": reclaimed, "lease": lease}))
            sys.exit(0)
        except FileExistsError:
            existing = read_lease(d)
            if existing and existing.get("expires_at") and now > int(existing["expires_at"]):
                shutil.rmtree(d, ignore_errors=True)
                reclaimed = True
                continue
            # Also reclaim empty orphan lock dir older than 30s
            if existing is None:
                try:
                    age = now - int(d.stat().st_mtime)
                    if age > 30:
                        shutil.rmtree(d, ignore_errors=True)
                        reclaimed = True
                        continue
                except OSError:
                    continue
            print(json.dumps({"acquired": False, "existing": existing or {}}))
            sys.exit(0)
    print(json.dumps({"acquired": False, "existing": read_lease(d) or {}}))
elif action == "release":
    worker, host, force = sys.argv[2], sys.argv[3], sys.argv[4] == "1"
    d = root / f"{worker}.lock"
    if not d.exists():
        print(json.dumps({"released": True, "existed": False}))
        sys.exit(0)
    existing = read_lease(d) or {}
    if not force and existing.get("host") and existing["host"] != host:
        if not (existing.get("expires_at") and now > int(existing["expires_at"])):
            print(json.dumps({"released": False, "reason": "owned_by_other_host", "existing": existing}))
            sys.exit(0)
    shutil.rmtree(d, ignore_errors=True)
    print(json.dumps({"released": True, "existed": True}))
