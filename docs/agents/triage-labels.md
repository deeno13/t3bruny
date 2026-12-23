# Triage Labels

The skills speak in terms of five canonical issue-triage roles. This file maps those roles to the label strings in `deeno13/t3bruny`.

| Label in mattpocock/skills | Label in our tracker | Meaning                                  |
| -------------------------- | -------------------- | ---------------------------------------- |
| `needs-triage`             | `needs-triage`       | Maintainer needs to evaluate this issue  |
| `needs-info`               | `needs-info`         | Waiting on reporter for more information |
| `ready-for-agent`          | `ready-for-agent`    | Fully specified, ready for an AFK agent  |
| `ready-for-human`          | `ready-for-human`    | Requires human implementation            |
| `wontfix`                  | `wontfix`            | Will not be actioned                     |

## Pull Request Labels (Distinct from Issue Triage)

Do **not** apply issue-triage workflow labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`) to pull requests. Instead, assign PRs to `@me` and combine:

- **Area label(s):** `area:bruny-provider`, `area:t3-proxy`, `area:desktop`, `area:ui`, `area:worker-pool`, `area:mcp`, `area:docs`
- **Kind label:** `bug`, `enhancement`, `documentation`, `dependencies`, `ci`
- **Security label (when applicable):** `Security`
