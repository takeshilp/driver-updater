const byId = id => document.getElementById(id);
const invoke = (command, args) => {
  const core = window.__TAURI__?.core;
  if (!core) throw new Error("Запустите приложение в Tauri.");
  return core.invoke(command, args);
};

const ru = new Intl.Collator("ru", { sensitivity: "base", numeric: true });
const timeFormat = new Intl.DateTimeFormat("ru", { dateStyle: "short", timeStyle: "short" });
const clockFormat = new Intl.DateTimeFormat("ru", { hour: "2-digit", minute: "2-digit" });
const numberFormat = new Intl.NumberFormat("ru");
const packageSizeFormat = new Intl.NumberFormat("ru", { maximumFractionDigits: 1 });
const tabs = Array.from(document.querySelectorAll('[role="tab"]'));
const deviceFilter = byId("filter");
const updateFilter = byId("update-filter");
const updateProvider = byId("update-provider");
const updateSort = byId("update-sort");
const backupFilter = byId("backup-filter");
const deviceState = byId("device-state");
const resetDeviceFilters = byId("reset-device-filters");
const deviceInventory = byId("device-inventory");
const deviceHistoryView = byId("device-history-view");
const devicePanes = [byId("device-list"), byId("device-details")];
const packageAddress = byId("package-url");

let inventory = null;
let devices = [];
let devicesById = new Map();
let deviceListDirty = false;
let deviceScroll = [0, 0];
const deviceSearchFields = new WeakMap();
let selectedDeviceId = null;
let packageReport = null;
let packageSource = null;
let planControls = null;
let busy = false;
// The update on the details panel, and a hook that redraws its «В очередь» state when the queue changes.
let shownUpdate = null;
let refreshShownUpdate = null;
let windowsCandidates = null;
// Last saved Windows Update result: display only, never used for the queue, packages or update rules.
let cachedUpdates = null;
// When the Windows Update list on screen was fetched; null while it is cleared (a rescan, or nothing searched yet).
let lastUpdateCheck = null;
const cachedCandidates = new WeakSet();
// Microsoft Update Catalog results by device instance id: successful searches only, cleared on every rescan.
const catalogResults = new Map();
const catalogComparison = { newer: "Новее установленной", same: "Установлена", older: "Старее установленной" };
const relativeTime = new Intl.RelativeTimeFormat("ru", { numeric: "auto" });
let windowsSearchPartial = false;
let updateRules = new Map();
const updateChoices = new WeakMap();
let queueBatch = null;
let showHiddenUpdates = false;
let updateDevice = null;
let searchPending = false;
let searchCancelRequested = false;
let searchFromQueue = false;
let pendingPackage = null;
let nextPackageRequestId = 0;
let activePackageRequestId = null;
let packageRetry = null;
let stagedOfflineDrivers = [];
const packageCancelled = "Проверка пакета отменена.";
const packageFinishing = "Завершается предыдущая проверка пакета. Повторите попытку.";
const packageStale = "Результат проверки пакета изменился. Проверьте пакет повторно.";
let appDownloadActive = false;
let backupLibrary = null;
let backupAllRunning = false;
let backupAllCancelRequested = false;
let backupAllReport = null;
let recentDriverChanges = null;
let recentDriverChangesDirty = true;
const driverResultStorage = "driver-last-result-v1";
const restorePointStorage = "driver-restore-point";
let lastDriverResult = null;
let recoveryReturn = null;
const recoveryReaders = new WeakMap();
let preparedQueueItem = null;
const queuePlans = new Map();
const queueRows = new WeakMap();
let markedQueueRow;
let queueCandidateSource;
let queueCandidatesByKey = new Map();
let queueDraft = null;
const queueStorage = "driver-update-queue-v1";
const queueStates = { pending: "Ожидает проверки", installed: "Установлен", restart: "Требуется перезагрузка",
  review: "Требуется проверка", installing: "Установка выполняется", interrupted: "Установка была прервана" };
let driverQueue = loadDriverQueue(false);
let queueWritable = false;

const searchStartListener = window.__TAURI__?.event?.listen("update-search-started", () => {
  if (searchPending) setSearchCancel(false, false);
}).then(() => true, () => false) ?? Promise.resolve(false);

const packageStartListener = window.__TAURI__?.event?.listen("package-inspection-started", () => {
  if (pendingPackage && !pendingPackage.started) startPackageInspection(pendingPackage);
  if (queueDraft?.downloading && queueDraft.cancelled) invoke("cancel_package").catch(() => {});
}).then(() => true, () => false) ?? Promise.resolve(false);

window.__TAURI__?.event?.listen("operation-in-progress", () => {
  setStatus("inventory-status", "Дождитесь завершения текущей операции.", "warning");
  if (backupAllRunning) setStatus("library-status", "Дождитесь завершения копирования или остановите его.", "warning");
}).catch(() => {});

window.__TAURI__?.event?.listen("app-update-downloading", () => {
  appDownloadActive = true;
  setStatus("app-update-status", "Загрузка и проверка версии приложения…", "busy");
  updateActions();
}).catch(() => {});

window.__TAURI__?.event?.listen("app-update-download-failed", event => {
  appDownloadActive = false;
  showAppUpdateError(event.payload);
  updateActions();
}).catch(() => {});

const iconByClass = {
  DISPLAY: "\uE7F4", MONITOR: "\uE7F4", NET: "\uE968", MEDIA: "\uE8D6",
  AUDIOENDPOINT: "\uE8D6", DISKDRIVE: "\uEDA2", VOLUME: "\uEDA2",
  KEYBOARD: "\uE765", MOUSE: "\uE962", BLUETOOTH: "\uE702", USB: "\uE88E", USBDEVICE: "\uE88E",
  CAMERA: "\uE722", IMAGE: "\uE722", PRINTER: "\uE749", PRINTQUEUE: "\uE749", SYSTEM: "\uE7F8"
};
const driverTypes = {
  __proto__: null,
  display: "Драйвер графики", net: "Сетевой драйвер", media: "Звуковой драйвер",
  audioendpoint: "Звуковой драйвер", bluetooth: "Драйвер Bluetooth", usb: "Драйвер USB",
  usbdevice: "Драйвер USB", hidclass: "Драйвер устройства ввода", keyboard: "Драйвер клавиатуры",
  mouse: "Драйвер мыши", system: "Системный драйвер", softwarecomponent: "Компонент драйвера",
  extension: "Расширение драйвера", monitor: "Драйвер монитора", camera: "Драйвер камеры",
  image: "Драйвер камеры или сканера", printer: "Драйвер принтера", printqueue: "Драйвер принтера",
  hdc: "Драйвер контроллера дисков", scsiadapter: "Драйвер контроллера дисков", diskdrive: "Драйвер накопителя"
};
const genericDeviceNames = {
  __proto__: null,
  "high definition audio device": "Аудиоустройство HD Audio",
  "generic usb hub": "USB-концентратор",
  "generic superspeed usb hub": "Концентратор USB SuperSpeed",
  "microsoft basic display adapter": "Базовый видеоадаптер Microsoft",
  "hid-compliant mouse": "HID-мышь",
  "hid keyboard device": "HID-клавиатура"
};
const matchReasons = {
  hardwareid: "Точное совпадение по ИД оборудования",
  hardware: "Точное совпадение по ИД оборудования",
  compatibleid: "Совпадение по совместимому ИД",
  compatible: "Совпадение по совместимому ИД",
  windowsmatch: "Сопоставлено Windows"
};
const issueLabels = {
  invalidinf: "Ошибка чтения INF",
  firmware: "Пакет прошивки",
  missingcatalog: "Каталог CAT отсутствует",
  cataloguntrusted: "Подпись каталога не подтверждена",
  missingfile: "Файл из INF отсутствует в пакете",
  notincatalog: "Файл не подтверждён каталогом",
  unsupportedlayout: "Структура пакета не поддерживается для полной проверки",
  devicematchunavailable: "Сопоставление с устройствами недоступно"
};
const rollbackLabels = {
  no_current_package: "Текущий пакет не определён",
  inbox_available: "Встроенный драйвер из хранилища Windows",
  source_available: "Файлы текущего пакета доступны для резервного копирования",
  source_unavailable: "Файлы текущего пакета недоступны"
};
const blockerLabels = {
  ambiguous_inf: "Windows нашла несколько разделов INF для этого аппаратного ID.",
  package_unverified: "В пакете есть файлы, подлинность которых не подтверждена каталогом CAT.",
  compatible_id_only: "Пакет совпал только по совместимому ИД устройства.",
  no_current_package: "Не определён текущий пакет для отката.",
  source_unavailable: "Не найдены исходные файлы текущего пакета для резервного копирования.",
  backup_not_created: "Резервная копия текущего драйвера ещё не создана.",
  version_unknown: "Недостаточно данных для сравнения версий драйверов.",
  same_or_older_version: "Версия предлагаемого драйвера совпадает с текущей или предшествует ей.",
  class_mismatch: "Класс предлагаемого драйвера отличается от класса устройства.",
  class_unknown: "Недостаточно данных для проверки класса драйвера.",
  device_problem: "Windows сообщает о проблеме с устройством."
};
const driverActionLabels = {
  update: "Обновление драйвера", restore: "Восстановление драйвера", system_rollback: "Откат средствами Windows"
};
const driverOutcomeLabels = {
  started: ["Результат операции требует проверки", "warning"],
  cancelled: ["Отменено", ""],
  no_backup: ["Предыдущий драйвер не найден", "warning"],
  applied: ["Подтверждено Windows", "ok"],
  restart_required: ["Требуется перезагрузка Windows", "warning"],
  partial: ["Драйвер привязан. Состояние устройства требует проверки.", "warning"],
  unchanged: ["Windows оставила прежний драйвер", "warning"],
  failed: ["Windows не подтвердила операцию", "error"]
};

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

function parts(separator, ...values) {
  return [...new Set(values.filter(value => value != null && String(value).trim()))].join(separator);
}

function readable(value) {
  return value == null || String(value).trim() === "" ? "—" : value;
}

function dateOnly(value) {
  const parts = /^(\d{4})-(\d{2})-(\d{2})/.exec(String(value ?? ""));
  return parts ? [parts[3], parts[2], parts[1]].join(".") : value;
}

function keyOf(value) {
  return String(value ?? "").toLowerCase().replaceAll(/[^a-z]/g, "");
}

function shortName(value) {
  return String(value ?? "").replace(/\((?:r|tm)\)|[®™]/gi, "").replace(/\s+/gu, " ").trim();
}

function deviceName(value) {
  const name = shortName(value);
  return genericDeviceNames[name.toLowerCase()] ?? name;
}

function commonDeviceName(names) {
  const unique = new Set(names.map(deviceName).filter(Boolean));
  return unique.size === 1 ? unique.values().next().value : "";
}

function updateLabel(candidate) {
  const source = shortName(candidate.title);
  const segments = source.split(/\s+[-–—]\s+/u);
  const [publisher, category] = segments;
  const listedType = driverTypes[keyOf(category)];
  const type = driverTypes[keyOf(candidate.driverClass)] ?? listedType;
  // Windows Update titles may carry a date before the version ("Intel - System - 7/18/1968 12:00:00 AM - 10.1.1.44").
  const listedVersion = segments.slice(2).reverse().find(part => /^\d+(?:\.\d+){2,3}$/.test(part)) ?? "";
  return {
    title: commonDeviceName((candidate.matches ?? []).map(match => match.deviceName)) || type
      || (listedVersion ? category : source) || "Драйвер устройства",
    subtitle: parts(" • ", shortName(candidate.provider) || (listedType || listedVersion ? publisher : ""),
      candidate.version?.trim() || listedVersion || dateOnly(candidate.date)),
    icon: iconByClass[String(candidate.driverClass || category || "").toUpperCase()] || "\uE777",
    listedVersion
  };
}

function packageLabel(driver) {
  return commonDeviceName((driver.candidates ?? []).map(candidate => candidate.name)) || "Пакет драйвера";
}

function setStatus(id, text, tone = "") {
  const node = byId(id);
  node.textContent = text;
  node.dataset.tone = tone;
}

// The restore point the elevated child recorded (display only): [text, tone], or null when it is not a known record.
function restorePointText(point) {
  if (!point || typeof point !== "object") return null;
  const number = Number.isSafeInteger(point.sequence) ? point.sequence : null;
  const code = Number.isSafeInteger(point.code) ? point.code : null;
  switch (point.outcome) {
    case "created":
      return [number == null ? "Точка восстановления Windows создана." : `Точка восстановления Windows создана (№ ${number}).`, "ok"];
    case "skipped":
      return ["Windows не создала новую точку (по умолчанию не чаще одной за 24 часа)" +
        (number == null ? "." : `; последняя — № ${number}.`), ""];
    case "unconfirmed":
      return [number == null ? "Windows вернула точку восстановления, но проверить, новая ли она, не удалось."
        : `Windows вернула точку восстановления № ${number}, но проверить, новая ли она, не удалось.`, "warning"];
    case "off":
      return ["Точка восстановления не создана: защита системы Windows отключена.", "warning"];
    case "failed":
      return [code == null ? "Точка восстановления не создана." : `Точка восстановления не создана (код Windows ${code}).`, "warning"];
    case "timed_out":
      return ["Windows не успела создать точку восстановления за 10 минут. Изменение отменено.", "warning"];
    default:
      return ["Результат точки восстановления неизвестен.", "warning"];
  }
}

// What to say about the point of a finished change: its record, or that there is none although one was asked for.
function restorePointNote(asked, outcome, point) {
  return restorePointText(point) ??
    (asked && outcome !== "cancelled" ? ["Сведений о точке восстановления нет.", "warning"] : null);
}

function renderDriverResult() {
  const { action, outcome, device, previousVersion, selectedVersion, historySaved } = lastDriverResult;
  const [message, tone] = driverOutcomeLabels[outcome] ?? ["Результат неизвестен", "warning"];
  const versions = selectedVersion && ["applied", "partial"].includes(outcome)
    ? parts(" → ", previousVersion, selectedVersion)
    : parts(" · ", previousVersion && "До операции " + previousVersion,
      selectedVersion && "Выбрана версия " + selectedVersion);
  setStatus("driver-result-message", parts(" · ", driverActionLabels[action], message), tone);
  byId("driver-result-details").textContent = parts(" · ", device, versions,
    historySaved === false ? "Историю записать не удалось." : "",
    restorePointNote(lastDriverResult.restorePointAsked, outcome, lastDriverResult.restorePoint)?.[0],
    // apply_driver_update is only offered after a verified backup, so the line follows from the action alone.
    action === "update" ? "Источник для отката сохранён до установки." : "");
  byId("driver-result").hidden = false;
}

function saveDriverResult(result) {
  lastDriverResult = result;
  renderDriverResult();
  try {
    sessionStorage.setItem(driverResultStorage, JSON.stringify(result));
  } catch {
    // The result is still available in this page when session storage is disabled.
  }
}

function restoreDriverResult() {
  try {
    const result = JSON.parse(sessionStorage.getItem(driverResultStorage) ?? "null");
    if (!result || !Object.hasOwn(driverActionLabels, result.action) ||
        !Object.hasOwn(driverOutcomeLabels, result.outcome) ||
        typeof result.instanceId !== "string" || !result.instanceId ||
        typeof result.device !== "string" ||
        (result.historyId != null && !/^[\da-f]{32}$/i.test(result.historyId)) ||
        [result.previousVersion, result.selectedVersion].some(value => value != null && typeof value !== "string")) return;
    lastDriverResult = result;
  } catch {
    return;
  }
  renderDriverResult();
}

function updateDriverResultFromHistory(instanceId, entry) {
  const result = lastDriverResult;
  if (!result?.historyId || result.historyId !== entry.historyId ||
      result.instanceId.toUpperCase() !== instanceId.toUpperCase() || result.action !== entry.action ||
      entry.outcome === "started") return;
  Object.assign(result, {
    outcome: entry.outcome, historySaved: true,
    previousVersion: entry.previousVersion || result.previousVersion,
    selectedVersion: entry.selectedVersion || result.selectedVersion,
    restorePoint: entry.restorePoint ?? result.restorePoint
  });
  saveDriverResult(result);
}

function appendFields(parent, fields) {
  const list = element("dl");
  for (const [name, value] of fields) {
    const field = element("div", "field");
    field.append(element("dt", "", name), element("dd", "", readable(value)));
    list.append(field);
  }
  parent.append(list);
}

function detailGroup(parent, heading) {
  const section = element("section", "detail-group");
  section.append(element("h3", "", heading));
  parent.append(section);
  return section;
}

function appendMatches(parent, matches, emptyMessage = "Совпадений с устройствами из списка нет.") {
  const section = detailGroup(parent, "Совпадения с устройствами");
  const devices = new Map();
  for (const match of matches) {
    const key = match.instanceId?.toLowerCase() || match.deviceName;
    if (!devices.has(key)) devices.set(key, { name: match.deviceName, id: match.instanceId, reasons: new Set() });
    const reason = matchReasons[keyOf(match.kind)] ?? "Совпадение";
    devices.get(key).reasons.add(parts(" • ", reason, match.hardwareIdentifier));
  }
  if (!devices.size) {
    section.append(element("p", "label", emptyMessage));
    return;
  }
  for (const device of devices.values()) {
    const item = element("div", "detail-item");
    appendFields(item, [[device.name || "Устройство", parts("\n", ...device.reasons, device.id)]]);
    section.append(item);
  }
}

// The compact layout (styles.css, same query) shows one side of a list/detail split at a time: split.dataset.view is "list" or "details".
// shortcut: in the compact view a finished package check shows the INF list; its report opens with Enter or a click, so open it automatically after a queue-driven check if users miss it.
const compactView = matchMedia("(max-width: 900px)");

// Focuses target; in the compact layout first shows the side of its split that holds it, so focus never lands on a hidden element.
function focusAt(target, options) {
  const split = target.closest(".split") ?? target.closest('[role="tabpanel"]')?.querySelector(".split");
  if (split) split.dataset.view = target.closest(".detail-card") ? "details" : "list";
  target.focus(options);
}

function resultList(prefix, describe, show, cacheRows = false) {
  const list = byId(prefix + "-list");
  const empty = byId(prefix + "-empty");
  const split = list.closest(".split");
  const back = element("button", "button secondary back-to-list", "Назад");
  back.id = prefix + "-back";
  back.type = "button";
  back.dataset.icon = "\uE72B";
  back.setAttribute("aria-label", "Назад к списку");
  back.title = "Назад к списку (Esc)";
  back.setAttribute("aria-keyshortcuts", "Escape");
  split.querySelector(".detail-card").prepend(back);
  let rows = [];
  let buttons = [];
  let selected = -1;
  let shown;
  let source;
  let cachedRows = new Map();

  function mark(row, active) {
    if (!row) return;
    row.tabIndex = active ? 0 : -1;
    row.setAttribute("aria-selected", String(active));
  }

  function choose(index, focus = false) {
    if (!rows.length) {
      show(null);
      shown = null;
      return;
    }
    if (selected !== index) {
      mark(buttons[selected], false);
      selected = index;
      mark(buttons[index], true);
    }
    if (focus) buttons[index].focus();
    if (!cacheRows || rows[index] !== shown) {
      shown = rows[index];
      show(shown);
    }
  }

  function showDetails() {
    split.dataset.view = "details";
    if (compactView.matches) back.focus();
  }

  function showList(focusRow = true) {
    split.dataset.view = "list";
    if (focusRow && compactView.matches) buttons[selected]?.focus({ preventScroll: true });
  }

  back.addEventListener("click", () => showList());
  // A click or Enter opens the details in the compact layout; the check box of a batch row only toggles. Arrow keys never open.
  list.addEventListener("click", event => {
    const index = buttons.indexOf(event.target.closest(".row"));
    if (index < 0) return;
    choose(index);
    if (compactView.matches && !event.target.closest(".row-check")) showDetails();
  });
  list.addEventListener("keydown", event => {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key) || !rows.length) return;
    event.preventDefault();
    const forward = Math.min(selected + 1, rows.length - 1);
    const back = Math.max(selected - 1, 0);
    const index = { ArrowDown: forward, ArrowUp: back, Home: 0, End: rows.length - 1 }[event.key];
    choose(index, true);
  });

  return {
    showDetails,
    showList,
    set(items, message, selection = items.indexOf(rows[selected]), all = items) {
      const hadFocus = list.contains(document.activeElement);
      // The empty text and the search field are in the list view; focus that was in the details moves there too.
      const leavesDetails = !items.length && compactView.matches && split.querySelector(".detail-card").contains(document.activeElement);
      if (!items.length) split.dataset.view = "list";
      mark(buttons[selected], false);
      selected = -1;
      if (!cacheRows || source !== all) {
        cachedRows = new Map();
        const fragment = document.createDocumentFragment();
        const visible = new Set(items);
        for (const item of all) {
          const data = describe(item);
          const button = element("button", "row");
          button.type = "button";
          button.setAttribute("role", "option");
          mark(button, false);
          button.hidden = !visible.has(item);
          if (data.icon) {
            const icon = element("span", "tile", data.icon);
            icon.setAttribute("aria-hidden", "true");
            button.append(icon);
          }
          const body = element("span", "body");
          body.append(element("strong", "", data.title), element("span", "label", data.subtitle));
          button.append(body);
          if (data.badge) button.append(element("span", data.warning ? "badge warning" : "badge", data.badge));
          if (data.trailing) button.append(element("span", "trailing", data.trailing));
          // checked: true/false draws a checkbox glyph and aria-checked; null (not eligible) and undefined draw none.
          if (data.checked != null) {
            button.setAttribute("aria-checked", String(data.checked));
            const check = element("span", "row-check", data.checked ? "\uE73A" : "\uE739");
            check.setAttribute("aria-hidden", "true");
            button.append(check);
          } else if (data.mark === "chevron") {
            const chevron = element("span", "row-mark", "\uE76C");
            chevron.setAttribute("aria-hidden", "true");
            button.append(chevron);
          }
          cachedRows.set(item, button);
          fragment.append(button);
        }
        list.replaceChildren(fragment);
        source = cacheRows ? all : undefined;
      } else {
        const visible = new Set(items);
        for (const item of rows) if (!visible.has(item)) cachedRows.get(item).hidden = true;
        for (const item of items) {
          const row = cachedRows.get(item);
          if (row.hidden) row.hidden = false;
        }
      }
      rows = items;
      buttons = items.map(item => cachedRows.get(item));
      list.hidden = items.length === 0;
      empty.hidden = items.length > 0;
      empty.textContent = message;
      choose(Math.max(0, Math.min(selection, items.length - 1)), hadFocus);
      if ((hadFocus || leavesDetails) && !items.length) {
        // A card-local lookup is not enough: the search field now sits in the toolbar of the same panel, and a hidden section can hold an enabled one.
        const filter = [...list.closest('[role="tabpanel"]').querySelectorAll('input[type="search"]:enabled')]
          .find(input => !input.closest("[hidden]"));
        if (filter) filter.focus();
        else {
          empty.tabIndex = -1;
          empty.focus();
        }
      }
    }
  };
}

function deviceStatus(device) {
  if (!device.isPresent) return "Не подключено";
  if (device.problemCode === 22) return "Отключено";
  if (device.problemCode === 28) return "Драйвер отсутствует";
  return device.problemCode > 0 ? "Код " + device.problemCode : "";
}

const deviceResults = resultList("device", device => ({
  title: deviceName(device.name),
  // shortcut: rows show the driver-type label (driverTypes), not Windows' localized class name ("Сетевые адаптеры"); read SetupDiGetClassDescription in inventory.rs if the owner wants the mockup's names.
  subtitle: driverTypes[keyOf(device.className)] ?? device.className,
  trailing: device.driverVersion,
  icon: iconByClass[device.className?.toUpperCase()] || "\uE950",
  badge: deviceStatus(device),
  warning: device.isPresent && device.problemCode > 0
}), device => {
  const details = byId("device-details");
  details.replaceChildren();
  details.scrollTop = 0;
  selectedDeviceId = device?.instanceId ?? null;
  const catalog = byId("open-catalog");
  const hardwareId = device?.hardwareIds?.find(id => id?.trim());
  catalog.hidden = !hardwareId;
  catalog.textContent = device && missingDriver(device) ? "Найти драйвер" : "Найти в каталоге Microsoft";
  catalog.title = hardwareId ? "Найти драйверы в каталоге Microsoft по ИД оборудования " + hardwareId +
    ". ИД оборудования отправляется на сайт Microsoft." : "";
  updateDeviceAction();
  if (!device) {
    details.append(element("p", "empty", "Выберите устройство в списке"));
    return;
  }
  const hero = element("div", "detail-hero");
  const tile = element("span", "tile", iconByClass[device.className?.toUpperCase()] || "\uE950");
  tile.setAttribute("aria-hidden", "true");
  const heading = element("div", "");
  heading.append(element("h3", "detail-title", deviceName(device.name)),
    element("p", "label", driverTypes[keyOf(device.className)] ?? device.className));
  if (deviceStatus(device)) {
    const state = element("p", "status", deviceStatus(device));
    if (device.isPresent && device.problemCode > 0) state.dataset.tone = "warning";
    heading.append(state);
  }
  hero.append(tile, heading);
  details.append(hero);
  const driverGroup = detailGroup(details, "Драйвер");
  driverGroup.classList.add("facts");
  appendFields(driverGroup, [
    ["Поставщик", device.driverProvider], ["Версия", device.driverVersion],
    ["Дата", dateOnly(device.driverDate)], ["Файл INF", device.driverInfPath]
  ]);
  if (catalogResults.has(device.instanceId)) {
    driverGroup.after(renderCatalogResults(device, { search: catalogResults.get(device.instanceId) }));
  }
  const deviceGroup = detailGroup(details, "Устройство");
  deviceGroup.classList.add("facts");
  appendFields(deviceGroup, [
    ["Состояние", deviceStatus(device) || (device.problemCode === 0 ? "Подключено" : "Подключено, код состояния недоступен")],
    ["Производитель", device.manufacturer], ["Класс", device.className],
    ["Служба", device.service], ["GUID класса", device.classGuid],
    ...(deviceName(device.name) !== device.name ? [["Название в Windows", device.name]] : [])
  ]);
  appendBackupHistory(details, device.instanceId, device);
  if (device.hardwareIds?.some(id => /^(?:PCI\\VEN_|USB\\VID_)/i.test(id))) {
    const profile = element("button", "button", "Сохранить профиль устройства");
    profile.type = "button";
    profile.dataset.driverAction = "";
    profile.disabled = busy;
    details.append(profile);
    profile.addEventListener("click", () => operation(async () => {
      const saved = await invoke("export_device_profile", { instanceId: device.instanceId });
      if (saved) {
        setStatus("inventory-status", "Профиль сохранён для поиска пакета на другом ПК.", "ok");
      }
    }, error => setStatus("inventory-status",
      parts(" ", "Не удалось сохранить профиль устройства.", errorDetails(error)), "error")));
  }
  appendDriverHistory(details, device.instanceId);
  const identifiers = element("details", "detail-group device-identifiers");
  identifiers.append(element("summary", "", "Идентификаторы устройства"));
  identifiers.addEventListener("toggle", () => {
    if (!identifiers.open || identifiers.querySelector("dl")) return;
    appendFields(identifiers, [
      ["Экземпляр устройства", device.instanceId], ["Родительский экземпляр", device.parentInstanceId],
      ["ИД оборудования", (device.hardwareIds ?? []).join("\n")],
      ["Совместимые ИД", (device.compatibleIds ?? []).join("\n")]
    ]);
  });
  details.append(identifiers);
}, true);

function appendBackupHistory(parent, instanceId, device) {
  const section = detailGroup(parent, device ? "Восстановление драйвера" : "Резервные копии");
  section.id = device ? "device-recovery" : "missing-device-recovery";
  section.firstElementChild.id = section.id + "-title";
  section.setAttribute("aria-labelledby", section.firstElementChild.id);
  section.tabIndex = -1;
  const button = element("button", "button", "Показать сохранённые копии");
  button.type = "button";
  button.dataset.driverAction = "";
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const results = element("div");
  if (device?.isPresent && device.driverInfPath && device.driverVersion) {
    const system = element("div", "recovery-option");
    system.append(element("p", "label", "Windows сама выбирает предыдущий драйвер из своего хранилища."));
    section.append(system);
    appendDriverChangeAction(system, {
      instanceId,
      currentInf: device.driverInfPath,
      currentVersion: device.driverVersion
    }, "rollback_driver_with_windows", () => { if (button.isConnected) button.click(); });
  }
  const saved = element("div", "recovery-option");
  saved.append(button, status, results);
  section.append(saved);
  button.disabled = busy;

  bindRecoveryReader(section, button, async () => {
    results.replaceChildren();
    setBackupStatus(status, "Чтение сохранённых копий…", "busy");
    const backups = await invoke("list_driver_backups", { instanceId });
    if (!section.isConnected) return;
    setBackupStatus(status, backups.length ? "" : "Для этого устройства нет сохранённых копий.");
    for (const backup of backups) {
      const item = element("div", "detail-item");
      results.append(item);
      appendBackupFields(item, backup);
      if (device?.isPresent) {
        appendBackupVerification(item, {
          directory: backup.directory, expectedSha256: backup.sha256, instanceId
        }, () => item.isConnected, device, undefined, backup.inbox);
      }
    }
  }, error => setBackupStatus(status,
    parts(" ", "Не удалось прочитать список резервных копий.", errorDetails(error)), "error"));
}

function bindRecoveryReader(section, button, load, onError) {
  const reader = {
    requested: false,
    onError,
    async read() {
      reader.requested = true;
      await load();
    }
  };
  recoveryReaders.set(section, reader);
  button.addEventListener("click", () => operation(reader.read, onError));
}

function appendBackupFields(parent, backup) {
  appendFields(parent, [
    ["Драйвер", parts(" • ", backup.driverVersion, backup.publishedInf)],
    ["Создана", backupDate(backup.createdAt)],
    backup.inbox ? ["Источник", "Хранилище Windows"] : ["Файлов", numberFormat.format(backup.fileCount)],
    ["Размер", backupSize(backup) || "Не удалось определить"],
    ["SHA-256 манифеста", backup.sha256]
  ]);
}

function backupDevice(backup) {
  return devicesById.get(backup.instanceId.toUpperCase());
}

const backupResults = resultList("backup", backup => {
  const device = backupDevice(backup);
  return {
    title: deviceName(device?.name) || "Устройство вне списка",
    subtitle: parts(" • ", backup.publishedInf, backupDate(backup.createdAt), backupSize(backup)),
    trailing: backup.driverVersion,
    icon: "\uE8B7",
    badge: device?.isPresent ? "" : "Не подключено"
  };
}, backup => {
  const details = byId("backup-details");
  details.replaceChildren();
  details.scrollTop = 0;
  if (!backup) {
    details.append(element("p", "empty", "Выберите резервную копию"));
    return;
  }
  const device = backupDevice(backup);
  const hero = element("div", "detail-hero");
  const tile = element("span", "tile", "\uE8B7");
  tile.setAttribute("aria-hidden", "true");
  const heading = element("div", "");
  heading.append(element("h3", "detail-title", deviceName(device?.name) || "Устройство вне списка"));
  hero.append(tile, heading);
  const facts = element("div", "facts");
  details.append(hero, facts);
  appendBackupFields(facts, backup);
  appendFields(facts, [["Экземпляр устройства", backup.instanceId]]);
  if (!device?.isPresent) {
    details.append(element("p", "status", inventory
      ? "Подключите устройство и обновите список устройств, чтобы проверить совместимость."
      : "Обновите список устройств, чтобы проверить наличие нужного устройства."), backupDeleteButton(backup));
    return;
  }
  const verification = element("div", "");
  details.append(verification);
  appendBackupVerification(verification, {
    directory: backup.directory, expectedSha256: backup.sha256, instanceId: backup.instanceId
  }, () => verification.isConnected, device, undefined, backup.inbox);
  details.append(backupDeleteButton(backup));
});

function filterBackupLibrary() {
  const query = backupFilter.value.trim().toLocaleLowerCase("ru");
  const reset = byId("reset-backup-filters");
  const focusedReset = reset === document.activeElement;
  reset.hidden = !query;
  if (focusedReset && reset.hidden) backupFilter.focus();
  const visible = (backupLibrary ?? []).filter(backup => {
    if (!query) return true;
    const name = backupDevice(backup)?.name;
    return [name, deviceName(name), backup.instanceId, backup.publishedInf, backup.driverVersion]
      .some(value => value?.toLocaleLowerCase("ru").includes(query));
  });
  const known = visible.filter(backup => backup.sizeBytes != null);
  const total = known.length ? (known.length < visible.length ? "не менее " : "") +
    formatSize(known.reduce((sum, backup) => sum + backup.sizeBytes, 0)) : "";
  byId("backup-count").textContent = backupLibrary ? parts(" · ", numberFormat.format(visible.length), total) : "";
  backupResults.set(visible, backupLibrary?.length ? "По запросу ничего не найдено."
    : backupLibrary ? "Резервных копий пока нет." : "Здесь появятся сохранённые копии.");
}

function loadBackupLibrary() {
  return operation(async () => {
    setStatus("library-status", "Чтение сохранённых копий…", "busy");
    backupLibrary = await invoke("list_driver_backups", { instanceId: null });
    filterBackupLibrary();
    setStatus("library-status", "");
  }, error => setStatus("library-status", parts(" ", "Не удалось прочитать список копий.", errorDetails(error)), "error"));
}

// Deleting one backup copy. Self-contained (own state, dialog and refresh) so the library moves as one block in the 1.5.0 redesign.
let pendingBackupDelete = null;

function backupSize(backup) {
  return backup.sizeBytes == null ? "" : formatSize(backup.sizeBytes);
}

function sameBackupDevice(left, right) {
  return left.instanceId.toUpperCase() === right.instanceId.toUpperCase();
}

// Mirrors the backend order (newest first, ties by directory); the backend decides on its own and refuses a wrong `newest`.
function isNewestBackup(backup) {
  const time = item => Date.parse(item.createdAt);
  return !(backupLibrary ?? []).some(other => other !== backup && sameBackupDevice(other, backup) &&
    (time(other) > time(backup) || (time(other) === time(backup) && other.directory < backup.directory)));
}

function backupDeleteButton(backup) {
  const button = element("button", "button danger", "Удалить копию");
  button.type = "button";
  button.dataset.driverAction = "";
  button.disabled = busy;
  button.addEventListener("click", () => askDeleteBackup(backup, button));
  return button;
}

function askDeleteBackup(backup, opener) {
  if (busy) return;
  const same = (backupLibrary ?? []).filter(other => sameBackupDevice(other, backup)).length;
  const newest = isNewestBackup(backup);
  const size = backupSize(backup);
  const name = deviceName(backupDevice(backup)?.name) || "Устройство вне списка";
  byId("backup-delete-text").textContent = "«" + name + "», драйвер " + parts(" • ", backup.driverVersion, backup.publishedInf) +
    ". " + (size ? "Освободится " + size + ". " : "") + "Удалённую копию нельзя вернуть.";
  const warning = byId("backup-delete-warning");
  warning.textContent = same <= 1
    ? "Это единственная копия для этого устройства: вернуть этот драйвер из приложения будет нельзя."
    : newest ? "Это самая новая копия для этого устройства. Останутся только более старые копии." : "";
  warning.hidden = !warning.textContent;
  pendingBackupDelete = { backup, newest, opener };
  byId("backup-delete-dialog").showModal();
}

function focusBackupList() {
  const list = byId("backup-list");
  focusAt(list.hidden ? backupFilter : list.querySelector('[aria-selected="true"]') ?? backupFilter);
}

// Device panels that already show their saved copies read them again, so a deleted copy does not stay offered there.
async function refreshRecoveryLists() {
  for (const section of document.querySelectorAll("#device-recovery, #missing-device-recovery")) {
    const reader = recoveryReaders.get(section);
    if (reader?.requested) await reader.read().catch(reader.onError);
  }
}

function confirmBackupDelete() {
  if (!pendingBackupDelete) return;
  if (busy) {
    const warning = byId("backup-delete-warning");
    warning.textContent = "Дождитесь завершения текущей операции.";
    warning.hidden = false;
    return;
  }
  const { backup, newest } = pendingBackupDelete;
  byId("backup-delete-dialog").close();
  const failed = error => setStatus("library-status", parts(" ", "Не удалось удалить копию.", errorDetails(error)), "error");
  return operation(async () => {
    setStatus("library-status", "Удаление копии…", "busy");
    try {
      const complete = await invoke("delete_driver_backup", {
        directory: backup.directory, expectedSha256: backup.sha256 ?? null, instanceId: backup.instanceId, newest
      });
      backupLibrary = backupLibrary.filter(item => item.directory !== backup.directory);
      filterBackupLibrary();
      const size = backupSize(backup);
      if (complete) setStatus("library-status", "Копия удалена." + (size ? " Освобождено " + size + "." : ""), "ok");
      else setStatus("library-status", "Копия удалена из списка, но часть файлов занята другой программой; " +
        "они будут удалены при одном из следующих запусков.", "warning");
    } catch (error) {
      failed(error);
      try {
        backupLibrary = await invoke("list_driver_backups", { instanceId: null });
        filterBackupLibrary();
      } catch {
        // The first message stays; the list is refreshed by the next "Обновить список".
      }
    }
    await refreshRecoveryLists();
  }, failed).then(focusBackupList);
}

// "Save all drivers": one backend call copies every third-party driver, one row per device. Self-contained: own state, container and render.
const backupAllOutcomes = {
  saved: ["Сохранено", "ok"],
  already_saved: ["Копия уже есть", "ok"],
  too_large: ["Слишком большой пакет", "warning"],
  no_space: ["Недостаточно места на диске", "warning"],
  failed: ["Не сохранено", "error"]
};

function renderBackupAllReport(report) {
  const list = byId("backup-all-list");
  list.replaceChildren();
  for (const item of report.items) {
    const [label, tone] = backupAllOutcomes[item.outcome] ?? ["Результат неизвестен", "warning"];
    const row = element("li", "detail-item");
    const header = element("div", "tools");
    const status = element("span", "status", label);
    status.dataset.tone = tone;
    header.append(element("strong", "", deviceName(item.deviceName)), status);
    row.append(header, element("p", "label", parts(" • ", item.provider, item.publishedInf, item.driverVersion)));
    if (item.detail) row.append(element("p", "label", item.detail));
    list.append(row);
  }
  byId("backup-all-count").textContent = numberFormat.format(report.items.length);
  byId("backup-all-result").hidden = false;
}

function backupAllSummary(report) {
  const count = outcome => report.items.filter(item => item.outcome === outcome).length;
  const already = count("already_saved");
  const saved = count("saved") + already;
  const bad = count("failed") + count("too_large") + count("no_space");
  if (!report.items.length && !report.cancelled) {
    return [parts(" ", "Сторонних драйверов у подключённых устройств нет.",
      report.skippedInbox ? "Встроенные драйверы Windows не копируются (" + report.skippedInbox + ")." : ""), "ok"];
  }
  return [parts(" ",
    report.cancelled ? "Копирование остановлено." : "",
    "Сохранено " + saved + " из " + report.total + ".",
    already ? "Из них уже были: " + already + "." : "",
    bad ? "Не сохранено: " + bad + "." : "",
    ...report.items.filter(item => item.outcome === "too_large")
      .map(item => "«" + deviceName(item.deviceName) + "»: " + item.detail),
    report.skippedInbox ? "Встроенные драйверы Windows не копируются (" + report.skippedInbox + ")." : ""),
  bad || report.cancelled ? "warning" : "ok"];
}

function setBackupAllRunning(running) {
  backupAllRunning = running;
  byId("cancel-backup-all").hidden = !running;
  byId("cancel-backup-all").removeAttribute("aria-disabled");
  byId("backup-all-progress").hidden = !running;
  byId("backup-all-progress").removeAttribute("value");
}

function backupAllDrivers() {
  return operation(async () => {
    const Channel = window.__TAURI__?.core?.Channel;
    if (!Channel) throw new Error("Запустите приложение в Tauri.");
    setRecoveryView(false);
    backupAllReport = null;
    byId("backup-all-result").hidden = true;
    backupAllCancelRequested = false;
    setBackupAllRunning(true);
    setStatus("library-status", "Подготовка списка драйверов…", "busy");
    try {
      const onProgress = new Channel();
      onProgress.onmessage = ({ done, total, current }) => {
        if (backupAllCancelRequested) return;
        const progress = byId("backup-all-progress");
        progress.max = total;
        progress.value = done;
        setStatus("library-status", "Копирование " + (done + 1) + " из " + total + ": " + deviceName(current), "busy");
      };
      const report = await invoke("backup_all_drivers", { onProgress });
      backupAllReport = report;
      renderBackupAllReport(report);
      let [text, tone] = backupAllSummary(report);
      try {
        backupLibrary = await invoke("list_driver_backups", { instanceId: null });
        filterBackupLibrary();
      } catch (error) {
        text = parts(" ", text, "Не удалось обновить список копий.", errorDetails(error));
        tone = "warning";
      }
      setStatus("library-status", text, tone);
    } finally {
      setBackupAllRunning(false);
    }
  }, error => setStatus("library-status", parts(" ", "Не удалось сохранить драйверы.", errorDetails(error)), "error"));
}

async function cancelBackupAll() {
  if (!backupAllRunning || backupAllCancelRequested) return;
  backupAllCancelRequested = true;
  byId("cancel-backup-all").setAttribute("aria-disabled", "true");
  setStatus("library-status", "Остановка копирования…", "busy");
  try {
    await invoke("cancel_backup_all");
  } catch (error) {
    backupAllCancelRequested = false;
    byId("cancel-backup-all").removeAttribute("aria-disabled");
    setStatus("library-status", parts(" ", "Не удалось остановить копирование.", errorDetails(error)), "error");
  }
}

function filterRecentDriverChanges() {
  const list = byId("recent-change-list");
  const filter = byId("recent-change-filter");
  const query = filter.value.trim().toLocaleLowerCase("ru");
  const attentionOnly = byId("recent-change-attention").checked;
  const reset = byId("reset-journal-filters");
  const focusedReset = reset === document.activeElement;
  reset.hidden = !query && !attentionOnly;
  if (focusedReset && reset.hidden) filter.focus({ preventScroll: true });
  const attention = ["started", "restart_required", "partial", "failed", "unchanged", "no_backup"];
  const queueNames = new Map(driverQueue.map(item => [item.instanceId.toUpperCase(), item.device]));
  const focused = list.contains(document.activeElement) && document.activeElement.dataset.recentChangeOpen;
  const scrollTop = list.scrollTop;
  let replacement;
  list.replaceChildren();
  for (const change of recentDriverChanges ?? []) {
    if (attentionOnly && !attention.includes(change.outcome)) continue;
    const id = change.instanceId?.toUpperCase();
    const name = deviceName(devicesById.get(id)?.name) || queueNames.get(id) ||
      (id && lastDriverResult?.instanceId.toUpperCase() === id ? lastDriverResult.device : "") ||
      "Устройство вне списка";
    const [outcome, tone] = driverOutcomeLabels[change.outcome] ?? ["Результат неизвестен", "warning"];
    if (query && ![name, change.instanceId, change.previousVersion, change.selectedVersion]
      .some(value => value?.toLocaleLowerCase("ru").includes(query))) continue;
    const row = element("li", "detail-item");
    const header = element("div", "tools");
    const status = element("span", "status", outcome);
    status.dataset.tone = tone;
    header.append(element("strong", "", name), status);
    row.append(header, element("p", "label", parts(" · ", driverActionLabels[change.action],
      parts(" → ", change.previousVersion, change.selectedVersion), backupDate(change.time))));
    if (change.instanceId && change.historyId) {
      const open = element("button", "button", "Открыть запись");
      open.type = "button";
      open.dataset.recentChangeOpen = JSON.stringify([id, change.historyId]);
      if (busy) open.setAttribute("aria-disabled", "true");
      open.setAttribute("aria-label", parts(" · ", "Открыть запись", name, backupDate(change.time)));
      open.addEventListener("click", () => {
        if (!busy) openDeviceRecovery(change.instanceId, open, { history: true, historyId: change.historyId, name });
      });
      if (open.dataset.recentChangeOpen === focused) replacement = open;
      row.append(open);
    }
    list.append(row);
  }
  const empty = byId("recent-change-empty");
  empty.hidden = !!list.childElementCount || !recentDriverChanges;
  empty.textContent = recentDriverChanges?.length ? "По заданным условиям записей нет." : "Операций пока нет.";
  if (focused && recentDriverChangesVisible()) (replacement ?? filter).focus({ preventScroll: true });
  list.scrollTop = scrollTop;
}

function recentDriverChangesVisible() {
  return !byId("backups").hidden && !byId("recent-driver-changes").hidden;
}

function refreshRecentDriverChanges() {
  if (recentDriverChangesDirty && recentDriverChangesVisible() && !busy) loadRecentDriverChanges();
}

async function readRecentDriverChanges() {
  recentDriverChangesDirty = true;
  setStatus("library-status", "Чтение журнала операций…", "busy");
  const changes = await invoke("list_recent_driver_changes", {
    knownInstanceIds: driverQueue.map(item => item.instanceId)
  });
  if (byId("recent-driver-changes").hidden) return;
  setStatus("library-status", "");
  if (!recentDriverChangesVisible()) return;
  recentDriverChanges = changes;
  recentDriverChangesDirty = false;
  filterRecentDriverChanges();
}

function loadRecentDriverChanges() {
  return operation(readRecentDriverChanges, error => {
    if (!byId("recent-driver-changes").hidden) {
      setStatus("library-status", parts(" ", "Не удалось прочитать журнал операций.", errorDetails(error)), "error");
    }
  });
}

function setRecoveryView(showHistory) {
  byId("backup-library").hidden = showHistory;
  byId("backup-all-result").hidden = showHistory || !backupAllReport;
  byId("recent-driver-changes").hidden = !showHistory;
  byId("show-backup-library").setAttribute("aria-pressed", String(!showHistory));
  byId("show-recent-changes").setAttribute("aria-pressed", String(showHistory));
}

function showRecoveryLibrary(showHistory) {
  setRecoveryView(showHistory);
  setStatus("library-status", "");
  if (showHistory) refreshRecentDriverChanges();
  if (!showHistory && !backupLibrary) loadBackupLibrary();
}

function appendDriverHistory(parent, instanceId, sectionId = "device-history") {
  const section = detailGroup(parent, "История драйверов");
  section.id = sectionId;
  section.tabIndex = -1;
  section.firstElementChild.id = section.id + "-title";
  section.setAttribute("aria-labelledby", section.firstElementChild.id);
  const show = element("button", "button", "Показать историю изменений");
  show.type = "button";
  show.dataset.driverAction = "";
  show.disabled = busy;
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const results = element("div");
  section.append(show, status, results);
  bindRecoveryReader(section, show, async () => {
    const visit = recoveryReturn;
    setBackupStatus(status, "Чтение истории…", "busy");
    results.replaceChildren();
    recentDriverChangesDirty = true;
    const history = await invoke("list_driver_changes", { instanceId });
    if (!section.isConnected) return;
    setBackupStatus(status, history.length ? "" : "Для этого устройства пока нет записей.");
    for (const entry of history) {
      const item = element("div", "detail-item");
      const [text, tone] = entry.pending && entry.outcome === "restart_required"
        ? ["После перезагрузки приложение проверит текущий драйвер", "warning"]
        : driverOutcomeLabels[entry.outcome] ?? ["Результат неизвестен", "warning"];
      const badge = element("p", "status", text);
      badge.dataset.tone = tone;
      appendFields(item, [
        [driverActionLabels[entry.action] ?? "Изменение драйвера", parts(" → ", entry.previousVersion, entry.selectedVersion)],
        ["Когда", backupDate(entry.time)],
        ...(entry.confirmedAt ? [["Подтверждено", backupDate(entry.confirmedAt)]] : []),
        ...(restorePointText(entry.restorePoint) ? [["Точка восстановления", restorePointText(entry.restorePoint)[0]]] : [])
      ]);
      item.append(badge);
      results.append(item);
      if (visit && recoveryReturn === visit && instanceId.toUpperCase() === visit.instanceId.toUpperCase() &&
          visit.historyId && entry.historyId === visit.historyId) {
        item.setAttribute("aria-current", "true");
      }
      updateDriverResultFromHistory(instanceId, entry);
    }
    if (recoveryReturn === visit && document.activeElement === section) {
      results.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" });
    }
  }, error => setBackupStatus(status,
    parts(" ", "Не удалось прочитать историю.", errorDetails(error)), "error"));
}

function backupDate(value) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : timeFormat.format(date);
}

// "сегодня в 14:32", "вчера в 09:05", else the short date and time. Calendar days are compared in local time.
// shortcut: "сегодня"/"вчера" are computed when the line is rendered and go stale across midnight until the next render; re-render on a timer if anyone notices.
function checkTime(date, now = new Date()) {
  const day = value => new Date(value.getFullYear(), value.getMonth(), value.getDate());
  const days = Math.round((day(now) - day(date)) / 864e5);
  return days === 0 ? "сегодня в " + clockFormat.format(date)
    : days === 1 ? "вчера в " + clockFormat.format(date) : timeFormat.format(date);
}

function setBackupStatus(node, text, tone = "") {
  node.textContent = text;
  node.dataset.tone = tone;
}

const missingDriver = device => device.isPresent && device.problemCode === 28;
// Connected devices without a driver first, then the other connected ones, then the disconnected ones.
const deviceOrder = (a, b) => Number(missingDriver(b)) - Number(missingDriver(a)) || Number(b.isPresent) - Number(a.isPresent) ||
  ru.compare(a.name, b.name) || ru.compare(a.instanceId, b.instanceId);

function filterDevices() {
  if (!inventory || !deviceHistoryView.hidden) return;
  deviceListDirty = false;
  const query = deviceFilter.value.trim().toLocaleLowerCase("ru");
  const state = deviceState.value;
  const focusedReset = resetDeviceFilters === document.activeElement;
  resetDeviceFilters.hidden = !query && state === "all";
  if (focusedReset && resetDeviceFilters.hidden) deviceFilter.focus();
  const visible = devices.filter(device => {
    if (state === "problems" && !(device.isPresent && device.problemCode > 0)) return false;
    if (state === "connected" && !device.isPresent) return false;
    if (state === "disconnected" && device.isPresent) return false;
    if (!query) return true;
    let fields = deviceSearchFields.get(device);
    if (!fields) {
      fields = [device.name, deviceName(device.name), driverTypes[keyOf(device.className)], device.className,
        device.manufacturer, device.driverProvider, device.driverVersion, device.driverInfPath, device.instanceId,
        device.service, ...(device.hardwareIds ?? []), ...(device.compatibleIds ?? [])]
        .filter(Boolean).map(value => value.toLocaleLowerCase("ru"));
      deviceSearchFields.set(device, fields);
    }
    return fields.some(value => value.includes(query));
  });
  byId("device-count").textContent = visible.length === devices.length
    ? numberFormat.format(devices.length)
    : numberFormat.format(visible.length) + " из " + numberFormat.format(devices.length);
  const message = devices.length ? "Ничего не найдено по выбранным условиям" : "Список устройств пуст";
  deviceResults.set(visible, message, visible.findIndex(device => device.instanceId === selectedDeviceId), devices);
}

const updateAutoSelectionLabels = {
  windows_policy: "По настройкам Windows",
  if_downloaded: "После полной загрузки",
  never: "Только ручной выбор",
  always: "Windows выбирает автоматически"
};
const securitySeverityLabels = {
  critical: "Критическая",
  important: "Высокая",
  moderate: "Средняя",
  low: "Низкая"
};

function updateClassLabel(candidate, label) {
  const type = driverTypes[keyOf(candidate.driverClass)] ?? candidate.driverClass ?? "";
  return type && type !== label.title ? type : shortName(candidate.provider);
}

// The same condition the «Выбрать несколько» button uses: a package and an exact present device.
function batchEligible(candidate) {
  return Boolean(candidate.key && candidate.packages?.length && !updateRules.has(candidate.key) &&
    updateTargets(candidate).some(isQueueBatchMatch));
}

const batchChecked = candidate => [...queueBatch.pairs.values()].some(pair => pair.candidate === candidate);

// Versions wrap between components only (a <wbr> after each dot); textContent stays the plain version.
function setVersion(node, text) {
  const pieces = text.split(".");
  node.replaceChildren(...pieces.flatMap((piece, index) => index < pieces.length - 1
    ? [piece + ".", document.createElement("wbr")] : [piece]));
}

function installedVersion(candidate, match) {
  const version = target => devicesById.get(target.instanceId?.toUpperCase())?.driverVersion;
  if (match) return version(match) || "Неизвестно";
  const versions = new Set(updateTargets(candidate).map(version).filter(Boolean));
  return versions.size > 1 ? "Разные на устройствах" : versions.size === 1 ? [...versions][0] : "Неизвестно";
}

function linkButton(id, text, icon) {
  const button = element("button", "link-button", text);
  button.type = "button";
  button.id = id;
  button.dataset.icon = icon;
  button.setAttribute("aria-expanded", "false");
  return button;
}

function bindRegion(button, region, onOpen) {
  button.setAttribute("aria-controls", region.id);
  button.addEventListener("click", () => {
    region.hidden = !region.hidden;
    button.setAttribute("aria-expanded", String(!region.hidden));
    if (!region.hidden) onOpen?.();
  });
}

const updateResults = resultList("update", candidate => {
  const label = updateLabel(candidate);
  return {
    ...label,
    subtitle: updateClassLabel(candidate, label),
    trailing: candidate.version || label.listedVersion,
    badge: cachedCandidates.has(candidate) ? "Из прошлой проверки"
      : updateRules.has(candidate.key) ? "Скрыто"
      : candidate.securitySeverity === "critical" ? "Критическое"
      : candidate.isOptional ? "Необязательное" : "",
    warning: !updateRules.has(candidate.key) && candidate.securitySeverity === "critical",
    ...(queueBatch ? { checked: batchEligible(candidate) ? batchChecked(candidate) : null } : { mark: "chevron" })
  };
}, candidate => {
  shownUpdate = candidate;
  refreshShownUpdate = null;
  const details = byId("update-details");
  const actionBar = byId("update-actions");
  actionBar.replaceChildren();
  actionBar.hidden = true;
  details.replaceChildren();
  details.scrollTop = 0;
  if (!candidate) {
    details.append(element("p", "empty", "Выберите результат проверки"));
    return;
  }
  const label = updateLabel(candidate);
  const hero = element("div", "detail-hero");
  const tile = element("span", "tile", label.icon);
  tile.setAttribute("aria-hidden", "true");
  const heading = element("div", "");
  heading.append(element("h3", "detail-title", label.title), element("p", "label", updateClassLabel(candidate, label)));
  hero.append(tile, heading);
  const compare = element("div", "version-compare");
  compare.setAttribute("role", "group");
  compare.setAttribute("aria-label", "Версии драйвера");
  const installed = element("strong", "version-installed");
  const available = element("strong", "version-available");
  setVersion(available, candidate.version || label.listedVersion || "Неизвестно");
  const installedBox = element("div", "");
  installedBox.append(element("span", "label", "Установлена"), installed);
  const availableBox = element("div", "");
  availableBox.append(element("span", "label", "Доступна"), available);
  // Windows Update gives no version of its own; the one in the title is a hint, said so.
  if (!candidate.version && label.listedVersion) availableBox.append(element("span", "label version-source", "по названию в Windows Update"));
  const arrow = element("span", "version-arrow", "\uE72A");
  arrow.setAttribute("aria-hidden", "true");
  compare.append(installedBox, arrow, availableBox);
  const showInstalled = match => setVersion(installed, installedVersion(candidate, match));
  showInstalled(undefined);
  const facts = element("section", "update-facts");
  appendFields(facts, [["Поставщик", candidate.provider || "Неизвестно"],
    ["Размер пакета", validSize(candidate.size) ? formatSize(candidate.size) : "Неизвестно"],
    ["Дата драйвера", dateOnly(candidate.date) || "Неизвестно"]]);
  details.append(hero, compare, facts);

  const rule = updateRules.get(candidate.key);
  const cached = cachedCandidates.has(candidate);
  let catalog;
  if (cached) {
    details.append(element("p", "status", "Это результат прошлой проверки. Проверить пакет, добавить его в очередь или скрыть обновление можно после новой проверки Windows Update."));
  } else if (rule) {
    const description = rule.until ? "Отложено до " + backupDate(rule.until) : "Обновление скрыто";
    details.append(element("p", "status", description));
    appendUpdateRuleActions(details, candidate);
  } else {
    catalog = appendUpdatePackage(details, actionBar, candidate, label, showInstalled);
  }
  const links = element("div", "detail-links");
  const hideable = !cached && !rule && !queueBatch && candidate.key;
  const ruleToggle = hideable ? linkButton("update-rule-toggle", "Скрыть или отложить", "\uE823") : null;
  if (ruleToggle) {
    ruleToggle.dataset.updateAction = "";
    ruleToggle.disabled = busy;
  }
  const technicalToggle = linkButton("update-technical-toggle", "Сведения", "\uE946");
  links.append(...[ruleToggle, technicalToggle].filter(Boolean));
  details.append(links);
  if (ruleToggle) bindRegion(ruleToggle, appendUpdateRuleActions(details, candidate, true));
  const technical = element("section", "detail-group update-technical");
  technical.id = "update-technical";
  technical.hidden = true;
  details.append(technical);
  bindRegion(technicalToggle, technical, () => {
    if (technical.querySelector("dl")) return;
    const fields = [
      ["Источник", "Windows Update"],
      ["Поставщик", candidate.provider],
      [candidate.version ? "Версия" : "Версия в названии", candidate.version || label.listedVersion],
      ["Дата", dateOnly(candidate.date)], ["Класс", candidate.driverClass],
      ["Название в Windows Update", candidate.title !== label.title ? candidate.title : ""]
    ].filter(([, value]) => value);
    if (typeof candidate.isOptional === "boolean") fields.push(["Необязательное обновление", candidate.isOptional ? "Да" : "Нет"]);
    const autoSelection = updateAutoSelectionLabels[candidate.autoSelection];
    if (autoSelection) fields.push(["Выбор в Windows Update", autoSelection]);
    const severity = securitySeverityLabels[candidate.securitySeverity];
    if (severity) fields.push(["Важность для безопасности", severity]);
    if (candidate.packages?.length) {
      fields.push(["Файлы пакета", candidate.packages.map((_, index) => updatePackageName(candidate, index)).join("\n")]);
    }
    appendFields(technical, fields);
    if (candidate.matches?.length) appendMatches(technical, candidate.matches);
    if (catalog) {
      catalog.disabled = busy;
      technical.append(catalog);
    }
  });
});

// Display only: an unusable size is shown as unknown, never guessed.
const validSize = size => Number.isSafeInteger(size) && size > 0;

function displayUpdateResults(preferredKey) {
  let batchNeedsFocus = false;
  if (queueBatch && !queueBatchIsCurrent()) {
    batchNeedsFocus = byId("queue-batch-tools").contains(document.activeElement) ||
      byId("update-actions").contains(document.activeElement) || byId("update-details").contains(document.activeElement);
    clearQueueBatch("Результаты изменились. Выберите пакеты заново.", "warning");
  }
  updateQueueBatchControls();
  const shown = windowsCandidates ?? (showHiddenUpdates ? null : cachedUpdates?.candidates ?? null);
  const items = shown ?? [];
  let eligible;
  if (showHiddenUpdates) {
    const candidates = new Map(items.map(candidate => [candidate.key, candidate]));
    eligible = [...updateRules.values()].map(rule => candidates.get(rule.key) ?? { key: rule.key, title: rule.title });
  } else {
    eligible = items.filter(candidate => !updateRules.has(candidate.key)
      && (!updateDevice || matchesDevice(candidate, updateDevice.instanceId)));
  }
  const providers = [...new Set(eligible.map(candidate => candidate.provider).filter(Boolean))].sort(ru.compare);
  if (providers.join("\n") !== [...updateProvider.options].slice(1).map(option => option.value).join("\n")) {
    const selectedProvider = updateProvider.value;
    updateProvider.replaceChildren(updateProvider.options[0], ...providers.map(provider => {
      const option = element("option", "", provider);
      option.value = provider;
      return option;
    }));
    updateProvider.value = providers.includes(selectedProvider) ? selectedProvider : "";
  }
  const byProvider = updateProvider.value ? eligible.filter(candidate => candidate.provider === updateProvider.value) : eligible;
  const query = updateFilter.value.trim().toLocaleLowerCase("ru");
  const matchesQuery = value => value?.toLocaleLowerCase("ru").includes(query);
  const matching = query ? byProvider.filter(candidate =>
    [updateLabel(candidate).title, candidate.title, candidate.provider, candidate.driverClass].some(matchesQuery)
    || candidate.matches?.some(match => [match.deviceName, match.hardwareIdentifier, match.instanceId].some(matchesQuery))) : byProvider;
  const byName = (a, b) => ru.compare(updateLabel(a).title, updateLabel(b).title);
  const driverDate = candidate => Date.parse(candidate.date) || -Infinity;
  const visible = updateSort.value === "name" ? [...matching].sort(byName)
    : updateSort.value === "date" ? [...matching].sort((a, b) => driverDate(b) - driverDate(a) || byName(a, b))
    : updateSort.value === "size" ? [...matching].sort((a, b) => (b.size ?? -1) - (a.size ?? -1) || byName(a, b))
    : matching;
  const resetFilters = byId("reset-update-filters");
  const focusedReset = resetFilters === document.activeElement;
  resetFilters.hidden = !query && !updateProvider.value;
  if (focusedReset && resetFilters.hidden) updateFilter.focus();
  byId("update-count").textContent = showHiddenUpdates || shown
    ? numberFormat.format(visible.length) + (visible.length < eligible.length ? " из " + numberFormat.format(eligible.length) : "")
    : "";
  const message = eligible.length && !visible.length ? "Ничего не найдено по выбранным условиям"
    : showHiddenUpdates ? "Скрытых обновлений нет."
    : updateDevice ? "Для выбранного устройства нет видимых обновлений."
    : !shown ? "Нажмите «Проверить обновления»"
    : items.length ? "Найденные обновления скрыты."
    : !windowsCandidates ? "В сохранённом списке обновлений нет."
    : windowsSearchPartial ? "В полученной части списка обновлений нет."
    : "Windows Update не нашёл обновлений.";
  const toggle = byId("show-hidden-updates");
  toggle.setAttribute("aria-pressed", String(showHiddenUpdates));
  toggle.textContent = showHiddenUpdates ? "Вернуться к результатам" : "Показать скрытые";
  byId("update-device-context").hidden = !updateDevice;
  byId("update-device-name").textContent = deviceName(updateDevice?.name);
  updateDeviceAction();
  byId("updates-meta").textContent = updatesMeta();
  updateResults.set(visible, message, preferredKey ? visible.findIndex(candidate => candidate.key === preferredKey) : undefined);
  if (batchNeedsFocus) focusQueueBatchReturn();
}

// The time describes only the list on screen: it goes with the list on every rescan (resetChecks).
function updatesMeta() {
  if (windowsCandidates && lastUpdateCheck) {
    return parts(" · ", "Windows Update", "Последняя проверка " + checkTime(lastUpdateCheck),
      windowsSearchPartial ? "частичный список" : "");
  }
  const cachedAt = !windowsCandidates && cachedUpdates ? new Date(cachedUpdates.checkedAt) : null;
  if (cachedAt && !Number.isNaN(cachedAt.getTime())) {
    return "Windows Update · Последняя проверка " + checkTime(cachedAt) + " · сохранённый список";
  }
  return "Windows Update · Проверка ещё не выполнялась";
}

function matchesDevice(candidate, instanceId) {
  const key = instanceId.toUpperCase();
  return candidate.matches?.some(match => match.instanceId?.toUpperCase() === key);
}

function updateDeviceAction() {
  const action = byId("open-device-updates");
  action.hidden = !selectedDeviceId || !windowsCandidates?.some(candidate =>
    !updateRules.has(candidate.key) && matchesDevice(candidate, selectedDeviceId));
  byId("device-tools").hidden = action.hidden && byId("open-catalog").hidden;
  action.disabled = busy;
}

function openDeviceUpdates() {
  updateDevice = devices.find(device => device.instanceId === selectedDeviceId) ?? null;
  if (!updateDevice) return;
  showHiddenUpdates = false;
  updateFilter.value = "";
  displayUpdateResults();
  selectTab(byId("updates-tab"), true);
}

async function readUpdateRules() {
  const rules = await invoke("list_update_rules");
  updateRules = new Map(rules.map(rule => [rule.key, rule]));
}

function toggleHiddenUpdates() {
  operation(async () => {
    if (!showHiddenUpdates) {
      await readUpdateRules();
      updateDevice = null;
    }
    showHiddenUpdates = !showHiddenUpdates;
    displayUpdateResults();
  }, error => setStatus("update-status",
    parts(" ", "Не удалось открыть скрытые обновления.", errorDetails(error)), "error"));
}

function appendUpdateRuleActions(parent, candidate, hidden = false) {
  if (!candidate.key) return null;
  const rule = updateRules.get(candidate.key);
  const actions = element("div", "tools");
  actions.classList.add("update-rule-actions");
  actions.id = "update-rule-actions";
  actions.hidden = hidden;
  parent.append(actions);
  const buttons = rule
    ? [[null, "Вернуть в список"]]
    : [["hide", "Скрыть"], ["snooze", "Отложить на неделю"]];
  for (const [action, label] of buttons) {
    const button = element("button", "button", label);
    button.type = "button";
    button.dataset.updateAction = "";
    button.disabled = busy;
    actions.append(button);
    button.addEventListener("click", async () => {
      let done = false;
      await operation(async () => {
      if (action) {
        const saved = await invoke("set_update_rule", { key: candidate.key, action });
        updateRules.set(saved.key, saved);
      } else {
        await invoke("clear_update_rule", { key: candidate.key });
        updateRules.delete(candidate.key);
      }
      for (const item of driverQueue) if (item.key === candidate.key) queuePlans.delete(item);
      displayUpdateResults();
      renderQueue();
      setStatus("update-status", action === "hide" ? "Обновление скрыто."
        : action === "snooze" ? "Обновление отложено на неделю." : "Правило удалено.", "ok");
      done = true;
    }, error => setStatus("update-status",
      parts(" ", "Не удалось изменить правило обновления.", errorDetails(error)), "error"));
      // After the operation: the button is disabled while it runs, and a disabled button takes no focus.
      if (done) focusAt(byId("show-hidden-updates"));
    });
  }
  return actions;
}

// Builds the target/file choice, the match statement and the action bar; returns the «Открыть в каталоге Microsoft» button
// when the candidate has a package (the caller puts it under «Сведения»), otherwise null (the button then sits in the bar).
function appendUpdatePackage(parent, actionBar, candidate, label, showInstalled) {
  const section = element("section", "detail-group update-package");
  parent.append(section);
  const batch = queueBatch;
  const choices = batch?.choices ?? updateChoices;
  let targets = updateTargets(candidate);
  if (batch) {
    targets = targets.filter(isQueueBatchMatch);
    if (!targets.length || !candidate.key || !candidate.packages?.length) {
      section.append(element("p", "label", "Для набора нужен файл пакета и точное совпадение с подключённым устройством."));
      return null;
    }
  }
  let choice = choices.get(candidate);
  if (!choice) {
    choice = { targetId: "", packageIndex: batch ? -1 : 0 };
    choices.set(candidate, choice);
  }
  const canDownload = Boolean(candidate.key && candidate.packages?.length);
  const form = element("form", "plan-form update-package-form");
  form.id = "update-package-form";
  section.append(form);
  let target;
  if (targets.length > 1) {
    if (!batch) form.append(element("p", "label", `Подходит нескольким устройствам: ${numberFormat.format(targets.length)}. Выберите нужное.`));
    const targetLabel = element("label", "", "Устройство");
    targetLabel.htmlFor = "queue-target";
    target = element("select", "plan-device");
    target.id = "queue-target";
    target.dataset.updateAction = "";
    target.disabled = busy;
    const names = new Map();
    for (const match of targets) {
      const name = deviceName(match.deviceName) || match.instanceId;
      names.set(name, (names.get(name) ?? 0) + 1);
    }
    for (const [index, match] of targets.entries()) {
      const name = deviceName(match.deviceName) || match.instanceId;
      const option = element("option", "", names.get(name) > 1
        ? parts(" • ", name, match.instanceId) : name);
      option.value = String(index);
      target.append(option);
    }
    const savedIndex = targets.findIndex(match => match.instanceId.toUpperCase() === choice.targetId);
    const exactIndex = targets.findIndex(isExactUpdateMatch);
    if (batch) {
      const option = element("option", "", "Выберите устройство");
      option.value = "";
      option.disabled = true;
      target.prepend(option);
    }
    target.selectedIndex = batch ? savedIndex + 1 : savedIndex >= 0 ? savedIndex : Math.max(0, exactIndex);
    form.append(targetLabel, target);
  }
  const evidence = element("div", "update-evidence");
  evidence.setAttribute("role", "status");
  const matchLabel = element("strong", "");
  const note = element("span", "label");
  evidence.append(matchLabel, note);
  form.append(evidence);
  const actionableMatch = () => targets[target ? Number.parseInt(target.value, 10) : 0];
  let add;
  let select;
  let batchPair;
  function showEvidence() {
    const match = actionableMatch();
    const exact = isExactUpdateMatch(match);
    showInstalled(match);
    const name = targets.length === 1 ? deviceName(match?.deviceName) : "";
    matchLabel.textContent = parts(" · ", name && (batch || name !== label.title) ? name : "", exact ? "Точное совпадение по ИД оборудования"
      : batch ? "Выберите устройство для этого пакета."
      : match ? "Совпадение по совместимому ИД" : "Windows Update не указал устройство");
    if (exact) evidence.dataset.tone = "ok";
    else if (batch && !match) delete evidence.dataset.tone;
    else evidence.dataset.tone = "warning";
    note.textContent = exact ? "Подпись и файлы проверяются при подготовке пакета."
      : match ? "Совпадение по совместимому ИД требует ручной проверки пакета." : "";
    if (add) {
      add.hidden = !exact;
      const existing = exact ? activeQueueItem(match.instanceId.toUpperCase()) : null;
      const replaceable = canReplaceQueuedPackage(existing, candidate);
      // A queued driver for this device blocks «В очередь»; the reason is the note below the statement, not only a tooltip.
      const unavailable = Boolean(existing && !replaceable);
      add.textContent = replaceable ? "Заменить файл в очереди" : unavailable && existing.key === candidate.key ? "В очереди" : "В очередь";
      add.toggleAttribute("data-unavailable", unavailable);
      add.disabled = busy || !queueWritable || unavailable;
      if (unavailable) {
        note.textContent = existing.key === candidate.key ? "Этот драйвер уже в очереди для выбранного устройства."
          : "Для этого устройства уже есть драйвер в очереди.";
      }
    }
    if (batchPair) {
      const id = match?.instanceId.toUpperCase();
      const index = select ? Number.parseInt(select.value, 10) : 0;
      const previous = batch.pairs.get(id);
      const selected = previous?.candidate === candidate && previous.item.packageIndex === index;
      const existing = activeQueueItem(id);
      batchPair.textContent = selected ? "Снять выбор" : previous ? "Заменить в наборе" : "Выбрать пару";
      batchPair.hidden = !exact || !candidate.packages[index]?.name || Boolean(existing && !selected);
      if (existing) note.textContent = "Для этого устройства уже есть драйвер в очереди.";
      else if (previous && !selected) note.textContent = "Сейчас в наборе: " + queueBatchPackageLabel(previous);
      if (exact && candidate.packages[index]?.name) {
        note.textContent = parts(" · ", note.textContent, "Файл: " + updatePackageName(candidate, index));
      }
    }
  }
  target?.addEventListener("change", () => {
    choice.targetId = actionableMatch()?.instanceId.toUpperCase() ?? "";
    showEvidence();
  });
  if (canDownload) {
    if (candidate.packages.length > 1) {
      const label = element("label", "label", "Файл пакета");
      label.htmlFor = "update-package";
      select = element("select", "plan-device");
      select.id = "update-package";
      select.dataset.updateAction = "";
      select.disabled = busy;
      if (batch) {
        const option = element("option", "", "Выберите файл пакета");
        option.value = "";
        option.disabled = true;
        select.append(option);
      }
      for (const index of candidate.packages.keys()) {
        const option = element("option", "", updatePackageName(candidate, index));
        option.value = String(index);
        select.append(option);
      }
      select.selectedIndex = batch ? choice.packageIndex + 1 : choice.packageIndex;
      select.addEventListener("change", () => {
        choice.packageIndex = select.selectedIndex - Number(Boolean(batch));
        showEvidence();
      });
      form.append(label, select);
    }
    if (batch) {
      batchPair = element("button", "button", "Выбрать пару");
      batchPair.id = "queue-batch-pair";
      batchPair.type = "button";
      batchPair.dataset.updateAction = "";
      batchPair.dataset.queueWrite = "";
      batchPair.disabled = busy || !queueWritable;
      batchPair.addEventListener("click", () => {
        if (busy || !queueWritable || batch !== queueBatch || !queueBatchIsCurrent() || !section.isConnected) return;
        const match = actionableMatch();
        const index = select ? Number.parseInt(select.value, 10) : 0;
        const item = queueUpdateItem(candidate, index, match);
        if (!item || !isQueueBatchMatch(match) || updateRules.has(candidate.key)) return;
        const id = item.instanceId.toUpperCase();
        const previous = batch.pairs.get(id);
        if (previous?.candidate === candidate && previous.item.packageIndex === index) batch.pairs.delete(id);
        else if (!activeQueueItem(id)) batch.pairs.set(id, { candidate, item });
        updateQueueBatchControls();
        showEvidence();
      });
      form.addEventListener("submit", event => event.preventDefault());
      batchPair.dataset.icon = "\uE73E";
      actionBar.append(element("p", "consequence label batch-note", "Выбранные пакеты будут ждать проверки в очереди."), batchPair);
      actionBar.hidden = false;
      showEvidence();
      return null;
    }
    actionBar.append(element("p", "consequence label", "Сначала скачаем пакет и проверим подпись. Перед установкой запросим подтверждение."));
    const prepare = element("button", "button primary", "Проверить пакет");
    prepare.type = "submit";
    prepare.setAttribute("form", form.id);
    prepare.dataset.updateAction = "";
    prepare.dataset.icon = "\uE73E";
    prepare.disabled = busy;
    actionBar.append(prepare);
    if (targets.some(isExactUpdateMatch)) {
      add = element("button", "button secondary", "В очередь");
      add.type = "button";
      add.dataset.updateAction = "";
      add.dataset.queueWrite = "";
      add.dataset.icon = "\uE710";
      add.disabled = busy || !queueWritable;
      actionBar.append(add);
      add.addEventListener("click", () => {
        const match = actionableMatch();
        if (busy || !queueWritable || !isExactUpdateMatch(match)) return;
        addToQueue(candidate, Number(select?.value ?? 0), match);
        showEvidence();
      });
    }
    form.addEventListener("submit", event => {
      event.preventDefault();
      if (busy || !section.isConnected) return;
      const index = Number(select?.value ?? 0);
      selectTab(byId("packages-tab"), true);
      inspectPackage(undefined, {
        key: candidate.key, index, packageKey: candidate.packages[index]?.packageKey,
        instanceId: actionableMatch()?.instanceId ?? updateDevice?.instanceId
      });
    });
  } else {
    section.append(element("p", "label", candidate.key ? "Windows Update не предоставил прямую ссылку на полный пакет."
      : "Из этого результата нельзя открыть пакет."));
    form.addEventListener("submit", event => event.preventDefault());
  }
  showEvidence();
  // Every change of the queue (this panel, the queue tab, another window) redraws «В очередь» at once.
  refreshShownUpdate = () => {
    if (section.isConnected) showEvidence();
  };

  if (!candidate.key) return null;
  const catalog = element("button", canDownload ? "button secondary" : "button primary", "Открыть в каталоге Microsoft");
  catalog.type = "button";
  catalog.dataset.updateAction = "";
  catalog.disabled = busy;
  catalog.addEventListener("click", () => operation(
    () => invoke("open_update_catalog", { key: candidate.key }),
    error => setStatus("update-status", parts(" ", "Не удалось открыть каталог Microsoft.", errorDetails(error)), "error")
  ));
  if (!canDownload) actionBar.append(catalog);
  actionBar.hidden = false;
  return canDownload ? catalog : null;
}

function loadDriverQueue(recoverInterrupted = true) {
  try {
    const queued = JSON.parse(localStorage.getItem(queueStorage) ?? "[]");
    if (Array.isArray(queued)) return queued.filter(item => item &&
      [item.key, item.instanceId, item.device, item.title, item.packageName].every(value => typeof value === "string" && value)
      && Number.isInteger(item.packageIndex) && item.packageIndex >= 0 && Object.hasOwn(queueStates, item.state))
      .map(item => recoverInterrupted && item.state === "installing" ? { ...item, state: "interrupted" } : item);
  } catch {}
  return [];
}

function claimQueue() {
  if (!navigator.locks) {
    setStatus("queue-storage-warning", "Этот WebView не поддерживает безопасное редактирование очереди.", "warning");
    return;
  }
  setStatus("queue-storage-warning", "Очередь доступна для редактирования в одном окне. Ожидание доступа…", "warning");
  // The WebView releases the origin-wide lock when this document closes, including during app updates.
  navigator.locks.request(queueStorage, async () => {
    queueWritable = true;
    driverQueue = loadDriverQueue();
    setStatus("queue-storage-warning", "");
    renderQueue();
    updateActions();
    await new Promise(resolve => window.addEventListener("pagehide", resolve, { once: true }));
    queueWritable = false;
  }).catch(() => setStatus("queue-storage-warning", "Не удалось получить доступ к редактированию очереди.", "warning"));
}

function saveDriverQueue(undo) {
  if (!queueWritable) return false;
  try {
    localStorage.setItem(queueStorage, JSON.stringify(driverQueue));
    setStatus("queue-storage-warning", "");
    return true;
  } catch {
    undo?.();
    setStatus("queue-storage-warning", undo ? "Не удалось сохранить очередь на диск."
      : "Не удалось сохранить очередь на диск. Изменения доступны в текущем сеансе.", "warning");
    return false;
  } finally {
    renderQueue();
  }
}

function isExactUpdateMatch(match) {
  return keyOf(match?.kind) === "hardwareid";
}

function updateTargets(candidate) {
  const targets = new Map();
  const selected = updateDevice?.instanceId.toUpperCase();
  for (const match of candidate.matches ?? []) {
    const key = match.instanceId?.toUpperCase();
    if (key && (!selected || key === selected) && (!targets.has(key) || isExactUpdateMatch(match))) targets.set(key, match);
  }
  return [...targets.values()];
}

function updatePackageName(candidate, index) {
  const { name } = candidate.packages[index];
  return candidate.packages.some((pkg, position) => pkg.name === name && position !== index)
    ? `${name} (файл ${numberFormat.format(index + 1)})` : name;
}

function queueUpdateItem(candidate, packageIndex, target) {
  const pkg = candidate.packages?.[packageIndex];
  if (!candidate.key || !isExactUpdateMatch(target) || !target.instanceId || !pkg?.name) return null;
  return { key: candidate.key, packageIndex, packageName: pkg.name, packageKey: pkg.packageKey,
    instanceId: target.instanceId, device: deviceName(target.deviceName) || target.instanceId,
    title: updateLabel(candidate).title, state: "pending" };
}

function activeQueueItem(id) {
  return id && driverQueue.find(item => item.state !== "installed" && item.instanceId.toUpperCase() === id);
}

function appendQueueItems(items) {
  if (!queueWritable) return false;
  const previous = driverQueue;
  driverQueue = driverQueue.concat(items);
  return saveDriverQueue(() => { driverQueue = previous; });
}

function canReplaceQueuedPackage(existing, candidate) {
  return existing?.key === candidate.key && ["pending", "review"].includes(existing.state) &&
    queuePackage(existing).action === "choose-package";
}

function replaceQueuedPackage(existing, item) {
  const { packageIndex, packageName, packageKey } = item;
  const previous = { packageIndex: existing.packageIndex, packageName: existing.packageName, packageKey: existing.packageKey };
  const plan = queuePlans.get(existing);
  queuePlans.delete(existing);
  Object.assign(existing, { packageIndex, packageName, packageKey });
  if (!saveDriverQueue(() => {
    Object.assign(existing, previous);
    if (plan) queuePlans.set(existing, plan);
  })) return false;
  if (preparedQueueItem === existing || packageRetry?.queueItem === existing) {
    clearPackagePreview();
    renderQueue();
  }
  return true;
}

function addToQueue(candidate, packageIndex, target) {
  if (!queueWritable) return;
  const item = queueUpdateItem(candidate, packageIndex, target);
  if (!item) return;
  const existing = activeQueueItem(item.instanceId.toUpperCase());
  if (existing && !canReplaceQueuedPackage(existing, candidate)) {
    setStatus("update-status", "Для этого устройства уже есть драйвер в очереди.", "warning");
    return;
  }
  const saved = existing ? replaceQueuedPackage(existing, item) : appendQueueItems([item]);
  if (saved) setStatus("update-status", existing ? "Файл пакета в очереди заменён." : "Драйвер добавлен в очередь.", "ok");
  else setStatus("update-status", "Не удалось сохранить очередь. Повторите попытку.", "error");
}

function isQueueBatchMatch(match) {
  return isExactUpdateMatch(match) && devicesById.get(match.instanceId?.toUpperCase())?.isPresent;
}

function queueBatchIsCurrent() {
  return queueBatch && !showHiddenUpdates && queueBatch.results === windowsCandidates && queueBatch.devices === devicesById;
}

function updateQueueBatchControls() {
  const start = byId("start-queue-batch");
  start.hidden = Boolean(queueBatch) || showHiddenUpdates || !windowsCandidates?.some(candidate =>
    candidate.key && candidate.packages?.length && !updateRules.has(candidate.key) && candidate.matches?.some(isQueueBatchMatch));
  start.disabled = busy || !queueWritable;
  byId("queue-batch-tools").hidden = !queueBatch;
  const count = queueBatch?.pairs.size ?? 0;
  byId("queue-batch-count").textContent = queueBatch ? `Выбрано устройств · ${numberFormat.format(count)}` : "";
  const summary = byId("queue-batch-pairs");
  summary.replaceChildren(...[...(queueBatch?.pairs.values() ?? [])].map(pair => {
    const row = element("li", "");
    row.append(element("strong", "", pair.item.device), element("span", "label", " " + queueBatchPackageLabel(pair)));
    return row;
  }));
  summary.hidden = !count;
  byId("review-queue-batch").disabled = busy || !queueWritable || !count;
  byId("confirm-queue-batch").disabled = busy || !queueWritable || !count;
}

function clearQueueBatch(message = "", tone = "") {
  queueBatch = null;
  byId("queue-batch-dialog").close();
  byId("queue-batch-list").replaceChildren();
  setStatus("queue-batch-status", message, tone);
}

function focusQueueBatchReturn() {
  if (byId("updates").hidden || byId("queue-batch-dialog").open) return;
  const button = byId(queueBatch ? "review-queue-batch" : "start-queue-batch");
  (button.hidden || button.disabled ? byId("updates-tab") : button).focus();
}

function queueBatchPackageLabel({ candidate, item }) {
  return parts(" · ", candidate.title, candidate.version || updateLabel(candidate).listedVersion,
    updatePackageName(candidate, item.packageIndex));
}

// The row checkbox: adds or removes the candidate's pair in the in-memory batch through the same queueUpdateItem as «Выбрать пару».
// Only an unambiguous candidate (one eligible device, one file) is toggled here; otherwise the choice is made on the panel.
function toggleBatchCandidate(candidate) {
  if (busy || !queueWritable || !queueBatch || !queueBatchIsCurrent() || !candidate) return;
  const own = [...queueBatch.pairs].filter(([, pair]) => pair.candidate === candidate);
  if (own.length) {
    for (const [id] of own) queueBatch.pairs.delete(id);
  } else {
    const targets = updateTargets(candidate).filter(isQueueBatchMatch);
    if (targets.length !== 1 || candidate.packages?.length !== 1 || updateRules.has(candidate.key)) {
      setStatus("queue-batch-status", "Выберите устройство и файл пакета на панели справа.");
      const choice = [byId("queue-target"), byId("update-package")].find(select => select?.value === "") ?? byId("queue-batch-pair");
      focusAt(choice);
      return;
    }
    const item = queueUpdateItem(candidate, 0, targets[0]);
    if (!item) return;
    const id = item.instanceId.toUpperCase();
    if (activeQueueItem(id)) {
      setStatus("queue-batch-status", "Для этого устройства уже есть драйвер в очереди.", "warning");
      return;
    }
    if (queueBatch.pairs.has(id)) {
      setStatus("queue-batch-status", "Для этого устройства в наборе уже выбран другой пакет.", "warning");
      return;
    }
    queueBatch.pairs.set(id, { candidate, item });
  }
  setStatus("queue-batch-status", "");
  displayUpdateResults(candidate.key);
}

function renderQueueBatchReview() {
  const list = byId("queue-batch-list");
  list.replaceChildren();
  setStatus("queue-batch-confirm-status", "");
  for (const [id, pair] of queueBatch.pairs) {
    const row = element("li", "");
    const info = element("div", "");
    info.append(element("strong", "", pair.item.device),
      element("p", "label", queueBatchPackageLabel(pair)), element("p", "label", pair.item.instanceId));
    const remove = element("button", "button", "Снять выбор");
    remove.type = "button";
    remove.dataset.removeQueueBatchPair = "";
    remove.setAttribute("aria-label", `Снять выбор для ${pair.item.device} (${pair.item.instanceId})`);
    remove.addEventListener("click", () => {
      if (!queueBatch || !row.isConnected) return;
      const index = [...list.children].indexOf(row);
      queueBatch.pairs.delete(id);
      renderQueueBatchReview();
      displayUpdateResults();
      const next = list.children[Math.min(index, list.children.length - 1)]?.querySelector("button");
      (next ?? byId("back-queue-batch")).focus();
    });
    row.append(info, remove);
    list.append(row);
  }
  if (!list.childElementCount) setStatus("queue-batch-confirm-status", "Пакеты не выбраны.");
}

function confirmQueueBatch() {
  if (busy || !queueWritable || !queueBatch?.pairs.size || !byId("queue-batch-dialog").open) return;
  const current = new Set(windowsCandidates);
  const pairs = [...queueBatch.pairs.values()];
  if (!queueBatchIsCurrent() || pairs.some(({ candidate, item }) => {
    const pkg = candidate.packages?.[item.packageIndex];
    return !current.has(candidate) || updateRules.has(item.key) || pkg?.name !== item.packageName ||
      pkg?.packageKey !== item.packageKey || !candidate.matches?.some(match => isQueueBatchMatch(match) &&
        match.instanceId.toUpperCase() === item.instanceId.toUpperCase());
  })) {
    clearQueueBatch("Результаты изменились. Выберите пакеты заново.", "warning");
    displayUpdateResults();
    return;
  }
  const occupied = new Set(driverQueue.filter(item => item.state !== "installed").map(item => item.instanceId.toUpperCase()));
  const conflict = pairs.find(({ item }) => occupied.has(item.instanceId.toUpperCase()));
  if (conflict) {
    setStatus("queue-batch-confirm-status", `Для устройства «${conflict.item.device}» уже есть драйвер в очереди. Снимите его выбор в наборе.`, "warning");
    return;
  }
  if (!appendQueueItems(pairs.map(({ item }) => item))) {
    setStatus("queue-batch-confirm-status", "Не удалось сохранить очередь. Повторите добавление.", "error");
    return;
  }
  clearQueueBatch(`Добавлено в очередь · ${numberFormat.format(pairs.length)}`, "ok");
  displayUpdateResults();
}

function nextQueueItem() {
  return driverQueue.find(item => item.state !== "installed");
}

function queueNeedsPackage(item) {
  return !["installed", "restart", "installing"].includes(item.state);
}

function queuePackage(item) {
  const index = -1;
  if (updateRules.has(item.key)) return { index, reason: "Обновление скрыто.", action: "hidden" };
  if (!windowsCandidates) return { index, reason: "Нужна новая проверка Windows Update.", action: "search" };
  if (queueCandidateSource !== windowsCandidates) {
    queueCandidateSource = windowsCandidates;
    queueCandidatesByKey = new Map();
    for (const entry of windowsCandidates) {
      if (!queueCandidatesByKey.has(entry.key)) queueCandidatesByKey.set(entry.key, entry);
    }
  }
  const candidate = queueCandidatesByKey.get(item.key);
  if (!candidate) return windowsSearchPartial
    ? { index, reason: "Пакет не найден в частичных результатах.", action: "search" }
    : { index, reason: "Windows Update больше не предлагает этот пакет." };
  const target = item.instanceId.toUpperCase();
  if (!candidate.matches?.some(match => keyOf(match.kind) === "hardwareid" && match.instanceId?.toUpperCase() === target)) {
    return { index, reason: "Нет точного совпадения с устройством." };
  }
  const matches = candidate.packages?.map((pkg, index) =>
    (item.packageKey ? pkg.packageKey === item.packageKey : pkg.name === item.packageName) ? index : -1
  ).filter(index => index >= 0) ?? [];
  if (matches.length !== 1) {
    if (item.packageKey || matches.length > 1) return {
      index, reason: "Файл пакета изменился или совпадает по имени с другим. Выберите файл повторно.", action: "choose-package"
    };
    return { index, reason: "Выбранный файл пакета недоступен." };
  }
  const packageIndex = matches[0];
  return { index: packageIndex, packageKey: candidate.packages[packageIndex].packageKey, reason: "Пакет доступен для проверки." };
}

function queueNextAction(item) {
  if (!item) return { label: "Подготовить следующий", reason: "" };
  if (item.state === "installing") return {
    label: "Установка выполняется", reason: "Дождитесь результата установки.", action: "wait"
  };
  if (queueNeedsHistory(item)) return { label: "Проверить результат", action: "history",
    reason: item.state === "restart" ? "Если Windows ещё не перезагружалась, перезагрузите её и проверьте результат."
      : "Проверьте журнал незавершённой попытки." };

  const retry = item.state === "review" || item.state === "interrupted";
  const label = retry ? "Подготовить повторно" : "Подготовить следующий";
  const pkg = queuePackage(item);
  if (pkg.action === "hidden") return { label: "К скрытому обновлению", reason: pkg.reason, action: "hidden" };
  if (pkg.action === "search") return {
    label: windowsSearchPartial ? "Повторить поиск" : retry ? label : "Проверить Windows Update",
    reason: pkg.reason, action: "search"
  };
  if (pkg.action === "choose-package") return { label: "Выбрать файл", reason: pkg.reason, action: pkg.action };
  if (pkg.index < 0) return { label: "К строке очереди", reason: pkg.reason, action: "row" };
  const plan = queuePlans.get(item);
  if (plan?.noExactMatch) return { label: "К строке очереди", reason: plan.message, action: "row" };
  const blockers = plan?.preview?.blockers.filter(code => code !== "backup_not_created" || !plan.hasBackup) ?? [];
  const firstBlocker = blockers.find(code => code !== "backup_not_created");
  if (firstBlocker) return {
    label: "К строке очереди", reason: blockerLabels[firstBlocker] ?? firstBlocker, action: "row"
  };
  if (item.state === "pending" && preparedQueueItem === item && packageReport) return {
    label: "Открыть проверенный пакет", reason: "Откройте план установки для этого устройства.", action: "prepared"
  };
  return { label, index: pkg.index, packageKey: pkg.packageKey, reason: plan?.message ??
    (blockers.length ? plan.preview.rollbackState === "inbox_available"
      ? "Сохраните запись для отката к встроенному драйверу." : "Создайте резервную копию текущего драйвера."
      : retry ? "Снова проверьте пакет и текущий драйвер устройства." : "Проверьте пакет перед установкой.") };
}

async function checkQueue() {
  if (!queueWritable) return;
  await searchUpdates(true);
  if (!windowsCandidates) return;
  const entries = driverQueue.filter(queueNeedsPackage);
  const available = entries.filter(item => queuePackage(item).index >= 0).length;
  setStatus("queue-status", parts(" ", `Доступно пакетов ${available} из ${entries.length}.`,
    windowsSearchPartial ? byId("update-status").textContent : ""),
    available !== entries.length || windowsSearchPartial ? "warning" : "ok");
}

async function buildQueuePlan() {
  if (busy || !queueWritable) return;
  if (!windowsCandidates) await searchUpdates(true);
  if (!windowsCandidates || busy) return;
  const entries = driverQueue.filter(queueNeedsPackage);
  if (!entries.length) return;

  const cancel = byId("queue-cancel-plan");
  let restoreFocus = false;
  await operation(async () => {
    const draft = { cancelled: false, downloading: false };
    queueDraft = draft;
    queuePlans.clear();
    clearPackagePreview();
    const list = byId("queue-list");
    const scrollTop = list.scrollTop;
    for (const block of list.querySelectorAll("[data-queue-plan]")) block.remove();
    if (scrollTop) list.scrollTop = scrollTop;
    cancel.removeAttribute("aria-disabled");
    cancel.hidden = false;
    try {
      await packageStartListener;
      for (const [position, item] of entries.entries()) {
        if (draft.cancelled) break;
        setStatus("queue-status", `Проверка ${position + 1} из ${entries.length} · ${item.device}`, "busy");
        const selected = queuePackage(item);
        if (selected.index >= 0 && !draft.planId) {
          draft.planId = await invoke("begin_queue_plan");
          if (draft.cancelled) break;
        }
        try {
          const result = await previewQueueItem(item, draft, selected);
          if (!draft.cancelled) queuePlans.set(item, result);
        } catch (error) {
          if (!draft.cancelled && [packageFinishing, "План очереди устарел. Рассчитайте его повторно."].includes(errorDetails(error))) throw error;
          if (!draft.cancelled) queuePlans.set(item, {
            message: parts(" ", "Не удалось проверить пакет.", errorDetails(error))
          });
        }
        if (!draft.cancelled) renderQueuePlan(item);
      }
      const ready = entries.filter(item => {
        const row = queuePlans.get(item);
        return row?.preview && row.preview.blockers.every(code => code === "backup_not_created");
      }).length;
      setStatus("queue-status", draft.cancelled ? "Проверка очереди отменена. Готовые строки плана сохранены."
        : `Можно подготовить к установке ${ready} из ${entries.length}.`,
        draft.cancelled ? "" : ready !== entries.length ? "warning" : "ok");
    } finally {
      if (draft.planId) await invoke("end_queue_plan", { planId: draft.planId }).catch(() => {});
      queueDraft = null;
      restoreFocus = document.activeElement === cancel;
      cancel.hidden = true;
    }
  }, error => {
    const detail = errorDetails(error);
    if (detail === packageFinishing) setStatus("queue-status", detail, "warning");
    else setStatus("queue-status", parts(" ", "Не удалось составить план.", detail), "error");
  });
  if (restoreFocus && !byId("queue").hidden) byId("queue-plan").focus();
}

async function previewQueueItem(item, draft, { index, packageKey, reason }) {
  if (index < 0) return { message: reason };
  const update = { key: item.key, index, packageKey, instanceId: item.instanceId };
  draft.downloading = true;
  let report;
  try {
    report = await inspectPackageWithProgress(null, update, "queue-status");
  } finally {
    draft.downloading = false;
  }
  if (draft.cancelled) return null;
  const exact = (report?.drivers ?? []).filter(driver => driver.candidates?.some(candidate =>
    candidate.matchKind === "hardware" && candidate.instanceId.toUpperCase() === item.instanceId.toUpperCase()));
  const verified = exact.filter(driver => driver.filesVerified && !driver.issues?.length);
  const relevant = verified.length ? verified : exact;
  if (relevant.length !== 1) return {
    noExactMatch: relevant.length === 0,
    message: relevant.length ? "Найдено несколько подходящих INF. Выберите нужный при подготовке пакета."
      : "В пакете не найден INF с точным совпадением для устройства."
  };
  const preview = await invoke("preview_queue_installation", {
    planId: draft.planId, inspectionId: report.inspectionId, infPath: relevant[0].infPath, instanceId: item.instanceId
  });
  let hasBackup = false;
  let backupReadFailed = false;
  if (!draft.cancelled && ["source_available", "inbox_available"].includes(preview.rollbackState)) {
    if (draft.backupsByDevice === undefined) {
      const backups = await invoke("list_driver_backups", { instanceId: null }).catch(() => null);
      draft.backupsByDevice = backups && new Map();
      for (const backup of backups ?? []) {
        const key = backup.instanceId.toUpperCase();
        if (!draft.backupsByDevice.has(key)) draft.backupsByDevice.set(key, []);
        draft.backupsByDevice.get(key).push(backup);
      }
    }
    backupReadFailed = draft.backupsByDevice === null;
    const backups = draft.backupsByDevice?.get(item.instanceId.toUpperCase()) ?? [];
    hasBackup = backups.some(backup => backupMatchesBinding(backup,
      preview.currentInf, preview.currentVersion, preview.rollbackState === "inbox_available"));
  }
  return { preview, hasBackup, backupReadFailed };
}

function cancelQueuePlan() {
  const draft = queueDraft;
  if (!draft || draft.cancelled) return;
  draft.cancelled = true;
  clearPackageProgress();
  byId("queue-cancel-plan").setAttribute("aria-disabled", "true");
  setStatus("queue-status", "Остановка проверки…", "busy");
  if (draft.downloading) invoke("cancel_package").catch(() => {});
}

function appendQueuePlan(parent, item, result) {
  if (result.message) {
    const installed = devicesById.get(item.instanceId.toUpperCase());
    if (installed?.driverVersion) appendFields(parent, [["Текущая версия", installed.driverVersion]]);
    parent.append(element("p", "status", result.message));
    return;
  }
  const { preview, hasBackup, backupReadFailed } = result;
  appendFields(parent, [
    ["Версия драйвера", parts(" → ", readable(preview.currentVersion), readable(preview.proposedVersion))],
    ["Источник отката", backupReadFailed ? "Не удалось прочитать список сохранённых копий"
      : hasBackup ? "Есть сохранённая копия для проверки"
      : rollbackLabels[preview.rollbackState] ?? "Не определён"]
  ]);
  const messages = preview.blockers.filter(code => code !== "backup_not_created" || (!hasBackup && !backupReadFailed))
    .map(code => code === "backup_not_created" && preview.rollbackState === "inbox_available"
      ? "Сохраните запись для отката к встроенному драйверу." : blockerLabels[code] ?? code);
  if (messages.length) {
    const list = element("ul", "plan-blockers");
    for (const message of messages) list.append(element("li", "label", message));
    parent.append(list);
  }
}

function renderQueuePlan(item) {
  const row = queueRows.get(item);
  const plan = queuePlans.get(item);
  if (!row || !plan || !queueNeedsPackage(item)) return;
  const fragment = document.createDocumentFragment();
  appendQueuePlan(fragment, item, plan);
  for (const block of fragment.children) block.dataset.queuePlan = "";
  row.append(fragment);
}

function updateQueueActions() {
  const next = nextQueueItem();
  const { label, reason, action } = queueNextAction(next);
  const button = byId("queue-next");
  button.disabled = busy || !queueWritable || !inventory || !next || action === "wait";
  byId("queue-check").disabled = busy || !queueWritable || !inventory || !driverQueue.some(queueNeedsPackage);
  byId("queue-plan").disabled = byId("queue-check").disabled;
  button.textContent = label;
  const nextRow = next && queueRows.get(next);
  if (markedQueueRow !== nextRow) {
    markedQueueRow?.removeAttribute("aria-current");
    nextRow?.setAttribute("aria-current", "step");
    markedQueueRow = nextRow;
  }
  byId("queue-next-context").hidden = !driverQueue.length;
  byId("queue-next-device").textContent = next?.device ?? (driverQueue.length ? "Очередь завершена" : "");
  byId("queue-next-reason").textContent = reason;
  for (const action of byId("queue-list").querySelectorAll("button")) {
    action.disabled = busy || (action.hasAttribute("data-queue-write") && !queueWritable);
  }
}

function queueNeedsHistory(item) {
  return item?.state === "restart" || (item?.state === "interrupted" && !!item.historyId);
}

function openDeviceRecovery(instanceId, trigger, { history = false, historyId, queueItem, name = queueItem?.device } = {}) {
  const device = devicesById.get(instanceId.toUpperCase());
  if (!device && name == null) return;
  const tab = tabs.find(tab => tab.getAttribute("aria-selected") === "true");
  const origin = recoveryReturn || {
    tab, trigger, queueItem, filter: deviceFilter.value, state: deviceState.value, selection: selectedDeviceId,
    deviceScroll: tab.id === "devices-tab" ? devicePanes.map(pane => pane.scrollTop) : deviceScroll,
    tabScroll: Array.from(byId(tab.getAttribute("aria-controls")).querySelectorAll(".result-list, .details"),
      pane => [pane, pane.scrollTop]),
    windowScroll: window.scrollY
  };
  recoveryReturn = { ...origin, instanceId, name: name ?? device?.name, historyId, history };
  renderDeviceRecovery(recoveryReturn, device);
  selectTab(byId("devices-tab"));
  byId("return-from-recovery").hidden = false;
  const [historySection, backupSection] = recoverySections();
  const destination = history || !device ? historySection : backupSection;
  destination?.focus();
  if (history || !device) destination?.querySelector("button")?.click();
}

function recoverySections() {
  const prefix = deviceHistoryView.hidden ? "device-" : "missing-device-";
  return [byId(prefix + "history"), byId(prefix + "recovery")];
}

function renderDeviceRecovery(visit, device) {
  const wasKnown = deviceHistoryView.hidden;
  deviceHistoryView.hidden = !!device;
  deviceInventory.hidden = !device;
  const details = byId("missing-device-details");
  details.replaceChildren();
  if (device) {
    selectedDeviceId = device.instanceId;
    deviceFilter.value = device.instanceId;
    deviceState.value = "all";
    filterDevices();
  } else {
    if (wasKnown) {
      deviceResults.set([], "");
      deviceListDirty = true;
    }
    const title = element("h2", "detail-title", visit.name || visit.instanceId);
    title.id = "missing-device-title";
    details.append(title, element("p", "status",
      "Устройства нет в текущем списке. Доступны история изменений и сохранённые копии."));
    appendDriverHistory(details, visit.instanceId, "missing-device-history");
    appendBackupHistory(details, visit.instanceId);
  }
}

async function refreshDeviceRecovery(visit) {
  const device = devicesById.get(visit.instanceId.toUpperCase());
  const previous = recoverySections();
  let sections = previous;
  if (device || deviceHistoryView.hidden) {
    const focus = document.activeElement;
    const focusedSection = previous.findIndex(section => section?.contains(focus));
    const focusWillBeHidden = (device ? deviceHistoryView : deviceInventory).contains(focus);
    renderDeviceRecovery(visit, device);
    sections = recoverySections();
    if (focusedSection >= 0) sections[focusedSection]?.focus();
    else if (focusWillBeHidden) sections[visit.history || !device ? 0 : 1]?.focus();
  }
  for (const [index, section] of sections.entries()) {
    if (recoveryReturn !== visit) return;
    if ((index === 0 && !device) || recoveryReaders.get(previous[index])?.requested) {
      const reader = recoveryReaders.get(section);
      if (reader) await reader.read().catch(reader.onError);
    }
  }
}

function restoreRecoveryLocation(goBack) {
  const origin = recoveryReturn;
  if (!origin) return;
  const refreshDevices = deviceHistoryView.hidden || deviceListDirty || selectedDeviceId !== origin.selection ||
    deviceFilter.value !== origin.filter || deviceState.value !== origin.state;
  recoveryReturn = null;
  byId("return-from-recovery").hidden = true;
  deviceHistoryView.hidden = true;
  byId("missing-device-details").replaceChildren();
  deviceInventory.hidden = false;
  deviceFilter.value = origin.filter;
  deviceState.value = origin.state;
  selectedDeviceId = origin.selection;
  if (refreshDevices) filterDevices();
  deviceScroll = origin.deviceScroll;
  devicePanes.forEach((pane, index) => { pane.scrollTop = deviceScroll[index]; });
  if (goBack) {
    selectTab(origin.tab);
    for (const [pane, scrollTop] of origin.tabScroll) pane.scrollTop = scrollTop;
    const trigger = origin.trigger?.isConnected ? origin.trigger
      : queueRows.get(origin.queueItem)?.querySelector("[data-queue-recovery]");
    focusAt(trigger && !trigger.disabled ? trigger : origin.tab, { preventScroll: true });
    window.scrollTo(0, origin.windowScroll);
  }
}

function renderQueue() {
  const list = byId("queue-list");
  const scrollTop = list.scrollTop;
  const fragment = document.createDocumentFragment();
  list.hidden = !driverQueue.length;
  byId("queue-empty").hidden = !list.hidden;
  byId("queue-open-updates").hidden = !list.hidden;
  const installed = driverQueue.filter(item => item.state === "installed").length;
  byId("queue-count").textContent = driverQueue.length
    ? `Установлено ${numberFormat.format(installed)} из ${numberFormat.format(driverQueue.length)}` : "";
  const pending = driverQueue.length - installed;
  byId("queue-tab").querySelector(".nav-count").textContent = pending ? numberFormat.format(pending) : "";
  for (const [position, item] of driverQueue.entries()) {
    const row = element("li", "");
    const header = element("div", "queue-row-heading");
    const tile = element("span", "tile", iconByClass[devicesById.get(item.instanceId.toUpperCase())?.className?.toUpperCase()] || "\uE950");
    tile.setAttribute("aria-hidden", "true");
    header.append(tile, element("strong", "", item.device), element("span",
      ["restart", "review", "interrupted"].includes(item.state) ? "badge warning" : "badge", queueStates[item.state]));
    row.append(header);
    const details = element("div", "tools");
    details.append(element("span", "label", parts(" • ", item.title === item.device ? "" : item.title,
      item.packageName,
      windowsCandidates && queueNeedsPackage(item) ? queuePackage(item).reason : "")));
    const remove = element("button", "button", "Убрать");
    remove.type = "button";
    remove.dataset.queueWrite = "";
    remove.dataset.queueRemove = "";
    remove.setAttribute("aria-label", "Убрать из очереди " + item.device);
    remove.addEventListener("click", () => {
      if (busy || !queueWritable) return;
      const position = driverQueue.indexOf(item);
      driverQueue = driverQueue.filter(entry => entry !== item);
      queuePlans.delete(item);
      if (preparedQueueItem === item || packageRetry?.queueItem === item) clearPackagePreview();
      setStatus("queue-status", "");
      saveDriverQueue();
      const adjacent = list.children[Math.min(position, driverQueue.length - 1)];
      if (adjacent) {
        adjacent.tabIndex = -1;
        adjacent.focus();
      } else {
        byId("queue-tab").focus();
      }
    });
    const actions = element("div", "tools");
    if (item.state === "pending") {
      for (const [offset, arrow, text] of [[-1, "↑", "Выше"], [1, "↓", "Ниже"]]) {
        if (driverQueue[position + offset]?.state !== "pending") continue;
        const move = element("button", "button", arrow);
        move.type = "button";
        move.dataset.queueWrite = "";
        move.title = text;
        move.setAttribute("aria-label", text + " в очереди · " + item.device);
        move.addEventListener("click", () => {
          if (busy || !queueWritable || !row.isConnected) return;
          const index = driverQueue.indexOf(item);
          const destination = index + offset;
          [driverQueue[index], driverQueue[destination]] = [driverQueue[destination], item];
          const queuedPackage = preparedQueueItem ?? packageRetry?.queueItem;
          if (queuedPackage && queuedPackage !== nextQueueItem()) clearPackagePreview();
          setStatus("queue-status", "Порядок очереди изменён.", "ok");
          saveDriverQueue();
          list.children[destination].querySelector("button").focus();
        });
        actions.append(move);
      }
    }
    if (["installed", "restart", "review", "interrupted"].includes(item.state)) {
      const known = devicesById.has(item.instanceId.toUpperCase());
      const history = element("button", "button", known ? "К восстановлению" : "К истории и резервным копиям");
      history.type = "button";
      history.dataset.queueRecovery = "";
      history.setAttribute("aria-label", (known ? "Параметры восстановления · " : "История и резервные копии · ") + item.device);
      history.addEventListener("click", () => openDeviceRecovery(item.instanceId, history, {
        history: item.state === "installed", historyId: item.historyId, queueItem: item
      }));
      actions.append(history);
    }
    actions.append(remove);
    details.append(actions);
    row.append(details);
    queueRows.set(item, row);
    renderQueuePlan(item);
    fragment.append(row);
  }
  list.replaceChildren(fragment);
  list.scrollTop = scrollTop;
  updateQueueActions();
  refreshShownUpdate?.();
}

async function prepareNextInQueue() {
  const item = nextQueueItem();
  if (busy || !queueWritable || !item || !inventory) return;
  const { action, index, packageKey } = queueNextAction(item);
  if (action === "wait") return;
  if (action === "row") {
    queueRows.get(item)?.querySelector("[data-queue-remove]")?.focus();
    return;
  }
  if (action === "hidden" || action === "choose-package") {
    showHiddenUpdates = action === "hidden";
    updateDevice = showHiddenUpdates ? null
      : devicesById.get(item.instanceId.toUpperCase()) ?? { instanceId: item.instanceId, name: item.device };
    updateFilter.value = "";
    displayUpdateResults(item.key);
    selectTab(byId("updates-tab"), true);
    return;
  }
  if (action === "search") {
    await checkQueue();
    if (!byId("queue").hidden && !byId("queue-next").disabled) byId("queue-next").focus();
    return;
  }
  if (action === "prepared") {
    selectTab(byId("packages-tab"), true);
    return;
  }
  if (action === "history") {
    await operation(async () => {
      await refreshInventory();
      recentDriverChangesDirty = true;
      const changes = await invoke("list_driver_changes", { instanceId: item.instanceId });
      const change = queueHistoryRecord(item, changes);
      const previousState = item.state;
      const saveResult = state => {
        item.state = state;
        if (!saveDriverQueue(() => { item.state = previousState; })) {
          throw Error("Не удалось сохранить результат в очереди. Повторите проверку результата.");
        }
      };
      if (!change) {
        if (item.state === "interrupted" && /^[\da-f]{32}$/i.test(item.historyId)) {
          saveResult("review");
          setStatus("queue-status", "В журнале нет результата этой попытки. Проверьте текущий драйвер и подготовьте пакет повторно.", "warning");
          return;
        }
        setStatus("queue-status", "Запись установки не найдена. Откройте устройство и проверьте его историю.", "warning");
        return;
      }
      if (item.historyId) updateDriverResultFromHistory(item.instanceId, change);
      if (change.outcome === "started") {
        setStatus("queue-status", "В журнале есть начало установки. Откройте устройство и проверьте состояние драйвера.", "warning");
        return;
      }
      if (change.outcome === "restart_required") {
        setStatus("queue-status", "Windows ещё не подтвердила результат. Если компьютер уже перезагружен, проверьте драйвер в карточке устройства.", "warning");
        return;
      }
      saveResult(change.outcome === "applied" ? "installed" : change.outcome === "cancelled" ? "pending" : "review");
      setStatus("queue-status", item.state === "installed" ? "Windows подтвердила обновление."
        : item.state === "pending" ? "Установка была отменена. Пакет можно подготовить повторно."
        : "Проверьте состояние устройства в истории.",
        item.state === "installed" ? "ok" : "warning");
    }, error => setStatus("queue-status", parts(" ", "Не удалось проверить результат.", errorDetails(error)), "error"));
    return;
  }
  item.state = "pending";
  setStatus("queue-status", "");
  saveDriverQueue();
  selectTab(byId("packages-tab"), true);
  inspectPackage(undefined, { key: item.key, index, packageKey, instanceId: item.instanceId }, item);
}

function queueHistoryRecord(item, changes) {
  const updates = changes.filter(entry => entry.action === "update");
  if (item.historyId) return updates.find(entry => entry.historyId === item.historyId);
  if (item.historyId === null) return undefined;
  // shortcut: v0.7.0 did not store history IDs, so only accept an unambiguous legacy record.
  const legacy = updates.filter(entry => Date.parse(entry.time) >= item.attemptedAt);
  return legacy.length === 1 ? legacy[0] : undefined;
}

function verifiedCounts(driver) {
  return numberFormat.format(driver.verifiedFiles ?? 0) + " из " + numberFormat.format(driver.fileCount ?? 0);
}

function issueTitle(issue) {
  const nativeCode = Number.isInteger(issue.nativeCode)
    ? "Код Windows 0x" + (issue.nativeCode >>> 0).toString(16).padStart(8, "0").toUpperCase()
    : "";
  return [issueLabels[keyOf(issue.code)] ?? String(issue.code || "Ошибка проверки пакета"), parts("\n", issue.item, nativeCode)];
}

function appendInstallationPlan(parent, report, driver, matches) {
  const distinct = new Map();
  for (const match of matches) {
    if (match.instanceId) distinct.set(match.instanceId.toLowerCase(), match);
  }
  if (!distinct.size || !report.inspectionId) return;

  const section = detailGroup(parent, "План установки");
  section.classList.add("step");
  const form = element("form", "plan-form");
  const label = element("label", "label", "Устройство для установки");
  label.htmlFor = "plan-device";
  const select = element("select", "plan-device");
  select.id = "plan-device";
  const names = new Map();
  for (const match of distinct.values()) names.set(match.deviceName, (names.get(match.deviceName) ?? 0) + 1);
  for (const match of distinct.values()) {
    const name = match.deviceName || match.instanceId;
    const option = element("option", "", names.get(match.deviceName) > 1 && match.deviceName
      ? name + " • " + match.instanceId : name);
    option.value = match.instanceId;
    select.append(option);
  }
  const submit = element("button", "button", "Показать план");
  submit.type = "submit";
  const status = element("p", "status");
  status.id = "plan-status";
  status.setAttribute("role", "status");
  const output = element("div", "plan-result");
  form.append(label, select, submit);
  section.append(form, status, output);

  const controls = { select, submit, output };
  planControls = controls;
  updatePlanActions();
  select.addEventListener("change", () => {
    output.replaceChildren();
    setStatus("plan-status", "");
  });
  form.addEventListener("submit", event => {
    event.preventDefault();
    if (!select.value || planControls !== controls) return;
    const instanceId = select.value;
    operation(async () => {
      output.replaceChildren();
      setStatus("plan-status", "Подготовка плана…", "busy");
      const selection = {
        inspectionId: report.inspectionId, infPath: driver.infPath, instanceId
      };
      const plan = await invoke("preview_installation", selection);
      if (planControls !== controls || select.value !== instanceId) return;
      renderInstallationPlan(controls, plan, selection, driver.filesVerified && !driver.issues?.length);
      setStatus("plan-status", "План установки готов.", "ok");
    }, error => {
      if (handleStalePackage(error, report.inspectionId)) return;
      if (planControls === controls && select.value === instanceId) {
        setStatus("plan-status", parts(" ", "Не удалось подготовить план.", errorDetails(error)), "error");
      }
    });
  });
}

function renderInstallationPlan(controls, plan, selection, packageVerified) {
  const { output } = controls;
  const comparison = element("div", "plan-comparison");
  appendFields(detailGroup(comparison, "Текущий драйвер"), [
    ["INF", plan.currentInf], ["Поставщик", plan.currentProvider], ["Версия", plan.currentVersion]
  ]);
  appendFields(detailGroup(comparison, "Предлагаемый драйвер"), [
    ["INF", plan.proposedInf], ["Поставщик", plan.proposedProvider], ["Версия", plan.proposedVersion]
  ]);
  // The wrapper is the size container: container-type implies style containment, which would restart the step counter inside the plan output.
  const compare = element("div", "plan-compare");
  compare.append(comparison);
  output.append(compare);

  const matchReason = matchReasons[keyOf(plan.matchKind)];
  const facts = element("div", "facts");
  output.append(facts);
  appendFields(facts, [
    ["Устройство", parts("\n", plan.deviceName, plan.instanceId)],
    ["Совпадение", parts(" • ", matchReason, plan.matchedId)],
    ["Раздел INF", (plan.installSections ?? []).join(", ")],
    ["Платформа", parts(" • ", plan.targetWindows, plan.targetArchitecture)],
    ["SHA-256 пакета", plan.packageSha256],
    ["Сверка с CAT", plan.filesVerified ? "Подтверждена" : "Не подтверждена"],
    ["Источник для отката", rollbackLabels[plan.rollbackState] ?? "Не определён"]
  ]);
  let missingBackup;
  if (plan.blockers?.length) {
    const section = detailGroup(output, "Что мешает установке");
    const list = element("ul", "plan-blockers");
    for (const code of plan.blockers) {
      const label = code === "backup_not_created" && plan.rollbackState === "inbox_available"
        ? "Сохраните запись для отката к встроенному драйверу."
        : blockerLabels[code] ?? String(code);
      const item = element("li", "", label);
      if (code === "backup_not_created") missingBackup = item;
      list.append(item);
    }
    section.append(list);
  }

  const inbox = plan.rollbackState === "inbox_available";
  if (!packageVerified && devicesById.has(selection.instanceId.toUpperCase())) {
    const recovery = element("button", "button", "К истории и резервным копиям");
    recovery.type = "button";
    recovery.dataset.driverAction = "";
    recovery.addEventListener("click", () => openDeviceRecovery(selection.instanceId, recovery));
    output.append(recovery);
  }
  if ((inbox || plan.rollbackState === "source_available") && plan.currentVersion?.trim() && plan.currentInf?.trim()) {
    const args = { ...selection, inspectionId: plan.inspectionId, currentInf: plan.currentInf, currentVersion: plan.currentVersion };
    const eligible = packageVerified && plan.blockers.every(code => code === "backup_not_created");
    if (inbox && eligible) {
      output.append(element("p", "label", "Windows сравнит приоритет пакетов перед установкой."));
    }
    appendDriverBackup(controls, args, missingBackup, eligible, inbox, plan.proposedVersion);
  }
}

function appendDriverBackup(controls, args, missingBackup, eligible, inbox, proposedVersion) {
  const section = detailGroup(controls.output, inbox ? "Встроенный драйвер для отката" : "Резервная копия текущего драйвера");
  section.classList.add("step");
  const create = element("button", "button", inbox ? "Сохранить запись для отката" : "Создать резервную копию");
  create.type = "button";
  create.dataset.driverAction = "";
  const actions = element("div", "tools");
  actions.append(create);
  const reuse = eligible ? element("button", "button", inbox ? "Использовать сохранённую запись" : "Использовать последнюю копию") : null;
  if (reuse) {
    reuse.type = "button";
    reuse.dataset.driverAction = "";
    actions.append(reuse);
  }
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const selectedBackup = element("div");
  section.append(actions, status, selectedBackup);
  updatePlanActions();

  const isCurrent = () =>
    planControls === controls && controls.select.value === args.instanceId && section.isConnected;
  function showBackup(backup, message) {
    if (!isCurrent()) return;
    if (missingBackup?.isConnected) {
      const blockers = missingBackup.parentElement;
      missingBackup.remove();
      if (!blockers.childElementCount) blockers.parentElement.remove();
    }
    setBackupStatus(status, message, "ok");
    selectedBackup.replaceChildren();
    appendFields(selectedBackup, [
      [backup.inbox ? "Папка записи" : "Папка резервной копии", backup.directory], ["Текущий INF", backup.publishedInf],
      backup.inbox ? ["Источник", "Хранилище Windows"] : ["Файлов", numberFormat.format(backup.fileCount)],
      ["SHA-256 манифеста", backup.sha256],
      ["Создана", backupDate(backup.createdAt)]
    ]);
    appendBackupVerification(selectedBackup, {
      directory: backup.directory, expectedSha256: backup.sha256, instanceId: args.instanceId
    }, isCurrent, null, (result, verification) => {
      if (eligible && verification.restoreSupported) {
        const install = detailGroup(result, "Установка");
        install.classList.add("step");
        appendDriverChangeAction(install, { selection: {
          ...args, backupDirectory: backup.directory, backupSha256: verification.sha256
        } }, "apply_driver_update", undefined, proposedVersion);
      }
    }, inbox);
  }

  create.addEventListener("click", () => operation(async () => {
    if (!isCurrent()) return;
    setBackupStatus(status, inbox ? "Сохранение записи о встроенном драйвере…" : "Создание резервной копии…", "busy");
    const backup = await invoke("create_driver_backup", args);
    backupLibrary = null;
    filterBackupLibrary();
    showBackup(backup, inbox ? "Запись для отката сохранена." : "Резервная копия сохранена.");
  }, error => {
    if (handleStalePackage(error, args.inspectionId)) return;
    if (isCurrent()) setBackupStatus(status,
      parts(" ", inbox ? "Не удалось сохранить запись для отката." : "Не удалось создать резервную копию.", errorDetails(error)), "error");
  }));

  reuse?.addEventListener("click", () => operation(async () => {
    if (!isCurrent()) return;
    setBackupStatus(status, "Поиск сохранённой копии…", "busy");
    const backups = await invoke("list_driver_backups", { instanceId: args.instanceId });
    if (!isCurrent()) return;
    const matching = backups.find(backup => backupMatchesBinding(backup, args.currentInf, args.currentVersion, inbox));
    if (!matching) {
      setBackupStatus(status, inbox ? "Подходящей записи для отката нет." : "Подходящей сохранённой копии нет.", "warning");
      return;
    }
    showBackup(matching, inbox ? "Сохранённая запись выбрана." : "Сохранённая копия выбрана.");
  }, error => {
    if (isCurrent()) setBackupStatus(status,
      parts(" ", "Не удалось найти сохранённую копию.", errorDetails(error)), "error");
  }));
}

function backupMatchesBinding(backup, inf, version, inbox) {
  return backup.sha256 && Boolean(backup.inbox) === inbox && backup.driverVersion === version
    && backup.publishedInf?.toLowerCase() === inf?.toLowerCase();
}

function appendBackupVerification(section, args, isCurrent, device, afterVerified, inbox = false) {
  const button = element("button", "button", inbox ? "Проверить запись для отката" : "Проверить копию для отката");
  button.type = "button";
  button.dataset.driverAction = "";
  button.disabled = busy;
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const result = element("div");
  section.append(button, status, result);

  button.addEventListener("click", () => {
    if (!isCurrent()) return;
    operation(async () => {
      result.replaceChildren();
      setBackupStatus(status, "Проверка источника отката и выбранного устройства…", "busy");
      const verification = await invoke("verify_driver_backup", args);
      if (!isCurrent()) return;
      const message = verification.inbox
        ? "Windows подтвердила встроенный драйвер, раздел INF и его версию."
        : verification.originalHashChecked
        ? "Контрольные суммы совпали, подпись CAT и совместимость подтверждены."
        : "Подпись CAT, файлы и совместимость подтверждены. Сохранённая контрольная сумма манифеста отсутствует.";
      setBackupStatus(status, message, verification.originalHashChecked ? "ok" : "warning");
      appendFields(result, [
        ["INF резервной копии", verification.publishedInf],
        ["Версия драйвера", verification.driverVersion],
        verification.inbox ? ["Источник", "Хранилище Windows"] : ["Повторно проверено файлов", numberFormat.format(verification.fileCount)],
        ["Вычисленный SHA-256 манифеста", verification.sha256]
      ]);
      if (verification.restoreSupported && device?.driverInfPath && device?.driverVersion) {
        const preview = element("div", "recovery-preview");
        preview.append(element("strong", "", "Изменение для этого устройства"));
        appendFields(preview, [
          ["Сейчас", parts(" · ", device.driverVersion, device.driverInfPath)],
          ["Версия для восстановления", parts(" · ", verification.driverVersion, verification.publishedInf)]
        ]);
        preview.append(element("p", "label", "Windows запросит разрешение и подтверждение. Может понадобиться перезагрузка."));
        result.append(preview);
        appendDriverChangeAction(result, {
          ...args, expectedSha256: verification.sha256,
          currentInf: device.driverInfPath, currentVersion: device.driverVersion
        }, "restore_driver_backup", undefined, verification.driverVersion);
      } else if (device) {
        result.append(element("p", "status", verification.restoreSupported
          ? "Текущий драйвер не определён. Обновите список устройств перед восстановлением."
          : "Эту копию нельзя применить к устройству. Выберите другую копию."));
      }
      afterVerified?.(result, verification);
    }, error => {
      if (isCurrent()) {
        setBackupStatus(status, parts(" ", "Не удалось проверить копию для отката.", errorDetails(error)), "error");
      }
    });
  });
  return button;
}

function appendDriverChangeAction(parent, args, command, onNoBackup, selectedVersion) {
  const update = command === "apply_driver_update";
  const system = command === "rollback_driver_with_windows";
  const button = element("button", system ? "button" : "button primary", system
    ? "Откатить средствами Windows" : update ? "Установить обновление" : "Восстановить драйвер");
  button.type = "button";
  button.dataset.driverAction = "";
  button.disabled = busy;
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const pointLabel = element("label", "label");
  pointLabel.title = "Windows может удалить старые точки восстановления и предыдущие версии файлов, чтобы освободить место. " +
    "Создание точки может занять несколько минут.";
  const pointBox = element("input");
  pointBox.type = "checkbox";
  pointBox.dataset.driverAction = "";
  pointBox.disabled = busy;
  try {
    pointBox.checked = localStorage.getItem(restorePointStorage) === "1";
  } catch {
    // The choice only lasts for this page when local storage is disabled.
  }
  pointBox.addEventListener("change", () => {
    try {
      localStorage.setItem(restorePointStorage, pointBox.checked ? "1" : "0");
    } catch {
      // Not saved; the box still applies to the next change from this page.
    }
  });
  pointLabel.append(pointBox, " Создать точку восстановления Windows");
  // Display only: what the native confirmation will ask, and what a restore point is not.
  const hint = element("p", "label point-hint", "Точка восстановления Windows — снимок системных файлов и параметров. Это не резервная копия драйвера.");
  if (update || system) {
    const consequences = element("ul", "consequences");
    if (update) consequences.append(element("li", "", "Перед установкой сохранён источник для отката этого драйвера."));
    consequences.append(element("li", "", "Windows запросит права администратора, затем приложение покажет окно подтверждения с текущим драйвером. Ответ «Нет» оставит драйвер без изменений."),
      element("li", "", "Может понадобиться перезагрузка Windows."));
    parent.append(consequences);
  }
  parent.append(pointLabel, hint, button, status);

  button.addEventListener("click", async () => {
    if (!button.isConnected) return;
    const restorePoint = pointBox.checked;
    let refreshMessage = "";
    let refreshTone = "ok";
    let historySaved = true;
    let noSystemBackup = false;
    let queueOutcome = null;
    let result;
    const queued = update && queueWritable && preparedQueueItem && args.selection
      && packageReport?.inspectionId === args.selection.inspectionId
      && preparedQueueItem.instanceId.toUpperCase() === args.selection.instanceId.toUpperCase() ? preparedQueueItem : null;
    await operation(async () => {
      setBackupStatus(status, parts(" ", "Ожидание разрешения Windows и подтверждения…",
        restorePoint ? "Создание точки восстановления может занять несколько минут." : ""), "busy");
      let request = update ? { ...args, selection: { ...args.selection, restorePoint } } : { ...args, restorePoint };
      if (queued) {
        const previousState = queued.state;
        const previousHistoryId = queued.historyId;
        const hadHistoryId = Object.hasOwn(queued, "historyId");
        const operationId = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, "0")).join("");
        queued.state = "installing";
        queued.historyId = operationId;
        if (!saveDriverQueue(() => {
          queued.state = previousState;
          if (hadHistoryId) queued.historyId = previousHistoryId;
          else delete queued.historyId;
        })) {
          setBackupStatus(status, "Не удалось сохранить очередь. Восстановите доступ к хранилищу и повторите установку.", "error");
          return;
        }
        request = { ...request, selection: { ...request.selection, operationId } };
        queueOutcome = "unknown";
      }
      recentDriverChangesDirty = true;
      const { outcome, historySaved: recorded, historyId, restorePoint: point } = await invoke(command, request);
      if (queued) {
        if (historyId !== queued.historyId) throw Error("Идентификатор результата установки не совпал с идентификатором попытки.");
        queueOutcome = outcome ?? "unknown";
      }
      historySaved = recorded;
      const { instanceId, currentVersion } = args.selection ?? args;
      const device = devicesById.get(instanceId.toUpperCase());
      result = { action: update ? "update" : system ? "system_rollback" : "restore",
        outcome, instanceId, historyId, historySaved, selectedVersion,
        restorePoint: point, restorePointAsked: restorePoint,
        device: deviceName(device?.name) || queued?.device || instanceId,
        previousVersion: currentVersion ?? device?.driverVersion };
      saveDriverResult(result);
      if (outcome === "applied") {
        refreshMessage = update ? "Обновление установлено. Список устройств обновлён."
          : "Драйвер восстановлен. Список устройств обновлён.";
      } else if (outcome === "partial" || outcome === "unchanged") {
        refreshTone = "warning";
        refreshMessage = outcome === "partial"
          ? "Windows привязала драйвер. Проверьте состояние устройства."
          : "Windows оставила прежний драйвер. Список устройств обновлён.";
      } else if (outcome === "restart_required") {
        button.hidden = true;
        const message = update
          ? "Чтобы завершить установку обновления, перезагрузите Windows."
          : "Чтобы завершить восстановление, перезагрузите Windows.";
        setBackupStatus(status, parts(" ", message, recorded ? null : "Историю записать не удалось."), "warning");
        setStatus("inventory-status", message, "warning");
      } else if (outcome === "no_backup") {
        noSystemBackup = true;
        setBackupStatus(status, "У Windows нет предыдущего драйвера для отката. Проверьте сохранённые копии.", "warning");
      } else if (outcome === "cancelled") {
        setBackupStatus(status, update ? "Установка обновления отменена." : "Восстановление отменено.");
      } else {
        setBackupStatus(status, parts(" ", "Windows не подтвердила операцию. Подробности показаны в системном окне.", recorded ? null : "Историю записать не удалось."), "error");
      }
      const note = restorePointNote(restorePoint, outcome, point);
      if (note) {
        const [text, tone] = status.dataset.tone === "busy" ? ["", ""] : [status.textContent, status.dataset.tone];
        setBackupStatus(status, parts(" ", text, note[0]), tone === "error" ? "error" : note[1] === "warning" ? "warning" : tone || note[1]);
      }
    }, error => {
      if (update && handleStalePackage(error, args.selection.inspectionId)) {
        if (queueOutcome === "unknown") queueOutcome = "stale";
        return;
      }
      setBackupStatus(status,
        parts(" ", update ? "Не удалось запустить установку." : "Не удалось запустить восстановление.", errorDetails(error)), "error");
    });
    if (queued && queueOutcome) {
      const attemptId = queued.historyId;
      if (queueOutcome === "stale") {
        queued.historyId = null;
        queuePlans.delete(queued);
      }
      queued.state = !historySaved || queueOutcome === "unknown" ? "interrupted"
        : queueOutcome === "cancelled" ? "pending" : queueOutcome === "applied" ? "installed"
        : queueOutcome === "restart_required" ? "restart" : "review";
      saveDriverQueue(() => {
        queued.state = "interrupted";
        queued.historyId = attemptId;
      });
      if (queued.state === "interrupted") clearPackagePreview();
      if (queueOutcome !== "cancelled" || queued.state === "interrupted") {
        preparedQueueItem = null;
        setStatus("queue-status", queued.state === "installed" ? "Драйвер установлен. Можно подготовить следующий."
          : queued.state === "restart" ? "Перезагрузите Windows перед продолжением очереди."
          : queueOutcome === "stale" && queued.state === "review" ? packageStale : "Очередь остановлена. Проверьте результат установки.",
          queued.state === "installed" ? "ok" : "warning");
        if (queued.state !== "review") selectTab(byId("queue-tab"), true);
      }
    }
    if (noSystemBackup) onNoBackup?.();
    if (refreshMessage && queued?.state !== "interrupted") {
      const previousInventory = inventory;
      await scan(parts(" ", refreshMessage, historySaved ? null : "Историю записать не удалось."),
        historySaved ? refreshTone : "warning");
      if (system && lastDriverResult === result && inventory !== previousInventory &&
          ["applied", "partial"].includes(result.outcome)) {
        result.selectedVersion = devicesById.get(result.instanceId.toUpperCase())?.driverVersion;
        saveDriverResult(result);
      }
    }
  });
}

const packageResults = resultList("package", driver => ({
  title: packageLabel(driver),
  subtitle: parts(" • ", driver.infPath, shortName(driver.driverProvider)),
  trailing: driver.driverVersion,
  icon: "\uE8B7",
  badge: driver.issues?.length ? "Замечания" : "",
  warning: Boolean(driver.issues?.length)
}), driver => {
  const details = byId("package-details");
  planControls = null;
  details.replaceChildren();
  details.scrollTop = 0;
  if (!packageReport) {
    details.append(element("p", "empty", "Выберите INF, ZIP или CAB для проверки"));
    return;
  }
  const hero = element("div", "detail-hero");
  const tile = element("span", "tile", "\uE8B7");
  tile.setAttribute("aria-hidden", "true");
  const heading = element("div", "");
  heading.append(element("h3", "detail-title", driver ? packageLabel(driver) : packageReport.name));
  hero.append(tile, heading);
  details.append(hero);
  if (driver) {
    const check = detailGroup(details, "Проверка пакета");
    check.classList.add("step", "facts");
    appendFields(check, [
      ["Файл INF", driver.infPath], ["Поставщик", driver.driverProvider], ["Версия", driver.driverVersion],
      ["Каталог CAT", driver.catalogName || "Не указан"],
      ["Сверено файлов с каталогом", verifiedCounts(driver)],
      ["Проверка содержимого", driver.filesVerified ? "Файлы подтверждены каталогом" : "Файлы подтверждены не полностью"]
    ]);
    if (driver.issues?.length) appendFields(detailGroup(check, "Замечания"), driver.issues.map(issueTitle));
    const matches = (driver.candidates ?? []).map(candidate => ({
      instanceId: candidate.instanceId,
      deviceName: candidate.name,
      hardwareIdentifier: candidate.matchedId,
      kind: candidate.matchKind
    }));
    appendMatches(check, matches,
      (driver.issues ?? []).some(issue => ["invalidinf", "devicematchunavailable"].includes(keyOf(issue.code)))
        ? "Сопоставить INF с устройствами не удалось." : undefined);
    check.append(element("p", "label", "Совпадение ИД показывает, что INF подходит устройству. Целостность пакета подтверждает только проверка по каталогу CAT."));
    if (driver.filesVerified && !driver.issues?.length) {
      appendBundleExport(details, packageReport, driver);
    } else {
      details.append(element("p", "label", "Установка недоступна, пока пакет не пройдёт полную проверку."));
    }
    appendInstallationPlan(details, packageReport, driver, matches);
  }
  appendFields(detailGroup(details, "Исходный пакет"), [["Имя", packageReport.name], ["SHA-256", packageReport.sha256]]);
});

function appendBundleExport(parent, report, driver) {
  const section = detailGroup(parent, "Перенос пакета");
  const actions = element("div", "tools");
  const button = element("button", "button", "Сохранить ZIP для другого ПК");
  button.type = "button";
  button.dataset.bundleAction = "";
  button.disabled = busy;
  const status = element("p", "status");
  status.setAttribute("role", "status");
  const add = element("button", "button", "Добавить в офлайн-набор");
  add.id = "stage-offline-driver";
  add.type = "button";
  add.setAttribute("aria-controls", "offline-set-list");
  add.setAttribute("aria-disabled", String(busy));
  actions.append(button, add);
  section.append(actions, status);
  button.addEventListener("click", () => operation(async () => {
    setBackupStatus(status, "Подготовка ZIP…", "busy");
    const saved = await invoke("export_driver_bundle", {
      inspectionId: report.inspectionId,
      infPath: driver.infPath
    });
    setBackupStatus(status, saved
      ? "ZIP сохранён. На другом ПК откройте его на вкладке «Пакеты»." : "", saved ? "ok" : "");
  }, error => {
    if (handleStalePackage(error, report.inspectionId)) return;
    setBackupStatus(status, parts(" ", "Не удалось сохранить ZIP.", errorDetails(error)), "error");
  }));
  add.addEventListener("click", () => operation(async () => {
    setBackupStatus(status, "Добавление драйвера…", "busy");
    renderStagedOfflineDrivers(await invoke("stage_offline_driver", {
      inspectionId: report.inspectionId,
      infPath: driver.infPath
    }));
    setBackupStatus(status, `Драйвер в офлайн-наборе. Добавлено: ${numberFormat.format(stagedOfflineDrivers.length)}.`, "ok");
  }, error => {
    if (handleStalePackage(error, report.inspectionId)) return;
    setBackupStatus(status, parts(" ", "Не удалось добавить драйвер в набор.", errorDetails(error)), "error");
  }));
}

function renderStagedOfflineDrivers(drivers) {
  stagedOfflineDrivers = drivers;
  const list = byId("offline-set-list");
  const active = document.activeElement;
  const focusedIndex = list.contains(active) ? active.dataset.offlineRemove : undefined;
  list.replaceChildren(...drivers.map((name, index) => {
    const row = element("li", "label");
    const remove = element("button", "button", "Убрать");
    remove.type = "button";
    remove.dataset.offlineRemove = String(index);
    remove.setAttribute("aria-label", `Убрать ${name} из офлайн-набора`);
    remove.addEventListener("click", () => operation(async () => {
      renderStagedOfflineDrivers(await invoke("remove_offline_driver", { index }));
      setStatus("offline-set-status", `Драйвер ${name} убран из списка.`, "ok");
    }, error => setStatus("offline-set-status",
      parts(" ", "Не удалось убрать драйвер из списка.", errorDetails(error)), "error")));
    row.append(element("span", "", name), remove);
    return row;
  }));
  list.hidden = !drivers.length;
  byId("offline-set-count").textContent = drivers.length ? ` (${numberFormat.format(drivers.length)})` : "";
  byId("offline-set-hint").hidden = drivers.length >= 2;
  if (focusedIndex !== undefined) {
    const adjacent = list.children[Math.min(Number(focusedIndex), drivers.length - 1)];
    (adjacent?.querySelector("button") ?? byId("open-offline-set")).focus();
  }
}

async function openOfflineSet() {
  const open = byId("open-offline-set");
  const select = byId("offline-set-package");
  let opened = false;
  await operation(async () => {
    const status = byId("offline-set-status");
    const previousText = status.textContent;
    const previousTone = status.dataset.tone;
    setStatus("offline-set-status", "Открытие офлайн-набора…", "busy");
    const names = await invoke("open_offline_set");
    if (names == null) {
      setStatus("offline-set-status", previousText, previousTone);
      return;
    }
    if (packageSource?.offlineIndex != null || packageRetry?.offlineIndex != null) clearPackagePreview();
    const prompt = element("option", "", "Выберите пакет");
    prompt.value = "";
    const repeatedNames = new Set(names.filter((name, index) => names.indexOf(name) !== index));
    select.replaceChildren(prompt, ...names.map((name, index) => {
      const option = element("option", "", repeatedNames.has(name) ? `${name} (пакет ${index + 1})` : name);
      option.value = String(index);
      return option;
    }));
    opened = names.length > 0;
    byId("offline-set-picker").hidden = !opened;
    setStatus("offline-set-status", opened ? "Набор открыт. Выберите пакет для проверки." : "В наборе нет пакетов.",
      opened ? "ok" : "warning");
  }, error => setStatus("offline-set-status",
    parts(" ", "Не удалось открыть офлайн-набор.", errorDetails(error)), "error"));
  if (opened && document.activeElement === open) select.focus();
}

function updateOfflineSetActions() {
  byId("export-offline-set").disabled = stagedOfflineDrivers.length < 2;
  byId("clear-offline-set").disabled = !stagedOfflineDrivers.length;
  const select = byId("offline-set-package");
  select.disabled = busy;
  byId("inspect-offline-package").disabled = !inventory || select.value === "";
  for (const id of ["open-offline-set", "export-offline-set", "clear-offline-set", "inspect-offline-package", "stage-offline-driver"]) {
    byId(id)?.setAttribute("aria-disabled", String(busy));
  }
  for (const button of byId("offline-set-list").querySelectorAll("[data-offline-remove]")) {
    button.setAttribute("aria-disabled", String(busy));
  }
}

function updatePlanActions() {
  if (!planControls) return;
  planControls.select.disabled = busy;
  planControls.submit.disabled = busy;
  for (const button of planControls.output.querySelectorAll("[data-driver-action]")) {
    button.disabled = busy;
  }
}

function updateActions() {
  byId("scan").disabled = busy;
  byId("retry-scan").disabled = busy;
  byId("search-updates").disabled = busy;
  byId("check-app-update").disabled = busy || appDownloadActive;
  byId("open-device-profile").disabled = busy;
  byId("refresh-backups").disabled = busy;
  byId("backup-all").disabled = busy;
  byId("show-backup-library").disabled = busy;
  byId("show-recent-changes").disabled = busy;
  for (const button of byId("recent-change-list").querySelectorAll("[data-recent-change-open]")) {
    if (busy) button.setAttribute("aria-disabled", "true");
    else button.removeAttribute("aria-disabled");
  }
  backupFilter.disabled = busy || !backupLibrary;
  byId("reset-backup-filters").disabled = backupFilter.disabled;
  byId("clear-update-device").disabled = busy;
  byId("driver-result-recovery").disabled = busy;
  updateDeviceAction();
  updateQueueBatchControls();
  updateQueueActions();
  updateFilter.disabled = busy || (!windowsCandidates && !cachedUpdates && !showHiddenUpdates);
  updateProvider.disabled = updateSort.disabled = byId("reset-update-filters").disabled = updateFilter.disabled;
  for (const id of ["export-report", "manage-catalog", "open-catalog", "show-hidden-updates", "open-package", "download-package", "retry-package"]) {
    byId(id).disabled = busy || !inventory;
  }
  packageAddress.readOnly = busy;
  for (const button of document.querySelectorAll("#devices [data-driver-action], #backup-details [data-driver-action]")) {
    button.disabled = busy || button.hasAttribute("data-too-large");
  }
  for (const control of document.querySelectorAll("#update-details [data-update-action], #update-actions [data-update-action]")) {
    control.disabled = busy || (control.hasAttribute("data-queue-write") && !queueWritable) || control.hasAttribute("data-unavailable");
  }
  for (const button of byId("package-details").querySelectorAll("[data-bundle-action]")) {
    button.disabled = busy;
  }
  updateOfflineSetActions();
  updatePlanActions();
}

async function operation(work, onError) {
  if (busy) return;
  busy = true;
  updateActions();
  try {
    await work();
  } catch (error) {
    onError(error);
  } finally {
    busy = false;
    updateActions();
    if (work !== readRecentDriverChanges && recentDriverChangesDirty && recentDriverChangesVisible()) {
      requestAnimationFrame(refreshRecentDriverChanges);
    }
  }
}

function errorDetails(error) {
  return typeof error === "string" ? error : typeof error?.message === "string" ? error.message : "";
}

function handleStalePackage(error, inspectionId) {
  if (errorDetails(error) !== packageStale) return false;
  if (packageReport?.inspectionId !== inspectionId) return true;
  const source = packageSource;
  const queueItem = preparedQueueItem;
  if (byId("package-details").contains(document.activeElement)) byId("packages-tab").focus();
  clearPackagePreview();
  setPackageRetry(source);
  byId("return-to-queue").hidden = !queueItem;
  setStatus("package-status", source ? packageStale : parts(" ", packageStale, "Откройте исходный файл заново."), "warning");
  return true;
}

function clearPackagePreview(message = "Здесь появятся INF из пакета") {
  byId("package-count").textContent = "";
  packageReport = null;
  packageSource = null;
  preparedQueueItem = null;
  setPackageRetry(null);
  byId("return-to-queue").hidden = true;
  packageResults.set([], message);
  setStatus("package-status", "");
}

function resetChecks() {
  byId("update-count").textContent = "";
  clearPackagePreview();
  queuePlans.clear();
  windowsCandidates = null;
  lastUpdateCheck = null;
  queueCandidateSource = null;
  queueCandidatesByKey.clear();
  windowsSearchPartial = false;
  updateDevice = null;
  showHiddenUpdates = false;
  displayUpdateResults();
  renderQueue();
  setStatus("update-status", "");
  byId("retry-update-search").hidden = true;
}

async function refreshInventory(message = "Сканирование завершено", tone = "ok", keepCache = false) {
  if (!keepCache) cachedUpdates = null;
  setStatus("inventory-status", "Сканирование устройств…", "busy");
  if (!inventory) byId("device-empty").textContent = "Чтение списка устройств Windows…";
  inventory = await invoke("scan_inventory");
  const retry = byId("retry-scan");
  const retryFocused = document.activeElement === retry;
  retry.hidden = true;
  if (retryFocused) deviceFilter.focus();
  catalogResults.clear();
  byId("device-details").querySelector("[data-catalog-results]")?.remove();
  devices = [...inventory.devices].sort(deviceOrder);
  devicesById = new Map(devices.map(device => [device.instanceId.toUpperCase(), device]));
  const computer = inventory.computer;
  byId("computer").textContent = readable(parts(" ", computer.manufacturer, computer.model, computer.systemSku));
  byId("system").textContent = readable(parts(" • ", computer.windowsVersion, computer.architecture));
  const date = new Date(inventory.capturedAt);
  const time = byId("scan-time");
  if (!Number.isNaN(date.getTime())) {
    time.dateTime = date.toISOString();
    time.textContent = "Сканирование " + checkTime(date);
  }
  deviceListDirty = true;
  if (!byId("devices").hidden && !recoveryReturn) filterDevices();
  filterBackupLibrary();
  resetChecks();
  setStatus("inventory-status", message, tone);
  if (recoveryReturn) await refreshDeviceRecovery(recoveryReturn);
}

function showInventoryError(error) {
  if (inventory) {
    setStatus("inventory-status", "Не удалось завершить сканирование. Показаны предыдущие результаты.", "error");
    return;
  }
  byId("computer").textContent = "Модель неизвестна";
  byId("system").textContent = "Версия неизвестна";
  byId("device-empty").textContent = "Не удалось получить список устройств";
  byId("retry-scan").hidden = false;
  setStatus("update-status", "Список устройств недоступен.");
  setStatus("package-status", "Список устройств недоступен.");
  setStatus("inventory-status", parts(" ", "Не удалось получить список устройств.", errorDetails(error)), "error");
}

function scan(message, tone) {
  return operation(() => refreshInventory(message, tone), showInventoryError);
}

function saveReport() {
  if (!inventory) return;
  const previous = byId("inventory-status").textContent;
  operation(async () => {
    setStatus("inventory-status", "Сохранение отчёта…", "busy");
    const path = await invoke("save_report");
    setStatus("inventory-status", path ? "Отчёт сохранён • " + path.split(/[\\/]/).at(-1) : previous, path ? "ok" : "");
  }, () => setStatus("inventory-status", "Не удалось сохранить отчёт. Проверьте доступ к выбранной папке.", "error"));
}

async function loadAppUpdateInfo() {
  const info = await invoke("app_update_info");
  const version = byId("app-version");
  version.textContent = "Версия " + info.version;
  version.hidden = false;
  byId("check-app-update").hidden = !info.canUpdate;
}

function showAppUpdateError(error) {
  setStatus("app-update-status", parts(" ", "Не удалось обновить приложение.", errorDetails(error)), "error");
}

function checkAppUpdate() {
  return operation(async () => {
    setStatus("app-update-status", "Проверка версии приложения…", "busy");
    const outcome = await invoke("check_app_update");
    const status = {
      current: ["Более новой стабильной версии нет.", "ok"],
      no_release: ["Публичный стабильный выпуск недоступен.", "warning"],
      busy: ["Дождитесь завершения текущей операции и повторите проверку.", "warning"],
      updating_elsewhere: ["Другое окно уже проверяет или устанавливает обновление приложения.", "warning"],
      already_installed: ["Обновление уже установлено в другом окне. Закройте приложение и запустите его снова.", "ok"],
      declined: ["Обновление приложения отменено.", ""],
      restarting: ["Запуск новой версии…", "busy"]
    }[outcome];
    if (status && !(outcome === "busy" && appDownloadActive)) setStatus("app-update-status", ...status);
  }, showAppUpdateError);
}

function setSearchStatus(message, tone) {
  setStatus("update-status", message, tone);
  byId("retry-update-search").hidden = !(tone === "error" || (tone === "warning" && windowsSearchPartial));
  if (searchFromQueue) setStatus("queue-status", message, tone);
}

function cachedNote() {
  if (!cachedUpdates || windowsCandidates) return "";
  const minutes = Math.round((Date.now() - Date.parse(cachedUpdates.checkedAt)) / 60000);
  const age = !(minutes >= 1) ? "только что"
    : minutes < 60 ? relativeTime.format(-minutes, "minute")
    : minutes < 2880 ? relativeTime.format(-Math.round(minutes / 60), "hour")
    : relativeTime.format(-Math.round(minutes / 1440), "day");
  return `Сохранённый список, проверено ${age}.`;
}

function searchBusyStatus() {
  return parts(" ", "Поиск в Windows Update…", cachedNote());
}

// shortcut: the cached list is not refreshed on its own; a background refresh needs a search that does not block the window
// and does not reset the checked package and queue plan (roadmap 1.3.0 item 4).
async function loadCachedUpdates() {
  let cache = null;
  try {
    cache = await invoke("cached_updates");
    if (cache) await readUpdateRules().catch(() => {});
  } catch {}
  if (!cache || windowsCandidates || busy) return; // a scan or search started meanwhile
  for (const candidate of cache.candidates) cachedCandidates.add(candidate);
  cachedUpdates = cache;
  displayUpdateResults();
  updateActions();
  setSearchStatus(parts(" ", cachedNote(), "Нажмите «Проверить обновления», чтобы получить актуальный список."));
}

function searchSummary(result) {
  const policy = result.policyNote ? result.policyNote + " Выберите устройство и нажмите «Найти в каталоге Microsoft»." : "";
  if (!result.isPartial) {
    const count = result.candidates?.length ?? 0;
    return parts(" ", count ? "Найдено обновлений: " + numberFormat.format(count) + "." : "Windows Update не нашёл обновлений.", policy);
  }
  const warning = result.warnings?.[0];
  return parts(" ", "Windows Update вернул только часть результатов.",
    result.skippedEntries ? `Пропущено записей ${numberFormat.format(result.skippedEntries)}.` : "",
    warning ? parts(" ", warning.description, `(${warning.code})`) : "", policy);
}

function setSearchCancel(hidden, disabled) {
  for (const id of ["cancel-search", "queue-cancel-search"]) {
    const button = byId(id);
    const hide = hidden || (id === "queue-cancel-search" && !searchFromQueue);
    if ((hide || disabled) && button === document.activeElement) {
      byId(button.closest('[role="tabpanel"]').getAttribute("aria-labelledby")).focus();
    }
    button.hidden = hide;
    button.disabled = disabled;
  }
}

function searchUpdates(fromQueue = false) {
  return operation(async () => {
    searchFromQueue = fromQueue;
    searchCancelRequested = false;
    selectTab(byId(fromQueue ? "queue-tab" : "updates-tab"), true);
    setSearchStatus("Обновление списка устройств…", "busy");
    try {
      await refreshInventory(undefined, undefined, true);
    } catch (error) {
      showInventoryError(error);
      setSearchStatus(parts(" ", "Проверка обновлений прервана. Не удалось обновить список устройств.",
        errorDetails(error)), "error");
      return;
    }

    const listenForStart = await searchStartListener;
    searchPending = true;
    setSearchCancel(listenForStart, false);
    setSearchStatus(searchBusyStatus(), "busy");
    let result;
    try {
      result = await invoke("search_updates");
    } finally {
      searchPending = false;
      setSearchCancel(true, false);
    }
    windowsCandidates = result.candidates ?? [];
    lastUpdateCheck = new Date();
    cachedUpdates = null;
    windowsSearchPartial = result.isPartial;
    const summary = searchSummary(result);
    try {
      await readUpdateRules();
    } catch (error) {
      displayUpdateResults();
      renderQueue();
      setSearchStatus(parts(" ", summary, "Не удалось прочитать список скрытых.", errorDetails(error)), "warning");
      return;
    }
    displayUpdateResults();
    renderQueue();
    setSearchStatus(summary, windowsSearchPartial || result.policyNote ? "warning" : "ok");
  }, error => {
    if (searchCancelRequested) {
      setSearchStatus(parts(" ", "Поиск отменён.", cachedNote()));
      return;
    }
    setSearchStatus(parts(" ", errorDetails(error) || "Не удалось выполнить поиск в Windows Update.", cachedNote()), "error");
  });
}

async function cancelSearch() {
  if (!searchPending || searchCancelRequested) return;
  searchCancelRequested = true;
  setSearchCancel(false, true);
  setSearchStatus("Остановка поиска…", "busy");
  try {
    const accepted = await invoke("cancel_search");
    if (!accepted && searchPending) {
      searchCancelRequested = false;
      setSearchCancel(false, false);
      setSearchStatus(searchBusyStatus(), "busy");
    }
  } catch (error) {
    if (!searchPending) return;
    searchCancelRequested = false;
    setSearchCancel(false, false);
    setSearchStatus(parts(" ", "Не удалось остановить поиск.", errorDetails(error)), "error");
  }
}

function formatSize(bytes) {
  const [scale, unit] = bytes >= 1024 ** 3 ? [1024 ** 3, "ГиБ"] : bytes >= 1024 ** 2 ? [1024 ** 2, "МиБ"]
    : bytes >= 1024 ? [1024, "КиБ"] : [1, "Б"];
  return packageSizeFormat.format(bytes / scale) + " " + unit;
}

function catalogButton(label, onClick, disabled = busy) {
  const button = element("button", "button", label);
  button.type = "button";
  button.dataset.driverAction = "";
  button.disabled = disabled;
  button.addEventListener("click", onClick);
  return button;
}

// One self-contained group for the details panel: callers decide where it goes. All text from the catalog is set with textContent.
function renderCatalogResults(device, state) {
  const { search, error } = state;
  const section = element("section", "detail-group catalog-results");
  section.dataset.catalogResults = "";
  section.append(element("h3", "", "Каталог Microsoft"));
  const entries = search?.entries ?? [];
  // The browser opens the id that found rows, otherwise the broadest id tried.
  const browserQuery = search?.query ?? search?.queries?.at(-1);
  if (error) {
    section.append(element("p", "catalog-note", parts(" ", "Не удалось выполнить поиск в каталоге Microsoft.", error)));
  } else if (!entries.length) {
    section.append(element("p", "catalog-note", "Каталог Microsoft не нашёл драйверов для этого устройства."));
  } else {
    section.append(element("p", "catalog-note", "Найдено по ИД " + search.query + "."));
    if (search.query !== search.queries.at(-1)) section.append(element("p", "catalog-note", "Более общие ИД не проверялись."));
    const total = search.total >= 1000 ? "1000+" : search.total;
    if (search.total > search.rows) {
      section.append(element("p", "catalog-note",
        `Показаны ${search.rows} последних записей из ${total}. Остальные — в каталоге в браузере.`));
    }
    section.append(element("p", "catalog-note",
      "Совпадение ИД в каталоге не гарантирует, что драйвер подходит: это покажет проверка пакета."));
    for (const entry of entries) {
      const item = element("article", "catalog-entry");
      const heading = element("h4", "", entry.title);
      if (entry.size != null) heading.append(" • " + formatSize(entry.size));
      item.append(heading);
      if (catalogComparison[entry.comparison]) item.append(element("span", "badge", catalogComparison[entry.comparison]));
      appendFields(item, [
        ["Версия", entry.version ?? "Не указана"], ["Дата", dateOnly(entry.lastUpdated)],
        ["Классификация", entry.classification], ["Продукты", entry.products]
      ]);
      const tooLarge = entry.size > search.maxPackage;
      const download = catalogButton("Скачать и проверить", () => inspectCatalogEntry(device, entry), busy || tooLarge);
      if (tooLarge) {
        download.dataset.tooLarge = "";
        download.title = "Пакет больше 512 МиБ, откройте каталог в браузере.";
        item.append(download, element("p", "catalog-note", download.title));
      } else {
        item.append(download);
      }
      section.append(item);
    }
  }
  section.append(catalogButton("Открыть каталог в браузере", () => openCatalogInBrowser(device, browserQuery)));
  return section;
}

function placeCatalogResults(section) {
  const details = byId("device-details");
  const old = details.querySelector("[data-catalog-results]");
  if (old) old.replaceWith(section);
  else if (details.querySelector(".detail-group")) details.querySelector(".detail-group").after(section);
  else details.append(section);
}

function openCatalogInBrowser(device, query) {
  return operation(() => invoke("open_catalog", { instanceId: device.instanceId, query: query ?? null }),
    error => setStatus("inventory-status", parts(" ", "Не удалось открыть каталог Microsoft.", errorDetails(error)), "error"));
}

async function searchCatalog(device) {
  let state = null;
  await operation(async () => {
    setStatus("inventory-status", "Поиск в каталоге Microsoft…", "busy");
    const search = await invoke("search_catalog", { instanceId: device.instanceId });
    if (!search.queries?.length) {
      // No id with a vendor and a device: the app does not search, the browser does.
      await invoke("open_catalog", { instanceId: device.instanceId, query: null });
      setStatus("inventory-status", "Каталог Microsoft открыт в браузере.", "ok");
      return;
    }
    catalogResults.set(device.instanceId, search);
    state = { search };
    setStatus("inventory-status", search.entries.length ? `Каталог Microsoft: найдено ${search.entries.length}.`
      : "Каталог Microsoft не нашёл драйверов для этого устройства.", search.entries.length ? "ok" : "warning");
  }, error => {
    const message = errorDetails(error);
    state = { error: message };
    setStatus("inventory-status", parts(" ", "Не удалось выполнить поиск в каталоге Microsoft.", message), "error");
  });
  if (state && selectedDeviceId === device.instanceId) placeCatalogResults(renderCatalogResults(device, state));
}

async function inspectCatalogEntry(device, entry) {
  let url = null;
  await operation(async () => {
    setStatus("inventory-status", "Получение ссылки на пакет из каталога…", "busy");
    url = await invoke("catalog_download_url", { updateId: entry.updateId });
    setStatus("inventory-status", "Ссылка на пакет получена. Проверка пакета идёт на вкладке «Пакеты».", "ok");
  }, error => setStatus("inventory-status", parts(" ", "Не удалось получить ссылку на пакет из каталога.",
    errorDetails(error), "Откройте каталог в браузере."), "error"));
  // inspectPackage returns silently while busy, so it starts only after the operation above has finished.
  if (!url) return;
  const before = packageReport;
  packageAddress.value = url;
  selectTab(byId("packages-tab"), true);
  await inspectPackage(url);
  if (packageReport !== before && !packageReport.drivers?.some(driver => driver.candidates?.some(candidate =>
    candidate.instanceId?.toLowerCase() === device.instanceId.toLowerCase()))) {
    setStatus("package-status", `В пакете нет INF, совпавшего с «${deviceName(device.name)}». Для этого устройства он не подходит.`, "warning");
  }
}

function setPackageRetry(request) {
  packageRetry = request;
  byId("retry-package").hidden = !request;
}

async function inspectPackageWithProgress(url, update, statusId, offlineIndex) {
  const requestId = ++nextPackageRequestId;
  activePackageRequestId = requestId;
  try {
    byId(statusId).closest(".tools").after(byId("package-progress"));
    const Channel = window.__TAURI__?.core?.Channel;
    if (!Channel) throw new Error("Запустите приложение в Tauri.");
    const onProgress = new Channel();
    onProgress.onmessage = payload => {
      if (requestId === activePackageRequestId && payload.requestId === requestId) renderPackageProgress(payload);
    };
    return await invoke("inspect_package", { url, update, requestId, onProgress, offlineIndex });
  } finally {
    clearPackageProgress();
  }
}

function renderPackageProgress({ phase, received, total }) {
  if (phase !== "checking" && phase !== "downloading") return;
  const checking = phase === "checking";
  const progress = byId("package-download-progress");
  progress.hidden = checking;
  if (!checking && total > 0) {
    progress.max = total;
    progress.value = received;
  } else {
    progress.removeAttribute("value");
    progress.removeAttribute("max");
  }
  byId("package-progress-detail").textContent = checking ? "Проверка пакета…" : formatPackageProgress(received, total);
  byId("package-progress").hidden = false;
}

function formatPackageProgress(received, total) {
  const size = total ?? received;
  const [scale, unit] = size >= 1024 ** 2 ? [1024 ** 2, "МиБ"] : size >= 1024 ? [1024, "КиБ"] : [1, "Б"];
  const current = packageSizeFormat.format(received / scale);
  const amount = total == null ? current : `${current} из ${packageSizeFormat.format(total / scale)}`;
  return `Загружено ${amount} ${unit}`;
}

function clearPackageProgress() {
  activePackageRequestId = null;
  byId("package-progress").hidden = true;
  byId("package-progress-detail").textContent = "";
  const progress = byId("package-download-progress");
  progress.hidden = true;
  progress.removeAttribute("value");
  progress.removeAttribute("max");
}

async function inspectPackage(url, update, queueItem = null, offlineIndex) {
  if (!inventory || busy) return;
  const request = { url, update, offlineIndex, started: false, cancelRequested: false };
  const offline = offlineIndex != null;
  const cancel = byId("cancel-package");
  const retry = byId("retry-package");
  const fromRetry = document.activeElement === retry;
  const fromOfflinePicker = offline && document.activeElement === byId("inspect-offline-package");
  if (fromRetry || fromOfflinePicker) byId("packages-tab").focus();
  let restoreFocus = false;
  await operation(async () => {
    if (queueItem || offline) {
      clearPackagePreview("Ожидание проверки пакета");
      byId("return-to-queue").hidden = !queueItem;
    }
    pendingPackage = request;
    const status = byId("package-status");
    const previousText = status.textContent;
    const previousTone = status.dataset.tone;
    const previousRetry = packageRetry;
    setPackageRetry(null);
    try {
      setStatus("package-status", url || update
        ? "Подготовка загрузки…" : offline ? "Проверка пакета из офлайн-набора…" : "Выберите файл в открывшемся окне…", "busy");
      if (!(await packageStartListener)) startPackageInspection(request);
      const result = await inspectPackageWithProgress(url, update, "package-status", offlineIndex);
      if (!result) {
        if (request.cancelRequested) throw packageCancelled;
        setStatus("package-status", previousText, previousTone);
        setPackageRetry(previousRetry);
        return;
      }
      packageReport = result;
      packageSource = url || update || offline ? { url, update, queueItem, offlineIndex } : null;
      preparedQueueItem = queueItem;
      byId("return-to-queue").hidden = !queueItem;
      const drivers = result.drivers ?? [];
      byId("package-count").textContent = numberFormat.format(drivers.length);
      packageResults.set(drivers, "В пакете нет файлов INF");
      const noMatch = update && !drivers.some(driver => driver.candidates?.length);
      const warning = noMatch || !drivers.length || drivers.some(driver => !driver.filesVerified || driver.issues?.length);
      setStatus("package-status", noMatch ? "В пакете нет INF, совпавшего с устройством из результатов поиска."
        : queueItem && !warning ? "Пакет проверен. Откройте план установки для «" + queueItem.device + "»."
        : warning && drivers.length ? "Проверка завершена. Подробности в отчётах INF." : "Проверка завершена",
        warning ? "warning" : "ok");
    } finally {
      pendingPackage = null;
      restoreFocus = document.activeElement === cancel ||
        ((fromRetry || fromOfflinePicker) && document.activeElement === byId("packages-tab"));
      cancel.hidden = true;
    }
  }, error => {
    const detail = errorDetails(error);
    if (detail === packageCancelled || detail === packageFinishing) {
      setStatus("package-status", detail === packageFinishing ? detail
        : queueItem ? `Подготовка пакета для «${queueItem.device}» отменена.` : detail,
        detail === packageFinishing ? "warning" : "");
      if (update || offline) setPackageRetry({ url, update, queueItem, offlineIndex });
    } else {
      // shortcut: a package failure names its step only through the backend's message (download vs check); track the last progress phase in renderPackageProgress if the owner wants the failed step marked.
      setStatus("package-status", parts(" ", "Не удалось проверить пакет.", detail), "error");
      if (offline) setPackageRetry({ url, update, queueItem, offlineIndex });
    }
  });
  if (restoreFocus && !byId("packages").hidden) {
    const target = !retry.hidden ? retry : byId(offline ? "inspect-offline-package"
      : url ? "download-package" : update ? "packages-tab" : "open-package");
    target.focus();
  }
}

function startPackageInspection(request) {
  request.started = true;
  const cancel = byId("cancel-package");
  cancel.removeAttribute("aria-disabled");
  cancel.hidden = false;
  setStatus("package-status", (request.url || request.update) ? "Загрузка и проверка пакета…" : "Проверка пакета…", "busy");
}

async function cancelPackage() {
  const request = pendingPackage;
  if (!request?.started || request.cancelRequested) return;
  request.cancelRequested = true;
  const requestId = activePackageRequestId;
  clearPackageProgress();
  byId("cancel-package").setAttribute("aria-disabled", "true");
  setStatus("package-status", "Остановка подготовки пакета…", "busy");
  try {
    const accepted = await invoke("cancel_package");
    if (!accepted && pendingPackage === request) {
      request.cancelRequested = false;
      activePackageRequestId = requestId;
      startPackageInspection(request);
    }
  } catch (error) {
    if (pendingPackage !== request) return;
    request.cancelRequested = false;
    activePackageRequestId = requestId;
    byId("cancel-package").removeAttribute("aria-disabled");
    setStatus("package-status", parts(" ", "Не удалось остановить подготовку пакета.", errorDetails(error)), "error");
  }
}

function selectTab(tab, focus = false) {
  const devicesWereHidden = byId("devices").hidden;
  if (tab.id !== "devices-tab") {
    restoreRecoveryLocation(false);
    if (!devicesWereHidden) deviceScroll = devicePanes.map(pane => pane.scrollTop);
  }
  for (const other of tabs) {
    const active = other === tab;
    other.tabIndex = active ? 0 : -1;
    other.setAttribute("aria-selected", String(active));
    byId(other.getAttribute("aria-controls")).hidden = !active;
  }
  if (focus) tab.focus();
  if (tab.id === "devices-tab" && deviceHistoryView.hidden) {
    if (deviceListDirty) filterDevices();
    if (devicesWereHidden) devicePanes.forEach((pane, index) => { pane.scrollTop = deviceScroll[index]; });
  }
  if (tab.id === "backups-tab") {
    if (!byId("recent-driver-changes").hidden) refreshRecentDriverChanges();
    else if (!backupLibrary && !busy) loadBackupLibrary();
  }
}

function bindWindowControls() {
  const appWindow = window.__TAURI__?.window?.getCurrentWindow();
  if (!appWindow) return;

  const maximize = byId("window-maximize");
  async function syncMaximizeButton() {
    const maximized = await appWindow.isMaximized();
    const label = maximized ? "Восстановить размер окна" : "Развернуть";
    maximize.setAttribute("aria-label", label);
    maximize.title = label;
    byId("maximize-icon").textContent = maximized ? "\uE923" : "\uE922";
  }

  const notifyWindowError = () =>
    setStatus("inventory-status", "Не удалось изменить состояние окна.", "error");
  byId("window-minimize").addEventListener("click", () => appWindow.minimize().catch(notifyWindowError));
  byId("window-close").addEventListener("click", () => appWindow.close().catch(notifyWindowError));
  maximize.addEventListener("click", () => appWindow.toggleMaximize().then(syncMaximizeButton).catch(notifyWindowError));
  appWindow.onResized(() => syncMaximizeButton().catch(notifyWindowError)).catch(notifyWindowError);
  syncMaximizeButton().catch(notifyWindowError);
}

for (const [index, tab] of tabs.entries()) {
  tab.addEventListener("click", () => selectTab(tab));
  tab.addEventListener("keydown", event => {
    const previous = (index + tabs.length - 1) % tabs.length;
    const following = (index + 1) % tabs.length;
    const next = { ArrowLeft: previous, ArrowUp: previous, ArrowRight: following, ArrowDown: following,
      Home: 0, End: tabs.length - 1 }[event.key];
    if (next == null) return;
    event.preventDefault();
    selectTab(tabs[next], true);
  });
}

byId("scan").addEventListener("click", () => scan());
byId("check-app-update").addEventListener("click", checkAppUpdate);
byId("export-report").addEventListener("click", saveReport);
byId("open-catalog").addEventListener("click", () => {
  const device = selectedDeviceId && devicesById.get(selectedDeviceId.toUpperCase());
  if (device) searchCatalog(device);
});
// One path with the device button: «Каталог Microsoft» only moves to the devices tab and clicks #open-catalog, which already requires a selected device with a hardware id.
byId("manage-catalog").addEventListener("click", () => {
  if (!deviceHistoryView.hidden) restoreRecoveryLocation(false);
  selectTab(byId("devices-tab"));
  const catalog = byId("open-catalog");
  if (!catalog.hidden) {
    // The catalog results are drawn in the device details, so show them in the compact layout.
    deviceResults.showDetails();
    catalog.click();
    return;
  }
  focusAt(deviceFilter);
  setStatus("inventory-status", "Выберите устройство с ИД оборудования и снова нажмите «Каталог Microsoft». Для другого ПК откройте «Пакеты» → «Поиск по профилю устройства».", "warning");
});
byId("open-device-updates").addEventListener("click", openDeviceUpdates);
byId("clear-update-device").addEventListener("click", () => {
  updateDevice = null;
  displayUpdateResults();
  focusAt(updateFilter);
});
deviceFilter.addEventListener("input", filterDevices);
deviceState.addEventListener("change", filterDevices);
resetDeviceFilters.addEventListener("click", () => {
  deviceFilter.value = "";
  deviceState.value = "all";
  filterDevices();
});
byId("retry-scan").addEventListener("click", () => scan());
byId("queue-open-updates").addEventListener("click", () => selectTab(byId("updates-tab"), true));
byId("search-updates").addEventListener("click", () => searchUpdates());
byId("retry-update-search").addEventListener("click", () => searchUpdates());
byId("queue-next").addEventListener("click", prepareNextInQueue);
byId("queue-check").addEventListener("click", checkQueue);
byId("queue-plan").addEventListener("click", buildQueuePlan);
byId("queue-cancel-plan").addEventListener("click", cancelQueuePlan);
byId("show-backup-library").addEventListener("click", () => showRecoveryLibrary(false));
byId("show-recent-changes").addEventListener("click", () => showRecoveryLibrary(true));
byId("recent-change-filter").addEventListener("input", filterRecentDriverChanges);
byId("recent-change-attention").addEventListener("change", filterRecentDriverChanges);
byId("refresh-backups").addEventListener("click", () =>
  byId("recent-driver-changes").hidden ? loadBackupLibrary() : loadRecentDriverChanges());
byId("backup-all").addEventListener("click", backupAllDrivers);
byId("cancel-backup-all").addEventListener("click", cancelBackupAll);
byId("cancel-backup-delete").addEventListener("click", () => byId("backup-delete-dialog").close());
byId("confirm-backup-delete").addEventListener("click", confirmBackupDelete);
byId("backup-delete-dialog").addEventListener("close", () => {
  const opener = pendingBackupDelete?.opener;
  pendingBackupDelete = null;
  if (opener?.isConnected && !opener.disabled) opener.focus();
  else focusBackupList();
});
backupFilter.addEventListener("input", filterBackupLibrary);
byId("reset-backup-filters").addEventListener("click", () => {
  backupFilter.value = "";
  filterBackupLibrary();
  backupFilter.focus();
});
byId("reset-journal-filters").addEventListener("click", () => {
  byId("recent-change-filter").value = "";
  byId("recent-change-attention").checked = false;
  filterRecentDriverChanges();
  byId("recent-change-filter").focus();
});
byId("queue-cancel-search").addEventListener("click", cancelSearch);
byId("return-to-queue").addEventListener("click", () => selectTab(byId("queue-tab"), true));
byId("driver-result-recovery").addEventListener("click", event => {
  if (!lastDriverResult) return;
  const { instanceId, historyId, device: name } = lastDriverResult;
  openDeviceRecovery(instanceId, event.currentTarget, { history: true, historyId, name });
});
byId("return-from-recovery").addEventListener("click", () => restoreRecoveryLocation(true));
updateFilter.addEventListener("input", () => displayUpdateResults());
updateProvider.addEventListener("change", () => displayUpdateResults());
updateSort.addEventListener("change", () => displayUpdateResults());
byId("reset-update-filters").addEventListener("click", () => {
  updateFilter.value = "";
  updateProvider.value = "";
  displayUpdateResults();
  focusAt(updateFilter);
});
// Registered after updateResults, so the clicked row is already the selected one (shownUpdate).
byId("update-list").addEventListener("click", event => {
  if (queueBatch && event.target.closest(".row-check")) toggleBatchCandidate(shownUpdate);
});
// Space on the focused row toggles it in batch mode; preventDefault on keydown stops the button's own click on keyup.
byId("update-list").addEventListener("keydown", event => {
  if (!queueBatch || event.key !== " " || event.ctrlKey || event.altKey || event.metaKey || event.shiftKey ||
      event.target.getAttribute?.("aria-selected") !== "true") return;
  event.preventDefault();
  toggleBatchCandidate(shownUpdate);
});
byId("start-queue-batch").addEventListener("click", () => {
  if (busy || !queueWritable || queueBatch || showHiddenUpdates || !windowsCandidates) return;
  queueBatch = { results: windowsCandidates, devices: devicesById, pairs: new Map(), choices: new WeakMap() };
  setStatus("queue-batch-status", "");
  displayUpdateResults();
  focusAt(byId("update-list").querySelector('[aria-selected="true"]') ?? updateFilter);
});
byId("cancel-queue-batch").addEventListener("click", () => {
  clearQueueBatch();
  displayUpdateResults();
  focusQueueBatchReturn();
});
byId("review-queue-batch").addEventListener("click", () => {
  if (busy || !queueWritable || !queueBatch?.pairs.size || !queueBatchIsCurrent()) return;
  renderQueueBatchReview();
  byId("queue-batch-dialog").showModal();
});
byId("back-queue-batch").addEventListener("click", () => byId("queue-batch-dialog").close());
byId("confirm-queue-batch").addEventListener("click", confirmQueueBatch);
byId("queue-batch-dialog").addEventListener("close", focusQueueBatchReturn);
byId("show-hidden-updates").addEventListener("click", toggleHiddenUpdates);
byId("open-device-profile").addEventListener("click", () => operation(
  () => invoke("open_device_profile_catalog"),
  error => setStatus("package-status",
    parts(" ", "Не удалось открыть профиль устройства.", errorDetails(error)), "error")
));
byId("cancel-search").addEventListener("click", cancelSearch);
byId("open-package").addEventListener("click", () => inspectPackage(null));
byId("open-offline-set").addEventListener("click", openOfflineSet);
byId("offline-set-package").addEventListener("change", () => {
  if (packageSource?.offlineIndex != null || packageRetry?.offlineIndex != null) clearPackagePreview();
  updateOfflineSetActions();
});
byId("inspect-offline-package").addEventListener("click", () => {
  const index = byId("offline-set-package").value;
  if (index !== "") inspectPackage(undefined, undefined, null, Number(index));
});
byId("clear-offline-set").addEventListener("click", () => operation(async () => {
  await invoke("clear_offline_set");
  if (document.activeElement === byId("clear-offline-set")) byId("open-offline-set").focus();
  renderStagedOfflineDrivers([]);
  setStatus("offline-set-status", "Список добавленных драйверов очищен.", "ok");
}, error => setStatus("offline-set-status",
  parts(" ", "Не удалось очистить список.", errorDetails(error)), "error")));
byId("export-offline-set").addEventListener("click", () => operation(async () => {
  const saved = await invoke("export_offline_set");
  setStatus("offline-set-status", saved ? "Набор сохранён. На другом ПК выберите «Открыть набор»." : "Сохранение отменено.",
    saved ? "ok" : "");
}, error => setStatus("offline-set-status",
  parts(" ", "Не удалось сохранить офлайн-набор.", errorDetails(error)), "error")));
byId("cancel-package").addEventListener("click", cancelPackage);
byId("retry-package").addEventListener("click", () => {
  if (packageRetry) inspectPackage(packageRetry.url, packageRetry.update, packageRetry.queueItem, packageRetry.offlineIndex);
});
byId("package-form").addEventListener("submit", event => {
  event.preventDefault();
  let url;
  try {
    url = new URL(packageAddress.value.trim());
  } catch {
    url = null;
  }
  if (url?.protocol !== "https:" || url.username || url.password) {
    setStatus("package-status", "Укажите прямую HTTPS-ссылку на пакет из разрешённого источника.", "error");
    packageAddress.focus();
    return;
  }
  inspectPackage(url.href);
});

// Entering the compact layout keeps the side that holds the focus; leaving it needs nothing, the CSS ignores data-view then.
compactView.addEventListener("change", event => {
  if (!event.matches) return;
  for (const split of document.querySelectorAll(".split")) {
    split.dataset.view = split.querySelector(".detail-card").contains(document.activeElement) ? "details" : "list";
  }
});

document.addEventListener("keydown", event => {
  if (event.defaultPrevented || event.isComposing || event.getModifierState("AltGraph")) return;
  const key = event.key.toLowerCase();
  if (key === "f5" && !event.ctrlKey && !event.altKey) {
    event.preventDefault();
    scan();
  } else if (event.ctrlKey && !event.altKey && !event.shiftKey && (key === "f" || event.code === "KeyF")) {
    event.preventDefault();
    if (!deviceHistoryView.hidden) restoreRecoveryLocation(false);
    const tab = tabs.find(tab => tab.getAttribute("aria-selected") === "true");
    const panel = byId(tab.getAttribute("aria-controls"));
    let field = Array.from(panel.querySelectorAll('input[type="search"]')).find(input => !input.closest("[hidden]"));
    if (!field) {
      selectTab(tabs[0]);
      field = deviceFilter;
    }
    if (!field.disabled) {
      focusAt(field);
      field.select();
    } else if (tab.id === "updates-tab" && !byId("search-updates").disabled) {
      byId("search-updates").focus();
    }
  } else if (event.ctrlKey && event.shiftKey && !event.altKey && (key === "s" || event.code === "KeyS")) {
    event.preventDefault();
    saveReport();
  } else if (key === "escape" && !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey && !busy &&
    !document.querySelector("dialog[open], :popover-open") && !event.target.closest?.("input, select, textarea")) {
    // The Escape layers of the shell: dialogs, popovers and search fields handle Escape themselves, and during a
    // long operation Escape reads as "cancel", so it must not silently leave the page. First the compact details view
    // (its «Назад» button is rendered only then), then the recovery history.
    const back = [...document.querySelectorAll('[role="tabpanel"]:not([hidden]) .split[data-view="details"] .back-to-list')]
      .find(button => button.getClientRects().length);
    if (back) {
      event.preventDefault();
      back.click();
    } else if (!byId("return-from-recovery").hidden) {
      event.preventDefault();
      restoreRecoveryLocation(true);
    }
  }
});

deviceResults.set([], "Ожидание сканирования…");
filterBackupLibrary();
resetChecks();
setStatus("update-status", "Ожидание списка устройств…");
setStatus("package-status", "Ожидание списка устройств…");
bindWindowControls();
restoreDriverResult();
window.addEventListener("storage", event => {
  if (!queueWritable && (event.key === queueStorage || event.key === null)) {
    driverQueue = loadDriverQueue(false);
    renderQueue();
  }
});
claimQueue();
loadAppUpdateInfo().catch(() => {});
scan().then(() => {
  invoke("notify_app_ready").catch(() => {});
  return loadCachedUpdates();
}).catch(() => {});
