# Domain Docs

How engineering skills consume `t3bruny`'s domain documentation before exploring or editing code.

## Before exploring, read these

- **`GLOSSARY.md`** at the repo root
- **`docs/adr/`**: read ADRs that touch the area you're about to work in

## File structure

Single-context repo:

```
/
├── GLOSSARY.md
├── docs/
│   ├── adr/
│   │   ├── 0001-t3boat-adaptation-and-attribution.md
│   │   └── ...
│   └── agents/
├── src/
└── src-tauri/
```

## Use the glossary's vocabulary

When naming a domain concept (in code, issue titles, PRs, or tests), use the canonical term defined in `GLOSSARY.md`. Do not drift to synonyms it explicitly avoids.

## Flag ADR conflicts

If a proposal contradicts an existing ADR, surface it explicitly rather than silently overriding:

> _Contradicts ADR-0002 (Bruny ToS guardrails and idle policy), but worth reopening because…_
