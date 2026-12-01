# tessc-tess — Tess 编译器前端自举（M5）

用 Tess 语言重写的编译器语法前端（词法分析 + 语法分析 + E1xxx/E2xxx 诊断），是规范 §11.2 **M5 性能与自举** 的「用 Tess 重写编译器前端并自举」落地。

## 能力

- **词法分析**：镜像 `compiler/src/lexer.rs`（规范 §3）：嵌套块注释、文档注释、进制/下划线/后缀数字、字符串/原始字符串/字符字面量与转义、运算符；全部 E1001–E1009 恢复路径。
- **语法分析**：镜像 `compiler/src/parser.rs`（规范 §4）的递归下降与错误恢复，覆盖 import/const/type/struct/enum/trait/impl/fn/test、语句、表达式优先级、模式、类型与泛型 `>>` 拆分；产出 E2001–E2011。
- **诊断**：按 `(line, column, code)` 稳定排序；支持人类可读与 §7.3 JSON Lines（`code/severity/message/span/notes/fixes`）。
- **自举**：源码由 Tess 编写，用 Rust 参考实现 `tessc` 构建为原生可执行文件 `tessc-tess`；`tessc-tess` 可以检查自身拼接源码（零诊断）。

## 目录

```
compiler-tess/
├── README.md
├── build.sh                 # 拼接源码并用 tessc 构建
├── verify.sh                # 构建 + 一致性/自举测试
├── build/                   # 生成物（不纳入版本控制）
└── src/
    ├── 00_prelude.tess      # imports + 字符分类
    ├── 10_token.tess        # Token / Diagnostic / 关键字
    ├── 20_diag.tess         # 诊断稳定排序
    ├── 30_lexer.tess        # 词法分析
    ├── 40_parser.tess       # 语法分析（仅诊断，不建 AST）
    ├── 50_json.tess         # JSONL / 人类可读输出
    └── 90_main.tess         # CLI 入口
```

`tessc build` 只接受单个源文件，因此构建脚本按文件名顺序把 `src/*.tess` 拼接为 `build/tessc_tess.tess` 再编译；各片段共享同一模块作用域。

## 构建与运行

前置：Rust 参考实现已构建（`compiler/target/debug/tessc.exe`），本机有 clang。

```bash
# 仓库根目录
compiler-tess/build.sh

# 检查单个文件（默认人类可读输出，退出码 0/1/2）
compiler-tess/build/tessc-tess.exe check path/to/file.tess

# JSON Lines（§7.3）
compiler-tess/build/tessc-tess.exe --diagnostics=json path/to/file.tess

# 供一致性比较的摘要：每行 `code line col end_line end_col`
compiler-tess/build/tessc-tess.exe --diag-digest path/to/file.tess

# 自检：检查自身拼接源码
compiler-tess/build/tessc-tess.exe --diag-digest compiler-tess/build/tessc_tess.tess
```

也可设置 `TESS__TESSC` 指向自定义 `tessc` 可执行文件。

## 一致性验收

`compiler/tests/m5.rs` 会：

1. 拼接并构建 `compiler-tess`；
2. 对 `compiler/tests/fixtures/**/*.tess` 全部语法语料，比较参考实现与 `tessc-tess` 的 `(code, start.line, start.column, end.line, end.column)`；
3. 要求自举前端检查自身源码零诊断；
4. 校验 `--diagnostics=json` 输出的字段形状。

比较口径（已与需求确认）：**错误码 + 行列区间一致**；诊断消息文本允许差异，因此本前端只保证语义等价，不承诺逐字节复刻参考实现文案。

```bash
compiler-tess/verify.sh
```

## 限制

- 仅实现**词法 + 语法**前端，不包含 M1 语义检查、代码生成与工具链；`check` 等价于参考实现的 `--syntax-only`。
- 语法分析只产出诊断，不物化 AST；这足以支撑自举检查与诊断一致性，但暂不能再作为其他阶段的输入。
- CLI 接受显式文件列表，不递归目录；批量校验由测试或 shell 枚举文件完成。
- 前端自举是「用 Tess 写的编译器前端可被 Tess 编译并自检」，不包含用 Tess 重写 LLVM 后端。
- 字符级处理依赖运行时 `String::chars()`；字符串拼接使用 `String + String`（M5 新增代码生成）。
