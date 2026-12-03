---
name: ux-heuristics
description: Diagnose a Driver Updater workflow using usability heuristics and turn observable problems into testable fixes.
---

# Usability heuristics for Driver Updater

Use the [upstream UX Heuristics skill](https://github.com/wondelai/skills/blob/main/plugins/ux-design/skills/ux-heuristics/SKILL.md) as the reference. Walk the real scenario as a new user and as a keyboard user.

- At each state, check orientation, the next available action, visibility of progress, and what cancellation or an error does to the user's work.
- Explain compatibility and risk before confirmation. Use familiar terms first, with model identifiers, versions, sources, and error codes available for diagnosis.
- Prioritize issues by whether they prevent completion, cause a wrong decision, or add friction. Record the observed state and the expected behavior before fixing it.
- Retest a complete path and its meaningful alternate outcomes. Use the same tasks and measures when comparing another utility or a previous version.
