# tess — Tess 编译器前端自举

用 Tess 语言重写的编译器前端（词法分析、语法分析、AST、名称解析与核心类型检查、E1xxx–E6xxx 诊断）。它既是规范 §11.2 **M5 性能与自举** 的「用 Tess 重写编译器前端并自举」落地，也在 M6 阶段补齐了与 Rust 参考实现 `compiler/src/check.rs` 对齐的核心语义检查。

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
- **诊断**：按 `(line, column, code)` 稳定排序；支持人类可读与 §7.3 JSON Lines（`code/severity/message/span/notes/fixes`）。
- **自举**：源码由 Tess 编写，用 Rust 参考实现 `tessc` 构建为原生可执行文件 `tess`；`tess` 以完整语义管线检查自身拼接源码（零诊断）。

## 目录

```
compiler-tess/
├── README.md
├── build.sh                 # 拼接源码并用 tessc 构建
├── verify.sh                # 构建 + M5 语法/M6 语义一致性测试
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
    ├── 70_sema.tess         # 名称解析、类型检查、可变性/借用、穷尽性
    └── 90_main.tess         # CLI 入口
```

`tessc build` 只接受单个源文件，因此构建脚本按文件名顺序把 `src/*.tess` 拼接为 `build/tessc_tess.tess` 再编译；各片段共享同一模块作用域。

## 构建与运行

前置：Rust 参考实现已构建（`compiler/target/debug/tessc.exe`），本机有 clang。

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

# 自检：以完整语义管线检查自身拼接源码
compiler-tess/build/tess.exe --diag-digest compiler-tess/build/tessc_tess.tess
```

也可设置 `TESS__TESSC` 指向自定义 `tessc` 可执行文件。

## 一致性验收

- `compiler/tests/m5.rs`：对 `compiler/tests/fixtures/**/*.tess` 全部**语法**语料，比较参考实现 `check_source` 与 `tess --syntax-only` 的 `(code, start.line, start.column, end.line, end.column)`；要求自举源码在纯语法管线零诊断。
- `compiler/tests/m6.rs`：对 `compiler/tests/fixtures/semantics/{ok,err}/**` 语义语料，比较参考实现 `check_source_full` 与 `tess` 默认管线的同一摘要；要求自举源码在完整管线零诊断，并校验 `--syntax-only` 不产生 E3xxx–E6xxx。

比较口径：**错误码 + 行列区间一致**；诊断消息文本允许差异，因此本前端只保证语义等价，不承诺逐字节复刻参考实现文案。

```bash
compiler-tess/verify.sh
```

## 限制

- 语义检查为**核心子集**：不实现完整 trait bound 推导、跨语句借用活跃性分析、类型别名循环展开等 M1 边角；这些情形可能比参考实现少报或简化。
- `match` 穷尽性按 enum/Option/Result/Bool/default 判定；`int`/`String` 等非枚举匹配必须带 `default`（与参考实现一致）。
- 单文件即单模块；E3002 跨模块私有访问尚无多文件模块解析支撑。
- AST 仅用于语义检查，不包含 MIR、单态化代码生成与 LLVM 后端；自举前端不具备 `build`/`run` 能力。
- CLI 接受显式文件列表，不递归目录；批量校验由测试或 shell 枚举文件完成。
