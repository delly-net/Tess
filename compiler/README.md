# tessc — Tess 编译器前端（M0）

Tess 语言规范（[`../design/grammar/基础语法.md`](../design/grammar/基础语法.md)）的 Rust 参考实现，当前完成 **M0 前端骨架**：

- 词法分析：完整覆盖规范 §3（嵌套块注释、文档注释、进制/下划线/后缀数字、原始字符串、转义、Unicode 字符）。
- 语法分析：递归下降 + 优先级爬升，覆盖规范 §4 的全部 EBNF（声明、语句、表达式、模式、类型、泛型、where 子句、lambda、结构体字面量）。
- AST：结构对齐规范，供 M1 名称解析/类型检查复用。
- 结构化诊断：E1xxx（词法）/ E2xxx（语法），1-based 行列 span，人类可读与 JSON Lines（§7.3）两种输出。
- 零第三方依赖，`edition = "2021"`。

M0 **不做**名称解析、类型检查、借用检查与代码生成（属 M1–M3）。

## 构建与运行

```bash
cd compiler
cargo build
cargo test

# 检查单个文件或目录（递归查找 .tess）
cargo run -- check tests/fixtures/ok
cargo run -- check --diagnostics=json tests/fixtures/err/missing_semi.tess
```

退出码：`0` 无错误；`1` 存在编译错误；`2` 参数/IO 错误。

## 目录结构

```
compiler/
├── Cargo.toml
├── src/
│   ├── lib.rs          # check_source 入口，诊断排序
│   ├── main.rs         # tessc CLI（check / --diagnostics）
│   ├── span.rs         # Pos / Span（offset + 1-based 行列）
│   ├── token.rs        # TokenKind、33 个关键字、Token
│   ├── lexer.rs        # 词法分析（E1xxx）
│   ├── ast.rs          # AST 定义
│   ├── parser.rs       # 递归下降解析（E2xxx）
│   ├── diagnostic.rs   # 诊断结构与人类/JSON 渲染
│   └── json.rs         # 手写 JSON 转义
└── tests/
    ├── frontend.rs     # 集成测试 + CLI 测试
    └── fixtures/
        ├── ok/         # 规范 §9 示例 + 语法总览
        └── err/        # 负例（断言错误码）
```

## 诊断

| 区间 | 类别 | 已实现示例 |
| --- | --- | --- |
| E1xxx | 词法 | E1001 非法字符、E1002 未闭合字符串、E1003 非法转义、E1004 非法数字、E1005 未闭合字符、E1006 未闭合块注释、E1007 字符字面量长度、E1009 未闭合原始字符串 |
| E2xxx | 语法 | E2001 缺少 `;`、E2002 缺少 `{`/`:`/`=`、E2003 缺少 `}`、E2004 缺少 `(`、E2005 缺少 `)`、E2007 意外 token、E2009 条件缺括号、E2011 比较链式 |

JSON Lines 字段与规范 §7.3 一致：`code`、`severity`、`message`、`span`（`file` + `start`/`end` 的 `line`/`column`）、`notes`、`fixes`。

## 测试

```bash
cargo test
```

- `ok/` 下全部 fixture 必须零诊断解析成功（含 §9.1–9.6 示例）。
- `err/` 下负例断言稳定的错误码。
- CLI 集成测试校验退出码与 JSON Lines 输出。

## 后续里程碑

| 阶段 | 范围 |
| --- | --- |
| M1 | 名称解析、HM 类型推导、泛型/trait 约束、借用检查（E3xxx–E6xxx） |
| M2 | LLVM 后端、ARC 运行时、`tess build/run` |
| M3 | struct/enum/match/单态化、`Option`/`Result`/`?`、`tess test` |
| M4 | DWARF、panic 结构化报告、DAP、`tess fmt`/`doc` |
| M5 | 优化与自举 |
