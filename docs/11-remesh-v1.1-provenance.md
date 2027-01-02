# Energon v1.1 Remesh Clean-Room Provenance 与许可证台账

状态为 `v1.1-M0` 收官台账，登记基线为 `fb38326e85af980bfc9d914d50d6e0298c0ce81a`。本台账只记录公开论文中的数学对象、输入输出契约和工程审计结果。它不引入 Rust 依赖，也不授权复制任何第三方实现。

本文是 [v1.1 Remesh RFC](10-remesh-v1.1-rfc.md) 第 8、9 节的可复核登记册。RFC 的接口、FeatureGraph、事务、质量证书、哈希、预算和导出契约优先于本文的摘要。本文的四范围报告对应当前基线的 `Cargo.lock`，候选版本和依赖版本在准入前必须重新审计。

## 目录

- [登记范围与证据规则](#登记范围与证据规则)
- [公开论文登记](#公开论文登记)
- [共同数学对象与边界条件](#共同数学对象与边界条件)
- [Botsch–Kobbelt 局部增量等向重网格](#botschkobbelt-局部增量等向重网格)
- [QuadWild 的公开算法契约](#quadwild-的公开算法契约)
- [Bi-MDF 双向图最小偏差流](#bi-mdf-双向图最小偏差流)
- [全局最优流与二级字典序 tie-break](#全局最优流与二级字典序-tie-break)
- [Clean-room Rust 实现规范](#clean-room-rust-实现规范)
- [Hard Denylist](#hard-denylist)
- [纯 Rust 稀疏线性代数候选准入](#纯-rust-稀疏线性代数候选准入)
- [Cargo.lock 许可证基准快照](#cargolock-许可证基准快照)
- [复核命令与审查清单](#复核命令与审查清单)

## 登记范围与证据规则

本台账覆盖三类公开算法论文、四类边界约束、clean-room 交接、禁用依赖、三个纯 Rust 稀疏线性代数候选，以及当前锁文件的全传递依赖审计。每条结论必须能由以下证据之一复核。

1. 公开论文或出版方页面的书目信息、公式和算法定义。
2. [10-remesh-v1.1-rfc.md](10-remesh-v1.1-rfc.md) 已冻结的接口和不变量。
3. 当前仓库中的 `Cargo.lock`、策略 JSON、审计脚本和单测输出。
4. 由实现者独立生成的输入、输出、失败样本和摘要哈希。

任何来源不确定、版本未核实、许可证未核实或实现来源无法证明的项都不得进入主线或 release artifact。本文不把来源不确定性表示为质量证书的 `unchecked`，它属于工程准入失败。

## 公开论文登记

### Botsch–Kobbelt

- Mario Botsch and Leif Kobbelt, “A Remeshing Approach to Multiresolution Modeling,” *Symposium on Geometry Processing 2004*, pages 189–196, 2004.
- Eurographics DOI 页面：[10.2312/SGP/SGP04/189-196](https://doi.org/10.2312/SGP/SGP04/189-196)。
- ACM 书目 DOI：[10.1145/1057432.1057457](https://doi.org/10.1145/1057432.1057457)。
- 本项目登记范围是局部增量等向重网格的独立工程契约。论文中的多分辨率建模上下文不能被解释为 Energon 已实现的全部多分辨率功能。

### QuadWild

- Nico Pietroni, Stefano Nuvoli, Thomas Alderighi, Paolo Cignoni, and Marco Tarini, “Reliable Feature-Line Driven Quad-Remeshing,” *ACM Transactions on Graphics*, 40(4), SIGGRAPH 2021, Article 155.
- DOI：[10.1145/3450626.3459941](https://doi.org/10.1145/3450626.3459941)。
- 本项目只登记公开论文中的 feature-line、4-RoSy cross-field、patch layout 和纯四边形 tessellation 契约。论文作者的参考实现及其依赖不属于 Energon 的实现来源。

### Bi-MDF

- Martin Heistermann, Jethro Warnett, and David Bommes, “Min-Deviation-Flow in Bi-directed Graphs for T-Mesh Quantization,” *ACM Transactions on Graphics*, 42(4), SIGGRAPH 2023, 25 pages.
- DOI：[10.1145/3592437](https://doi.org/10.1145/3592437)。
- 本项目登记双向图中的最小偏差流建模、非负整数长度、patch consistency 和确定性求解结果契约。Bi-MDF 相关参考代码、`quadwild-bimdf` 代码和任何 GPL-3.0 代码均在 [Hard Denylist](#hard-denylist) 中拒绝。

## 共同数学对象与边界条件

### 变量定义表

| 符号 | 定义 | 约束或来源 |
| --- | --- | --- |
| \(M=(V,E,F)\) | 输入三角网格，分别为顶点、边和面集合 | 由 `TriangleMesh` 提供，拓扑先验收 RFC 的 preflight |
| \(p_i\in\mathbb{R}^3\) | 顶点 \(i\) 的规范米制位置 | 必须经过 `CoordinateFrame` 变换，不能混用源坐标 |
| \(e_{ij}\) | 连接顶点 \(i,j\) 的边 | 记录边界、锐边、UV 缝、材质缝和修复隔离位 |
| \(\ell_{ij}=\lVert p_i-p_j\rVert\) | 欧氏边长 | 仅作为局部几何量，投影后重新计算 |
| \(h>0\) | 请求的目标边长 | 对应 RFC 的 `target_m`，必须有限且为正 |
| \(A_i\) | 顶点的 Voronoi 或等价局部面积权重 | 用于面积均衡和离散算子权重，具体离散化需在实现报告中固定 |
| \(X_f\) | 面 \(f\) 上的 4-RoSy cross-field | 四个方向按 90° 旋转等价，必须与 feature-line 对齐 |
| \(P_k\) | patch \(k\) 的有向边界或 path 集合 | 由 layout 产生，feature-line 必须成为 patch 边界 |
| \(e_i(P_k)\) | patch 某一侧的整数边数 | 用于 patch tessellation 约束，按边界方向规范排序 |
| \(G=(N,A)\) | Bi-MDF 的双向图 | 节点表示 patch 对向侧，弧表示可传递的长度调整 |
| \(x_a\in\mathbb{N}_0\) | 弧或 T-mesh 边上的非负整数长度 | 必须满足 \(L_a\le x_a\le U_a\) 及 patch consistency |
| \(L_a,U_a\) | 弧 \(a\) 的整型下界和上界 | \(L_a\in\mathbb{N}_0\)，\(U_a\in\mathbb{N}_0\cup\{+\infty\}\)，且 \(0\le L_a\le U_a\) |
| \(\ell_a\in\mathbb{R}_{\ge 0}\) | 弧 \(a\) 的实数目标长度 | 由几何长度和目标四边形边长得到 |
| \(k_a=\lfloor\ell_a\rfloor\) | 目标长度 \(\ell_a\) 的唯一基准下取整 | \(k_a\in\mathbb{N}_0\) |
| \(f_a=\ell_a-k_a\) | 目标长度的小数残差 | \(f_a\in[0,1)\)，不做舍入 |
| \(u_a\) | 跨越基准下取整点的二元变量 | \(u_a\in\{0,1\}\) |
| \(y_a^+\) | 超过 \(k_a+1\) 后的非负增量 | \(y_a^+\in\mathbb{N}_0\) |
| \(x_a^-\) | 低于 \(k_a\) 的非负减量 | \(x_a^-\in\{0,\ldots,k_a\}\)，保证 \(x_a\in\mathbb{N}_0\) |
| \(b_n\) | 节点 \(n\) 的固定整数右端项 | \(b_n\in\mathbb{Z}\)，正值代表净流入需求，负值代表净流出供给 |
| \(v_i(a),\sigma_i(a)\) | 弧 \(a\) 的第 \(i\) 个端点及其入射方向符号 | \(v_i(a)\in N\)，\(\sigma_i(a)\in\{+1,-1\}\)，正号为正端点/流入，负号为负端点/流出 |
| \(Q=(V_Q,E_Q,F_Q)\) | 输出纯四边形网格 | 每个面有四个角，保留 lineage 和属性隔离 |
| \(L_Q\) | 输出 lineage | 每个 quad 记录源三角形 ID、源 revision 和选择来源 |
| \(H_X\) | FeatureGraph 或选择 provenance hash | 采用 RFC 的版本前缀和规范字节序列 |

### 统一边界条件

以下条件在三种算法的 preflight、候选生成、求解和提交阶段都必须保持。

- **尖锐特征边**属于 `SharpEdge`，只能作为 patch 或操作边界，不能被平滑、翻转、塌缩或跨越。
- **开口边界**属于 `Boundary`，输出必须保留边界环的方向、连通性和闭合状态。开口边界不能被当作可填充内部孔洞。
- **材质接缝和 UV 接缝**分别属于 `MaterialSeam` 与 `UvSeam`。任何合并顶点、重建角点或 quad 配对不得跨缝合并属性域。
- **修复边和 user mark**属于高优先级隔离。`USER_MARK` 永远不得被 `preserve_features=false` 关闭，触碰不同 mark 的候选必须整项拒绝。
- **拓扑不变量**包括面绕序、非流形拒绝、退化面拒绝、重复面检测、连通分量和 lineage 可追溯性。输出失败时 source root、scene revision、history head 和外部文件保持不变。
- **确定性**要求输入 canonical ordering、候选排序、整数求解结果、face 顺序、哈希和错误回执在相同输入下逐字节一致。
- **坐标和单位**必须由 `FrozenReference` 固定。缺少单位、不可逆变换、非有限坐标或未绑定到 source revision 的数据不得进入求解。

## Botsch–Kobbelt 局部增量等向重网格

### 登记的算法对象

Energon 将该公开方法登记为局部增量操作序列的数学契约。每轮以当前候选边长 \(\ell_{ij}\) 和目标边长 \(h\) 为输入，按稳定排序处理以下操作。

1. **长边分裂**。当 \(\ell_{ij}\) 超过冻结阈值时，在边上生成新点，沿局部表面投影并继承两侧面属性域。
2. **短边塌缩**。仅当塌缩不跨越 FeatureGraph 硬边、不改变材质或 UV 域、不产生非流形或退化面时执行。
3. **度均衡边翻转**。只在局部拓扑仍为二流形、不会跨越隔离边且 canonical tie-break 选中时执行。
4. **切向平滑与表面投影**。自由顶点先按局部切向方向更新，再投影回当前参考表面。锐边顶点投影到对应特征折线，边界顶点留在边界曲线或边界折线上。
5. **轮次结束检查**。执行非流形、退化、重复面、绕序、自交、边界和属性缝检查。达到 RFC 的轮数、预算或质量条件后停止。

局部操作的候选优先级必须由 `(operation_rank, edge_id, vertex_id, source_revision)` 固定。操作失败返回确定性错误证据，不能换用随机顺序继续。

### 数学约束

局部长度误差记录为 \(r_{ij}=\ell_{ij}/h\)。实现可以用离散阈值表达分裂、塌缩和翻转策略，但必须在准入报告中声明阈值，并证明同一输入的操作顺序稳定。顶点局部面积均衡以 \(A_i\) 记录，任何使用 cotangent 或 Laplacian 权重的模块必须把权重生成版本绑定进 provenance hash。

该登记不授权复制论文、示例代码或第三方实现中的内部布局。只允许依据公开公式、本文变量表、RFC 的数据契约和独立测试向量实现。

## QuadWild 的公开算法契约

### cross-field 与 patch layout

对每个三角面 \(f\)，`X_f` 是四重旋转对称的切向方向集合。与 feature-line 相邻的面先分割或标记，使至少一个 field direction 与对应 feature-line 对齐。其余面通过确定性传播或等价的公开数学方法获得 field 值，不能把第三方实现的内部缓存、符号名或 hash 当作 Energon 契约。

layout 由沿 `X_f` 的 paths 组成。所有 feature-line 都必须成为 path，且最终成为 patch 边界。允许非矩形 patch 和 T-junction，但每个输出 patch 必须满足 RFC 的拓扑检查，不能穿过 user mark、锐边、UV 缝或材质缝。patch 边界按面 ID、边 ID 和方向规范排序。

### patch tessellation

对 patch \(P_k\)，令其有向侧边数为 \(e_0,\ldots,e_{n-1}\)。实现必须保存每个侧边的路径来源、方向和整数长度。对于常见的三至六侧 patch，公开论文给出的有效性约束作为独立测试向量登记。

- 三侧 patch：\(e_i\le e_{i+1}+e_{i+2}\)。
- 四侧 patch：\(e_i=e_{i+2}\)。
- 五侧 patch：\(e_i+e_{i+1}+e_{i+4}\ge e_{i+2}+e_{i+3}\)。
- 六侧 patch：\(e_i\le e_{i+2}+e_{i+4}\)。

下标按 patch 边界的环形顺序取模。若 patch 不满足有效性条件，返回确定性失败或在 clean-room 规格中加入独立的合法路径，不能静默改变 feature-line 或跨越隔离边。

## Bi-MDF 双向图最小偏差流

### 图和目标函数

对每个 patch 对向侧建立节点，对可传递的 T-mesh arc 建立双向图弧。令 \(x_a\) 是弧的非负整数长度，\(\ell_a\in\mathbb{R}_{\ge0}\) 是实数目标长度。每条弧的可行域先冻结为

\[
0\le L_a\le x_a\le U_a,
\qquad L_a\in\mathbb{N}_0,
\quad U_a\in\mathbb{N}_0\cup\{+\infty\}.
\]

这里 \(U_a=+\infty\) 表示半无界上界。remesh 的典型默认下界是 \(L_a=1\)，允许零边时使用 \(L_a=0\)。最小偏差登记为

\[
\min_{x\in\mathbb{N}_0^{\mathcal A}}\sum_{a\in\mathcal A}|x_a-\ell_a|
\quad\text{subject to}\quad
L_a\le x_a\le U_a
\quad\text{and node balance}.
\]

为得到无舍入近似误差的分段线性凸目标，对每条弧定义唯一基准下取整和小数残差

\[
k_a=\lfloor\ell_a\rfloor\in\mathbb{N}_0,\qquad f_a=\ell_a-k_a\in[0,1).
\]

将任意整数长度精确分解为三段非负变量

\[
x_a=k_a+u_a+y_a^+-x_a^-,\qquad
u_a\in\{0,1\},\quad y_a^+\in\mathbb{N}_0,\quad x_a^-\in\{0,\ldots,k_a\}.
\]

对每个 \(x_a\in\mathbb{N}_0\) 取下述规范代表元时，实数绝对偏差的精确等价线性目标为。在允许全部辅助变量的线性模型中，当 \(f_a\in(0,1)\) 时，最小化该表达式会选出同一规范代表元。当 \(f_a=0\) 时，也必须在输出前按下文唯一规则归一化。

\[
\sum_{a\in\mathcal A}|x_a-\ell_a|
=\sum_{a\in\mathcal A}f_a
+\sum_{a\in\mathcal A}\bigl((1-2f_a)u_a+y_a^++x_a^-\bigr).
\]

常数项 \(\sum_a f_a\) 不影响最优解。以下规范唯一化规则冻结 oracle 输出的辅助变量代表元。对每条弧的整数流 \(x_a\in[L_a,U_a]\cap\mathbb{N}_0\)，规范映射为

- \(x_a>k_a\)：\(u_a=1\)、\(y_a^+=x_a-k_a-1\)、\(x_a^-=0\)，即 \(y_a^+>0\Rightarrow u_a=1,\ x_a^-=0\)。
- \(x_a=k_a\)：\(u_a=0\)、\(y_a^+=0\)、\(x_a^-=0\)。
- \(x_a<k_a\)：\(u_a=0\)、\(y_a^+=0\)、\(x_a^-=k_a-x_a\)，即 \(x_a^->0\Rightarrow u_a=0,\ y_a^+=0\)。

当 \(f_a\in(0,1)\) 时，\((1-2f_a)<1\)，并且
\[
-(1-2f_a)-1=-2(1-f_a)<0.
\]
因此把一个 \(y_a^+\) 单位替换为 \(u_a\) 会严格降低目标，任意非规范分解都会严格抬高目标值，最优化自动强制 \(u_a\) 先于 \(y_a^+\) 激活并使 \(x_a^-\) 与 \((u_a,y_a^+)\) 互斥。

当 \(f_a=0\)（即 \(\ell_a=k_a\in\mathbb{N}_0\)）时，\(1-2f_a=1\)，\(u_a\) 和 \(y_a^+\) 的边际斜率同为 1。对 \(x_a\ge k_a+1\)，松弛规划中的
\((u_a=0,y_a^+=d)\) 与 \((u_a=1,y_a^+=d-1)\) 还原同一 \(x_a\)，目标值均精确等于 \(|x_a-\ell_a|\)。无论 \(f_a=0\) 还是 \(f_a\in(0,1)\)，本台账只承认上面的唯一规范代表元。任何规范代表元都必须满足 \(y_a^+>0\Rightarrow u_a=1,\ x_a^-=0\) 与 \(x_a^->0\Rightarrow u_a=0,\ y_a^+=0\)。因此 \((u_a=0,y_a^+>0)\) 既不得作为 oracle 输出，也不得写入 provenance 字节流；求解器若在 \(f_a=0\) 的松弛中得到同成本的非规范分解，必须在出口按唯一映射归一化后再进行输出、比较和哈希。

当 \(f_a=0.5\) 时，\(1-2f_a=0\)，原问题中的 \(x_a=k_a\) 与 \(x_a=k_a+1\) 本身并列最优，二者的 \(|x_a-\ell_a|\) 都是 \(0.5\)。每个给定的 \(x_a\) 仍按上述规则映射到唯一的 \((u_a,y_a^+,x_a^-)\) 规范代表元。

更一般地，若偏差代价是凸分段线性函数 \(c_a(x_a)\)，则其在整数断点处的边际斜率为

\[
\Delta_a(k)=c_a(k+1)-c_a(k),\qquad
\Delta_a(k)\le\Delta_a(k+1).
\]

这些单调不减的边际斜率可以映射为单位容量的平行弧或半弧代价，从而为 E3-03 的最小图 oracle 提供确定性、无近似的离散代价表示。

### 全局最优流与二级字典序 tie-break

为冻结并列最优的原始弧流，先按 RFC 第 2.3 节的稳定排序原则为每条弧构造 `canonical arc_id`。RFC 第 2.3 节的通用 `FeatureGraph` canonical bytes 仍按其原文使用无符号小端整数编码。Bi-MDF 的 `canonical arc_id` 是一个独立的、专门用于原始无符号字节 `memcmp` 比较的规范字节串，其数值字段统一使用大端编码以保持数值序。该比较字节串不把哈希摘要当作比较键，也不把小端数值字段混入比较键。

定义 `u32_be(n)` 为固定 4 字节无符号大端整数，`u64_be(n)` 为固定 8 字节无符号大端整数，`lp32(s)=u32_be(len(s)) || s`。所有 `s` 都是原始字节串，禁止文本编码转换；节点、patch、path 和 source half-edge 字节串必须非空，长度超过 `u32` 可表示范围时拒绝。`lp32` 的长度前缀消除变长字段的前缀碰撞。定义固定 ASCII 域标签 `HE_TAG = "energon/bi-mdf-half-edge/v1"`、`ARC_TAG = "energon/bi-mdf-arc/v1"`、`HE_SOURCE_TAG = "energon/bi-mdf-source-half-edge/v1"` 和 `ARC_LINEAGE_TAG = "energon/bi-mdf-source-arc/v1"`，其字节按 UTF-8 ASCII 原样写入。`source_half_edge_bytes_i` 必须是 `HE_SOURCE_TAG || lp32(source_half_edge_payload_i)`，`source_arc_lineage_bytes` 必须是 `ARC_LINEAGE_TAG || lp32(source_arc_lineage_payload)`；两个 payload 都是上游 lineage 契约提供的非空原始身份字节串。

每个端点 \(i\in\{1,2\}\) 的 half-edge 记录分别绑定到该端点自身的字段，并按以下精确顺序编码为

\[
\begin{aligned}
\operatorname{he}_i={}&HE\_TAG
  \,||\,lp32(\operatorname{node\_stable\_id\_bytes}(v_i(a)))
  \,||\,lp32(\operatorname{patch\_id\_bytes}_i)\\
 &||\,lp32(\operatorname{path\_id\_bytes}_i)
  \,||\,lp32(\operatorname{source\_half\_edge\_bytes}_i)
  \,||\,\operatorname{sigma\_u8}(\sigma_i(a)).
\end{aligned}
\]

其中 `source_half_edge_bytes_i` 是上述固定版本标签封装的上游 lineage 稳定身份字节串；本文只允许按原始字节接收和封装，不允许实现自行改用路径、指针地址、线程顺序或平台编码推导它。记 \(H_i=\operatorname{he}_i\)，半边先保留为两个独立槽位，再按完整字节串的无符号逐字节 `memcmp` 排序为 \((\operatorname{min}_{\mathrm{lex}}(H_1,H_2),\operatorname{max}_{\mathrm{lex}}(H_1,H_2))\)。若两条半边连同 `source_half_edge_bytes_i` 在上述完整编码中完全相同，则两个槽位不可区分，输入直接拒绝为非 canonical；自环也必须保留两个槽位，禁止按节点去重。

\[
\operatorname{canonical\_arc\_id}(a)=ARC\_TAG
\,||\,lp32(\operatorname{min}_{\mathrm{lex}}(\operatorname{he}_1,\operatorname{he}_2))
\,||\,lp32(\operatorname{max}_{\mathrm{lex}}(\operatorname{he}_1,\operatorname{he}_2))
\,||\,lp32(\operatorname{source\_arc\_lineage\_bytes}).
\]

`source_arc_lineage_bytes` 是上述固定版本标签封装的非空、稳定原始 lineage 身份字节串，并整体按 `lp32` 封装。它用于区分拥有相同 \((\operatorname{min\_he},\operatorname{max\_he})\) 的平行弧。缺失 lineage、空 lineage、任意两个弧生成相同完整 `canonical arc_id` 字节串，或任意一条弧的两个 half-edge 完整字节串相同，均直接拒绝为非 canonical。所有弧按完整 `canonical arc_id` 的无符号逐字节 `memcmp` 严格全序排列
\[
a_1<a_2<\cdots<a_m.
\]

方向符号单独使用一个字节编码，
\[
\operatorname{sigma\_u8}(-1)=0x00,\qquad
\operatorname{sigma\_u8}(+1)=0x01.
\]
`0x00` 表示负端点/流出，`0x01` 表示正端点/流入，其他字节一律拒绝。因比较是无符号字节序，方向顺序唯一固定为 \(-1\ (0x00)<+1\ (0x01)\)，并与 half-edge 字节字典序一致。

弧容量的规范边界编码也固定为
\[
\operatorname{bound}(U_a)=
\begin{cases}
0x00\,||\,u64\_be(U_a),&U_a\in\mathbb{N}_0,\\
0x01,&U_a=+\infty.
\end{cases}
\]
有限上界的首字节为 `0x00`，因此任何有限上界都按无符号字节序小于 `+\infty` 的单字节 `0x01`。下界使用 `u64_be(L_a)`，并且必须满足 \(0\le L_a\le U_a\)；有限 \(U_a\) 还必须满足 \(L_a\le U_a\)。所有可行和最优流量 \(x_a\) 都是有限的非负 `u64`，不会编码为 `+\infty`。因此 \(X^*\subseteq\mathbb{N}_0^m\) 在 \(a_1<\cdots<a_m\) 的字典序下始终有良定义的唯一最小值，即使某些上界为半无界。

令
\[
\mathcal F=\left\{x\in\mathbb{N}_0^m:
L_a\le x_a\le U_a\ \text{for all }a,
\quad \sum_{a\in\mathcal A}I(n,a)x_a=b_n\ \text{for all }n\in N\right\},
\]
并定义
\[
J(x)=\sum_{a\in\mathcal A}|x_a-\ell_a|,
\qquad J^*=\min_{x\in\mathcal F}J(x),
\]
\[
X^*=\{x\in\mathcal F:J(x)=J^*\}.
\]
只要 \(X^*\ne\varnothing\)，规范唯一最优原始流冻结为
\[
x^*=\operatorname{lex\_min}_{a_1<a_2<\cdots<a_m}
(x_{a_1},x_{a_2},\ldots,x_{a_m})\quad\text{over }X^*.
\]

该最小值存在且唯一。每条弧都满足 \(x_a\ge L_a\ge0\)，所以可行流是有限维非负整数向量。即使某些 \(U_a=+\infty\)，按 \(i=1,\ldots,m\) 逐坐标从非空的非负整数投影集中取最小值，仍得到字典序下的最小向量；字典序在 \(\mathbb{N}_0^m\) 上是严格全序且良序。因此只要 \(X^*\ne\varnothing\)，\(x^*\) 必然存在且唯一。确定 \(x^*\) 后，再按前文的三段规范映射唯一得到每条弧的 \((u_a,y_a^+,x_a^-)\)。

该二级规则的标识固定为 `lex_min_canonical_arc_id`。比较顺序、完整 `canonical arc_id` 序列、\(x^*\)、\(J^*\) 和规范辅助变量代表元都进入 provenance hash，作为 E3-03 最小图 oracle 的唯一解判定硬契约。该 tie-break 只在全局目标达到 \(J^*\) 后生效，不改变原始目标值。

单弧例中，若 \(\ell_a=0.5\)、\(L_a=0\)、\(U_a\ge1\)，则 \(k_a=0\)，\(x_a=0\) 与 \(x_a=1\) 的目标均为 \(0.5\)。字典序最小选择 \(x_a^*=0\)，其规范代表元为
\[
(u_a,y_a^+,x_a^-)=(0,0,0).
\]

多弧或对称并列例中，若 \(a_1<a_2\)、\(\ell_{a_1}=\ell_{a_2}=0.5\)，且约束为 \(x_{a_1}+x_{a_2}=1\)，则 \((0,1)\) 与 \((1,0)\) 的目标都为 \(1.0\)。按 `canonical arc_id` 字典序先比较 \(a_1\) 的流量，唯一选择
\[
(x_{a_1}^*,x_{a_2}^*)=(0,1).
\]
零代价对称环或自环造成的其他并列最优向量使用完全相同的规则。

### provenance 字节序列与哈希边界

RFC 第 2.3 节的 `FeatureGraph` stable hash 仍严格使用固定前缀 `energon.feature-graph.v1` 和 RFC 规定的小端整数编码。Bi-MDF provenance 是另一个独立哈希域，为了让 `canonical arc_id` 的 `memcmp` 顺序与数值顺序一致，本节专用哈希负载统一使用以下大端编码；`canonical arc_id` 在负载中作为已经排序完成的**不透明字节串**写入，不再重新解释其中的字段。任何实现不得用平台字节序、Rust `Hash`、指针地址、线程顺序或浮点文本格式。

定义 `u32_be`、`u64_be`、`i64_be` 如上，`lp32(s)=u32_be(len(s)) || s`。定义 `f64_be(q)` 为规范 IEEE-754 binary64 原始位：拒绝 `NaN`、`+\infty` 和 `-\infty`，将 `-0.0` 归零为 `+0.0`，其余有限值按 binary64 位模式以 `u64_be` 写入。节点列表按 `node_stable_id_bytes` 的无符号逐字节 `memcmp` 升序，弧列表按完整 `canonical arc_id` 升序。

输入 provenance 的精确字节序列为
\[
\begin{aligned}
B_{in}={}&\texttt{energon/bi-mdf-provenance/v1/input}
||lp32(\texttt{lex\_min\_canonical\_arc\_id})\\
&||u32\_be(|N|)
||\prod_{n\in N\ \mathrm{sorted}}
  [lp32(\operatorname{node\_stable\_id\_bytes}(n))||i64\_be(b_n)]\\
&||u32\_be(|\mathcal A|)
||\prod_{a\in\mathcal A\ \mathrm{sorted}}
  [lp32(\operatorname{canonical\_arc\_id}(a))
   ||u64\_be(L_a)||\operatorname{bound}(U_a)||f64\_be(\ell_a)].
\end{aligned}
\]
其中 `|N|` 和 `|A|` 必须不超过 `u32`，每个 \(b_n\) 必须落在 `i64` 范围内。输入哈希固定为 \(H_{in}=\operatorname{SHA256}(B_{in})\)。

求解结果/oracle 验收记录与输入哈希分离，其精确字节序列为
\[
\begin{aligned}
B_{out}={}&\texttt{energon/bi-mdf-provenance/v1/result}
||H_{in}||lp32(\texttt{lex\_min\_canonical\_arc\_id})\\
&||f64\_be(J^*)
||u32\_be(|\mathcal A|)
||\prod_{a\in\mathcal A\ \mathrm{sorted}}
 [lp32(\operatorname{canonical\_arc\_id}(a))
  ||u64\_be(x_a^*)
  ||u8(u_a)||u64\_be(y_a^+)||u64\_be(x_a^-)].
\end{aligned}
\]
其中 `u8(u_a)` 只能是 `0x00` 或 `0x01`，并且结果字段必须先经过唯一规范代表元映射；任何 \((u_a=0,y_a^+>0)\) 都是拒绝输入。oracle 验收哈希固定为 \(H_{out}=\operatorname{SHA256}(B_{out})\)，它绑定 \(H_{in}\)、\(J^*\)、按 canonical arc ID 排序的 \(x^*\) 以及所有规范三段变量，因而输入变更和结果变更均不能复用旧记录。

不可行图和重复 `canonical arc_id` 也必须产生稳定错误证据。重复 ID 使用域标签 `energon/bi-mdf-provenance/v1/error/duplicate-arc-id` 后接 `lp32(canonical_arc_id)`，不可行图使用域标签 `energon/bi-mdf-provenance/v1/error/infeasible` 后接 `H_in`；两者均取完整字节序列的 SHA-256，禁止以实现自定义错误字符串替代。

### 容量边界与辅助变量约束

三种相对位置下的辅助变量边界如下，所有上界均为非负且与 \([L_a,U_a]\) 可行域一致。

- **情形 A，\(L_a\le k_a\le U_a\)**。有
  \[
  0\le x_a^-\le k_a-L_a,
  \qquad u_a\in\{0,\min(1,U_a-k_a)\},
  \]
  \[
  0\le y_a^+\le\max(0,U_a-k_a-1),
  \qquad u_a+y_a^+\le U_a-k_a.
  \]
  当 \(U_a=+\infty\) 时，\(u_a\in\{0,1\}\)，\(y_a^+\in\mathbb{N}_0\) 无上界。若 \(U_a=k_a\)，则 \(u_a=y_a^+=0\)。
- **情形 B，\(k_a<L_a\)**。弧流强制 \(x_a\ge L_a\ge k_a+1\)，固定
  \[
  x_a^-=0,\qquad u_a=1,\qquad
  L_a-k_a-1\le y_a^+\le U_a-k_a-1,
  \]
  其中 \(U_a=+\infty\) 时右端为 \(+\infty\)。该区间上的目标严格线性为 \(x_a-\ell_a\)。
- **情形 C，\(k_a\ge U_a\)**。此情形的 \(U_a\) 必为有限整数，弧流强制 \(x_a\le U_a\le k_a\)，固定
  \[
  u_a=0,\qquad y_a^+=0,\qquad
  k_a-U_a\le x_a^-\le k_a-L_a.
  \]
  该区间上的目标严格线性为 \(\ell_a-x_a\)。

上述三种情形也可统一写成原始约束
\[
L_a\le k_a+u_a+y_a^+-x_a^-\le U_a
\]
配合 \(u_a\in\{0,1\}\)、\(y_a^+\in\mathbb{N}_0\)、\(x_a^-\in\{0,\ldots,k_a\}\) 和上面的规范代表元规则。实现必须优先检查情形关系，不能把 \(U_a-k_a\)、\(k_a-L_a\) 或 \(U_a-k_a-1\) 的负值直接当作变量上界。对有限整数边界逐项代入 \(x_a=k_a+u_a+y_a^+-x_a^-\) 可确认三种情形无负上界漏洞且与 \([L_a,U_a]\) 逐点等价。

### consistency 与确定性

每条双向弧 \(a\) 的两个端点分别记为 \((v_1(a),\sigma_1(a))\) 与 \((v_2(a),\sigma_2(a))\)，其中 \(\sigma_i(a)\in\{+1,-1\}\)。正号 \(+1\) 表示正端点和流入节点，负号 \(-1\) 表示负端点和流出节点。常规 head-tail 弧使用 \((+,-)\)，双向特有的 head-head 和 tail-tail 弧分别使用 \((+,+)\) 与 \((-,-)\)。定义按端点发生次数聚合的入射系数

\[
I(n,a)=\sum_{i\in\{1,2\}:v_i(a)=n}\sigma_i(a)
\]

并将节点守恒方程冻结为

\[
\sum_{a\in\mathcal A}I(n,a)x_a=b_n.
\]

每个节点 \(n\in N\) 的右端项 \(b_n\in\mathbb{Z}\) 是固定的净需求。按上述符号约定，\(b_n>0\) 表示节点需要净流入，\(b_n<0\) 表示节点提供净流出，\(b_n=0\) 表示内部 patch 守恒节点或对边匹配等式。外部需求、边界固定细分数和源/汇节点可以产生 \(b_n\ne0\)，其正负必须分别遵循净流入和净流出语义。右端项、端点符号、弧容量、目标长度和 tie-break 都进入 provenance hash。

对全域求和时，令 \(\mathcal A_{++}\) 为端点符号 \((+,+)\) 的弧集合，令 \(\mathcal A_{--}\) 为 \((-,-)\) 的弧集合。每条常规 \((+,-)\) 弧的两个端点贡献相消，因此

\[
\sum_{n\in N}b_n
=2\sum_{a\in\mathcal A_{++}}x_a
-2\sum_{a\in\mathcal A_{--}}x_a.
\]

所以全域可行性的必要条件是偶性守恒
\[
\sum_{n\in N}b_n\equiv0\pmod 2.
\]
仅在纯有向子情形 \(\mathcal A_{++}=\mathcal A_{--}=\varnothing\) 时，才退化为 \(\sum_{n\in N}b_n=0\)。下游 E3-03 不得无条件加入更强的零和断言。

若弧 \(a\) 是自环，即 \(v_1(a)=v_2(a)=n\)，不可按节点去重，必须保留两个 half-edge 的端点符号并聚合为
\[
I(n,a)=\sigma_1(a)+\sigma_2(a)\in\{-2,-1,0,+1,+2\}.
\]
因此 \((+1,-1)\) 自环的入射系数为 0、贡献为 0，\((+1,+1)\) 自环的入射系数为 \(+2\)、贡献为 \(+2x_a\)，\((-1,-1)\) 自环的入射系数为 \(-2\)、贡献为 \(-2x_a\)。该 half-edge 规则同时适用于入射矩阵实现，彻底消除按节点集合去重造成的歧义。

Energon 不使用论文或参考实现的求解器内部布局。任意求解器候选必须先通过下文的依赖、许可证、原生链接和包体预算审计。

## Clean-room Rust 实现规范

### 来源隔离

- specification room 只接收本文、RFC、公开论文和出版方页面、标准、公开数据集说明、独立测试向量、失败样本和许可证清单。
- implementation room 只接收版本化数学规格、输入输出样本、错误契约、哈希规则、性能预算和许可证清单。
- 实现者严禁查阅、复制、改写、转译或反编译任何 GPL-3.0 参考实现，尤其是 `quadwild-bimdf`、QuadWild 参考仓库、私有 header、内部测试和未授权二进制。
- 不得把第三方内部类型、缓存布局、hash 算法、错误字符串、线程安排或常量搬入 Energon。公开论文中的符号可以独立实现，源码结构必须由 Energon 的 RFC 契约重新设计。
- clean-room 交接包只包含来源类型、来源日期、公开资料标识、摘要 hash、变量映射、输入输出样本和审查人，不包含第三方源码或反编译产物。

### PR 审查核对清单

- [ ] PR 说明列出每个数学对象的公开来源和对应 RFC 条款。
- [ ] PR 不包含第三方源码、私有 header、反编译产物、未授权二进制或复制的内部测试。
- [ ] 实现只依赖公开论文公式、本台账变量表和 Energon 现有 API、测试与 fixture。
- [ ] FeatureGraph、selection、lineage、MeshAsset、质量证书和预算回执没有被算法模块重新定义。
- [ ] 尖锐特征边、开口边界、材质/UV 接缝、repair barrier 和 user mark 都有正反测试。
- [ ] 候选排序、求解结果、错误回执、输出 face 顺序和 hash 重复运行稳定。
- [ ] 失败路径在提交前不产生 scene root、history 或外部文件写入。
- [ ] 依赖审计报告覆盖完整 `Cargo.lock` 传递树、构建依赖、平台条件、原生 `links` 和着色器。
- [ ] 没有引入 Hard Denylist 项目、动态加载的专有求解器或未经审计的 C/C++ 运行时。
- [ ] 非实现者完成同版独立审查，交接记录包含审查日期、摘要 hash 和结论。

## Hard Denylist

以下包名、链接特征和许可证家族硬拒绝，命中时 `tools/license_audit.py` 返回非零退出码并在 JSON 对应条目写入 `error`。

| 类别 | 拒绝项 |
| --- | --- |
| 代码或求解器包 | `quadwild`、`quadwild-bimdf`、`CGAL`、`MMG`、`Gurobi`、`Mosek`、`CPLEX` |
| 许可证家族 | `GPL-*`、`AGPL-*`、`LGPL-*`，以及含不可规避传染条款的 `AND` 表达式 |
| 非商业许可证 | `CC-BY-NC-*`、`*-NC*`、`NonCommercial` |
| 未知或缺失 | 空串、缺失、`NONE`、`NOASSERTION`、`UNLICENSED`、`Proprietary` |
| 原生链接 | Cargo `links` 字段按大小写无关、`-`/`_` 归一化后按完整分词序列匹配上述包名 |

许可证表达式遵循 SPDX 风格的 `AND` 与 `OR`。`AND` 的每一项都必须有合规分支，因此 `MIT AND GPL-3.0-only` 拒绝。`OR` 可以选择白名单中的完整分支，因此 `GPL-3.0-only OR MIT` 选择 `MIT`。未知、非商业或硬拒绝项不能成为唯一合规分支。当前白名单明确包含 `MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`，并保留当前锁文件已审计通过的 `ISC`、`Zlib`、`Unicode-3.0`、`Unlicense` 和 `CC0-1.0`。

包名匹配使用 `-` 和 `_` 作为分词边界，允许 `gurobi-sys`、`mmg_wrapper` 等 Cargo 常见前后缀，避免把 `gurobin` 或 `cgalaxy` 等无关包名误判为命中。`links` 与包名使用相同规则。

## 纯 Rust 稀疏线性代数候选准入

下列三个 crate 只是候选，当前 `Cargo.lock` 未引入它们，本文不登记未核实版本或传递依赖版本。

| 候选 | 定位 | 许可证与传递依赖关注点 | 当前状态 |
| --- | --- | --- | --- |
| `nalgebra-sparse` | 结构化稀疏矩阵表示，适合 CSR/CSC 等数据结构和格式转换 | 核对 crate 声明、所有 feature、完整锁文件传递树、是否引入非纯 Rust 后端 | 未准入，等待独立报告 |
| `sprs` | 轻量 CSR/CSC 稀疏矩阵操作 | 核对可选 feature、构建依赖、平台条件、原生 `links` 和所有传递许可证 | 未准入，等待独立报告 |
| `faer` | 纯 Rust 数值线性代数和分解内核候选 | 核对数值后端、unsafe、线程池、平台特定 BLAS、feature 组合和包体影响 | 未准入，等待独立报告 |

### 强制准入流程

1. 在引入候选的隔离分支锁定准确版本、feature flags、平台和编译器版本，记录候选 crate 的 clean-room 声明。
2. 对完整 `Cargo.lock` 传递依赖树分别运行四范围 `tools/license_audit.py`，覆盖 `energon-cli`、`energon-mcp`、`energon-gpu` 和 `workspace`。必须同时运行 `tools/test_license_audit.py`，包括现有正控和全部负控。
3. 许可证必须落在白名单，GPL、AGPL、LGPL、非商业、未知、缺失、专有和不可规避的复合表达式全部失败。Cargo `links` 与包名都必须通过 Hard Denylist 检查。
4. 在 macOS 产物上对 CLI 和 MCP 运行 `otool -L`，除系统项 `/usr/lib/libSystem.B.dylib` 外不得出现图形库、商业运行时或未登记动态库。其他平台使用对应的系统链接清单并保留证据。
5. 复核核心包体预算。CLI 与 MCP 核心 Release 包体总量必须 `≤ 15 MiB`，候选引入后重新测量，不能由压缩归档大小替代核心二进制预算。
6. 运行稀疏矩阵的确定性、残差、奇异矩阵、病态矩阵、空行、预算和失败路径测试。相同 canonical CSR/CSC 输入重复 20 次的输出 hash 必须一致。
7. 候选通过后再运行 OBJ、PLY、GLB 回读、FeatureGraph hash、lineage、事务回滚和预算 receipt 验收。任何失败都会撤回候选准入。

## Cargo.lock 许可证基准快照

以下结果是在基线 `fb38326e85af980bfc9d914d50d6e0298c0ce81a` 的工作区实跑得到。`packages` 是四范围遍历后的包数，`shaders` 是发现并登记的着色器数，`edges` 是依赖边数。私有 Energon crate 的许可证记录为 `private Energon source (A1)`，不计入第三方许可证分布。

| 范围 | packages | shaders | edges | 许可证分布 | 结果 |
| --- | ---: | ---: | ---: | --- | --- |
| `energon-cli` | 4 | 0 | 3 | private Energon source (A1): 4 | pass |
| `energon-mcp` | 4 | 0 | 3 | private Energon source (A1): 4 | pass |
| `energon-gpu` | 105 | 21 | 265 | private Energon source (A1): 3；MIT: 97；Apache-2.0: 2；ISC: 1；MIT AND Unicode-3.0: 1；Zlib: 1 | pass |
| `workspace` | 108 | 21 | 268 | private Energon source (A1): 6；MIT: 97；Apache-2.0: 2；ISC: 1；MIT AND Unicode-3.0: 1；Zlib: 1 | pass |

包数包含 workspace 私有成员和可达构建依赖。GPU 与 workspace 的 `shaders` 数量相同，是因为全工作区的着色器在这两个范围均可达。四范围报告的 `passed` 均为 `true`，没有失败条目。

### 精确复核命令

以下命令从仓库根目录执行。输出目录由 `mktemp` 创建在工作树之外，命令本身不写入 `ROOT/target`。

```sh
set -eu
reports="$(mktemp -d)"
for scope in energon-cli energon-mcp energon-gpu workspace; do
    python3 -B tools/license_audit.py "$scope" > "$reports/$scope.1.json"
    python3 -B tools/license_audit.py "$scope" > "$reports/$scope.2.json"
    cmp "$reports/$scope.1.json" "$reports/$scope.2.json"
done
PYTHONPATH="$PWD/tools" python3 -B -m unittest tools/test_license_audit.py -v
```

两次相同范围的 JSON 必须逐字节相同。标准输出仍是现有 `schema=1` 报告，包含 `target`、`policy`、`packages`、`edges`、`shaders` 和 `passed`，因此 `tools/package_release.py` 与 `benchmarks/m3/verify_m3_w2_docs.py` 的既有调用契约保持有效。

## 复核命令与审查清单

### 自动化门禁

- [ ] `PYTHONPATH="$PWD/tools" python3 -B -m unittest tools/test_license_audit.py -v` 全绿，当前 10/10 项测试均通过。
- [ ] 四个范围分别连续运行两次，退出码均为 0，`cmp` 逐字节通过。
- [ ] `python3 -B -m unittest tools/test_package_release.py -v` 全绿。
- [ ] `tools/license-policy.json` 通过严格 JSON 解析且无重复键。
- [ ] 测试夹具使用系统临时目录，仓库 `target` 不产生测试残留。

### 文档和路径安全

- [ ] 本文以及被修改文档的相对 Markdown 链接和 `.md#anchor` 均指向现有文件和标题锚点。
- [ ] 文档、JSON、Python 脚本和单测无用户主目录或私有临时目录绝对路径字面量。
- [ ] 允许修改 `README.md`（入口导航链接）、`docs/` 和 `tools/`，`Cargo.toml`、`Cargo.lock`、`crates/*` 与 `benchmarks/m0–m2/*` 保持基线不变。
- [ ] 提交前核对 diff、父提交、Tree SHA、远端分支 SHA 和干净工作树。
