#!/usr/bin/env node
// Deterministic W3C DTCG token generator: design-tokens.json -> src/generated/tokens.css
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

const viewerRoot = resolve(import.meta.dirname, "..");
const inputPath = resolve(viewerRoot, "design-tokens.json");
const outputPath = resolve(viewerRoot, "src/generated/tokens.css");

const raw = JSON.parse(readFileSync(inputPath, "utf8"));

function flattenTokens(node, prefix = [], out = []) {
  for (const [key, value] of Object.entries(node)) {
    if (key.startsWith("$")) continue;
    if (value && typeof value === "object" && "$value" in value) {
      if (key === "colorScheme" && prefix.length === 0) {
        out.push(["color-scheme", String(value.$value)]);
      } else if (key === "default" && prefix.length > 0) {
        out.push([`--${prefix.join("-")}`, String(value.$value)]);
      } else {
        out.push([`--${[...prefix, key].join("-")}`, String(value.$value)]);
      }
    } else if (value && typeof value === "object") {
      flattenTokens(value, [...prefix, key], out);
    }
  }
  return out;
}

function formatBlock(selector, entries) {
  const lines = entries.map(([prop, val]) => `  ${prop}: ${val};`);
  return `${selector} {\n${lines.join("\n")}\n}`;
}

const darkEntries = [
  ...flattenTokens(raw.themes.dark),
  ...flattenTokens(raw.shared),
];
const lightEntries = flattenTokens(raw.themes.light);

const dockviewBindings = `/* Bind Dockview theme variables directly to Fluent 2 DTCG tokens */
.dockview-theme-fluent {
  --dv-paneview-active-outline-color: var(--border-active);
  --dv-tabs-and-actions-container-font-size: var(--font-size-control);
  --dv-tabs-and-actions-container-height: var(--size-tabbar);
  --dv-drag-over-background-color: color-mix(in srgb, var(--accent) 18%, transparent);
  --dv-drag-over-border-color: var(--accent);
  --dv-tabs-container-scrollbar-color: var(--border-strong);
  --dv-icon-hover-background-color: var(--surface-hover);
  --dv-floating-box-shadow: var(--shadow-floating);
  --dv-overlay-z-index: var(--z-dock-overlay);
  --dv-group-view-background-color: var(--surface-panel);
  --dv-tabs-and-actions-container-background-color: var(--surface-subtle);
  --dv-activegroup-visiblepanel-tab-background-color: var(--surface-panel);
  --dv-activegroup-hiddenpanel-tab-background-color: transparent;
  --dv-inactivegroup-visiblepanel-tab-background-color: var(--surface-panel);
  --dv-inactivegroup-hiddenpanel-tab-background-color: transparent;
  --dv-tab-divider-color: var(--border-subtle);
  --dv-activegroup-visiblepanel-tab-color: var(--text-primary);
  --dv-activegroup-hiddenpanel-tab-color: var(--text-secondary);
  --dv-inactivegroup-visiblepanel-tab-color: var(--text-secondary);
  --dv-inactivegroup-hiddenpanel-tab-color: var(--text-muted);
  --dv-separator-border: var(--border-subtle);
  --dv-paneview-header-border-color: var(--border-subtle);
  --dv-sash-color: transparent;
  --dv-active-sash-color: var(--border-active);
  --dv-active-sash-transition-duration: var(--duration-fast);
  --dv-active-sash-transition-delay: 60ms;
}`;

const css = [
  "/* Generated from apps/viewer/design-tokens.json — DO NOT EDIT DIRECTLY. Run `npm --prefix apps/viewer run gen:tokens`. */",
  formatBlock(':root,\n:root[data-theme="dark"]', darkEntries),
  formatBlock(':root[data-theme="light"]', lightEntries),
  dockviewBindings,
  "",
].join("\n\n");

mkdirSync(dirname(outputPath), { recursive: true });
writeFileSync(outputPath, css, "utf8");
console.log(`Generated ${outputPath} (${darkEntries.length} dark/shared tokens, ${lightEntries.length} light overrides)`);
