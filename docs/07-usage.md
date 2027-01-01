# 首次运行 Energon

本文对应 `5e45e228` 的代码和 M3-V1 线缆。核心安装即可跑通网格示例。另见[输入与发布边界](08-limits-and-metrics.md)、[客户端迁移与错误恢复](09-migration.md)和[协议](03-agent-protocol-v1.md)。

## 从源码安装

准备 Git、rustup、系统链接器和本地 Unix 文件系统。macOS 可用 Xcode Command Line Tools。示例和 W2 验收使用 Python 3.11 标准库。已有包含本文的检出可直接从仓库根执行第二段。

```sh
git clone --branch feat/m3-w2-usage-migration-docs https://github.com/MicroJarvis/Energon.git energon-src
cd energon-src
```

上面的分支包含 W2 文档和验收脚本。若已合入主线，可直接使用包含本文的主线检出。仅需复核原运行时代码时，可在新克隆中执行 `git checkout --detach 5e45e228872a316e1719d4b2d0cbf51f98cdc349`，该提交尚无 W2 脚本。以下命令使用同一个 shell，`mktemp` 应指向仓库外。

```sh
set -eu
repo=$PWD
rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy
rustc -V
export CARGO_TARGET_DIR="$(mktemp -d)"
prefix=$(mktemp -d)
mkdir "$prefix/bin"
cargo fetch --locked
cargo build --release --locked --offline -p energon-cli -p energon-mcp
install -m 755 "$CARGO_TARGET_DIR/release/energon" "$CARGO_TARGET_DIR/release/energon-mcp" "$prefix/bin/"
export PATH="$prefix/bin:$PATH"
energon --self-check
energon-mcp --self-check
if [ "$(uname -s)" = Darwin ]; then
  otool -L "$prefix/bin/energon" "$prefix/bin/energon-mcp"
fi
```

首次安装工具链、拉取源码和 `cargo fetch --locked` 需联网。已有完整缓存可跳过 fetch。联网构建可以去掉 `--offline`，保留 `--locked`。工具链由[仓库配置](../rust-toolchain.toml)固定。上面安装到新建的临时前缀，长期使用可把 `prefix` 换成自选的可写私有目录，并在新终端恢复 PATH。

两个程序都应输出 `rev=0 mesh_vertices=0 gaussians=0`。macOS arm64 上两者各自只链接 `/usr/lib/libSystem.B.dylib`，运行时无需第三方动态库，也无需 Python 或 Rust 工具链。

### 可选的完整安装

在核心安装后执行。适配器会在自身可执行文件旁寻找 `energon-gpu`。Apple 平台需要 Metal 硬件，其他原生目标需要 Vulkan 硬件和可用驱动。无需窗口。

```sh
cargo build --release --locked --offline -p energon-gpu
install -m 755 "$CARGO_TARGET_DIR/release/energon-gpu" "$prefix/bin/"
energon-gpu --self-check
energon-gpu --gpu-check
```

自检只计算上传量，输出 `rev=1 upload_bytes=48 device=uninitialized`。设备检查应退出 0，Metal 实测首行是 `backend=Metal rev=9 upload_bytes=44 rgba=64x64 active_points=2 masked_points=1`，Vulkan 后端标识为 `Vulkan`。随后应有 `mesh=Flat`、`mesh=Shaded` 和 `mesh=Wire` 的 RGBA 与 `depth=0.25`。如失败，先检查设备、驱动和程序是否同目录。

### 环境与会话

- 日常调用无需任何 `ENERGON_*` 设置。`TMPDIR` 应可写并预留[冷历史空间](08-limits-and-metrics.md)。`CARGO_TARGET_DIR` 控制 Cargo 构建位置，W2 脚本也用它查找 release 程序。
- [适配器](../crates/adapter/src/engine.rs)的测试开关 `ENERGON_H1_SESSION_TTL_MS` 是从首次调度起算的毫秒数，缺省无该过期计时，与 MCP 持久模式互斥。`ENERGON_H1_BUDGET_BYTES` 是批次字节预算，缺省 `usize::MAX`。日常使用请取消这两项设置。
- `ENERGON_M0_CORPUS_DIR` 是[全量测试语料](../benchmarks/m0/README.md)目录，`ENERGON_D5_BIN_DIR` 是对应 profile 的二进制目录。两者都不需要用于本例。`GPT_TOKENIZER_DIR` 只用于 M3-V1 成本复跑，指向离线 gpt-tokenizer 包根目录。
- 一次 `energon inspect` 启动独立会话。连续操作用同一进程的 JSONL，每行一个请求。CLI 顶层 `session` 缺省 `u1`。MCP 的 `params.session` 缺省 `mcp`，也接受同值的 `sessionId`。默认 EOF 释放会话。跨进程恢复只在 MCP 使用同版 `energon-mcp --session-dir DIR`，初次指定空或尚不存在的私有目录，单进程独占，保存明文输入和回执，详见[协议的跨进程恢复](03-agent-protocol-v1.md)。

## 在空目录跑四条路径

复制整个代码块。它会进入一个新目录，为每条路径再建独立空目录。每份 OBJ 都有同序的两个三角面。`eval.p` 在 JSON 路径是操作数组，在 pipe 路径是管道字符串（步骤间用 `|` 分隔，支持 `m1@1` 简写或 `on("m1",1)` JSON 字符串参数，其他参数均为严格 JSON 字面量），其他工具参数不变。完整命令与修复算子（含 `mesh.repair`、`mesh.orient`、`mesh.split_nonmanifold`、`mesh.fill_holes`、`mesh.simplify`）可通过 `inspect({"topic":"ops"})` 查看。示例直接调用 stdio，无需下载模型或启动服务器。为便于看清恢复过程，第四次调用故意传错事务头。

<!-- w2-example -->
```sh
cd "$(mktemp -d)"
python3 - <<'PY'
import json
import os
from pathlib import Path
import subprocess

env = {k: v for k, v in os.environ.items() if not k.startswith("ENERGON_")}
for route in ("cli-json", "cli-pipe", "mcp-json", "mcp-pipe"):
    work = Path(route)
    work.mkdir(mode=0o700)
    (work / "dirty.obj").write_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\nf 1 2 3\n")
    load = [{"op": "load", "args": ["dirty.obj", "mesh"]}]
    fix = [{"op": "on", "args": ["m1", 1]}, {"op": "mesh.repair", "args": []}]
    if route.endswith("pipe"):
        load = 'load("dirty.obj","mesh")'
        fix = 'on("m1",1)|mesh.repair()'
    calls = [
        ("eval", {"key": "open", "p": load}),
        ("eval", {"key": "fix", "p": fix}),
        ("inspect", {"topic": "history"}),
        ("tx", {"key": "bad", "action": "undo", "head": "t9"}),
        ("inspect", {"topic": "history"}),
        ("tx", {"key": "back", "action": "undo", "head": "t1"}),
        ("inspect", {"topic": "mesh.health", "id": "m1"}),
        ("tx", {"key": "again", "action": "redo", "head": "t2"}),
        ("inspect", {"topic": "mesh.health", "id": "m1"}),
        ("output", {"key": "save", "kind": "export", "scene_rev": 3, "at": {"m1": 4},
                    "q": {"path": "clean.obj", "verify": "mesh-v1"}}),
        ("inspect", {"topic": "receipt", "id": "save"}),
    ]
    mcp = route.startswith("mcp")
    requests = []
    for i, (tool, args) in enumerate(calls, 1):
        if mcp:
            request = {"jsonrpc": "2.0", "id": i, "method": "tools/call",
                       "params": {"session": "demo", "name": tool, "arguments": args}}
        else:
            request = {"session": "demo", "tool": tool, "args": args}
        requests.append(json.dumps(request) + "\n")
    wire = "".join(requests)
    binary = "energon-mcp" if mcp else "energon"
    run = subprocess.run([binary], cwd=work, env=env, input=wire, text=True,
                         stdout=subprocess.PIPE, check=True, timeout=30)
    (work / "requests.jsonl").write_text(wire)
    (work / "replies.jsonl").write_text(run.stdout)
    print(route, run.stdout, sep="\n")
    rows = [json.loads(line) for line in run.stdout.splitlines()]
    bodies = [r["result"]["structuredContent"] if mcp else r for r in rows]
    if (len(bodies) != len(calls) or bodies[3].get("code") != "history_conflict"
            or bodies[2] != bodies[4] or bodies[9].get("readback") != "passed"
            or any(r["ok"] != (i != 3) for i, r in enumerate(bodies))):
        raise SystemExit(f"unexpected receipt on {route}")
PY
pwd
```

最后一行打印示例所在目录。每个子目录应有 `dirty.obj`、`clean.obj` 及可逐行对照的 `requests.jsonl`、`replies.jsonl`。打开 `clean.obj` 应看到原来三个顶点和唯一的 `f 1 2 3`。不要把已有 OBJ 直接改后缀导出成 PLY，源属性可能无法保留。

| 行 | 怎样核对 CLI 或 MCP 的结构化回执 |
| --- | --- |
| 1 | 首批纯载入为 `scene=unchanged`、`changed=0`，建立场景 0 和 `m1@1`。 |
| 2 | `mesh.repair()` 作用于整个网格。`scene=committed`、`tx=t1`、`rev=1`、`revisions.m1=2`。`repairs[0]` 的 `step=2`、`duplicates=1`，退化、焊接和拆点计数为 0。 |
| 3–5 | `t9` 是合法形状的错误头。第四行应为 `ok=false`、`scene=aborted`、`code=history_conflict`、`changed=0`。前后历史完全相同，`tx=t1`、`undo=1`、`redo=0`。 |
| 6–7 | 用新 key 和刚确认的头撤销，得到 `t2`、场景 2、`m1@3`，`faces=2`、`duplicate_faces=1`。 |
| 8–9 | 用 `t2` 重做，得到 `t3`、场景 3、`m1@4`。`faces=1`、`duplicate_faces=0`、`area_m2=0.5`、`boundary_loops.value=1`。开放三角形的体积不可定义。 |
| 10–11 | `output` 固定场景 3 和对象 4。`file=published`，`staged_readback` 与 `readback` 都是 `passed`，按 key 查到同一份回执。 |

上述固定编号只用于这组隔离输入。实际应用从 `inspect core` 的 `objects`、`inspect history` 的 `tx` 及最近成功提交取版本。MCP 成功省略 `isError`，失败行应见 `isError:true` 和短 JSON 文本，解析规则见[迁移手册](09-migration.md)。

## 自动复核

在包含本文的检出执行。可从任意目录用绝对脚本路径调用，`--bin-dir` 优先于 `CARGO_TARGET_DIR/release`，两者都未指定时用仓库的 `target/release`。脚本会运行上面的 Python 示例，请仅在可信检出上执行。

```sh
cd "$repo"
python3 -B benchmarks/m3/verify_m3_w2_docs.py --bin-dir "$prefix/bin"
python3 -B benchmarks/m3/verify_m3_w2_docs.py
python3 -B benchmarks/m3/test_verify_m3_w2_docs.py -v
```

每次成功复核应退出 0 并打印 `PASS`。脚本使用独立临时目录，结束时删除其示例文件。可把 `TMPDIR` 设为树外私有目录。本节无需 GPU、Node 或大型语料。
