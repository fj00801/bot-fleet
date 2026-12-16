# 006 EVMクロスチェーン ETH 実効価格モニター（Base × Arbitrum）

## 背景（2026-12-10 方針転換）

- FJ の方針転換：Solana は「Rust 学習のために選んだ練習場」から「戦場の1つ」に。監視はチェーン横断へ広げ、手段は Rust＋生成AI のまま
- この実験はその第一歩で、目的は2つ：①フリートの骨格（quote 連鎖→CSV→Actions）が Solana の外でもそのまま回ることの実証、②チェーン間の ETH 実効価格差の分布を測ること

## 何を測るか

- KyberSwap Aggregator API（鍵なし・無料、2026-12-10 に VM から疎通確認済み）で、Base と Arbitrum の両方で同じ量の ETH（0.044 ETH ≒ ¥10,000 相当）を USDC に売る quote を取る
  - Base: `https://aggregator-api.kyberswap.com/base/api/v1/routes`、USDC `0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913`
  - Arbitrum: `https://aggregator-api.kyberswap.com/arbitrum/api/v1/routes`、USDC `0xaf88d065e77c8cC2239327C5EDb3A432268e5831`
  - ETH は native 表記 `0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE`。ヘッダ `x-client-id` が必要
- 各チェーンで売り quote の out（USDC）をそのまま買い戻し quote（USDC→ETH）の入力にして、チェーン別 roundtrip_loss_pct も測る（exp-003 の Solana 直接往復 ≈0.01% と比べる）
- 記録する値：両チェーンの実効価格（USDC/ETH）、gap_pct（高い方−安い方）、両チェーンの roundtrip_loss_pct、route の exchange 名、gasUsd
- 前提の正直な注記：チェーン間の価格差は、資産を橋渡し（bridge）する費用と時間、または両チェーンに在庫を置く資金分割がなければ直接は取れない。¥10,000 では bridge 手数料だけで差を食う可能性が高い。測るのは「差がどれくらいの頻度・大きさで出るか」と「執行コストのチェーン比較」で、取れる主張はしない

## 合格の形

- gap_pct が **0.10% 超の回が 60回中 6回以上**なら「有望・もっと観測する」（bridge 費用を考え、001 の 0.05% より高く設定）。それ未満なら「やらない（今の形では）」だが、骨格のチェーン非依存実証としては完了とする
- 副次的な観測：roundtrip_loss_pct のチェーン比較（Base / Arbitrum / Solana exp-003）

## 終了条件

- 60回 × 1セットでまず判定する
- API のレート制限に当たったら間隔を広げて継続。あるチェーンが失敗した回は空欄で記録し、もう片方は続ける

## コスト前提

- quote の実効価格にはプール手数料が含まれている。gas は gasUsd として別途記録する（L2 は安いがゼロではない）
- quote は見積もりであり約定ではない。合格しても即実弾ではなく、次の検証（bridge 費用の実測、在庫分割の資金効率）に進むだけ

## 結果

（未実施。2026-12-10 設計）

## 判定（2026-12-16、PC並行測定）

- gap 平均0.013%・最大0.032%、>0.10% は 0/60、base 高 49/60。合格の形に届かず。
- 判定: **終了**。ブリッジコスト以前に gap 自体が小さい。
