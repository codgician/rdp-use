#!/usr/bin/env node
// Runs Biome preferring a system/Nix-provided `biome` binary (works cleanly on NixOS)
// and falling back to the local npm `@biomejs/biome` binary on standard Linux/macOS/Windows CI runners.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { delimiter, join, resolve } from "node:path";

const viewerRoot = resolve(import.meta.dirname, "..");
const localNodeBin = resolve(viewerRoot, "node_modules/.bin");

function findSystemBiome() {
  if (process.env.BIOME_BIN) return process.env.BIOME_BIN;
  const dirs = (process.env.PATH ?? "").split(delimiter).filter(Boolean);
  const exe = process.platform === "win32" ? "biome.exe" : "biome";
  for (const dir of dirs) {
    if (resolve(dir).startsWith(localNodeBin)) continue;
    const candidate = join(dir, exe);
    if (existsSync(candidate)) return candidate;
  }
  return join(localNodeBin, process.platform === "win32" ? "biome.cmd" : "biome");
}

const bin = findSystemBiome();
const res = spawnSync(bin, ["lint", "src"], { cwd: viewerRoot, stdio: "inherit" });
process.exit(res.status ?? 1);
