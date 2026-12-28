# Energon M0-H2 five-baseline replay

The clean Release run covered 25 frozen cases in 280 fresh endpoint sessions. Each route ran twice for each case and mode. The G02 hard crop and soft clip ran separately, as did X02 flat and shaded. The replay also tested successful delivery, rollback and a million-face diagnostic. The 2.5 s target was exceeded in 8 of 8 G01-5 runs. See the [deviation report](m0-h2-deviation-report.md) for the measurement limits.

## Source and environment

The corrective commit on `feat/m0-h2-baselines-and-replay` descends directly from this single-parent chain.

`35d57f6376f5bbfb33580fb3e0b9e8f61de2c790 → f7ab609d5be0c9b79ffa28c3c601953858a0f830 → 1366e466a0cf8a38f178758955638f5234de838c`

The archive records the commit in `REVISION`. The tables use only `evidence/clean-replay-results.json`, SHA-256 `97d0f7468eb30bb9b5abcd3f9678e97b81926b8dc1d26a58e62712ae64cb26d1`. The host ran macOS 27.3 arm64 on Apple M5 Max. The replay compiled with `cargo build --offline --locked --workspace --release --bins` and placed both Cargo output and temporary files outside the checkout.

| Command | Path | Version |
|---|---|---|
| rustc | `/Users/tfjiang/.cargo/bin/rustc` | rustc 1.99.0 (b940084d7 2026-09-28) |
| cargo | `/Users/tfjiang/.cargo/bin/cargo` | cargo 1.99.0 (5f94df478 2026-08-27) |
| node | `/opt/homebrew/bin/node` | v25.8.1 |
| python3 | `/Library/Frameworks/Python.framework/Versions/3.11/bin/python3` | Python 3.11.2 |

## PV9 payloads

The actual `tools` array for `inspect`, `eval`, `tx` and `output` was identical in all 280 core replies. Its compact JSON alone measured **1448 UTF-8 bytes, 1448 Unicode characters, 368 o200k_base tokens and 357 cl100k_base tokens**. The array appears at `tools.requests[0]` in the evidence. It is already in each session's core response.

The offline MIT `gpt-tokenizer` 3.4.0 modules were

- `/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer/cjs/encoding/o200k_base.js`
- `/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer/cjs/encoding/cl100k_base.js`

The following counts include all request and response lines in each session, excluding transport LF. Each pair gives **o200k_base / cl100k_base**. A comma separates distinct first and second samples. Equal pairs are printed once. MCP includes its RPC envelope and both returned representations. The rounds column also gives tool calls per session. Every request has one response.

| Case | Mode | Rounds | CLI JSON | CLI Pipe | MCP JSON | MCP Pipe |
|---|---|---:|---:|---:|---:|---:|
| G01-1 | cleanup | 4 | 773/757 | 743/728 | 1615/1592 | 1585/1564 |
| G01-2 | cleanup | 4 | 773/757 | 743/728 | 1615/1592 | 1585/1564 |
| G01-3 | cleanup | 4 | 773/757 | 743/728 | 1615/1592 | 1585/1564 |
| G01-4 | cleanup | 4 | 773/757 | 743/728 | 1615/1592 | 1585/1564 |
| G01-5 | cleanup | 4 | 773/757 | 743/728 | 1615/1592 | 1585/1564 |
| G02-1 | hard | 3 | 662/646 | 651/636 | 1403/1382 | 1392/1373 |
| G02-1 | soft_clip | 3 | 669/653 | 658/643 | 1410/1389 | 1399/1379 |
| G02-2 | hard | 3 | 662/646 | 651/636 | 1403/1382 | 1392/1373 |
| G02-2 | soft_clip | 3 | 669/653 | 658/643 | 1410/1389 | 1399/1379 |
| G02-3 | hard | 3 | 662/646 | 651/636 | 1403/1382 | 1392/1373 |
| G02-3 | soft_clip | 3 | 669/653 | 658/643 | 1410/1389 | 1399/1379 |
| G02-4 | hard | 3 | 662/646 | 651/636 | 1403/1382 | 1392/1373 |
| G02-4 | soft_clip | 3 | 669/653 | 658/643 | 1410/1389 | 1399/1379 |
| G02-5 | hard | 3 | 662/646 | 651/636 | 1403/1382 | 1392/1373 |
| G02-5 | soft_clip | 3 | 669/653 | 658/643 | 1410/1389 | 1399/1379 |
| G03-1 | tint | 3 | 670/654 | 660/645 | 1418/1397 | 1408/1388 |
| G03-2 | tint | 3 | 670/654 | 660/645 | 1418/1397 | 1408/1388 |
| G03-3 | tint | 3 | 670/654 | 660/645 | 1418/1397 | 1408/1388 |
| G03-4 | tint | 3 | 670/654 | 660/645 | 1418/1397 | 1408/1388 |
| G03-5 | tint | 3 | 670/654 | 660/645 | 1418/1397 | 1408/1388 |
| M03-1 | clip | 4 | 908/888 | 897/878 | 1940/1918 | 1929/1909 |
| M03-2 | clip | 4 | 908/888 | 897/878 | 1940/1918 | 1929/1909 |
| M03-3 | clip | 4 | 908/888 | 897/878 | 1940/1918 | 1929/1909 |
| M03-4 | clip | 4 | 908/888 | 897/878 | 1940/1918 | 1929/1909 |
| M03-5 | clip | 4 | 908/888 | 897/878 | 1940/1918 | 1929/1909 |
| X02-1 | flat | 3 | 1014/994 | 1004/985 | 2116/2095 | 2106/2087 |
| X02-1 | shaded | 3 | 1016/996 | 1006/987 | 2119/2098 | 2109/2090 |
| X02-2 | flat | 3 | 1014/994 | 1004/985 | 2116/2095 | 2106/2087 |
| X02-2 | shaded | 3 | 1016/996 | 1006/987 | 2119/2098 | 2109/2090 |
| X02-3 | flat | 3 | 1014/994 | 1004/985 | 2116/2095 | 2106/2087 |
| X02-3 | shaded | 3 | 1016/996 | 1006/987 | 2119/2098 | 2109/2090 |
| X02-4 | flat | 3 | 1014/994 | 1004/985 | 2116/2095 | 2106/2087 |
| X02-4 | shaded | 3 | 1016/996 | 1006/987 | 2119/2098 | 2109/2090 |
| X02-5 | flat | 3 | 1014/994 | 1004/985 | 2116/2095 | 2106/2087 |
| X02-5 | shaded | 3 | 1016/996 | 1006/987 | 2119/2098 | 2109/2090 |

## Independent readback

G01 supplied the protected interval to `gs.floaters` and compared every retained 59-float record in the exported PLY with the input in physical ID order. G02 reconstructed the expected set from the probe IDs and the frozen grid ranges. Hard clipping used the closed world box ±1 m. Soft clipping used the same box with a 3σ support limit. G03 compared the decoded red and alpha gains with the source and the three frozen bands. Every byte outside the two editable floats in glass was preserved, including all higher-order SH coefficients. M03 ran `mesh.health` on `m1@2` and independently recomputed the exported OBJ area, edge incidences and ring components.

| Case suffix | G01 protected IDs | G01 deleted IDs | G01 kept | G02 hard kept / exact columns | G02 soft kept / shrunk | G03 glass / clamped | M03 OBJ area m² |
|---|---|---|---:|---:|---:|---:|---:|
| 1 | [980000, 990000) | [990000, 1000000) | 990000 | 300777 / 14 | 300777 / 43052 | 30000 / 10000 | 13 |
| 2 | [970000, 980000) | [980000, 1000000) | 980000 | 300777 / 14 | 300777 / 43052 | 60000 / 20000 | 14 |
| 3 | [960000, 970000) | [970000, 1000000) | 970000 | 300777 / 14 | 300777 / 43052 | 90000 / 30000 | 15 |
| 4 | [950000, 960000) | [960000, 1000000) | 960000 | 300777 / 14 | 300777 / 43052 | 120000 / 40000 | 16 |
| 5 | [940000, 950000) | [950000, 1000000) | 950000 | 300777 / 14 | 300777 / 43052 | 150000 / 50000 | 17 |

No protected G01 row was lost. Both G02 operations removed 699,223 centers. The additional 43,052 shrinks explain the soft receipt's 742,275 changes. G03 retained all 500,000 rows. Maximum absolute red and alpha errors were 1.50205324e-08 and 8.46509263e-09. Every clipped OBJ had 202,000 faces, 4,000 boundary edges, two open rings of 2,000 edges each on the two cut planes and zero non-manifold edges. Both checks required relative area error ≤ 0.2%.

### X02 Metal

Each mode covered 20 frozen case/view combinations on every route and repetition. Every layer had IoU 1.0 and each marker centroid had 0 px error. The independent PNG decoder checked CRCs, the sRGB RGBA8 image, camera matrices, revision pins and every labeled foreground overlap pixel. The helper returned GPU mask bounds and cardinalities. The bounds match the gold rectangle and the hit count equals its area, proving full intersection. The marker comes from a separate one-ID GPU selection pass. Uploads below are bytes reported by the GPU helper per four-view request.

| Case | Mode | Mesh | GS | Frame | Marker passes | Total | Max sampled tree MiB |
|---|---|---:|---:|---:|---:|---:|---:|
| X02-1 | flat | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 538.1 |
| X02-1 | shaded | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 538.7 |
| X02-2 | flat | 28800256 | 92835120 | 121635376 | 85757232 | 207392608 | 540.4 |
| X02-2 | shaded | 28800256 | 92835120 | 121635376 | 85757232 | 207392608 | 539.0 |
| X02-3 | flat | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 534.3 |
| X02-3 | shaded | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 539.0 |
| X02-4 | flat | 28800256 | 92835120 | 121635376 | 85757232 | 207392608 | 538.4 |
| X02-4 | shaded | 28800256 | 92835120 | 121635376 | 85757232 | 207392608 | 540.0 |
| X02-5 | flat | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 538.1 |
| X02-5 | shaded | 28800256 | 92782640 | 121582896 | 85704752 | 207287648 | 535.9 |

### F1 million-face diagnostic

`million_faces()` writes a little-endian PLY grid of 1,000 × 500 unit squares with 501,501 vertices and 1,000,000 consistently wound triangles. Two fresh Release CLI processes loaded `grid.ply` and ran `inspect` with `{"topic":"mesh.health","id":"m1"}`. Both measured 500,000 m², 3,000 boundary edges, one ring and zero non-manifold edges or vertices. Use the full replay command below. The exact CLI lines are in `f1[].requests`.

| Sample | Health alone ms | Launch through health ms | Peak RSS KiB |
|---|---:|---:|---:|
| 1 | 1824.458 | 1865.038 | 138192 |
| 2 | 1795.299 | 1877.053 | 139232 |

### Delivery and rollback

The success trace published 218 bytes. Both readbacks passed and the triangle payload matched. The failure trace deliberately asserted four vertices after moving a triangle. Step 3 returned `assert_failed` and `rolled_back` with zero changes. Undo of `t1` returned `history_conflict`, then core reported revision 0 and no objects. Neither trace left staging residue.

| Trace | Rounds | Elapsed ms | Peak RSS KiB | Bytes | Characters | o200k / cl100k |
|---|---:|---:|---:|---:|---:|---:|
| successful_delivery | 2 | 129.400 | 3120 | 450 | 450 | 143/142 |
| failure_rollback | 3 | 5.621 | 2976 | 2331 | 2331 | 628/613 |

## End-to-end measurements

Each cell gives **first ms / second ms · maximum RSS MiB**. Time starts before spawning the endpoint and ends when the final receipt arrives. G01 includes publication. M03 also includes the clipped-scene health query. Independent Python validation runs afterwards. RSS uses Darwin `wait4` high-water data. See the separate X02 table for sampled tree totals. Run `sh replay.sh` at the extracted archive root, or execute the following from this checkout.

```sh
R=$(mktemp -d /private/tmp/energon-h2.XXXXXXXX) && python3 -B benchmarks/m0/replay_m0_h2.py --out "$R/out" --corpus "$R/c"
```

| Case | Mode | CLI JSON | CLI Pipe | MCP JSON | MCP Pipe |
|---|---|---:|---:|---:|---:|
| G01-1 | cleanup | 6863.8 / 4347.5 · 1017.8 | 2788.3 / 2831.5 · 1016.6 | 2849.2 / 2794.7 · 1016.0 | 2740.2 / 2747.0 · 1016.1 |
| G01-2 | cleanup | 2724.4 / 2696.8 · 1009.8 | 2726.5 / 2711.2 · 1009.8 | 2801.1 / 2817.2 · 1009.8 | 2891.7 / 3024.3 · 1010.0 |
| G01-3 | cleanup | 3223.0 / 3375.1 · 1003.5 | 2906.1 / 2678.9 · 1002.9 | 2776.6 / 2903.1 · 1003.1 | 2783.8 / 2685.9 · 1002.7 |
| G01-4 | cleanup | 2848.6 / 2888.1 · 996.6 | 2899.2 / 2803.8 · 997.0 | 2684.1 / 2754.9 · 996.6 | 2779.9 / 2826.7 · 998.6 |
| G01-5 | cleanup | 2933.5 / 3058.4 · 990.3 | 2878.5 / 2996.0 · 989.6 | 2646.7 / 2683.2 · 989.5 | 2717.1 / 2868.9 · 989.5 |
| G02-1 | hard | 300.2 / 293.9 · 189.4 | 285.6 / 284.0 · 189.5 | 285.2 / 285.3 · 189.5 | 287.0 / 282.2 · 189.5 |
| G02-1 | soft_clip | 505.7 / 497.0 · 442.3 | 505.5 / 509.2 · 442.3 | 510.8 / 502.3 · 442.3 | 600.1 / 562.3 · 442.3 |
| G02-2 | hard | 325.1 / 303.8 · 192.2 | 343.1 / 329.8 · 194.8 | 331.6 / 302.5 · 197.2 | 295.8 / 368.5 · 198.3 |
| G02-2 | soft_clip | 611.7 / 545.9 · 448.6 | 532.5 / 521.0 · 442.3 | 535.2 / 506.9 · 444.9 | 518.7 / 557.3 · 448.7 |
| G02-3 | hard | 282.1 / 287.7 · 189.5 | 286.4 / 295.6 · 189.5 | 332.0 / 284.5 · 194.4 | 283.3 / 286.5 · 189.5 |
| G02-3 | soft_clip | 499.4 / 549.4 · 442.3 | 489.6 / 500.5 · 442.3 | 500.9 / 498.6 · 444.1 | 545.3 / 499.4 · 445.6 |
| G02-4 | hard | 278.5 / 288.4 · 189.5 | 331.1 / 285.9 · 191.0 | 285.8 / 283.3 · 189.6 | 287.2 / 286.9 · 189.5 |
| G02-4 | soft_clip | 574.0 / 491.7 · 445.1 | 495.3 / 499.2 · 442.3 | 499.5 / 497.9 · 442.3 | 497.0 / 494.8 · 442.3 |
| G02-5 | hard | 277.8 / 275.1 · 189.5 | 274.5 / 273.6 · 189.5 | 275.9 / 273.4 · 189.5 | 275.6 / 283.2 · 189.6 |
| G02-5 | soft_clip | 563.7 / 507.0 · 450.5 | 500.2 / 529.6 · 442.3 | 496.2 / 486.4 · 442.3 | 484.8 / 490.6 · 442.3 |
| G03-1 | tint | 842.9 / 811.3 · 460.4 | 808.9 / 811.2 · 460.4 | 885.1 / 828.2 · 460.3 | 844.7 / 849.4 · 460.4 |
| G03-2 | tint | 858.4 / 851.0 · 462.3 | 825.7 / 876.2 · 462.3 | 977.2 / 841.8 · 462.3 | 846.9 / 845.4 · 462.3 |
| G03-3 | tint | 842.4 / 827.3 · 463.7 | 852.4 / 932.6 · 463.7 | 836.8 / 878.4 · 463.6 | 848.3 / 853.3 · 463.6 |
| G03-4 | tint | 854.7 / 853.0 · 465.1 | 855.5 / 847.0 · 465.1 | 817.3 / 812.2 · 465.1 | 833.7 / 828.6 · 465.0 |
| G03-5 | tint | 863.9 / 822.3 · 466.5 | 822.6 / 841.5 · 466.6 | 833.4 / 820.7 · 466.5 | 821.4 / 817.8 · 466.5 |
| M03-1 | clip | 954.1 / 925.5 · 125.3 | 960.0 / 961.1 · 125.5 | 977.4 / 1066.4 · 128.4 | 1022.3 / 1010.4 · 127.4 |
| M03-2 | clip | 1122.4 / 1050.2 · 129.6 | 1242.6 / 1077.2 · 130.0 | 1373.0 / 4605.7 · 130.8 | 2892.1 / 1680.5 · 131.0 |
| M03-3 | clip | 1783.2 / 1211.3 · 128.8 | 1175.3 / 1080.8 · 127.5 | 1006.9 / 971.6 · 125.5 | 994.4 / 968.1 · 125.6 |
| M03-4 | clip | 992.1 / 973.6 · 125.0 | 984.8 / 995.0 · 125.0 | 1025.4 / 985.9 · 125.1 | 982.4 / 976.8 · 125.1 |
| M03-5 | clip | 989.6 / 979.0 · 125.5 | 1003.6 / 1026.1 · 126.4 | 985.4 / 993.7 · 125.5 | 989.6 / 979.7 · 125.6 |
| X02-1 | flat | 1415.6 / 1086.8 · 289.3 | 1192.8 / 1132.5 · 289.3 | 1130.8 / 1109.5 · 289.3 | 1154.5 / 1091.3 · 289.2 |
| X02-1 | shaded | 1182.9 / 1229.6 · 289.5 | 1320.5 / 1595.5 · 289.5 | 1517.4 / 1555.7 · 289.5 | 1696.4 / 1875.2 · 289.5 |
| X02-2 | flat | 1723.9 / 1836.5 · 289.8 | 1808.3 / 1606.2 · 289.7 | 1338.2 / 1222.6 · 289.6 | 1249.0 / 1200.5 · 289.5 |
| X02-2 | shaded | 1142.6 / 1086.8 · 289.5 | 1081.4 / 1159.1 · 289.2 | 1152.1 / 1156.8 · 289.5 | 1065.5 / 1162.7 · 289.3 |
| X02-3 | flat | 1131.6 / 1069.5 · 289.5 | 1101.3 / 1098.2 · 289.2 | 1104.1 / 1095.7 · 289.5 | 1134.5 / 1072.0 · 289.4 |
| X02-3 | shaded | 1091.2 / 1066.5 · 289.3 | 1081.7 / 1074.0 · 289.2 | 1212.0 / 1276.2 · 289.6 | 1258.0 / 1151.3 · 288.8 |
| X02-4 | flat | 1149.4 / 1116.9 · 289.5 | 1164.6 / 1201.1 · 289.5 | 1198.8 / 1083.9 · 289.3 | 1155.2 / 1110.3 · 289.4 |
| X02-4 | shaded | 1202.5 / 1229.3 · 289.5 | 1232.2 / 1139.7 · 289.5 | 1116.5 / 1114.8 · 289.5 | 1211.4 / 1312.1 · 289.6 |
| X02-5 | flat | 1288.2 / 1133.6 · 289.8 | 1175.4 / 1099.3 · 289.2 | 1165.0 / 1191.4 · 289.3 | 1212.8 / 1147.9 · 289.5 |
| X02-5 | shaded | 1059.4 / 1119.4 · 289.2 | 1623.0 / 1963.2 · 289.6 | 1779.4 / 1784.4 · 289.7 | 1878.8 / 1645.0 · 289.7 |
