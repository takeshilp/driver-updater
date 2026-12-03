---
name: winui-design
description: Apply Windows desktop interaction and Fluent design conventions to the project's Tauri WebView interface.
---

# Windows desktop conventions

This is the project's Tauri adaptation. Microsoft's original [winui-design skill](https://github.com/microsoft/winappcli/blob/main/plugins/winui/agent-plugin/skills/winui-design/SKILL.md) applies to WinUI 3 XAML. For this Rust/Tauri app, use the cross-framework [Windows design](https://learn.microsoft.com/en-us/windows/apps/design/) and [keyboard interaction guidance](https://learn.microsoft.com/en-us/windows/apps/design/input/keyboard-interactions).

- Reuse semantic HTML controls and existing design tokens. Keep the primary action, current section, selected item, and keyboard focus visually distinct.
- Honor Windows text and display scaling and forced colors. Check the compact window before reducing text or making a control icon-only.
- Keep arrow keys within a composite, Tab between controls, and return focus when a transient action disappears.
- Verify conditional actions, empty and disabled states, and narrow layouts in the real Windows WebView.
