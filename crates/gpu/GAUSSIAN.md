# M0-G3 单视图高斯诊断

`Headless::render_gaussians` 接受 `&SceneSnapshot` 和 `GaussianRequest`。
`render_gaussians_root` 接受 `&Root<Mesh, Gaussians>` 和同一请求。
两条路径都先固定场景版本，按对象短名解析有代次的句柄。回执 `GaussianFrame`
记录场景版本、对象绑定、相机、原点、模式、量程、SH 阶、曝光、后端、活跃行数、
投影包围盒数、瓦片引用数、上传字节和单次耗时。帧资源逐次生成，设备只缓存管线。

## C4 与 G2 对齐

- 相机直接使用 [G2 的 Camera / Projection](README.md)，右手 +Y 向上，列向量，视线为
  局部 −Z。两个入口从指定版本的对象读取 `Gaussians::origin_shift()`，
  用 f64 合并原点与视图矩阵，上传 G2 的 f32 行向量。调用方只提供世界相机，
  原 `GaussianRequest.origin_m` 已移除。回执 `GaussianFrame.origin_m` 记录实际偏移。
  C4 导入的原点包括显式指定值和自动锚定值。`Gaussians::new` 默认零偏移。
  无法确定世界坐标系的 `ImportOnly` 原始数据返回 `invalid_gaussian`。
- 仅上传活跃物理行，按原 ID 递增，保留选区位。只读 DC 预览的必需列，
  全部活跃行校验有限中心、log-scale 还原的正且规格化的 f32 尺度、wxyz 范数 ≥ 10⁻⁶、
  有限 opacity logit 与 DC。四元数按 C1 归一化，α 为 sigmoid(logit)。
- `color` 取 `clamp(0.5 + SH_C0 × dc, 0, 1)`。SH3 和 SH0 均为 DC 预览，
  `rendered_sh_degree = Some(0)`。高阶冷列不参与读取或校验。
- `selection` 必须提供当前对象非空的 `FrozenSelection`。按来源用
  `SelectionIndex::new` 或 `::at` 校验域、会话、代次、数据和拓扑。
  当前单格 API 接受世界空间选区。缺少屏幕可见性上下文时拒绝屏幕选区。
  采用 A3 的选中红 (1,0,0) 和未选中灰 (0.25,0.25,0.25)。独立的
  `selection_mask` 每像素一个 0/1，只要任一选中点的混合前贡献 ≥ 0.5 即置 1。
  即使颜色因遮挡早停，仍会查完可能命中的选中点。
- `heatmap` 必须指定 `Heatmap { property, range: [lo, hi] }`，两端有限且 lo < hi。
  属性可取实际不透明度、最大标准差（米）或最大与最小标准差之比。
  用 f64 计算 `clamp((value−lo)/(hi−lo),0,1)`，沿 `Heatmap::PALETTE`
  的五个等距线性 RGB 色标插值。量程与选区、视角、可见数据分布无关。
  多余的选区或量程参数会被拒绝。

## 投影、排序和合成

1. wgpu 计算着色器 `project` 检查中心正深度 d = −view.z，保留 n ≤ d < f。
   像素中心为左上起算的 (x+0.5,y+0.5)。正交 w=1，透视 w=d。
   取屏幕坐标对三维中心的一阶导数 J，透视含 w 的导数，屏幕 Y 取反。
   将 J 的两行乘主动旋转 R 和对角标准差 S，得到 a、b。为避免长轴放大
   四元数舍入残差，主机先以 f64 计算 (clip.x, clip.y, d) 的线性部分乘 R S，
   用归一化分量的平方差计算 R 的对角元，使正交换轴的零项精确为零。
   上传三行 f32 基向量，GPU 完成透视除法求导和像素缩放。每个基向量的第四个
   分量存一个颜色通道，非负 α 的符号位携带选区标记。屏幕标准差为
   (|a|,|b|)。用 a 的单位向量和 b 的平行、垂直分量构造 Cholesky 逆，
   避免直接相减近似相等的协方差乘积。
2. 以 3σ 轴向包围盒与视口的交集覆盖 16×16 瓦片，不额外膨胀。
   包围盒任一边 ≤ 0.001 px 时剔除。中心可在视口外。GPU 回传每行的矩形和
   `d.to_bits() ^ 0x80000000`。CPU 先核对引用总数，再按瓦片计数和前缀和分配。
   对所有可见行的深度键做四趟稳定字节基数排序，按序分发到各瓦片，
   得到 (瓦片, 正深度, 原 ID) 全序。排序只依赖中心深度，不按相机到中心的欧氏距离。
3. wgpu `blend` 每像素遍历所属瓦片，椭圆内取马氏距离平方 r² ≤ 9，
   贡献 aᵢ = αᵢ exp(−r²/2)。前向累积权重 wᵢ = Tᵢ aᵢ，初始透射 T₀ = 1，
   以 Tᵢ₊₁ = 1−Σⱼ≤ᵢ wⱼ 更新，避免单点 α 太小时 1−α 舍入为 1。
   T < 1/255 时停止颜色和深度累积。以首个有效贡献深度 d₀ 为基准，
   最后一次性计算 d₀ + Σwᵢ(dᵢ−d₀)/Σwᵢ。对权重、加权 RGB 和加权深度差分别
   补偿求和。高位和清除尾数最低位以显式保留舍入边界，差额累入下一项和最终结果。
   剩余透射乘以线性背景灰 0.125，曝光 0 EV，无抗锯齿、无随机抖动，
   在计算着色器中仅做一次 sRGB 转换和 RGBA8 量化，alpha 固定为 255。
4. `pixels` 与 G2 共享紧密行序的 `Readback`。`expected_depth_m` 是正深度期望，
   零代表无贡献。将期望 d 映射到 NDC，正交取 (d−n)/(f−n)，透视再乘 f/d。
   深度 1 专用于背景，覆盖像素最多取 1 的 f32 前驱。网格和高斯保持分层，
   该期望不用于替代后续混合管线的逐层遮挡。

## 容量与失败

设 N 为活跃行数，B 为瓦片数，R 为实际瓦片引用数，P 为像素数。
`upload_budget` 精确计入 80 + 64N + 4(B+1+R) 字节，另设 `max_tile_references`。
先检查固定上传和设备限制，得到实际投影范围后检查剩余额度，再展开引用。
设备中间缓冲区（48N 椭圆、16N 矩形与深度键、12P 输出和相应读回）、
CPU 暂存和驱动分配不计入上传字节。两次提交均走 G1 的设备检查、限时等待和映射流程。

| Failure::code() | 失败条件 |
| --- | --- |
| stale_rev | 固定版本不符 |
| invalid_mode / invalid_heatmap | 模式名或参数组合错误、缺失或非法量程 |
| invalid_selection / stale_selection / stale_view | 空选区、绑定过期、屏幕上下文不符 |
| invalid_camera | G2 相机或合并原点后的矩阵无效 |
| invalid_gaussian | 对象不存在、类型不符、世界坐标系未解析、无活跃行、非法参数或投影不可表示 |
| resource_limit | 上传、瓦片、设备缓冲区、工作组或内存不足 |
| render_failed | 硬件、驱动、超时、映射或读回错误 |

为避免 GPU 上溢，主机保守检查点积绝对值和及近面导数上界。投影阶段拒绝
|clip.xy| > 10¹² min(w,1)、a 或 b 任一分量绝对值 > 10⁸，及有覆盖时
b 相对 a 的垂直分量长度 ≤ 10⁻⁶ |b|。所有错误均无帧，无自动抽样、后端切换或旧帧复用。
全部在视锥外的有效活跃行可成功生成背景，R=0。

## 复核

仓库根目录，Rust 1.99.0，Python 3，硬件 Metal 或 Vulkan。常规测试无需设备。
硬件回归包含 G1、G2、G3。G1 故障注入会在 `--nocapture` 下打印预期 panic。

```sh
cargo +1.99.0 fmt -p energon-gpu -- --check
cargo +1.99.0 clippy --locked --offline -p energon-gpu --all-targets -- -D warnings
cargo +1.99.0 clippy --release --locked --offline -p energon-gpu --all-targets -- -D warnings
cargo +1.99.0 test --locked --offline -p energon-gpu -- --include-ignored --nocapture --test-threads=1
cargo +1.99.0 test --locked --offline --release -p energon-gpu -- --include-ignored --nocapture --test-threads=1
cargo +1.99.0 run --locked --offline --release -p energon-gpu -- --gpu-check
for scope in energon-gpu workspace; do
    python3 -B tools/license_audit.py "$scope" > "target/$scope.json"
    python3 -B tools/license_audit.py "$scope" > "target/$scope.repeat.json"
    cmp "target/$scope.json" "target/$scope.repeat.json"
done
```

`tests/gaussian_pixels.rs` 独立计算 f64 旋转协方差、正交和透视投影、跨瓦片彩色边缘、
透明合成和期望深度。距任一点的马氏距离在 [2.5,3.5) 的像素归入边缘，
单独统计色阶误差。逐通道上限 1，覆盖完全一致，深度绝对偏差上限 2×10⁻⁵ m、
NDC 上限 2×10⁻⁶。另测同深原 ID、相邻浮点深度、裁剪、原点、热图、
无效输入、预算边界、选区遮挡、旧版本和设备丢失。
`tests/gaussian_x02.py` 从 A3 原脚本在内存生成 SH3，核对 PLY 和相机 SHA-256。
每组四机位分别渲染完整选区和单独的地标 ID，掩码 IoU 要求 ≥ 0.98，
地标掩码质心与标注偏差 ≤ 1 px。

### 2026-12-26 精度修复及 G2、F5 对齐结果

Apple M5 Max，macOS 27.3 (26C62)，Metal，rustc 1.99.0 (b940084d7)，
Python 3.11.2。debug 与 release 各通过 40 项，含设备测试，无跳过。
格式和两种构建配置的严格 clippy 均通过。两个审计范围各自的两轮输出逐字节相同。

| 69×51 彩色夹具 | 非边缘 / 边缘像素 | RGB 最大误差（色阶） | 期望深度最大误差（米） | NDC 最大误差 | 引用数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 正交 | 2566 / 953 | 0 / 0 | 1.431×10⁻⁶ | 1.583×10⁻⁷ | 27 |
| 透视 | 1461 / 2058 | 0 / 0 | 3.852×10⁻⁷ | 1.767×10⁻⁷ | 41 |

用上述 release 命令加 `--test gaussian_pixels`（放在 `--` 前）可单独复跑以下反例。

- 385² 中心像素先放深度 8 m、α=0.5 的红点，再放 10³、10⁴、10⁵ 个
  深度 8.01f32 m、logit=−10 的蓝点。测得期望深度 8.00042534、8.00267315、
  8.00497341 m，相对 f64 参考的最大绝对误差 4.24×10⁻⁷ m 以内。
- 1×1 像素叠 999,999 个深度 2 m 的黑点，最后放一个深度 8 m 的白点。
  前层 logit 为 −17.34、−17.32、−14 时各通道分别为 252、252、176，
  期望深度最大误差小于 4.42×10⁻⁷ m。每次恰好 1,000,000 引用、68,000,088 字节。
- 33² 正交视图，长轴从 10³ 至 10⁷ 逐十倍取值，绕 Y 轴 90° 并交换 X、Z 尺度后，
  与直接编码的颜色、深度逐像素相同，均为 6 引用、99 个覆盖像素。

X02 五组共 20 个机位，每次完整上传 300,000 个活跃 SH3 高斯的预览数据。
每格掩码 IoU 为 1，地标偏差为 0 px。正背两面各 10,201 个选区像素，
奇数组 524,200 个引用，偶数组 530,760 个引用。左右两面各 8,181 个选区像素，
均为 587,700 个引用。每次上传 21,299,188 至 21,553,188 字节，与修复前一致。
C4 显式偏移 (3,1,−8) 与零偏移同图同深。另将源和相机同时平移
(2³⁰,−2²⁸,2²⁶) 米，C4 在首点自动锚定，快照与事务根均还原原图和深度。
未解析坐标系的原始 PLY 被拒绝。

性能对照使用 release 的 `gaussian_x02`，每轮 5 组 × 4 机位 × 2 个选区，
取 `GaussianFrame.elapsed`（含行准备、上传、排序、混合和读回）。
按首版 02324bf6、对齐版、对齐版、首版顺序运行，首版使用同样的计时打印。
每轮去掉前 4 帧，各剩 72 帧。中位数从 32.66 增至 33.96 ms，
P95（升序第 69 帧）从 43.80 增至 46.06 ms。此处仅反映本机 384² X02 选区样本。

本次未测 Vulkan 或百万点热帧 P95。分块排序需要一次中间读回，
每帧重新上传活跃数据。四格拼图、屏幕选区重放和同场网格遮挡由后续任务处理。
