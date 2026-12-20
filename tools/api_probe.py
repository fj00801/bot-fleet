#!/usr/bin/env python3
"""VPS疎通テスト: exp-002/007/008 が使う公開APIへ定期アクセスし、
HTTPステータスをCSVに記録する。合格基準(panel 2026-12-19):
48時間で403ゼロ・429率5%未満。

使い方:
  python3 api_probe.py            # 既定: 60秒間隔 x 2880回 = 48時間
  ROUNDS=2 INTERVAL_SEC=5 python3 api_probe.py   # 動作確認
結果は api_probe.csv に追記。Ctrl+Cで止めてもCSVは残る。
"""
import csv
import os
import time
import urllib.request
import urllib.error
from collections import Counter
from datetime import datetime, timezone

# (名前, method, url, body) — 各実験の実装と同じエンドポイント
# Paraswapはパラメータ不足で400が返る想定。403でなければ「到達できている」判定。
TARGETS = [
    ("exp002-bitbank", "GET", "https://public.bitbank.cc/btc_jpy/depth", None),
    ("exp002-gmo", "GET", "https://api.coin.z.com/public/v1/orderbooks?symbol=BTC", None),
    ("exp007-geckoterminal", "GET",
     "https://api.geckoterminal.com/api/v2/networks/unichain/pools/0x8927058918e3cff6f55efe45a58db1be1f069e49", None),
    ("exp007-defillama", "GET",
     "https://coins.llama.fi/prices/current/coingecko:ethereum,coingecko:usd-coin", None),
    ("exp007-paraswap", "GET", "https://api.paraswap.io/prices/?network=130", None),
    ("exp008-hyperliquid", "POST", "https://api.hyperliquid.xyz/info",
     b'{"type":"metaAndAssetCtxs"}'),
]

ROUNDS = int(os.environ.get("ROUNDS", "2880"))
INTERVAL = float(os.environ.get("INTERVAL_SEC", "60"))
OUT = os.environ.get("OUT", "api_probe.csv")


def probe(method, url, body):
    req = urllib.request.Request(url, data=body, method=method, headers={
        "User-Agent": "bot-fleet-api-probe/1.0",
        "Content-Type": "application/json",
        "Accept": "application/json",
    })
    start = time.time()
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            resp.read(2048)
            return resp.status, int((time.time() - start) * 1000)
    except urllib.error.HTTPError as e:
        return e.code, int((time.time() - start) * 1000)
    except Exception:
        return 0, int((time.time() - start) * 1000)  # 0 = 接続失敗


def main():
    counts = Counter()
    total = 0
    new_file = not os.path.exists(OUT)
    with open(OUT, "a", newline="") as f:
        w = csv.writer(f)
        if new_file:
            w.writerow(["timestamp_utc", "target", "http_status", "latency_ms"])
        try:
            for r in range(ROUNDS):
                for name, method, url, body in TARGETS:
                    status, ms = probe(method, url, body)
                    ts = datetime.now(timezone.utc).isoformat(timespec="seconds")
                    w.writerow([ts, name, status, ms])
                    f.flush()
                    counts[(name, status)] += 1
                    total += 1
                    print(f"{ts} {name} HTTP {status} {ms}ms", flush=True)
                if r < ROUNDS - 1:
                    time.sleep(INTERVAL)
        except KeyboardInterrupt:
            print("\n中断。CSVは残っているよ。")
    print(f"\n=== 集計 (全{total}回) ===")
    for name, _, _, _ in TARGETS:
        sub = {s: c for (n, s), c in counts.items() if n == name}
        n = sum(sub.values())
        if n:
            r429 = 100.0 * sub.get(429, 0) / n
            print(f"{name}: {n}回 {dict(sorted(sub.items()))} 429率={r429:.1f}%")
    print("合格基準: 403ゼロ かつ 各API 429率5%未満 (48時間)")


if __name__ == "__main__":
    main()
