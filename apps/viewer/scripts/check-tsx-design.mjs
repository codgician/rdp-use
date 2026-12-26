#!/usr/bin/env node
// Declarative JSX/TSX design-system guard:
// 1. Rejects static inline `style={{ ... }}` attributes that bypass CSS Modules & DTCG tokens.
//    (Dynamic layout variables like `style={dimensions}` for aspect-ratio sizing are allowed.)
// 2. Rejects any raw `#hex` color literals inside React components.
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const viewerRoot = resolve(import.meta.dirname, "..");
const srcDir = resolve(viewerRoot, "src");

function walk(dir, acc = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "generated") continue;
      walk(full, acc);
    } else if (entry.name.endsWith(".tsx") || entry.name.endsWith(".ts")) {
      if (!entry.name.endsWith(".d.ts")) acc.push(full);
    }
  }
  return acc;
}

const violations = [];
for (const file of walk(srcDir)) {
  const rel = relative(viewerRoot, file);
  const lines = readFileSync(file, "utf8").split("\n");
  lines.forEach((line, idx) => {
    const lineNo = idx + 1;
    if (/style=\{\{/.test(line)) {
      violations.push(`${rel}:${lineNo}: inline style={{ ... }} is forbidden; move rules into a *.module.css file using DTCG tokens.`);
    }
    if (/(["'`])#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\1/.test(line)) {
      violations.push(`${rel}:${lineNo}: raw hex color literal is forbidden in TS/TSX; use a CSS variable from design-tokens.json.`);
    }
  });
}

if (violations.length > 0) {
  console.error("Design-system TSX guard failed:\n" + violations.map((v) => `  - ${v}`).join("\n"));
  process.exit(1);
}
console.log("Design-system TSX guard passed (0 inline style={{}} blocks, 0 raw hex literals).");
