# Driver Updater

Portable Windows driver updater in Rust + Tauri 2 with a plain HTML/CSS/JS UI (`ui/`). Scans devices (SetupAPI), searches Windows Update
for drivers (WUA COM), verifies INF/CAB/ZIP packages against their signed catalogs, installs one driver at a time through an elevated
child process with a backup and a journal, rolls back, builds portable offline driver sets, and updates itself from signed GitHub releases.
Written by Codex up to 1.2.3 (2026-12-10, then in `D:\codex\updater`); continued by Claude from 2026-12-11.

## Commands
- `.\dev.ps1 Test`, `.\dev.ps1 Clippy` (warnings are errors), `.\dev.ps1 Build`. `dev.ps1` keeps cargo, target and app data in `.local/`.
- UI test (WebView2 over CDP, hidden window, real read-only scan): `cargo build --locked --features tauri/custom-protocol --manifest-path src-tauri/Cargo.toml`
  with the `dev.ps1` env, then `node tests/queue-webview.mjs`.
- More (Git Bash, sandbox tests, release): `docs/development.md`.

## Ground rules
1. Never install, update, roll back or restore a driver on the real machine, and never run the app's elevated path (`--restore-driver`) from an agent
   on the host: this machine elevates without a prompt. Driver changes are tested only in Windows Sandbox (`.\dev.ps1 TestBinding` / `TestRestart`)
   on the synthetic `ROOT\DRIVERUPDATERLAB\` device. Read-only scans and Windows Update searches on the host are fine.
2. Never print, `cat` or commit the signing key `.local/signing/update-key.pem`. Never delete `.local/signing` or `.local/release`.
3. Do not weaken a safety check, a binding check (inspection id, snapshot, plan id) or a test to make something pass.
4. Every known limit gets a comment `// shortcut: <the limit>, <when to upgrade>`.
5. UI strings and user-facing errors are Russian; code comments and docs are English.
6. Commit on a `claude/<name>` branch. For the roadmap the owner allows (2026-12-11) pushing `claude/*`, fast-forwarding `main` and publishing
   GitHub releases after every check in `docs/development.md` "Release" passes; never force-push. Release commits bump the version in
   `src-tauri/Cargo.toml`, `Cargo.lock` and `tauri.conf.json` together ("... in X.Y.Z").
7. Uniinstaller (`D:\5Claude\uniinstaller`) is developed at the same time by another session: Windows Sandbox runs one instance at a time,
   so check that no `WindowsSandbox`, `WindowsSandboxClient` or `WindowsSandboxRemoteSession` process runs before a sandbox test
   (`WindowsSandboxServer` stays up with no sandbox open; `tests/Invoke-SandboxBinding.ps1` refuses on its own), and never touch that repo
   or `~/.claude/skills/dev/settings.json`.
8. Roadmap items follow `docs/dev-cycle.md`: planner, critic and coder agents, up to three at once in a pipeline, one coder at a time.

## Docs
- `docs/development.md`: setup, env, tests (unit, UI, sandbox, upgrade), release and signing, CI.
- `docs/dev-cycle.md`: how roadmap items are built: roles and models, one item's steps, the three-stage pipeline, rules for agent prompts.
- `docs/architecture.md`: code map, data folder layout, the binding chain from scan to installation, self-update.
- `docs/restore-point.md`: the optional Windows restore point made by the elevated child before a driver change.
- `docs/roadmap.md`: the plan after 1.2.4: releases 1.2.5 to 1.5.0 item by item, measurements, rejected ideas.
- `docs/design/redesign.md`: the owner's redesign spec for 1.5.0 (layout, detail panel, states, three themes, colours), mockups beside it.
- `docs/bugs.md`: verified pitfalls and fixed bugs.
