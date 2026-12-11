# Driver Updater — Windows interface design

**Purpose.** Help people find a driver for a specific device, compare versions, inspect the package and understand the installation and recovery plan before approving a change.

The window title is **Драйверы Windows**. This specification describes the intended interface. Retain Russian UI copy and the existing package verification, device matching, installation and recovery rules. Device names, version numbers and dates in examples are illustrative.

## Updates workspace

At **1180 × 800 px**, keep navigation, search results and the selected driver's details visible together. The reference screen shows **Обновления** after a Windows Update search. Preserve the existing startup and device discovery behavior.

| Region | Placement and content |
| --- | --- |
| Navigation | Full-height 240 px sidebar. Place the peach processor mark and **Драйверы Windows** at the top. Anchor the computer model, Windows edition and **Версия приложения** at the bottom. |
| Page heading | Start 28 px inside the workspace. Place **Обновления** beside a count of the filtered results. Below it, show the source and last successful check, for example “Windows Update · Последняя проверка сегодня в 14:32”. |
| Heading actions | Align **Выбрать несколько** and **Проверить обновления** on the right, in that order. Use the list-check and refresh icons. Checking for updates starts a search. |
| Toolbar | One 40 px row beneath the heading. Arrange **Найти драйвер или устройство**, **Все поставщики**, **Показать скрытые** and **Сортировка** from left to right. Search takes the available width. |
| Results | Use the flexible center column, about 448 px wide. Keep a 22 px gap before the detail panel. Allow independent vertical scrolling. |
| Driver details | A 414 px panel with 24 px horizontal padding. Keep the action area at the bottom and let longer content scroll into view. |

### Navigation and management

Use 42 px navigation rows with a leading outline icon and a visible label. Give the active section a peach background and stronger text. Keep this order.

1. **Устройства** lists device name, class and status. Retain search by name, class, version or identifier and filters for connection and problems. Provide device-specific updates, hardware IDs, catalog search and profile export where supported.
2. **Обновления** lists available drivers. Preserve device-specific search context, hidden or postponed results, package alternatives and the way back to all devices.
3. **Пакеты** accepts local INF, CAB and ZIP files and direct HTTPS links. Keep profile-based search, verified export, offline package sets and installation planning available. Show progress and errors next to the relevant source.
4. **Очередь** shows the ordered plan, pending count and why a step needs review. Keep queue validation, plan creation, preparation of the next item and supported stop actions accessible.
5. **Восстановление** contains **Резервные копии** and **Журнал операций**. Preserve search, device history, eligibility checks and access to changes requiring attention.

Below navigation, add **Управление** with **Обновить устройства**, **Сохранить отчёт** and **Каталог Microsoft**. Device refresh rescans the computer. Report export writes the current inventory to JSON. Catalog search uses the selected device or asks for the relevant device or profile. Keep the utility's own version check under **Версия приложения**, separate from driver searches.

## Selecting an update

Use rows about 72 px high. The left group contains a 36 px softly tinted device icon, a semibold device name and its class below. Align the proposed version and a chevron at the right. Use tabular numerals, preserve all version components and allow long values to wrap in details.

Highlight the selected row with a rounded peach fill and a 3 × 30 px leading stripe. Preserve the query, provider, sort order and scroll position while the selection changes. Offer sorting by name, package size and driver date.

Build the detail panel in this order.

1. A 60 px device icon, full device name and class.
2. A rounded comparison block with **Установлена** on the left, a directional arrow in the middle and **Доступна** on the right. Use 18 px semibold versions. Highlight the proposed value in the text accent. Keep both labels visible when either value is unknown.
3. Three aligned label/value rows for **Поставщик**, **Размер пакета** and **Дата драйвера**, about 42 px high.
4. A match statement. Use “Точное совпадение по ИД оборудования” with a checkmark only for a verified exact ID match. Use separate wording for compatible IDs, missing targets and ambiguous matches. Show package and target choices when required.
5. **Скрыть или отложить** on the left and **Сведения** on the right. The first opens the existing hide and snooze choices. The second reveals hardware IDs, package source and match evidence.
6. A short consequence statement above the buttons. For a downloadable candidate use “Сначала скачаем пакет и проверим подпись. Перед установкой запросим подтверждение.”
7. The filled peach **Проверить пакет** action on the left and the outlined **В очередь** action on the right. Both are 40 px high. Explain unavailable actions and show **В очереди** when applicable.

## Verification, installation and recovery

| Step | What the interface must communicate |
| --- | --- |
| Discovery | Separate local device scanning from the Windows Update search. Report source, progress, cancellation where available and the last successful result. Mark cached or stale results explicitly. |
| Package verification | Show download and inspection progress, then report catalog signature, INF choice, device match and any blocking reason separately. An exact ID match alone does not establish package integrity. |
| Installation plan | Show the target device, current and proposed versions, backup availability, optional restore point, required privileges and restart implications. Distinguish a driver backup from a Windows restore point. |
| Confirmation | Require the existing explicit approval before installation. Give the user a clear way to return to the plan. Preserve all revalidation checks if the device, package or plan changes. |
| Execution | Show the active device and current step. Process one driver at a time. Offer cancellation only while supported. Explain pauses, failures and pending restarts before proceeding. |
| Result and recovery | Identify the device and outcome, link to the journal and show the actual backup status. Offer rollback only when eligible. State which driver version would be restored and request confirmation. |

**Multiple selection.** Replace row chevrons with checkboxes. Show the selected device and package pairs, count and **Просмотреть набор** in the right panel. Confirm adding the set to the queue. Preserve the queue across restarts, flag stale entries and pause for any required review. Queue confirmation authorizes adding items only.

## Window sizes and states

At the **780 × 560 px** minimum, wrap header actions and the toolbar, allow compact navigation with accessible labels and present details as a focused view with **Назад** if necessary. Stack version values vertically before truncating them. Restore the selected row and scroll position on return.

- **Before search.** Prompt with “Нажмите «Проверить обновления»”. Keep the device inventory accessible.
- **No results.** Distinguish “Доступных обновлений не найдено” after a successful check from “Ничего не найдено” after filtering. Offer **Сбросить фильтры** for the latter.
- **Search or verification failure.** Identify the failed step and offer **Повторить поиск** or a package-specific remedy. Preserve readable results and block actions that require fresh evidence.
- **Keyboard.** Ctrl+F focuses the current search field, F5 refreshes devices and Ctrl+Shift+S exports the report. Arrow keys move through results, Enter opens details and Escape dismisses the active layer.

## Appearance

Place an 18 px outline palette icon in a 36 × 32 px button at the right end of the 38 px title bar. Give it the tooltip and accessible name **Оформление**. A thin vertical divider separates it from the standard Windows minimize, maximize or restore, and close controls. Keep the remaining title bar draggable.

Open a popover directly below the palette, aligned to its right edge. Use a maximum width of 380 px, an 8 px minimum window inset, 18 px horizontal padding and a 17 px corner radius. Put **Оформление** and a close button on the first line. Show exactly three labeled window thumbnails in one row with 12 px gaps. Mark the current theme with a double outline, a checkmark and an accessible selected state.

| Theme | Surface treatment |
| --- | --- |
| **Светлая** | Default on first launch. Warm ivory workspace, pale peach navigation, a subtle apricot glow at the top right and a cream detail panel. |
| **Тёмная** | Opaque warm charcoal workspace with cocoa panels, ivory text and muted peach highlights. Keep primary button text dark. |
| **Прозрачная** | Frosted ivory background over soft apricot, cream and dusty rose. Keep text, icons, dialogs and actions legible over the backdrop. |

Only **Прозрачная** shows **Прозрачность фона**. Display the current percentage beside the label. Start at 45%, with a range of 10–65% in steps of 5 percentage points. At 45% transparency, the ivory layer has 55% opacity. Apply transparency to the background layer alone. Preserve the last value when leaving this theme.

Apply changes immediately without losing selection, scroll position or work in progress. Save the choice in this application's own preferences. Close on Escape, outside click or the close button and return keyboard focus to the palette.

### Color values

Hex values use sRGB. The final pair in an eight-digit value sets alpha.

| Role | Светлая | Тёмная | Прозрачная |
| --- | --- | --- | --- |
| Workspace | `#FFFDFB` | `#211E1D` | `#FFFBF6` at the chosen opacity |
| Sidebar | `#FCF1EB` | `#292422` | `#FFF5EF66` |
| Detail panel | `#FCF5F0` | `#2D2826` | `#FFFDFA8A` |
| Input surface | `#FFFEFD` | `#302B29` | `#FFFEFAAD` |
| Main text | `#302623` | `#FFF8F4` | `#2E211E` |
| Secondary text | `#675751` | `#D0C2BA` | `#57443D` |
| Links and active labels | `#8D4127` | `#FFC8AC` | `#773319` |
| Selected row | `#FFE1CE` | `#51392F` | `#FFDAC1ED` |
| Primary fill | `#FFC4A5` | `#FFC2A3` | `#FFC4A5` |
| Primary label | `#4A281E` | `#43251A` | `#4A281E` |
| Destructive label | `#A22834` | `#FFACAC` | `#A22834` |
| Success | `#276247` | `#A8E0B9` | `#276247` |

Give primary buttons a gentle 145° gradient from `#FFD6BF` to the primary fill at 78%. Use a restrained warm outline for secondary buttons. Reserve red for destructive actions and errors. Pair every status color with words or a distinct icon.

The transparent reference uses a simulated backdrop with a 32 px blur. Layer a peach glow at the upper right, apricot at the lower left and dusty rose at the lower right over a cream center. A gradient fallback should preserve the same hierarchy where Windows cannot provide background blur.

### Type, spacing and input

- Use Segoe UI Variable Text with Segoe UI and system sans-serif fallbacks. Use a 30 px semibold page title, 21 px detail title, 15 px row names, 14 px controls and body copy, 13 px metadata and 12 px section labels.
- Use a 4 px spacing grid. Allow 8–12 px between controls and 20–28 px between major regions. Use radii of 8 px for controls, 10 px for list rows and 16 px for the detail panel.
- Show a 2 px focus outline distinct from selection. Keep the normal tab order, meaningful accessible names and keyboard access to icon-only actions. Support Windows contrast themes and reduced motion.
- Verify at least 4.5:1 contrast for body text and 3:1 for essential control boundaries and focus indicators. Check the actual composite background at both transparency limits. Strengthen the local surface if needed.

## Verification before implementation sign-off

- Check the default and minimum window sizes at 100%, 125%, 150% and 200% scaling. Include long hardware IDs, four-part versions and missing metadata.
- Verify all three themes during search, selection, queue review and recovery. Confirm that an appearance change preserves the current device and ongoing work.
- Exercise stale results, ambiguous matches, verification failure, unavailable backups, restart prompts and interrupted queue recovery using fixtures. Keep real driver installation and rollback out of visual testing.
