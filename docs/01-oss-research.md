# Energon 面向 Agent 的紧凑几何引擎开源竞品调研与优缺点分析

Steve · 2026-12-26 · 产品调研与技术验证建议 · [配套 PRD](02-prd-v1.md)

**结论**　建议让网格与 3DGS 共用场景、选区、相机和操作历史，保留各自的原生几何数据。以每项合格任务的总成本决定内置哪些组件。调研覆盖 14 个开源项目与 1 个使用受限的研究项目，依据公开资料整理，未执行同机跑分。

## 1. 选型判断与第一项混合编辑试验

以一把带高斯外观和网格代理的椅子为例。固定椅脚，把靠背向后弯 10°，保留木纹与高光。让 Agent 在同一选区完成操作，导出两种资产后重新载入，检查椅脚、轮廓与接缝。这个任务可以同时暴露坐标错位、形变不同步和预览失真。

### 产品基线 · SculptForge

先对照无头批处理、回滚、混合显示与导出。再参考 SuperSplat 的选区预览和 LichtFeld 的工具发现。

### 计算候选 · PMP + 高斯属性编辑

用 PMP 处理曲面，先用 splat-transform 验证批处理。共享空间选择与变换，直接修改高斯属性。需要布尔或约束形变时再加载 Manifold、libigl。

### 预览与复核 · Spark + 独立回读

支持浏览器时先用 Spark 预览。无显示环境先做数值检查。GPU 节点用 Vulkan 样例对照混合遮挡，用 gsplat 复核高斯画面。

假设首版优先编辑已有资产、支持本地无头调用，并保留商用分发选择。训练、全功能桌面编辑器和特定 GPU 均作为可选能力。本报告依据公开文档、发行包与许可证，未执行同机跑分。

## 2. 开源候选与受限研究项目对照

“混合”表示两种资产可同场处理或显示。同步变形和持久导出仍需额外验证。许可证以原调研时的主仓库为准。项目入选调研只代表有参考价值，不能直接等同于获准集成。

| 序号 | 项目 | 适用任务 | 主要用途 | 许可 |
| --- | --- | --- | --- | --- |
| 1 | SculptForge | Agent 混合 网格 | 最接近的产品基线 | GPL-3.0-or-later ＋ 脚本例外 |
| 2 | SuperSplat | Agent 3DGS | 选区与反馈 | MIT |
| 3 | LichtFeld Studio | Agent 3DGS | 自动化对照 | GPL-3.0-or-later ＋ 特定 NVIDIA 库例外 |
| 4 | PMP | 网格 | 优先试用 | MIT |
| 5 | Manifold | 网格 | 按需接入 | Apache-2.0 |
| 6 | libigl | 网格 变形 | 约束形变 | 核心 MPL-2.0，另有 GPL 模块 |
| 7 | meshoptimizer | 网格 | 导出加速 | MIT |
| 8 | Open3D | 网格 变形 渲染 | 原型与验证 | MIT |
| 9 | splat-transform | 3DGS | 优先试用 | MIT |
| 10 | SPZ | 3DGS | 资产传输 | MIT |
| 11 | Spark + Three.js | 混合 3DGS 变形 渲染 | 交互预览首选候选 | MIT |
| 12 | vk_gaussian_splatting | 混合 渲染 3DGS | 高质量渲染基准 | Apache-2.0 |
| 13 | gsplat | 3DGS 渲染 | GPU 验证 | Apache-2.0 |
| 14 | tsplat | 3DGS 渲染 | CPU 预览参考 | MIT |
| 15 | GSDeformer | 3DGS 变形 | 研究参考 | 仅研究或评估用途，单列 |

### 2.1 SculptForge · 最接近的产品基线

**许可**　GPL-3.0-or-later ＋ 脚本例外

- **优势**　CLI、Python、MCP 共用命令。无窗口会话可批量执行最多 64 条命令，默认失败整批回滚。支持雕刻、重网格、GS 清理与双向转换，USD 可同时存两类对象。
- **局限**　CPU 截图只提供可见网格的简单着色。完整离屏渲染需要 OpenGL 环境。网格重新采样生成高斯会替换原始数据，无法据此认定支持原始高斯的任意局部形变。
- **对 Energon 的建议**　先用现有 CLI 建立对照。检验失败步骤、撤销粒度和二次导入。脚本例外限定在指定接口，复制核心代码要另审。

[项目仓库](https://github.com/islandmed/SculptForge) · [官方资料 1](https://sculptforge.app/guide/scripting.html) · [官方资料 2](https://sculptforge.app/guide/splats.html) · [官方资料 3](https://sculptforge.app/studios/brief.html)

### 2.2 SuperSplat · 选区与反馈

**许可**　MIT

- **优势**　浏览器 WebMCP 可读取图层、包围盒、直方图，按世界空间、屏幕矩形和属性筛选，先估算命中再删除、复制或变换。
- **局限**　依赖打开的编辑器和浏览器支持。屏幕选区随视角变化，viewToken 只标识视图，不能保护数据版本。
- **对 Energon 的建议**　把选区保留为引擎内的短引用，附命中数。提交时核对场景版本和相机版本。

[项目仓库](https://github.com/playcanvas/supersplat) · [官方资料 1](https://github.com/playcanvas/supersplat/blob/main/docs/webmcp.md)

### 2.3 LichtFeld Studio · 自动化对照

**许可**　GPL-3.0-or-later ＋ 特定 NVIDIA 库例外

- **优势**　原生 3DGS 应用集成编辑、训练、导出、Python 与 MCP。可按命名空间发现状态、选区和变换工具，跟踪长任务。
- **局限**　完整应用有 CUDA 与运行环境成本。训练支持无头运行，具体编辑工具还需逐项检查运行环境要求。
- **对 Energon 的建议**　借鉴状态查询和任务句柄。首轮只给 Agent 当前操作需要的参数，按需展开。

[项目仓库](https://github.com/MrNeRF/LichtFeld-Studio) · [官方资料 1](https://github.com/MrNeRF/LichtFeld-Studio/blob/master/docs/docs/development/mcp/index.md)

### 2.4 PMP · 优先试用

**许可**　MIT

- **优势**　C++ 曲面网格数据结构，支持简化、平滑、重网格、细分、补洞及可视化。可以独立编写处理工具。
- **局限**　拓扑编辑会改变元素对应关系。对非流形、破面与带 UV 接缝的输入要单独验收。
- **对 Energon 的建议**　优先验证曲面编辑。重网格后重建选择映射，无法可靠映射时返回选区失效。

[项目仓库](https://github.com/pmp-library/pmp-library)

### 2.5 Manifold · 按需接入

**许可**　Apache-2.0

- **优势**　C++ 实体并、交、差。核心无必需外部依赖，有 C 与 Python 绑定，输入条件和错误状态明确。
- **局限**　要求合规流形实体。开放扫描面不能直接按闭合实体处理。
- **对 Energon 的建议**　先检测边界与非流形边，返回失败原因。涉及补洞和实体化时明确征得用户意图。

[项目仓库](https://github.com/elalish/manifold) · [发行包](https://pypi.org/project/manifold3d/)

### 2.6 libigl · 约束形变

**许可**　核心 MPL-2.0，另有 GPL 模块

- **优势**　提供 ARAP、双调和变形和蒙皮。网格及固定点不变时，可复用 ARAP 预计算来更新目标位置。
- **局限**　依赖 Eigen 和数值求解。约束不足、翻面和大形变需要检测。必须逐模块核对依赖和分发条款。
- **对 Energon 的建议**　保留固定区、控制点与求解缓存。返回锚点偏差、目标残差、翻面数。

[项目仓库](https://github.com/libigl/libigl) · [官方资料 1](https://libigl.github.io/tutorial/)

### 2.7 meshoptimizer · 导出加速

**许可**　MIT

- **优势**　面向三角网格的简化、缓存优化、量化和编解码。gltfpack 适合构建交付资产。
- **局限**　重排或简化可能改变索引和边界。高吞吐解码数据无法预测网格编辑耗时。
- **对 Energon 的建议**　先用作预览代理或导出步骤，保留高精度源及映射。与 PMP 重叠的简化能力通过误差测试二选一。

[项目仓库](https://github.com/zeux/meshoptimizer)

### 2.8 Open3D · 原型与验证

**许可**　MIT

- **优势**　C++ 和 Python 可处理网格及点云，支持 ARAP。Linux 可用软件路径离屏输出，方便搭建质量对照。
- **局限**　软件渲染仍要正确配置图形驱动。通用安装包较大，普通点云渲染无法代表保留高斯方向、尺度和视角颜色的效果。
- **对 Energon 的建议**　用作独立对照，量测约束误差、点到表面距离与深度图。

[项目仓库](https://github.com/isl-org/Open3D) · [官方资料 1](https://www.open3d.org/docs/latest/tutorial/geometry/mesh_deformation.html) · [官方资料 2](https://www.open3d.org/docs/latest/tutorial/visualization/cpu_rendering.html) · [发行包](https://pypi.org/project/open3d/)

### 2.9 splat-transform · 优先试用

**许可**　MIT

- **优势**　Node.js CLI 与库可顺序执行筛选、统计、合并、坐标变换和格式转换，支持 PLY、SPZ、SOG 等。分块处理适合大文件。
- **局限**　部分操作涉及 GPU 或全局计算。反复启动 CLI 与反复读写大文件会放大延迟，需分别测量。
- **对 Energon 的建议**　先用于校验文件和批处理。对高频操作保持常驻会话，记录实际读取字节数。

[项目仓库](https://github.com/playcanvas/splat-transform) · [历史测试](https://github.com/playcanvas/splat-transform/issues/304)

### 2.10 SPZ · 资产传输

**许可**　MIT

- **优势**　C++ 读写库。作者给出的典型文件体积约为对应 PLY 的十分之一。v4 分属性使用 Zstd，兼容旧版读取。
- **局限**　存在量化，且坐标系约定需明示。压缩比例与 Agent 上下文节省比例相互独立。
- **对 Energon 的建议**　仅在缓存或交付边界编码。内部保留高精度工作集，回读对比位置、尺度、旋转和球谐颜色。

[项目仓库](https://github.com/nianticlabs/spz)

### 2.11 Spark + Three.js · 交互预览首选候选

**许可**　MIT

- **优势**　高斯与网格共享 Three.js 场景。支持 SDF 区域着色和位移、骨骼蒙皮、层次细节和不同视角。
- **局限**　需 WebGL 渲染环境。着色器里的修改可能只影响画面。需要验证透明排序、非均匀缩放及编辑后导出的数据。
- **对 Energon 的建议**　先做混合遮挡和局部变形预览。导出后用另一个渲染器复核，防止只在当前视窗有效。

[项目仓库](https://github.com/sparkjsdev/spark) · [官方资料 1](https://github.com/sparkjsdev/spark/blob/main/docs/docs/splat-editing.md) · [官方资料 2](https://github.com/sparkjsdev/spark/blob/main/docs/docs/splat-mesh.md) · [官方资料 3](https://github.com/sparkjsdev/spark/blob/main/docs/docs/new-features-2.0.md)

### 2.12 vk_gaussian_splatting · 高质量渲染基准

**许可**　Apache-2.0

- **优势**　NVIDIA Vulkan 示例支持 glTF 网格、多种高斯光栅化与光追路径，有无头模式和基准脚本。
- **局限**　依赖 GPU 特性和驱动，部分路径有额外硬件要求。重点在可视化与比较渲染方法。
- **对 Energon 的建议**　重点对照网格穿过半透明高斯时的遮挡、视角切换闪烁和显存峰值。

[项目仓库](https://github.com/nvpro-samples/vk_gaussian_splatting) · [发行记录](https://github.com/nvpro-samples/vk_gaussian_splatting/releases)

### 2.13 gsplat · GPU 验证

**许可**　Apache-2.0

- **优势**　PyTorch 与 CUDA 可微渲染，可输出 RGB、深度和透明度等数据，支持批量相机。
- **局限**　环境和首次编译成本随平台变化。缺少面向用户的选区及撤销语义。
- **对 Energon 的建议**　作为 GPU 参考后端，预先约定深度口径。需要训练、拟合或画质对照时启用。

[项目仓库](https://github.com/nerfstudio-project/gsplat) · [官方资料 1](https://github.com/nerfstudio-project/gsplat/blob/main/gsplat/rendering.py)

### 2.14 tsplat · CPU 预览参考

**许可**　MIT

- **优势**　Rust CPU 光栅化，不需要显示服务或 GPU，提供前向渲染基准程序。
- **局限**　终端展示为主，默认上限 20 万高斯。下采样可能隐藏离群点和边界问题。
- **对 Energon 的建议**　借鉴 CPU 降级路径。预览记录采样比例，质量验收使用全量数据。

[项目仓库](https://github.com/darshanmakwana412/tsplat)

### 2.15 GSDeformer · 研究参考

**许可**　仅研究或评估用途，单列

- **优势**　用低分辨率控制笼带动预训练高斯，不必为每次变形从头训练。少量控制点适合 Agent 表达。
- **局限**　公开复现依赖 NVIDIA 和 CUDA，控制笼构建另有流程。许可限制用途，未计入开源候选。
- **对 Energon 的建议**　把弯曲、拉伸和接缝泄漏作为对照场景。不得将该实现当作可自由商用的依赖。

[项目仓库](https://github.com/jhuangBU/gsdeformer-code) · [许可原文](https://github.com/jhuangBU/gsdeformer-code/blob/main/LICENSE)

### 2.16 依赖选择与许可边界

MIT 与 Apache-2.0 项目优先进入依赖评估，保留许可和适用声明。MPL、GPL、脚本例外、第三方依赖及模型资产按实际集成方式分别核查。研究限制项目只作为方法对照。

按后续 PRD 的核心依赖约束，优先筛选 MIT、Apache-2.0、BSD。SculptForge、LichtFeld Studio 等用于行为对照。libigl 的约束变形能力可作算法验证基线，受许可范围约束的模块不列入核心依赖。GSDeformer 仅作研究参考。

## 3. 部署、运行和交互成本

### 下载包体积（1.0 / 54.4 MB）

同为 macOS ARM64、CPython 3.12 的 wheel。[Manifold 4.0.0](https://pypi.org/project/manifold3d/) 于 12 月 9 日发布，[Open3D 0.20.0](https://pypi.org/project/open3d/) 于 9 月 16 日发布。两者功能范围不同，均未加解释器和依赖。

### 一次历史 CLI 测试（2.414 s）

[已关闭的性能报告](https://github.com/playcanvas/splat-transform/issues/304)记录了 3.3.0 版对 294,720 个零阶高斯执行 PLY → SOG 的中位数。Windows 11、i9-9900K、RTX 3060 Ti。只作回归案例。

### 预览前的额外步骤（1–3 s）

[Spark 2.0 文档](https://github.com/sparkjsdev/spark/blob/main/docs/docs/new-features-2.0.md)估计在后台为百万个高斯建立细节层次需 1–3 秒。首图、重复渲染和图像传回应分别计时。

### 3.1 Agent 交互成本估算

两种方案完成同一任务。示例按一次会话首次加载工具定义、批处理调用一次、逐步方案调用六次计算。下表各项均为可替换的假设值。

| 参数 | 逐步调用 | 批量调用 |
| --- | --- | --- |
| 调用次数 | 6 | 1 |
| 每次指令、参数和回执 | 160 tokens | 350 tokens |
| 工具定义 | 600 tokens | 300 tokens |
| 看图次数 | 3 | 1 |
| 每张图 | 250 tokens | 250 tokens |
| 文本及工具定义小计 | 1,560 tokens | 650 tokens |
| 图片小计 | 750 tokens | 250 tokens |
| 总量 | 2,310 tokens | 900 tokens |

`估算总量 = 工具定义 + 调用次数 × 单次文本开销 + 看图次数 × 单图成本`

本例减少 1,410 tokens，约 61.0%。将两侧看图次数设为零可以单独比较文本差额。估算不含重试、历史重传和缓存折扣，实际用量以目标模型账单为准。正式验收按 PRD 的全任务口径统计。

### 3.2 用引用代替重复传输几何数据

以下为接口提案与模拟回执。假设资产已对齐，选区和转轴已保存。

```json
{
  "rev": 7,
  "targets": [
    "mesh1",
    "gs1"
  ],
  "roi": "back",
  "pin": "feet",
  "op": "bend",
  "axis": "hinge",
  "deg": -10,
  "check": [
    "pin",
    "flip",
    "finite"
  ]
}
```

```json
{
  "rev": 8,
  "changed": {
    "vertices": 842,
    "splats": 6210
  },
  "pinMaxMm": 0.01,
  "flips": 0,
  "invalid": 0,
  "undo": "u8"
}
```

引擎保存几何、选区与执行日志。Agent 先取命中数和范围，批量提交后只读改动摘要。若约束失败，回滚并返回失败步骤、错误码和可调参数。需要判断外观时再取同相机局部图。

## 4. 试验设计与验收方法

- **网格任务** 10 万和 100 万三角面，分别做减面、固定边界拉伸和实体布尔。检查面数、表面偏差、开边、翻面、锚点误差。加入破面输入，验证失败可恢复。
- **高斯任务** 10 万和 100 万高斯，覆盖零阶和三阶球谐。先预览命中，再去漂浮点、局部旋转并导出。检查选区外改动、非法尺度、方向和多视角颜色。透明度阈值需明确是实际值还是存储值。
- **混合任务** 执行靠背弯曲。先校准单位、轴向和变形绑定。网格顶点与高斯中心使用同一位移场，高斯形状按局部变换近似更新，局部旋转同步处理视角颜色。检查边缘漏色、遮挡与接缝。导出重载后再验证。
- **交互任务** 同一模型、同一资产、相同质量要求，对照逐步 MCP、批量 JSON 和 CLI 脚本。故意提交一次过期选区，检查是否拒绝错误修改、是否可精确撤销。

> **建议记录** 每项至少 30 次，同机锁定版本。分列冷启动、热执行、首图、回读的 p50 / p95，峰值内存与显存、完整安装体积、工具定义和文本及图像 token、重试与成功率。总消耗除以合格任务数，失败尝试计入成本。无合格输出时标为未通过。

**首轮试验目标** 对已载入的场景，常规操作争取 1 次批量调用、默认 0 张图、成功回执不超过 120 个文本 token。视觉验收按需取一张 384 像素局部图，异常时升级到多视角全分辨率。以上是待验证目标。
