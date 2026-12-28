# Energon M0-H2 five-baseline report

R2 is measured from the same Release binaries built from the working tree. Every positive corpus case ran through CLI JSON, CLI Pipe, MCP JSON, and MCP Pipe, with two repetitions per route. Payload byte and token counts include each complete request and response line without the trailing transport newline.

| Baseline | Core result | Route measurements (median elapsed / peak process-tree RSS / o200k tokens) |
|---|---|---|
| G01-1 | 10,000 rows deleted, protected range retained, export readback passed | cli-json 2907.7 ms / 1016.0 MiB / 812 tok; cli-pipe 2881.6 ms / 1016.0 MiB / 789 tok; mcp-json 3626.3 ms / 1016.4 MiB / 1682 tok; mcp-pipe 4276.9 ms / 1017.1 MiB / 1660 tok |
| G01-2 | 20,000 rows deleted, protected range retained, export readback passed | cli-json 2864.4 ms / 1009.8 MiB / 812 tok; cli-pipe 2897.2 ms / 1009.8 MiB / 789 tok; mcp-json 3548.4 ms / 1012.0 MiB / 1682 tok; mcp-pipe 3849.7 ms / 1009.9 MiB / 1660 tok |
| G01-3 | 30,000 rows deleted, protected range retained, export readback passed | cli-json 3131.7 ms / 1002.8 MiB / 812 tok; cli-pipe 2950.5 ms / 1002.8 MiB / 789 tok; mcp-json 3135.0 ms / 1002.7 MiB / 1682 tok; mcp-pipe 3229.6 ms / 1002.9 MiB / 1660 tok |
| G01-4 | 40,000 rows deleted, protected range retained, export readback passed | cli-json 3163.8 ms / 997.7 MiB / 812 tok; cli-pipe 3039.3 ms / 996.6 MiB / 789 tok; mcp-json 3160.1 ms / 997.6 MiB / 1682 tok; mcp-pipe 3357.8 ms / 996.6 MiB / 1660 tok |
| G01-5 | 50,000 rows deleted, protected range retained, export readback passed | cli-json 3317.9 ms / 990.5 MiB / 812 tok; cli-pipe 3138.3 ms / 989.5 MiB / 789 tok; mcp-json 3687.9 ms / 990.9 MiB / 1682 tok; mcp-pipe 3204.1 ms / 989.5 MiB / 1660 tok |
| G02-1 | 699,223 rows deleted, 300,777 retained, room-frame hard crop, export readback passed | cli-json 657.0 ms / 126.7 MiB / 717 tok; cli-pipe 539.4 ms / 126.7 MiB / 712 tok; mcp-json 465.0 ms / 126.4 MiB / 1486 tok; mcp-pipe 450.7 ms / 126.4 MiB / 1482 tok |
| G02-2 | 699,223 rows deleted, 300,777 retained, room-frame hard crop, export readback passed | cli-json 622.5 ms / 126.6 MiB / 717 tok; cli-pipe 572.1 ms / 126.4 MiB / 712 tok; mcp-json 564.5 ms / 126.8 MiB / 1486 tok; mcp-pipe 452.0 ms / 126.3 MiB / 1482 tok |
| G02-3 | 699,223 rows deleted, 300,777 retained, room-frame hard crop, export readback passed | cli-json 450.1 ms / 126.3 MiB / 717 tok; cli-pipe 625.0 ms / 126.7 MiB / 712 tok; mcp-json 850.7 ms / 126.8 MiB / 1486 tok; mcp-pipe 705.0 ms / 126.5 MiB / 1482 tok |
| G02-4 | 699,223 rows deleted, 300,777 retained, room-frame hard crop, export readback passed | cli-json 611.5 ms / 126.7 MiB / 717 tok; cli-pipe 660.1 ms / 126.7 MiB / 712 tok; mcp-json 712.3 ms / 126.5 MiB / 1486 tok; mcp-pipe 927.0 ms / 126.5 MiB / 1482 tok |
| G02-5 | 699,223 rows deleted, 300,777 retained, room-frame hard crop, export readback passed | cli-json 545.6 ms / 126.6 MiB / 717 tok; cli-pipe 601.3 ms / 126.7 MiB / 712 tok; mcp-json 776.8 ms / 126.5 MiB / 1486 tok; mcp-pipe 765.3 ms / 126.8 MiB / 1482 tok |
| G03-1 | 30,000 tint rows, export readback passed | cli-json 1452.9 ms / 460.3 MiB / 718 tok; cli-pipe 1874.1 ms / 460.5 MiB / 709 tok; mcp-json 1344.3 ms / 460.4 MiB / 1487 tok; mcp-pipe 1129.1 ms / 460.8 MiB / 1479 tok |
| G03-2 | 60,000 tint rows, export readback passed | cli-json 2005.7 ms / 462.3 MiB / 718 tok; cli-pipe 1833.5 ms / 462.4 MiB / 709 tok; mcp-json 1008.1 ms / 462.8 MiB / 1487 tok; mcp-pipe 988.3 ms / 462.2 MiB / 1479 tok |
| G03-3 | 90,000 tint rows, export readback passed | cli-json 1020.0 ms / 463.7 MiB / 718 tok; cli-pipe 990.9 ms / 463.6 MiB / 709 tok; mcp-json 1138.8 ms / 463.7 MiB / 1487 tok; mcp-pipe 1014.0 ms / 463.5 MiB / 1479 tok |
| G03-4 | 120,000 tint rows, export readback passed | cli-json 1015.0 ms / 465.0 MiB / 718 tok; cli-pipe 975.3 ms / 465.1 MiB / 709 tok; mcp-json 966.6 ms / 464.9 MiB / 1487 tok; mcp-pipe 961.6 ms / 464.9 MiB / 1479 tok |
| G03-5 | 150,000 tint rows, export readback passed | cli-json 983.5 ms / 466.5 MiB / 718 tok; cli-pipe 962.6 ms / 466.5 MiB / 709 tok; mcp-json 972.8 ms / 466.4 MiB / 1487 tok; mcp-pipe 960.9 ms / 466.4 MiB / 1479 tok |
| M03-1 | 10,000 changed mesh records, area 13 m², 4000 boundary edges, 2 open rings, 0 non-manifold edges, OBJ readback passed | cli-json 1122.8 ms / 125.5 MiB / 962 tok; cli-pipe 1129.9 ms / 125.4 MiB / 957 tok; mcp-json 1119.8 ms / 125.4 MiB / 2022 tok; mcp-pipe 1120.7 ms / 125.5 MiB / 2018 tok |
| M03-2 | 10,000 changed mesh records, area 14 m², 4000 boundary edges, 2 open rings, 0 non-manifold edges, OBJ readback passed | cli-json 1114.7 ms / 125.4 MiB / 962 tok; cli-pipe 1111.5 ms / 125.5 MiB / 957 tok; mcp-json 1115.1 ms / 125.4 MiB / 2022 tok; mcp-pipe 1103.9 ms / 125.4 MiB / 2018 tok |
| M03-3 | 10,000 changed mesh records, area 15 m², 4000 boundary edges, 2 open rings, 0 non-manifold edges, OBJ readback passed | cli-json 1105.1 ms / 125.6 MiB / 962 tok; cli-pipe 1098.4 ms / 125.5 MiB / 957 tok; mcp-json 1126.2 ms / 126.1 MiB / 2022 tok; mcp-pipe 1107.2 ms / 125.5 MiB / 2018 tok |
| M03-4 | 10,000 changed mesh records, area 16 m², 4000 boundary edges, 2 open rings, 0 non-manifold edges, OBJ readback passed | cli-json 1107.8 ms / 125.0 MiB / 962 tok; cli-pipe 1115.9 ms / 125.1 MiB / 957 tok; mcp-json 1125.3 ms / 125.0 MiB / 2022 tok; mcp-pipe 1101.3 ms / 125.0 MiB / 2018 tok |
| M03-5 | 10,000 changed mesh records, area 17 m², 4000 boundary edges, 2 open rings, 0 non-manifold edges, OBJ readback passed | cli-json 1096.7 ms / 125.6 MiB / 962 tok; cli-pipe 1096.5 ms / 125.4 MiB / 957 tok; mcp-json 1109.2 ms / 125.5 MiB / 2022 tok; mcp-pipe 1098.7 ms / 125.5 MiB / 2018 tok |
| X02-1 | 4 views, mesh IoU 1.0, GS IoU 1.0, marker error 0 px, upload 121,582,896 bytes | cli-json 1229.7 ms / 289.2 MiB / 853 tok; cli-pipe 1009.6 ms / 289.2 MiB / 843 tok; mcp-json 1005.2 ms / 289.1 MiB / 1774 tok; mcp-pipe 1010.2 ms / 289.1 MiB / 1764 tok |
| X02-2 | 4 views, mesh IoU 1.0, GS IoU 1.0, marker error 0 px, upload 121,635,376 bytes | cli-json 1008.7 ms / 289.2 MiB / 853 tok; cli-pipe 1022.5 ms / 289.2 MiB / 843 tok; mcp-json 1007.9 ms / 289.1 MiB / 1774 tok; mcp-pipe 1050.5 ms / 289.1 MiB / 1764 tok |
| X02-3 | 4 views, mesh IoU 1.0, GS IoU 1.0, marker error 0 px, upload 121,582,896 bytes | cli-json 1046.2 ms / 289.2 MiB / 853 tok; cli-pipe 996.2 ms / 289.2 MiB / 843 tok; mcp-json 1008.2 ms / 289.1 MiB / 1774 tok; mcp-pipe 1013.6 ms / 289.1 MiB / 1764 tok |
| X02-4 | 4 views, mesh IoU 1.0, GS IoU 1.0, marker error 0 px, upload 121,635,376 bytes | cli-json 1034.9 ms / 289.2 MiB / 853 tok; cli-pipe 1015.6 ms / 289.2 MiB / 843 tok; mcp-json 994.5 ms / 289.1 MiB / 1774 tok; mcp-pipe 1012.1 ms / 289.1 MiB / 1764 tok |
| X02-5 | 4 views, mesh IoU 1.0, GS IoU 1.0, marker error 0 px, upload 121,582,896 bytes | cli-json 1020.2 ms / 289.2 MiB / 853 tok; cli-pipe 1015.8 ms / 289.2 MiB / 843 tok; mcp-json 1004.4 ms / 289.1 MiB / 1774 tok; mcp-pipe 1012.9 ms / 289.1 MiB / 1764 tok |

## Reproducibility and route accounting

- Positive coverage is 25 cases and 100 route sessions, with two repetitions each. `tool_calls` is 4 for G01 because preview, commit, and export are separate calls, 4 for M03 because export is followed by `mesh.health`, and 3 for the other families.
- MCP JSON sends JSON plan arrays. MCP Pipe sends the pipe string. Their raw UTF-8 counts differ in every baseline.
- G01-5 median end-to-end route times are recorded as measured. Values above 2.5 seconds are reported as deviations from the roadmap target.
- G02 export preserves the 14-column Gaussian payload and uses the manifest room transform. G03 writes only local tint fields through the domain tint preview. X02 upload bytes are the GPU subprocess frame upload fields, with mesh and Gaussian components reported separately.

## Successful delivery and rollback

- Successful delivery and rollback evidence is in `successful_delivery` and `failure_rollback` in the external replay JSON. The success export reports staged and independent readback passed with no `.energon-*` residue. The failure reports `scene=rolled_back`, `code=assert_failed`, `changed=0`, `rev=0`, empty objects, and no residue.

## Toolchain

- rustc 1.99.0 (b940084d7 2026-09-28)
- cargo 1.99.0 (5f94df478 2026-08-27)
- Python 3.11.2
- Node v25.8.1
- Offline tokenizer package gpt-tokenizer 3.4.0 at `/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer`, using `dist/o200k_base.js` and `dist/cl100k_base.js`.

## External evidence

- Replay JSON and raw payloads are in `/private/tmp/energon-m0-h2-r2-replay9/replay-results.json` before archival.
- Final replay archive is `/private/tmp/energon-m0-h2-20261228.tar.gz` after packaging.
