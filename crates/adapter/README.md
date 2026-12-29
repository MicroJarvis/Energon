# M0-D1 / D2 命令、管道与条件断言

`energon-adapter` 在 CPU 端生成并执行 [协议 §03](../../docs/03-agent-protocol-v1.md) 的计划。CLI JSONL 与 MCP JSON-RPC 共用一个 `Dispatcher`，由它装配 `SceneStore`、D3 冻结选区、B4 幂等批次和 B3 历史。整批成功才发布真实列存储变更，失败保留首错步号且不发布前缀。

首次 `load` 会通过 `read_mesh_ply_bytes`、`read_mesh_obj_bytes` 或 `read_gaussian_ply_path` 读取用户提供的合法文件，并以真实 `SceneStore::new` 建立会话。编辑使用 `SceneStore::begin_request`、`RequestBatch::step` 和 `RequestBatch::commit`，移动与透明度写入真实列，删除使用高斯活动掩码。`select` 使用 `SelectionIndex::at` 和 `SelectionIndex::preview` 生成 `FrozenSelection`，后续 `use` 与 `rebind` 重新验证 D3 绑定。

`output` 的 export 入口调用 `output::publish`，由 C5 完成暂存写入、暂存文件回读、原子发布、重开回读和目标保护。Mesh `output.render` 会把当前固定对象版本暂存为受信任的同版 PLY，通过当前 CLI/MCP 可执行文件目录中的 sibling `energon-gpu` 进程执行 Metal/Vulkan flat、shaded 或 wire 四视图，验证 PNG 暂存和最终回读后返回 `render:"ready"`、后端、模式、相机清单和 PNG 路径。找不到 sibling、子进程超时、异常退出、设备故障、模式错误或 PNG 回读失败均返回结构化 `render_failed` 或对应 I/O 错误，不回退到旧帧或空图。

`mesh.repair()` is the M1-R1 whole-mesh repair operation. It removes exact zero-area and repeated-index faces, removes duplicate triangles in first-source-row order, welds nearby vertex rows only when `WeldIndex::check_vertices` and `check_edges` permit the candidate, and splits disconnected vertex fans and overfull shared edges. UV, corner normals, OBJ corner references, material partitions, node tables and marked seams are copied with their source corner. A candidate that would create a degenerate face, increase edge non-manifoldness or leave a winding defect is rejected or rolls back the batch. The committed receipt includes a full physical-row map for every source face and vertex. Query it with `inspect({"topic":"mesh.repair","id":"<eval-key>"})`.

- `registry::COMMANDS` 每行是一种精确位置签名，`parameters.len()` 同时是这条签名的最小和最大参数数。按 `topic` 查能力，按 `lookup(name, arity)` 取签名，度量的目标、作用域和阈值类型另见 `METRICS`。表中包括专用于拒绝的不可逆操作及暂不支持的度量。注册表描述可识别的计划语法，不承诺已安装执行后端。
- `plan::preflight(p, &context)` 读取裸 JSON 数组。`plan::preflight_pipe(p, &context)` 读取裸管道。两者共用 `Builder`、位置参数解析、签名、类型转换和上下文检查。条件体平铺在 when 后，`Argument::Body(n)` 给出真分支长度。数组下标加一即错误步号。条件不嵌套、不换目标。即使条件可能为假也检查体内可逆性、引用和参数。
- B4 可用 `plan::parse(p)` 或 `plan::parse_pipe(p)` 获得与实时版本无关的计划，先比对会话、工具、key 与计划，再用 `Plan::check` 核对入口依赖。D4 可用 `request::preflight(tool, args, &context)` 校验独立工具的参数对象。eval 先完整校验外层信封，再按 p 的数组或字符串类型分派。strict 省略或为 true。tx 与 output 覆盖 A4 的封闭子集，render 支持单一模式和 384 像素，export 要求单对象与校验配置。inspect 支持主题、ID 和空查询。没有新增 CLI 或 MCP 路由。
- 版本与短 ID 序号是正 u64。A4 的数值距离按米解释。带单位的距离、坐标谓词和长度阈值由 `LengthUnit` 严格识别单位，按原始十进制数换算成米后一次舍入到 f64。输入和换算结果都拒绝非有限值与非零数下溢为零。比率以分子和十进制分母保存，消除尾零后最多 18 位小数，拒绝静默舍入。计数保留 u64。谓词支持单个 opacity 比较、面域的物理行号 row 比较或带单位的 x/y/z 比较。未注册的表达式和命令不能执行。JSON 递归值深度限 32。
- `Context` 由快照所有者提供，限当前会话。已有对象按 on 的入口版本固定，load 只建立新目标。切换目标、消费选区或写入会清除局部选区证明。对可能已修改的对象复用入口句柄须显式 rebind。分支后只有两条路径上都存在的选区才可继续使用。已知空选区的直接删除在预检拒绝，受条件保护时须在实际执行删除前复核。新载入资产的单位、成员映射、可见层和深度策略、度量证据、资源预留及发布前复核仍由后续阶段负责。

## 管道与暂存

```text
g1@7 | select("splat","opacity<0.05")
g1@7 | use("s1") | when("fraction",">",0,[{"op":"assert","args":["fraction","<=",0.05]},{"op":"delete","args":[]}])
m1@4 | mesh.simplify(50000) | assert("deviation_max","<=","0.2mm")
```

每行是一批。对象简写等价于 `on("g1",7)`。只用 `|` 连接步骤，允许 JSON 空白。参数必须是 JSON 值，分号、竖线和括号在双引号内都是普通字符。when 的末参是非空 JSON 操作数组。完整步骤闭合后才检查语义，按展开顺序从 1 计数，含 on、when 和所有子步骤，最多 64 步。

按协议 §03–04，数值容差由第三个参数给出，依度量类型检查，例如长度上界、损失率上界或精确计数。没有额外 epsilon 参数或默认放宽。比率用 u128 交叉相乘，分母为零报 `undefined_metric`。缺少度量能力或未检查报 `unsupported`，仅采样、证据类型错误、区间跨越判定边界报 `indeterminate`。区间必须整体满足或整体违反，等于和不等于也检查阈值是否位于区间内。

`Prepared::stage(draft)` 在调用方提供的隔离草稿上按序调用 `condition::Draft::apply` 和 `measure`。when 为假时返回的 `skipped` 列出跳过的子步骤号。assert 为假报 `assert_failed`。任何错误都会丢弃草稿并报告原始步号。实现者须保证草稿无外部副作用，按当前目标、选区和工作版本提供可靠度量，写入前复核成员和空集。成功只交回私有草稿，发布、版本推进、历史和回执由事务与入口层负责。

在仓库根目录用 Rust 1.99.0 复跑长度回归。对 `deviation_max <=`，`9mm`、`9.00E-3m` 和 `0.009m` 产生相同阈值。测量值等于阈值时允许写入。测量值为相邻的更大值 `0.009000000000000001` 时，示例测试中的 when 跳过第 3 步，assert 在第 2 步失败。

```sh
cargo test --locked --offline -p energon-adapter --test pipe
cargo test --locked --offline --release -p energon-adapter --test pipe
```

## 对照 A4

运行 `cargo test --locked --offline -p energon-adapter`。单元测试直接读 [冻结的 57 例](../../benchmarks/m0/protocol/plan.json)，剥离夹具包装并按 before/pre 构造输入。其中 37 例 eval 逐一比较两种表达的规范计划、有序读集、工具入口结果和首错，14 例直接在预检拒绝。PV1 用冻结 DSL 原文，其余 eval 从输入操作生成相应位置调用。PV1、PV2、PV6 共 21 例分别从两个入口预检，成功后独立暂存。夹具从 plan 和 A3 manifest 构造，example 仅用于核对预期结果。另测按实际透明度选择并守卫删除。Python 判定器检查合成观测，实机验收另计。

| 组 | Rust 适配层直接核对 | 未在此验证 |
|---|---|---|
| PV1 | 签名、单位、空批、65 步。真实 Mesh 副本的写步骤和最终顶点，断言失败丢弃副本 | 场景提交、事务版本和回执 |
| PV2 | 过期会话、旧版本、空删除、重试计划相等或不同。百万行内存高斯的冻结成员和完整存活掩码，50,000 允许、50,001 拒绝 | 全量 PLY 载入和 B4 同键重放、冲突回执 |
| PV3 | 旧句柄、相机和遮挡版本，显式 rebind 可进入计划 | D3 证明有序一一映射，拒绝丢失、拆分、合并与反向 |
| PV4 | 混合目标、不可逆、已知预算不足，修改入口元数据后复核首个冲突 | B2 暂存、取消、并发提交与回滚 |
| PV5 | 各次 tx 参数与历史头 ID 形状 | B3/B4 头归属、撤销重做、重放 |
| PV6 | tint 无交集。对夹具提供的界、采样、未检查、未定义证据实际求值，拒绝薄壁与自交硬断言 | 几何度量算法和调色后端 |
| PV7 | 版本、视角、模式及 tile，设备故障请求仍是有效输入 | 渲染器实测像素、设备丢失和实际模式 |
| PV8 | 导出参数、固定版本与 profile 匹配 | 磁盘故障、发布及回读证据 |
| PV9 | 四工具目录与额外工具拒绝 | 预算、图像及回执属评测层，由 A4 判定器和 H1 验收 |

## D4 实进程证据

`crates/cli/tests/protocol.rs` 启动真实 `energon` 子进程，写入合法 Mesh PLY 和带自描述 frame comments 的 Gaussian PLY。测试覆盖 JSON 数组与 Pipe 表达的相同批次、连续会话批次、同键重放与冲突、失败后的空场景、断言失败后的 `rolled_back`、D3 选区冻结和透明度写入、B3 undo/redo，以及 C5 的发布、暂存回读、重开回读和已有目标保护。

`crates/mcp/tests/protocol.rs` 启动真实 `energon-mcp` 子进程，核对恰好四个工具和紧凑工具 schema，并执行 JSON 与 Pipe 形式的真实加载和编辑。两种进程接口都经过同一个 `Dispatcher` 和同一套 `SceneStore`、`RequestBatch`、`SelectionIndex`、`output::publish` 调用链。render 的 GPU 计算在受信任的 sibling `energon-gpu` 进程中完成，CPU adapter 不链接 wgpu。

可复跑的进程测试命令如下。

```sh
CARGO_TARGET_DIR="$PWD/target-d4" cargo test --locked --offline -p energon-cli --test protocol
CARGO_TARGET_DIR="$PWD/target-d4" cargo test --locked --offline -p energon-mcp --test protocol
```

## D5 提交后导出与 G01 两轮交付

协议与注册表 1.1 在 `inspect({"topic":"core"})` 声明 `eval.output` 和 `gs.floaters`。按需查 `gs`、`export` 和 `errors`。MCP `tools/list` 的紧凑 result 为 1,480 ASCII 字节，仍只有 inspect、eval、tx、output。此数不含客户端包装，实际分词成本留给 H1。默认零图，嵌套 render 在编辑前拒绝。

CLI JSONL 与 MCP tools/call 逐行应答，保持同一进程与 session。下面是从空会话开始的两次 eval 的 arguments。第一行适用于 A3 G01-5，需先用 `python3 -B benchmarks/m0/generate.py OUT --case G01-5` 准备输入，在该可信目录中执行。生成输入不调用引擎。正式调用以第一轮返回的 src、sel 和 active 构造下一轮，例中为 g1@1、s1 和 1000000。

```jsonl
{"key":"preview","p":"load(\"G01-5.ply\",\"gs\",\"world\") | gs.floaters(940000,950000,0.05)"}
{"key":"edit","p":"g1@1 | use(\"s1\") | assert(\"fraction\",\"<=\",0.05) | delete() | assert(\"deleted_fraction\",\"<=\",0.05)","output":{"key":"file","kind":"export","q":{"path":"clean.ply","verify":"gs-v1"}}}
```

- 第 1 轮仅建立会话资产、预览和冻结，无编辑、版本推进或历史。普通 `load(path,"gs")` 从自描述 PLY 读取坐标系。只有调用方已确认 A3 world 等规范米制、+Y 向上、恒等变换时，才可传第三参 `"world"` 显式指定源坐标系。已有对象用 `g1@rev` 代替 load。
- `gs.floaters(start,end,max_ratio)` 只允许作为上述两步预览的末步。前两参为零基保护行号半开区间，必须在范围内且全部活跃。等端点表示无保护。候选由 F4 的 `preview_floating_cleanup_at` 按默认配置计算，实际 α 阈值 0.005。删除率上限为 [0,0.05] 精确十进制，分母为入口活跃数。回执给出选区、来源、候选数、分母、保护数和显示比例。有序成员保留在 D3，可另查 `inspect({"topic":"select","id":"s1"})`。
- 第 2 轮检查场景、对象和原选区绑定，精确比较比例，B4 批次只删除冻结的有序活跃行。任何成员已失活都会拒绝，禁止重新筛选。编辑提交后由 C5 暂存、同步、回读、无覆盖发布并重开核对。父回执含 tx、场景 rev、对象 revisions、changed 和子键及三项独立状态。按需查询不计入上述两轮，交付无需先查询。

可选 `output` 仅接受独立非空 key、kind=export 及 q 的 path 和 verify（mesh-v1、gs-v1 或 gs-spz-v1）。当前仅支持 D4 单对象。禁止在子请求提供 at 或 scene_rev。封闭结构、配置与键冲突在编辑前检查，文件系统操作只发生在 committed 后。失败、预览、净无变化都不执行子请求，也不占用子键。子请求的 scene_rev 和 at 来自同一笔提交。父键绑定规范计划和完整输出参数。会话内各工具共享键空间，重放先查原回执，异参或新父复用已执行的子键报 key_conflict。默认进程退出不保留键。跨进程恢复请用 `energon-mcp --session-dir DIR`，见[协议 §01](../../docs/03-agent-protocol-v1.md)。

若 clean.ply 已存在，父回执 ok=false、scene=committed，保留新版本与历史。output 内独立记录 code、first_error_step、recovery、键、固定版本和各阶段状态。`inspect({"topic":"receipt","id":"edit"})` 与 `inspect({"topic":"receipt","id":"file"})` 分别查询父、子。核实目标后只用新键调用一次独立 output，以下示例沿用子回执中的两个版本。旧版仅提供 at 的 output 仍可用。单独输出不改场景与事务头。过期版本拒绝导出。

```json
{"key":"retry","kind":"export","scene_rev":1,"at":{"g1":2},"q":{"path":"another.ply","verify":"gs-v1"}}
```

在仓库根目录复跑四路对照。共同测试使用 40 行 SH3，启动独立目录的真实子进程，先收预览再提交，交付后检查有序成员与逐行属性，核对已有文件、独立重试、失败回滚、陈旧版本、重放冲突和历史。设置目录后同一测试直接比较 CLI JSON、CLI Pipe、MCP JSON、MCP Pipe 的完整结构化回执与文件字节。省略该变量时各 crate 只运行自身两路。

```sh
cargo build --locked --offline --release -p energon-cli -p energon-mcp
ENERGON_D5_BIN_DIR="$PWD/target/release" cargo test --locked --offline --release -p energon-cli -p energon-mcp --test post_commit
```

## F1 · Mesh 快速体检

`inspect` 的 `core.capabilities` 列出 `mesh.health`。省略 id 可查询用法，指定 Mesh ID 时读取同一快照并返回 `src` 和 `scene_rev`。体检不改场景、历史、选区或源文件。CLI 与 MCP 共享入口，下面两行可交给同一 CLI 进程。D4 的 Mesh 加载使用恒等变换，示例输入须已在规范米制坐标系。

```jsonl
{"tool":"eval","args":{"key":"load","p":[{"op":"load","args":["M03-1.obj","mesh"]}]}}
{"tool":"inspect","args":{"topic":"mesh.health","id":"m1"}}
```

领域接口为 `energon_domain::mesh_diagnostics::diagnose(&mesh)`。统计只读活跃行。位置非有限时返回带分量和物理行号的 `ContractError::NonFiniteValue`。输入索引与属性长度仍由 C2/C3 和 Mesh 构造器验证。

- `faces` 和 `area_m2` 按输入逐面统计，保留重复面。面积用 f64 补偿求和。零面积或面积小于活跃顶点包围盒对角线平方的 10⁻¹² 倍视为退化。
- `degenerate_face_ids` 是零基物理面行号。按三个顶点 ID 的无序组合识别重复，`duplicate_face_pairs` 每项为 [首个活跃原面, 后续重复面]。删除留下的行号间隙保留。UV、法线和组不影响拓扑，不焊接同位置的不同顶点。
- 半边按无向端点排序。索引在面内重复时，该面只参与几何与缺陷统计。其余面保留实际邻接次数。单面边为边界，超过两个面共享的边为非流形边。非流形顶点包括这类边的端点和面扇不连通的顶点。边界各顶点度数均为 2 时按连通分量计环，出现分支时 `boundary_loops` 返回 `undefined`。
- `quality=measured` 带数值，`undefined` 带原因，`unchecked` 表示未检查。后两者均无 `value`。仅非空、闭合、绕序一致且无退化、重复或非流形缺陷时返回 `signed_volume_m3` 的有向积分，反转绕序会变号。自交计数无法单独证明实体有效性，即使有积分，实体 `volume_m3` 仍为 `unchecked`。开放曲面的两项体积均为 `undefined`。对开放输入断言 `volume_loss` 或以它作条件会报 `undefined_metric`，实体证据未检查时报 `unsupported`。

### R4 · 自交诊断

`self_intersections` 的 `quality=measured` 表示已在存储的 f32 坐标上判定全部活面，`value` 为唯一无序相交面偶的数量。`self_intersection_pairs` 按零基物理面号列出 `[小号, 大号]`，字典序排列。按闭三角形判定，排除交集仅为共享拓扑点或边的合法邻接。不同 ID 的同位置接触、穿透、共面重叠、重复面均计入。例如三个完全重复的面贡献三个相交对。

所有活面先做 F1 精确退化检查。存在退化面或没有活面时返回 `quality=indeterminate` 和 `reason=degenerate` 或 `empty`，不提供总数。`degenerate_face_ids` 定位问题面，面偶列表保留其余面间已确认的相交，空列表不能证明通过。非有限活顶点在领域层保留 `NonFiniteValue` 错误，体检报 `indeterminate`。冷页读取失败直接报 `cold_corrupt` 或 `cold_io`。体检成功的 `ok` 只表示查询完成。M0 PV6 的硬断言仍拒绝为 `unsupported`，薄壁与表面距离由 R5 独立提供。

BVH 在最长轴上按包围盒中心和行号做中位划分，仅按闭区间不相交剪枝。方向谓词先检查浮点误差界，无法确定符号时用整数精确累加行列式。共面线段使用非奇异投影和分离轴检查。包围盒大量重叠时，候选检查次数最坏按面数平方增长，结果存储与实际命中数成正比。

有向体积按存储的有限 f32 位置计算。通过拓扑与退化检查后，逐面展开行列式的六个带符号乘积，按二进制指数分组，用 i128 精确累加。最终除以 6，保留舍入所需的余数信息，按最近偶数舍入为 f64。近共面四面体和多个壳体相消时也保留低位。精度保证仅针对导入后实际存储的坐标。

在仓库根目录复跑。快速测试可单跑 `cargo test --locked --offline -p energon-domain --test mesh_diagnostics`。完整 debug 和 release 回归需要硬件 Metal 或 Vulkan、Python 3.11+ 和生成语料。五个 M03 管身各有 200,000 面、2,000 条边界边和 2 个环，五个 X02 网格各有 100,000 面、2,200 条边界边和 6 个环。测试还按各变体尺寸独立计算面积。

`tools/check_mesh_health.py` 用固定种子 19 向真实 CLI 提交二进制 PLY，独立遍历顶点链接图，以整数行列式和有理数计算体积参考值，另用有理数半空间裁剪穷举核对相交面偶。每种构建核对 512 组随机三角网格、128 个普通四面体、128 个重排和缩放的近共面四面体、128 个跨尺度四面体及 4 个极值与退化样例。

```sh
set -eu
mkdir -p target
export ENERGON_M0_CORPUS_DIR=$(mktemp -d "$PWD/target/f1.XXXXXX")
python3 -B benchmarks/m0/generate.py "$ENERGON_M0_CORPUS_DIR"
python3 -B benchmarks/m0/verify.py "$ENERGON_M0_CORPUS_DIR"
for scope in workspace energon-cli energon-mcp energon-gpu; do
  python3 -B tools/license_audit.py "$scope" > "target/f1-$scope.json"
  python3 -B tools/license_audit.py "$scope" > "target/f1-$scope.repeat.json"
  cmp "target/f1-$scope.json" "target/f1-$scope.repeat.json"
done
cargo fmt --check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo build --locked --offline -p energon-cli -p energon-mcp
python3 -B tools/check_mesh_health.py target/debug/energon
ENERGON_D5_BIN_DIR="$PWD/target/debug" cargo test --locked --offline --workspace --all-targets --no-fail-fast -- --include-ignored --test-threads=1
cargo test --locked --offline --workspace --doc
cargo build --locked --offline --release -p energon-cli -p energon-mcp
python3 -B tools/check_mesh_health.py target/release/energon
ENERGON_D5_BIN_DIR="$PWD/target/release" cargo test --locked --offline --workspace --all-targets --release --no-fail-fast -- --include-ignored --test-threads=1
cargo test --locked --offline --workspace --release --doc
```

## M0-F2 网格闭盒裁切

在同一 CLI JSONL 或 MCP 会话内，先用 `inspect` 查询 `mesh.clip_box`。操作接收两个世界坐标三元组，依次为各轴下界和上界，数值单位为米，也接受显式长度字符串。对已加载网格发起的管道可以写成 `m1@1 | mesh.clip_box([-1,-2,-2],[1,2,2])`。以下 CLI 示例直接加载 M03-1，执行裁切，再查询 F1 实测值及映射。

```jsonl
{"tool":"eval","args":{"key":"cut","p":[{"op":"load","args":["M03-1.obj","mesh"]},{"op":"mesh.clip_box","args":[[-1,-2,-2],[1,2,2]]},{"op":"assert","args":["faces","==",202000]}]}}
{"tool":"inspect","args":{"topic":"mesh.health","id":"m1"}}
{"tool":"inspect","args":{"topic":"mesh.clip_box","id":"cut"}}
```

- 作用于整张网格，拒绝带选区的调用。若选区只在条件分支中绑定，执行时按实际路径检查，空选区返回 `empty_selection`，其他选区返回 `bad_args`。上下界可相等。闭盒包含贴面和共面部分，跨界三角形逐平面求交并保持输入绕序，切口始终开放。只接触一点或一条边的跨界面、跨界零面积面不生成新面。盒内原面保持原样。无保留面时返回 `empty_selection`，完全包含时为 `unchanged`。两者均不新增历史。
- 以存储的 f32 局部坐标和 f64 世界原点为准，判交用整数重心坐标，先精确加权再转换，落在两个 f32 之间的切面向盒内舍入。不可表示的边界、非有限输入和无法归一化的插值法线会使批次失败。共享边只创建一个几何交点，各面独立插值多套 UV 和角法线，顶点法线归一化，RGB 按通道用整数比较精确加权值，取最近整数，恰好半点时向上取整，子面继承组和材质。保留 OBJ 角索引接缝和源坐标导出信息。
- 同一面上相邻交点量化重合时，在三角化前按精确重心权重的非零来源消歧。优先保留各点共有的原顶点或原边交点，几何 ID 按来源与位置复用，各面角仍分别插值。不同来源的独立表面不会按坐标焊接。若无法唯一确定来源，或正面积多边形量化后坍缩、扇形子面退化或翻向，返回 `bad_args` 并丢弃草稿。
- 合点前按原边的两个物理顶点 ID 记录精确裁后区间。若两侧均保留正长度区间，两端量化后须仍是两个不同且跨面一致的点。只有一侧保留的边界允许安全合点。提交前检查新增顶点和裁切或移除面所涉及的保留顶点，包括它们未改动的邻面。若共享内边坍缩、相邻面扇断开或边界分叉，整批返回 `bad_args`，不推进历史、不发布映射或文件。
- 成功回执中 `clips` 逐步列出步号、局部裁切和完全移除的原面数、新增和移除的顶点数以及结果面数和顶点数。一次裁切的 `changed` 是前四项计数之和。使用原 eval 键查询同会话的完整映射。各步相对于该步输入，物理 ID 均从 0 开始。`face_sources[结果面]` 给出原面，重复项表示拆分。`removed_faces`、`removed_vertices` 记录消失成员，保留顶点 ID 不变。`new_vertices` 给出新 ID、来源三角形的三个顶点和对应重心权重（f64 近似值）。拓扑改变后原选区失效。映射与回执一样可在撤销重做后按原键回读。
- 同批的 `move_x`、连续裁切和面数、顶点数断言读取私有工作版本。提交只推进一次版本，后续断言失败丢弃整个草稿。发布到新文件时按 C5 规则用 `mesh-v1` 校验源格式。测试使用上节的语料与四入口环境，单独运行可用 `cargo test --locked --offline -p energon-domain --test mesh_clip -- --include-ignored --test-threads=1`。

## M1-I1 面角、材质与节点

- `inspect` 的 `mesh.clip_box` 映射增加 `new_corners`。对含 UV 或角法线的输入，每个插值角记录结果角行号 `id` 和三个 `weights`。取 `f = face_sources[id / 3]`（整数除法），按原面角 `3*f + [0,1,2]` 顺序插值，法线再归一化。相同几何交点两侧可有不同来源面。已有角由保留的物理顶点和来源面确定。默认回执与工具表不变。
- Rust 调用方可在 `Editor::edit_mesh` 内使用 `Mesh::edited_corner` 同时写一套 UV 和角法线。位置与面 ID 保持不变。OBJ 的 `obj_corner_indices` 保留导入索引，导出按原索引和当前值分拆。未绑定材质表时，旧 `MeshColumns::face_materials` 仍是任意 u32 分区标签。绑定 `MaterialLibrary` 后，面 ID 列取材质表下标或 `NO_MATERIAL`，基础色引用指定纹理表下标和 UV 套号。资源标识仅供引用，不打开文件。
- `Mesh::weld_index` 借用当前快照。候选顶点调用 `check_vertices`，反向半边以各自起始角调用 `check_edges`。检查所有相邻活面、每套 UV、法线、颜色、OBJ 独立索引和 `mark_seam` 标记。任一冲突均拒绝。无来源索引且值相同的缝须显式标记。标记按有向半边保存并传给该边的裁切残段。距离、流形验证与实际焊接属于 R1。
- 每个 Mesh 实例以 `MeshNodes::mesh_node` 绑定节点森林中的一个节点。局部矩阵按父乘子合成，根坐标为规范米制。先用 `MeshNodes::source_transform` 解码，再用 `bind_nodes` 核对变换并保留层级。精度平移独立处理。OBJ 和本项目的网格 PLY 都没有节点字段，裸写入器遇到绑定节点、材质表或显式缝会在写前拒绝。调用方可用 `split_nodes` 分离几何和外部节点表，保存两者并按同一流程重读。只传几何文件不能恢复节点。OBJ 仍限单 UV、角法线和组，拒绝 MTL；PLY 仍限位置、顶点法线、RGB 和三角面。材质包使用下文的显式 I3 模式。

回归见 `crates/domain/tests/mesh_attributes.rs`、`crates/domain/tests/output.rs` 和 `crates/adapter/tests/process/mesh_clip.rs`。使用上节的双端构建与测试命令。

## G02 显式 soft clip

`gs.soft_clip` 通过同一 SceneStore 事务接入 CLI JSON、CLI pipe、MCP JSON 和 MCP pipe。它接收世界空间闭盒、`sigma` 和绝对容限，参数形式为 `min_xyz,max_xyz,sigma,tolerance`。输入必须先以 `load(path,"gs","world")` 解析，默认的 `crop_world_box` 中心成员语义保持不变。

```jsonl
{"tool":"eval","args":{"key":"clip","p":[{"op":"load","args":["room.ply","gs","world"]},{"op":"gs.soft_clip","args":[[-1,-1,-1],[1,1,1],3,0.000001]}]}}
```

预览在入口快照上验证有限中心、尺度、旋转和最终支持域。提交只写入发生变化的 log-scale 页面和 active mask 页面，外部中心被删除，跨界内部中心收缩，未触边行和所有非尺度属性保持不变。零变化返回 `unchanged`，不会增加场景版本、对象版本或历史头。失败会丢弃同批暂存，重复 key 仍按整请求指纹回放。

## M1-I3 可迁移 OBJ 材质包

CLI 与 MCP 共用 `obj-bundle-v1`，可用 `inspect` 的 `export` 主题发现。两参数 `load(path,"mesh")` 和单文件 `mesh-v1` 保留原有行为。需要读取外部资源时，给 `load` 加第三个参数。以下两次调用在同一新会话中完成导入和导出。

```jsonl
{"tool":"eval","args":{"key":"open","p":[{"op":"load","args":["src/panel.obj","mesh","obj-bundle-v1"]}]}}
{"tool":"output","args":{"key":"save","kind":"export","at":{"m1":1},"q":{"path":"panel","verify":"obj-bundle-v1"}}}
```

也可将 `p` 写为管道 `load("src/panel.obj","mesh","obj-bundle-v1")`。有实际提交的批次可以使用同一 `q` 配置 `eval.output`。移动整个 `panel` 目录后，在新会话加载新位置的 `panel/model.obj`。资源和数值约定如下。

- 延用三角形、单套面角 UV 和可选角法线。每行 `mtllib` 指定一份库，先声明库，再用 `usemtl` 为每个面选定其中的具名材质。材质名为单个非路径词。重复定义、悬空引用、缺失 UV 的纹理绑定、非法索引或非有限数值均拒绝。
- 支持 RGB 形式的 Ka、Kd、Ks、Ke、Tf，Ns、Ni、d、Tr、illum 等数值属性，map_Kd、map_Ks、map_d、bump 等贴图和常用选项（-s、-o、-t、-mm、-bm、-boost、-clamp、-blendu、-blendv）。不认识的记录和选项会报错。map_Kd 绑定基础色，其余属性与纹理由材质包保存。纹理按原始字节处理。
- OBJ 相对自身解析 MTL，MTL 相对自身解析纹理。引用由 ASCII 字母、数字、点、下划线和连字符组成，以 / 分隔。拒绝空段、点段、尾点、前导连字符、绝对路径和符号链接。相同源路径复用同一文件，不同路径的文件名忽略大小写后冲突则拒绝。输出为 `model.obj`、`materials.mtl` 和 `textures/<文件名>`。
- Rust 接口 `obj::read_obj_bundle` 返回网格与不可变的 `ObjBundle`。直接使用 I1 绑定的网格可用 `ObjBundle::from_materials` 指定纹理根目录。用 `output::Format::ObjBundle(&bundle)` 发布同一材质表的当前网格快照。加载时在场景外保留纹理字节，导出前重新核对源文件，丢失或变更即拒绝。
- 输入树和目标父目录须受信且稳定。目标为新目录，已有文件、空目录、非空目录和链接均拒绝。隐藏同级目录内逐文件同步、独立回读并比对，复核对象版本后一次重命名，随后再次回读。重命名成功后的回读或父目录同步错误沿用已发布回执。安全标准库未提供独占目录重命名，直接调用域接口时须串行化场景提交与目标名变更。适配器串行处理同一会话请求。

## M1-Q2 局部各向同性重网格

在已加载的 Mesh 上执行 `m1@1 | select("vertex","x<=1m") | mesh.remesh("8mm")`，也可以先预览再用 `use("s1")`。等价的 JSON 步骤为 `{"op":"mesh.remesh","args":["8mm"]}`。长度数值按米解释。仅选择三个顶点均命中的活跃三角形，禁止扩大空集。Domain 的 `mesh_remesh::remesh` 也接收互异的活跃物理面 ID，`remesh_selection` 校验冻结面或顶点选区与草稿的内容版本。裁切或其他变形后请先提交并重新选取。重网格更新拓扑票据，无法证明的重绑定会失败。

`changed` 累加成功分裂、收缩、翻边和顶点移动次数。成功批次可用 `inspect({"topic":"mesh.remesh","id":"<eval-key>"})` 读取每步的 `remeshes`。其中 `editable` 计两侧都选中且无特征的内边，包含因安全检查未动的边。`in_range` 计落在闭区间 [4L/5, 4L/3] 内的可编辑边，`blocked_features` 另外统计范围外的选区内特征边。`status` 分为无可编辑边 no_editable_edges、全部可编辑边合格 in_range、仍超界且无法继续 constrained 和仍超界且耗尽轮次 round_limit。允许提交安全的部分改善，不能据 committed 推断达标。同批支持 changed、faces 和 vertices 计数断言。替换网格后同批 deviation_max 返回 indeterminate。没有实际操作时 changed 为零，历史与修订不变。失败批次不发布报告。

- 每轮按长度降序分裂长边、升序收缩短边，长度相等按递增的无向顶点对排序。逐边复核当前邻接。先试双自由端中点，再试删除高价端（同价取小 ID）及反向。翻边按顶点对顺序严格降低自由内点相对度 6 的平方误差。按顶点 ID 依次做面积加权切向平滑，松弛系数 0.6，移动小于 0.0001 L 或局部不合格边数增加则跳过。静止或 12 轮结束。
- 开放边、选区交界不拆。两侧选中的锐边（二面角超过 35°）、组、材质、任一 UV 或法线缝、显式和修复锁，只允许可精确表示的共线分裂。所有特征端点固定。按原面分别插值面角和法线，保留 OBJ 独立索引，平面平滑用当前扇区重心坐标更新属性。OBJ 子面紧跟源面以维持声明顺序，物理面行号可能改变。失活行不参与计算。源表、节点、材质包、色彩和掩码随结果保留。
- 输入和输出必须可定向且绕序一致、流形、无退化、重复和 R4 自交。先验证输入，再逐次检查完整 link、受影响面朝向、最小角 5°、法线偏转至多 60° 和各套 UV 有向面积符号。平面操作要求精确共面、边界不变且维持正向覆盖。非共面端点收缩需投影扇单覆盖。非共面平滑与双自由端收缩还检查新扇投影绕数为一，逐面保证运动中投影有向面积为正，消失面先除去边长衰减因子再检查。扫掠四面体的四个面及其内部均与当前邻面、未选面做 R4 相交或包含检测。反向面法线点积小于 −0.5 时，以 BVH 包围盒距离下界保守限制单步位移不超过对侧距离的 35%。不能据此断言全局最小壁厚。
- 曲面上用面积加权单位法线去除平滑位移的法向分量。沿该法线回投切向候选，双自由端收缩则沿两侧面积向量和的单位方向回投中点。使用操作前冻结的输入三角形及属性，按特征和选区交界分区，沿法线在两侧各搜索 L/16。要求同区、无多层歧义且与原面单位法线点积至少 0.9，共边或共点同位置命中按保持绕序的最小顶点三元组选择。以命中面的重心权重插值面角和顶点属性。中点替换后的所有邻边均不得超过 4L/3，曲面回投平滑不得新增超长边。
- 含非共面可编辑邻面的输入还对每个替换三角形的重心及三条边中点向重心内移 10% 处沿新法线复核上述原面距离、朝向和分区。该检查限制相对初始面的累积采样偏差，不能证明连续曲面的全局 Hausdorff 距离。遇多层、陡折或不确定投影时可拒绝候选，受约束区域的合格率可能较低。
- 长度须有限且在当前活跃包围盒对角线的 [10⁻⁶, 2] 倍内。物理顶点及面各限 600,000 行（含失活行），每扇最多 128 个面，最多 8 套 UV。超出容量返回 resource_limit。非法几何或参数返回 bad_args，选区无完整活跃面返回 empty_selection。冷页错误沿原存储通道返回 cold_io 或 cold_corrupt。

## M1-R5　薄壁与双向表面距离

见[协议第 04 节](../../docs/03-agent-protocol-v1.md)的 mesh.wall、mesh.distance、断言和回执。R5 复用 R4 活面 BVH，额外空间 O(V + F)，通常 O(F log F)，大量重叠包围盒时遍历可退化至平方复杂度。薄壁沿整条正半射线收集候选，按精确射线参数排序，同距合并后区分穿越和切触。每条射线有 K 次接触时另计 O(K log K) 排序，复用接触缓冲区。单根法向射线便于直接核实局部厚度。算法草案的五射线锥中位数尚未实现。真实进程反例的尖端距参考平面 3 m，两向重心观测最大值只有 1 m，1.5 m 硬上限必须拒绝。`hausdorff_max` 只能报告证据不足，独立的 `deviation_max` 可用轴极值和对应角点位移证得 [3,3] m 并明确判假。闭合尖凹板的 14 条射线均命中，最薄样本 5/12 m，但面内可取厚度 19/96 m 的垂直线段，因此 1/4 m 的严格下限也必须拒绝。

`mesh.health.deviation_max` 与生产 guard 共用协议第 04 节的连续表面界，保留旧方法名，以 witness 区分重心坐标对应或跨包围盒上界。相同面序的对应检查为线性，重排核对最坏 O(F log F)，没有十万顶点的采样切换。`cargo test --locked --offline -p energon-domain --lib world_offsets` 验证不同原点、极值、次正规数和向外舍入。

按前文预建两个入口并设置 ENERGON_D5_BIN_DIR。执行 `cargo test --locked --offline --workspace mesh_samples -- --include-ignored --test-threads=1` 检查适配器和进程，再执行 `cargo test --locked --offline -p energon-domain --test mesh_samples` 检查几何。用 `python3 -B tools/check_mesh_samples.py "$ENERGON_D5_BIN_DIR/energon"` 跑 M01 规模的确定性合成 PLY，两个输入各 15 万顶点、30 万面，含三个开口、重复面和零面积面。脚本校验已知厚度、平移、样本数及覆盖，标准输出为可跨构建比较的结果，标准错误为单次进程内请求耗时。

## M1-Q1 保属性减面

`mesh.simplify(target)` 接收正 u32 整数，目标为整个对象的活动面数。例子中先选择物理面行号小于 40000 的区域，再尝试将整个对象减到 50000 面。

```jsonl
{"tool":"eval","args":{"key":"reduce","p":"m1@1 | select(\"face\",\"row<40000\") | mesh.simplify(50000) | assert(\"faces\",\"==\",50000)"}}
{"tool":"inspect","args":{"topic":"mesh.simplify","id":"reduce"}}
```

无选区时处理整个对象。同批 `select` 使用前序写入后的工作网格，成员和比例分母均取当时的活动行。减面核对数据及拓扑版本。顶点选区只包含三个顶点都入选的面。选区外所有面的顶点固定，空选区报错。仅折叠流形内部边，每步减少两面。锁定裸边、材质与组边界、各套 UV 和法线接缝、显式与修复标记两端。OBJ 的不同 vt/vn 编号即使值相等也视为接缝。每套 UV 独立锁定零面积面的三条边和朝向相反的分界边。

每轮按 Garland–Heckbert 几何代价排序，每个端点最多使用一次。输入坐标归一化正负零后按 Y、X、Z 排名，重合点再按邻接坐标和角点、顶点属性排序，仍无法区分时固定。平面累加、同代价边的决胜和合并方向均使用该稳定顺序，物理行号用于存储与来源映射。奇异时按当前端点的几何顺序在边上求解，平坦区域优先中点。按落点在边上的投影插值属性并归一化法线。UV 优先采用比边投影更近且位于相邻原三角形内的正投影，按该面的三个面角插值。每次重新检查链接、各套 UV 朝向和新面自交。保留面的几何法线须与本次减面入口、上一步及更新后的角和顶点法线保持正点积。退化输入的包围盒按障碍物处理。

减面前校验全部冷页，同时存在损坏和缺失时优先返回 `cold_corrupt`，仅缺失时返回 `cold_io`。已达目标或面数更少时 `changed` 为零。其余情况要求精确到达，奇偶不符或约束冲突返回 `target_conflict` 并撤销整批。回执及按 key 查询的 `simplifications` 含试算的 `reachable_faces`、输入锁边数 `locked_edges` 和各轮拒绝次数 `blocked`。可达面数只代表本次保守试算。锁定类别可重叠，uv 数组依套号排列。成功时 `changed` 计折叠次数，`maps` 按步骤给出删除面行号及合并顶点对 [来源, 最终行号]。其余存活行号、面角次序保持不变。GLB 和 OBJ 材质包均限单套 UV，内部可保留多套，导出不支持的属性会失败。

同岛纹素比较、采样证据、显式有序选区与重绑定见 [M1-Q3](../../docs/m1-q3.md)。
