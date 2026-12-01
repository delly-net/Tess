# Tess

Tess 是面向 AI 编写的 CLI 编程语言：零歧义语法、静态全量推导、AOT 原生执行、结构化诊断。

- 语言规范：[`design/grammar/Tess基础语法规范.md`](design/grammar/Tess基础语法规范.md)
- Rust 参考编译器：[`compiler/`](compiler/README.md)（M0 前端 → M5 性能与自举）
- Tess 自举编译器：[`compiler-tess/`](compiler-tess/README.md)（用 Tess 编写的词法 + 语法 + 核心语义检查 + LLVM IR 代码生成）

## 快速开始

```bash
cd compiler
cargo build
cargo test

# 检查 / 运行 / 测试
cargo run -- check tests/fixtures/types/ok
cargo run -- run tests/fixtures/run/m3/struct_impl.tess
cargo run -- test tests/fixtures/test/ok.tess
```

## M5：性能与自举

- 动态数组使用引用计数缓冲 + 写时复制，数组局部变量退出作用域时回收缓冲，`[String]` 缓冲归零时释放字符串载荷。
- 内联、标量替换与逃逸分析由 clang `-O2` 承担。
- `compiler-tess/` 用 Tess 重写编译器前端，由 `tessc` 构建并在全部语法 fixtures 上与参考实现保持「错误码 + 行列区间」一致，且能检查自身源码。

```bash
# 构建并验证自举前端（需要 clang）
compiler-tess/verify.sh
```

## M6：自举前端语义检查

- `compiler-tess/` 在词法 + 语法之上新增 AST 解析与核心语义检查：名称解析、合一式类型推断/检查、可变性/借用基础、`match` 穷尽性，产出 E3xxx–E6xxx 诊断。
- `check` 默认执行完整语义管线，`--syntax-only` 退回纯语法；诊断仍按「错误码 + 行列区间」与参考实现 `check_source_full` 对齐。
- 语义语料位于 `compiler/tests/fixtures/semantics/`，由 `compiler/tests/m6.rs` 覆盖；自举前端以完整管线检查自身源码零诊断。

## M7：自举代码生成

- `compiler-tess/` 新增直接生成**文本 LLVM IR** 的后端：`tess build` 产出 `.ll`，调用 `clang` 与 `compiler/src/runtime.c` 链接为原生可执行文件；`tess run` 构建并运行、透传参数与退出码。
- 覆盖 Int/Bool/String、函数、控制流、`struct` + `impl`、`enum`/`match`、`Option`/`Result`/`?`、动态数组（COW 值语义）、泛型单态化与最小标准库（`std::cli`/`std::fs`/`std::process`/`std::path`）。
- 代码生成复用 M6 记录的表达式类型表（按 span 查询），并按调用点实参类型做泛型单态化。
- 端到端语料位于 `compiler/tests/fixtures/run/m7/`，由 `compiler/tests/m7.rs` 覆盖；无 clang 时跳过。

## M8：自举工具链

- `compiler-tess/` 补齐参考实现 M3/M4 的工具链条目：`tess test`（TAP/JSON、子进程隔离）、`tess fmt`（token 级、`--check`）、`tess doc`（`///` → Markdown/HTML）、`tess dap`（代理 `lldb-dap` 并改写 `launch`）。
- `check/test/fmt/doc` 支持目录递归；`build/run` 新增 `--debug`（DWARF 行表）与 `--json-errors`（含位置/帧栈的 JSON Lines panic）。
- `runtime.c` 新增 `is_dir`、字节串切片/查找与进程管道原语（`tess_proc_*`/`tess_stdio_poll`），并同步注册到参考实现以支持自举源码构建。
- 端到端验收位于 `compiler/tests/m8.rs`；无 clang 或 `lldb-dap` 时对应用例跳过。
