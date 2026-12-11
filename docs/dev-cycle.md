# Dev cycle

How roadmap items are built here. Adapted on 2026-12-11 from the owner-approved Uniinstaller rules; the generic cycle is the `dev` skill
(`~/.claude/skills/dev/SKILL.md`), and `~/.claude/skills/dev/settings.json` decides the critic, review and commit: read it before every
cycle, follow it without asking, never edit it. Where this file and the skill differ, this file wins for this repo.

## Roles
The dispatcher (the main session) talks to the owner in Russian, drives the agents, verifies, commits and releases. It does not design or
write the code of a `dev` item.

| Role | Agent | Model | Does |
|------|-------|-------|------|
| Planner | general-purpose | opus | Reads, measures read-only, writes only `<scratchpad>/plan-<name>.md` |
| Critic | general-purpose | opus; fable when RISKS has dataLoss, irreversible or security | Reads only, attacks the plan |
| Coder | general-purpose | sonnet | Implements, runs the tests; never commits, never runs a sandbox test |
| Helper | general-purpose | haiku | Commit messages and other text chores |
| Diagnosis | general-purpose | fable | A hard bug whose first diagnosis failed: read only, reports the cause with evidence |

No code review unless `review.enabled` or the owner asks at that moment.

## One item
1. Planner: what exists, read-only measurements (about 10 min at most), approaches compared with a recommendation, stored formats, Russian UI
   strings, tests, sandbox steps if drivers are touched, `// shortcut:` limits, slices in build order, what to cut first, owner questions each
   with a default, an "overlap" section (files and functions other open items also change), and `RISKS: <keys>` with a reason per key.
2. Critic runs when a RISKS key is on in `critic.autoRunOn`; say which risk triggered it. One round: `PLAN: REVISE` goes verbatim to the same
   planner (SendMessage), which revises once. A rejected "блокирует" objection goes to the owner with both sides before coding.
3. Owner questions only where the default is risky (data loss, a big rework, anything irreversible); otherwise the planner's defaults.
4. Coder gets the plan path and the hard rules below. Per slice: the targeted tests (`cargo test ... <name>` with the `dev.ps1` env) and
   `.\dev.ps1 Clippy`; once at the end `.\dev.ps1 Test`, `cargo fmt --check`, and, when `ui/` or a command changed, the custom-protocol
   build plus `node tests/queue-webview.mjs`. It may write sandbox test code but does not run it.
5. Dispatcher verifies: `.\dev.ps1 Test` and `Clippy` again, the UI test if the UI changed, then only the affected sandbox runs
   (`TestBinding` / `TestRestart`, see `development.md`), after checking that no sandbox runs (the script also refuses). On a failure read the
   guest's logs first: a product bug goes back to the same coder; a test expectation bug is fixed in the test without weakening a check.
   Every verified pitfall goes into `bugs.md`.
6. Commit when the tests pass (`commit.enabled`): stage by path, never `git add -A`/`.`; a file that had uncommitted changes before the item
   blocks the commit and goes to the owner. The helper writes the message in this repo's style (`git log -5`), ending with the session's
   `Co-Authored-By` line; write it to a scratchpad file and `git commit -F <file>`. Never amend, rewrite history or skip hooks.
7. Branches: each item on its own `claude/<name>` branch created from the previous item's commit, so branches stack and `main` can be
   fast-forwarded to the last one at release (CLAUDE.md rule 6 covers push and release).
8. Summary to the owner in Russian: what was done, tests, critic (which risk, what changed), sandbox runs, commit hash, what is left.

## Three-stage pipeline
Run in parallel, all as background agents: the coder on item N, the critic or the revision on item N+1, the planner on item N+2. Planners and
critics only read, so they cannot collide. One coder at a time: start the next coder only after the previous item is committed. Before a
later plan goes to its coder, tell the coder to re-check the plan's overlap section against what the earlier items actually changed and to
report every adaptation. Keep agents alive and continue them with SendMessage (fixes to the same coder, revisions to the same planner).
The sandbox is never part of the parallel work: only the dispatcher runs it, one run at a time, shared with Uniinstaller's lab.

## Hard rules every agent prompt repeats
- Never install, update, roll back or restore a driver on this machine and never run `--restore-driver` here: it elevates without a prompt.
  Driver changes only in Windows Sandbox on `ROOT\DRIVERUPDATERLAB\`, run by the dispatcher. Read-only scans and Windows Update searches are fine.
- Never print, `cat` or commit `.local/signing/update-key.pem`; never delete `.local/signing` or `.local/release`.
- Do not weaken a safety check, a binding check (inspection id, snapshot, plan id) or a test to make something pass.
- Every known limit: `// shortcut: <the limit>, <when to upgrade>`.
- UI strings and user-facing errors Russian; code comments and docs English. New knowledge goes into its topic doc.
- Windows PowerShell 5.1 only (no pwsh): a `.ps1` with non-ASCII text needs a UTF-8 BOM.
- Never touch `D:\5Claude\uniinstaller` or `~/.claude/skills/dev/settings.json`.
