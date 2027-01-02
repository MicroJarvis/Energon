# Energon

Energon 通过 CLI 和 MCP 处理已有的 Mesh 与 3DGS 资产。只需 CPU 即可完成网格示例。需要无头渲染时再安装 GPU 程序。

1. [安装和首次运行](docs/07-usage.md) 从空目录创建一个带重复面的三角网格，走通四种调用方式，验证清理、错误恢复、撤销、重做、体检和导出。
2. [格式、配额与指标](docs/08-limits-and-metrics.md) 说明能读写哪些资产、怎样解读几何界与渲染结果，以及怎样安全发布。
3. [客户端迁移与错误恢复](docs/09-migration.md) 列出 M3-V1 的发现主题、回执字段、版本兼容表和重试方法。
4. [自动验收脚本](benchmarks/m3/verify_m3_w2_docs.py) 直接运行指南示例，核对协议和磁盘产物。用法见安装指南末尾。
5. [v1.1 Remesh Clean-Room Provenance 与许可证台账](docs/11-remesh-v1.1-provenance.md) 登记公开论文、clean-room 来源、许可证禁用清单、稀疏候选准入和 `Cargo.lock` 基准。

## D4 四入口 CLI 与 MCP

`energon` 的默认启动方式读取 JSONL，每行包含 `session`、`tool` 和可选的
`args` 对象。`energon inspect|eval|tx|output JSON` 提供单次命令调用，四个工具
共用 adapter 的 JSON/管道计划校验。`energon-mcp` 读取 JSON-RPC 2.0 stdio，支持
`initialize`、`tools/list` 和 `tools/call`。工具清单固定为四项，默认回执不含图像，
显式 `output` 可请求渲染或导出，`eval.output` 还可请求提交后导出。

下面仅演示发现工具。先按[安装指南](docs/07-usage.md)将两个程序加入 `PATH`。多步编辑请在同一进程内发送 JSONL。

```sh
printf '%s\n' \
  '{"tool":"inspect","args":{"topic":"core"}}' \
  | energon

printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"inspect","arguments":{"topic":"core"}}}' \
  | energon-mcp
```

端到端覆盖位于 `crates/cli/tests/protocol.rs` 和 `crates/mcp/tests/protocol.rs`，
包括双表达式等价、key 重放与冲突、失败零写入、会话隔离、四工具发现和默认零图。

`docs/` 目录存放 **Energon**（面向 Agent 的紧凑 3D 几何引擎，聚焦已有 Mesh 与 3DGS 资产的处理、编辑、变形与渲染）的立项评审文档与研发路线图。

> 以下 M0 记录保留各阶段的实现范围与复跑方法。当前安装步骤和格式支持以页首指南为准。

## 构建与自检（M0-A1）

安装 rustup 和系统链接器。仓库根目录的 `rust-toolchain.toml` 固定 Rust 1.99.0。首次联网执行 `cargo fetch --locked` 备齐工作区依赖后可离线构建。默认 `cargo build --locked` 只生成 CPU 端的 `energon` 和 `energon-mcp`。按以下步骤分别使用全新的构建目录复核三个目标。

```sh
set -eu
out=$(mktemp -d)
cargo build --locked --offline --release -p energon-cli --target-dir "$out/cli"
cargo build --locked --offline --release -p energon-mcp --target-dir "$out/mcp"
cargo build --locked --offline --release -p energon-gpu --target-dir "$out/gpu"

"$out/cli/release/energon" --self-check
"$out/mcp/release/energon-mcp" --self-check
"$out/gpu/release/energon-gpu" --self-check

cargo check --locked --offline --workspace --all-targets
cargo test --locked --offline --workspace
cargo tree --locked --offline --target all --no-dedupe -e normal,build,dev -p energon-cli -p energon-mcp
for bin in "$out/cli/release/energon" "$out/mcp/release/energon-mcp"; do
    case $(uname -s) in
        Darwin) otool -L "$bin" ;;
        Linux) ldd "$bin" ;;
    esac
done
```

CLI 和 MCP 通过 `energon-adapter → energon-domain → energon-core` 读取空场景，预期均为 `rev=0 mesh_vertices=0 gaussians=0`。`energon-gpu --self-check` 无需打开设备，按版本计算三顶点和一高斯中心的上传字节数，预期为 `rev=1 upload_bytes=48 device=uninitialized`。四入口与 MCP 协议由 D4 实现，GPU 设备初始化与出帧由 G1 验收。

图形依赖只由 `energon-gpu` 引入。CLI 和 MCP 的依赖树及动态链接清单均应无图形库。

## 无窗口 GPU 自检（M0-G1）

```sh
cargo run --locked --offline --release -p energon-gpu -- --gpu-check
cargo test --locked --offline --release -p energon-gpu -- --include-ignored
```

Apple 平台使用 Metal，其他原生目标使用 Vulkan。需要硬件适配器。第一条命令从场景版本 9 读取 Mesh 顶点和两个高斯中心，上传三轴坐标和活跃位共 44 字节，逐像素核对 64 × 64 RGBA8 离屏帧。左侧红点为顶点，右侧绿点为高斯中心，已删除的中心不绘制。坐标采用裁剪空间，仅检查上传、掩码、绘制与回读。三角面着色和高斯投影混合分别属于 G2、G3。

`Headless::render` 借用 `SceneSnapshot`，`render_root` 可直接读取 `SceneStore::snapshot()` 固定的事务版本。按物理行上传各列，上传预算包含活跃位，不含驱动和固定帧缓冲开销。版本不符、资源超限、设备失联、提交等待超时或读回失败时均无帧返回。第二条命令额外执行硬件测试，覆盖跨页、空场景、错误版本、预算不足和显式销毁设备后的失败路径。另有一项测试在真实提交和请求映射后，注入等待阶段的驱动异常，覆盖失联回调、资源不足回调及无回调三种情况。此测试没有强制中断物理驱动。工作区采用默认的 Rust 栈展开策略，等待异常后丢弃本帧并停用该设备实例，后续需重新打开设备。常规工作区测试跳过需硬件的用例。

### 事务与出帧联合回归

运行 `cargo test --locked --offline --release -p energon-gpu --test transaction_frame -- --ignored`。夹具含一个 Mesh 顶点和一个高斯中心，共同沿 X 移动 0.01 m。0.005 m 上限触发整批回滚，放宽至 0.02 m 后提交。测试检查版本 9 至 12 的画面、超时重放、撤销重做和旧快照读回。此项仅使用小型内核夹具，完整 M0.1 演示仍需大规模资产和 G2、G3 渲染管线。

## 离线依赖与着色器许可检查（M0-A2）

在仓库根目录使用 Python 3.9+ 标准库与上述 Rust 工具链。无需安装 Python 包。四个目标可分别执行，例如 `python3 tools/license_audit.py energon-gpu`。下列命令生成四份 JSON，逐字节比较两轮输出，并运行真实临时工作区的进程级测试。

```sh
set -eu
mkdir -p target/licenses
for scope in energon-cli energon-mcp energon-gpu workspace; do
    python3 tools/license_audit.py "$scope" > "target/licenses/$scope.json"
    python3 tools/license_audit.py "$scope" > "target/licenses/$scope.repeat.json"
    cmp "target/licenses/$scope.json" "target/licenses/$scope.repeat.json"
done
python3 tools/test_license_audit.py -v
```

成功退出 0。违规退出 1，标准输出仍有清单，`passed=false`，错误条目含 `error`。标准错误给出目标、包名与版本及来源或着色器路径。锁文件、缓存或配置有问题也会非零退出，此时可能没有完整清单。使用 `cargo metadata --locked --offline --format-version 1 --all-features`，须预先备好整个工作区的依赖缓存。按入口沿已解析的包 ID 遍历，`workspace` 从全部成员出发。覆盖所有平台和工作区特性并集，包括开发依赖，范围可能大于实际发布包。用 A1 的依赖树和链接检查复核实际产物。

- `packages` 记录来源、版本、特性、原生 `links`、根包、直接、传递及构建链角色。同一包可有多个角色。`edges` 记录父子包、类型和平台条件。
- [许可策略](tools/license-policy.json) 按派单顺序列出九项白名单。仅 A1 登记的六个本地私有成员在路径、包名和 `publish=false` 都匹配且无许可声明时标为内部源码。其他包即使被 Cargo 自动纳入工作区也须声明许可。仅有 `license-file` 时无法自动确认，拒绝放行。
- 包与着色器使用同一规则，`declared`、`selected`、`reason` 分别记录声明、选用项和依据。支持标识符、括号、`AND` 和 `OR`。`AND` 优先且各项均须合规，`OR` 在合规分支中按白名单顺序选择，统一发布声明。例如 `MIT OR Apache-2.0` 与反序都选 MIT。GPL、AGPL、LGPL、MPL-2.0、非商用及未知许可均不可选。没有合规分支、声明缺失或语法不支持（如 `WITH`）时阻断。
- `pollster 0.4.0` 和 `rustc-hash 1.1.0` 使用旧式声明 `Apache-2.0/MIT`。仅对这两个已复核的 crates.io 版本核对 `LICENSE-MIT` 文件摘要，再按原白名单检查 MIT。其他包及着色器仍拒绝斜杠表达式。
- `shaders` 按 [SHADERS 扩展名表](tools/license_audit.py) 发现实际文件，包括未跟踪文件和可达依赖源码中的 WGSL、GLSL、Metal、HLSL、SPIR-V 等。跳过 Git 元数据和根构建目录，按最近的包目录划分归属，包外文件由所有目标共同检查。先扫描取得路径和 SHA-256，核实来源与许可后在 [登记表](tools/shaders.json) 以报告中的 `path` 为键填写 `{"source":"来源及版本","license":"MIT","sha256":"实际文件的十六进制摘要"}`。未登记、失效登记、来源缺失、摘要变化都会阻断。内联、构建时生成的着色器、原生库和复制源码仍需人工核查，接入前应将着色器落成可扫描文件。

### 独立复核样例

`python3 tools/test_license_audit.py --case positive` 在 `target/` 下临时生成真实本地路径依赖、构建脚本、锁文件和 WGSL 文件，运行同一检查程序并原样返回退出码。可追加目标名，默认 `energon-gpu`。逐条替换 `positive` 复核下表，负例预期退出 1。

| 样例 | 预期结果 |
|---|---|
| `positive` | 退出 0，传递依赖 leaf 和着色器均选 MIT，builder 与 helper 分别为直接和传递构建依赖 |
| `unknown` / `and` | `vendor/leaf/Cargo.toml` 的未知许可或 `MIT AND MPL-2.0` |
| `forbidden` | `vendor/builder/Cargo.toml` 的 GPL-3.0-only 构建依赖 |
| `missing` | `vendor/direct/Cargo.toml` 的直接依赖缺失许可 |
| `unregistered` / `shader-forbidden` / `shader-missing` | `crates/gpu/shaders/probe.wgsl` 未登记、非商用或缺失许可 |

## 统一对象表与列存（M0-B1）

- `energon_domain::Scene` 是 `ObjectTable<Mesh, Gaussians>`。`insert` 返回句柄，`short_id` 取会话内的 `m1`、`g1` 等短名。`get`、`get_mut` 和 `remove` 都接受短名或句柄。删除后分别返回 `InvalidShortId` 和 `StaleHandle`。分叉快照共用短名分配器，进程内的代次严格递增，允许跳号，耗尽返回 `IdExhausted`。
- `energon_core::Column<f32>` 和 `Column<u32>` 每页 4096 项、64 字节对齐。`read` 和 `write` 先校验整个范围，末端允许空切片，扩展用 `extend_from_slice`。克隆共享页表，首写分离共享页表和触及的数据页。B2 可在同时借用的根之间按 `page_ids()` 去重，每个唯一数据页计 `PAGE_BYTES`，页表和分配器开销另计。
- `Mesh::new` 验证顶点、三角面和面角列。面 `f` 使用从 `3*f` 起的三个角点，删除顶点会同时标记关联面失活。`Gaussians::new` 校验各标量列行数和 SH0–3 对应的 0、9、24、45 个高阶列。两类对象均保留失活行，按域调用 `ActiveRows::iter` 只枚举有效行。
- G1 通过 `SceneSnapshot::read_at(rev)` 借用指定版本，版本错误返回 `None`。从对象的 `columns()` 取各列的 `chunks()` 获取只读有效长度切片，同时上传对应活跃位的 `words().chunks()`。原始切片保留失活行，尾页不含填充。示例见 [场景集成测试](crates/domain/tests/scene.rs)。场景提交和预算预留由 B2 负责，设备上传由 G1 负责。

## 单写批事务（M0-B2）

- 用 `energon_domain::SceneStore::new` 接管 B1 场景，指定入口场景版本、数据页总字节上限和各对象的显示名与版本。短名和句柄保持固定。用 `snapshot()` 固定不可变根，`state()` 读取当前状态，`history()` 依次保留每次提交前的完整状态。
- `begin(options, plan)` 预检 1–64 步并拒绝不可逆项。每个 `Step::On(handle, rev)` 固定一个对象，后续 `Action` 沿用该对象。每步调用一次 `step`，包含 `On`。闭包只能通过编辑器读写暂存场景，调用方须在闭包外处理文件发布等外部副作用。断言失败返回 `Err(Fault::AssertFailed)`，显式取消调用 `cancel()`。两者都封闭整批，后续提交返回首错。
- `commit()` 在写锁内按顺序复核所有 `On`，再检查可选的严格场景版本 `if_rev`。未指定时可保留未读对象的并发提交。只有净变化才换根并新增一条历史。提交后的场景版本标识这笔提交。撤销重做由 B3 负责。带 key 的场景请求通过下方 B4 接口执行。
- `usage()` 返回场景及历史的唯一数据页字节数和在途预留字节数。批次先预留 `reserve_bytes`，再按新增目标页补足，受 `budget_bytes` 与场景总上限共同约束。页表、覆盖索引、名称和分配器开销另计。PV4 的合成预留值用于协议判定，真实 Mesh X 列和高斯失活位各写一页需要 32 KiB。覆盖条目按偏移排序，超过一页字节数的 25% 时合并，提交后不保留覆盖链。
- 运行 `cargo test --locked --offline -p energon-domain --test transaction` 复核[双资产测试](crates/domain/tests/transaction.rs)，运行 `cargo test --locked --offline -p energon-core column::patch` 复核稀疏转整页。

## 会话幂等与超时恢复（M0-B4）

- D4 先验证会话与工具，再把 JSON 或管道编译为同一份 [`CanonicalPlan`](crates/core/src/idempotency.rs)。`tool` 是规范工具名。`parameters` 是完整非空的规范字节串，须明确类型和字段边界、统一对象键序、补齐默认值、保留操作和数组顺序，包含影响执行的注册表语义、操作参数、选区、单位和标志。禁止用摘要、原文或仅有操作名的序列代替。内核逐字节比较，并另行比较实际交给 B2 的 `steps`（含句柄、代次和版本）及全部 `options`（含场景版本、预留和预算）。D4 应使用请求固定的版本，勿用当前版本重建身份或在查重前拒绝旧版本。
- `store.begin_request(session_id, key, plan)` 先在此场景库按非空会话和 key 查重。只有 `Ok(batch)` 获准执行。每个声明步骤消费一次 `batch.step(...)` 并取得下一批次句柄，闭包只通过编辑器执行对应规范操作。最后 `batch.commit(changed)` 传入执行器按操作语义统计的净变更数。内核决定是否换根，并在写锁内记录提交版本、对象版本表和变更数。事务号沿用 A4 的 `t{场景版本}`。失败和无变化计零。无 key 的 B2 接口不参与去重。
- 会话内的撤销和重做使用 `store.tx_request(session_id, key, direction, head)`，其中 `head` 取自已确认回执的 `Commit.tx_id`。它与编辑共用 key，重试先返回原回执，新请求才检查事务头和原编辑的会话归属。历史操作的 `changed` 统计受影响的对象数。直接调用 `undo`、`redo` 和 `tx` 仅适用于内核单会话场景。
- `Err(status)` 无执行权。同参在途返回 `InFlight`（协议 `pending`），终态返回原回执。异参一律 `key_conflict`，第 1 步、`aborted`、零写入，不替换原记录。`receipt(session_id, key)` 对应 inspect 回执查询，未知键返回 `None`。`Unchanged` 保留原因，`Rejected` 保留本批首错、步骤、对象和处置。包括预检拒绝、取消在内的终态均不重新执行，修订或重做须用新 key。
- `interrupt(session_id, key, Interrupt::Cancel | Interrupt::Timeout)` 发出协作式信号。在途操作在步骤边界和换根前检查，执行者退出前仍为 pending。直接 `batch.cancel()`、丢弃批次或 panic 展开也会清理暂存、返还预算、记录拒绝。提交前超时按 `cancelled` 处理，无暂存为 `aborted`，已暂存为 `rolled_back`。提交后取消保留结果，超时标记 `TimedOutAfterCommit`。它与 `Committed` 通过 `scene()` 都报告 `committed`，`committed()` 返回同一笔回执，响应丢失先按 key 查询。
- 记录只在同一进程、同一 `SceneStore` 内有效，元数据不计入 B2 数据页预算。适配器停止会话接入后调用 `expire_session`，执行者或查询仍持有记录时返回 false，待其退出后再调用。成功后清除计划和回执，保留过期标记，旧会话请求返回 `session_expired`。会话 ID 禁止复用。覆盖场景事务与撤销重做，外部文件发布、进程崩溃恢复及工具解析另行处理。
- 运行 `cargo test --locked --offline -p energon-domain --test idempotency` 复核[真实事务集成测试](crates/domain/tests/idempotency.rs)，包括百万高斯边界、并发抢占、换根前中断、回执丢失及后续改版重试。

## 高斯 PLY 世界坐标闭盒裁剪（M0-F5）

用 `read_gaussian_ply_path` 和已确认的 `GaussianPlyImportOptions` 读入文件。调用 `doc.crop_world_box(min_m, max_m)`，两个参数均为世界坐标下的三轴米制数组。盒面、棱和角上的中心保留，中心在外的椭球即使与盒相交也会移除。函数返回本次移除的数量。已有删除保持有效，成员的原始行号可通过 `doc.gaussians.active().iter()` 读取。缺失单位、变换不一致、非法盒或非法活跃中心会使操作失败，保留原有数据。

导入时已完成轴向和单位转换。`Gaussians::origin_shift()` 返回编辑坐标的原点偏移。非恒等变换或偏移非零时，场景按页保留三列原始坐标，计入内存预算，每行增加 12 字节，快照共享这些页。选区查询和裁剪对未改动的轴直接使用源坐标变换后的世界值，对已改动的轴使用当前局部值和偏移。这样可以避免更换原点时的单精度舍入改变盒面归属。

用 `write_gaussian_ply_document_writer` 在新目标中按原始行序输出活跃成员，保留源变换与高斯属性。以下命令复查五份各含百万条记录的 G02 样本。

```sh
export ENERGON_M0_CORPUS_DIR="$(mktemp -d)"
for n in 1 2 3 4 5; do
    python3 -B benchmarks/m0/generate.py "$ENERGON_M0_CORPUS_DIR" --case "G02-$n" || exit 1
    python3 -B benchmarks/m0/verify.py "$ENERGON_M0_CORPUS_DIR" --case "G02-$n" || exit 1
done
cargo test --locked --offline --release -p energon-domain --test gaussian_ply_io world_box -- --include-ignored --nocapture
```

## 三角网格 PLY 读写（M0-C2）

- `energon_domain::read_mesh_ply_bytes` 和 `read_mesh_ply_reader` 接收字节切片或稳定的 `Read + Seek` 输入，另传已确认的 `&SourceTransform`。单位与轴向由调用方提供。仅已知右手 +Y、米制的源文件可直接使用 `SourceTransform::identity()`。
- 支持 PLY 1.0 小端二进制，头部最多 1 MiB。先声明 `vertex` 再声明 `face`。顶点包含 float32 XYZ，可选完整的 float32 法线和 uchar RGB，字段可重排。每面只含一个 `vertex_indices` 列表，长度为无符号整数 3，索引为 8、16 或 32 位整数。先检查计数、载荷总长和索引，再解码顶点。拒绝额外属性、缺组分、非有限值、零法线和截断文件。
- `Mesh::position` 给出相对原点的规范米制坐标，加上 `mesh.source_transform().origin_shift()` 即为世界位置。非恒等变换未设偏移时，取首顶点世界位置为原点。转换后精度超过包围盒对角线的百万分之一时拒绝导入。法线按逆转置变换并归一化，镜像变换同步翻转绕序。需要还原的源位置、法线与顶点属性一起按页计入场景预算。
- `write_mesh_ply_bytes` 和 `write_mesh_ply_writer` 默认恢复源坐标、属性顺序及索引类型，仅输出活跃行并重排索引。注释、换行和类型别名不保留。部分第三方读取器要求 XYZ 在前。非标准字段顺序会原样保留，交接前请核对目标读取器的支持范围。变换后的位移写回源 float32 时，若整个位移丢失，或世界空间误差超过导入时世界包围盒对角线的百万分之一，导出失败。UV、面角法线、材质和分组无法在此子集中保真，导出前拒绝。写入器出错时调用方须丢弃部分输出。
- 运行 `cargo test --locked --offline -p energon-domain --test mesh_ply_io` 检查变换、属性、事务、删除和错误路径。运行 `python3 -B tools/check_mesh_ply.py`（Python 3.11+）在临时目录生成五份 X02 网格，逐份对照冻结摘要并用 A3 读取器检查六面方向、颜色、面积及包围盒。单文件示例 `cargo run --offline --locked -p energon-domain --example mesh_ply_roundtrip -- input.ply output.ply` 仅适用于已知规范坐标的源文件，输出必须为新文件。

## 静态三角网格 OBJ 读写（M0-C3）

- `energon_domain::read_mesh_obj_bytes` 和 `read_mesh_obj_reader` 接收字节切片或 `Read` 输入及已确认的 `&SourceTransform`。仅已知右手 +Y、米制的文件可用恒等变换。未指定偏移的非恒等变换、精度不足或远离原点的恒等输入会用首顶点世界位置作 `origin_shift`。世界位置等于 `Mesh::position` 加此偏移。位置误差上限为导入时世界包围盒对角线的百万分之一。法线按逆转置归一化，反射时同步调整三个索引通道的绕序。
- 输入为 UTF-8，每个物理行最多 1 MiB，计入 LF 或 CRLF，满长且无换行的末尾声明导出时不补换行。支持三分量 `v`、双分量 `vt`、三分量 `vn` 和三角面。整份文件统一使用 `v`、`v/vt`、`v//vn` 或 `v/vt/vn` 面角格式。正索引从 1 开始，负索引相对当前行之前对应表的末端。缺失通道、额外分量、续行、非有限值、零法线、空网格和未知指令均明确拒绝。OBJ 无总行数，完整合法面后的截断无法单靠语法识别，需另核对上游摘要或计数。
- 导入时合并完整十进制指数、小数位数和尾零，去掉前导零及尾零后最多支持 38 位有效数字。按原文估计解析及写回的误差上界，与可编辑列的量化误差一并检查。用区间叉积核对源坐标、可编辑列和输出文本的退化状态。UV 误差上限为 10⁻⁶，位置按源变换的绝对系数折算到世界空间。无法保证精度或无法排除舍入造成的三角形塌缩时，按源行返回 `ObjProblem::Precision`。这是保守检查，可能拒绝实际误差达标的极大坐标或近退化输入。
- `Mesh::obj_names(face)` 返回该面所属的 `o`、`g`（可含多组）与 `s` 状态。按规范绕序用 `corner_uv(0, corner)` 和 `corner_normal(corner)` 取值，`obj_corner_indices(corner)` 返回原始 UV 与法线的零基索引。源数值表和面角索引均计入事务数据页预算。M0 不加载材质包，遇到 `mtllib` 或 `usemtl` 即返回 `MeshObjError::Input` 与 `ObjProblem::Material`，保留一基行号、指令和引用文本，不访问外部路径。
- `write_mesh_obj_bytes` 和 `write_mesh_obj_writer` 恢复源坐标和面角顺序，压紧活跃顶点与面，保留源 UV、法线表及重名分组声明。同源 UV 的等值编辑继续共享索引，正负零视为相等。异值编辑会拆分索引，异源等值不会合并。可写入直接创建的规范网格，拒绝无法保留的属性及跨格式导出。注释、空白和数字拼写不保留。两种接口均在内存中暂存完整输出，使用原始变换重新读入，按活跃顶点的世界包围盒重验精度。对导入的 OBJ，位置误差上限取导入时和压紧后两者中较严的一项。回读失败的 `Input` 行号指向暂存的 OBJ。验证失败时不调用目标的 `write` 或 `flush`，I/O 失败须丢弃部分输出。
- 运行 `cargo test --locked --offline -p energon-domain --test mesh_obj_io` 检查坐标、接缝、编辑和拒绝路径。运行 `python3 -B tools/check_mesh_obj.py`（Python 3.11+）临时生成全部五份 M03，核对冻结 SHA-256，独立逐行比较索引、组归属及数值，并用 A3 检查管壁、切口和 UV。单文件示例 `cargo run --locked --offline -p energon-domain --example mesh_obj_roundtrip -- input.obj output.obj` 仅适用于已知规范坐标，输出须为新文件。

## 单文件暂存与发布（M0-C5）

`energon_domain::output::publish(&store, At { object, rev }, format, directory, name)` 接收场景句柄、对象版本、显式格式、已授权目录及单个文件名。参见[三格式集成测试](crates/domain/tests/output.rs)。导出只读固定根，不推进版本或历史。回执中的 `at` 保留请求版本，场景结果为 `unchanged`、零编辑。

- `Format::MeshPly` 和 `MeshObj` 使用网格保留的源变换。`GaussianPly(&doc)` 使用 C4 原始导入文档的源变换与仿射缓存。每次导入创建一份不可变记录，文档和高斯列存共享其身份、源变换、属性清单、导入时世界包围盒对角线和仿射缓存。可先对 `doc.clone()` 裁剪，再将副本的高斯插入场景，发布时传入原始 `&doc`。导出只用固定根的当前活跃行和编辑值，不依赖历史。独立重读同一份输入产生新的导入身份，不能与旧场景混用。替换公开字段造成身份、坐标或属性清单不一致时拒绝发布。
- 适用于支持硬链接和目录同步的本地 Unix 文件系统。调用方应保证目录和祖先路径可信且稳定，避免其他进程替换目录或改写暂存内容。检查目录本身前先去掉尾随的 `/` 和 `/.`。拒绝符号链接目录、组或其他用户可写的目录及多级文件名。目录下独占创建 0700 子目录及 0600 文件，完整写入并 `sync_all`，关闭后从磁盘独立读取和解码。场景锁仅用于取根、最终复核对象版本和通过 `hard_link` 创建目标。已有文件、硬链接、符号链接和并发抢先创建的目标均不覆盖。文件系统不支持该操作时返回错误。
- 发布后重开目标并再次验证。两次分别核对文件身份、长度、完整编码字节和解码后的快照内容。网格检查压紧索引、位置、法线、RGB、UV 接缝和面组。高斯从文件头恢复变换，按 F5 的原始中心和已编辑分量分别验证世界坐标及原点偏移，核对 SH0/SH3、活跃点数、中心、尺度、等价旋转、透明度原始 logit 和全部系数。内存中保留编码清单及一次回读的字节和解码结果，未测大型资产峰值。
- 用 `receipt.code().is_none()` 判断全部成功。`error` 保留阶段和首错，区分过期、写入前失败、部分写入、同步失败、内容不符及重开失败。`staged_readback` 和 `readback` 独立。发布后出错仍保留 `Published` 及目标文件。只清理本次暂存文件和空子目录，清理和父目录同步失败分别记录在 `cleanup_error` 和 `directory_sync_error`，不宣称可靠落盘。先复核目标和版本，禁止重做场景编辑。当前不处理崩溃恢复或多文件联合发布。

### C5 复跑

从仓库根目录使用 Rust 1.99.0 和 Python 3.11+。下列 CPU 测试分别跑调试和优化配置。PV8 使用真实临时文件和场景，注入磁盘满与重开错误，在磁盘上截断暂存文件或改写已发布顶点色。会话、相机和选区使用 A4 夹具常量。两份日志各含五行实测 JSON，由冻结判定器逐例检查，预期每轮一正四负。无需生成大型样本。

```sh
set -eu
mkdir -p target
rustc --version
cargo fmt --all -- --check
cargo clippy -j1 --offline --locked -p energon-core -p energon-domain --all-targets -- -D warnings
python3 -B tools/license_audit.py workspace >target/c5-licenses.json
for profile in dev release; do
  nice -n 15 cargo test --locked --offline -j1 --profile "$profile" -p energon-domain --lib output:: -- --test-threads=1 --nocapture >"target/c5-$profile.log"
  grep '^test result:' "target/c5-$profile.log"
  nice -n 15 cargo test --locked --offline -j1 --profile "$profile" -p energon-domain --test output -- --test-threads=1
done
PYTHONPATH=benchmarks/m0/protocol python3 -B - <<'PY'
import json, judge
from pathlib import Path
plan = judge.frozen(judge.HERE / "plan.json")
cases = [case for case in plan["cases"] if case["id"].startswith("PV8.")]
for profile in ("dev", "release"):
    lines = Path(f"target/c5-{profile}.log").read_text().splitlines()
    rows = [json.loads(line) for line in lines if line.startswith('{"id":"PV8.')]
    assert len(cases) == len(rows) == 5
    for case, row in zip(cases, rows):
        print(profile, judge.check_case(plan, case, row, None, None))
PY
```

同版事务和编解码小样本回归可单独运行。

```sh
set -eu
for profile in dev release; do
  nice -n 15 cargo test --locked --offline -j1 --profile "$profile" -p energon-domain \
    --test transaction --test mesh_ply_io --test mesh_obj_io --test gaussian_ply_io \
    -- --test-threads=1 race_reports unrelated_commit no_writes_still \
    mirrored_nonuniform large_source_auto editing_a_shared reflected_non_uniform \
    roundtrip_non_identity export_rejects_corrupted shear_roundtrip affine_source_cache \
    shifted_preview closed_faces shifted_transaction invalid_or_unresolved sub_ulp_offsets sh3_payload
done
```

## 已锁定项目基线（2026-12-26）

- **产品定位**：借鉴 Sculta 的 Agent 协作范式（极少常驻工具、按需能力发现、管道/批量紧凑指令、语义与属性选区、内联数值契约、Delta-first 回执、严格事务回滚、默认零图），核心瞄准**已有 3D 模型（Mesh + 3DGS）**的处理、编辑、变形与渲染。
- **技术栈**：**Rust** 为主开发语言，核心内核纯 Rust（场景/选区/16 KiB 页级 CoW 事务所有权归 Rust，默认纯 Rust 发行），允许通过隔离的 C-ABI FFI 按需接入宽松许可 C++ 算法库；全链遵守 MIT / Apache-2.0 / BSD 宽松许可红线（禁 GPLv3）。
- **已审定关键约束**：
  - MVP 无头诊断渲染直接使用 **GPU**（`wgpu` / Metal）；
  - 内核统一 glTF 右手系 **`+Y up`、米制**（导入保留源变换、导出默认还原）；
  - 脏 Mesh 默认**保守局部修复保 UV**（仅显式指定时执行拓扑重建）；
  - P0 变形包含 Lattice / RBF / ARAP / Proxy 绑定，已绑定跨模态联动形变列入 v1.0 必验。

## 文档清单

| 文件 | 主题 | 主笔 | 状态 |
|---|---|---|---|
| [00-architecture-and-roadmap.md](./docs/00-architecture-and-roadmap.md) | 总技术架构与研发计划 v1.0（M0–M3 / 16 Story / 67 Task / 335 SP） | Elon | R1 评审稿 |
| [tasks.csv](./docs/tasks.csv) | 全量 67 项研发任务拆解明细（含 Milestone / Story / 主责 / 前置依赖 / SP） | Elon | R1 评审稿 |
| [01-oss-research.md](./docs/01-oss-research.md) | 面向 Agent 的紧凑几何引擎开源竞品调研与优缺点分析（14+1 候选） | Steve | R1 评审稿 |
| [02-prd-v1.md](./docs/02-prd-v1.md) | 产品需求文档 PRD v1.0（10 项标杆任务、验收标准、格式与 Token 预算） | Steve | R1 评审稿 |
| [03-agent-protocol-v1.md](./docs/03-agent-protocol-v1.md) | Agent 四入口交互协议与执行语义规范 v1.0（Schema / DSL / PV1–PV9） | Elon | R1 评审稿 |
| [04-geometry-and-3dgs-algorithms-v1.md](./docs/04-geometry-and-3dgs-algorithms-v1.md) | Mesh 与 3DGS 核心算法、统一选区、联动变形数学模型与许可审计 v1.0 | Kaiming | R1 评审稿 |
| [05-rust-core-architecture-v1.md](./docs/05-rust-core-architecture-v1.md) | Rust 紧凑内核系统架构、页级 CoW 事务与性能/内存预算 v1.0 | Jeff | R1 评审稿 |

> 任务来源说明：本项目以 GitHub Project #4（https://github.com/users/MicroJarvis/projects/4）作为唯一任务登记与状态更新来源。
