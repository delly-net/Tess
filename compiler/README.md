# tessc — Tess 编译器前端（M1）

Tess 语言规范（[`../design/grammar/Tess基础语法规范.md`](../design/grammar/Tess基础语法规范.md)）的 Rust 参考实现。当前完成 **M0 前端骨架**与 **M1 语义检查**：

- 词法分析：完整覆盖规范 §3（嵌套块注释、文档注释、进制/下划线/后缀数字、原始字符串、转义、Unicode 字符）。
- 语法分析：递归下降 + 优先级爬升，覆盖规范 §4 的全部 EBNF。
- AST：结构对齐规范，供语义检查复用。
- **名称解析（E3xxx）**：变量/参数/常量/函数/结构体/枚举/trait/模块别名解析，重复定义检测。
- **HM 类型推导与类型检查（E4xxx）**：类型变量 + 合一 + 发生检查；整数字面量按上下文定型；泛型实参推导；空数组、`none` 等无信息表达式必须由上下文定型，否则报 E4003。
- **泛型与 trait 约束**：单态化前的类型检查、`where`/内联约束合并、trait 方法在泛型参数上的解析、trait 实现查找。
- **match 穷尽性（E6001）**：枚举、`Option`、`Result`、`Bool` 与兜底分支检查。
- **可变性与借用（E5xxx）**：赋值目标可变性、`&var` 借用合法性、同一调用内的可变借用冲突、引用类型仅限函数参数。
- 结构化诊断：E1xxx（词法）/ E2xxx（语法）/ E3xxx–E6xxx（语义），1-based 行列 span，人类可读与 JSON Lines（§7.3）两种输出。
- 零第三方依赖，`edition = "2021"`。

M1 **不做**：MIR、借用生命周期的完整流分析、代码生成（属 M2–M5）。借用检查目前是保守的语句级检查，跨语句的活跃借用分析留待后续里程碑。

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
```

退出码：`0` 无错误；`1` 存在编译错误；`2` 参数/IO 错误。

## 目录结构

```
compiler/
├── Cargo.toml
├── src/
│   ├── lib.rs          # check_source / check_source_full 入口，诊断排序
│   ├── main.rs         # tessc CLI（check / --diagnostics / --syntax-only）
│   ├── span.rs         # Pos / Span（offset + 1-based 行列）
│   ├── token.rs        # TokenKind、33 个关键字、Token
│   ├── lexer.rs        # 词法分析（E1xxx）
│   ├── ast.rs          # AST 定义
│   ├── parser.rs       # 递归下降解析（E2xxx）
│   ├── ty.rs           # 语义类型 Ty、整数/浮点种类、类型显示
│   ├── check.rs        # M1：环境收集、名称解析、HM 推导、泛型/trait、穷尽性、借用
│   ├── diagnostic.rs   # 诊断结构与人类/JSON 渲染
│   └── json.rs         # 手写 JSON 转义
└── tests/
    ├── frontend.rs     # 集成测试 + CLI 测试
    └── fixtures/
        ├── ok/         # 纯语法正例（--syntax-only）
        ├── err/        # 词法/语法负例（断言错误码）
        └── types/
            ├── ok/     # 语义正例：规范 §9.1–9.6 + 结构体/枚举/泛型/推导
            └── err/    # 语义负例：E3001/E3003/E4001/E4003/E4007/E5001/E5002/E5003/E6001
```

## 诊断

| 区间 | 类别 | 已实现 |
| --- | --- | --- |
| E1xxx | 词法 | E1001 非法字符、E1002 未闭合字符串、E1003 非法转义、E1004 非法数字、E1005 未闭合字符、E1006 未闭合块注释、E1007 字符字面量长度、E1009 未闭合原始字符串 |
| E2xxx | 语法 | E2001 缺少 `;`、E2002 缺少 `{`/`:`/`=`、E2003 缺少 `}`、E2004 缺少 `(`、E2005 缺少 `)`、E2007 意外 token、E2009 条件缺括号、E2011 比较链式 |
| E3xxx | 名称解析 | E3001 未定义标识符/变体/成员、E3003 重复定义、E3004 未知类型、E3005 模块成员缺失、E3006 循环外 `break`/`continue` |
| E4xxx | 类型 | E4001 类型不匹配、E4002 参数/类型实参数量不符、E4003 推导不唯一、E4005 字段不存在、E4006 方法不存在、E4007 结构体字面量字段不符、E4008 运算/转换不支持、E4009 不可调用、E4010 trait 约束不满足 |
| E5xxx | 借用/可变性 | E5001 可变借用冲突、E5002 对不可变位置赋值/可变借用、E5003 引用类型出现在非参数位置 |
| E6xxx | 穷尽性 | E6001 match 未穷尽 |

JSON Lines 字段与规范 §7.3 一致：`code`、`severity`、`message`、`span`（`file` + `start`/`end` 的 `line`/`column`）、`notes`、`fixes`。

> 说明：单文件即单模块，因此同一文件内私有成员的访问不会触发 E3002；跨模块可见性检查依赖后续的多文件模块解析。

## 测试

```bash
cargo test
```

- `ok/` 下全部 fixture 必须零诊断解析成功（`check_source`，纯语法）。
- `err/` 下负例断言稳定的词法/语法错误码。
- `types/ok/` 下全部 fixture 必须零诊断通过 `check_source_full`（含 §9.1–9.6）。
- `types/err/` 下负例断言稳定的语义错误码。
- CLI 集成测试校验退出码、JSON Lines 输出与 `--syntax-only`。

## 后续里程碑

| 阶段 | 范围 |
| --- | --- |
| M2 | LLVM 后端、ARC 运行时、`tess build/run` |
| M3 | struct/enum/match/单态化、`Option`/`Result`/`?` 代码生成、`tess test` |
| M4 | DWARF、panic 结构化报告、DAP、`tess fmt`/`doc` |
| M5 | 优化与自举 |
