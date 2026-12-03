#!/usr/bin/env node
// 重放 headless/desktop 门控标注。
//
// 用途：`git merge upstream/main` 之后，上游新增的 Tauri 命令会带着裸
// `#[tauri::command]` 进来，导致 `--features headless` 编译失败（E0433 tauri::State）。
// 本脚本按目录规则重新打上标注，幂等（重复执行结果不变）。
//
// 规则：
//   src-tauri/src/commands/*.rs   → 整个 item 加 #[cfg(feature = "desktop")]
//                                   （命令体只服务桌面端，headless 无需编译）
//   src-tauri/src/proxy/*_sync.rs → 仅属性换成 #[cfg_attr(feature = "desktop", tauri::command)]
//                                   （函数体被管理 API 复用，必须保留编译）
//
// 用法：
//   node scripts/gate-desktop-cmds.mjs          应用
//   node scripts/gate-desktop-cmds.mjs --check  只检查，有改动则退出码 1（CI 用）

import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const ROOT = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const SRC = join(ROOT, "src-tauri", "src");
const CFG = '#[cfg(feature = "desktop")]';
const checkOnly = process.argv.includes("--check");

const COMMAND_ATTR = /^(\s*)#\[tauri::command(\([^\]]*\))?\]\s*$/;
const CFG_ATTR_ONLY = /^(\s*)#\[cfg_attr\(feature = "desktop", tauri::command(\([^\]]*\))?\)\]\s*$/;
const MOD_AFTER_CFG = /^\s*(pub\s+)?mod\s+\w+\s*\{/;

/** 整个文件已被 `#[cfg(feature = "desktop")] mod xxx {` 包住时，无需逐项标注 */
function wholeFileGated(lines) {
  for (let i = 0; i < lines.length - 2; i++) {
    if (lines[i].trim() === CFG && MOD_AFTER_CFG.test(lines[i + 1])) return true;
  }
  return false;
}

function gateSnakeCaseCommand(lines) {
  const out = [];
  let changes = 0;
  for (let i = 0; i < lines.length; i++) {
    const m = COMMAND_ATTR.exec(lines[i]);
    if (!m) {
      out.push(lines[i]);
      continue;
    }
    const indent = m[1];
    // 上一行已经是门控 → 幂等跳过
    if ((out[out.length - 1] ?? "").trim() === CFG) {
      out.push(lines[i]);
      continue;
    }
    out.push(indent + CFG);
    out.push(lines[i]);
    changes++;
  }
  return { lines: out, changes };
}

function demoteToCfgAttr(lines) {
  const out = [];
  let changes = 0;
  for (let i = 0; i < lines.length; i++) {
    const cmd = COMMAND_ATTR.exec(lines[i]);
    if (cmd) {
      // 去掉此前误加的整体门控，避免函数体被移出 headless
      if ((out[out.length - 1] ?? "").trim() === CFG) out.pop();
      const args = cmd[2] ?? "";
      out.push(`${cmd[1]}#[cfg_attr(feature = "desktop", tauri::command${args})]`);
      changes++;
      continue;
    }
    // 已是目标形态 → 幂等
    if (CFG_ATTR_ONLY.test(lines[i])) {
      out.push(lines[i]);
      continue;
    }
    out.push(lines[i]);
  }
  return { lines: out, changes };
}

function collect(dir, filter) {
  try {
    return readdirSync(dir)
      .filter(filter)
      .map((f) => join(dir, f));
  } catch {
    return [];
  }
}

const commandFiles = collect(join(SRC, "commands"), (f) => f.endsWith(".rs"));
// mod.rs 也含命令；cloudflared.rs 由 mod 门控，脚本内部会跳过
const syncFiles = collect(join(SRC, "proxy"), (f) => f.endsWith("_sync.rs"));

let total = 0;
const touched = [];

for (const [files, apply] of [
  [commandFiles, gateSnakeCaseCommand],
  [syncFiles, demoteToCfgAttr],
]) {
  for (const file of files) {
    const before = readFileSync(file, "utf8");
    const lines = before.split("\n");
    if (wholeFileGated(lines)) continue;

    const { lines: after, changes } = apply(lines);
    if (!changes) continue;

    total += changes;
    touched.push(`${file.replace(ROOT, "").replace(/\\/g, "/")}  (+${changes})`);
    if (!checkOnly) writeFileSync(file, after.join("\n"), "utf8");
  }
}

if (!total) {
  console.log("[gate-desktop-cmds] 无需改动，标注已完整。");
  process.exit(0);
}

console.log(`[gate-desktop-cmds] ${checkOnly ? "待处理" : "已处理"} ${total} 处：`);
for (const t of touched) console.log("  " + t);

if (checkOnly) {
  console.error(
    "\n[gate-desktop-cmds] 检测到未门控的 Tauri 命令。执行 `node scripts/gate-desktop-cmds.mjs` 修复。",
  );
  process.exit(1);
}
