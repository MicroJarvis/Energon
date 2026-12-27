# M0-G4 四视图与相机清单

仅显式调用 `energon_gpu::four_view` 生成诊断图。默认数值路径、CPU 二进制及
D4/D5 适配器保持原样。接口示例见 `tests/four_view.rs::x02_published_manifest_replay`。

## 调用与版本

1. 在同一 `SceneStore` 中加载已转到世界米制的网格与高斯。对快照用
   `SelectionIndex::at` 建立非空、非屏幕的 Gaussian 选区。它绑定高斯对象及版本。
2. 为该客户端保留 `Views::new(&store)`。用 `Views::render` 提交 `Headless`、
   `Request { scene_rev, mesh, mesh_rev, selection, cameras }` 和每格上传字节、
   瓦片引用上限 `Limits`。X02 用 `x02_cameras()`，顺序为 front、right、back、left。
   返回借用的 `Frame`，含两层原始读回、合成 RGBA、可复制的 `Manifest`。
   一次渲染借用一个已发布根，结束前再核对场景与两对象版本。没有 CPU 回退。
3. `frame.write_png(path)` 向受信的稳定目录写单个新文件。每行使用 filter 0、
   一个 DEFLATE 存储块，sRGB、RGBA8。iTXt 关键字 `energon.view` 存放
   `frame.manifest.to_json()` 的原始 UTF-8 字节。全文件同步后用同目录硬链接
   原子创建最终条目，已有目标保留，随后移除暂存文件。要求文件系统支持硬链接。
   链接后清理失败也会返回 I/O 错误，此时完整目标可能已发布。文件代表固定快照。
4. `Manifest::from_json` 只接受本版本规范编码，按列存储矩阵并保留 f64 精度。
   按原始参数重建矩阵、眼点、沿光轴 8 米的目标、上方向及像素格，逐字节复核。
   资产以会话内短 ID 和 rev 标识，记录世界坐标下编辑列的原点偏移和选中
   物理行半开区间，保留原顺序。清单不含原始资产。原会话用 `Views::replay`
   复核绑定并重新提交真实 GPU 渲染，跨会话可通过 `Manifest::cameras()` 导入
   纯相机数值并显式绑定新资产。辅助进程标识、会话和相机编号会影响文件字节。
5. 每次成功渲染或重放同时推进四格 `view_rev`，失败保留上次成功结果。
   `manifest.reference(slot)` 返回进程、会话、相机及版本引用。将引用和拼图绝对
   整数坐标交给 `Views::pixel` 或 `Views::select`。矩形按 [左,上,右,下) 解释，
   空框、越界、跨格失败。每像素取网格前方、G3 早停前首个单点贡献 ≥ 0.5 的
   选中高斯，框选合并去重为按物理 ID 排序的 C3 屏幕选区，固定网格遮挡版本。
   相机引用过期返回 `stale_view`，场景或资产变更返回 `stale_rev`。

## 像素与遮挡

每格 384²，左上原点，像素中心 (x+0.5,y+0.5)，逐行拼成 768²。
两层先按同一 f64 视图变换消去原点平移，再用相同 f32 投影参数。
G2 flat 保留世界面法线、sRGB8 与 Depth32Float，近面含、远面不含，背景深度 1。
G3 selection 保留混合前独立掩码。额外的 GPU 计算遍复用同一批投影椭圆和
排序瓦片，对每个高斯按 G2 双端深度公式判断，量化 NDC 同深网格优先。
累积前景后用剩余透射乘以线性化的 G2 颜色或线性背景灰 0.125。
这一步使用已量化的 G2 颜色。每格额外上传 12 × 384² 字节，计入高斯上传量。
主机只做数据传输、物理行映射和拼图排版。G3 的期望深度只用于分层检查。

## 复核

从仓库根目录执行，需 Python 3 和硬件 Metal 或 Vulkan。

```sh
cargo test --locked --offline -p energon-gpu --lib four_view
cargo test --locked --offline --release -p energon-gpu --test four_view -- --include-ignored --nocapture --test-threads=1
```

第一条无需 GPU。第二条先测旋转透视相机、同像素前后景、同深、删除行、边界、
跨格、版本及失败保留，再按 A3 原脚本逐组生成并核验两份 PLY 与相机 SHA-256。
Python 独立检查 PNG 块、CRC、zlib、尺寸及 589,824 个完整像素，提取 iTXt。
Rust 从该文本重放后逐像素对照首次解码结果。独立精度指标按以下方法计算。

- 每机位每层分别用冻结矩形与重放掩码统计交并。网格按深度覆盖，高斯取独立选区掩码。
- A3 标记点只标注高斯。单独以 landmark_id 为选区，在解码的相机下用 G3 重绘，
  比较掩码像素中心质心与 marker_px 的欧氏距离。网格另从原始 PLY XYZ 求盒体八角，
  用冻结矩阵独立投影，与重放覆盖包围矩形对角端点求最大欧氏距离。
- A3 没有整张混合图金样。另在冻结 overlap 内检查选中红色是否占主导
  （R−G > 100），仅适用于这些轴向盒体和冻结色表。透视夹具独立手算透明混合。
- 每组验证新鲜框选，再测同机位重放、轮换机位和提交资产修改后，四格旧框与
  像素各一次，共 24 次。测试结束删除本组所有样本。单跑筛选用例时相机编号
  与完整测试进程可能不同，PNG 清单长度随之变化。
