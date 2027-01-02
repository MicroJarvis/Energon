# Energon v1.1-E0-01 Remesh RFC

状态为接口冻结，R2 唯一基线父提交是 `91674a2d0edee2fefa56b411815c0f47d193c722`。本文冻结可直接编码的契约，只增加文档，不改变当前 Rust 实现。术语“必须”“不得”“可以”分别表示实现要求、禁止行为和可选行为。

本文与[四入口协议](03-agent-protocol-v1.md)、[核心架构](05-rust-core-architecture-v1.md)、[输入与指标](08-limits-and-metrics.md)、[迁移手册](09-migration.md)共同构成接口来源。若旧文档与本文对 v1.1 四边形重网格发生冲突，以本文为准。旧的三角形 `mesh.remesh` 语义按[兼容迁移](#7-v101-兼容策略与迁移)锁定。

## 章节导航

- [冻结范围与不变量](#0-冻结范围与不变量)
- [crate 边界与建议模块路径](#1-crate-边界与建议模块路径)
- [FeatureGraph 与稳定性](#2-featuregraph-与稳定性)
- [FrozenReference 与三态质量证书](#3-frozenreference-与三态质量证书)
- [固定四边形资产与统一事务](#4-固定四边形资产与统一事务)
- [四工具低 token 契约](#5-四工具低-token-契约)
- [OBJ、PLY、GLB 导出与回读](#6-objplyglb-导出与回读)
- [v1.0.1 兼容策略与迁移](#7-v101-兼容策略与迁移)
- [Bi-MDF clean-room 来源边界](#8-bi-mdf-clean-room-来源边界)
- [Clean-room provenance 与许可证台账](11-remesh-v1.1-provenance.md)
- [E0-02 稀疏候选准入](#9-e0-02-稀疏候选准入)
- [主线质量门槛与 Release 门槛](#10-主线质量门槛与-release-门槛)
- [文档校验](#12-文档校验)

## 0. 冻结范围与不变量

E0-01 冻结以下可直接编码的内容。

- `crates/core` 持有稳定身份、FeatureGraph、质量证书、预算、版本引用和统一事务的纯数据契约。
- `crates/domain` 持有三角形选择配对、固定四边形资产、拓扑验证、质量测量和格式无关的导出数据。
- `crates/adapter` 持有四工具、封闭 JSON Schema、规范化计划、delta-first 回执和错误映射。
- `crates/gpu` 只读 `MeshAsset` 快照，用于诊断和回读验证。GPU 不拥有场景事务，也不生成权威拓扑或质量结论。
- 所有几何编辑先在私有事务根中完成，质量和预算闸门通过后才发布一个新的 `MeshAsset` 根。
- 任何未测质量都使用显式状态表示。未测项不得使用零、空哈希、空覆盖率或默认成功值代替。
- 所有可复现输出必须有确定排序、稳定哈希和固定版本键。
- `mesh.remesh` 保持 v1.0.1 的三角形输出。四边形输出只能通过 `mesh.quad_remesh` 请求。
- 未知字段、未知 bit、未知导出扩展和未知策略值一律 fail-closed，并且不创建事务根。

E0-01 不冻结新的 GPU 算法、动画四边形绑定、任意外部求解器或新的常驻工具。它冻结后续实现必须遵守的边界和接口。完整实现进入 E0-02 或后续里程碑时，仍须通过本 RFC 的契约测试。

## 1. crate 边界与建议模块路径

### 1.1 边界矩阵

| crate | 允许拥有 | 不得拥有 | v1.1 建议模块路径 |
| --- | --- | --- | --- |
| `crates/core` | 稳定 ID、哈希、FeatureGraph、质量证书、预算、事务状态、页引用 | 几何算法、OBJ/PLY/GLB 解析、GPU 类型 | `src/feature_graph.rs`、`src/quality.rs`、`src/budget.rs`、`src/mesh_asset.rs`、`src/transaction.rs` |
| `crates/domain` | `QuadMesh` 数据、三角选择配对、拓扑、属性、lineage、质量测量和导出载荷 | JSON、工具名、MCP、设备句柄 | `src/quad/mod.rs`、`src/quad/topology.rs`、`src/quad/attributes.rs`、`src/quad/lineage.rs`、`src/quad/quality.rs`、`src/quad/export.rs`、`src/mesh/remesh.rs` |
| `crates/adapter` | 请求校验、计划规范化、工具入口、回执、错误映射 | 场景数据的第二份权威副本、几何算法、文件编码 | `src/ops/remesh.rs`、`src/ops/quad_remesh.rs`、`src/schema/remesh.rs`、`src/receipt.rs` |
| `crates/gpu` | 只读快照上传、诊断绘制、导出回读的视觉校验 | 事务提交、FeatureGraph 修改、拓扑生成、质量结论的权威写入 | `src/quad.rs`、`src/diagnostic.rs`、`src/readback.rs` |

建议依赖方向为 `core -> domain -> adapter`，GPU 使用 `core` 与 domain 的只读显示视图。`core` 不依赖 `domain`，`domain` 不依赖 `adapter`，`gpu` 不反向依赖 `adapter`。导出编码器继续位于 `domain`，工具层只接收编码结果和回读证据。

### 1.2 核心类型签名

以下签名是 Rust 伪代码。字段名、枚举值、所有权和错误语义属于冻结内容。`Hash256` 的字节顺序为网络字节序，文本表示为小写十六进制并带算法前缀。`Vec` 表示规范化后的有序值，实现可以在内部使用页表或迭代器，但提交前必须产生相同的规范序列和哈希。

```rust
pub type StableId = u128;
pub type Revision = u64;
pub type PageCount = u64;
pub type ByteCount = u64;
pub type Hash256 = [u8; 32];

pub enum MeshGeometry {
    Triangle(TriangleMesh),
    Quad(QuadMesh),
}

/// The existing `crates/domain::mesh::Mesh`, carried without a second copy.
pub struct TriangleMesh {
    pub domain_mesh: Mesh,
}

pub enum FeatureKind {
    Boundary,
    SharpEdge,
    Corner,
    MaterialSeam,
    UvSeam,
    RepairBarrier,
    Patch,
    UserMark,
}

pub enum FeatureRelation {
    Adjacent,
    Contains,
    Blocks,
    DerivedFrom,
    PairedWith,
}

pub struct CoordinateFrame {
    pub handedness: Handedness,
    pub up: SignedAxis,
    pub unit: LengthUnit,
    pub source_to_canonical: Mat4,
}

pub struct Tolerance {
    pub position_m: f64,
    pub normal_cos: f64,
    pub coverage_min: f64,
}

pub struct SamplePlan {
    pub checker: String,
    pub version: u32,
    pub sample_ids: Vec<u32>,
    pub weights: Vec<f64>,
}

pub struct MetricValue {
    pub name: String,
    pub unit: MetricUnit,
    pub value: f64,
    pub measured: bool,
}

pub struct MetricBounds {
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub unit: MetricUnit,
}

pub struct QualityAssert {
    pub metric: String,
    pub op: CompareOp,
    pub value: f64,
    pub unit: MetricUnit,
    pub coverage_min: f64,
}

pub struct CommitReceipt {
    pub from_revision: Revision,
    pub to_revision: Revision,
    pub delta: Delta,
    pub budget: BudgetReceipt,
}

pub struct AbortReceipt {
    pub from_revision: Revision,
    pub reason: TxError,
}

pub struct ConstraintBits(pub u64);

pub struct UserMark {
    pub mark_id: StableId,
    pub priority: u8, // must be 255 for a user mark
    pub source_revision: Revision,
    pub hash: Hash256,
}

pub struct FeatureNode {
    pub id: StableId,
    pub kind: FeatureKind,
    pub source_rows: Vec<u32>,
    pub constraint_bits: ConstraintBits,
    pub user_mark: Option<UserMark>,
}

pub struct FeatureEdge {
    pub id: StableId,
    pub from: StableId,
    pub to: StableId,
    pub relation: FeatureRelation,
    pub constraint_bits: ConstraintBits,
    pub user_mark: Option<UserMark>,
}

pub struct FeatureGraph {
    pub revision: Revision,
    pub nodes: Vec<FeatureNode>,
    pub edges: Vec<FeatureEdge>,
    pub hash: Hash256,
}

pub trait FeatureGraphStore {
    fn canonicalize(&self, graph: FeatureGraph) -> Result<FeatureGraph, CoreError>;
    fn stable_hash(&self, graph: &FeatureGraph) -> Hash256;
    fn split_at_user_marks(
        &self,
        graph: &FeatureGraph,
    ) -> Result<Vec<FeatureComponent>, CoreError>;
}

pub struct FrozenReference {
    pub source_asset: StableId,
    pub source_revision: Revision,
    pub topology_hash: Hash256,
    pub feature_graph_hash: Hash256,
    pub selection_hash: Hash256,
    pub coordinate_frame: CoordinateFrame,
    pub tolerance: Tolerance,
    pub sample_plan: SamplePlan,
}

pub enum QualityCertificate {
    Measured {
        coverage: f32,
        evidence_hash: Hash256,
        metrics: Vec<MetricValue>,
    },
    Indeterminate {
        reason: QualityReason,
        bounds: Option<MetricBounds>,
    },
    Unchecked {
        reason: QualityReason,
    },
}

pub enum QualityState {
    Measured,
    Indeterminate,
    Unchecked,
}

pub struct BudgetRequest {
    pub page_limit: PageCount,
    pub memory_bytes: ByteCount,
    pub spill_bytes: ByteCount,
}

#[derive(Serialize, Deserialize)]
pub enum BudgetReason {
    NotCollected,
    CounterUnavailable,
    ReadFailed,
    Overflow,
    SpillUnavailable,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BudgetMeasure<T> {
    Measured { value: T },
    Indeterminate {
        reason: BudgetReason,
        lower_bound: Option<T>,
        upper_bound: Option<T>,
    },
    Unchecked { reason: BudgetReason },
}

#[derive(Serialize, Deserialize)]
pub struct ResourceState<T> {
    pub reserved: BudgetMeasure<T>,
    pub live: BudgetMeasure<T>,
    pub peak: BudgetMeasure<T>,
}

#[derive(Serialize, Deserialize)]
pub struct BudgetReceipt {
    pub page: ResourceState<PageCount>,
    pub memory: ResourceState<ByteCount>,
    pub spill: ResourceState<ByteCount>,
}

pub struct MeshAsset {
    pub id: StableId,
    pub revision: Revision,
    pub mesh: MeshGeometry,
    pub source: FrozenReference,
    pub transaction: AssetRevision,
}

pub trait MeshAssetTxn {
    fn begin(
        &self,
        base: &MeshAsset,
        budget: BudgetRequest,
    ) -> Result<Self, TxError>
    where
        Self: Sized;
    fn replace_geometry(&mut self, mesh: MeshGeometry) -> Result<(), TxError>;
    fn replace_triangle_mesh(&mut self, mesh: TriangleMesh) -> Result<(), TxError>;
    fn replace_quad_mesh(&mut self, mesh: QuadMesh) -> Result<(), TxError>;
    fn certify(
        &mut self,
        reference: FrozenReference,
    ) -> Result<QualityCertificate, TxError>;
    fn commit(
        self,
        assertions: &[QualityAssert],
    ) -> Result<CommitReceipt, TxError>;
    fn abort(self) -> AbortReceipt;
}
```

`MeshGeometry` 是 `MeshAsset` 的冻结根类型。`Triangle(TriangleMesh)` 是现有三角形资产变体，`TriangleMesh.domain_mesh` 直接映射 `crates/domain/src/mesh.rs` 的现有 `Mesh`，不复制列、页或历史。`Quad(QuadMesh)` 是本 RFC 的固定四边形变体。实现可以用等价的私有包装，但持久化、事务回执和迁移语义必须保持这两个变体及其名称。

`mesh.remesh` 只接受 `MeshGeometry::Triangle` 输入，并且成功的 `PrivateAssetRoot` 也必须是 `MeshGeometry::Triangle`。传入 `Quad` 必须在 preflight 返回 `bad_args` 或 `unsupported`，不得隐式三角化、覆盖或改变输出变体。`mesh.quad_remesh` 只接受 `MeshGeometry::Triangle` 输入，成功输出必须是 `MeshGeometry::Quad`，其 `TriangleQuadSelector` 输入是同一 `TriangleMesh`。它不得接受 `Quad` 作为 source，也不得把未配对三角形包装成 quad。

迁移操作的冻结形状如下。迁移读取 `MeshAsset { mesh: MeshGeometry::Triangle(_) }`，生成新的 `PrivateAssetRoot { mesh: MeshGeometry::Quad(_) }`，保留 source asset ID、source revision 和每对源三角形的 lineage。迁移从不原地改变 triangle root，也不接受 `Quad` 输入。撤销、重做和历史恢复切换完整的 `MeshGeometry` 根。

### 1.3 适配器和 GPU 只读签名

```rust
pub trait RemeshOperation {
    fn plan(&self, request: RemeshRequest) -> Result<CanonicalPlan, AdapterError>;
    fn execute(
        &self,
        plan: &CanonicalPlan,
        base: &MeshAsset, // requires MeshGeometry::Triangle
    ) -> Result<PrivateAssetRoot, AdapterError>;
}

pub trait QuadRemeshOperation {
    fn execute(
        &self,
        plan: &CanonicalPlan,
        base: &MeshAsset, // requires MeshGeometry::Triangle
    ) -> Result<PrivateAssetRoot, AdapterError>; // returns MeshGeometry::Quad
    fn select_pairs(
        &self,
        source: &TriangleMesh,
        selection: &FrozenSelection,
        graph: &FeatureGraph,
    ) -> Result<QuadSelection, DomainError>;
}

pub trait TriangleToQuadMigration {
    fn migrate(
        &self,
        source: &MeshAsset, // requires MeshGeometry::Triangle
        request: QuadMigrationRequest,
    ) -> Result<PrivateAssetRoot, AdapterError>; // returns MeshGeometry::Quad
}

pub trait MeshAssetReadback {
    fn inspect(&self, asset: &MeshAsset, revision: Revision) -> Result<ReadOnlyMeshView, GpuError>;
    fn verify_export(
        &self,
        metadata: &QuadExportMetadata,
        bytes: &[u8],
    ) -> Result<ReadbackEvidence, GpuError>;
}
```

`adapter` 可以调用 `domain` 的操作，但不能保存第二份 `MeshAsset`。`gpu` 的输入是固定 revision 的只读视图，任何回读失败都回传证据，不得写回质量证书或场景历史。

## 2. FeatureGraph 与稳定性

### 2.1 节点、边和约束 bitset

`FeatureKind` 的冻结枚举为 `Boundary`、`SharpEdge`、`Corner`、`MaterialSeam`、`UvSeam`、`RepairBarrier`、`Patch` 和 `UserMark`。`FeatureRelation` 的冻结枚举为 `Adjacent`、`Contains`、`Blocks`、`DerivedFrom` 和 `PairedWith`。

`ConstraintBits` 是 64 位无符号整数，位编号从低到高固定如下。

| 位 | 名称 | 语义 |
| ---: | --- | --- |
| 0 | `BOUNDARY` | 不得跨越输入边界 |
| 1 | `SHARP` | 不得跨越锁定锐边 |
| 2 | `UV_SEAM` | 不得合并两侧面角 UV |
| 3 | `MATERIAL_SEAM` | 不得合并不同材质 |
| 4 | `REPAIR_BARRIER` | 不得跨越修复产生的扇区边界 |
| 5 | `USER_MARK` | 最高优先级隔离，永远不得跨越 |
| 6 | `PATCH_LIMIT` | 不得离开选择对应的 patch |
| 7 | `LINEAGE_REQUIRED` | 必须保留源三角形 lineage |
| 8 至 63 | 保留 | 当前请求必须为零，否则返回 `bad_args` |

请求中的 constraint bits 只能要求已有图的位。实现不得把未知位当作放宽约束。用户标记始终通过位 5 表达，并且必须同时在 `FeatureNode.user_mark` 或 `FeatureEdge.user_mark` 中保存 `mark_id`、`source_revision` 和 `priority=255`。任何 policy 试图关闭 `USER_MARK` 都返回 `bad_args`，详细原因为 `feature_conflict`。

### 2.2 user mark 的最高优先级隔离

1. 先把 user mark 相关节点和边提升为硬边界，再执行边界、锐边、UV 和材质约束。
2. 任何候选四边形若包含 user mark 两侧的三角形，直接标记为 `crosses_user_mark` 并拒绝。
3. `preserve_features=false` 只能放宽位 1 至 4，不能放宽位 5。
4. `mark_id`、位置、来源 revision 和 mark hash 进入 `selection_provenance_hash` 与 `feature_graph_hash`。
5. user mark 发生变化时，旧 selection 和旧 `FrozenReference` 都失效，即使几何坐标没有变化也必须重新预览。
6. 同一候选四边形同时触及两个不同 mark 时不允许依靠排序选择一个 mark，必须拒绝整个候选。

### 2.3 canonical ordering 与稳定 hash

`FeatureGraph` 的规范化顺序固定为以下元组的字典序。

1. 节点按 `kind_rank`、`id_bytes`、`source_rows_bytes` 排序。
2. 边按 `relation_rank`、`min(from,to)`、`max(from,to)`、`id_bytes` 排序。
3. 每个 `source_rows` 按升序去重。重复行是输入错误，不能静默删除。
4. 每个节点和边的 bitset 以小端 `u64` 编码。
5. 可选字段使用存在标记字节。不存在值不编码为空字符串。
6. 所有整数用无符号小端编码。浮点值必须是有限值，并以 IEEE-754 binary32 或 binary64 的原始位编码。

稳定 hash（stable hash）是 `sha256("energon.feature-graph.v1" || canonical_bytes)`。前缀参与哈希，防止与其他对象的编码域相撞。`MeshAsset`、`QuadTopology`、`QuadLineage`、`FrozenReference` 和质量证据分别使用自己的版本前缀哈希。不能使用 Rust `Hash`、指针地址、线程顺序或平台字节序生成持久 hash。

canonical ordering 同时适用于 selection provenance、quad ID、导出 face 顺序和回执中的数组。任何排序比较必须在写入 hash 以前完成。哈希比较只比较完整 32 字节值，禁止截断为短 ID 决定语义。

### 2.4 v1.0.1 `mesh.remesh` 锁定规则

旧调用的选择范围、目标长度和三角输出保持不变。

- 选择域是 `face` 或 `vertex`。顶点选择只包含三个顶点全部选中的三角形，绝不扩大空选区。
- `target_m` 必须为有限正数。重复、失活、越界面 ID 直接返回 `bad_args`。
- 默认路径继续是局部各向同性三角重网格，最多 12 轮。结果必须通过非流形、退化、重复面、绕序和自交检查。
- 边界、UV 缝、材质边、修复边和用户标记保持锁定。v1.1 的 FeatureGraph 只补充可观测稳定身份，不改变旧输出的拓扑决策。
- 无变化返回 `scene=unchanged`、`changed=0`，不创建新的 MeshAsset revision。发生变化时输入必须是 `MeshGeometry::Triangle`，输出仍只产生一个 `MeshGeometry::Triangle` MeshAsset 版本。
- 旧请求不能通过新增字段切换成四边形输出。四边形必须调用 `mesh.quad_remesh`。
- legacy 请求先由 adapter 注入 v1.0.1 默认 policy、budget、assert=[] 和 `on_failure.mode=rollback`，再进入 v1.1 事务。注入失败返回 `bad_args`。
- 旧请求的 canonical plan hash 继续使用原字段顺序。注入字段只用于内部执行，不改变旧 key 的幂等匹配指纹。

## 3. FrozenReference 与三态质量证书

### 3.1 FrozenReference

`FrozenReference` 在预览阶段从不可变源快照生成。它包含 source asset ID、source revision、topology hash、feature graph hash、selection hash、规范坐标系、误差容限和采样计划。它不包含可变的当前事务根。

`sample_plan` 固定样本 ID 的排序、每个样本的权重、面或边覆盖目标和 checker 版本。相同 `FrozenReference` 在相同输入根上必须产生相同的 `evidence_hash`。任何 input revision、FeatureGraph、selection、坐标变换或 tolerance 变化都会生成新的 reference hash。

`FrozenReference` 的 `coordinate_frame` 必须明确右手系、`+Y` 向上和单位米，或明确给出可逆 source-to-canonical 变换。缺失单位或不可逆变换时不能生成可用于 assert 的 reference。

### 3.2 三态表示

| 状态 | 必须出现 | 不得出现 | assert 行为 |
| --- | --- | --- | --- |
| `measured` | `coverage`、`evidence_hash`、实际 `metrics` | 无 | 可以执行，且 coverage 必须满足请求的 `coverage_min` |
| `indeterminate` | `reason`，可选合法上下界 | `coverage=0`、空哈希、伪造 metrics | 不得当作通过，要求 assert 时返回 `indeterminate` |
| `unchecked` | `reason` | `coverage=0`、空哈希、伪造 metrics | 不得执行 assert，返回 `indeterminate` |

`coverage` 是 `[0,1]` 内的有限数，表示被样本计划实际验证的权重比例。`evidence_hash` 是 32 字节哈希，不能为空或全零。对于 `indeterminate` 和 `unchecked`，JSON 回执中省略 `coverage`、`evidence_hash` 和未经证明的 metric 键。实现不得把缺少字段序列化为 0 或空字符串。

assert 只允许对 `measured` 质量证书执行。断言必须检查 metric 的值、单位、覆盖率，并确认 evidence hash 绑定到本次 `FrozenReference`。证书状态为 `indeterminate` 或 `unchecked` 时，断言结果不能是 true。

### 3.3 证据哈希

evidence hash 覆盖以下规范序列。

- `FrozenReference` hash。
- checker 名称和版本。
- canonical sample IDs、权重和实际参与状态。
- 每个 metric 的名称、单位、值的原始浮点位、上下界和 measured 状态。
- `QuadTopology`、`QuadLineage` 和 `FeatureGraph` 的 hash。
- page、memory、spill 预算的 `BudgetMeasure` 状态、实际值或合法上下界，以及 reason。

如果任何样本读不到、采样覆盖不足、指标在当前拓扑上没有定义或数值不稳定，证书进入 `indeterminate`。如果尚未运行 checker，进入 `unchecked`。两者都不产生 evidence hash。证据生成失败不能沿用旧证据 hash。

## 4. 固定四边形资产与统一事务

### 4.1 `QuadMesh` 五个组成部分

```rust
pub struct QuadMesh {
    pub topology: QuadTopology,
    pub attributes: QuadAttributes,
    pub lineage: QuadLineage,
    pub quality: QuadQuality,
    pub export: QuadExportMetadata,
}

pub struct Scalar3 {
    pub x: Column<f32>,
    pub y: Column<f32>,
    pub z: Column<f32>,
}

pub struct Scalar2 {
    pub u: Column<f32>,
    pub v: Column<f32>,
}

pub struct QuadTopology {
    pub vertex_ids: PageRef<StableId>,
    pub quads: PageRef<[u32; 4]>,
    pub boundary_edges: PageRef<BoundaryEdge>,
    pub adjacency: PageRef<QuadAdjacency>,
    pub topology_hash: Hash256,
}

pub struct QuadAttributes {
    pub positions: Scalar3,
    pub normals: Option<Scalar3>,
    pub uv_sets: Vec<Scalar2>,
    pub corner_normals: Option<Scalar3>,
    pub corner_colors_rgba: Option<Column<u32>>,
    pub material_ids: Option<Column<u32>>,
    pub group_ids: Option<Column<u32>>,
}

pub struct QuadLineage {
    pub source_mesh: StableId,
    pub source_revision: Revision,
    pub source_triangles: PageRef<[u32; 2]>,
    pub source_order: PageRef<u8>,
    pub rejected_triangles: PageRef<RejectedTriangle>,
    pub selection_provenance_hash: Hash256,
}

pub struct QuadQuality {
    pub reference: FrozenReference,
    pub certificate: QualityCertificate,
    pub feature_graph_hash: Hash256,
    pub inverted_quads: u64,
    pub non_manifold_edges: u64,
    pub degenerate_quads: u64,
}

pub struct QualityExportSummary {
    pub schema: ExportSchema, // quad-quality/v1
    pub state: QualityState, // measured | indeterminate | unchecked
    pub coverage: Option<f32>,
    pub reason: Option<QualityReason>,
    pub evidence_hash: Option<Hash256>,
}

pub struct QuadExportMetadata {
    pub schema: ExportSchema,
    pub source_format: SourceFormat,
    pub source_transform: SourceTransform,
    pub topology_hash: Hash256,
    pub lineage_hash: Hash256,
    pub quality: QualityExportSummary,
    pub glb_diagonal_policy: GlbDiagonalPolicy,
}
```

`QuadTopology::quads` 是固定四元索引。任何退化四元组、重复顶点、反向法线或跨 user mark 的四边形都必须在生成阶段拒绝。`QuadAttributes` 的顶点列和面角列分别计数。UV 缝和面角法线不得为了形成四边形而静默焊接。

`Scalar3` 和 `Scalar2` 是现有标量列的字段分组，不是新的存储列类型。每个 `x`、`y`、`z`、`u`、`v` 都必须是 `Column<f32>`，颜色、材质和 group ID 必须是 `Column<u32>`。这与 `crates/core/src/column.rs` 的 sealed `Scalar` 集合、`PAGE_BYTES = 16 * 1024` 和固定 `PAGE_LEN` 完全一致。实现必须沿用现有 SoA 页、cold-page 编码、共享页去重和计费规则，不得使用向量值列、corner/face 专用列别名或改变页元素宽度。现有 domain `MeshColumns` 的 `positions`、`vertex_normals`、`uv_sets`、`corner_normals`、`face_materials` 和 `face_groups` 直接按同样的标量列方式映射，四边形属性不重造页布局。

`corner_colors_rgba` 按现有 `Column<u32>` 打包规则存储四个颜色字节，低地址字节依次为 R、G、B、A。没有颜色列时省略该字段，不用零列伪造属性。

所有五个部分必须使用相同的 `MeshAsset` revision。revision 不一致的组件不得合并。`QuadMesh` 不允许用 triangle soup、可变长度 polygon 或隐式的三角形对替代固定四元组。

### 4.2 triangle 到 quad selection provenance

输入三角选择先冻结为 `source_mesh`、`source_revision`、`domain`、`sorted_triangle_ids`、`selection_hash` 和 `feature_graph_hash`。配对候选只允许共享一条内部边、保持一致绕序、通过 FeatureGraph 约束，并且 UV、材质和 user mark 兼容。

候选按 `(min_triangle_id, max_triangle_id)` 升序。若一个三角形有多个候选，按另一三角形 ID 最小者配对。每次配对后从候选集中删除两个三角形。未配对三角形必须进入 `rejected_triangles`，记录 `triangle_id`、`reason`、`blocking_feature_id` 和 `source_revision`。

```rust
pub struct QuadSelection {
    pub source_mesh: StableId,
    pub source_revision: Revision,
    pub sorted_triangle_ids: Vec<u32>,
    pub pairs: Vec<[u32; 2]>,
    pub quads: Vec<[u32; 4]>,
    pub rejected: Vec<RejectedTriangle>,
    pub selection_hash: Hash256,
    pub provenance_hash: Hash256,
}

pub trait TriangleQuadSelector {
    fn select(
        &self,
        mesh: &TriangleMesh,
        selection: &FrozenSelection,
        graph: &FeatureGraph,
    ) -> Result<QuadSelection, DomainError>;
}
```

`mesh.quad_remesh` 默认要求所有选中三角形都已配对。存在未配对三角形时，整个事务返回 `bad_args`，detail 使用 `unpaired_triangle`，不允许把剩余三角形塞入四边形数据。输出 lineage 的 `source_triangles` 使用规范升序，`source_order` 保存生成时的绕序选择。这个 provenance 进入证据 hash 和三种导出格式的回读报告。

### 4.3 `MeshAsset` 统一事务

网格拓扑、属性、lineage、quality 和 export metadata 只能通过一个事务根发布。

1. 预检读取固定 base revision、selection、FeatureGraph 和 FrozenReference。
2. 预算层按 page、memory、spill 顺序预留三种资源。
3. 私有根生成配对、四边形、属性映射和质量证书。
4. 执行结构验证、质量检查和用户 assert。
5. 再次复核 base revision、selection hash、FeatureGraph hash 和 source revision。
6. 一次性发布新 MeshAsset，递增 revision 并生成 delta-first receipt。
7. 任一失败或取消都丢弃私有根。已经发布的根不因后续 output 失败而回滚。

组件级成功不算事务成功。任何一项组件提交失败，其他组件也必须回滚。事务在发布之前只能读取 immutable base root 和自己的 private root，不能修改共享页、历史头或外部文件。

### 4.4 三层 page、memory、spill 预算闸门

预算请求必须显式给出三层上限。所有计量写入 receipt，每个资源的 `reserved`、`live`、`peak` 都独立选择 `measured`、`indeterminate` 或 `unchecked`。尚未运行计量器的值使用 `unchecked`，无法完成但有合法界限的值使用 `indeterminate`，两者都不能写零冒充无占用。

| 闸门 | 计量 | 触发时机 | 失败语义 |
| --- | --- | --- | --- |
| `page` | 16 KiB 唯一页数，按 PageId 去重 | 预检预留、私有写入前、commit 前 | `resource_limit`，不开始几何写入或丢弃私有根 |
| `memory` | 进程内 live bytes 与峰值 | 每次分配前、checker 前和 commit 前 | `resource_limit`，丢弃私有根 |
| `spill` | 临时持久化的逻辑 live bytes 与峰值 | 写入 spill 前和 commit 前 | `resource_limit`，删除本次 spill，源根不变 |

共享页只计一次。page gate 以页数乘 16 KiB 计费，partial page 也按完整页计费。memory gate 计列、索引、lineage、证据和临时工作区的实际字节。spill gate 计压缩前的逻辑字节，以便跨实现一致。`reserved`、`live` 和 `peak` 三种值都必须有独立字段。

`BudgetMeasure<T>`、`ResourceState<T>` 和 `BudgetReceipt` 是可序列化的公共类型。`reserved`、`live` 和 `peak` 各自带有独立的 `measured`、`indeterminate` 或 `unchecked` 状态。`measured` 必须有真实 `value`。`indeterminate` 可以有真实的 `lower_bound` 或 `upper_bound`，但不得有 `value`。`unchecked` 只有 `reason`。两种未测状态都必须省略未知数值，严禁用 `0`、空字符串或空数组表示未测预算。资源状态之间不得互相推断，例如 `reserved=measured` 不会使 `live` 或 `peak` 自动变为 measured。

预算回执的 JSON Schema 冻结如下。`page` 的值是 `PageCount`，`memory` 和 `spill` 的值是 `ByteCount`，三者在 JSON 中都为非负整数。`BudgetReason` 的序列化值也冻结，未知值必须拒绝。

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "urn:energon:v1.1:budget-receipt.schema",
  "title": "Energon v1.1 BudgetReceipt",
  "type": "object",
  "additionalProperties": false,
  "required": ["page", "memory", "spill"],
  "properties": {
    "page": { "$ref": "#/$defs/resourceState" },
    "memory": { "$ref": "#/$defs/resourceState" },
    "spill": { "$ref": "#/$defs/resourceState" }
  },
  "$defs": {
    "reason": {
      "type": "string",
      "enum": ["not_collected", "counter_unavailable", "read_failed", "overflow", "spill_unavailable"]
    },
    "measure": {
      "oneOf": [
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["state", "value"],
          "properties": {
            "state": { "const": "measured" },
            "value": { "type": "integer", "minimum": 0 }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["state", "reason"],
          "properties": {
            "state": { "const": "indeterminate" },
            "reason": { "$ref": "#/$defs/reason" },
            "lower_bound": { "type": "integer", "minimum": 0 },
            "upper_bound": { "type": "integer", "minimum": 0 }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["state", "reason"],
          "properties": {
            "state": { "const": "unchecked" },
            "reason": { "$ref": "#/$defs/reason" }
          }
        }
      ]
    },
    "resourceState": {
      "type": "object",
      "additionalProperties": false,
      "required": ["reserved", "live", "peak"],
      "properties": {
        "reserved": { "$ref": "#/$defs/measure" },
        "live": { "$ref": "#/$defs/measure" },
        "peak": { "$ref": "#/$defs/measure" }
      }
    }
  }
}
```

一个真实的未测资源层例如 `{"state":"unchecked","reason":"counter_unavailable"}`。它不能写成 `{"state":"measured","value":0}`。`indeterminate` 的上下界若同时出现必须满足 `lower_bound <= upper_bound`，实现还必须保留原始状态和 reason 到 `inspect` 回执及证据哈希中。

## 5. 四工具低 token 契约

四工具继续是 `inspect`、`eval`、`tx`、`output`。请求字段封闭，未知字段一律 fail-closed。v1.1 `mesh.quad_remesh` 使用下方的 delta-first 极简成功回执，legacy `mesh.remesh` 使用第 7.1 节冻结的 v1.0.1 兼容成功回执。工具入口只返回短状态，完整解释通过按需 inspect 主题获取。

### 5.1 inspect

`inspect` 是只读发现入口。请求最多 256 个 UTF-8 字节，必须是带 `topic` 字段的 JSON 对象，也可以附带 `id`。允许主题为 `core`、`ops`、`mesh.remesh`、`mesh.quad_remesh`、`mesh.quality`、`history`、`receipt`、`errors` 和 `export`。未知主题返回 `bad_args`。

响应最多返回主题、协议版本、能力、必要字段和短限制，目标为 512 tokens。大数组必须改为带 id 的二次查询，不能在默认响应中展开几何数据、lineage 或证据样本。

### 5.2 eval

`eval` 接受一个非空 key、一个 base revision、最多 64 个步骤和可选的提交后 output 子请求。`p` 可以是紧凑管道字符串，也可以是 JSON 步骤数组。规范化后两种表达必须得到同一 canonical plan hash。

单次请求上限为 8 KiB，单步参数上限为 2 KiB。`mesh.remesh` 和 `mesh.quad_remesh` 只能作为事务中的一个步骤。`policy`、`budget`、`assert` 和 `on_failure` 进入 canonical plan hash，不能在执行后补加。成功或失败都要占用 key，重复 key 只有在请求指纹完全相同的情况下才回放原回执。

### 5.3 tx

`tx` 只处理当前历史头的 undo 或 redo。请求只允许 `key`、`action`、`head` 三个字段，最多 256 个 UTF-8 字节。头不匹配返回 `stale_rev`，历史方向不能沿当前头遍历时返回 `unsupported`，不会猜测目标头。

### 5.4 output

`output` 读取固定 `at` revision，执行暂存、独立解码和回读。它不改变 scene revision，也不能修改质量证书。请求最多 1 KiB。文件发布失败时只重试 output，不重做原始 remesh 事务。若父事务已提交，output 失败的 scene 保持 `committed`，output 子回执使用 `ok=false` 和 `scene=unchanged`。

### 5.5 policy、budget、assert、on_failure

四项配置都必须显式出现于两个 remesh schema。`policy` 决定几何规则，不能隐藏默认值。`budget` 决定三层资源上限，不能从环境变量读取。`assert` 是有序数组，空数组必须显式写为 `[]`。`on_failure` v1.1 只允许 `mode=rollback` 和 `receipt=delta`，实现不得保留部分几何写入。

`assert` 的 metric 只能引用本次 `FrozenReference` 产生的 measured metric。`coverage_min` 必须在 `[0,1]` 内。任何涉及 indeterminate 或 unchecked 证书的 assert 都返回 `indeterminate`，并且事务按照 on_failure 回滚。

### 5.6 `mesh.remesh` 完整 JSON Schema

该 schema 描述 operation payload。旧 v1.0.1 的短参数会先经过兼容层补全，再按同一 schema 验证。所有 object 都设为 `additionalProperties=false`，因此未知字段 fail-closed。

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "urn:energon:v1.1:mesh.remesh.schema",
  "title": "Energon v1.1 mesh.remesh",
  "type": "object",
  "additionalProperties": false,
  "required": ["asset", "base_revision", "selection", "target_length_m", "policy", "budget", "assert", "on_failure"],
  "properties": {
    "asset": { "$ref": "#/$defs/assetId" },
    "base_revision": { "type": "integer", "minimum": 0 },
    "selection": { "$ref": "#/$defs/selection" },
    "target_length_m": { "type": "number", "exclusiveMinimum": 0, "maximum": 1000000000 },
    "policy": {
      "type": "object",
      "additionalProperties": false,
      "required": ["mode", "preserve_features", "max_rounds", "allow_partial"],
      "properties": {
        "mode": { "const": "triangle_v1_0_1" },
        "preserve_features": { "type": "boolean" },
        "max_rounds": { "type": "integer", "minimum": 1, "maximum": 12 },
        "allow_partial": { "type": "boolean" }
      }
    },
    "budget": { "$ref": "#/$defs/budget" },
    "assert": {
      "type": "array",
      "maxItems": 16,
      "items": { "$ref": "#/$defs/assertion" }
    },
    "on_failure": { "$ref": "#/$defs/onFailure" }
  },
  "$defs": {
    "assetId": {
      "type": "string",
      "pattern": "^[mg][1-9][0-9]*$",
      "maxLength": 32
    },
    "selection": {
      "oneOf": [
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "ids"],
          "properties": {
            "kind": { "const": "face" },
            "ids": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "type": "integer", "minimum": 0 } }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "ids"],
          "properties": {
            "kind": { "const": "vertex" },
            "ids": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "type": "integer", "minimum": 0 } }
          }
        }
      ]
    },
    "budget": {
      "type": "object",
      "additionalProperties": false,
      "required": ["page_limit", "memory_bytes", "spill_bytes"],
      "properties": {
        "page_limit": { "type": "integer", "minimum": 1 },
        "memory_bytes": { "type": "integer", "minimum": 1 },
        "spill_bytes": { "type": "integer", "minimum": 0 }
      }
    },
    "assertion": {
      "type": "object",
      "additionalProperties": false,
      "required": ["metric", "op", "value", "unit", "coverage_min"],
      "properties": {
        "metric": { "enum": ["changed", "faces", "vertices", "deviation_max", "wall_min_m", "hausdorff_max"] },
        "op": { "enum": ["eq", "ne", "lt", "le", "gt", "ge"] },
        "value": { "type": "number" },
        "unit": { "enum": ["count", "ratio", "m", "m2"] },
        "coverage_min": { "type": "number", "minimum": 0, "maximum": 1 }
      }
    },
    "onFailure": {
      "type": "object",
      "additionalProperties": false,
      "required": ["mode", "receipt"],
      "properties": {
        "mode": { "const": "rollback" },
        "receipt": { "const": "delta" }
      }
    }
  }
}
```

`mesh.remesh` 的 schema 允许三角形选择，但禁止 `quad`、`diagonal_policy`、`lineage_mode` 等四边形字段。`target_length_m` 不能接受带单位字符串，旧 pipe 入口的单位解析在兼容层完成，规范计划中只保留米制有限数。

### 5.7 `mesh.quad_remesh` 完整 JSON Schema

`mesh.quad_remesh` 要求固定的 `FrozenReference`，并且默认要求选中三角形全部配对。未知字段、未知策略值和未知保留位都在预检阶段拒绝。

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "urn:energon:v1.1:mesh.quad_remesh.schema",
  "title": "Energon v1.1 mesh.quad_remesh",
  "type": "object",
  "additionalProperties": false,
  "required": ["asset", "base_revision", "selection", "reference", "policy", "budget", "assert", "on_failure"],
  "properties": {
    "asset": { "$ref": "#/$defs/assetId" },
    "base_revision": { "type": "integer", "minimum": 0 },
    "selection": { "$ref": "#/$defs/selection" },
    "reference": { "$ref": "#/$defs/reference" },
    "policy": { "$ref": "#/$defs/quadPolicy" },
    "budget": { "$ref": "#/$defs/budget" },
    "assert": {
      "type": "array",
      "maxItems": 16,
      "items": { "$ref": "#/$defs/assertion" }
    },
    "on_failure": { "$ref": "#/$defs/onFailure" }
  },
  "$defs": {
    "assetId": {
      "type": "string",
      "pattern": "^m[1-9][0-9]*$",
      "maxLength": 32
    },
    "selection": {
      "oneOf": [
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "ids"],
          "properties": {
            "kind": { "const": "face" },
            "ids": { "type": "array", "minItems": 2, "uniqueItems": true, "items": { "type": "integer", "minimum": 0 } }
          }
        },
        {
          "type": "object",
          "additionalProperties": false,
          "required": ["kind", "ids"],
          "properties": {
            "kind": { "const": "vertex" },
            "ids": { "type": "array", "minItems": 3, "uniqueItems": true, "items": { "type": "integer", "minimum": 0 } }
          }
        }
      ]
    },
    "reference": {
      "type": "object",
      "additionalProperties": false,
      "required": ["source_asset", "source_revision", "topology_hash", "feature_graph_hash", "selection_hash", "coordinate_frame", "tolerance", "sample_plan"],
      "properties": {
        "source_asset": { "$ref": "#/$defs/assetId" },
        "source_revision": { "type": "integer", "minimum": 0 },
        "topology_hash": { "$ref": "#/$defs/hash" },
        "feature_graph_hash": { "$ref": "#/$defs/hash" },
        "selection_hash": { "$ref": "#/$defs/hash" },
        "coordinate_frame": {
          "type": "object",
          "additionalProperties": false,
          "required": ["handedness", "up", "unit", "source_to_canonical"],
          "properties": {
            "handedness": { "const": "right" },
            "up": { "const": "+Y" },
            "unit": { "const": "m" },
            "source_to_canonical": { "type": "array", "minItems": 16, "maxItems": 16, "items": { "type": "number" } }
          }
        },
        "tolerance": {
          "type": "object",
          "additionalProperties": false,
          "required": ["position_m", "normal_cos", "coverage_min"],
          "properties": {
            "position_m": { "type": "number", "exclusiveMinimum": 0 },
            "normal_cos": { "type": "number", "minimum": -1, "maximum": 1 },
            "coverage_min": { "type": "number", "minimum": 0, "maximum": 1 }
          }
        },
        "sample_plan": {
          "type": "object",
          "additionalProperties": false,
          "required": ["checker", "version", "sample_ids", "weights"],
          "properties": {
            "checker": { "type": "string", "minLength": 1, "maxLength": 64 },
            "version": { "type": "integer", "minimum": 1 },
            "sample_ids": { "type": "array", "uniqueItems": true, "items": { "type": "integer", "minimum": 0 } },
            "weights": { "type": "array", "items": { "type": "number", "exclusiveMinimum": 0 } }
          }
        }
      }
    },
    "quadPolicy": {
      "type": "object",
      "additionalProperties": false,
      "required": ["mode", "pairing", "require_full_pairing", "preserve_features", "constraint_bits", "diagonal_policy"],
      "properties": {
        "mode": { "const": "quad_v1_1" },
        "pairing": { "const": "shared_edge_v1" },
        "require_full_pairing": { "const": true },
        "preserve_features": { "type": "boolean" },
        "constraint_bits": { "type": "integer", "minimum": 0, "maximum": 255 },
        "diagonal_policy": { "const": "stable_id_pair_lexicographic_v1" }
      }
    },
    "budget": {
      "type": "object",
      "additionalProperties": false,
      "required": ["page_limit", "memory_bytes", "spill_bytes"],
      "properties": {
        "page_limit": { "type": "integer", "minimum": 1 },
        "memory_bytes": { "type": "integer", "minimum": 1 },
        "spill_bytes": { "type": "integer", "minimum": 0 }
      }
    },
    "assertion": {
      "type": "object",
      "additionalProperties": false,
      "required": ["metric", "op", "value", "unit", "coverage_min"],
      "properties": {
        "metric": { "enum": ["quad_count", "paired_triangles", "rejected_triangles", "deviation_max", "wall_min_m", "hausdorff_max"] },
        "op": { "enum": ["eq", "ne", "lt", "le", "gt", "ge"] },
        "value": { "type": "number" },
        "unit": { "enum": ["count", "ratio", "m", "m2"] },
        "coverage_min": { "type": "number", "minimum": 0, "maximum": 1 }
      }
    },
    "onFailure": {
      "type": "object",
      "additionalProperties": false,
      "required": ["mode", "receipt"],
      "properties": {
        "mode": { "const": "rollback" },
        "receipt": { "const": "delta" }
      }
    },
    "hash": {
      "type": "string",
      "pattern": "^sha256:[0-9a-f]{64}$"
    }
  }
}
```

`sample_ids` 和 `weights` 必须等长。Schema 负责结构约束，adapter 还必须在预检验证它们的长度、hash 绑定、坐标矩阵可逆性和 `constraint_bits` 未使用保留位。Schema 通过不等于事务可以执行。

### 5.8 delta-first receipt

v1.1 `mesh.quad_remesh` 的常规成功回执严格只有 `delta`、`ok`、`scene`、`certificate_id` 四个字段。该四字段回执的 `delta` 保留 `asset`、`from_rev`、`to_rev`、`geometry` 和最小 `counts`，`geometry` 固定为 `quad`，四个字段之外的 legacy 字段全部省略。`certificate_id` 是按需调用 `inspect({"topic":"receipt","id":...})` 获取预算、质量和证据详单的句柄。

v1.1 `mesh.quad_remesh` 失败回执把 `delta` 放在第一个键，只保留 `asset`、`from_rev` 和 `geometry`，然后是 `ok=false`、`scene`、`error` 和 `recovery`。失败时不得出现 `to_rev` 或 `certificate_id`。质量、预算和 lineage 详单均通过 `inspect` 查询，不能塞回常规成功线缆。legacy `mesh.remesh` 的失败回执继续遵守 v1.0.1 既有错误回执契约。

```json
{
  "delta": {
    "asset": "m7",
    "from_rev": 18,
    "to_rev": 19,
    "geometry": "quad",
    "counts": {"quads": 1024, "triangles": 0}
  },
  "ok": true,
  "scene": "committed",
  "certificate_id": "c19"
}
```

上面的示例按紧凑 JSON 序列化测量。完整 MCP JSON-RPC 成功线缆回包如下，`structuredContent` 直接承载上述完整回执，`content[0].text` 只返回状态摘要。

```json
{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"ok:committed"}],"structuredContent":{"delta":{"asset":"m7","from_rev":18,"to_rev":19,"geometry":"quad","counts":{"quads":1024,"triangles":0}},"ok":true,"scene":"committed","certificate_id":"c19"}}}
```

成功摘要的 CLI 紧凑 JSON 形式是 `{"ok":true,"scene":"committed","changed":1,"rev":19}`，MCP `content[0].text` 形式是 `ok:committed`。使用 `o200k_base` 和 `cl100k_base` 双编码器对以上固定紧凑字符串实测，结果如下。两种编码器都必须通过 M3-V1 的既有门槛，不能因为 remesh 增加例外或放宽门槛。

| 口径 | `o200k_base` | `cl100k_base` | 门槛 |
| --- | ---: | ---: | ---: |
| CLI 成功摘要 JSON | 18 | 18 | ≤ 80 |
| MCP `content[0].text` 成功摘要 | 4 | 4 | ≤ 80 |
| 完整 MCP JSON-RPC 成功线缆回包 | 83 | 83 | ≤ 100 |

计量口径与[格式与指标](08-limits-and-metrics.md)相同。它测量无空白的完整 JSON-RPC 响应，包含 `content` 和 `structuredContent`，不删去证据字段来换取预算。`certificate_id` 详单和大数组只能由后续 `inspect` 请求按需拉取。

## 6. OBJ、PLY、GLB 导出与回读

所有格式的导出都读取固定 `MeshAsset` revision，并按以下顺序执行。先验证内存中的 `QuadMesh`，再写入暂存文件，独立 decoder 读取暂存文件，比较 topology、attributes、lineage、metadata 和证据 hash，最后发布目标。任何阶段失败都保留源根不变。已提交编辑的 output 失败只产生 output 子回执，不回滚编辑。

### 6.1 共同导出规则

- 只导出 `QuadTopology::quads` 中的四元组。三角形 fallback、polygon fan 和隐式补面都禁止。
- 顶点、面、面角属性和 lineage 都按 canonical ordering 输出。输出顺序不得由 hash map、线程调度或文件系统目录顺序决定。
- 每个格式都必须回读检查顶点数量、quad 数量、稳定 vertex ID、quad canonical winding、属性值的允许二进制误差、topology hash 和 lineage hash。
- 回读只接受目标格式声明的版本键。未知 `energon` metadata 版本返回 `unsupported`，不猜测语义。
- `QualityExportSummary` 的 `schema=quad-quality/v1`、`state`、条件性的 `coverage`、`reason` 和 `evidence_hash` 是 OBJ、PLY、GLB 共用的持久化契约。`measured` 必须有有限 `coverage` 和非全零 `evidence_hash`，并省略 `reason`。`indeterminate` 和 `unchecked` 必须有 `reason`，并省略 `coverage` 与 `evidence_hash`。没有证据时不得写全零 hash、零 coverage 或空 reason 冒充值。

decoder 的输入契约是 `verify_export(expected_metadata, bytes)`。`expected_metadata` 必须来自导出所引用的固定 `MeshAsset` revision，`bytes` 必须包含本格式规定的 schema、拓扑、lineage 和 quality 摘要。独立 decoder 先从 `bytes` 重建 observed metadata，再与 expected metadata 逐字段比较。OBJ 和 PLY 不接受 sidecar、外部 receipt 或调用方单独提供的 quality 状态来补齐文件缺失字段。文件自身缺少或重复 quality 字段时回读失败。

### 6.2 OBJ 四边形

OBJ exporter 使用单个 `f` 记录表示一个 quad，记录始终有四个顶点索引。顶点行按 stable vertex ID 升序。`vt` 和 `vn` 各自按独立 canonical corner key 排序，面 token 使用 `v/vt/vn` 的组合索引。缺失的可选属性不生成伪造索引。

每个面保持 `QuadTopology` 的 canonical winding。OBJ 不支持原生 extras，因此 exporter 在文件头写入版本化注释键，并在回读时验证这些键。

- `# energon.schema=quad-obj/v1`
- `# energon.topology_hash=sha256:<64 lowercase hex>`
- `# energon.lineage_hash=sha256:<64 lowercase hex>`
- `# energon.diagonal_policy=not_applicable`
- `# energon.asset_revision=<u64>`
- `# energon.quality_schema=quad-quality/v1`
- `# energon.quality_state=measured|indeterminate|unchecked`
- `# energon.quality_coverage=<finite ratio>` (only for `measured`)
- `# energon.quality_evidence_hash=sha256:<64 lowercase hex>` (only for `measured`)
- `# energon.quality_reason=<reason>` (only for `indeterminate` or `unchecked`)

OBJ 的 quality 注释键是文件内唯一的质量摘要。`measured` 必须同时出现 coverage 和 evidence hash，另外两态必须只出现 reason。注释键重复、条件字段错误、缺失、值格式错误或版本不匹配都返回 `bad_args`。OBJ 回读不得把四边形拆成三角形后丢弃原四元组。材质与纹理引用仍按[四入口协议](03-agent-protocol-v1.md)的 OBJ 规则处理。

### 6.3 PLY 四边形

PLY exporter 固定写出 `element vertex` 和 `element face`。每个 face 的 list count 必须为 `4`，索引类型固定为 little-endian `uint32`。ASCII PLY 也必须按照同样的属性和面顺序输出。属性顺序冻结为 position、normal、UV、color、material、group，面角属性在四角连续列出。

PLY header 的版本化注释键如下。

- `comment energon.schema quad-ply/v1`
- `comment energon.topology_hash sha256:<64 lowercase hex>`
- `comment energon.lineage_hash sha256:<64 lowercase hex>`
- `comment energon.asset_revision <u64>`
- `comment energon.quality_schema quad-quality/v1`

PLY 还必须包含一个受控扩展元素，且只能有一行。它的 header 固定如下。

```text
element energon_quality 1
property uchar state_code
property list uchar float coverage
property list uchar uchar evidence_hash
property list uchar uchar reason_utf8
```

`state_code` 为 `0=measured`、`1=indeterminate`、`2=unchecked`。`measured` 行的 `coverage` 列表恰好有一个有限 f32，`evidence_hash` 列表恰好有 32 个字节，`reason_utf8` 列表为空。另两态的 coverage 和 evidence_hash 列表都为空，reason 列表包含 canonical lower-snake-case UTF-8 reason。ASCII 与 little-endian binary PLY 都使用相同字段、顺序和列表计数。缺少扩展元素、重复元素、未知 state code、错误列表计数或全零 evidence hash 都返回 `bad_args`。

回读必须拒绝 list count 不为 4、越界索引、重复顶点、缺失必需的 metadata 或四元组绕序变化。PLY 的 quality 和 evidence 只从上述文件内扩展元素读取，不能用外部 `QuadExportMetadata` receipt 补齐。缺失证书必须在导出前以 `unchecked` 和明确 reason 写入文件，不能填零。

### 6.4 GLB 四边形与确定性对角线排序

glTF 2.0 的 primitive 仍以 `mode=4` 编码三角形。每个 quad 恰好生成两个三角形，quad 数量和 lineage 通过 extras 恢复。GLB exporter 不使用 triangle strip、primitive restart 或隐式索引重排。

每个 quad 先将四个顶点旋转到 stable vertex ID 最小者开头，并保持 canonical winding。两个候选对角线分别取其端点 stable ID 排序后的二元组。选择字典序较小的二元组作为对角线，策略键固定为 `stable_id_pair_lexicographic_v1`。选择 `(a,c)` 时输出 `[a,b,c]`、`[a,c,d]`，选择 `(b,d)` 时输出 `[b,c,d]`、`[b,d,a]`。相同 stable ID 不允许出现，因此该比较总能确定唯一结果。

GLB 的 JSON 根对象和每个 quad primitive 使用版本化 extras 键。根级结构冻结如下。

```json
{
  "extras": {
    "energon": {
      "quad_export": {
        "schema": "quad-glb/v1",
        "asset_id": "m7",
        "revision": 19,
        "topology_hash": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "lineage_hash": "sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "diagonal_policy": "stable_id_pair_lexicographic_v1",
        "quad_count": 1024,
        "quality_schema": "quad-quality/v1",
        "quality_state": "measured",
        "quality_coverage": 1,
        "quality_evidence_hash": "sha256:fedcbafedcbafedcbafedcbafedcbafedcbafedcbafedcbafedcbafedcbafedcba"
      }
    }
  }
}
```

每个 mesh primitive 的 extras 使用以下键结构。

- `energon.quad_export.schema` 必须是 `quad-glb/v1`。
- `energon.quad_export.diagonal_policy` 必须是 `stable_id_pair_lexicographic_v1`。
- `energon.quad_export.quad_index` 是 canonical quad 序号。
- `energon.quad_export.source_triangles` 是升序的两个源三角形 ID。
- `energon.quad_export.source_order` 是 `0` 或 `1`，表示 quad winding 中的源三角形顺序。

GLB 根 extras 也必须遵守 `QualityExportSummary` 的条件字段规则。`measured` 使用 `quality_schema`、`quality_state`、`quality_coverage` 和 `quality_evidence_hash`，而 `indeterminate` 或 `unchecked` 使用 `quality_schema`、`quality_state` 和 `quality_reason`，省略 coverage 与 evidence hash。三种格式因此共享同一状态、版本和证据语义。

GLB 回读先读取 extras，再按 diagonal policy 将两个三角形重建成 quad，最后比较 `source_triangles`、`source_order`、topology hash 和 lineage hash。缺少 extras、两个三角形不能按 policy 配对、对角线顺序与 stable ID 规则不符或 extras 版本未知时返回 `unsupported`，不把文件降级为普通三角网格。

### 6.5 回读证据

回读必须返回独立证据，其中包括格式、schema 版本、文件字节 hash、拓扑 hash、lineage hash、属性比较结果、quad 数量、三角编码数量和质量状态。回读证据的 hash 进入 output receipt，不覆盖编辑事务原有的质量 evidence hash。

## 7. v1.0.1 兼容策略与迁移

### 7.1 兼容锁

v1.0.1 客户端继续使用四工具、旧的三角形 `mesh.remesh`、旧的 `mesh-v1` 输出和原有 key 幂等规则。v1.1 adapter 必须在 `inspect` 的 capability 中公布 `mesh.quad_remesh`，旧客户端看不到该能力时继续走三角路径。

兼容规则如下。

1. 旧 `mesh.remesh` 请求只能生成三角形，成功回执的 `geometry` 只能是 `triangle`，且不得出现 `quads` 字段。
2. 旧目标长度、选择消费、12 轮上限、边界与缝锁定、无变化版本语义保持不变。
3. legacy `mesh.remesh` 成功回执单独沿用 v1.0.1 schema，保留 `tx`、`rev`、`changed`、`revisions`、`remeshes` 及既有可选冷历史扩展字段 `source`、`cold_pages`、`verified_pages`。v1.1 只增量附加 `delta.geometry="triangle"` 和 `certificate_id`，不改变旧字段含义，也不转换为四字段极简回执。
4. 旧 key 的 fingerprint 不包含 adapter 注入的默认字段，因此升级 adapter 不会把同一旧请求视为新请求。
5. 旧对象只能在显式迁移事务中成为 quad source。自动把 triangle asset 标记为 quad asset 是禁止行为。
6. 旧错误码继续按[迁移手册](09-migration.md)解释。新 quad 约束不能重用旧 `mesh.remesh` 的成功状态。

legacy `mesh.remesh` 的成功回执示例如下。`source`、`cold_pages` 和 `verified_pages` 在 v1.0.1 中按冷历史路径需要出现，其他可选冷历史扩展字段也按原语义保留。`revisions` 继续承担对象版本映射，新增 `delta` 只声明三角形几何，`certificate_id` 指向按需查询的证书详单。

```json
{
  "ok": true,
  "scene": "committed",
  "tx": "t1",
  "rev": 1,
  "changed": 1,
  "revisions": {"m1": 2},
  "remeshes": [
    {
      "step": 2,
      "status": "in_range",
      "rounds": 1,
      "splits": 1,
      "collapses": 0,
      "flips": 0,
      "moves": 0,
      "in_range": 1,
      "editable": 1,
      "blocked_features": 0,
      "selected_faces": 2
    }
  ],
  "source": "cold",
  "cold_pages": 2,
  "verified_pages": 2,
  "delta": {"geometry": "triangle"},
  "certificate_id": "c19"
}
```

### 7.2 triangle 到 quad 迁移

迁移必须从 `MeshAsset.mesh = MeshGeometry::Triangle(TriangleMesh)` 的固定 revision 开始，生成 `FrozenReference`，冻结 selection 和 FeatureGraph，然后执行 `mesh.quad_remesh`。成功结果必须是新的 `MeshAsset.mesh = MeshGeometry::Quad(QuadMesh)` revision。迁移过程不能修改 source asset，也不能把未配对三角形包装成退化 quad。

迁移失败时 source root、scene revision、history head、selection 和外部文件都保持不变。迁移成功时发布新的 quad asset revision，lineage 中记录 source asset ID、source revision 和每对源三角形。撤销和重做切换完整 MeshAsset 根，不逐组件重放。

### 7.3 版本键

v1.1 的 schema 版本与导出版本分别管理。

| 范围 | 版本键 | 兼容要求 |
| --- | --- | --- |
| operation payload | `energon-remesh/v1.1` | 未知小版本和未知字段 fail-closed |
| quad JSON Schema | `mesh.quad_remesh/v1` | 结构改变时提升主版本 |
| OBJ | `quad-obj/v1` | 只接受 v1 |
| PLY | `quad-ply/v1` | 只接受 v1 |
| GLB extras | `quad-glb/v1` | 只接受 v1 |
| FeatureGraph hash | `energon.feature-graph.v1` | 编码改变时提升 hash domain |

## 8. Bi-MDF clean-room 来源边界

完整论文引用、数学变量登记、Hard Denylist、候选依赖准入和当前 `Cargo.lock` 基准见 [v1.1 Remesh Clean-Room Provenance 与许可证台账](11-remesh-v1.1-provenance.md)。

Bi-MDF 的实现只能在 clean-room 边界内形成。E0-01 冻结的允许来源与禁止来源如下。

### 8.1 允许来源

- 本仓库已有的 API、测试、fixture、错误码和稳定输出，按仓库许可证使用。
- 公开论文、标准、公开算法描述和公开数据集说明，只能提取概念、数学定义、输入输出契约和独立测试向量。
- 对公开实现进行黑盒行为观察，只记录输入、输出、错误和性能，不复制源码、注释、符号名或内部布局。
- 由项目维护者独立编写的参考实现、性质测试和 canonical fixture。

### 8.2 禁止来源

- 复制或改写不可公开的 Bi-MDF 源码、私有 header、内部测试、模型权重或未授权二进制。
- 将反编译、反汇编或调试得到的私有实现细节转写为生产代码或接口。
- 从候选库复制实现后只改命名、格式或常量。
- 把第三方实现的内部类型、hash 算法或错误细节当作 Energon 的既定契约。

### 8.3 clean-room 交接记录

specification room 只维护本 RFC、公开资料索引、测试向量和失败样本。implementation room 只接收版本化契约、输入输出样本和许可证清单。两边交接必须记录来源类型、日期、摘要 hash 和审查人。交接包不得包含第三方源码或反编译产物。

若无法证明某段代码的 clean-room 来源，候选实现不得进入主线 A 或主线 B，也不得进入 release artifact。来源不确定性本身不作为 `unchecked` 质量证书的理由，它是工程准入失败。

## 9. E0-02 稀疏候选准入

`nalgebra-sparse`、`sprs` 和 `faer` 只是 E0-02 候选，E0-01 不引入依赖。每个候选必须单独提交准入报告，报告记录版本、许可证、feature flags、平台、编译器、数值后端和 clean-room 声明。

候选准入条件如下。

1. 许可证必须属于白名单 `MIT`、`Apache-2.0`、`BSD-2-Clause` 或 `BSD-3-Clause`，并且依赖树无未审查的传递依赖。GPL、GPLv2、GPLv3、LGPL、AGPL 及其同族许可证一律拒绝，非商业许可和未知许可一律拒绝。
2. 候选不得引入 Gurobi 或任何专有商业求解器。求解器实现、运行时和传递依赖都必须满足同一许可证白名单，许可证边界不能由 feature flag、动态加载或部署环境绕过。
3. 对同一 canonical CSR/CSC 输入，排序、重复项合并、零项处理和失败结果完全确定。
4. 求解器必须能返回残差、迭代次数、条件失败和非有限结果，不能只返回一个可能错误的向量。
5. f64 参考结果与候选结果的相对残差必须不高于 `1e-9`，绝对残差必须不高于 `1e-11`，测试矩阵覆盖 SPD、非 SPD、奇异、病态和空行。
6. 不得改变 FeatureGraph、selection、lineage 或 MeshAsset 的 hash。候选只能接收规范化数值矩阵，并返回带证据的结果。
7. 矩阵构建、排序和释放都必须纳入 page、memory、spill 预算。候选内部无法计量的常驻分配直接拒绝。
8. 在主线 A 和主线 B 的确定性测试中，重复运行 20 次的输出 hash 必须完全相同。
9. 若候选使用 unsafe、线程池或平台特定 BLAS，必须提供可关闭的确定性配置和等价的离线参考路径。

`nalgebra-sparse` 适合作为结构化稀疏矩阵表示候选，`sprs` 适合作为轻量 CSR/CSC 候选，`faer` 适合作为分解和数值内核候选。以上只是候选方向，不代表准入或最终选择。任何候选通过后仍要运行完整的 OBJ、PLY、GLB 回读和事务回滚验收。

## 10. 主线质量门槛与 Release 门槛

### 10.1 主线 A 与主线 B

主线 A 验证契约正确性，主线 B 验证几何质量和资源证据。两条主线都必须在同一基线、同一 fixture manifest 和同一协议版本上运行，不能用一条主线的成功覆盖另一条主线的失败。

| 主线 | 必过内容 | 失败处理 |
| --- | --- | --- |
| A · contract | JSON Schema、未知字段拒绝、FeatureGraph canonical hash、user mark 隔离、事务单根发布、13 项错误码阶段、失败回滚、OBJ/PLY/GLB 回读 | 阻止合入，不能降低 assert 或改为 unchecked |
| B · geometry | quad 配对、绕序、属性保留、lineage provenance、measured 覆盖率、预算 receipt、格式确定性、重复运行 hash | 阻止发布，不能把 indeterminate 转为 measured |

A 的失败率必须为 0。B 的几何质量按 eligible case 统计，任何被过滤的输入都必须记录明确 eligibility reason，不允许静默跳过。

### 10.2 数据集通过率

通过率分母是 manifest 中解析成功、单位和坐标系明确、至少包含两个可配对三角形且通过基础拓扑预检的 eligible case。解析失败和不具备任务前提的样本单独报告，不能从分母中删除后再次计数。

| 数据集 | A contract 通过率 | B geometry 通过率 | 额外要求 |
| --- | ---: | ---: | --- |
| ABC | 100% | 至少 99.0% | 失败样本必须有 deterministic error receipt，成功样本必须三种格式回读通过 |
| Thingi10K | 100% | 至少 98.0% | 非流形、开放边和 UV seam 必须按 FeatureGraph 隔离，禁止自动焊接 |
| `1111.ply` | 100% | 100% | 作为固定回归包，不能改变 quad 顺序、lineage hash 或 GLB 对角线结果 |

任何一项低于门槛都阻止 release candidate。提高通过率时不能放宽 user mark、unknown field、质量三态或事务回滚规则。

### 10.3 Release-only 性能与 RSS 门槛

性能门槛只适用于 Release 构建和固定硬件 manifest。Debug、sanitizer、coverage、解释器和网络文件系统运行只用于诊断，不计入 release 结论。每个规模至少运行 10 次，丢弃第一次 warm-up，报告 p50、p95、峰值 RSS、page peak、spill peak 和输出 hash。

- 100,000 个源三角形的 `mesh.quad_remesh` p50 墙钟时间必须不高于 2 秒，p95 必须不高于 3 秒。
- 1,000,000 个源三角形的 p50 墙钟时间必须不高于 30 秒，p95 必须不高于 45 秒。
- 1,000,000 个源三角形的峰值 RSS 必须不高于 4 GiB，并且不高于请求 `memory_bytes` 的 1.25 倍。
- `spill_peak` 必须不高于请求 `spill_bytes`。page peak 必须不高于请求 `page_limit`。
- 同一 Release manifest 的 p95 相比上一个签收版本不得回退超过 10%。若硬件 manifest 改变，必须重新建立基线，不能沿用旧结论。
- 性能失败返回 `resource_limit` 或专用 benchmark failure 记录，不得改变生产回执中的质量状态或隐藏 RSS 峰值。

## 11. 13 项错误码、触发阶段与回滚语义

Remesh 适配器冻结以下 13 项错误码。它们与旧 adapter 的 `Code` 枚举保持同名。`detail` 可以提供更细的原因，但不得把 detail 变成新的主错误码。

| 错误码 | 触发阶段 | 触发条件 | 回滚与回执 |
| --- | --- | --- | --- |
| `bad_args` | parse、preflight、domain validation | JSON 结构、类型、范围、未知字段、保留 bit、非法 mesh 内容或 hash 绑定错误 | 没有 private root，`scene=aborted`、`changed=0` |
| `assert_failed` | quality/assert | measured metric 明确违反 assert | 有 private root 时 `scene=rolled_back`，否则 `aborted`，`changed=0` |
| `indeterminate` | quality/assert | 质量证书为 indeterminate 或 unchecked，或证据不足以执行 assert | 丢弃 private root，`scene=rolled_back` 或 `aborted`，不发布证书为 measured |
| `undefined_metric` | quality/assert | metric 对当前拓扑无定义，例如空面、退化面或分母为零 | 丢弃 private root，`scene=rolled_back` 或 `aborted` |
| `unsupported` | capability、domain、output | 算子、格式、版本、策略或回读能力不支持 | 不开始不可回滚操作，`scene=aborted` 或 output `scene=unchanged` |
| `non_atomic` | preflight | 请求把编辑和不可回滚外部发布绑定为一个事务，或目标格式无法原子发布 | 不创建 private root，`scene=aborted` |
| `stale_rev` | preflight、commit、output | base revision、source revision、at revision 或 history head 已变化 | 丢弃 private root，`scene=aborted` 或 `unchanged`，源根不变 |
| `stale_selection` | preflight、selection validation | selection 的 source revision、topology hash 或成员 hash 不匹配 | 丢弃 private root，`scene=aborted` |
| `stale_view` | preflight、selection validation | 选择依赖的 view revision 或相机快照已变化 | 丢弃 private root，`scene=aborted` |
| `empty_selection` | domain validation | 目标为空或 vertex selection 不能覆盖完整三角形 | 不写入 private root，`scene=aborted` |
| `resource_limit` | budget gate、checker、output | page、memory、spill、记录数、时间或 RSS 超过显式预算 | private root 和本次 spill 都丢弃，`scene=rolled_back` 或 `aborted` |
| `session_expired` | preflight | 会话、句柄或冷页租约已经过期 | 不创建 private root，`scene=aborted` |
| `unit_unknown` | preflight、coordinate validation | 物理阈值缺少单位或 source-to-canonical 变换不可用 | 不创建 private root，`scene=aborted` |

触发阶段的顺序固定为 parse、preflight、selection、budget、domain、quality、commit、output。只要更早阶段已经确定错误，就不得用更晚阶段的错误码覆盖它。失败回执中的 `first_error_step` 指向规范计划中的一基步骤，`delta.from_rev` 可以出现，`delta.to_rev` 不得在失败时出现。

### 11.1 回滚状态

- `aborted` 表示在共享写入前失败，没有发布过 private root。
- `rolled_back` 表示已经产生 private root 或暂存写入，随后完整丢弃并复核源根仍然相同。
- `unchanged` 表示 output 阶段或无变化成功，不改变 scene revision。
- `committed` 只表示 MeshAsset 根已经发布。它不代表 output 文件已经发布。

`on_failure.mode=rollback` 对 13 项错误码都有效。没有任何错误码可以把局部 quad、局部属性、局部 lineage 或部分历史发布出去。

## 12. 文档校验

本 RFC 的实现 worker 必须执行以下纯文档校验。

1. 提取所有 `json` fenced blocks，用标准库 JSON parser 逐块解析。JSON Schema 本身也必须是合法 JSON。
2. 提取 Markdown 相对链接，确认目标文件或同一文件中的 anchor 存在。代码块内的示例路径不计为 Markdown 链接。
3. 在全量 diff 中执行绝对本地路径黑名单扫描，用户主目录和临时目录前缀都必须为零命中。
4. 执行 `git diff --name-only`，结果只允许 `docs/10-remesh-v1.1-rfc.md` 和可选的 docs 索引页。
5. 执行 `git status --short --ignored -b`，确认分支、ignored 状态和剩余工作树内容。
6. 不运行完整 Rust 构建。Rust 伪代码只用于冻结签名，不要求当前提交立即编译。

本节描述的是交付校验，不是运行时策略。提交和推送仍须使用普通 commit 与普通 push，不得 force-push、开 PR 或合入主线。
