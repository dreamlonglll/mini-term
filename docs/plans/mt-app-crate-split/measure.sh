#!/usr/bin/env bash
# mt-app 编译耗时实测(配套文档:../2026-12-13-mt-app-crate-split.md)。
#
# 用法(Git Bash,在仓库根目录;跑之前先关掉 dev 实例,否则 build 档卡在替换 mini-term.exe):
#   bash docs/plans/mt-app-crate-split/measure.sh <输出目录> [探针文件] [测试包名]
#
#   输出目录   放 measure.log、每步的 cargo 输出、两份 cargo timings 报告(.html)
#   探针文件   被 touch / 临时插一行注释的源文件,缺省 crates/mt-app/src/agent_session/timeline.rs。
#              拆完 crate 之后改成各 crate 里的文件,分别量「改这一层」的耗时
#   测试包名   量测试 harness 用的包,缺省 mt-app;拆完之后换成 mt-app-git 之类
#
# 对仓库的影响:
# - 源码:只在探针文件中部临时插一行 `// __mt_split_probe__`,量完按原样删掉;
#   脚本结束时打印 `git status --short`,应为空(本来就有未提交改动的除外)
# - target/:冷态两步(07 / 08)关增量重编工作区全部 crate,连带 patches/ 下两个路径依赖
#   的下游(gpui-base / gpui-component 等),多占约 1.5 GB、耗时约 2.5 分钟
# - 冷态那步会换掉 target/debug/mini-term.exe,最后一步重跑一次普通 build 还原
#
# 读数:
# - 02 / 03 / 04 = 增量 build 的地板(前端固定开销 + codegen 复用 + 链接)
# - 06           = 增量 check 的地板(只有前端)
# - 07 / 08      = 冷态各 crate 耗时,看输出目录里的 07_*.html / 08_*.html
# - 10           = 测试 harness 的增量地板
set -u

OUT="${1:?用法: measure.sh <输出目录> [探针文件] [测试包名]}"
PROBE="${2:-crates/mt-app/src/agent_session/timeline.rs}"
TEST_PKG="${3:-mt-app}"
LOG="$OUT/measure.log"

mkdir -p "$OUT"
: > "$LOG"
touch "$OUT/.stamp"

now() { date +%s.%N; }

# step <标签> <命令...>:计时跑一步,输出进 <标签>.out;这一步新生成的 timings 报告复制成 <标签>.html
step() {
  local label="$1"; shift
  local t0 t1 rc newest
  t0=$(now)
  "$@" > "$OUT/$label.out" 2>&1; rc=$?
  t1=$(now)
  printf '%-44s rc=%d  %7.1fs\n' "$label" "$rc" "$(awk "BEGIN{print $t1 - $t0}")" | tee -a "$LOG"
  newest=$(ls -t target/cargo-timings/cargo-timing-*.html 2>/dev/null | head -1)
  if [ -n "${newest:-}" ] && [ "$newest" -nt "$OUT/.stamp" ]; then cp "$newest" "$OUT/$label.html"; fi
  touch "$OUT/.stamp"
}

# --- build 档 ---
step 01_build_bring_up_to_date            cargo build -p mt-app
touch "$PROBE"
step 02_build_touch_only                  cargo build -p mt-app
# 真实编辑:探针文件中部插一行注释(其后的行号整体下移,贴近「中间加一行」的日常改动)
MID=$(( $(wc -l < "$PROBE") / 2 ))
sed -i "${MID}i // __mt_split_probe__" "$PROBE"
step 03_build_one_line_edit               cargo build -p mt-app
sed -i '/^\/\/ __mt_split_probe__$/d' "$PROBE"
step 04_build_edit_reverted               cargo build -p mt-app

# --- check 档(只有前端,没有 codegen 与链接) ---
step 05_check_bring_up_to_date            cargo check -p mt-app
touch "$PROBE"
step 06_check_touch_only                  cargo check -p mt-app

# --- 冷态:关增量,工作区 crate 全部重来(第三方依赖复用缓存) ---
export CARGO_INCREMENTAL=0
step 07_cold_check_workspace_timings      cargo check -p mt-app --timings
step 08_cold_build_workspace_timings      cargo build -p mt-app --timings
unset CARGO_INCREMENTAL

# --- 测试 harness ---
step 09_test_norun_bring_up_to_date       cargo test -p "$TEST_PKG" --no-run
touch "$PROBE"
step 10_test_norun_touch_only             cargo test -p "$TEST_PKG" --no-run

# --- 收尾:把冷态那步换掉的 target/debug/mini-term.exe 还原成增量档那份 ---
step 11_restore_incremental_build         cargo build -p mt-app

git status --short >> "$LOG"
echo DONE >> "$LOG"
