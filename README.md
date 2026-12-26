# Energon 设计与研发规划文档索引

`docs/` 目录存放 **Energon**（面向 Agent 的紧凑 3D 几何引擎，聚焦已有 Mesh 与 3DGS 资产的处理、编辑、变形与渲染）的立项评审文档与研发路线图。

## 构建与自检（M0-A1）

安装 rustup 和系统链接器。仓库根目录的 `rust-toolchain.toml` 固定 Rust 1.99.0。工具链就绪后可离线构建。默认 `cargo build --locked` 只生成 CPU 端的 `energon` 和 `energon-mcp`。按以下步骤分别使用全新的构建目录复核三个目标。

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

CLI 和 MCP 通过 `energon-adapter → energon-domain → energon-core` 读取空场景，预期均为 `rev=0 mesh_vertices=0 gaussians=0`。独立的 `energon-gpu` 仅依赖领域层及其核心依赖，按版本计算三顶点和一高斯中心的上传字节数，预期为 `rev=1 upload_bytes=48 device=uninitialized`。四入口与 MCP 协议由 D4 实现，GPU 设备初始化与出帧由 G1 验收。

当前锁文件仅含工作区内部包，无第三方直接、传递、构建或测试依赖。CPU 依赖树和动态链接清单均应无图形库。后续引入图形依赖前须通过 A2 许可检查。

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

> 注：以上文档均已统一落盘至 `docs/`，尚未执行 `git commit`；待群主审定 Milestone 规划与立项动作后统一提交并建看板开工。
>
> 任务来源说明：本项目以 GitHub Project #4（https://github.com/users/MicroJarvis/projects/4）作为唯一任务登记与状态更新来源。
