# tess — Tess 编译器自举

用 Tess 语言重写的编译器：词法分析、语法分析、AST、名称解析与核心类型检查（E1xxx–E6xxx 诊断），以及基于**文本 LLVM IR** 的代码生成与 `build` / `run` 工具链。它既是规范 §11.2 **M5 性能与自举** 的「用 Tess 重写编译器并自举」落地，也在 M6 阶段补齐了与 Rust 参考实现 `compiler/src/check.rs` 对齐的核心语义检查，并在 M7 阶段具备独立生成原生可执行文件的能力。

## 能力

- **词法分析**：镜像 `compiler/src/lexer.rs`（规范 §3）：嵌套块注释、文档注释、进制/下划线/后缀数字、字符串/原始字符串/字符字面量与转义、运算符；全部 E1001–E1009 恢复路径。
- **语法分析**：镜像 `compiler/src/parser.rs`（规范 §4）的递归下降与错误恢复，覆盖 import/const/type/struct/enum/trait/impl/fn/test、语句、表达式优先级、模式、类型与泛型 `>>` 拆分；产出 E2001–E2011。
- **AST**：语法零诊断后用独立 AST 解析器物化与 `compiler/src/ast.rs` 同形的递归语法树（span 沿用 `start.merge(prev)` 口径）。
- **语义检查**（核心子集，镜像 `compiler/src/check.rs`）：
  - 名称解析：类型/函数/常量/枚举变体/impl 方法/模块函数/局部变量（E3001、E3003、E3004、E3006）；
  - 类型推断与检查：HM 风格合一、字面量、调用、方法调用、字段、索引、运算符、`struct` 字面量、`Option`/`Result`/`?`（E4001–E4010）；
  - 可变性与借用基础：不可变赋值、可变借用、同一调用内借用冲突（E5002、E5001）；
  - `match` 穷尽性（E6001）；
  - 泛型/trait 基础校验：实参数量、简单泛型实例化与 `where`/trait bound 满足性（E4010、E5003）。
- **代码生成（M7）**：在 Tess 中直接拼接 **LLVM IR 文本**（不做 inkwell 绑定），覆盖 Int/Bool/String、函数、`let`/赋值、`if`/`while`/`for`（区间与数组）、`break`/`continue`/`return`、算术/比较/短路逻辑/整数转换、`print`/`format`/`panic`/`assert`、`struct` 与 `impl` 方法、`enum`/`Option`/`Result`/`?`、`match`（标签/字面量/载荷绑定）、动态数组（含 COW 值语义、`push`/`pop`/`get`/`set`/`len`/`contains`/`slice`/`sort`）、泛型单态化，以及最小标准库（`std::cli`、`std::fs`、`std::process`、`std::path`、`Error`/`Output`）。
- **工具链**：`tess build` 生成 `.ll` 并调用 `clang` 与 `compiler/src/runtime.c` 链接为原生可执行文件；`tess run` 构建并执行、透传退出码与参数。
- **诊断**：按 `(line, column, code)` 稳定排序；支持人类可读与 §7.3 JSON Lines（`code/severity/message/span/notes/fixes`）。
- **自举**：源码由 Tess 编写，用 Rust 参考实现 `tessc` 构建为原生可执行文件 `tess`；`tess` 以完整管线检查自身拼接源码（零诊断），并能独立编译测试语料。

## 目录

```
compiler-tess/
├── README.md
├── build.sh                 # 拼接源码并用 tessc 构建
├── verify.sh                # 构建 + M5/M6/M7 一致性测试
├── build/                   # 生成物（不纳入版本控制）
└── src/
    ├── 00_prelude.tess      # imports + 字符分类
    ├── 10_token.tess        # Token / Diagnostic / 关键字
    ├── 15_ast.tess          # AST 类型（Span/Expr/Stmt/Decl/...）
    ├── 20_diag.tess         # 诊断稳定排序
    ├── 30_lexer.tess        # 词法分析
    ├── 40_parser.tess       # 诊断式语法分析（错误恢复）
    ├── 45_ast_parser.tess   # AST 解析器（仅语法合法输入）
    ├── 50_json.tess         # JSONL / 人类可读输出
    ├── 60_ty.tess           # 语义类型 Ty + 合一表 Infer
    ├── 70_sema.tess         # 名称解析、类型检查、可变性/借用、穷尽性 + 表达式类型表
    ├── 80_codegen.tess      # LLVM IR 文本构造、布局、函数/方法/语句、main 包装
    ├── 82_codegen_expr.tess # 表达式/模式降级、内建与标准库分发
    ├── 85_runtime_src.tess  # 生成物：内嵌的 compiler/src/runtime.c
    └── 90_main.tess         # CLI 入口（check / build / run）
```

`tessc build` 只接受单个源文件，因此构建脚本按文件名顺序把 `src/*.tess` 拼接为 `build/tessc_tess.tess` 再编译；各片段共享同一模块作用域。

## 构建与运行

前置：Rust 参考实现已构建（`compiler/target/debug/tessc.exe`），本机有 clang 与 `compiler/src/runtime.c`。

```bash
# 仓库根目录
compiler-tess/build.sh

# 检查单个文件：默认执行词法+语法+语义检查（退出码 0/1/2）
compiler-tess/build/tess.exe check path/to/file.tess

# 仅做词法+语法（与参考实现的 --syntax-only 等价）
compiler-tess/build/tess.exe check --syntax-only path/to/file.tess

# JSON Lines（§7.3）
compiler-tess/build/tess.exe --diagnostics=json path/to/file.tess

# 供一致性比较的摘要：每行 `code line col end_line end_col`
compiler-tess/build/tess.exe --diag-digest path/to/file.tess

# 编译为原生可执行文件并运行
compiler-tess/build/tess.exe build -o out/app path/to/main.tess
compiler-tess/build/tess.exe run path/to/main.tess -- arg1 arg2

# 仅输出 LLVM IR
compiler-tess/build/tess.exe build --emit-llvm -o out/app path/to/main.tess
```

运行时 `runtime.c` 按以下顺序定位：`TESS_RUNTIME_C` 环境变量 → 相对当前目录的 `compiler/src/runtime.c` 与 `src/runtime.c` → 若都找不到，则把编译器内嵌的 `compiler/src/runtime.c` 副本自动写到 `TEMP`（或 `TMP`）下的 `tess_runtime.c` 并链接；因此 `tess.exe` 可单文件分发。内嵌副本由 `build.sh` 调用 `gen_runtime_src.py` 生成到 `src/85_runtime_src.tess`，`runtime.c` 变更后重跑 `build.sh` 即可同步。clang 默认从 `TESS_CLANG` 或 `C:\Program Files\LLVM\bin\clang.exe` 定位。

## 一致性验收

- `compiler/tests/m5.rs`：对 `compiler/tests/fixtures/**/*.tess` 全部**语法**语料，比较参考实现 `check_source` 与 `tess --syntax-only` 的 `(code, start.line, start.column, end.line, end.column)`；要求自举源码在纯语法管线零诊断。
- `compiler/tests/m6.rs`：对 `compiler/tests/fixtures/semantics/{ok,err}/**` 语义语料，比较参考实现 `check_source_full` 与 `tess` 默认管线的同一摘要；要求自举源码在完整管线零诊断，并校验 `--syntax-only` 不产生 E3xxx–E6xxx。
- `compiler/tests/m7.rs`：用 Rust 参考实现构建自举编译器，再用它对 `compiler/tests/fixtures/run/m7/**` 执行 `build` / `run`，断言 stdout、退出码、`--emit-llvm` 产物与构建失败诊断（无 clang 时跳过）。

比较口径：**错误码 + 行列区间一致**；诊断消息文本允许差异，因此本编译器只保证语义等价，不承诺逐字节复刻参考实现文案。

```bash
compiler-tess/verify.sh
```

## 限制

- 语义检查为**核心子集**：不实现完整 trait bound 推导、跨语句借用活跃性分析、类型别名循环展开等 M1 边角；这些情形可能比参考实现少报或简化。
- `match` 穷尽性按 enum/Option/Result/Bool/default 判定；`int`/`String` 等非枚举匹配必须带 `default`（与参考实现一致）。
- 单文件即单模块；E3002 跨模块私有访问尚无多文件模块解析支撑。
- 代码生成**不做 ARC 释放**：String/数组在作用域退出、`return`、`break`/`continue` 时不回收，程序行为正确但会泄漏内存；数组通过 `tess_array_clone` 保持 COW 值语义。嵌套在 struct/enum 字段中的数组不做递归释放（与参考实现一致的已知约束）。
- 整数溢出不注入 `panic[R1xxx]`，直接使用 LLVM 原生 `add`/`sub`/`mul`；整数转换不做收窄越界检查。
- 浮点/字符字面量、lambda、`unsafe` 块、`std::map`/`std::json` 仍以 `E4008` 拒绝。
- 暂未实现 `tess test` 测试运行器、DWARF 调试信息与 `tess fmt`/`doc`/`dap`；这些属于参考实现的 M3/M4 工具链。
- CLI 接受显式文件列表，不递归目录；批量校验由测试或 shell 枚举文件完成。
