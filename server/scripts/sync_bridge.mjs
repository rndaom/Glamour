#!/usr/bin/env node
// Syncs canonical panorama/bridge-page/bridge.html -> server/src/bridge_html.ts & docs/bridge.html.
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SERVER_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const REPO_ROOT = path.resolve(SERVER_DIR, "..");
const SRC_HTML = path.join(REPO_ROOT, "panorama", "bridge-page", "bridge.html");
const SERVER_TS = path.join(SERVER_DIR, "src", "bridge_html.ts");
const PAGES_HTML = path.join(REPO_ROOT, "docs", "bridge.html");
const DIST_HTML = path.join(REPO_ROOT, "panorama", "dist", "bridge.html");

const checkOnly = process.argv.includes("--check");
const html = fs.readFileSync(SRC_HTML, "utf8");
const scriptMatch = /<script>([\s\S]*?)<\/script>/i.exec(html);
const scriptSha256 = scriptMatch?.[1]
  ? `sha256-${crypto.createHash("sha256").update(scriptMatch[1], "utf8").digest("base64")}`
  : "";

const tsOut =
  `// Generated from panorama/bridge-page/bridge.html via server/scripts/sync_bridge.mjs.\n` +
  `export const BRIDGE_HTML = ${JSON.stringify(html)};\n` +
  `export const BRIDGE_HTML_SCRIPT_SHA256 = ${JSON.stringify(scriptSha256)};\n`;

if (checkOnly) {
  const mismatches = [];
  const checkFile = (filePath, expected) => {
    if (!fs.existsSync(filePath)) {
      mismatches.push(`${path.relative(REPO_ROOT, filePath)} (missing)`);
      return;
    }
    const actual = fs.readFileSync(filePath, "utf8");
    if (actual !== expected) {
      mismatches.push(`${path.relative(REPO_ROOT, filePath)} (out of sync)`);
    }
  };
  checkFile(SERVER_TS, tsOut);
  checkFile(PAGES_HTML, html);
  if (fs.existsSync(DIST_HTML)) {
    checkFile(DIST_HTML, html);
  }
  if (mismatches.length > 0) {
    console.error(
      `bridge.html drift detected:\n  - ${mismatches.join("\n  - ")}\nRun: node server/scripts/sync_bridge.mjs`,
    );
    process.exit(1);
  }
  console.log(`bridge.html sync verified (${html.length} bytes, ${scriptSha256 || "no-script"})`);
  process.exit(0);
}

fs.writeFileSync(SERVER_TS, tsOut, "utf8");
fs.mkdirSync(path.dirname(PAGES_HTML), { recursive: true });
fs.writeFileSync(PAGES_HTML, html, "utf8");
if (fs.existsSync(path.dirname(DIST_HTML))) {
  fs.writeFileSync(DIST_HTML, html, "utf8");
}

console.log(
  `Synced bridge.html (${html.length} bytes, ${scriptSha256 || "no-script"}) -> server/src/bridge_html.ts + docs/bridge.html`,
);
