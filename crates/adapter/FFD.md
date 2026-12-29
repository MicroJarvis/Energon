# M2-N2 · Lattice FFD

`inspect` 的 `deform` 和 `deform.ffd` 主题分别描述命名形式和位置形式。以下 Python 片段生成等价的 eval 参数。两种写法都支持 CLI 和 MCP，共用校验器、事务和幂等键。

```python
import json

cage = [[4, 4, 4], [-1, -1, -1], [1, 1, 1], [["10mm", 0, 0]] * 64]
params = dict(kind="ffd", space="world", cage=cage, mode="geodesic",
              radius="60cm", controls=[4], fixed=[0, 1])
named = dict(key="handle", p=[dict(op="on", args=["m1", 1]),
                              dict(op="deform", args=["whole", params])])
pipe = dict(key="handle", p='m1@1|deform.ffd("whole","world",'
            + json.dumps(cage) + ',"geodesic","60cm",[4],[0,1])')
```

- 本步读取当前对象的事务草稿。`whole` 需要没有活动选区，`selection` 限定非空顶点或 splat 选区。控制与固定行号、距离模式、半径和冲突语义沿用 `weight.field`。每步重建权重，测地只支持网格。固定区、笼外和未选中行不写页。回执 `changed` 按实际发生 f32 变化的行计数。
- 笼为闭盒，`local` 指扣除导入原点后的规范坐标，`world` 指规范世界坐标。长度支持米数或带单位字符串。分辨率各轴至少 4，偏移数组长度恰为 nx × ny × nz，行号为 x + nx × (y + ny × z)。每个三元组均为位移。每轴有 n−3 个等距区间，首末节点各重复四次。仿射位移按相邻三个内侧节点的平均坐标（Greville 横坐标）赋给控制点。
- Rust 入口为 `energon_domain::deform::ffd::Lattice::new`。用 `eval_and_jacobian(p)` 在笼坐标求值，或用 `eval_local(p, origin)` 指明局部坐标原点。返回 `Sample { u, ju }`，`ju.at(i, j)` 为 ∂uᵢ/∂xⱼ。`weighted` 接受 N1 样本，返回 w u 和 w Ju + u ⊗ ∇w。得到形变梯度还须加单位矩阵。固定权重硬归零。笼外 u 和 Ju 严格为零，边界取笼内多项式及其单侧导数。非零边界位移可能在笼外产生跳变。
- 需要判定体积或方向时调用 `Lattice::deformation(p, origin, w)`。它对输入浮点数的确切值进行展开运算，在同一正分母下合并样条、权重乘积和单位阵。`determinant_sign()` 与 `above_minimum_determinant()` 直接比较分子。返回的 `Sample`、`Deformation::gradient()` 和伸长比使用舍入后的浮点数，从这些值重建行列式可能丢失接近零的符号。面检查使用实际写入的 f32 坐标和精确余子式，未选中的行按恒等处理。
- 输入错误、约束冲突、非有限计算、行上的 det(F) ≤ 0.05 或伸长比 > 10、检测到的离散翻面均拒绝整批。伸长比 > 5 时报告测量警告。对顶点位置有变化且原先非退化的每个面，以三个顶点各自的局部梯度传输原法向，要求与最终 f32 顶点形成的新法向的点积均严格为正。行和面检查不能证明整个连续空间无折叠或无自交。
- N2 写入网格位置和已知世界坐标的高斯中心。SH、协方差、绑定和渲染不在本步骤内。没有跨批可变笼句柄。控制集发生变化时需重新给出完整参数。

数值回归见 `crates/domain/tests/ffd.rs`。五点中心差分只读取位移，边界改用笼内五点单边式。跨简单内节点时分段多项式仅 C²，偏心跨节点的模板按二阶误差缩短步长。指定文档未给出 Ju 的独立数值门槛，本实现将每个偏导的绝对差限定在 10⁻⁸ 内，仿射重现绝对差限定在 10⁻¹³ 内。常量平移逐值相等，零位移和零导数检查正零位模式。M04、X01 合成测试仅验证位置。冷页回归可在常规 `tools/test_cold_history.py` 命令后加 `--ffd`，使每路 9216 次位置提交全部经过控制格。
