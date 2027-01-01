# 输入、发布与指标

从[首次运行](07-usage.md)开始，失败后查[错误恢复表](09-migration.md)。以下为 `5e45e228` 的 CLI/MCP 范围。规划中的格式、内部 Rust API 和标杆评测指标不一定能直接作为操作名调用。

## 如何选 load 和 verify

在 `eval.p` 开头连续放置 `load`。用 `output` 的 `kind=export`、`at`、`q.path` 和 `q.verify` 发布。建议同时传 `scene_rev`。格式分派见[适配器](../crates/adapter/src/engine.rs)和[参数校验](../crates/adapter/src/request.rs)。使用小写扩展名。Mesh 除 `.obj`、`.glb` 外默认走 PLY，GS 除 `.spz` 和明确拒绝的 `.glb` 外尝试 PLY。扩展名回退不会增加编解码器。不支持 SOG、独立 `.gltf`、STL、FBX 或通用点云转换。

| 输入示例 | 导出 verify 与目标 | 可接受范围及拒绝边界 |
| --- | --- | --- |
| `load("a.ply","mesh")` | `mesh-v1`，新 `.ply`（或显式 `overwrite:true`） | [三角网格 PLY](../crates/domain/src/ply/mesh_io/input.rs) 支持 ASCII 1.0（记录行最多 4096 字节）和小端二进制，float/double 坐标与法线、uchar RGB，可读一套顶点 UV（u/v、s/t 或 texture_u/texture_v）。载入校验格式/字段、有限坐标与索引界、单位元数据以及法线有效性（零长度、非有限或与非退化面几何法向整体反转返回 `normal_mismatch`）。拒绝非三角面、坏索引和不可接受的精度损失。写出小端二进制，无法保留面角等属性会拒绝。 |
| `load("a.obj","mesh")` | `mesh-v1`，新 `.obj` | [静态 OBJ](../crates/domain/src/obj/read.rs) 支持三角面、相对索引、单套 UV、面角法线、组等。普通模式拒绝材质库引用。OBJ 源不能由裸 PLY 写入器保存。 |
| `load("a.obj","mesh","obj-bundle-v1")` | `obj-bundle-v1`，新目录 | 显式读取 OBJ、MTL 和纹理，要求保留导入时的资源表，拒绝绝对引用、路径穿越、符号链接、悬空材质和资源变更。输出 `model.obj`、`materials.mtl` 和 `textures/` 下的资源，见[材质包约定](../crates/adapter/README.md)。 |
| `load("a.glb","mesh")` | `mesh-v1`，新 `.glb` | [静态 GLB](../crates/domain/src/glb.rs) 限 glTF 2.0 内嵌 BIN、单网格实例、TRIANGLES、可选 NORMAL 和 TEXCOORD_0、基础色贴图。拒绝外链、动画、蒙皮、形变目标、压缩扩展及多实例。 |
| `load("a.ply","gs","world")` | `gs-v1`，新 `.ply` | [高斯 PLY](../crates/domain/src/gaussian_ply.rs) 小端二进制，完整 SH0–3 对应 0、9、24、45 个 rest 系数，另有 DC。拒绝残缺或混淆布局。仅已是规范米制坐标时声明 `world`。已有帧信息可用两参数载入。导出需要保留源 PLY 文档。 |
| `load("a.spz","gs")` | `gs-spz-v1`，新 `.spz` | [有损 SPZ v2](06-spz-codec-and-quantization-v1.md) 单 gzip 成员，SH0–3，最多 1 亿点且解压后 ≤ 1 GiB。可从有坐标系的高斯 PLY 导出。单独载入 SPZ 后没有 `gs-v1` 要求的源文档。 |
| 同会话一份 Mesh 和一份带源文档的高斯 PLY | `dual-asset-v1`，已有发布目录 | 独立 `output` 的 U2 路径。需通过代理绑定、P5 和两种 PLY 写回检查。不能指定两个独立目标或用作 `eval.output`。 |

## 写入前的检查

- 每批展开后 `1..=64` 步，包括 `on`。位置参数顺序固定，零参数操作写 `"args":[]`。省略 `strict` 或给 `true`。拒绝未知字段、重复键及非有限值。`load` 只能集中在批首。支持的命令与度量见[注册表](../crates/adapter/src/registry.rs)。
- 世界坐标右手系、+Y 向上、米制。裸长度数字按米处理，长度参数也可传 `"1mm"` 等字符串，常用单位有 `m`、`cm`、`mm`、`um`、`km`、`in`、`ft`。不要猜测源单位。高斯中心、对数尺度、opacity logit、SH 和旋转须有限，尺度还原后为正。高斯四元数按 wxyz，范数不可为零，q 与 −q 等价。GLB 节点旋转按 xyzw。
- 选区固定成员和来源版本。空目标不自动扩大。`gs.floaters` 的 `max_ratio` 范围为 [0,0.05]，探测实际 alpha 截止值为 0.005。删除前先查成员和比例。变形要求局部梯度 `det(F) > 0`，还要通过具体算法的体积、面朝向和交对检查。检查点通过无法证明连续空间处处安全。
- 严格批次在私有草稿上执行，失败丢弃未提交的变化。已经提交的编辑与后续导出分阶段判定。按原 key 查回执，确认状态后只重试失败阶段。

### 内存与临时盘

[列页](../crates/core/src/column.rs)每页 16 KiB（4096 个 32 位元素）。[历史](../crates/core/src/transaction.rs)按保留页计，`HISTORY_SPILL_TRIGGER` 为 144 MiB，达到即触发卸载，`HISTORY_SPILL_LIMIT` 为 192 MiB。该上限约束历史保留及相关预留，不能据此推算进程 RSS、活跃资产或 GPU 上限。[临时盘](../crates/core/src/quota.rs)每会话 `SPILL_QUOTA` 默认和上限为 2 GiB（2147483648 字节），按页向上取整，暂存和待清理占用也计入。检查 `inspect` 的 `history` 主题，正常 EOF 后检查退出码。不要直接删除正在使用的冷页。

### 发布与回读

使用可信、稳定、私有的本地 Unix 目录，避免组或其他用户可写、符号链接和并发替换。单文件默认要求目标不得已存在（否则返回 `already_exists` 并保留原文件），独立 `output(kind=export)` 可在 `q` 中传 `"overwrite":true` 原子替换已有常规文件（拒绝覆盖目录与符号链接；目录包与 `dual-asset-v1` 不支持 `overwrite:true`）。暂存后独立解码，再发布并重开。既要核对版本，也要核对 `ok`、`file` 及两次回读。已发布后发生故障可能留下目标，详见[单文件发布](../crates/domain/src/output.rs)。

[U2](../crates/domain/src/output/version_bundle.rs) 要求发布根与 `versions` **同卷**，跨设备会返回 `unsupported`。先创建私有目录 `bundle`，例如 `mkdir -m 700 bundle`。以下是场景 0 中已加载 `m1@1`、`g1@1` 时的 `output` 参数，需使用已配准且可以通过绑定检查的资产。

```json
{"key":"pair","kind":"export","at":{"m1":1,"g1":1},"scene_rev":0,"q":{"path":"bundle","verify":"dual-asset-v1","package_version":1,"package_revision":1,"max_distance_m":1.0}}
```

包版本与修订分别为正 u32、正 u64。最大绑定距离为非负有限米数，省略取 1.0。`versions/v1-1/` 包含 `mesh.ply`、`gaussians.ply`、`proxy-binding.v1.json` 和 `manifest.json`。暂存、同步和重开验证完成后原子切换 `current`。读者应按一次读取的指针打开同一版本。切换失败走恢复流程，先核实指针、旧包和清单再重试。U2 不覆盖旧版本，不能保证多个任意路径或跨卷同步切换。

## 读懂指标

`ok=true` 只说明查询完成。先看 `quality`、`reason` 和覆盖范围，再读数值。`measured` 有测量值，`sampled` 只有采样，`bounded` 给保守区间，`unchecked` 未检，`undefined` 无定义，`indeterminate` 证据不足。缺测不能填零。

| 查询或评测 | 解释 |
| --- | --- |
| `inspect` 参数 `{"topic":"mesh.health","id":"m1"}` | `faces` 和 `area_m2` 为面数和面积。`boundary_edges` 数开边，`boundary_loops.value` 数边界环，分叉时检查质量标签。无开边仍须检查非流形边和顶点、退化、重复面、自交与绕序。`inconsistent_winding_edges` 是邻面沿共享边的绕序冲突，不能证明整体朝外。`signed_volume_m3` 是有向积分，开放曲面不能由此推出实体体积。 |
| 同一体检的自交和偏差 | `self_intersections` 计共享拓扑之外的三角形接触对，`self_intersection_pairs` 给出零基物理面号。`deviation_max.bounds=[L,U]` 相对载入表面，轴向极值差给下界，可配对时取对应角点最大 L1 位移作上界，否则用跨包围盒 L1 界。示例删重复面后得到 [0,2] 米，不能说实际偏差是 2 米。阈值落在界内可能无法判定。 |
| `{"topic":"mesh.wall","id":"m1"}` | 沿有效闭合面重心内法线找首次出射，查看 `value.minimum`、命中、未命中与歧义。开放片不能当作零厚度。`mesh.health` 中的 `wall_min_m` 仍为 unchecked。 |
| `{"topic":"mesh.distance","id":"m1"}` | 默认与载入版比较，可加 `"q":{"reference":"m2"}`。双向重心到表面采样给 `max_m`、`rms_m`、`p95_m` 和见证。采样最大值不能替代 Hausdorff 全局上界。仅有采样时 `wall_min_m`、`hausdorff_max` 硬断言可报 `indeterminate`。详见[证据等级](03-agent-protocol-v1.md)。 |
| [X01 代理绑定](../benchmarks/m2/replay_m2_u3.py) | D 是初始网格包围盒对角线。`binding_p95_pct_D` 取导出后各高斯中心到最近三角面的距离，升序第 ⌈0.95 N⌉ 项除 D 再乘 100，门槛 ≤ 0.2。`fixed_drift` 取固定顶点和固定高斯最大位移占 D 的百分数中的较大值，X01 要求 0。 |
| [G04 PSNR](m1-l2-g04.md) | 同机位、同分辨率、线性 RGB，峰值 1。PSNR = 10 log₁₀(1/MSE) dB，越大越接近参考图，零误差时趋于无穷。分别比较原始、剪枝和 SPZ 回读结果，避免把量化损失归因于剪枝。 |
| [联动变形](m2-p4.md) | `F = E′ E⁻¹` 把源面局部标架映射到变形后的标架。中心随重心锚点和局部偏移变换，椭球协方差按 `F Σ Fᵀ` 传输，极分解旋转更新 SH1–3，DC 和不透明度保留。[P5](m2-p5.md) 检查固定域、正定性、朝向、新交对和回读等。仅更新位置的 `deform.rbf` 不能保证这种外观传输。 |

默认零图。需要诊断时显式调用 `output`，例如同一配准场景的参数如下。

```json
{"key":"view","kind":"render","at":{"m1":1,"g1":1},"scene_rev":0,"q":{"mode":"hybrid","views":["front","right","back","left"],"tile":384}}
```

单 Mesh 支持 `flat`、`wire`、`shaded`（优先使用顶点/角法线，无显式法线时自动派生平滑面加权法线并按网格包围盒自适应正交取景），单 GS 支持 `color`。单对象预设另有 `top`、`bottom`、`iso`，高斯使用这些额外视角时要求保留源 PLY 文档。混合 `flat`、`shaded` 要求上述固定四视图顺序。`hybrid` 从上述四个预设中请求 1–4 格，每格 384²。保留原始 PNG，重编码可能丢弃 `enDZ` 块。每像素首字节表示归属（0 背景、1 网格、2 首个正贡献高斯），随后为小端 f32 视距米数。仅累加严格在网格前的高斯，等深归网格。

[X02](m2-u3-acceptance-report.md) 由单层参考深度预测归属，在预测和实际前景并集上计算正确率（≥ 0.99），前景掩码 IoU 为交集除并集（≥ 0.98）。同机位重开要核对尺寸和元数据，`replay_error_px` 门槛 ≤ 1 px。当前 U3 脚本逐字节比较 RGBA，相同记 0，不同记 2，未拟合亚像素偏移。这些评测分数须独立计算，不是每次 `output` 的返回字段。

## M3-V1 的 token 预算

[复跑程序](../benchmarks/m3/replay_m3_v1.py) 用 Node 和离线 gpt-tokenizer 的 `o200k_base`、`cl100k_base` 对四条路径分别取样。下表两种编码本次结果相同。

| 口径 | 门槛 | 基线实测 |
| --- | --- | --- |
| 紧凑 `{"tools":[…]}` 和 MCP `tools/list` 完整响应（id 为 1） | 各 ≤ 1,200 | 1,514 字节 / 404 tokens，1,548 字节 / 418 tokens |
| 常规成功摘要，CLI 取字段子集与文件名，MCP 取状态文本，按紧凑 JSON 计 | 最大 ≤ 80 | 49 |
| 常规成功 `eval` 和 `output` 的整条响应，含 MCP 包装、文本和 `structuredContent` | P95 ≤ 100 | 95 |
| 155 字符长文件名压力项 | 单列 | 摘要最大 83，整线最大 129 |

P95 取排序后第 ⌈0.95 N⌉ 项。常规整线统计排除发现、回执查询、带相机的渲染和长路径压力项。脚本自动限制裸表、常规成功摘要和常规整线，完整 `tools/list` 可从 `line_metrics` 的 MCP 发现响应单独核对。实际客户端仍应计入重发、错误、完整路径和图片开销，不可截掉证据来满足预算。
