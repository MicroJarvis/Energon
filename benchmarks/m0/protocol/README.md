# M0-A4 协议向量 v1

对应 [Issue #4](https://github.com/MicroJarvis/Energon/issues/4)、[PV1–PV9](../../../docs/03-agent-protocol-v1.md) 和 [B2 / D1 / H1](../../../docs/00-architecture-and-roadmap.md)。在仓库根目录运行，CPython 3.11 标准库，无网络或图形依赖。

```sh
cd benchmarks/m0/protocol
python3 -B judge.py example.json
python3 -B -m unittest -v
```

**范围为契约自测。** 示例是冻结的合成观测。预期 57 例全部匹配（14 正例、43 预期拒绝），退出 0。错码、状态矛盾、缺证据、重复 ID、额外字段、非有限数、重复键等退出 1，stdout 为首个失败的 JSON 诊断。预期拒绝也须复核原始证据。参数用法错误由 argparse 返回 2。此处不证明观测来源或实机成功。H1 仍须另存同 SHA 的真实调用及故障轨迹、设备和工具链、PNG 与独立回读文件、宿主注入和锁定分词器日志，实测门槛单独验收。

## 交换约定

- [contract.schema.json](contract.schema.json) 是 JSON Schema 2020-12，根接受 plan、run 或 verdict。判定器直接实现更严格的冻结值、字段和跨记录约束。UTF-8，数组有序，布尔、整数与浮点分开，记录列表按唯一 id 匹配。协议版本或用例改动须重新审核计划摘要。
- [plan.json](plan.json) 每行一例。每例从独立的 `before` 与 `pre` 重置，按 `request` 调用。B2 读取 session、base_rev、对象 rev、相机与 view_rev、用户选区和历史头（history 末项）。夹具每次提交 base_rev 加一，t 加新序号，实际改变的对象各加一次 rev。会话内选择 s 固定来源、域、空间和有序成员。PV2 的 members 与 removed 为半开区间，其余为显式 ID，空删除记录 []。
- D1 使用 `tools` 与请求样例。PV1 的 json 与 dsl 在两次独立重置中运行，均为 eval 的 p。move_x、tint、rename、publish_file 是判定夹具操作，按例模拟沿 X 平移、调色、改名和不可逆发布。仅支持计划中出现的语法与参数。PV5 calls 按序运行。结果取末次回执，error 含 code 和从 1 起算的 step，含 on，空批记 1。前次成功不会因末次拒绝而撤销。
- [example.json](example.json) 示范生产者应提交的完整 run。每例交 `id/result/evidence`，required 列明证据键，after 为可见终态。判定器不载入样例答案。[rules.py](rules.py) 从请求、状态和 A3 推导回执与证据，分别核对计划 expected 和观测，禁止生产者自判。成功 verdict 含逐例 outcome、分组计数、摘要和实核文件数。失败 verdict 含 diagnostic。

| 组 | 正 / 反 | 关键判据 |
|---|---:|---|
| PV1 | 1 / 5 | 两端规范计划、首错、写步骤、顶点和版本。拒绝多余参数、错误单位、空批和 65 步，另查断言回滚。 |
| PV2 | 1 / 5 | G01-5 百万分母整数比较，50,000 同键重放只提交一次。50,001、空、过期版本、过期会话、同键异参逐项拒绝。 |
| PV3 | 2 / 8 | 重排一一映射、面顺序、用户切换选区和世界空间。拒绝按重合坐标猜测、拆分、成员丢失、合并、反向、旧句柄、相机或遮挡版本变化。 |
| PV4 | 1 / 5 | 对比改名、Mesh 位移、删高斯各步的完整小场景与终态，含属性、绑定、选区、历史。覆盖强制失败、不可逆、取消、并发和预算不足。 |
| PV5 | 3 / 2 | 撤销、同键重试、重做逐次核对内容及新头，拒绝第三方提交后的撤销和新键旧头。 |
| PV6 | 2 / 7 | 空间无交集、可靠界、跨阈值、超限、仅采样、未检查、开放体积。M0 薄壁与自交硬断言拒绝为 unsupported，算法金样留 M1。 |
| PV7 | 2 / 2 | 非共面双三角各取重心法线 RGB8 参考，flat 和 shaded 分开。四格按 A3 矩阵投影 X02-1 标记点（小数 9 位），核对复拍、视口和用户视图，设备丢失或错模式无帧。 |
| PV8 | 1 / 4 | 内嵌 A3 小三角 PLY 字节，显式 world。核对源、暂存、发布、重开各阶段十六进制内容和零编辑。磁盘满、截断、颜色丢失、重开失败分列。 |
| PV9 | 1 / 5 | 仅夹具使用 UTF-8 逐字节计数、图像固定 256。含完整工具表、包装、失败和重试。4 工具、1500、80、零图通过。5 或 7 工具、1501、单笔 81、默认出图为评测层错误，非引擎 RPC 错误。 |

### PV4 并发复核

`pre.concurrent` 为 null 表示无外部写入。PV4.race 在本批断言通过后、发布前，按 `{"object":"g1","member":0,"attribute":"opacity","value":0.3}` 在入口根上单独提交。member 是从零起算的入口成员索引。夹具支持 g1 的 [0,1] 透明度与 m1 的三维 mesh 顶点位置。实际改变才推进该对象 rev、base_rev 和历史，并使依赖该对象的旧选区失效。

按请求顺序复核每条 on 的入口版本，报告最早冲突的步骤。已有暂存时丢弃本批并返回 rolled_back，保留外部提交。未读对象的外部修改不引发冲突。运行 `python3 -B -S -m unittest -v -k race` 可直接复核步号、未改成员、替换目标、版本与伪造证据，无需更改冻结摘要。

## A3 锚点与拒绝复现

默认核验 manifest 原始字节（`ce8568671158a6c0d7109715a39074ddc91d32b4be4e0d14735eec86467d021c`）、全部 A4 参数、相机和 12 件入库负例。按 manifest 重建 42 项 [inputs.sha256](inputs.sha256) 并比对原文和摘要（`c50f3a124768c85121a99cbc162d522860b6bfaa3474f33c3bc24c761201dd67`）。每行小写摘要、两个空格、相对路径、LF。以下从本目录运行，全量另需约 2.3 GiB。

```sh
work=$(mktemp -d)
python3 ../generate.py "$work/a"
python3 ../verify.py "$work/a"
(cd "$work/a" && export LC_ALL=C && shasum -a 256 *.ply *.obj negative/* > "$work/a.sha256")
cmp inputs.sha256 "$work/a.sha256"
shasum -a 256 ../manifest.json "$work/a.sha256"
python3 -B judge.py example.json --inputs "$work/a" --inventory "$work/a.sha256"
```

全量模式逐件核对路径、长度和摘要并读取 G02、G03 探针。G03 每个常值段取首条，读取增益、截断区间和误差限，按 DC 还原线性红、按 logit 激活 α 再增益。默认模式用已知段探针。全量逐行验证仍执行 A3 verify.py。

以下均应退出 1。只改临时副本。每组缺反例、重复记录、篡改版本等见 `python3 -B -m unittest -v test_judge.Contract.test_every_group_cli`。

```sh
work=$(mktemp -d)
sed 's/"linear_red_gain": 1.1/"linear_red_gain": 1.2/' ../manifest.json > "$work/gain.json"
python3 -B judge.py example.json --manifest "$work/gain.json"
(cat ../manifest.json && echo) > "$work/changed.json"
python3 -B judge.py example.json --manifest "$work/changed.json"
tail -n +2 inputs.sha256 > "$work/short.sha256"
python3 -B judge.py example.json --inventory "$work/short.sha256"
python3 -c 'import json; r=json.load(open("example.json")); del r["records"][0]["evidence"]["dsl"]; print(json.dumps(r))' > "$work/missing.json"
python3 -B judge.py "$work/missing.json"
```
