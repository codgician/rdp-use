#!/usr/bin/env node
// Deterministic CSS Module TypeScript declaration generator (`*.module.css` -> `*.module.css.d.ts`).
// Guarantees compile-time `tsc` failure if a component references a non-existent or stale CSS class.
import { readdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const viewerRoot = resolve(import.meta.dirname, "..");
const srcDir = resolve(viewerRoot, "src");

function walk(dir, acc = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      walk(full, acc);
    } else {
      acc.push(full);
    }
  }
  return acc;
}

function extractModuleClasses(css) {
  // Strip block comments and string literals before scanning class selectors.
  const stripped = css
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, '""');
  const names = new Set();
  const re = /(?:^|[\s,>+~(:])\.([A-Za-z_][A-Za-z0-9_-]*)/gm;
  let match;
  while ((match = re.exec(stripped)) !== null) {
    const name = match[1];
    // Ignore global Dockview overrides wrapped inside :global(...)
    const before = stripped.slice(Math.max(0, match.index - 24), match.index + 1);
    if (before.includes(":global(")) continue;
    names.add(name);
  }
  return [...names].sort();
}

const files = walk(srcDir);
const moduleCssFiles = files.filter((f) => f.endsWith(".module.css")).sort();
const existingDts = new Set(files.filter((f) => f.endsWith(".module.css.d.ts")));

let generated = 0;
for (const cssPath of moduleCssFiles) {
  const dtsPath = `${cssPath}.d.ts`;
  existingDts.delete(dtsPath);
  const classes = extractModuleClasses(readFileSync(cssPath, "utf8"));
  const lines = [
    "// Generated from " + relative(viewerRoot, cssPath) + " — DO NOT EDIT DIRECTLY.",
    "declare const styles: {",
    ...classes.map((cls) => `  readonly ${JSON.stringify(cls)}: string;`),
    "};",
    "export default styles;",
    "",
  ];
  writeFileSync(dtsPath, lines.join("\n"), "utf8");
  generated += 1;
}

// Clean up stale `.module.css.d.ts` whose source file was removed.
for (const stale of existingDts) {
  unlinkSync(stale);
}

console.log(`Generated ${generated} CSS Module type declarations.`);
