# Issue tracker: GitHub

Issues and specs for `deeno13/t3bruny` live as GitHub issues. Use the `gh` CLI for all operations.

## Conventions

- **Create an issue**: `gh issue create --title "..." --body "..."`. Use a heredoc for multi-line bodies.
- **Read an issue**: `gh issue view <number> --comments`, filtering comments by `jq` and also fetching labels.
- **List issues**: `gh issue list --state open --json number,title,body,labels,comments --jq '[.[] | {number, title, body, labels: [.labels[].name], comments: [.comments[].body]}]'` with appropriate `--label` and `--state` filters.
- **Comment on an issue**: `gh issue comment <number> --body "..."`
- **Apply / remove labels**: `gh issue edit <number> --add-label "..."` / `--remove-label "..."`
- **Close**: `gh issue close <number> --comment "..."`

Infer the repo from `git remote -v`; `gh` does this automatically when run inside a clone.

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external PRs as feature requests; `/triage` reads this flag.)_

## When a skill says "publish to the issue tracker"

Create a GitHub issue.

## When a skill says "fetch the relevant ticket"

Run `gh issue view <number> --comments`.

## Wayfinding operations

Used only if `/wayfinder` is invoked. The triage, `area:*`, kind, and `Security` labels are pre-created in `deeno13/t3bruny`; `wayfinder:*` labels are created lazily on first `/wayfinder` use.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body.
- **Child ticket**: linked as a GitHub sub-issue (`gh api` on the sub-issues endpoint) or listed in the map body with `Part of #<map>`.
- **Blocking**: GitHub's native issue dependencies (`POST repos/deeno13/t3bruny/issues/<child>/dependencies/blocked_by` with blocker's numeric database id). Fall back to `Blocked by: #<n>` at the top of the child body if unavailable.
- **Claim**: `gh issue edit <n> --add-assignee @me`.
- **Resolve**: `gh issue comment <n> --body "<answer>"` then `gh issue close <n>`.
