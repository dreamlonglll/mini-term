#!/usr/bin/env bash
# 把 `cargo build --timings` 的报告摘要写进 job summary(release.yml 的 helper 与桌面构建作业调用)。
#
#   bash .github/scripts/cargo_timings_summary.sh <标题> <artifact 名> [报告路径]
#
# 摘要只取几个数:总耗时、fresh / dirty 单元数(fresh 多 = 缓存命中好)、并发度,外加最慢的
# 10 个单元;完整的逐 crate 甘特图在同名 artifact 的 cargo-timing.html 里。
# 报告是 cargo 生成的 HTML,格式随 cargo 版本可能变:抽不到的字段记成「?」,绝不让发版失败。
set -uo pipefail

title="${1:?usage: cargo_timings_summary.sh <标题> <artifact 名> [报告路径]}"
artifact="${2:?usage: cargo_timings_summary.sh <标题> <artifact 名> [报告路径]}"
report="${3:-target/cargo-timings/cargo-timing.html}"
summary="${GITHUB_STEP_SUMMARY:-/dev/stdout}"

if [ ! -f "$report" ]; then
  echo "::notice::没有 timings 报告($report),构建多半没跑到收尾"
  exit 0
fi

# 汇总表一行一个 `<td>键:</td><td>值</td>`
field() {
  grep -oE "<td>$1:</td><td>[^<]*" "$report" | head -n 1 | sed 's/.*<td>//' | tr -d '\r'
}
total="$(field 'Total time')"
fresh="$(field 'Fresh units')"
dirty="$(field 'Dirty units')"
concurrency="$(field 'Max concurrency')"

{
  echo "### cargo build 耗时 · $title"
  echo
  echo "| 总耗时 | fresh 单元 | dirty 单元 | 最大并发 |"
  echo "|---|---|---|---|"
  echo "| ${total:-?} | ${fresh:-?} | ${dirty:-?} | ${concurrency:-?} |"
  echo
  echo "最慢的 10 个单元(完整甘特图见 artifact \`$artifact\` 里的 cargo-timing.html):"
  echo
  echo "| # | 单元 | 耗时 | 前端 | 代码生成 |"
  echo "|---|---|---|---|---|"
  # 单元表(class 恰为 my-table,不是 summary-table)按耗时降序,每行是连续的 <td>:序号、单元、总、前端、codegen
  awk '
    { sub(/\r$/, "") }
    /<table class="my-table">/ { in_table = 1; next }
    in_table && /<\/table>/ { exit }
    in_table && /^<td>[0-9]+\.<\/td>$/ {
      idx = $0; getline unit; getline total; getline front; getline codegen
      row = idx "\t" unit "\t" total "\t" front "\t" codegen
      gsub(/\r/, "", row); gsub(/<\/?td>/, "", row); gsub(/\|/, "\\|", row)
      n = split(row, f, "\t")
      printf "| %s | %s | %s | %s | %s |\n", f[1], f[2], f[3], f[4], f[5]
      if (++count == 10) exit
    }
  ' "$report"
  echo
} >> "$summary"
