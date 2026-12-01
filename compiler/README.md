# tessc — Tess 编译器（M0 前端 + M1 语义检查 + M2 原生代码生成）

Tess 语言规范（[`../design/grammar/Tess基础语法规范.md`](../design/grammar/Tess基础语法规范.md)）的 Rust 参考实现。当前完成 **M0 前端骨架**、**M1 语义检查** 与 **M2 原生代码生成（核心子集）**：

- 词法分析：完整覆盖规范 §3（嵌套块注释、文档注释、进制/下划线/后缀数字、原始字符串、转义、Unicode 字符）。
- 语法分析：递归下降 + 优先级爬升，覆盖规范 §4 的全部 EBNF。
- AST：结构对齐规范，供语义检查与代码生成复用。
- **名称解析（E3xxx）**：变量/参数/常量/函数/结构体/枚举/trait/模块别名解析，重复定义检测。
- **HM 类型推导与类型检查（E4xxx）**：类型变量 + 合一 + 发生检查；整数字面量按上下文定型；泛型实参推导；空数组、`none` 等无信息表达式必须由上下文定型，否则报 E4003。
- **泛型与 trait 约束**：单态化前的类型检查、`where`/内联约束合并、trait 方法在泛型参数上的解析、trait 实现查找。
- **match 穷尽性（E6001）**：枚举、`Option`、`Result`、`Bool` 与兜底分支检查。
- **可变性与借用（E5xxx）**：赋值目标可变性、`&var` 借用合法性、同一调用内的可变借用冲突、引用类型仅限函数参数。
- 结构化诊断：E1xxx（词法）/ E2xxx（语法）/ E3xxx–E6xxx（语义），1-based 行列 span，人类可读与 JSON Lines（§7.3）两种输出。
- **M2 原生代码生成**：AST 直接降级为 LLVM IR（暂无独立 MIR），由 `clang` 编译并与 C 运行时链接为原生可执行文件。
  - 支持：`Int8/16/32/64`、`UInt8/16/32/64`（`Int` 默认 `Int64`）、`Bool`、`String`、函数（含递归）、`let`/`var`、赋值与复合赋值、`if`/`else if`/`else`、`while`、`break`/`continue`、`return`、算术（带溢出/除零检查）、比较、短路逻辑、数值 `as` 转换（含有无符号互转，收窄越界 panic）；整数字面量按目标类型范围校验。
  - 内置：`print`/`eprint`/`eprintln`/`format`/`panic`/`assert`；String 方法 `len`/`contains`/`starts_with`/`ends_with`/`trim`/`to_upper`/`to_lower`/`to_string`。
  - 运行时：`String` 采用 ARC 引用计数 + 值语义；编译器在作用域退出、重赋值、`return`/`break`/`continue` 处插入 retain/release。
  - `tessc build` 产出原生可执行文件，`tessc run` 构建后运行并透传退出码；`tess` 为同一实现的别名。
- 零第三方依赖的约束在 M2 被放宽：引入 `inkwell 0.11` / `llvm-sys 231`（LLVM 23.1）。

## 环境要求

- Rust 工具链（edition 2021）。
- **LLVM 23.1**（Windows 可通过 `winget install LLVM.LLVM` 安装，默认位于 `C:\Program Files\LLVM`）。
  - 官方 Windows 安装包只提供 `LLVM-C.dll` + `LLVM-C.lib`（没有 `llvm-config` 或静态库），因此本项目使用 `no-llvm-linking`，由 `build.rs` 显式链接 `LLVM-C.lib`，并在构建时把 `LLVM-C.dll` 复制到 `target/<profile>`、`deps`、`examples` 目录。
  - 可通过 `TESS_LLVM_PREFIX` 或 `LLVM_SYS_231_PREFIX` 指定 LLVM 安装前缀。
  - `tessc build/run` 需要 `clang`：优先 `TESS_CLANG`，其次 LLVM 前缀下的 `bin/clang.exe`，最后从 `PATH` 查找。

## 构建与运行

```bash
cd compiler
cargo build
cargo test

# 默认运行词法 + 语法 + M1 语义检查
cargo run -- check tests/fixtures/types/ok
cargo run -- check --diagnostics=json tests/fixtures/types/err/type_mismatch.tess

# 只做词法/语法检查（用于纯语法 fixtures）
cargo run -- check --syntax-only tests/fixtures/ok

# M2：编译并运行
cargo run -- run tests/fixtures/run/ok/hello.tess
cargo run -- build -o hello.exe --emit-llvm tests/fixtures/run/ok/hello.tess
./hello.exe

# 也可使用 tess 别名
cargo run --bin tess -- run tests/fixtures/run/ok/arith.tess
```

退出码：

- `check`：`0` 无错误；`1` 存在编译错误；`2` 参数/IO 错误。
- `build`：`0` 成功；`1` 编译错误；`2` 参数/IO/工具链错误。
- `run`：编译成功后透传程序退出码；`panic` 以 `1` 退出。

## 目录结构

```
compiler/
├── Cargo.toml
├── build.rs            # 链接 LLVM-C，并复制 LLVM-C.dll 到构建产物目录
├── src/
│   ├── lib.rs          # check_source / check_source_full、LLVM 目标初始化包装
│   ├── main.rs         # tessc 二进制入口
│   ├── bin/tess.rs     # tess 别名入口
│   ├── cli.rs          # check / build / run 子命令
│   ├── span.rs         # Pos / Span（offset + 1-based 行列）
│   ├── token.rs        # TokenKind、33 个关键字、Token
│   ├── lexer.rs        # 词法分析（E1xxx）
│   ├── ast.rs          # AST 定义
│   ├── parser.rs       # 递归下降解析（E2xxx）
│   ├── ty.rs           # 语义类型 Ty、整数/浮点种类、类型显示
│   ├── check.rs        # M1：环境收集、名称解析、HM 推导、泛型/trait、穷尽性、借用
│   ├── codegen.rs      # M2：轻量类型推导 + LLVM IR 生成 + clang 链接
│   ├── runtime.c       # M2 运行时：ARC String、输出、panic
│   ├── diagnostic.rs   # 诊断结构与人类/JSON 渲染
│   └── json.rs         # 手写 JSON 转义
└── tests/
    ├── frontend.rs     # M0/M1 集成测试 + CLI 测试
    ├── codegen.rs      # M2 端到端测试（无 clang 时跳过）
    └── fixtures/
        ├── ok/         # 纯语法正例（--syntax-only）
        ├── err/        # 词法/语法负例（断言错误码）
        ├── types/
        │   ├── ok/     # 语义正例：规范 §9.1–9.6 + 结构体/枚举/泛型/推导
        │   └── err/    # 语义负例：E3001/E3003/E4001/E4003/E4007/E5001/E5002/E5003/E6001
        └── run/
            ├── ok/     # M2 可编译运行正例（hello/arith/control/string/bool/cast）
            └── err/    # M2 运行期负例（panic/overflow/divzero/cast_overflow）
```

## 诊断

| 区间 | 类别 | 已实现 |
| --- | --- | --- |
| E1xxx | 词法 | E1001 非法字符、E1002 未闭合字符串、E1003 非法转义、E1004 非法数字、E1005 未闭合字符、E1006 未闭合块注释、E1007 字符字面量长度、E1009 未闭合原始字符串 |
| E2xxx | 语法 | E2001 缺少 `;`、E2002 缺少 `{`/`:`/`=`、E2003 缺少 `}`、E2004 缺少 `(`、E2005 缺少 `)`、E2007 意外 token、E2009 条件缺括号、E2011 比较链式 |
| E3xxx | 名称解析 | E3001 未定义标识符/变体/成员、E3003 重复定义、E3004 未知类型、E3005 模块成员缺失、E3006 循环外 `break`/`continue` |
| E4xxx | 类型 | E4001 类型不匹配、E4002 参数/类型实参数量不符、E4003 推导不唯一、E4005 字段不存在、E4006 方法不存在、E4007 结构体字面量字段不符、E4008 运算/转换/代码生成不支持、E4009 不可调用、E4010 trait 约束不满足 |
| E5xxx | 借用/可变性 | E5001 可变借用冲突、E5002 对不可变位置赋值/可变借用、E5003 引用类型出现在非参数位置 |
| E6xxx | 穷尽性 | E6001 match 未穷尽 |
| R1xxx | 运行期 | R1001 整数溢出、R1003 panic/除零（由 M2 运行时输出） |

JSON Lines 字段与规范 §7.3 一致：`code`、`severity`、`message`、`span`（`file` + `start`/`end` 的 `line`/`column`）、`notes`、`fixes`。

> 说明：单文件即单模块，因此同一文件内私有成员的访问不会触发 E3002；跨模块可见性检查依赖后续的多文件模块解析。

## M2 支持范围与限制

- 代码生成只覆盖核心子集；structs、enums、`match`、arrays、`for`、泛型、trait/impl、`Option`/`Result`/`?`、裸指针与借用代码生成会以 `E4008` 拒绝（按 README 里程碑留待 M3）。
- 整数溢出、除零与 `as` 收窄越界通过运行时 `panic[R1001]/panic[R1003]` 报告，退出码 1。
- `format` 目前要求字面量模板；`{}` 占位符数量必须与参数一致。
- String 的 COW 目前仅体现为值语义的 retain/release；真正的写入时复制优化留待 M5。
- Windows 下 stdout 为文本模式，`\n` 可能输出为 `\r\n`。
- `main` 仅支持 `fn main() -> Unit`；`Result` 入口留待 M3。

## 测试

```bash
cargo test
```

- `ok/` 下全部 fixture 必须零诊断解析成功（`check_source`，纯语法）。
- `err/` 下负例断言稳定的词法/语法错误码。
- `types/ok/` 下全部 fixture 必须零诊断通过 `check_source_full`（含 §9.1–9.6）。
- `types/err/` 下负例断言稳定的语义错误码。
- `run/ok/` 与 `run/err/` 在检测到 `clang` 时执行端到端构建/运行断言；未安装 `clang` 时显式跳过。
- CLI 集成测试校验退出码、JSON Lines 输出与 `--syntax-only`。

## 后续里程碑

| 阶段 | 范围 |
| --- | --- |
| M3 | struct/enum/match/单态化、`Option`/`Result`/`?` 代码生成、`tess test` |
| M4 | DWARF、panic 结构化报告、DAP、`tess fmt`/`doc` |
| M5 | 优化与自举、COW/逃逸分析 |
