# M3-V1 客户端迁移与错误恢复

本手册适用于 `5e45e228`。用[空目录示例](07-usage.md)验证客户端，再接入实际资产。格式、度量质量和预算见[输入与指标](08-limits-and-metrics.md)。

## 版本与发现

| 里程碑 | 保留的约定 | 客户端应检查的变化 |
| --- | --- | --- |
| v1 冻结基线 / M0 | 四工具，JSON 步骤与管道共用计划，按 key 幂等，显式输出 | 按[协议](03-agent-protocol-v1.md)区分草案向量和可执行接口。提交后导出须先确认 `eval.output` 能力。 |
| M1 | 继续用 `eval` 编辑、`inspect` 查询 | 通过能力目录、主题与格式表核实修复、只读采样、GLB、OBJ 材质包、SPZ 与冷历史相关功能，接受附加的修复映射、历史和回读字段。格式以实现表为准。 |
| M2 | 仍由 `output` 固定版本 | 增加权重、局部变形、混合诊断和 U2。检查主题、参数与包发布证据，不把 Rust 代理 API 当作独立工具。 |
| M3-V1 | 完整 CLI 回执继续放在 MCP `result.structuredContent` | 紧凑工具表，按主题缓存，成功省略 `isError`，文本只给状态或错误摘要。 |

里程碑名称不是协议版本号。实测 `energon --version` 的包版本为 `1.0.1`，MCP `initialize` 返回 `protocolVersion="2025-11-25"`、`serverInfo.version="1.0.1"`，`inspect` 返回 `protocol={"major":1,"minor":1}`、`registry="1.4"` 和 `capabilities`。协议主版本不符时停止写入。次版本或能力变化时重新发现，忽略陌生的响应扩展，缺少任务必要能力时停止。请求字段仍封闭，不能任意添加参数。不要假定旧版持久会话能跨版本恢复。

```sh
energon inspect
energon inspect '{"topic":"errors"}'
energon-mcp <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"inspect","arguments":{"topic":"mesh.repair"}}}
EOF
```

工具清单（按线缆顺序）为 `inspect`、`eval`、`tx`、`output`。CLI `inspect` 空参数返回 `core`，其中 `tools` 与 MCP `tools/list` 的 `result.tools` 相同。`eval.p` 用 `oneOf` 区分字符串和数组，`tx` 必填 `key`、`action`、`head`。使用[实际工具表](03-agent-protocol-v1.md)，不要从示例推导完整 schema。

静态主题（不传 `id`）为 `ops`、`select`、`gs`、`metrics`、`deform`、`deform.ffd`、`deform.rbf`、`weight.field`、`mesh.arap`、`mesh.clip_box`、`mesh.fill_holes`、`mesh.orient`、`mesh.remesh`、`mesh.repair`、`mesh.simplify`、`mesh.split_nonmanifold`、`render`、`export`、`errors`。

动态主题为 `core`、`history`、`receipt`、`mesh.health`、`mesh.wall`、`mesh.distance`。即使省略 id 只取方法说明，也沿用服务端的动态分类。所有带 id 的查询都绕过静态缓存，例如 `{"topic":"mesh.repair","id":"fix"}` 取本次映射，`{"topic":"select","id":"s1"}` 取实际成员。按会话、协议版本、注册表、能力集和主题缓存静态说明，升级或重连时重取。详见[注册表](../crates/adapter/src/registry.rs)和[缓存实现](../crates/adapter/src/engine.rs)。

## 旧脚本迁移清单

1. 先处理 JSON-RPC 顶层 `error`。对 `tools/call` 只从 `result.structuredContent` 读取机器回执。`tools/list` 和 `initialize` 各自使用自己的结果结构。
2. 将缺失的 `result.isError` 视作 `false`，并检查 `ok`。不要再断言 `json.loads(content[0].text) == structuredContent`。成功文本为 `ok` 或 `ok:<scene>`，如 `ok:committed`。失败有 `isError:true` 和一段 `summary:true` 的短 JSON 文本，仅用于展示，详细证据保留在结构化载荷中。
3. 按操作和状态取可选字段。无修复时可能没有 `repairs`，初次纯载入可能没有 `tx`、`loaded` 或 `revisions`。允许缺省的空集合，不能把缺失的回读或质量证据补成成功。
4. 只在需要时发现并缓存上列静态主题。编辑、撤销、重做或恢复后刷新对象版本、历史头和选区引用。

```python
def read_call(reply):
    if "error" in reply:
        raise ValueError(reply["error"])
    result = reply["result"]
    body = result["structuredContent"]
    if result.get("isError", False) is not (body["ok"] is False):
        raise ValueError("inconsistent MCP status")
    if not body["ok"]:
        failure = body.get("output", body)
        print(body.get("scene"), failure.get("code"), failure.get("recovery"))
    return body
```

## 回执字段速查

| 字段 | 解释与使用 |
| --- | --- |
| `ok`、`scene` | 整体结果、场景状态。`committed` 已提交，`unchanged` 无编辑，`aborted` 未提交，`rolled_back` 已丢弃暂存变化。只读查询可能没有 scene。 |
| `changed`、`tx`、`rev`、`revisions` | 本次变化数（按操作计）、最新事务头、场景版本和已变对象的版本映射。撤销和重做都生成新头，版本继续前进。 |
| `session`、`objects`、`loaded` | 会话名，当前对象的 `id/kind/rev/count`（活动顶点或高斯计数），导入的新短名列表。`history.loaded` 则是是否已载入的布尔值。 |
| `topic`、`src`、`sel`、`members` | 主题、来源如 `m1@4`、选区短名和冻结成员。面与顶点行号从 0 开始。 |
| `repairs`、`measurements` | 分步修复统计和度量记录。`degenerate`、`duplicates`、`welds`、`rejected_welds`、`split_vertices` 分别计退化面移除、重复面移除、焊接、拒绝焊接和拆点。映射用编辑 key 下钻。 |
| `key`、`scene_rev`、`at`、`output` | 幂等键、场景版本、固定的对象版本、提交后子输出的完整回执。单独输出建议显式传场景版本以保留重试信息。 |
| `path`、`verify`、`file` | 目标路径、验证配置、单文件或 OBJ 包的发布状态 `published/failed`。U2 查包指针。 |
| `staged_readback`、`readback` | 暂存回读和发布后回读，各为 `passed/failed/not_requested`，两次都要核对。 |
| `package_version`、`package_revision`、`current`、`bytes_equal` | U2 版本、修订、当前相对包路径和字节一致性标志。另查 `mesh_revision`、`gaussians_revision`、`history_rev` 和计算调用累计次数 `dual_bind_calls`、`dual_follow_calls`。 |
| `render`、`backend`、`mode`、`views`、`cameras` | 出帧状态（成功为 `ready`）、实际后端、模式、视图及相机证据。混合图另查 `diagnostics`，`png_bytes` 是 PNG 字节数，`upload_bytes` 是上传量。 |
| `undo`、`redo`、`source`、`cold_pages`、`verified_pages` | 两侧历史可走步数。进入内核的 tx 给出 `hot/cold` 来源、尝试和验证通过的唯一冷页数。 |
| `disk`、`pending_pages`、`error`、`cleanup_error` | `limit/reserved/live/peak` 是字节上限、预留、存活、合计峰值。另看在途页、后台错误和清理错误，即使查询本身成功。 |
| `code`、`first_error_step`、`step`、`reason`、`detail`、`recovery` | 错误码、首错位置和步骤（从 1 起，含 on）、可选原因、细节及恢复建议。另查可能的 `row`、`face`、`hint`、`example`。 |

## 故障恢复

先区分 RPC 层和工具层。`-32700` 先修 JSON，`-32600` 检查请求对象，`-32601` 核对方法名，`-32602` 核对参数、工具名和会话名。这些顶层 RPC 错误没有工具回执。工具失败则是 `result.isError=true`、完整 `result.structuredContent` 和 `content[0].text` 的短 JSON 摘要，如[示例](07-usage.md)的第四行。

遇到超时或断线，先在原会话 `inspect` 传 `{"topic":"receipt","id":"fix"}`（替换为原 key）。命中返回原回执，未知返回 `receipt:null`。相同请求同 key 重放终态，失败也可能占键。无记录时仍须比对 `core`、`history` 和目标文件。只有确认要发起新的尝试后才换 key。

下表按可能的失败阶段给出恢复步骤。**预检**通常是 `aborted`，**批内**在写入前为 `aborted`，有暂存变化且已撤回则为 `rolled_back`，两者均不提交该批。**输出**可在预检时 `aborted` 或处理时 `unchanged`，场景不变，外部文件须另查。若 `eval.output` 失败而父回执为 `scene=committed`、`ok=false`，编辑已经生效。用子回执的 `at` 和 `scene_rev`、新 key 和合适的新路径单独重试 `output`，不要重做编辑。

冷页故障可能发生在批内、历史遍历或只读输出阶段，分别按上面的状态处理。若仅后台写入或清理失败，`history` 查询本身可成功，需另查 `error` 和 `cleanup_error`。

### inspect errors 公布的完整清单

| 代码 | 阶段与原因 | 下一步 |
| --- | --- | --- |
| `bad_args` | 预检或批内，字段、类型、单位写法、步数、资产内容不合法 | 对照工具表和 `detail`，检查 `op/args` 与输入，改正后换 key。 |
| `unsupported` / `non_atomic` | 格式、算子、证据或设备路径不支持，或计划含不可回滚操作。可在预检、批内或输出阶段拒绝 | 查主题与格式表。把发布移出编辑计划，使用独立 `output`，不可静默去掉断言。 |
| `unit_unknown` / `non_finite` | 预检或批内，缺少坐标单位或产生非有限值 | 从可信元数据恢复坐标系，检查尺度、半径、控制点和位移，再载入。 |
| `empty_selection` | 批内，目标成员为空 | 查 `select` 和选区 id，核实域和谓词，重新预览，禁止自动扩大。 |
| `stale_rev` / `stale_selection` / `stale_view` | 预检、批内或输出，版本、拓扑、选区或视图已失效 | 查 `core`，更新 `on` 或 `at` 与场景版本。重拍视图、重算选区，确认成员后重试。 |
| `ambiguous_mapping` | 批内，`rebind` 无法唯一映射 | 通过修复或拓扑报告核对源行和目标行，在当前对象重新选择。 |
| `session_expired` | 预检，会话超时 | 停止在旧会话写入。换会话名并从可信资产重建，勿复用旧句柄。 |
| `key_conflict` | 预检，同 key 绑定了另一个请求 | 按原 key 查询回执，核实目标，真正的新操作用新 key。 |
| `history_conflict` | 预检或历史遍历，头不匹配或不能沿该方向遍历 | 查 `history` 的 `tx` 和两侧步数，用当前头和新 key 重试。 |
| `assert_failed` | 批内，数值或成员契约不成立 | 查见证和实际度量，修改编辑方案，重新验证原约束。 |
| `indeterminate` / `undefined_metric` | 批内或体检，界不足或指标没有定义 | 查看 `quality`、`reason` 和采样覆盖。取得可靠界，或先修复开放、退化等问题后重测。 |
| `constraint_conflict` / `target_conflict` | 批内，控制与固定区冲突、重复目标或无法到达简化面数 | 分离控制行与锁定行。简化时以原 key 查 `mesh.simplify`，按 `reachable_faces` 重新选目标。 |
| `invalid_radius` / `missing_binding` / `invalid_surface` | 批内，半径无效、测地距离缺网格绑定或表面无效 | 选正有限半径，核对网格和活面。只有任务允许时才改用欧氏距离。 |
| `underconstrained` / `ill_conditioned` | 批内，分量缺锚点或求解病态 | 给各分量补约束，拉开控制点或调整半径。 |
| `fold` / `foldover` / `self_intersection` | 批内，翻面、梯度折叠或交对检查失败 | 读 `face` 或 `row`，缩小位移，重排控制点并复查网格。 |
| `precision_loss` / `not_converged` | 批内，写回精度不足或 ARAP 在迭代预算内未收敛 | 调整坐标量级或约束。比较 `residual_m` 与 `tolerance_m`，按 `mesh.arap` 说明调整迭代数。 |
| `resource_limit` / `cancelled` | 预检、批内或输出，超预算或收到取消 | 先查原 key 和当前头，确认未提交后降低规模或恢复预算。提交后取消不撤销已提交结果。 |
| `cold_quota` | 批内或历史，预留超过会话配额 | 查 `history.disk`，释放不再使用的快照。四工具没有清史命令，必要时保存可信资产后重建会话。 |
| `cold_io` / `cold_corrupt` | 冷页丢失、读写或校验失败。历史失败不发布已验证的前缀 | 检查空间与权限，只从可信副本恢复原块。无可信副本则停止重试。检查 `history` 后用新 key 重试。 |
| `already_exists` | 导出发布阶段，目标路径已存在且未开启覆盖 | 更换新路径，或在独立 `output(kind=export)` 传 `q.overwrite=true` 并换新 key 重试。 |
| `normal_mismatch` | 网格载入阶段，法线为零、非有限或与非退化面几何法向整体反转 | 重算法线使其与面绕序一致或去除法线列后，换新 key 重新载入。 |
| `io_failed` / `roundtrip_mismatch` | 载入、会话写入或输出失败，磁盘内容与清单不符 | 查权限、空间、目标是否存在、暂存及发布后校验。持久会话写入失败时先重开核对日志和磁盘。隔离异常文件，已提交的编辑只重试输出。 |

### 其他执行路径

下列来自[适配器](../crates/adapter/src/engine.rs)或[GPU 错误映射](../crates/gpu/src/lib.rs)，不在上述发现清单。GPU 内部错误不一定直接透出到四工具。

| 代码 | 阶段与处置 |
| --- | --- |
| `commit_gate_failed` | U2 绑定、跟随或提交检查失败。预检拒绝或输出场景不变，复核配准、绑定距离和 P5 覆盖，检查 `current` 后再发布。 |
| `render_failed` | 输出阶段设备、驱动、超时、同目录程序或回读失败。运行 `energon-gpu --gpu-check` 并确认临时目录可写，然后仅重试出图。 |
| `invalid_mesh` / `invalid_gaussian` | 输出阶段检查活面、法线、退化、活动高斯和坐标系。修复输入后重新固定版本。 |
| `invalid_camera` / `invalid_mode` / `invalid_heatmap` / `invalid_selection` | GPU 参数或数据无效。检查相机和模式、热图及选区对应关系。四工具先查 `render` 主题，错误参数也可能在预检返回 `bad_args`。 |
