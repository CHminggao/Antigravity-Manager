#!/usr/bin/env bash
# headless 纯净性守卫。
#
# 镜像能从 1.6GB 降到 220MB，只因为两件事没有回归：
#   1. Cargo 依赖图里不出现 tauri / gtk / webkit 等桌面栈；
#   2. 二进制只动态链接 libc/libm/libgcc_s。
# 上游同步（git merge）时这两点可能被静默破坏，本脚本负责让它响亮地失败。
#
# 用法:
#   ./scripts/check-headless-clean.sh                仅依赖检查（快，无需编译）
#   ./scripts/check-headless-clean.sh target/release/antigravity-server
#                                                    额外检查二进制的动态链接（build 之后）

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT/src-tauri" || { echo "FAIL: 找不到 src-tauri"; exit 1; }

FAILED=0
fail() { echo "FAIL: $*"; FAILED=1; }
ok()   { echo "ok   $*"; }

echo "==> 1/3 依赖图不得包含桌面栈"
FORBIDDEN='tauri|gtk|webkit|javascriptcore|libsoup|rsvg|appindicator'
HITS=$(cargo tree --no-default-features --features headless 2>/dev/null | grep -Ei "$FORBIDDEN" | grep -v '^antigravity-tools' || true)
if [ -n "$HITS" ]; then
  fail "headless 依赖树出现桌面栈："
  echo "$HITS" | sed 's/^/       /'
  echo "       修复：把新增依赖改为 optional=true，并挂到 Cargo.toml 的 desktop feature。"
else
  ok "依赖树干净（无 tauri/gtk/webkit/soup/rsvg/appindicator）"
fi

echo "==> 2/3 tauri 必须完全不在图中"
if cargo tree --no-default-features --features headless -i tauri >/dev/null 2>&1; then
  fail "tauri 仍在 headless 依赖图中"
else
  ok "cargo tree -i tauri 未命中"
fi

echo "==> 3/3 二进制动态链接（可选）"
BIN="${1:-}"
if [ -z "$BIN" ]; then
  ok "未提供二进制路径，跳过"
elif [ ! -f "$BIN" ]; then
  fail "二进制不存在: $BIN"
else
  GRAPHICS=$(ldd "$BIN" 2>/dev/null | grep -Ei 'gtk|webkit|javascriptcore|gdk|cairo|pango|libsoup|gst|appindicator' || true)
  if [ -n "$GRAPHICS" ]; then
    fail "二进制链接了桌面图形库："
    echo "$GRAPHICS" | sed 's/^/       /'
  else
    ok "二进制未链接桌面图形库"
  fi
  echo "     实际依赖："
  ldd "$BIN" 2>/dev/null | sed 's/ (0x[0-9a-f]*)$//' | awk '{print "       "$1}' | grep -v '^ *$'
fi

[ "$FAILED" -eq 0 ] && echo -e "\n全部通过：headless 仍与桌面栈解耦。" || echo -e "\n存在失败项，镜像体积大概率已回归。"
exit "$FAILED"
