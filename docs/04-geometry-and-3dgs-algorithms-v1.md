# Energon Mesh 与 3DGS 核心算法、统一选区与联动变形方案 v1.0

- **版本**：v1.0（设计评审稿）
- **视角**：3D Vision 与计算几何算法架构（Kaiming）
- **产品定位对齐**：借鉴 Sculta 与 Agent 的协作方式（少量常驻工具、紧凑管道、语义/属性选区、内联数值 `assert`、Delta-first 回执、事务回滚、按需诊断渲染），聚焦**已有 3D 资产（Mesh 与 3DGS）的诊断、修复、编辑、变形与渲染**，不做从零参数化 CAD/B-Rep 建模。
- **合规红线**：全部算法选型、参考设计与依赖均严格遵循 **MIT / Apache-2.0 / BSD-3-Clause / Public Domain**，**严禁引入 GPLv3（如 Sculta、CGAL）、GPLv2/v3（Blender）及非商用协议（INRIA 原版 3DGS）代码**。

---

## 0. 全局几何与跨模态统一基座

为支撑 Mesh 与 3DGS 在同一工作流中无损互通、确定性验证与快速回滚，内核确立四项全局契约：

1. **统一规范坐标系（Canonical Frame）**：内核默认采用 **glTF 2.0 右手系（`+Y up, +Z forward`）+ 米制单位**。导入时记录源坐标系变换矩阵 `source_to_canonical` 与全局中心平移量 `origin_shift: [f64; 3]`（将大坐标资产平移至原点附近运算，消除 `f32` 抖动），导出时默认逆变换还原，防止 3DGS（COLMAP/OpenCV）与 Mesh（Z-up/Y-up）混用导致法向与球谐（SH）镜像反转。
2. **双层属性分离表征**：Mesh 几何位置与角点属性（多套 UV、切线、材质 ID）彻底解耦；3DGS 采用列式 SoA 布局并附带连续选区权重场。
3. **非破坏优先 + 显式降级契约**：默认拒绝静默破坏 UV、锐边或拓扑结构；任何会重建拓扑的操作必须由调用方显式指定，并在 Delta 中返回保真度偏差与 UV 状态标记。
4. **数值先行、按需出图**：所有编辑算子返回确定性轻量化几何/统计 Delta 供 Agent 做内联 `assert`，仅在需要视觉确认或复杂空间定位时触发最小充分离屏渲染。

```mermaid
flowchart LR
    A["已有 Mesh / 3DGS 资产"] --> B["统一导入与归一化 (Canonical Frame + Origin Shift)"]
    B --> C["统一选区引擎 SelectionField w(x) in [0,1]"]
    C --> D1["Mesh 核心算子 (修复 / 保UV减面 / 保特征重网格)"]
    C --> D2["3DGS 核心算子 (统计 / 裁剪 / 去漂浮 / 剪枝 / 调色)"]
    C --> D3["统一局部/联动变形场 (Lattice / RBF / ARAP / Proxy Bind)"]
    D1 & D2 & D3 --> E["Delta-first 数值诊断 & 严格不变式门禁 (assert / rollback)"]
    E --> F["按需离屏诊断渲染 (Mesh / 3DGS / Hybrid / Diff)"]
    E --> G["导出与回读一致性校验 (.glb/.obj/.ply/.spz)"]
```

---

## 1. 已有 Mesh 处理核心算法选型

### 1.1 分级导入修复管线（Tier-0 → Tier-1 → Tier-2）

针对外部扫描、AI 生成（Tripo/Meshy/Hunyuan3D/SuGaR）或 DCC 导出的脏网格，按破坏程度由低到高分级修复，默认仅执行不毁坏 UV 的 Tier-0/Tier-1：

| 层级 | 修复目标 | 选型算法 | 关键保真约束 |
|---|---|---|---|
| **Tier-0**（零拓扑破坏） | 重复顶点、孤立点、零面积退化面 | 空间网格哈希焊接（默认 $\epsilon = 10^{-6}\cdot\text{diag}$）；剔除面积 $< 10^{-12}\cdot\text{diag}^2$ 的退化面与极狭长共线边 | 仅焊接**几何位置 ID**，严格保留各角点（Corner/Wedge）独立的 UV/法向，绝不因焊接合并 UV seam |
| **Tier-1**（局部外科手术） | 非流形边（$>2$ 邻接面）与非流形顶点（pinch vertex） | **按二面角连续性配对主扇叶 + 局部拓扑劈裂（Edge/Vertex Pinch Split）**；非流形顶点按面扇区连通分量复制为多个流形顶点 | 不粗暴删面造洞，拆分后每个新角点完整继承原 UV、法向与材质 ID |
| **Tier-1**（局部外科手术） | 绕序错乱与内外朝向 | 分量内 BFS 沿共享半边传播一致绕序；闭合分量用 `f64` 有向体积判正负，开放壳/脏网格用 **Generalized Winding Number（GWN，Jacobson et al. 2013）** BVH 多极近似判外法向 | 保证单连通流形内外朝向 100% 一致，对带孔与轻度自相交依然鲁棒 |
| **Tier-1**（局部外科手术） | 孔洞填充 | 边界环边数 $k \le 256$：采用 **Liepa (2003) 最小面积+最小二面角动态规划三角化（$O(k^3)$）**；大孔（$k>256$）：**Advancing Front** 初始三角化。随后局部细分匹配邻域边长，并做 **双调和切平面约束平滑（Bi-harmonic Cotangent Fairing，$C^1$ 边界连续）** | 孔周处于同一 UV 岛时，用 **Harmonic / Mean-Value 平面映射**插值孔内 UV，零破坏原贴图；跨 seam 孔洞标记 `uv_partial_rebuild` |
| **Tier-1 / Tier-2** | 自相交检测与清理 | **检测**：BVH 广相 + **Shewchuk 自适应精确谓词（`orient3d/orient2d`）** 精确判定非邻接面相交。<br>**修复**：轻度穿插走 **局部去折叠（Local Untangling）** 或 **局部精确重三角化（参考 `elalish/manifold` 符号扰动思想）**；极重度多层缠绕脏网格提供显式 `mode="remesh_outer_hull"`（GWN 0.5 等值面 + Dual Contouring） | Tier-2 重建仅在显式调用时启用，并在 Delta 中返回 `topology_rebuilt=true` 与 Hausdorff 偏差 |

### 1.2 保边界 / 保 UV 的减面与重网格（定向根治 SculptForge 顽疾）

针对评审单明确指出的三类行业顽疾，制定以下硬性算法防线：

#### 防线 A：根治动态拓扑尖刺与薄壁穿透（对应 SculptForge `#244`）
- **根因**：局部边分裂/塌缩/平滑仅看单面边长或欧氏邻域，未校验法向翻转、折痕锁定与对侧薄壁间隙，导致窄槽和薄壁被拉穿、生成锯齿尖刺。
- **Energon 算法设计（四重拓扑护栏）**：
  1. **严格 Link Condition 校验**：每次边塌缩/翻转前验证拓扑链接条件，数学上杜绝生成非流形边/顶点。
  2. **法向翻转与角度硬门禁（Normal Flip Gate）**：任何局部操作导致邻接面法向偏移超过 $60^\circ$（或与原法向点积 $\le \cos 80^\circ$）或产生最小角 $< 5^\circ$ 的针状三角形时，直接拒绝该操作。
  3. **薄壁抗穿透约束（Back-face Clearance Guard）**：通过 BVH 查询对侧反向法向（$\mathbf{n}_i \cdot \mathbf{n}_j < -0.5$）最近面距 $d_{\text{opp}}$，单步顶点位移量硬性截断为 $\le 0.35\,d_{\text{opp}}$。
  4. **切向优先重分布 + 锐边锁定**：平滑仅沿顶点切平面做 **面积加权切向 Laplacian**（彻底消除法向收缩与尖刺）；二面角超过阈值 $\theta_{\text{crease}}$（默认 $35^\circ$）的特征边锁定为一等 Feature Edge，仅允许沿特征线滑动，禁止跨特征线做 Edge Flip 或 Collapse。

#### 防线 B：根治 Voxel Remesh 折痕伪影与阶梯波纹（对应 SculptForge `#240`）
- **根因**：纯 Marching Cubes 体素化只沿网格轴向线性插值，削平非轴对齐锐边并引入阶梯折痕，且低体素分辨率会把窄缝错误粘连。
- **Energon 算法设计（双轨重网格）**：
  1. **默认首选：保特征/保缝 Surface-Preserving Isotropic Remeshing**（Botsch & Kobbelt 2004 改良版）：交替执行长边分裂、短边塌缩（带四重护栏）、度均衡边翻转、面积加权切向平滑，并在每轮末尾将自由顶点投影回原表面 BVH（特征边顶点投影回特征折线）。天然保持锐边、窄缝与原拓扑连通性。
  2. **显式体素重建路径（`remesh(mode="sdf_dc")`）**：仅用于无法局部修复的极脏输入或拓扑融合；弃用纯 Marching Cubes，采用 **Hermite Data + SVD 截断 QEF 的 Dual Contouring（Ju et al. 2002 / Manifold Dual Contouring）**，将交体素顶点精确吸附回锐边与尖角，随后执行 **法向一致的 Crease-aware Reprojection** 消除体素阶梯波纹。

#### 防线 C：根治细分 / 减面 / 重网格破坏 UV 布局与多套贴图（对应 SculptForge `#145/#246`）
- **根因**：顶点单值 UV 表征在跨 seam 塌缩或拓扑重建时强行平均/丢弃 UV，导致岛屿撕裂、材质变粉或副 UV 丢失。
- **Energon 算法设计**：
  1. **Wedge/Corner 多通道数据模型**：支持任意套 UV（`UV0`, `UV1`, ...）、顶点色、切线与材质 ID 按 Face-Corner 独立存储；所有 **UV Seam 边与 Material Boundary 边** 自动提升为与几何边界同级的锁定特征边。
  2. **属性联合 QEM 减面**：采用 **Memoryless Attribute-Aware QEM（Hoppe 1999；参考 `meshoptimizer` `simplifyWithAttributes`）**，在增广空间 $(x, y, z, w_u u, w_v v, w_n \mathbf{n})$ 构建二次误差度量；对 UV seam / 几何边界施加高权重虚拟边界平面约束（$w_{\text{seam}} \gg 1$），**严禁跨不同 UV 岛合并 Corner**；每次塌缩前校验受影响三角形在 UV 空间的 2D 有向面积严格 $> 0$（杜绝 UV 翻转与重叠）。
  3. **保缝细分（Subdivision）**：采用与 OpenSubdiv 语义一致的 **Face-Varying 线性保角插值规则（`FVAR_LINEAR_CORNERS_PLUS1` / `BOUNDARY_EDGE_AND_CORNER`）**，保留全部 UV 通道与材质 ID，保证细分后 UV 岛轮廓像素零漂移。
  4. **重网格 UV 延续与安全降级**：
     - Isotropic Remesh 模式下，UV seam 边被锁定，新插入顶点在原三角形内通过 **重心坐标（Barycentric Coordinates）直接插值原 UV**，实现 100% 复用原贴图布局；
     - 仅当拓扑被 SDF/布尔本质重构时，启用 **法向+材质过滤的原网格 BVH 最近点回投（防止跨薄壁误投背面纹理）**，并在 seam 断裂处自动调用 `xatlas`（MIT）做局部岛重展并返回 `uv_repacked=true` 供上游决定是否重烘焙，绝不静默输出错乱 UV。

### 1.3 面向 Agent `assert` 验收的低成本数值几何诊断

分层设计为 **热路径（每次编辑自动返回，总耗时 `< 5 ms` @ 100K 面）** 与 **按需门禁查询（显式 `inspect` 或 `assert` 触发）**：

| 分层 | 指标键名 | 计算方法与数值精度 | 复杂度 | 典型耗时（100K 面） |
|---|---|---|---|---|
| **热路径**（默认返回） | `watertight`, `non_manifold_edges`, `non_manifold_verts`, `boundary_loops`, `components`, `euler_chi`, `genus` | 排序半边/边哈希计数 + Union-Find 连通分量 + 边界环遍历（仅单连通封闭流形输出 `genus`） | $O(F \log F)$ / 增量 $O(\Delta F)$ | `1–3 ms` |
| **热路径**（默认返回） | `bbox`, `surface_area`, `signed_volume`, `degenerate_tris`, `min_angle_deg`, `max_aspect_ratio`, `inverted_uv_tris`, `uv_seam_edges` | `f64` Kahan 补偿累加散度体积、单遍三角形质量与 2D UV 叉积符号校验 | $O(F)$ | `< 1 ms` |
| **按需诊断** | `mean_curvature_p50_p99`, `gaussian_curvature_extrema`, `sharp_edges(deg)` | Meyer et al. (2003) 混合 Voronoi 面积 + 余切权重离散平均曲率 $H$ 与角亏高斯曲率 $K$ | $O(V + F)$ | `2–5 ms` |
| **按需/门禁** | `self_intersection_pairs`, `self_intersection_ids` | 扁平 SAH-BVH + Shewchuk 精确 `orient3d` 非邻接三角形相交检测（支持选区增量范围） | 均摊 $O(F \log F)$ | `5–18 ms`（全量）/ `< 1 ms`（局部） |
| **按需/门禁** | `min_wall_thickness`, `thin_wall_ratio(t)`, `clearance(A, B)` | **薄壁**：内法向 $-\mathbf{n}$ 5 射线锥采样（Shape Diameter Function）取中位数抗斜切噪点；**间隙**：双 BVH 双向最小距离剪枝 | $O(F \log F)$ | `4–15 ms` |
| **变更验收** | `hausdorff_p99`, `hausdorff_max`, `normal_dev_p95_deg`, `uv_stretch_max` | 源↔目标网格面积分层采样点（默认 10K）双向 BVH 最近面距与法向偏差 | $O(N_s \log F)$ | `5–12 ms` |

---

## 2. 已有 3DGS 处理核心算法选型

### 2.1 高效属性统计与直方图

基于 SoA 布局与 SIMD/并行归约，1M 高斯单遍全量扫描目标耗时 **`< 10 ms`**：
- **核心分布（Min / Max / P01 / P05 / P50 / P95 / P99 + 64-bin 线性/对数直方图）**：
  - **Opacity**：$\alpha = \sigma(\text{logit})$，监控近透明冗余段（$\alpha < 0.01$）与饱和段（$\alpha > 0.99$）。
  - **Scale 与形态特征**：有序三轴尺度 $s_1 \ge s_2 \ge s_3$（$s = \exp(\text{log\_scale})$）、有效椭球体积 $V_i = \frac{4}{3}\pi s_1 s_2 s_3$、**各向异性比（针状检测）** $r_{\text{aniso}} = s_1/\max(s_3, 10^{-8})$、**扁平度（盘状检测）** $s_2/\max(s_3, 10^{-8})$。
  - **数值与异常协方差体检**：`nan_inf_count`、零范数四元数（$\|\mathbf{q}\|<10^{-6}$）、巨型高斯（$s_1 > 0.2\cdot\text{diag}$）、退化微小高斯（$s_3 < 10^{-7}$）、高条件数协方差（$(s_1/s_3)^2 > 10^8$）。
  - **空间密度**：热路径用 Morton 码体素密度直方图（$O(N)$），按需用 `kiddo` k-d 树计算 $k=16$ 近邻平均距离 $\bar{d}_k$。
  - **SH 阶数与能量比**：统计激活阶数 $L \in \{0..3\}$、DC 亮度分布及高阶视角相关能量比 $\rho_{\text{HO}} = \frac{\sum_{l\ge 1}\|c_l\|^2}{\|c_0\|^2 + \sum_{l\ge 1}\|c_l\|^2}$（直接指导是否可安全降阶压缩）。

### 2.2 空间与属性选区裁剪

- **统一谓词表达式**：支持空间原语（AABB / OBB / Sphere / Cylinder / 多平面半空间 / 任意闭合参考 Mesh GWN 内外判定）与属性谓词（`opacity`, `scale_max`, `anisotropy`, `density_knn`, `sh_ho_ratio`, `hsv`, `component_id` 及分位数语法 `> p99`）的布尔组合（`AND / OR / NOT`）及软羽化权重 $w_i \in [0, 1]$。
- **抗切面毛刺裁剪（`soft_clip` vs `hard_delete`）**：
  - `hard_delete`：按中心 $\boldsymbol{\mu}_i$ 直接剔除；
  - `soft_clip`（默认推荐用于平面/包围盒精裁）：当高斯中心位于保留区内、但其 $3\sigma$ 椭球穿出裁剪边界超过阈值时，沿裁剪面外法向压缩外溢轴尺度或按越界比例平滑衰减 $\alpha$，彻底消除硬裁剪断面上的“半截漂浮椭球毛刺”。

### 2.3 漂浮物与低质量高斯清理

采用 **确定性硬过滤 + 多信号联合漂浮评分** 两阶段策略（支持先输出选区预览再执行删除）：
1. **阶段 A（零误伤硬异常）**：清除 `NaN/Inf`、极低不透明度（默认 $\alpha < 0.005$）、极端退化尺度。
2. **阶段 B（多信号漂浮物识别）**：
   - **kNN 统计离群（SOR）**：$\bar{d}_{16}(i) > \mu_d + \lambda\sigma_d$（默认 $\lambda = 2.5$）；
   - **自适应体素连通岛过滤**：以 $4\times\text{median}(\bar{d}_{16})$ 为体素步长做 26-邻域连通分量，标记点数占比 $< 0.5\%$ 且偏离主质心包络的悬浮雾团（对空中漂浮云团与相机近端鬼影最有效，复杂度 $O(N)$）；
   - **大饼/针状伪影规则**：标记 `opacity < 0.08 && scale_max > p98`（薄雾遮挡饼）及 `anisotropy > 50 && scale_max > p99.5`（飞线针刺）；
   - **视角贡献死点清理（有相机列表时）**：单遍前向光栅化统计各高斯最大像素贡献 $\max_{v,p}(T_{v,p}\alpha_{v,p}) < 1/255$，精准剔除被完全遮挡的内部死点。

### 2.4 剪枝与压缩（Pruning & Compression）

区分**数量剪枝（减 $N$）**与**编码压缩（减 Bytes/Splat）**：
- **P0 多视角虚拟重要性剪枝（Multi-View Synthetic Importance Pruning）**：
  - 针对无原始训练图/相机的已有 `.ply/.spz` 资产，在场景包围球自动生成 24–42 个 Fibonacci 均匀覆盖视角（室内场景支持内向外环视），通过 `wgpu` 离屏前向光栅化单遍累计每个高斯的**透射加权屏幕有效面积贡献**（借鉴 LightGaussian / PUP-3DGS 思想，洁净室实现）：
    $$I_i = V_i^{\beta} \sum_{v=1}^{M} \sum_{p \in \Omega_i(v)} T_i(p)\,\alpha_i(p), \qquad \beta \in [0, 0.1]$$
  - 按 $I_i$ 排序裁剪至 `target_ratio` 或 `target_count`。提供极速无渲染降级模式（`mode="proxy"`：$\alpha_i \cdot (s_1 s_2) / \bar{d}_k$，耗时 `< 15 ms`）。
- **P1 局部矩匹配合并（Moment-Matching Merging）**：对空间邻近、色彩与法向一致的小高斯做不透明度加权矩匹配合并（$\boldsymbol{\mu} = \sum \tilde{w}_k \boldsymbol{\mu}_k,\ \Sigma = \sum \tilde{w}_k (\Sigma_k + \Delta\boldsymbol{\mu}_k \Delta\boldsymbol{\mu}_k^T)$），在 50%–70% 高剪枝率下显著优于纯删除。
- **压缩与格式支持**：
  - **SH 降阶**：支持全局或按 $\rho_{\text{HO}}$ 分层截断 $L=3 \to 1/0$（单高斯 59 floats → 14 floats，直省 76% 内存）；
  - **P0 必选格式**：标准 `.ply`（f32/f16）+ **Niantic `.spz`（MIT 协议，~10× 压缩、视觉近无损）**；
  - **P1 扩展格式**：**PlayCanvas `.sog` / SOGS（MIT 协议，~20× 压缩，适合 Web 分发）**。

### 2.5 属性与颜色编辑

所有编辑均受连续选区权重 $w_i \in [0,1]$ 平滑调制，确保过渡区无硬边断层：
- **线性色彩变换（白平衡 / 曝光 / 饱和度矩阵 $M_{3\times 3}$）**：由于 $C(\mathbf{d}) = C_0 \mathbf{c}_0 + \sum_{l\ge 1} Y_l(\mathbf{d})\mathbf{c}_l + \mathbf{0.5}$，**必须对 DC 与全部高阶 SH 同步左乘 $M$**，并将偏置变化折算进 DC：
  $$\mathbf{c}_0' = M\mathbf{c}_0 + \frac{(M - I)\mathbf{0.5}}{C_0}, \qquad \mathbf{c}_l' = M\mathbf{c}_l\ (l \ge 1)$$
  杜绝只改 DC 导致的高光偏色。
- **非线性调色（Gamma / Contrast）**：在 DC 线性基色空间计算变化后，按局部一阶导数缩放高阶 SH 系数，避免高光溢色或发灰。
- **透明度与尺度**：透明度在 $\alpha \in (10^{-4}, 1-10^{-4})$ 物理空间缩放后再 `logit` 回写；尺度在 $\log s$ 空间偏移并施加 3D Mip-Splatting 风格的最小尺度下界保护，防止极端缩小时混叠闪烁。

### 2.6 导出回读一致性度量（Round-trip Fidelity Contract）

| 指标维度 | 指标键名 | 定义与推荐默认 `assert` 门槛 |
|---|---|---|
| **参数空间**（无剪枝编解码） | `pos_rmse_rel`, `pos_max_err`, `scale_log_mae`, `quat_angle_p95_deg`, `opacity_mae`, `sh_dc_rmse` | SPZ 量化回读：`pos_rmse_rel <= 1e-4`、`quat_angle_p95_deg <= 1.0°` |
| **渲染空间**（多视角端到端，剪枝/压缩/清理通用） | `rt_psnr_db_mean`, `rt_psnr_db_min`, `rt_ssim_mean`, `rt_l1_max`, `rt_alpha_iou` | 固定确定性 14 视角（6 轴正交 + 8 卦限，`512×512` 固定背景）；推荐验收线：SPZ 回读 `rt_psnr_db_mean >= 42 dB`，常规清理 `>= 35 dB` 且 `rt_alpha_iou >= 0.99` |

---

## 3. 局部变形与 Mesh + 3DGS 统一/联动变形算法

核心架构原则：**解耦“空间变形场生成 $\Phi(\mathbf{x})$”与“资产载体的一阶微分前推（Differential Push-forward）”**，使同一套选区与手柄操作可无差别作用于纯 Mesh、纯 3DGS 以及 Mesh+3DGS 混合场景。

### 3.1 统一空间/属性选区与软衰减场

统一抽象为连续权重场 $w(\mathbf{x}) \in [0, 1]$，严格划分为三区：
- **Handle 活跃区（$w = 1$）**：直接施加刚体/仿射/位移控制；
- **Transition 过渡区（$0 < w < 1$）**：使用 $C^2$ 紧支集核（Wendland $C^2$: $(1-r)^4(4r+1)$ 或 Cubic Hermite）平滑衰减；Mesh 表面优先采用 **测地热方法（Geodesic Heat Method，Crane et al. 2013）** 计算衰减距离，防止欧氏球跨越手指/狭缝误带动对侧表面；
- **Fixed 固定锚定区（$w = 0$）**：位移与旋转严格锁定为零。

### 3.2 局部变形与联动算法选型矩阵

| 变形引擎 | 适用模态 | 数学与工程优势 | 优先级 |
|---|---|---|---|
| **3D Lattice（三次 B-Spline FFD）** | Mesh / 3DGS / 混合 | 闭合解析 $\Phi(\mathbf{x})$ 与精确雅可比 $J(\mathbf{x})$；$O(N)$ 极速（1M 高斯 `< 5 ms`）；紧支集外精确零漂移 | **P0** |
| **Compact-Support RBF（Wendland $C^2$ + 线性多项式）** | Mesh / 3DGS / 混合 | 无拓扑依赖；稀疏手柄（$K \le 512$）求解 $< 1\text{ ms}$；闭合解析 $J(\mathbf{x})$；天然支持选区掩码隔离 | **P0** |
| **ARAP（As-Rigid-As-Possible，Sorkine & Alexa 2007）** | Mesh 本体 / Proxy Mesh | 局部保形刚性最强；余切 Laplacian 稀疏矩阵用 `faer` Cholesky 预分解一次，迭代仅回代，极适合局部肢体/零件塑形 | **P0** |
| **Proxy Mesh 绑定（三角面局部标架 / Frosting 棱柱壳）** | **Mesh + 3DGS 深度联动主力** | 先对 Mesh 执行 ARAP/编辑，再把附着其上的 3DGS 按最近面重心坐标 + 局部标架法向偏移同步驱动，彻底避免壳肉分离与撕裂（借鉴 GaussianAvatars / SuGaR / GaussianFrosting） | **P0（三角面标架）/ P1（棱柱壳）** |
| **Green Coordinates Cage（Lipman et al. 2008）** | 高密 Mesh + 百万 3DGS 粗笼联动 | 准共形保角性极佳，自动维持 3DGS 局部旋转与各向同性缩放比例，无过度剪切 | **P1** |

### 3.3 3DGS 参数的精确微分更新数学模型

设变形场为 $\mathbf{x}' = \Phi(\mathbf{x})$，高斯中心 $\boldsymbol{\mu}_i$ 处的局部变形梯度（雅可比矩阵）为 $F_i = \left.\frac{\partial \Phi}{\partial \mathbf{x}}\right|_{\boldsymbol{\mu}_i} \in \mathbb{R}^{3\times 3}$：
- **解析变形场（Lattice / RBF / Cage）**：直接求解析偏导得 $F_i$（无有限差分截断误差）。
- **软选区掩码调制（$\Phi_{\text{masked}}(\mathbf{x}) = \mathbf{x} + w(\mathbf{x})\mathbf{u}(\mathbf{x})$）**：**必须使用完整乘积求导公式**：
  $$F_i = I + w(\boldsymbol{\mu}_i)\,\nabla\mathbf{u}(\boldsymbol{\mu}_i) + \mathbf{u}(\boldsymbol{\mu}_i)\,\nabla w(\boldsymbol{\mu}_i)^T$$
  （遗漏 $\mathbf{u}\,\nabla w^T$ 会导致过渡区切变失配与接缝撕裂。）
- **Proxy Mesh 绑定**：对绑定三角形 $T=(\mathbf{v}_0,\mathbf{v}_1,\mathbf{v}_2) \to T'=(\mathbf{v}_0',\mathbf{v}_1',\mathbf{v}_2')$，取切空间基底 $E = [\mathbf{e}_1, \mathbf{e}_2, \mathbf{n}]$ 与 $E' = [\mathbf{e}_1', \mathbf{e}_2', \bar{s}\,\mathbf{n}']$（其中 $\bar{s} = \sqrt{\text{Area}(T')/\text{Area}(T)}$ 保持厚度等比），得局部变形梯度 $F_T = E' E^{-1}$（跨邻面平滑时取绑定顶点加权平均）。

基于 $F_i$，逐项精确更新高斯参数：

1. **位置更新**：
   $$\boldsymbol{\mu}_i' = \Phi(\boldsymbol{\mu}_i) \quad \text{（Proxy 绑定：}\boldsymbol{\mu}_i' = \sum_{k=0}^2 b_k \mathbf{v}_k' + \bar{s}\,h_i \mathbf{n}'\text{）}$$

2. **协方差、尺度与四元数旋转更新（直接 $3\times 3$ SVD 法，防条件数平方崩塌）**：
   原协方差 $\Sigma_i = R_i S_i S_i^T R_i^T$ 在一阶局部仿射下变换为：
   $$\Sigma_i' = F_i \Sigma_i F_i^T = (F_i R_i S_i)(F_i R_i S_i)^T$$
   **严禁直接构造 $\Sigma_i'$ 做特征分解**（薄盘高斯条件数达 $10^6$，平方后在 `f32` 下彻底丢失最小轴）。正确做法是直接对矩阵 $M_i = F_i R_i S_i$ 执行 **$3\times 3$ SVD**：
   $$M_i = U_i \Lambda_i V_i^T$$
   若 $\det(U_i) < 0$，将 $U_i$ 第 3 列（对应最小奇异值）取反以保证 $U_i \in SO(3)$ 无镜像反射。由此直接得到精确等价的参数回写：
   $$\mathbf{q}_i' = \text{Quat}(U_i), \qquad \mathbf{s}_i' = \text{clamp}(\text{diag}(\Lambda_i), s_{\min}, s_{\max})$$
   该公式天然完整吸收旋转、非均匀拉伸与剪切，且精确还原 $\Sigma_i'$。

3. **SH 球谐系数精确旋转（极分解局部旋转 + 实 Wigner-$D$ 矩阵）**：
   - **为什么不用 $U_i R_i^T$ 旋转 SH？** 当高斯近各向同性或受剪切时，协方差主轴 $U_i$ 会发生奇异跳变；正确物理旋转应由变形梯度 $F_i$ 自身的 **极分解（Polar Decomposition）** 提取：
     $$F_i = U_F \Lambda_F V_F^T \implies R_{\text{local}, i} = U_F\,\text{diag}\!\big(1, 1, \det(U_F V_F^T)\big)\,V_F^T \in SO(3)$$
   - **实球谐旋转（覆盖 3DGS $L \le 3$）**：
     - $l = 0$（DC）：旋转不变，$\mathbf{c}_0' = \mathbf{c}_0$；
     - $l = 1$（3 维，按 3DGS/Sloan 基序 $(y, z, x)$ 排列）：$D^{(1)}(R)$ 为 $3\times 3$ 置换符号旋转矩阵；
     - $l = 2$（5 维）与 $l = 3$（7 维）：基于 **Ivanic & Ruedenberg (1996)** 实球谐递推展开为纯多项式解析内核（每高斯仅需 $3\times(9+25+49)=249$ 次 FMA，无复数/三角函数开销），逐 RGB 通道计算：
       $$\mathbf{c}_l' = D^{(l)}(R_{\text{local}, i})\,\mathbf{c}_l, \quad l \in \{1, 2, 3\}$$
   - **强制闭环单测**：对任意含 $L=3$ 高光场景施加随机刚体旋转 $R$ 并同步旋转相机，要求渲染像素差异满足 `PSNR > 55 dB` 且 `L_inf < 1e-4`，以此一次性锁死基函数符号（Condon-Shortley 相位）与通道顺序。

4. **大拉伸密度补偿（P1 可选）**：当局部拉伸超过阈值（如 $\sigma_{\max}(F_i) > 1.8$）时，可选沿最大拉伸主轴将高斯一分为二（半尺度、中心偏移 $\pm 0.5 s_{\max}\mathbf{u}_{\max}$），防止表面变稀疏露底。

### 3.4 固定区域容差与防折叠自检指标

每次变形随 Delta 返回，严格模式下任一红线超标即自动事务回滚：

| 指标键名 | 定义 | 严格模式默认门禁 |
|---|---|---|
| `fixed_region_max_drift` | $\max_{i \in \text{Fixed}} \|\mathbf{x}_i' - \mathbf{x}_i\|_2$（Mesh 顶点与 3DGS 同步校验） | `0.0`（硬归零）或 $\le 10^{-6}\cdot\text{diag}$ |
| `jacobian_det_min` | $\min_{i \in \text{Active}} \det(F_i)$ | `> 0.05`（$\le 0$ 表示**空间折叠 Foldover**，硬拒回滚） |
| `jacobian_det_neg_count` | $\det(F_i) \le 0$ 计数 | `== 0` |
| `max_stretch_ratio` | $\max_i \sigma_{\max}(F_i)/\max(\sigma_{\min}(F_i), 10^{-6})$ | Warning `> 5.0`，Strict Reject `> 10.0` |
| `mesh_flipped_faces` | 变形后局部法向翻转面数 | `== 0` |
| `mesh_delta_self_intersections` | 选区+过渡区一环新增自相交对数 | `== 0` |
| `gs_scale_anomaly_delta` | 变形后新增异常尺度/针状高斯数 | `== 0` |
| `coupling_max_gap` | 联动变形后绑定高斯距 Proxy 面偏移误差 | $\le 10^{-4}\cdot\text{diag}$ |

---

## 4. 面向 Agent 的诊断渲染算法策略

面向 VLM/Agent 的渲染目标不是照片级电影渲染，而是**以最低视觉 Token 成本提供最高信噪比的几何与属性缺陷暴露**。

### 4.1 Mesh 离屏诊断模式

| 模式 | 渲染策略 | 核心诊断用途 |
|---|---|---|
| `shaded` / `clay` | 三点漫反射 + 半球环境光 + 屏幕空间法向微调（去阴影遮挡）；`clay` 剥离贴图 | 审视整体造型、曲面光顺度与凹凸瑕疵 |
| `flat` | 逐面平坦法向 + **背面高饱和警示红（`#FF2D55`）** | 一眼暴露法向翻转、Voxel 阶梯折痕与三角面锯齿 |
| `wire` / `shaded_wire` | 重心坐标抗锯齿线框 + **语义边着色**（普通灰、边界蓝、UV Seam 橙、锐边青、**非流形/自相交高亮红加粗**） | 验收减面密度分布、重网格流向、UV seam 完整性与拓扑病灶 |
| `section` | 任意剖切平面 2D 矢量/栅格剖面（标注外轮廓、内部自相交红环与最小壁厚标尺） | 检查空腔、嵌套穿模与薄壁厚度 |

- **双通道执行**：$\le 500\text{K}$ 面轻量 Mesh 诊断支持 **纯 Rust CPU 瓦片光栅化器**（零 GPU 依赖，适配无头服务器/CI，`5–25 ms`）；大规模 Mesh 与混合渲染统一走 **`wgpu` 无头离屏后端**。

### 4.2 3DGS 与 Mesh+3DGS 混合离屏诊断模式

- **前向光栅化内核**：参考 Apache-2.0 的 `gsplat` / `brush` 瓦片光栅化流水线（`8×8` 或 `16×16` tile + 64-bit `(tile_id, depth_key, splat_id)` 稳定全序 Radix Sort + 透明度紧致椭圆 bbox + 3D Mip scale floor + `cov2d` 溢出保护），**明确修复两类已知坑**：
  1. IEEE-754 深度排序键**必须翻转符号位**（`depth_bits ^ 0x8000_0000`），避免大视角负深度错序；
  2. 强制剔除退化 `clipped_AABB <= 1e-3` 的极微投影，并同步输出 `expected_depth` 支撑混合深度合成。
- **4 种诊断视图**：
  1. `color`：标准 RGB，默认支持高对比中灰 / 棋盘格 / 淡洋红背景切换，快速暴露伪装在纯白/纯黑背景中的漂浮物；
  2. `selection`：非选区降饱和度半透明灰显，选区按 $w_i \in [0,1]$ 蓝→黄→红热力着色，Handle 锚点高亮白青色，供变形/裁剪前零误伤确认；
  3. `heatmap`：将 `scale_max`、`anisotropy`、`opacity`、`density_knn`、`overdraw`（像素叠加层数）或 `jacobian_det` 映射为 Turbo/Viridis 色带，画面角落嵌入 Min/P50/P99 图例数值条；
  4. `hybrid`（Mesh+3DGS 深度混合预览）：**两阶段精确合成**——Pass 1 光栅化 Mesh 得 `MeshColor + MeshDepth`；Pass 2 渲染 3DGS 时以 `MeshDepth` 做深度早停遮挡测试，最终按 $C_{\text{out}} = C_{\text{gs}} + T_{\text{final}} C_{\text{mesh}}$ 精确合成，同时支持 `xray_mesh` 半透明线框透视检视 Proxy 贴合度。

### 4.3 最小充分视觉表征策略（Agent Token 预算控制）

1. **常规验收 1 图流**：默认输出 **`quad` 2×2 四联图（总 `1024×1024`，单格 `512×512`）**——`iso + front + side + top` 或 `before | after | diff_5x | selection` 对照四联图，单图完成多视角与差分核验。
2. **局部编辑自动聚焦（`focus_selection`）**：存在活跃选区时自动框选选区 AABB 外扩 `1.6×`，沿选区主法向渲染正视 + 左右 $45^\circ$ 三联图（`1536×512`），避免全局缩略图漏看局部尖刺或接缝。
3. **视觉 Diff 模式（`diff`）**：$|I_{\text{after}} - I_{\text{before}}| \times 5$ 伪彩叠加，让 VLM 秒级定位非预期漂移与局部破面。

---

## 5. 复杂度、精度边界、开源合规清单与跨团队接口约束

### 5.1 性能与数值精度边界

- **数值精度**：Mesh 几何度量、QEM 累加、Shewchuk 谓词、ARAP 稀疏求解内部全 **`f64`**；GPU 光栅化与 3DGS 存储为 `f32`（配合 `origin_shift: [f64; 3]` 中心平移保大场景精度）。
- **规模目标**：
  - **Mesh**：P0 交互级目标 $\le 500\text{K}$ 面（诊断 `< 20 ms`，局部变形/减面 `< 200 ms`），支持至 `2M` 面；
  - **3DGS**：P0 交互级目标 $\le 2\text{M}$ 高斯（统计/选区 `< 20 ms`，变形 `< 50 ms`，`512²` 离屏渲染 `< 30 ms`），支持至 `5M` 高斯。
- **确定性**：CPU 并行归约采用固定分块顺序；GPU 排序使用 `(tile_id, depth_key, splat_id)` 唯一决胜键，保障同输入零抖动，确保回读 PSNR 可复现。

### 5.2 开源参考与依赖清单（许可合规审计）

| 能力模块 | 推荐参考 / Crate | 协议 | 使用方式 | 优先级 |
|---|---|---|---|---|
| 精确几何谓词（`orient2d/3d`） | `robust`（Rust，Shewchuk） | Public Domain / Unlicense | 直接引入 | **P0** |
| BVH / 射线 / 最近点查询 | `parry3d`（或自研扁平 LBVH） | Apache-2.0 | 直接引入/参考 | **P0** |
| 稠密/稀疏线性代数（ARAP/RBF/SVD） | `faer` + `glam` | MIT / MIT OR Apache-2.0 | 直接引入 | **P0** |
| 保属性 QEM 减面 | `meshoptimizer` / `meshopt` | MIT / MIT OR Apache-2.0 | 参考或绑定 | **P0** |
| Half-Edge / Isotropic Remesh / Hole Fill / 曲率 | `pmp-library` / `geometry-central` / `OpenMesh >= 7` | MIT / MIT / BSD-3-Clause | 仅参考算法，纯 Rust 实现 | **P0** |
| 3DGS kNN 与空间索引 | `kiddo` / `rstar` | MIT / MIT OR Apache-2.0 | 直接引入 | **P0** |
| 3DGS 离屏光栅化 / Mip / 剪枝 | `ArthurBrussee/brush`、`nerfstudio-project/gsplat` | Apache-2.0 / Apache-2.0 | 算法参考与 WGSL 洁净室实现 | **P0** |
| 3DGS 压缩编解码 | `nianticlabs/spz`、`playcanvas/supersplat` | MIT / MIT | 按规范纯 Rust 实现 | **P0 (SPZ) / P1 (SOGS)** |
| 拓扑重建后 UV 重展 | `xatlas` | MIT | 独立模块/可选绑定 | **P1** |
| 精确布尔与 SDF 体素重网格 | `elalish/manifold`、`OpenVDB` | Apache-2.0 / Apache-2.0 | 算法参考（Dual Contouring） | **P1** |
| **红线禁区（严禁引入）** | **Sculta (GPLv3)**、**CGAL (GPLv3)**、**Blender (GPLv2/3)**、**INRIA 原版 3DGS (Non-Commercial)**、**libigl (MPL-2.0 弱传染，不建议引入)** | **不合规/高风险** | 严禁复制源码或链接 | **红线** |

### 5.3 与 Jeff（Rust 内核/GPU）对齐的接口约束

1. **Mesh 双层列式 + CoW 数据结构**：几何位置 `positions`（`f64` 或中心平移后 `f32` + `origin_shift`）与角点属性表 `corners{uv[], normal, tangent, mat_id}` 彻底分离，按列做 `Arc` Copy-on-Write，保证事务快照/回滚零全量拷贝并天然锁定多套 UV 与 Seam。
2. **3DGS SoA + 脏页增量上传**：列式存储 `pos / scale / quat / opacity / sh_dc / sh_rest / sel_weight`，配合脏位图增量同步 GPU 缓冲，纯调色/透明度编辑零重传几何缓冲。
3. **统一变形场 Trait 抽象**：内核暴露 `trait DeformationField { fn eval_and_jacobian(&self, p: DVec3) -> (DVec3, DMat3); }`，使 Lattice / RBF / Cage / ProxyBind 复用同一套并行 3DGS SVD + Wigner-D 更新与防折叠统计管线。
4. **稀疏求解器零 C++ 依赖**：ARAP 与 Bi-harmonic Fairing 统一基于纯 Rust `faer` 稀疏 Cholesky，并在选区/锚点不变时缓存分解因子。
5. **无头渲染后端边界**：确认 `wgpu` 覆盖 3DGS + Hybrid + 大 Mesh，同时评估 P0 是否内置纯 CPU 软件光栅化器作为无 GPU 容器环境的 Mesh 诊断兜底。

### 5.4 与 Elon（Agent 协议与回执 Schema）对齐的接口约束

1. **选区一等公民对象（`SelectionSpec`）**：统一支持空间原语、属性表达式、分位数阈值、布尔组合与软衰减（`geodesic | euclidean`），可命名复用，支持执行前先看 `selection` 预览或读取计数/包围盒。
2. **Delta-first 分层回执 Schema**：冻结默认热路径返回字段（Mesh 拓扑/质量/UV 翻转；3DGS 计数/直方图/异常计数）与按需慢路径字段（`self_intersection`, `thin_wall`, `hausdorff`, `rt_psnr`），确保常规编辑毫秒级回执。
3. **严格模式门禁分级**：明确区分 **Hard Reject 自动回滚**（`non_manifold_delta > 0`, `jacobian_det_min <= 0`, `fixed_region_max_drift > eps`, `NaN/Inf`, `inverted_uv_delta > 0`）与 **Soft Warning**（`max_stretch_ratio > 5.0`），并支持管道内联 `assert(...)`。
4. **安全默认参数契约**：`remesh` 默认 `mode="isotropic"`（保特征/保 UV）；`crop` 默认暴露 `mode="soft_clip"|"hard_delete"`；`deform` 默认 `preserve_sh=true, allow_foldover=false, fixed_tol=1e-6`。
5. **诊断渲染紧凑参数枚举**：统一 `mode`（`shaded|clay|flat|wire|section|color|selection|heatmap|hybrid|diff`）、`view`（`quad|focus_selection|iso|...`）、`bg`（`gray|checker|magenta`）及热力图图例元数据结构。

### 5.5 待群主拍板的 5 项决策点

1. **默认规范坐标系**：建议拍板内核统一 **glTF 右手系（`+Y up`）+ 米制**，导入保留源变换元数据、导出默认还原原坐标系。
2. **P0 变形能力边界**：建议 P0 落地 **Lattice (B-Spline FFD) + Wendland $C^2$ RBF（通用/联动）+ ARAP（Mesh 主力）+ 三角面局部标架 Proxy 绑定**；将 **Green Coordinates Cage** 与 **大拉伸高斯自适应分裂** 排入 P1。
3. **无 GPU 环境诊断渲染支持**：确认 P0 是否为纯 Mesh 诊断（`flat/wire/section`）内置轻量纯 CPU 光栅化兜底，3DGS 离屏渲染默认要求 `wgpu`（CPU 低分辨降级放 P1）。
4. **3DGS 压缩格式优先级**：建议 P0 必做 **`.ply` + `.spz`（MIT，~10× 压缩）**，将 **`.sog`（SOGS，~20×）** 排入 P1。
5. **脏 Mesh 修复默认策略**：确认默认坚持“保守局部修复 + 保 UV，不静默破坏拓扑”，仅当 Agent 显式指定 `mode="remesh_outer_hull"` 时才执行 SDF/Dual Contouring 重建并标记重展 UV。
