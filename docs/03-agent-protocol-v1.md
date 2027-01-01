# Energon Agent 交互协议与执行语义规范 v1.0 草案

2026-12-26 · 设计评审稿 · 适用于已有 Mesh 和 3DGS 资产

[技术架构与里程碑](00-architecture-and-roadmap.md) · [全部任务](tasks.csv)

> 本文保留 v1 设计目标和验收向量。当前可执行范围见[使用指南](07-usage.md)、[格式与指标](08-limits-and-metrics.md)及[迁移手册](09-migration.md)。下方工具表按 M3-V1 实际返回值更新。

本文规定协议行为与验收向量，示例数据不代表实机测量。按项目审定结果，规范空间统一为右手系、+Y 向上、米制，导出时默认还原源空间。GPU 无头诊断从 M0 验收。协议的 80 tokens 目标指引擎常规成功摘要，客户端包装另计。

### 与里程碑计划的接口边界

- 下方四工具 Schema 对应可独立调用的基础接口。D5 的提交后导出由 `eval.output` 能力声明。现有封闭 Schema 不接受未声明参数。
- 空选区删除报 `empty_selection`，G03 这类显式允许空目标的调色操作返回 `unchanged`。两者都不得扩大选区。
- M0 对尚未提供的薄壁或自交度量应明确拒绝硬断言。M1 在 PV6 补充算法金样。M2 的联动交付以单一版本包发布，多个任意路径仍不承诺联合原子性。

## 00　先冻结三个不可破坏的约定

- **只修改已确认的对象和成员。** 选区独立、版本固定、禁止自动改选。不能证明成员身份时，拒绝写入。
- **一次批次只有一个场景提交点。** Mesh 与高斯共同成功或共同放弃。渲染、文件发布、回读验证各有结果。
- **每条成功声明都有对应证据。** 无变化、近似值、未检查、检查失败必须可区分。省 token 不能删掉这些事实。

### 删除率上限示例

预览 g1@7 的 100 万个有效成员，假定其他校验均通过。按第 03 节的步骤计数。

| 条件 | 结果 | 本批修改 |
| --- | --- | ---: |
| 命中 28,416 个 | 提交，剩余 971,584 个 | 28,416 |
| 命中 50,000 个 | 恰好 5%，允许提交 | 50,000 |
| 命中 50,001 个 | 第 3 步 assert_failed | 0 |
| 未命中 | 第 4 步 empty_selection | 0 |
| 预览后版本变化 | 第 1 步 stale_rev | 0 |

## 01　四个常驻工具与按需发现

| 工具 | 规范职责 | 示例参数 |
| --- | --- | --- |
| inspect | 只读场景、版本、主题说明和回执。空参数返回 core。 | `{"topic":"core"}` |
| eval | 载入已有资产、选择、编辑、断言。p 是管道字符串或操作数组。strict 缺省为 true，v1 拒绝 false。 | `{"key":"a1","p":"load(\"chair.ply\",\"gs\")"}` |
| tx | 按事务头执行 undo 或 redo。检查所属会话和当前头。 | `{"key":"a2","action":"undo","head":"t9"}` |
| output | 固定版本渲染或导出。不能改变场景。 | `{"key":"a3","kind":"render","at":{"g1":7},"q":{"views":["front"],"mode":"color"}}` |

### 发现路径

`energon inspect` 对应 `inspect({"topic":"core"})`。返回协议主次版本、能力目录、注册表版本、会话、场景版本、对象和工具表。按需加载[静态主题](09-migration.md)。按协议版本、能力集和注册表版本缓存，变化即失效。主版本不匹配拒绝执行。

外层 MCP 使用 tools/list 与 tools/call。工具名或封装错误走 RPC 错误，操作失败用 `isError:true` 与结构化回执。成功回执省略默认的 `isError:false`。`result.structuredContent` 是 CLI 回执的规范结构化载荷，成功和失败都完整保留原始回执字段，包括 `at`、`key`、`scene_rev` 及输出或错误证据。成功的 `content[0].text` 是 `ok` 或 `ok:<scene>` 纯文本，错误内容保留带 `summary:true` 的短 JSON 摘要，不能重复完整 JSON，错误摘要保留 code、首错步、状态、原因和恢复指导。客户端外层线缆按完整包装、结构化载荷和内容计量。客户端重复注入的内容计入任务总成本。嵌套 q、at 和每条 op 在执行前由注册表做封闭校验，未知字段、重复键、非有限数值、错误类型均拒绝。

### 完整 tools/list 的 result · 1,514 ASCII 字节

```json
{
  "tools": [
    {
      "name": "inspect",
      "inputSchema": {
        "type": "object",
        "properties": {
          "topic": {
            "type": "string"
          },
          "id": {
            "type": "string"
          },
          "q": {
            "type": "object"
          }
        },
        "additionalProperties": false
      }
    },
    {
      "name": "eval",
      "inputSchema": {
        "type": "object",
        "properties": {
          "key": {
            "type": "string",
            "minLength": 1
          },
          "p": {
            "oneOf": [
              {
                "type": "string"
              },
              {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "op": {
                      "$ref": "#/properties/key"
                    },
                    "args": {
                      "type": "array"
                    }
                  },
                  "required": [
                    "op",
                    "args"
                  ],
                  "additionalProperties": false
                },
                "minItems": 1,
                "maxItems": 64
              }
            ],
            "examples": [
              [
                {
                  "op": "load",
                  "args": [
                    "a",
                    "mesh"
                  ]
                }
              ],
              "load(\"a\",\"mesh\")"
            ]
          },
          "strict": {
            "const": true
          },
          "output": {
            "type": "object",
            "properties": {
              "key": {
                "$ref": "#/properties/key"
              },
              "kind": {
                "const": "export"
              },
              "q": {
                "type": "object",
                "properties": {
                  "path": {
                    "$ref": "#/properties/key"
                  },
                  "verify": {
                    "enum": [
                      "mesh-v1",
                      "gs-v1",
                      "gs-spz-v1",
                      "obj-bundle-v1"
                    ]
                  }
                },
                "required": [
                  "path",
                  "verify"
                ],
                "maxProperties": 2
              }
            },
            "required": [
              "key",
              "kind",
              "q"
            ],
            "maxProperties": 3
          }
        },
        "required": [
          "key",
          "p"
        ],
        "additionalProperties": false
      }
    },
    {
      "name": "tx",
      "inputSchema": {
        "type": "object",
        "properties": {
          "key": {
            "type": "string",
            "minLength": 1
          },
          "action": {
            "enum": [
              "undo",
              "redo"
            ]
          },
          "head": {
            "$ref": "#/properties/key"
          }
        },
        "required": [
          "key",
          "action",
          "head"
        ],
        "additionalProperties": false
      }
    },
    {
      "name": "output",
      "inputSchema": {
        "type": "object",
        "properties": {
          "key": {
            "type": "string",
            "minLength": 1
          },
          "kind": {
            "enum": [
              "render",
              "export"
            ]
          },
          "at": {
            "type": "object"
          },
          "q": {
            "type": "object"
          },
          "scene_rev": {
            "type": "integer",
            "minimum": 0
          }
        },
        "required": [
          "key",
          "kind",
          "at",
          "q"
        ],
        "additionalProperties": false
      }
    }
  ]
}
```

M3-V1 以紧凑序列化计，裸表和包含 JSON-RPC 包装的工具列表分别核对 1,200 tokens 上限。详见[计量口径](08-limits-and-metrics.md)。

eval 中的 `#/properties/key` 指向同一输入定义中的非空字符串约束，供步骤的 `op`、导出的 `key` 和 `path` 使用。`eval.output` 与其 `q` 的全部字段均必填，字段数上限分别为 3 和 2，因此不能添加其他字段。tx 必须恰有 key、action 和 head 三项，key 与 head 都是非空字符串。

### 从 CLI 到 MCP

CLI JSONL 中的 `args` 对应 MCP 的 `params.arguments`。在两种入口都传非空 `key` 和一个 `p`。以下两种 `p` 值取自 eval 的 `inputSchema.properties.p.examples`，均配上非空 `key`。运行前在工作目录放置名为 `a` 的网格样本（例如将有效的 PLY 网格复制为无扩展名的文件 `a`）。两次调用共用默认会话和 key，第二次只返回首次回执。

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"eval","arguments":{"key":"k","p":[{"op":"load","args":["a","mesh"]}]}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"eval","arguments":{"key":"k","p":"load(\"a\",\"mesh\")"}}}
```

数组每项严格包含非空字符串 `op` 和位置参数数组 `args`，零参数也写 `[]`。管道字符串与数组共用注册表、入口版本和规范计划。展开后每批 1–64 步。空数组、混合字符串与对象、字符串化的数组、另传 `steps`、未知字段或 `strict:false` 均返回 `bad_args`，批次无写入。协议错误查 `result.structuredContent` 的 `code` 与 `step`，修正后换新 key。

### 导入多个对象和跨进程恢复

默认 `energon-mcp` 的场景随进程退出释放。每个 `tools/call` 可在 `params` 传非空 `session`（也接受同值的 `sessionId`），缺省为 `mcp`。不同会话隔离场景、历史、选区和键。CLI JSONL 的顶层 `session` 缺省为 `u1`。同一批内的 load 必须集中在开头，可在后续批次继续追加。导入失败不会替换已存在的对象。内部已分配的编号可能跳号，勿猜测下一个 ID。

需要跨进程恢复时，给同版服务两次指定同一个专用、本地、可信目录。示例在含 `chair.ply` 和 `desk.obj` 的目录执行，两段 stdin 的 EOF 分别结束进程。第二个进程直接查询原对象，再追加桌子并分别出图。

```sh
dir=$(mktemp -d)
energon-mcp --session-dir "$dir" <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"eval","arguments":{"key":"a","p":[{"op":"load","args":["chair.ply","mesh"]}]}}}
EOF
energon-mcp --session-dir "$dir" <<'EOF'
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"inspect","arguments":{}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"eval","arguments":{"key":"b","p":"load(\"desk.obj\",\"mesh\")"}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"output","arguments":{"key":"v1","kind":"render","at":{"m1":1},"q":{"views":["front"],"mode":"flat"}}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"output","arguments":{"key":"v2","kind":"render","at":{"m2":1},"q":{"views":["iso"],"mode":"flat"}}}}
EOF
```

- 新对象初始版本为 1。持久模式每次成功导入都在 `loaded` 中按输入顺序给出短名，默认模式保留首批原回执。用 `inspect({})` 核对 `objects` 中的 `id`、`rev` 和 `kind`。首次纯载入建立版本 0 的初始场景。追加对象会推进场景版本。纯载入沿用 `scene:unchanged`、`changed:0` 表示没有编辑，导入不产生可撤销边。撤销旧编辑仍保留后载入的对象。含编辑的导入批次只有一个提交点。版本和选区过期检查照常执行。
- 同一目录仅允许一个服务进程。操作系统在退出时释放锁。服务先保存输入副本与回执，再同步并原子替换 `HEAD`，随后答复。重启校验记录并在私有输入上重建场景、历史和选区，复用原始键及终态回执。恢复不重新导出或渲染，临时 PNG 的寿命由原输出目录决定。需要新图时换输出 key。冷页和运行统计按进程重新建立。
- 目录须首次为空或尚未创建。数据以明文保存，需限制访问。校验用于检测意外损坏。日志随操作与输入增长，启动时间随历史增长。缺失、损坏、锁冲突或不兼容会使启动失败。写盘失败时服务停止，重开后先核实回执和外部文件，尤其是提交到应答之间意外中断的独立导出。临时会话测试参数 `ENERGON_H1_SESSION_TTL_MS` 与持久模式互斥。

## 02　对象、相机与独立选区

会话隔离，ID 在会话内唯一且不复用。`m1` 网格、`g1` 高斯、`s1` 不可变选区、`c1` 相机、`t1` 已提交事务。会话过期返回 `session_expired`。无隐式活动对象或共享选区。长度用显式单位，保留输入变换。单位未知只允许模型单位下的操作，物理阈值返回 `unit_unknown`。

`g1@7` 指定入口快照。所有被读写的已有对象都要固定 rev，提交前重新核对读集。每个实际改变的对象每批只增一次 rev。撤销、重做另发新版本。相机姿态、投影、裁剪或视口变化使 `view_rev` 递增。屏幕选择还需固定参与可见性计算的对象版本、显示层和深度策略。

### 预览即冻结成员

```text
g1@7 | select("splat","opacity<0.05")
→ {"ok":true,"scene":"unchanged","changed":0,"sel":"s1","src":"g1@7","n":28416,"active":1000000,"protected":0,"fraction":0.028416}
g1@7 | use("s1") | assert("fraction","<=",0.05) | delete()
```

只选不写时仅分配会话句柄，不改变模型、历史或用户选区。成员标识与顺序留在引擎，引用包含对象、版本、域、选择谓词、坐标系及可选视图依赖。失效或被回收的句柄必须显式报告。集合交并差要求同对象、同版本、同域。有序选区禁止隐式排序。

| 场景 | 处理规则 |
| --- | --- |
| 同版本重复使用 | use 精确消费原成员。空选区写入报 empty_selection，禁止扩大作用域。 |
| 仅属性更新、刚体或变形 | 旧句柄拒绝直接使用。显式 rebind 仅沿稳定 ID 或完整一对一映射签发新句柄，返回 retained、lost、added。原谓词不会自行重新执行。 |
| 网格重排与有序边环 | 检查所选元素、关联多边形、方向及邻接顺序。不能证明一一对应，返回 ambiguous_mapping。禁止最近点猜测。 |
| 删除、拆分、合并、重采样 | 若选中成员丢失、映射一对多或多对一，拒绝保留原选区。重新执行 select 产生新预览，调用方再次引用后才可写入。 |
| 相机或遮挡改变 | 依赖屏幕的选区返回 stale_view 或 stale_rev，必须重新预览。纯世界空间选区不受相机影响。 |
| 批内多次修改 | 内部工作版本每次修改后推进。旧局部选区再次使用时同样检查映射。跨类型联动使用两个独立选区和有版本的绑定关系。 |

## 03　JSON 与管道共用一套执行计划

工具外层相同。下方两份参数应解析为相同操作序列，任选一种提交。相同 key 与相同规范计划重试只返回第一次结果。

```json
{"key":"clean-7","p":"g1@7 | select(\"splat\",\"opacity<0.05\") | assert(\"fraction\",\"<=\",0.05) | delete() | assert(\"deleted_fraction\",\"<=\",0.05)"}
```

```json
{"key":"clean-7","p":[
  {"op":"on","args":["g1",7]},
  {"op":"select","args":["splat","opacity<0.05"]},
  {"op":"assert","args":["fraction","<=",0.05]},
  {"op":"delete","args":[]},
  {"op":"assert","args":["deleted_fraction","<=",0.05]}
]}
```

`对象@版本` 展开为 on（此简写中对象 ID 不加引号）。其余 `名称(参数…)` 逐项映射为 op 和位置参数 args，签名按注册表的操作名与参数个数匹配。参数只能是严格 JSON 值，因此显式调用 `on("m1",1)` 时对象 ID 必须加双引号（`on(m1,1)` 报 `bad_args`），步骤之间一律用 `|` 分隔（不使用 `;`），字符串内的竖线不分段。CLI 与 MCP 的 `eval.p` 接受完全一致的 JSON 步骤数组与管道字符串。可通过 `inspect({"topic":"ops"})` 查询全部命令、修复算子清单及管道语法。管道连接相同工作快照内的步骤。on 切换目标并清除当前选区，load 建立新目标，select 和 use 设置显式成员，delete 消费后清空。断言保持上下文不变。

每批 1–64 步，条件分支展开计入上限。`when(metric,cmp,value,[op…])` 只执行条件为真的局部操作，假值记 skipped，未知即失败。条件体不允许嵌套或切换对象。`assert` 为假必须中止。禁止宿主代码、循环、外部求值和动态命令名。没有命中时可用 when 明确跳过。

| 原语组 | 约定与示例 |
| --- | --- |
| 输入及选择 | load、on、select、use、rebind。四工具的 select 支持 vertex、face、splat，edge 执行返回 unsupported。重新选择用新的 select。 |
| 比较谓词 | 顶点和面可比较 x、y、z，长度阈值带单位。面可比较 row，高斯可比较归一化 opacity。每个谓词使用单个比较。 |
| 编辑及变形 | delete()、mesh.repair()、mesh.orient()、mesh.split_nonmanifold()、mesh.fill_holes()、mesh.simplify(target)、mesh.remesh(length)、gs.opacity(scope,value)、deform(scope,params) 等。选区和作用域依具体操作检查。 |
| 度量和回读 | measure、assert、when。回读通过独立 output 或已提交编辑的子输出请求。 |
| 可选受限解码 | 下方 GBNF 是客户端模板示例。当前 CLI 没有 spec 子命令，inspect 也不接受 q.format。 |

### 统一权重场（M2-N1）

`inspect({"topic":"weight.field"})` 列出参数。以下两种 eval 等价，使用同一对象版本、同一键只执行一次。只读步骤保留当前选区，控制点和锚点由参数显式指定。单独查询返回 `unchanged`，不改场景、历史或选区。可用 `inspect({"topic":"receipt","id":"handle"})` 重读回执。

```json
{"key":"handle","p":"m1@1|weight.field(\"geodesic\",\"40mm\",[0],[3],[0,1,3])"}
{"key":"handle","p":[{"op":"on","args":["m1",1]},{"op":"weight.field","args":["geodesic","40mm",[0],[3],[0,1,3]]}]}
```

`weight.field(mode,radius,controls,fixed,probes)` 接受正的有限米数或带单位长度。后三项为当前步骤工作副本上活跃的零基物理顶点或高斯行号数组，固定集和探针允许空数组。每步校验所有活跃行，按请求顺序最多返回 256 个探针。批内即使切换对象再返回，也读取该对象已写入的坐标、拓扑和活跃掩码。输入版本由 on 或 load 锁定，查询不会建立可跨批复用的场句柄。

成功回执的 `measurements[]` 含 `step` 和 `weight_field`。其中 `src` 与 `scene_rev` 为批入口对象和场景版本，`mode`、`radius_m` 描述请求，`validated=true` 表示完成全域计算。`control`、`transition`、`fixed` 分别统计权重为 1 的控制行、支撑内的过渡行、权重和梯度均为零的固定行。过渡行的权重若舍入为零但梯度仍非零，仍保留梯度并计入过渡行。`unreachable` 为固定区中图不可达行数。`samples[]` 含 `row`、`distance_m`、`distance_gradient`、`w` 和 `gradient`（每米）。不可达的距离与距离梯度为 null，权重和权重梯度精确为零。控制点的距离梯度按零向量约定返回。

- `euclidean` 支持 Mesh 与已知世界坐标的 3DGS。对每个控制点取请求半径与最近固定点距离的较小值为支撑半径。设 `K(t)=(1-t)^4(1+4t)`（t ≥ 1 时为零），t 为距离除以支撑半径。按几何序去重，累加 `S=Σ K/(1-K)`，取 `w=S/(1+S)`，在控制点直接返回 1。对完整表达式求导，重叠支撑内仍平滑。多源求值用原始坐标和裁剪半径的精确平方量比较距离、判断支撑并保留各方向的有符号贡献。距离单独报告最近控制点距离，等距时取坐标字典序首项。该模式只依据位置，窄隙、重合壳与接缝隔离请用测地模式。
- `geodesic` 在活跃三角形边图按米制边长做多源 Dijkstra。显式缝、修复缝、材质、UV、角法线及 OBJ 索引不连续边锁住两端，非流形边及多扇区顶点也锁住。固定锚点可到达但不继续传播控制距离。设 d 为控制距离，f 为从固定集出发的图距离。取 `w=K(d/radius) K(d/(d+f))`，无可达固定点时省略第二项。图距离是沿边近似。以固定路径前缀加末段欧氏长度作局部空间延拓，按乘积和商求解析梯度。控制和固定两次搜索都对存储的 f32 坐标精确求差及平方和，轴向边取精确差，其他边以 f64 平方根为初值，用展开平方残差校正两次。根号一般无法有限表示，所得边长为有限二进制近似。两路搜索均以同一非重叠浮点展开无损累加这些边长，按展开差的符号比较，正边严格增加距离，延伸同一条边保持前缀次序。仅在数值真等时依次取较少边数、前驱坐标字典序首项，沿前驱回溯严格降距至源点。输出顶点距离时才舍入到最近的 f64（中点取偶），图外空间查询将末段替换为 f64 欧氏长度再与展开前缀求和。梯度属于所选分支。两个核的导数相消时，从原始末段和展开前缀重建乘积导数，通分后再舍入。C² 衰减核两端权重导数均为零，离散路径切换处不承诺全局可微。
- Rust 的 `weight_field::WeightField` 借用输入，`at` 核验对象代际，`mesh` 与 `gaussians` 可读事务草稿。`sample` 读取行，`evaluate` 在当前资产扣除原点偏移的米制坐标求值，`center` 对齐高斯中心和场的原点。测地延拓必须由调用方提供当前代理顶点，禁止按空间邻近猜测连接。独立高斯没有边图，协议仅支持欧氏查询。三角面绑定和实际变形分别留给 P4 与后续求解器。

控制集空报 `empty_selection`，控制与固定重叠、欧氏锚点同坐标、控制落在锁定缝点报 `constraint_conflict` 并给出 `row`。非正或不可用半径报 `invalid_radius`，非法数字、行号或模式报 `bad_args`，非有限坐标报 `non_finite`，退化图面报 `invalid_surface`。其他错误包括 `resource_limit`、`unit_unknown`、`missing_binding`、`stale_rev`、`cold_io` 与 `cold_corrupt`。任一步失败丢弃整批草稿，不发布中间测量。

### 紧支集局部位移（M2-N3）

通过 `inspect({"topic":"deform.rbf"})` 发现位置编辑。JSON 与管道示例等价，在同一会话用同一 key 重放只执行一次。

```jsonl
{"key":"pull","p":"m1@1|deform.rbf(\"positions\",\"euclidean\",\"40mm\",[[0,\"10mm\",0,0]],[3],[0,1,3])"}
{"key":"pull","p":[{"op":"on","args":["m1",1]},{"op":"deform.rbf","args":["positions","euclidean","40mm",[[0,"10mm",0,0]],[3],[0,1,3]]}]}
```

`deform.rbf("positions",mode,radius,controls,fixed,probes)` 作用于当前工作对象的全部活跃行，拒绝叠加显式选区。每项控制为 `[row,dx,dy,dz]`，1–512 项，位移与半径用有限米数或带单位长度。半径及其倒数须为有限正数。行号为这一步草稿上的零基物理顶点或世界坐标高斯行，前序拓扑修改、位移与删除立即生效。`mode`、固定行约束及最多 256 个探针沿用 `weight.field`。独立高斯只支持 `euclidean`。必须明确选择 `positions`，只写顶点位置或高斯中心，保留法线、UV、尺度、姿态与 SH 等原列。此操作不保证变形后外观，也不执行代理绑定、椭球或方向颜色更新。

控制点中心取草稿局部米制坐标，规范化坐标和位移的 ±0 后按中心坐标字典序求解。精确同点同位移合并，同点不同位移报 `constraint_conflict` 并给出该坐标的最小控制行号。半径 R 的 Wendland C² 核为 `K(r)=(1-r)^4(1+4r)`，`r=‖x-c‖/R`，r ≥ 1 时值和梯度均为正零。支撑内梯度为 `-20(1-r)^3 ((x-c)/R)/R`。以 R 为格距预排邻域，按规范序累加，格坐标不安全时遍历全部控制。没有全局多项式尾项。对三个分量共用 Cholesky 分解，单位对角 Gram 矩阵的开方前主元 ≤ 10⁻¹⁰ 或最大插值残差大于最大目标位移范数的 10⁻⁹ 倍均报 `ill_conditioned`。拒绝非有限求解。拟合时只用位移校验插值残差，导数留到活跃行求值时检查。

成功时 `measurements[]` 按步骤给出 `step` 和 `deform_rbf`。后者含批入口 `src`、`scene_rev`，请求 `policy`、`mode`、`radius_m`，去重后的 `controls` 数、f64 求解的 `max_residual_m`、活跃数 `active`、实际改变 f32 位置的行数 `changed` 及按请求顺序的 `samples`。探针含 `row`、步前局部 `position_m`、`w`、权重梯度 `gradient`、原始 `u_m` 和 `j_u`、组合 `v_m` 和 `j_v`。矩阵按行返回，第 a 行第 b 列为位移分量 a 对坐标 b 的偏导。Rust 接口 `rbf::CompactRbf::fit`、`evaluate`、`evaluate_weighted` 分别完成拟合、原始求值与同坐标系下的组合。已有权重样本可用 `Evaluation::weighted`。组合公式为 `v=wu` 和 `J_v=wJ_u+u(∇w)ᵀ`，固定区两者严格为零。

对每个活跃位置检查 `det(I+J_v)>0`。按 `j_v` 各 binary64 分量的精确值判号，对角加一保留尾数，不设容差。原始或加权雅可比非有限、行列式非正时报 `foldover` 并返回 `row`。位移非有限、实际位移超出 f32 范围或位置写回溢出时报 `non_finite` 并返回 `row`。按活跃物理行顺序检查，探针次序不改变首错行。对移动所及三角形用写回前后坐标精确检查两法向点积为正，塌缩或转至垂直及以上报 `foldover` 并返回 `face`。这些检查不证明连续域无折叠或全局无自交。参数、权重及存储错误沿用前节与历史错误码。任何失败均丢弃全批写入和测量。净零写入不产生新历史，跨对象提交、撤销与重做沿用严格事务规则。

### Mesh 局部 ARAP（M2-N4）

注册表 1.4 增加 `mesh.arap`，可通过 `inspect({"topic":"mesh.arap"})` 发现。以下两种 eval 含义相同，重复使用同一 key 只提交一次。例中 0、1 固定，3 沿规范 X 平移 10 mm。

```json
{"key":"drag","p":"m1@1|mesh.arap(\"geodesic\",\"40mm\",[3],[0,1],[[\"10mm\",0,0]],128)"}
{"key":"drag","p":[{"op":"on","args":["m1",1]},{"op":"mesh.arap","args":["geodesic",0.04,[3],[0,1],[[0.01,0,0]],128]}]}
```

`mesh.arap(mode,radius,controls,fixed,displacements,iterations)` 作用于当前步骤的 Mesh 草稿。前四项沿用 N1，控制行不得重复。显式传全部行集，不能叠加活动选区。位移为一个共享三元组或与控制行逐一对应的三元组列表，长度按米数或带单位字符串读取。以本步起点加位移求目标，原点偏移相消。零位移经验证后原样返回。迭代上限为 0–512，仅当每个请求分量均为正零或负零时才视为零位移。任一合法 f64 分量非零（含次正规数）且预算为零时报 `not_converged`，与目标相加或写回时的舍入无关。每步 `changed` 统计实际改动的顶点数，只写位置，法线等属性保留原值。

- 仅从显式控制行沿活面正权顶点扩展，零权边界固定。各正权连通域分别构建邻域、余切权与分解。在测地模式下，即使 UV 缝或显式缝两侧均有控制，固定缝端点也按域分别估计局部旋转，全局右端项仅使用同侧旋转。两侧运动独立，最终合并检查碰撞。欧氏模式下连通域内重合的控制位置共用位移。每个域的控制点和固定边界合计至少三个非共线硬约束，固定列表可空。孤立控制行、约束秩不足报 `underconstrained`。每个局部三角形的双倍面积须大于最长边平方的 10⁻⁸。
- 对局部边取 `max(Σcot(对角)/2, 0.001) × (1 + (wᵢ+wⱼ)/2)`。局部步用 f64 Jacobi SVD 取行列式 +1 的旋转，全局步消去硬约束，对自由行拉普拉斯做稀疏 LDLᵀ，三轴共用。相对主元 ≤ 10⁻¹²、无穷范数条件数 > 10¹⁰ 或局部旋转不可判定报 `ill_conditioned`。分解最多 400 万个非对角项、1 亿次消元更新，超限报 `resource_limit`。
- 以相邻迭代自由点位移变化的最大二范数为固定点残差。各域分别要求残差 ≤ min(10⁻⁶ m, 域内最大请求位移 × 10⁻⁴)，耗尽预算仍超限则整批回滚。成功时迭代数、末轮残差和阈值分别取各域最大值，迭代失败时报告失败域的数值。控制目标按 f32 舍入，误差超过 0.2 mm 报 `precision_loss`。对实际存储结果检查退化及相对原面法向点积，非正即保守拒绝（含单步转向 ≥ 90°）。沿用 R4 拒绝涉及移动面的自交，未移动面之间不重检。只验证终态。冲突带 `row`，`fold` 和 `self_intersection` 带 `face`，不收敛返回实际迭代数、残差和阈值。
- `measurements[].arap` 返回 `free`、`iterations`、`residual_m`、`tolerance_m`、`cache_hit` 及会话累计 `builds/hits/invalidations`。单项缓存精确比较会话对象句柄（含代次）、网格拓扑身份、活跃行、三角形、参考坐标、原点、模式、半径、约束集及逐点权重。独立对象即使内容相同也须重建。每次均验证冷页。仅改变目标可复用同一参考网格的分解，已提交的形变改变参考坐标，下一步据实重建。成功 undo/redo 清缓存，失败批次丢弃暂存分解与计数。Rust 调用方可持有 `arap::Solver`，对未改动的网格连续试解，显式应用选定的 `Solution.edits`。

### 网格修复与定向（M1-R1 / R2）

CLI 与 MCP 共用 `eval` 计划。整网格清理 `mesh.repair()` 去退化面和重复面、焊接、分拆非流形扇区，拒绝显式选区。输入绕序冲突时可先执行独立步骤 `mesh.orient()`。它只改变有把握的面绕序，保留设计开口。对含局部不可定向补片但需要独立消除非流形边/顶点的真实扫描网格，可调用 `mesh.split_nonmanifold()`（整网格、不删除面、不改坐标、不要求全局一致绕序），将过满边与蝴蝶结/捏合顶点拆分为流形扇区并标记修复缝，保持面积与 `mesh-v1` 回读一致。以下两条 eval 写法等价，实际调用任选其一，键和对象版本由调用方提供。

```jsonl
{"key":"orient","p":"m1@1 | mesh.orient() | assert(\"changed\",\">=\",0)"}
{"key":"orient","p":[{"op":"on","args":["m1",1]},{"op":"mesh.orient","args":[]},{"op":"assert","args":["changed",">=",0]}]}
```

无显式选区时定向当前网格。局部示例为 `m1@1 | select("face","z<0.1m") | mesh.orient()`。面按世界坐标重心筛选，顶点选区仅允许三个顶点全部命中的面。三轴的比较与区间谓词按已存坐标和解析后边界的精确二进制值比较，保留世界原点偏移，面重心不预先舍入。也可用同版 `use` 引用冻结选区。没有可编辑面时报 `empty_selection`。定向消费选区，读取完整壳作为证据，仅写命中行，选区边界仍可能有绕序冲突。清理或裁切后若需局部定向，请在新批次按结果版本重新选择，避免入口行号误指新面。

`changed` 按实际翻面数累加。仅定向且无翻面时返回 `unchanged`、零变化，不增加版本或历史。成功回执的 `repairs` 按步骤列出变化数，以及 `unrepaired` 中的 `non_orientable`（方向冲突）和 `insufficient_evidence`（含退化、非流形边界、可能的外壳未确认或包含边界有歧义）面数。未修复区域保留原始绕序及属性。调用 `inspect({"topic":"mesh.orient","id":"orient"})` 或以相同键查询 `mesh.repair` 可取得逐步映射。定向的 `regions` 列出零基物理面号和 `closed`（含嵌套深度）、`open` 或 `unrepaired` 与原因。面和顶点映射为恒等，`flipped_faces` 中的面按 `flipped_corner_sources=[0,2,1]` 追溯原角。失败批次不发布映射。冷页读取失败保留 `cold_corrupt` 或 `cold_io`，断言失败按整批回滚。撤销、重做和提交后导出沿用 `tx` 与 `output`。

### 定向补洞（M1-R3）

CLI 和 MCP 共用以下 `eval`。先用 `mesh.fill_holes("list")` 只读列出当前边界。列举保留当前选区，也可紧接同版本的 `use("s1")`。把返回的一个 `id` 作为唯一字符串参数传回同版网格即可精确指定缺陷孔。无参数调用必须先显式选择，顶点选区要覆盖整环所有点，面选区要覆盖每条边界半边的来源面。零成员的动态或冻结选区写入均报 `empty_selection`，同批前序写入回滚。非空选区未覆盖或仅部分覆盖的环都保留。禁止叠加 ID 与选区，禁止裸调用。未知或不唯一的 ID 返回 `bad_args`。以下两种写法等价。

```jsonl
{"key":"cap","p":"m1@1 | select(\"vertex\",\"x>1m\") | mesh.fill_holes()"}
{"key":"cap","p":[{"op":"on","args":["m1",1]},{"op":"select","args":["vertex","x>1m"]},{"op":"mesh.fill_holes","args":[]}]}
```

版本锁定后，批内 `move_x` 等编辑之后的顶点或面 `select` 在私有工作网格上重新求值，只供本批使用。补洞消费选区。每步 `changed` 为追加面数，无新增面时不写历史。成功回执的 `repairs` 和 `inspect({"topic":"mesh.fill_holes","id":"cap"})` 都按步骤返回 `boundaries`。每项有几何摘要 `id`、边数 `edges` 和局部米制包围盒 `bounds_bits`（最小、最大坐标各三个 binary32 无符号位串，零统一为正零）。

| status | 含义与追踪 |
| --- | --- |
| preserved | 只读列举或未选中，保留所有原边 |
| closed | `faces` 是零基物理新增面区间，左闭右开。`corner_sources` 每面列三个输入角号。输入面号为角号整除 3，余数为局部角，随原始行置换而对应变化。原顶点和面均为恒等映射 |
| unrepaired | 整环不动，`reason` 给出原因。含 ambiguous_boundary、non_manifold、non_simple、winding_conflict、too_long、no_safe_triangulation、degenerate、degenerate_source、intersection、material_conflict、uv_seam、uv_orientation_or_overlap、normal_conflict、obj_scope_conflict |

当前上限 256 条边。不会推断某个设计开口应被填充。ID 基于本步局部几何，移动后请重新列举。冷页故障沿用 `cold_corrupt`、`cold_io`，同批断言失败或读写失败整批回滚，不发布补片映射。撤销、重做和提交后导出沿用 `tx`、`output`。

### 静态 GLB 文件交换（M1-I2）

CLI 使用逐行 JSON。下面在新会话载入网格，沿世界 X 轴平移 1 米并导出，随后撤销和重做。第一条的 `p` 也可以写成 `"load(\"in.glb\",\"mesh\")"`，第二条也可用 `[{"op":"on","args":["m1",1]},{"op":"move_x","args":[1]}]`。MCP 通过 `tools/call` 传同一组参数，读取 `result.structuredContent` 和 `result.isError`。

```jsonl
{"session":"s","tool":"eval","args":{"key":"open","p":[{"op":"load","args":["in.glb","mesh"]}]}}
{"session":"s","tool":"eval","args":{"key":"move","p":"on(\"m1\",1)|move_x(1)","output":{"key":"save","kind":"export","q":{"path":"edited.glb","verify":"mesh-v1"}}}}
{"session":"s","tool":"tx","args":{"key":"back","action":"undo","head":"t1"}}
{"session":"s","tool":"tx","args":{"key":"again","action":"redo","head":"t2"}}
{"session":"s","tool":"output","args":{"key":"check","kind":"export","scene_rev":3,"at":{"m1":4},"q":{"path":"redo.glb","verify":"mesh-v1"}}}
```

实际调用用回执里的版本和事务头。载入本身只建立初始场景。单独导出初始网格用 `scene_rev=0` 和 `at={"m1":1}`。CLI 的 `tool`、`args` 对应 MCP 的 `params.name`、`params.arguments`，例如新进程重开时发送

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"session":"r","name":"eval","arguments":{"key":"read","p":"load(\"edited.glb\",\"mesh\")"}}}
```

- 小写 `.glb` 配合 `mesh` 和 `mesh-v1`。读取 glTF 2.0 JSON 与单个内嵌 BIN，按 I1 的单网格实例模型载入一棵或多棵树。若声明场景，须为覆盖全部根的单场景。无节点和场景时补一个单位节点。局部 TRS 使用 XYZW 四元数和 T·R·S，矩阵为列主序。编辑使用带精度偏移的世界米制坐标，法线用逆转置，反射时一同调整角序。导出保留局部矩阵及父子关系，位置和法线恢复到网格局部空间。
- 支持一个或多个 TRIANGLES 图元（默认 mode 4），可省略索引，或用无符号 8、16、32 位索引。POSITION 必须为带 min 和 max 的 float VEC3。可选单位 NORMAL 和单套 TEXCOORD_0，所有图元的属性种类须一致。UV 可用 float 或归一化无符号 8、16 位。支持对齐的偏移和交错步幅。写出按连续材质分段，按顶点和逐角 UV、法线拆点。保留面序与角属性，顶点编号、未引用顶点、原始图元分段、JSON extras 和编码布局不保证保留。
- 支持基础色贴图、材质因子、采样器及共享引用。PNG、JPEG 必须嵌在 bufferView 中。产品检查 MIME 和文件容器结构，原样保存编码数据，不解压像素。禁止 URI，含 data URI。拒绝动画、蒙皮、形变目标或权重、非三角模式、稀疏访问器、扩展声明（含 Draco、Meshopt）、相机、多实例、奇异或剪切局部变换、额外顶点属性和其他贴图槽。
- 载入遇不支持的能力返回 `unsupported`，结构、越界或引用错误返回 `bad_args`，法线为零/非有限或与几何面法向整体反转返回 `normal_mismatch`，GLB 解码原因见 `detail`。失败批次为 `scene=aborted`、`changed=0`，不产生子输出。独立输出只读已固定的版本，无法保留的属性在暂存前拒绝。成功要求 `file=published`、`staged_readback=passed`、`readback=passed`。已存在目标默认返回 `already_exists` 并保留原文件；在独立 `output(kind=export)` 的 `q` 中显式传 `"overwrite":true` 可原子替换已有常规文件（不支持目录包）。若编辑已提交而子输出失败，沿用下文的仅重试输出规则。

### GBNF 固定任务子集示例

```gbnf
root ::= "g" pos "@" pos " | select(\"splat\",\"opacity<0.05\") | assert(\"fraction\",\"<=\",0.05) | delete()"
pos ::= [1-9] [0-9]{0,8}
```

该子集只允许一个固定清理模板。生产语法须与 JSON 使用同一套正反例。

## 04　数值契约与证据等级

> 以下闭合实体管道和指标表保留设计目标，不能直接执行。当前没有 roundtrip 操作。self_intersections、wall_min 和 roundtrip.ok 不支持硬断言，volume_loss 也未提供可通过的执行路径。实际可用的体检和发布回读见[格式与指标](08-limits-and-metrics.md)。

```text
m1@4 | mesh.simplify(50000)
 | assert("faces","<=",50000)
 | assert("deviation_max","<=","0.2mm")
 | assert("self_intersections","==",0)
 | assert("wall_min",">=","1.2mm")
 | assert("volume_loss","<=",0.01)
 | roundtrip("glb","mesh-v1")
 | assert("roundtrip.ok","==",true)
```

以上是具有明确单位的闭合实体示例，阈值由任务指定。严格提交校验结构完整性、有限数值与请求的契约。允许保留输入原有的开放曲面。不得对所有资产一律要求闭合实体。

| 指标 | 确定含义与拒绝条件 |
| --- | --- |
| fraction / changed | fraction 以所选成员数和对应活动成员数作比，按整数交叉乘法比较。多次删除高斯用 deleted_fraction 检查本批已删数占入口活动总数的比例。比较 fraction 或 deleted_fraction 时，分母为零均须报 undefined_metric。changed 则按本批变化计数。 |
| deviation_max | 原始与结果表面在同一世界坐标的双向 Hausdorff 距离。硬上限须可靠上界。仅采样的最大值标 sampled，不能作为全局上界。 |
| self_intersections | 计唯一无序相交面片对，排除合法共享顶点或共享边处的接触，保留越界相交和共面重叠。退化情形无法判断时报 indeterminate。 |
| wall_min | 按版本化厚度算法报告方向、覆盖域、单位和最薄位置。全局下限要求可靠下界。局部采样仅作诊断，能力缺失必须拒绝硬断言。 |
| area / volume_loss | 面积用长度平方。体积要求闭合、可定向、无自交的有效实体。损失为 max(0,(V0−V1)/V0)，V0 须为正。开放曲面体积为 undefined，不能填 0。 |
| 3DGS 与联动 | 核对有限中心、正尺度、有效旋转及正定协方差、属性数量、SH 阶数、固定区最大位移。原生变形声明方向及 SH 更新策略。无支持时报 unsupported，禁止只移中心却声称保持外观。 |
| roundtrip.ok | 重新解码完成并比对。mesh-v1 校验单位、世界范围、三角形数量、几何误差和声明保留的属性。gs-v1 校验数量、坐标、尺度、方向、透明度与 SH。压缩格式逐属性指定容差，未声明损失即失败。 |

目前 `measure("deviation_max")` 按步骤在成功回执的 `measurements` 数组返回 `step` 和 `deviation_max`，保留选区。它与同指标的 `assert`、`when` 读取该步的工作网格，`mesh.health` 读取已提交网格，均与该对象的导入表面比较。表面界算法见下文 M1-R5。补洞新增面会改变活面对应关系，即使所有顶点不变也须重新求界。`measure` 只记录该步的界。若要对补洞结果施加硬门限，应先补洞再断言。通过偏差断言后对同一对象执行补洞写入会报 `indeterminate`，只读列举不受影响。

度量记录包括 method、version、unit、quality、value、bounds 和 witness。精确值直接比较，区间必须整体满足才能通过，整体违反即失败，跨越阈值报 indeterminate。未支持、超时、未测以及无法证明均不能变成通过。断言沿用未舍入数值。

### M1-R5　只读网格采样与硬断言

以下是同一会话的 CLI JSONL 输入。MCP `tools/call` 使用相同工具名和 arguments。eval 的 p 也可写成 `load("a.obj","mesh")|load("b.obj","mesh")`。两个查询固定单个已发布根。省略 id 查看方法说明。

```jsonl
{"session":"r5","tool":"eval","args":{"key":"load","p":[{"op":"load","args":["a.obj","mesh"]},{"op":"load","args":["b.obj","mesh"]}]}}
{"session":"r5","tool":"inspect","args":{"topic":"mesh.wall","id":"m2"}}
{"session":"r5","tool":"inspect","args":{"topic":"mesh.distance","id":"m2","q":{"reference":"m1"}}}
{"session":"r5","tool":"eval","args":{"key":"guard","p":"m2@1|move_x(0.001)|assert(\"wall_min_m\",\">=\",\"1mm\")"}}
```

- `src` 和 `scene_rev` 标识目标与场景。距离查询的 B 是 id 当前对象，A 是 `q.reference` 当前网格。省略 reference 时使用 B 在载入时的不可变网格。两端均须已归一化为右手系、+Y 向上、米，使用各自 origin_shift 的差值对齐。返回世界坐标和零基物理面行号，删除留空号。单位未知报 `unit_unknown`。严格距离断言相对该对象自身的载入版，inspect 的 reference 不会修改契约。
- 两种方法均取活面重心。按 F1 排除零面积和面积小于 10⁻¹² D² 的面，D 为活顶点包围盒对角线。规范化 ±0，循环旋转到字典序最小角点开始，保留绕序。等值按三角形有序坐标、顶点 ID、面行号依次取小，先源后目标。采样在存储的 f32 几何上用 f64 计算，误差没有经过认证的界。有效观测标 `quality=sampled`，`bounds=null`。`ok=true` 仅指查询完成。
- `centroid_inward_first_exit_v1` 假设法线朝材料外部，包括空腔内壁。每个闭合、绕序一致的有效面沿负单位法线发一条射线，跳过源面，取首次正距离出射。用存储的 binary32 坐标、未舍入重心和未归一化法向精确判定投影边与射线参数次序。共享棱或顶点同距接触合并为一个事件，按符号微偏移 (ε, ε², ε³)（ε 趋近正零）下覆盖面的有向穿越数分类。净出射一次才命中，按几何序选正向代表面，净穿越为零的切触跳过并继续。微偏移只用于边界归属，不移动测点或合并近邻层。首次出射前或同距遇到零距离、共面重叠、非同一拓扑特征重合、无可靠朝向或异常穿越数时计 ambiguous，不贡献厚度。无出射且无歧义计 misses。开放连通片计 open，过满边、分裂顶点扇或绕序冲突优先计 unoriented。没有额外推断实际内外，也不保证无自交。live = degenerate + open + unoriented + rays，rays = hits + misses + ambiguous。`value.minimum` 给出最薄观测的 source_face、target_face、source_m、target_m 和局部 distance_m，direction 是该射线。无命中时两者为 null，质量 undefined。
- `centroid_to_surface_v1` 求源重心到目标有效闭三角形并集的最近点，包括边与角点。a_to_b、b_to_a 和 symmetric 各有 live、degenerate、samples、uncovered，后者等于 live 减去退化和成功采样数。每个成功样本权重 1，不按面积加权。对称统计合并两方向样本，最大值平局取 A→B。statistics 给出 max_m、rms_m、p95_m、最大样本的 direction 和 witness。P95 取升序第 ⌈0.95 N⌉ 项，RMS 取平方均值的平方根。任一端无有效面时两向均无样本，statistics 为 null，质量 undefined。最大观测不能给出全局 Hausdorff 上界。
- `assert` 和 `when` 对 `wall_min_m`、`hausdorff_max` 按长度解析，读取实时私有草稿。没有有效观测报 `undefined_metric`，即便全覆盖也仅有采样时为 `indeterminate`。获取可靠界后才能重试严格任务。旧 `wall_min` 和 `self_intersections` 硬断言仍按 M0 报 `unsupported`，mesh.health 的 wall_min_m 保持 unchecked。冷页损坏和缺失分别报 `cold_corrupt` 与 `cold_io`，须先恢复并校验存储。失败回执带 step、recovery 和 changed=0，有暂存写入为 rolled_back，否则为 aborted。失败不会发布子输出。

#### deviation_max 的独立表面界

`mesh.health.deviation_max` 对载入版和已发布版求界。生产 `assert` 和 `when` 使用同一算法，把当前私有草稿作为结果表面。通过证明后再写入同一对象的几何会使证明失效，整批以 `indeterminate` 拒绝。旧字段保留 `method=vertex_bidirectional_v1`、`version=1` 和 `unit=m`，由 `witness` 标识实际算法。两端只取活三角形的角点，按各自 origin_shift 对齐。仅有顶点集合、孤立点或已缓存的重心样本均不能证明表面相等。

- `quality=bounded` 给出闭区间 `bounds=[L,U]`。沿三个世界坐标轴分别比较两表面的最小值和最大值，六个对应差的绝对值取最大为 L。每个轴投影均为 1-Lipschitz，故 L 不超过双向 Hausdorff 距离。
- `axis_extrema_barycentric_l1_v1` 核对活面三个顶点 ID 的无序三元组多重集，忽略面序和绕序。匹配时，在对应三角形上取相同重心坐标，任意点的位移是三个角点位移的凸组合。两向都受最大角点位移的 L1 范数上界 U 约束。沿单轴精确平移 1 m 可得 [1,1]。方形内部扇心在平面内沿单轴滑动 1 m 可得 [0,1]，此时真实表面距离为零。
- `axis_extrema_cross_box_l1_v1` 用于无法匹配的连接。每轴取两个包围盒相对端点的最大绝对差，三个轴相加得到任意跨表面点对的距离上界 U。该界可能很松。两种算法均按存储的 f32 几何和 f64 原点计算，用 FastTwoSum 的加法余项向外包围每次加减，精确结果保持原值。
- 依 PV6 比较整个区间。整体为真通过，整体为假时 assert 报 `assert_failed`、when 跳过，不能确定报 `indeterminate`。空面或任一 F1 退化面为 `undefined`，reason 为 `empty_or_degenerate`，硬断言报 `undefined_metric`。缺基线或区间计算溢出为 `unchecked`，reason 分别为 `missing_baseline` 或 `bound_overflow`，硬断言报 `unsupported`。这两类无界体检均保留 `value=null`、`witness=none`。存储错误保持原码。以上证明不赋予 `wall_min_m`、`hausdorff_max` 或两个只读采样主题任何全局保证。

## 05　严格事务、重试与增量回执

解析整批 → 核对能力和读集 → 在隔离快照执行 → 校验断言 → 再核对版本 → 一次发布全部变化。

eval 严格模式在执行首步前拒绝不可回滚操作和预算不足的计划，包括分支内的操作。对象表、名称、拓扑、属性、绑定、选区可用性及历史同属原子范围。隔离实现可采用写时复制或等效方案。取消或失败丢弃暂存，验证本批无可见写入。不覆盖其他会话已提交的修改。回滚无法确认则隔离会话、停止写入，设计预留 rollback_unverified（当前实现未列出此码）。

每次实际提交仅增加一条历史。净编辑无变化返回 `unchanged`，可能带原因，不增加编辑历史。可加 `assert("changed",">",0)` 强制变化。撤销和重做仅针对本会话、指定的当前历史头，另发新头和对象版本。后续他人修改导致 history_conflict。

同一会话 key 绑定工具和规范化请求。重复请求先查回执，再校验版本。同键不同内容报 key_conflict。当前 stdio 顺序处理工具调用。超时以 `inspect({"topic":"receipt","id":"clean-7"})` 查询，不盲重放。默认临时会话终止后不承诺跨进程去重，先核实场景与目标文件。提交点后的取消不得改报回滚。

### 回执只返回本次变化

以下是[网格示例](07-usage.md)的首次载入、修复和错误撤销回执，最后一行展示修复后在同批第 3 步断言失败的回滚情形。

```jsonl
{"ok":true,"scene":"unchanged","changed":0}
{"ok":true,"scene":"committed","tx":"t1","rev":1,"changed":1,"revisions":{"m1":2},"repairs":[{"step":2,"changed":1,"degenerate":0,"duplicates":1,"welds":0,"rejected_welds":0,"split_vertices":0}]}
{"ok":false,"scene":"aborted","code":"history_conflict","first_error_step":1,"step":1,"changed":0,"recovery":"inspect the current history head and retry with a new key"}
{"ok":false,"scene":"rolled_back","code":"assert_failed","first_error_step":3,"step":3,"changed":0,"reason":"an assertion over the requested result or selection failed","recovery":"inspect witness and revise the assertion"}
```

step 从 1 起算，包含 on。写入前拒绝标 aborted，已丢弃暂存变化标 rolled_back。MCP 的 `structuredContent` 直接承载完整 CLI 回执，成功 `content[0].text` 使用 `ok` 或 `ok:<scene>`，错误内容承载短摘要。[M3-V1](08-limits-and-metrics.md) 常规成功摘要上限 80 tokens，常规客户端完整线缆 P95 上限 100 tokens。

| 独立状态 | 不允许推断的边界 |
| --- | --- |
| scene | unchanged / committed / aborted / rolled_back。只描述场景。output 不推进 rev，引用来源快照。 |
| render | 未请求省略。只有完成编码且图像可解码时才能返回 ready。失败查 ok 和 code。 |
| file | published / failed。先写受限目录同卷临时文件，再做验证和原子发布。默认拒绝覆盖。写入与同步确认失败时不能宣称已可靠落盘。 |
| staged_readback / readback | not_requested / passed / failed。区分暂存与发布后两次回读。最终通过必须重开目标文件、核对内容与指定配置。已经发布却校验失败时，保留 published 和失败证据。 |

只重试必要的输出步骤，不能再执行一次删除。U2 双资产使用同卷版本包，不承诺任意路径或文件和场景的联合原子性。完整错误清单和恢复步骤见[迁移手册](09-migration.md)。

### 错误恢复表

| 错误码 | 唯一安全的下一步 |
| --- | --- |
| bad_args / unsupported / non_atomic | 查对应主题，修订计划后以新 key 提交。禁止静默降级。 |
| stale_rev / stale_view / stale_selection / history_conflict | 重新读取对象或视图。重做预览，明确目标后再提交。 |
| empty_selection / ambiguous_mapping | 检查谓词、单位与成员映射。禁止扩大作用域。 |
| assert_failed / indeterminate / undefined_metric | 读取见证数据，调整算法或补齐度量能力。不得自动放宽目标。 |
| resource_limit / cancelled / key_conflict | 先按 key 核实是否已提交。调整预算或纠正请求。 |
| render_failed / io_failed / roundtrip_mismatch | 检查输出清单和目标文件，仅重试失败阶段。 |
| session_expired | 停止自动写入，从可信快照和已知回执恢复。 |

### 历史与临时盘（M1-L4）

四个工具和请求格式不变。通过 `inspect({"topic":"core"})` 的 `capabilities` 发现 `history`。CLI 与 MCP 的 JSON 和管道表达式共用同一会话实现。载入后，`inspect({"topic":"history"})` 只读返回以下字段，尚未载入时返回 `loaded=false`。

- `rev`、`tx`、`undo`、`redo` 分别为场景版本、当前头、两侧可走步数。
- `hot_undo`、`hot_redo`、`cold_undo`、`cold_redo` 只计实际成功发布。进入内核遍历后失败计入 `failed`，发生冷读的失败同时计入 `cold_failed`。入口参数、过期头预检和幂等重放不增加这些计数。
- `pending_pages` 是在途页数。`writes` 和 `restores` 延续 L3 语义，分别计成功卸载和重新常驻的页数。隐藏页仅校验不增加 `restores`。后台失败见 `error` 和 `recovery`，查询本身成功仍要检查这两个字段。可选字段 `cleanup_error` 报告仍未删除的临时块（`cold_io`，正常为 null）。若与后台写故障叠加，`error` 保留原写故障。正常 EOF 会等会话释放后检查清理结果，若仍有故障，进程非零退出并写 stderr，stdout 不追加协议外文本。
- `disk` 的 `limit`、`reserved`、`live`、`peak` 按字节报告配额、预留、存活和二者之和的历史峰值。暂存及待清理块占用预留。默认上限 2147483648。

进入内核的 `tx` 回执在原字段上增加 `source`、`cold_pages` 和 `verified_pages`。没有冷读为 `hot`，实际尝试校验至少一张冷页为 `cold`，包括冷热混合、仍隐藏的目标页、首张冷页就读失败等情况。后两项分别是本次尝试和通过的唯一冷页数。失败时校验通过的前缀也不会发布。只凭 `source` 不能推断成功。相同 key 返回原始回执，修复后先检查当前头，再用新 key 重试。

```json
{"ok":true,"scene":"committed","tx":"t8","rev":8,"changed":1,"revisions":{"g1":9},"source":"cold","cold_pages":2,"verified_pages":2}
```

| 错误码 | 恢复指引 |
| --- | --- |
| cold_quota | 会话临时块配额不足。检查 history，释放不再使用的快照，必要时先保存可信数据并由调用方明确处理历史。四工具没有自动清史操作。 |
| cold_io | 文件缺失、磁盘满（含 ENOSPC）、权限或其他读写发布故障。恢复原块、空间与访问权限。新的 eval 会重试先前失败的后台写入。 |
| cold_corrupt | 长度或校验不符。保留当前根，仅从可信副本恢复对应块。没有可信数据时停止重试。 |
| cancelled | 查询原回执及事务头，确认未提交后再按需重试。提交点后不改报回滚。 |


## 06　按需诊断与相机复现

### 当前 stdio 实现

`energon-gpu` 与 CPU 程序放在同一目录。单 Mesh 支持 flat、wire 和 shaded。shaded 需要顶点或面角法线，缺失法线、退化三角形或没有活面会报 `invalid_mesh`。诊断只移交固定快照的活三角形、世界位置与所需法线。OBJ、材质包、GLB 和含 UV 的 PLY 沿用同一诊断路径。源格式导出仍须保留完整属性。三角形 PLY 支持 ASCII（每行一个记录，最多 4096 字节）、小端二进制、float/double 坐标及法线、uchar RGB 和一组顶点 UV（u/v、s/t 或 texture_u/texture_v）。进入 f32 列存前检查有限值和双精度位置误差，UV 转成面角列。

带坐标系的 3DGS PLY 单独使用 color。单对象视图可选 front、right、back、left、top、bottom、iso，固定正交相机看向原点，垂直范围 6 米。每格 384 像素。单 Mesh 或包含 top、bottom、iso 任一视角的单对象 color 输出 768 × 768 的 2×2 拼图。双对象 flat、shaded 仍按 front、right、back、left 顺序请求四格。hybrid 和仅使用这四个预设的 color 按下述 U1 规则输出。

默认零图。显式 output.render 才产生图片。一次 1–4 个视角，默认单张 PNG 拼图，按请求顺序逐行排列，单格 384 像素。每格独立返回相机 ID、view_rev 与像素区域。三视图使用 2×2 布局，末格留空。

### M2-U1 混合深度诊断

CLI JSON、CLI Pipe、MCP JSON、MCP Pipe 共用 `output` 参数。Pipe 只改变 `eval.p` 的写法。先用同一会话载入已配准对象，例如 `load("X02-1-mesh.ply","mesh")|load("X02-1.ply","gs","world")`。以下请求固定了两份初始资产和场景版本。

```json
{"key":"u1","kind":"render","scene_rev":0,"at":{"m1":1,"g1":1},"q":{"mode":"hybrid","views":["front","right","back","left"],"tile":384}}
```

- `hybrid` 要求恰好一个网格和一个高斯对象，各自显式固定正版本。`scene_rev` 可省略。单网格仍走 G2，单高斯 `color` 走 G3 的 DC 预览。双对象 `flat` / `shaded` 保留 M0 的 G4 固定顺序选区画面。混合诊断取所有活动面和高斯，包含未选中的行。按显式对象引用读取隐藏对象的冷页，跳过墓碑。网格仅传活动三角形的世界米制 f32 位置和绕序，高斯用带源变换的临时 PLY。原资产、材料和历史保持不变。
- `hybrid` 和 `color` 支持上述四个固定预设中的 1–4 项，按请求顺序排版，每格只支持 384²。用新 key 和同一版本、同一预设复拍。同 key 命中原回执。预设直接取自 X02，正交高度 6 m，距原点 8 m，不按资产重新拟合。右手 +Y 向上，局部 −Z 观察，列向量、列主序。每格左上为原点，像素中心为 (x+0.5,y+0.5)。正视距 d = −z_view，近远区间 [1,17) m。Rust `Headless::render_hybrid_root` 也支持自定义刚体相机和透视投影。有效 f32 裁剪面 n、f 下，正交 NDC 为 (d−n)/(f−n)，透视再乘 f/d，覆盖像素最大取 1 的 f32 前驱，1 留给背景。
- U1 对活动面背面剔除、单样本光栅化。面法线编码为线性 (1+n_world)/2。硬件确定覆盖，原三角形的平面与像素中心射线求交确定 d。对视空间平面 n·(x,y,−d)=−k，令 (u,v) 为像素中心相对视口中心的偏移（向右、向下），s 为 w=1 时每像素的米数，a=s(n.x·u−n.y·v)。正交 d=(k+a)/n.z，透视 d=k/(n.z−a)。按有效 f32 视距判定 [近,远)，Depth32Float 用正距离位序作内部排序键，严格取近，同深保留先提交的活动面。GPU 保留线性 RGB 和该 d，公开 NDC 由最终归属的 d 按上式映射。
- 视距按原始三角形和相机求交后一次舍入至最近 f32，恰在中点时取尾数为偶数者。每像素步长用正交高度或透视的 2·tan(fov_y/2) 除以视口高度。打包误差可能改变舍入时，先由硬件确定候选覆盖，按原始几何精确复算临界片元，再对所有面按原顺序执行裁剪和深度测试。网格上传为 64 字节相机、每活动面 88 字节和每条实际修正 12 字节，均计入同一预算。Rust 返回的 `depth_stats` 分列候选、复算、去重像素、修正、临时 GPU 缓冲和回读用量。无法完整收集或上传时返回资源错误。
- 高斯按中心正距离、原物理行号升序投影到 16² 瓦片，使用源 SH 阶、0 EV、3σ 支持域。对每像素仅混合严格在网格之前的高斯，线性 f32 同深由网格获胜。每次累加 T·α·RGB，剩余透射率 T 乘网格颜色或线性灰 0.125，最后一次转 sRGB8。无随机采样。每格上传限 256 MiB，瓦片引用限 16,777,216。
- 成功回执含 `scene=unchanged`、`changed=0`、`at`、`scene_rev`、`render=ready`、`backend`、`mode`、`views`、`cameras`、`path` 和 `png_bytes`。单份 PNG 的 `energon.view` iTXt 保存相机矩阵、视口、版本、后端与实际 SH 阶。仅 `hybrid` 附 `diagnostics=enDZ-v1`，PNG 私有辅助块 `enDZ` 按整图逐行每像素 5 字节，无填充。首字节 0 背景、1 网格、2 首个正贡献高斯，后 4 字节为对应 d 的小端 f32 米数，背景为 0。三格时末格所有字节为零。归属不按贡献大小投票，也不使用 G3 期望深度。重编码工具可能丢弃私有块，复核应读取原件。
- 无效组合或参数报 `bad_args`，不支持的正整数格宽报 `unsupported`，过期版本报 `stale_rev` / `stale_view`，无活动元素报 `invalid_mesh` / `invalid_gaussian`。读取所需冷页失败保留 `cold_io` / `cold_corrupt`，修复后换新 key。预算不足报 `resource_limit`，缺少同目录 GPU 程序、没有硬件或设备失败报 `render_failed`。失败不发布图片，不回旧帧。

下列对象级模式和跨调用相机引用示例为后续扩展，当前 U1 只接受上述字符串模式及固定预设。

```text
{"key":"v1","kind":"render","at":{"m1":4,"g1":7},
 "q":{"views":["front","right","top","iso"],"tile":384,
      "mode":{"m1":"flat","g1":"property"},
      "property":"opacity","range":[0,1],"palette":"viridis"}}
{"key":"v2","kind":"render","at":{"m1":5,"g1":8},
 "q":{"views":[{"id":"c1","view_rev":1}],"tile":384,
      "mode":{"m1":"wire","g1":"color"}}}
```

| 诊断模式 | 执行约束 |
| --- | --- |
| Mesh | shaded 使用指定顶点法线。flat 使用逐面法线。wire 记录遮挡策略与线宽。section 记录世界平面、保留侧和封口策略。 |
| 3DGS | color 记录 SH 阶与曝光。selection 要求有效选区及前背景色。property 热力图固定属性、量程、归一化方式和色表。混合场景固定深度与合成策略。 |
| 相机复现 | 预设首次拟合后存储实际相机。再次引用 c1@1 禁止自动重构图。清单含眼点、目标、上方向、投影、FOV 或正交尺度、近远裁剪、像素尺寸、坐标系、视口与矩阵约定。默认右手系、+Y 向上、相机沿局部 −Z 看向目标，视口原点在左上。列向量，矩阵按列存储，随清单给出投影深度范围。 |
| 渲染复现 | 固定资产版本、变换、实际模式、光照、背景、曝光、颜色空间、抗锯齿、随机种子、后端及版本。inspect 按输出 key 取完整 manifest，跨会话可导入相机数值。请求与实际模式不符必须报错。 |

同一确定性 CPU 参考配置比对解码后的像素。跨后端在冻结测试集上另定像素容差，同时核对投影地标、面法线和轮廓。平面着色用带折角的非共面测试件，禁止只检查文件存在或清单字段。

## 07　协议验收与成本核算

同一模型版本、提示、资产、硬件、引擎和验收器下，比较 A 每算法一个工具、B 四工具 JSON、C 四工具管道。预注册小样本、百万高斯、百万面片、混合资产和损坏输入。每个配置冷热各 30 次，记录固定种子、版本与原始日志。不得把跨产品能力差异计作协议节省。

**每项合格任务的 token 成本** = 所有尝试的模型输入与输出 token 总和 ÷ 验收通过的任务数。分母为零即失败。失败、重试、工具定义、懒加载、重复包装、历史回传和图片全部计入。实际计费用量与逻辑上下文分开报告。

记录首次成功率、总成功率、调用数、输入与输出、图片、冷启动、总耗时 p50/p95、峰值 RSS 和显存。分词器版本锁定，冷会话计完整工具表，热会话按实际重发量计。常规已加载复合编辑以一次 eval 为目标。任何质量红线失败，都不能用节省比例抵消。

| 测试向量 | 必须观察到的结果 |
| --- | --- |
| PV1 · 等价表达 | 成对输入 JSON 与 DSL，比较规范计划、变更集、首错步骤和最终几何。未知参数、65 步和非法单位在首写前拒绝。 |
| PV2 · 阈值边界 | 百万高斯选中 50,000 允许，50,001 拒绝。空选区不扩大。相同 key 重试仅提交一次。 |
| PV3 · 选区漂移 | 重排保持有序成员，重复坐标不猜测。拆分、成员缺失和视图过期均拒绝原写入。用户切换选区不影响 s1。 |
| PV4 · 混合故障 | 同批改名、变形 Mesh、删除高斯后强制失败。逐项比较模型、属性、名称、绑定、历史与 rev。不可回滚项在首步前拒绝。 |
| PV5 · 撤销冲突 | 第三方修改后旧头不可撤销。成功撤销恢复内容但 rev 前进，旧请求不能再次生效。 |
| PV6 · 几何证据 | 无交集操作报告 unchanged。已知自交、薄壁、开放曲面体积、仅采样偏差均不得误判通过。 |
| PV7 · 渲染 | 折角测试件 flat 与 shaded 各匹配参考图。保存的相机复拍投影一致，四格顺序正确，不改变用户视图。 |
| PV8 · 持久化 | 模拟磁盘满、截断文件、属性丢失和回读失败。逐阶段状态准确，不存在虚假发布、虚假回读或重复编辑。 |
| PV9 · 成本门槛 | M0 冻结向量采用 4 个工具（上限 6）、基础定义 ≤ 1,500 tokens、常规成功摘要 ≤ 80 tokens、默认零图。M3-V1 另见上文。每项逐例判定，禁止用均值掩盖超限。 |

以上为待执行的验收矩阵。发布红线为错误对象写入、未报告的部分提交、假通过、重复生效、静默渲染降级均为零。

## 08　协作边界与待审定事项

| 责任方 | 需冻结的接口或验收材料 |
| --- | --- |
| Steve · 产品 | 已有资产任务库、首版格式与默认单位策略、允许的损失、请求确认的场景、常规回执范围和目标模型。确认默认无图与临时选区生命周期。 |
| Kaiming · 算法 | 提供映射证明、选择域、绑定版本、固定区误差、协方差与 SH 更新策略、度量证据等级、误差见证和参考资产。明确哪些硬断言能兑现。 |
| Jeff · Rust 内核 | 提供注册表、隔离快照、版本复核、撤销头、去重与回执保留期、内存拒绝策略、输出发布和渲染清单。测定百万规模选区与事务峰值。 |
| Elon · 协议 | 维护 JSON 与 DSL 对照、工具定义、错误恢复表和黑盒验收向量。与三方共同冻结能力版本，未实现能力明确返回 unsupported。 |

**提请审定**
- 采用 inspect、eval、tx、output 四入口。首版以 JSON 为规范表示，同时提供受限管道语法，GBNF 可选。
- 冻结成员优先，只有可证明一一对应的显式重绑定才保留原意。其余情况重新预览。
- 严格事务只覆盖场景。发布输出独立确认，允许批内临时回读。对无法证明的数值硬约束拒绝提交。

## 09　设计依据与适用范围

以下为第一方文档及问题记录。历史现象用于构造回归测试，不代表对应项目当前版本仍有同样缺陷。四工具具体划分、预算和场景一致性约定为 Energon 提案。

- [Sculta 文档](https://github.com/wrong-nebula/sculta) 与本机 Sculta 技能说明提供紧凑入口、按主题查询、严格执行及诊断视图参考。[Sculta #933](https://github.com/wrong-nebula/sculta/issues/933) 讨论有序成员、显式映射与细分。
- [SuperSplat WebMCP](https://github.com/playcanvas/supersplat/blob/main/docs/webmcp.md) 提供选区预览、共享历史、属性统计、视图约束及离屏渲染参考。
- SculptForge [#266 不可撤销批次](https://github.com/islandmed/SculptForge/issues/266)、[#254 平面着色](https://github.com/islandmed/SculptForge/issues/254)、[#271 可复现相机](https://github.com/islandmed/SculptForge/issues/271)、[#273 自交与薄壁](https://github.com/islandmed/SculptForge/issues/273)、[#268 体积和无变化](https://github.com/islandmed/SculptForge/issues/268)。
- [MCP 工具规范（固定参考版本）](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)、[GBNF 语法](https://github.com/ggml-org/llama.cpp/blob/master/grammars/README.md)、[字节 BPE 参考实现](https://github.com/openai/tiktoken/blob/main/tiktoken/_educational.py)。
