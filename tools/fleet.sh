#!/usr/bin/env bash
# fleet.sh — bot-fleet 28機（exp-017はゲート未通過のため対象外）を1コマンドで一括起動/停止するスクリプト
#
# Cursor を閉じても測定プロセスは生き残る（nohup + バックグラウンド）。
# Cursor 再起動後はこのスクリプト1回で全機復旧できる。
# tmux 等の外部ツールは不要（bash + coreutils のみ）。
#
# 使い方:
#   tools/fleet.sh start [--no-build] [002 007 ...]  # 全機（または指定機）を起動
#   tools/fleet.sh stop [--force] [002 ...]           # 停止（SIGINT→SIGTERM）
#   tools/fleet.sh restart [002 ...]                  # 停止してから起動
#   tools/fleet.sh status                             # 状態一覧（最終ログ行付き）
#   tools/fleet.sh logs 007 [-f]                      # ログ表示（-f で追尾）
#   tools/fleet.sh build [002 ...]                    # ビルドだけ
#
# ログと PID は .fleet/ 配下（git 管理外。.fleet/.gitignore で自己除外）。
# exp-004 用の金曜終値は .fleet/env に書いておくと毎回読まれる:
#   echo 'FRIDAY_CLOSE_USD=141.22' > .fleet/env
# （週ごとに更新。環境変数で直接渡してもよい）
#
# 環境変数:
#   FLEET_DRY_RUN=1   実行せず、やることだけ表示（テスト用）
#   FLEET_ROOT=path   リポジトリルート上書き（テスト用）

set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${FLEET_ROOT:-$(cd "$SCRIPT_DIR/.." && pwd)}"
STATE_DIR="$ROOT/.fleet"
PID_DIR="$STATE_DIR/pid"
LOG_DIR="$STATE_DIR/log"
DRY_RUN="${FLEET_DRY_RUN:-0}"

# 測定中の28機（017は素性確認ゲート通過後に追加）: "番号 ディレクトリ バイナリ名"
FLEET=(
  "002 002-cex-gap cex-gap"
  "004 004-tokenized-equities-weekend tokenized-equities-weekend"
  "007 007-sonic-unichain-pool-gap sonic-unichain-pool-gap"
  "008 008-perp-spot-basis perp-spot-basis"
  "010 010-bridge-delay bridge-delay"
  "011 011-lrt-lst-discount lrt-lst-discount"
  "012 012-emerging-l2-bridge emerging-l2-bridge"
  "013 013-pendle-pt-yt-discount pendle-pt-yt-discount"
  "014 014-l2-l1-withdrawal-lp l2-l1-withdrawal-lp"
  "015 015-weekend-perp-spot-fr weekend-perp-spot-fr"
  "016 016-lighter-hyperliquid-exec-cost lighter-hyperliquid-exec-cost"
  "018 018-solana-lst-apy-lag solana-lst-apy-lag"
  "019 019-solana-maintenance-resume-lag solana-maintenance-resume-lag"
  "020 020-solana-fixed-vs-dlmm-vol-fee fixed-vs-dlmm-vol-fee"
  "021 021-reward-end-lp-exit-lag reward-end-lp-exit-lag"
  "022 022-asymmetric-l2-canon-gap asymmetric-l2-canon-gap"
  "023 023-new-token-graduation-amm-clmm new-token-graduation-amm-clmm"
  "024 024-holiday-maintenance-lst-peg holiday-maintenance-lst-peg"
  "025 025-new-dex-vault-subsidy-expiry new-dex-vault-subsidy-expiry"
  "026 026-lst-redemption-queue-discount lst-redemption-queue-discount"
  "027 027-points-unwind-discount points-unwind-discount"
  "028 028-buyback-twap-pressure buyback-twap-pressure"
  "029 029-prediction-market-settlement prediction-market-settlement"
  "030 030-price-crack-expansion price-crack-expansion"
  "031 031-bridged-asset-misalignment bridged-asset-misalignment"
  "032 032-lst-lrt-points-end-discount lst-lrt-points-end-discount"
  "033 033-canonical-bridge-queue-peg-gap canonical-bridge-queue-peg-gap"
  "034 034-cex-maintenance-perp-spot-basis cex-maintenance-perp-spot-basis"
)

# .fleet/env があれば読む（FRIDAY_CLOSE_USD 等）
if [ -f "$STATE_DIR/env" ]; then
  # shellcheck disable=SC1091
  set -a; . "$STATE_DIR/env"; set +a
fi

ensure_state() {
  mkdir -p "$PID_DIR" "$LOG_DIR"
  # .fleet/ 全体を git 管理外にする（このファイル自体も含めて除外される）
  [ -f "$STATE_DIR/.gitignore" ] || printf '*\n' > "$STATE_DIR/.gitignore"
}

# 番号 -> "ディレクトリ バイナリ" を返す。未知の番号は空。
lookup() {
  local want="$1" entry id dir bin
  for entry in "${FLEET[@]}"; do
    read -r id dir bin <<<"$entry"
    if [ "$id" = "$want" ]; then echo "$dir $bin"; return 0; fi
  done
  return 1
}

all_ids() {
  local entry id dir bin
  for entry in "${FLEET[@]}"; do read -r id dir bin <<<"$entry"; echo "$id"; done
}

# 引数の番号リストを正規化（未指定なら全機）。未知番号はエラー。
resolve_ids() {
  if [ "$#" -eq 0 ]; then all_ids; return 0; fi
  local id
  for id in "$@"; do
    # "7" -> "007" のような短縮も受ける
    if [[ "$id" =~ ^[0-9]+$ ]]; then id="$(printf '%03d' "$((10#$id))")"; fi
    if lookup "$id" >/dev/null; then echo "$id";
    else echo "⚠️ 未知の実験番号: $id（対象: $(all_ids | tr '\n' ' ')）" >&2; return 1; fi
  done
}

pid_file() { echo "$PID_DIR/exp-$1.pid"; }
log_file() { echo "$LOG_DIR/exp-$1.log"; }

# PID が生きていて、かつ対象バイナリのプロセスか確認（PID再利用対策）
pid_alive() {
  local pid="$1" bin="$2"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || return 1
  if [ -r "/proc/$pid/cmdline" ]; then
    tr '\0' ' ' < "/proc/$pid/cmdline" | grep -q "$bin" || return 1
  fi
  return 0
}

running_pid() {
  local id="$1" dir bin pf pid
  read -r dir bin <<<"$(lookup "$id")"
  pf="$(pid_file "$id")"
  [ -f "$pf" ] || return 1
  pid="$(cat "$pf" 2>/dev/null)"
  if pid_alive "$pid" "$bin"; then echo "$pid"; return 0; fi
  return 1
}

# pidfile 外（Cursor ターミナル等）で手動起動中の同バイナリを探す
manual_pid() {
  local id="$1" dir bin
  read -r dir bin <<<"$(lookup "$id")"
  command -v pgrep >/dev/null 2>&1 || return 1
  pgrep -f "target/release/$bin( |$)" 2>/dev/null | head -n1
}

build_one() {
  local id="$1" dir bin
  read -r dir bin <<<"$(lookup "$id")"
  echo "🔨 exp-$id ビルド中..."
  if [ "$DRY_RUN" = "1" ]; then
    echo "   [dry-run] cargo build --release --manifest-path $ROOT/experiments/$dir/Cargo.toml"
    return 0
  fi
  if cargo build --release --manifest-path "$ROOT/experiments/$dir/Cargo.toml" \
       >>"$(log_file "$id")" 2>&1; then
    echo "   exp-$id ビルドOK"
    return 0
  else
    echo "⚠️ exp-$id ビルド失敗。ログ: $(log_file "$id")" >&2
    return 1
  fi
}

start_one() {
  local id="$1" dir bin exp_dir binary pid mpid
  read -r dir bin <<<"$(lookup "$id")"
  exp_dir="$ROOT/experiments/$dir"
  binary="$exp_dir/target/release/$bin"

  if pid="$(running_pid "$id")"; then
    echo "⏭️  exp-$id は起動中 (pid $pid)。スキップ"
    return 0
  fi
  if mpid="$(manual_pid "$id")" && [ -n "$mpid" ]; then
    echo "⚠️ exp-$id は pidfile 外で起動中らしい (pid $mpid)。二重起動を避けてスキップ"
    echo "   Cursor ターミナルで回しているなら、そちらを止めてから start してね"
    return 0
  fi
  if [ "$id" = "004" ] && [ -z "${FRIDAY_CLOSE_USD:-}" ]; then
    echo "⚠️ exp-004: FRIDAY_CLOSE_USD 未設定。終値乖離列が空欄になる"
    echo "   設定例: echo 'FRIDAY_CLOSE_USD=141.22' > .fleet/env"
  fi
  if [ "$DRY_RUN" = "1" ]; then
    echo "   [dry-run] (cd $exp_dir && nohup $binary >> $(log_file "$id") 2>&1 &)"
    return 0
  fi
  if [ ! -x "$binary" ]; then
    echo "⚠️ exp-$id バイナリがない: $binary（build してから）" >&2
    return 1
  fi
  # 実験ディレクトリで起動する（data/ への相対パス書き込みのため）
  ( cd "$exp_dir" || exit 1
    nohup "$binary" >>"$(log_file "$id")" 2>&1 &
    echo $! >"$(pid_file "$id")" )
  sleep 1
  if pid="$(running_pid "$id")"; then
    echo "▶️  exp-$id 起動 (pid $pid) ログ: $(log_file "$id")"
    tail -n1 "$(log_file "$id")" 2>/dev/null | sed 's/^/   /'
    return 0
  else
    echo "⚠️ exp-$id 起動直後に終了した。ログ末尾:" >&2
    tail -n5 "$(log_file "$id")" >&2 2>/dev/null
    rm -f "$(pid_file "$id")"
    return 1
  fi
}

stop_one() {
  local id="$1" force="$2" pid i
  if ! pid="$(running_pid "$id")"; then
    echo "⏭️  exp-$id は起動していない"
    rm -f "$(pid_file "$id")"
    return 0
  fi
  if [ "$DRY_RUN" = "1" ]; then echo "   [dry-run] kill -INT $pid (exp-$id)"; return 0; fi
  # Ctrl+C 相当の SIGINT。CSV はラウンドごとに flush されるので安全
  kill -INT "$pid" 2>/dev/null
  for i in $(seq 1 5); do pid_alive "$pid" "" || break; sleep 1; done
  if pid_alive "$pid" ""; then
    echo "   exp-$id が SIGINT で止まらないので SIGTERM"
    kill -TERM "$pid" 2>/dev/null
    for i in $(seq 1 5); do pid_alive "$pid" "" || break; sleep 1; done
  fi
  if pid_alive "$pid" ""; then
    if [ "$force" = "1" ]; then
      kill -KILL "$pid" 2>/dev/null
      echo "⏹️  exp-$id 強制停止 (pid $pid)"
    else
      echo "⚠️ exp-$id が止まらない (pid $pid)。--force で強制停止できる" >&2
      return 1
    fi
  else
    echo "⏹️  exp-$id 停止 (pid $pid)"
  fi
  rm -f "$(pid_file "$id")"
  return 0
}

cmd_start() {
  local do_build=1 ids=() arg
  for arg in "$@"; do
    case "$arg" in
      --no-build) do_build=0 ;;
      *) ids+=("$arg") ;;
    esac
  done
  ensure_state
  local resolved id rc=0 first=1
  resolved="$(resolve_ids "${ids[@]+"${ids[@]}"}")" || return 1
  for id in $resolved; do
    # 起動済み機はビルドもスキップ（測定を止めない）
    if running_pid "$id" >/dev/null; then
      echo "⏭️  exp-$id は起動中。スキップ"
      continue
    fi
    if [ "$do_build" = "1" ]; then
      build_one "$id" || { rc=1; continue; }
    fi
    # API への同時アクセス集中を避けて少しずらす
    [ "$first" = "1" ] || sleep 2
    first=0
    start_one "$id" || rc=1
  done
  echo "---"
  cmd_status
  return $rc
}

cmd_stop() {
  local force=0 ids=() arg
  for arg in "$@"; do
    case "$arg" in
      --force) force=1 ;;
      *) ids+=("$arg") ;;
    esac
  done
  ensure_state
  local resolved id rc=0 pid
  resolved="$(resolve_ids "${ids[@]+"${ids[@]}"}")" || return 1
  # 先に全機へ SIGINT を送ってから待つ（1機ずつ待つと10機で遅い）
  if [ "$DRY_RUN" != "1" ]; then
    for id in $resolved; do
      if pid="$(running_pid "$id")"; then kill -INT "$pid" 2>/dev/null; fi
    done
    sleep 2
  fi
  for id in $resolved; do stop_one "$id" "$force" || rc=1; done
  return $rc
}

cmd_restart() {
  local start_args=() ids=() arg
  for arg in "$@"; do
    case "$arg" in
      --no-build) start_args+=("--no-build") ;;
      *) ids+=("$arg"); start_args+=("$arg") ;;
    esac
  done
  cmd_stop "${ids[@]+"${ids[@]}"}" && cmd_start "${start_args[@]+"${start_args[@]}"}"
}

cmd_status() {
  ensure_state
  local id pid state last
  printf '%-8s %-10s %-8s %s\n' "機" "状態" "pid" "最終ログ行"
  for id in $(all_ids); do
    if pid="$(running_pid "$id")"; then state="▶️ 稼働中";
    elif pid="$(manual_pid "$id")" && [ -n "$pid" ]; then state="⚠️ 手動起動?";
    else state="⏹️ 停止"; pid="-"; fi
    last="$(tail -n1 "$(log_file "$id")" 2>/dev/null | cut -c1-90)"
    printf '%-8s %-10s %-8s %s\n' "exp-$id" "$state" "$pid" "$last"
  done
}

cmd_logs() {
  local id="${1:-}" follow="${2:-}"
  [ -n "$id" ] || { echo "使い方: fleet.sh logs 007 [-f]" >&2; return 1; }
  id="$(resolve_ids "$id")" || return 1
  ensure_state
  if [ "$follow" = "-f" ]; then tail -n 30 -f "$(log_file "$id")";
  else tail -n 30 "$(log_file "$id")"; fi
}

cmd_build() {
  ensure_state
  local resolved id rc=0
  resolved="$(resolve_ids "$@")" || return 1
  for id in $resolved; do build_one "$id" || rc=1; done
  return $rc
}

usage() {
  sed -n '2,30p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

main() {
  local cmd="${1:-status}"
  [ "$#" -gt 0 ] && shift
  case "$cmd" in
    start)   cmd_start "$@" ;;
    stop)    cmd_stop "$@" ;;
    restart) cmd_restart "$@" ;;
    status)  cmd_status ;;
    logs)    cmd_logs "$@" ;;
    build)   cmd_build "$@" ;;
    -h|--help|help) usage ;;
    *) echo "⚠️ 未知のコマンド: $cmd" >&2; usage >&2; return 1 ;;
  esac
}

main "$@"
