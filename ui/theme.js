"use strict";
// Appearance: loaded in <head> without defer, so the saved theme is on <html> before the first paint.
// The choice lives in localStorage["driver-appearance-v1"] = {"theme": "light"|"dark"|"transparent", "transparency": 10..65 step 5}.
const appearanceStorage = "driver-appearance-v1";
const appearanceThemes = ["light", "dark", "transparent"];
let appearance;

function parseAppearance(text) {
  let raw = null;
  try { raw = JSON.parse(text); } catch {}
  return raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
}

// Reads never write; each field falls back on its own and unknown fields are ignored.
function readAppearance() {
  let text = null;
  try { text = localStorage.getItem(appearanceStorage); } catch {}
  const stored = parseAppearance(text);
  const { transparency } = stored;
  return {
    theme: appearanceThemes.includes(stored.theme) ? stored.theme : "light",
    transparency: Number.isInteger(transparency) && transparency >= 10 && transparency <= 65 && transparency % 5 === 0 ? transparency : 45
  };
}

function applyAppearance() {
  document.documentElement.dataset.theme = appearance.theme;
  document.documentElement.style.setProperty("--transparency", String(appearance.transparency));
}

function syncAppearanceControls() {
  const panel = document.getElementById("appearance");
  if (!panel) return;
  for (const radio of panel.querySelectorAll('input[name="theme"]')) radio.checked = radio.value === appearance.theme;
  const slider = document.getElementById("transparency");
  const text = `${appearance.transparency} %`;
  slider.value = String(appearance.transparency);
  slider.setAttribute("aria-valuetext", text);
  document.getElementById("transparency-value").textContent = text;
  document.getElementById("transparency-field").hidden = appearance.theme !== "transparent";
}

function setAppearance(next) {
  appearance = next;
  applyAppearance();
  syncAppearanceControls();
}

// Writes only the field the user changed, on top of whatever is stored (newer versions' fields survive).
function saveAppearanceField(field, value) {
  try {
    const stored = parseAppearance(localStorage.getItem(appearanceStorage));
    stored[field] = value;
    localStorage.setItem(appearanceStorage, JSON.stringify(stored));
  } catch {
    // Not saved; the choice lasts for this page.
  }
}

function bindAppearance() {
  syncAppearanceControls();
  const panel = document.getElementById("appearance");
  const slider = document.getElementById("transparency");
  for (const radio of panel.querySelectorAll('input[name="theme"]')) {
    radio.addEventListener("change", () => {
      if (!radio.checked) return;
      setAppearance({ ...appearance, theme: radio.value });
      saveAppearanceField("theme", radio.value);
    });
  }
  slider.addEventListener("input", () => setAppearance({ ...appearance, transparency: Number(slider.value) }));
  slider.addEventListener("change", () => saveAppearanceField("transparency", Number(slider.value)));
  panel.addEventListener("toggle", event => {
    if (event.newState === "open") panel.querySelector('input[name="theme"]:checked')?.focus();
  });
}

setAppearance(readAppearance());
// shortcut: a second open window picks up a theme change at its next start; add a "storage" listener if two windows side by side matter.
document.addEventListener("DOMContentLoaded", bindAppearance);
