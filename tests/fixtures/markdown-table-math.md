| 语言原语 | 编译器增量区域 | 结构身份来源 | 运行时零开销/截断机制 |
| --- | --- | --- | --- |
| 有序持久集合 | `Region::MapOp(kind, input, fn, cmp)` | 集合内持久化 `Ord` 键的物理/语义等价性 | `MapSlice` $O(\log N)$ 窗口截取 + `TreeDiffStep` $O(|\Delta| \log N)$ 增量维护 |

| 测试场景 | 规模 $N$ | 关键操作与单步实测工作量 / 分配 | 增量输出与复杂度验证 | 等价性 |
| --- | --- | --- | --- | --- |
| **Scenario G（Workbench v2 完整 `IO` 闭环）** | 50,000 | `offscreen`: `80 objs`；`scroll+1`: `468 objs`；`inview_edit`: `243 objs` | `100x` 规模跨越严格对齐 $O(|\Delta|\log N)$ 与 $O(1)$ 兄弟跳过 | PASS |
