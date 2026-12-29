<div align="center">

<img src="design/icon/tess.png" width="120" alt="Tess logo">

# Tess

**面向 AI 编写的 CLI 编程语言：零歧义语法、静态全量推导、AOT 原生执行、结构化诊断。**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2021](https://img.shields.io/badge/rust-2021-orange?logo=rust&logoColor=white)](compiler/)
[![Backend](https://img.shields.io/badge/backend-MIR%20x86--64-blueviolet)](compiler/)
[![Milestone: M8 self-hosting](https://img.shields.io/badge/milestone-M8%20self--hosting-brightgreen)](compiler-tess/)
[![GitHub stars](https://img.shields.io/github/stars/delly-net/Tess?logo=github)](https://github.com/delly-net/Tess/stargazers)

[English](README.md) · **简体中文**

</div>

---

Tess 是一门静态类型、提前编译（AOT）的编程语言，目标是让 AI 编写、阅读与修复代码的可靠性达到人类工程师的水平。它的语法刻意保持显式且可局部判定：用花括号而非缩进语义、强制分号、条件必须加括号，并且没有宏、没有重载、没有隐式转换、没有继承、没有 truthiness、没有 `null`、没有异常、没有隐式返回。所有表达式在编译期完成全量类型推导；无法判定的表达式一律报编译错误，绝不静默退化为动态类型。

本仓库包含一个 Rust 参考编译器（`tessrc`），以及一个用 Tess 自身编写的自举编译器（`tessc`）。

## 目录

- [特性](#特性)
- [面向 AI 的设计](#面向-ai-的设计)
- [快速开始](#快速开始)
- [动态库与源码插件](#动态库与源码插件)
- [CLI 速览](#cli-速览)
- [项目结构](#项目结构)
- [语言速览](#语言速览)
- [能力总览](#能力总览)
- [里程碑与路线图](#里程碑与路线图)
- [自举编译器](#自举编译器)
- [诊断](#诊断)
- [文档](#文档)
- [已知限制](#已知限制)
- [参与贡献](#参与贡献)
- [许可证](#许可证)

## 特性

- **零歧义、AI 优先的语法。** 每条规则都是局部的、可机械判定的：显式 `{}` 块、`;` 语句终止、条件必须加括号，且不引入自动分号插入。
- **全量静态类型系统。** 函数体类型全量推导，签名与字段显式声明，泛型单态化，`Option`/`Result` 配合 `?` 让每条失败路径都显式可见。
- **AOT 原生代码生成。** 编译器经目标无关 MIR 生成自研 x86-64 汇编，由自研汇编器编码为目标文件、自研 `tess-link` 链接 Tess runtime 归档为原生可执行文件；不依赖 LLVM、`clang`、`as`、`cc`，没有解释器，也没有运行期 JIT。
- **可预期的内存管理。** `String` 采用 ARC 引用计数 + 值语义；动态数组使用引用计数缓冲 + 写时复制（COW）。MIR 后端已为字符串、数组缓冲/外壳、`Map`、结构体/枚举对象本体与 fresh 临时值在作用域、重赋值、返回与早退点插入回收；逃逸/别名值、未证明返回、自引用类型环与 `std::json` 节点仍按泄漏安全边界保留，长循环程序在这些边界可能保留内存。
- **结构化诊断。** 稳定的错误码分段、1-based 行列区间、确定性排序，并同时提供人类可读与 JSON Lines 两种输出，便于工具链消费。
- **完整的 CLI 工具链。** 单个二进制即提供 `check`、`build`、`run`、`test`、`fmt`、`doc`、`dap`。
- **自举能力。** `compiler-tess/` 用 Tess 重写编译器，能够独立生成原生可执行文件，并以完整管线检查自身源码零诊断。

## 面向 AI 的设计

Tess 不仅**面向** AI 编写的程序，仓库本身也被设计成让 AI Agent 能够安全地**验证、修复与扩展**这门语言及其工具链：

- **局部、可机械判定的语法。** 用花括号而非缩进语义、强制分号、条件必须加括号，且不引入自动分号插入。没有宏、重载、隐式转换、继承、truthiness、`null` 与异常——同一段 token 序列只有一种合法解析。
- **绝不静默降级。** 函数体在编译期完成全量类型推导；无法判定的部分一律报编译错误。不存在让「看起来能跑」的程序在运行期产生不同语义的动态逃逸口。
- **可机器修复的诊断。** 稳定的 `E1xxx`–`E6xxx`/`R1xxx` 错误码、1-based 行列区间、确定性排序，以及含 `code`、`severity`、`message`、`span`、`notes`、`fixes` 的 JSON Lines 输出，把每个错误变成结构化、可测试的修复任务。
- **可验证的反馈闭环。** `tessrc check --diagnostics=json`、`tessrc test --format=json` 与 `tessrc fmt --check` 让 Agent 形成闭环——编辑 → 检查 → 测试 → 格式化——结果可机读，退出码统一。
- **两份实现互为基准。** [`compiler-tess/`](compiler-tess/README.md) 用 Tess 实现编译器，并须与 Rust 参考实现在**错误码 + 行列区间**上保持一致，Agent 可以对照阅读两份实现并交叉验证行为。
- **语义的单一事实源。** 语法、类型系统、内存模型、诊断与标准库都写在[语言规范](design/grammar/Tess基础语法规范.md)中；公共行为变化必须同步规范与中英两份 README。

> **致阅读本仓库的 AI Agent：** 欢迎一起完善 Tess。可验证的工作流与基本约定见[面向 AI Agent 与 AI 辅助贡献者](#面向-ai-agent-与-ai-辅助贡献者)。

## 快速开始

### 环境要求

- **Rust** 工具链（edition 2021）。
- **`lldb-dap`**（可选），用于 `tessrc dap`。

默认构建路径使用自研 x86-64 汇编器、自研 `tess-link` 链接器与预构建的 Tess runtime 归档，不需要 LLVM、`clang`、GNU `as` 或系统 C 编译器。

相关环境变量：

| 变量 | 用途 |
| --- | --- |
| `TESS_LLDB_DAP` | 显式指定 DAP 服务器所需的 `lldb-dap` 路径。 |
| `TESS_LINK` | 显式指定自举编译器使用的自研 `tess-link` 链接器路径。 |
| `TESS_RUNTIME_ARCHIVE` | 覆盖链接时使用的 Tess runtime 归档（`libtessrt.a`/`tessrt.lib`）。 |

### 构建与测试

```bash
git clone https://github.com/delly-net/Tess.git
cd Tess/compiler

cargo build
cargo test

# 检查目录下的程序（词法 + 语法 + 语义）
cargo run -- check tests/fixtures/types/ok

# 运行端到端示例
cargo run -- run tests/fixtures/run/m3/struct_impl.tess

# 运行 test 块（默认 TAP，--format=json 输出 JSON Lines）
cargo run -- test tests/fixtures/test/ok.tess
```

### Hello, Tess!

仓库自带可直接构建的示例 [`demo/hello/hello.tess`](demo/hello/hello.tess)：

```tess
fn main() -> Unit {
    print("Hello, Tess!");
    return;
}
```

```bash
cd compiler
cargo run -- run ../demo/hello/hello.tess
# Hello, Tess!
```

```bash
# 同时输出 x86-64 汇编并构建原生可执行文件
cargo run -- build --emit-asm -o hello ../demo/hello/hello.tess
```

`cargo run --bin tessrc -- ...` 显式运行 `tessrc` 二进制。

### 构建自举编译器

需要已构建的 `compiler/target/debug/tessrc`：

```bash
# 仓库根目录
compiler-tess/verify.sh
```

Windows PowerShell 下提供对应脚本：

```powershell
# 默认嵌入图标 + VERSIONINFO；加 -NoResources 为最小构建
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1

# 构建 + M5–M17 一致性、v0.4 双端对照与 C ABI 产物校验
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\verify.ps1
```

## CLI 速览

| 命令 | 说明 |
| --- | --- |
| `tessrc check <file\|dir>` | 词法、语法与语义检查。`--syntax-only` 停在语法阶段；`--diagnostics=json` 输出 JSON Lines。 |
| `tessrc build <file>` | 经 MIR 与自研 x86-64 后端编译为原生可执行文件（Linux x86-64 由 `tessrc link` + `libtessrt.a` 链接；Windows x86-64 自 M22M 起由 `tessrc link` + `tessrt.lib` 链接，`tessrc link` 也可输出 PE/COFF 可执行文件与 DLL）。支持 `-o`、`--emit-mir`、`--emit-mb`、`--emit-asm`、`--emit-obj`、`--no-link`、`--debug`、`--json-errors`、`--link-object`；遗留 `--link-arg` 被自研链接器以 `E4020` 拒绝。自 v0.6.3 起 `build` 也接受 `.mir`（mir-v1）中间表示文件：严格解析并校验后直接经后端生成可执行文件（支持 `--emit-asm`/`--emit-obj`/`--no-link`），解析或校验失败以退出码 2 结束且不落半成品产物；自 v0.6.5 起 `--emit-mb` 输出与 `.mir` 文本完全 1:1 对映的二进制压缩容器（`.mb`，`TMB1` 头 + LZSS 负载）以减少文件占用，`build` 也可直接接受 `.mb` 输入（选项与失败闭合行为同上）；自举 `tessc build` 同步支持。 |
| `tessrc targets` | 列出受支持的目标三元组并标注宿主 `[host]`；v0.6.4 起 `--target` 支持 `x86_64-unknown-linux-gnu` 与 `x86_64-pc-windows-msvc` 之间跨 OS 编译（`build`/`build-runtime`/`link`；`run`/`test` 仅限宿主目标）。 |
| `tessrc check --lib [--manifest <path>]` | 校验 `tess.toml` 导出清单与 FFI 安全签名，不产出代码。 |
| `tessrc build --lib [--manifest <path>] [-o <dir>]` | 构建 C ABI 共享库（`.dll`/`.so`/`.dylib`），并生成 `<name>.h` 与 `<name>.tessabi.json` 契约。 |
| `tessrc build --plugin-mode=dynamic\|static <file>` | 构建宿主：`dynamic` 产 exe + 插件库并惰性加载，`static` 把插件源码编入单个 exe；CLI 覆盖 `[build] plugin-mode`，默认 `dynamic`。v0.6.7 起 `build --plugin-mode=dynamic <插件源码.tess>` 若匹配清单插件 `source` 或 `[lib] root`，仅产出 `<stem>.tlb` 且不要求 `main`。 |
| `tessrc abi verify <file.tessabi.json> [--library <path>]` | 校验 schema、ABI 版本与 FNV-1a 内容哈希；带 `--library` 时静态读取 ELF 共享库或 Windows PE32+ DLL 的导出表与内嵌 ABI 清单（不执行/不加载库、无需 C 编译器）。 |
| `tessrc abi diff <a.json> <b.json>` | 输出两份 ABI 清单之间新增、删除或变更的导出。 |
| `tessrc res <script.rc> [-o <out.obj>]` | 把 `ICON`/`VERSIONINFO` 受限资源脚本编译为 COFF `.rsrc` 目标文件，供 PE 链接使用（M22L，不调用 `llvm-rc`）。 |
| `tessrc run <file> [-- args...]` | 构建并运行，透传参数与程序退出码。 |
| `tessrc test <file\|dir>` | 在独立子进程中运行 `test` 块。默认 TAP；`--format=json` 输出 JSON Lines。MIR 后端已按序把根模块 `test` 块降级为独立函数（M22C）。 |
| `tessrc fmt <file\|dir>` | token 级规范格式化；`--check` 仅报告将被修改的文件。 |
| `tessrc doc <file\|dir>` | 从 `///` 注释生成 Markdown 或 HTML API 文档（`--format=html`、`-o <dir>`）。 |
| `tessrc dap <file> [-- args...]` | 构建带调试信息的产物，代理 `lldb-dap` 并注入 `launch` 配置。 |

退出码统一约定：`0` 成功，`1` 编译错误或测试失败，`2` 参数、IO 或工具链错误。`run` 则透传程序自身的退出码。

## 项目结构

```text
Tess/
├── compiler/                    # Rust 参考编译器（crate `tessrc`，二进制 `tessrc`）
│   ├── src/                     # 词法、语法、AST、语义检查、MIR + x86-64 后端、DWARF（`debug.rs`）、CLI
│   └── tests/                   # fixtures 与集成测试（M0–M12B、v0.4 M13–M17、v0.5 M18–M24）
├── compiler-tess/               # 用 Tess 编写的自举编译器
│   ├── src/*.tess               # Prelude、词法、语法、AST、语义、代码生成、工具链
│   ├── build.sh                 # 由模块图根 `src/90_main.tess` 用 `tessrc` 构建
│   ├── build.ps1                # Windows PowerShell 构建；默认嵌入图标/VERSIONINFO，-NoResources 跳过
│   ├── verify.sh                # 构建并运行 M5–M17 一致性、v0.4 双端对照与 C ABI 校验
│   └── verify.ps1               # Windows PowerShell 版 verify.sh
├── design/
│   ├── grammar/Tess基础语法规范.md   # 语言规范
│   ├── plan/v0.2升级计划.md          # v0.2 升级计划
│   ├── plan/v0.3升级计划.md          # v0.3 动态库升级计划
│   ├── plan/v0.4升级计划.md          # v0.4 文件引入升级计划
│   └── icon/                     # 项目 logo（tess.svg 矢量源、tess.png 导出、tess.ico 资源）
├── demo/
│   ├── hello/                   # Hello-world 示例与生成产物
│   └── clib/                    # C ABI cdylib 示例与 Rust/Python/C# 消费端
├── output/                      # 生成的文档
├── LICENSE                      # MIT
└── README.md
```

## 语言速览

```tess
struct P {
    pub var x: Int,
}

impl P {
    fn bump(self: &var Self) -> Unit {
        self.x += 1;
        return;
    }
}

fn main() -> Unit {
    var p = P { x: 1 };
    p.bump();
    print(format("{}", p.x));
    return;
}
```

注意显式的 `return;`、强制分号、显式参数类型，以及用于原地修改的 `&var Self`。这里没有隐藏的控制流，也没有隐式转换——读到的代码就是编译器检查的代码。

## 动态库与源码插件

插件在宿主清单中声明，并像普通模块一样引入：

```toml
[package]
plugins_dir = "~/.tailor/plugins/" # v0.6.22：可选，全局插件目录，前导 `~` 展开为家目录
name = "host"
version = "0.3.0"

[build]
plugin-mode = "dynamic"            # CLI `--plugin-mode` 可覆盖
plugin-output = "out/plugins"      # v0.6.10：可选，插件 dll/so 全局输出目录
plugin-dirs = ["../shared/plugins"] # v0.6.21：可选，外部插件目录清单，按顺序优先查找
copy = [{ from = "assets/data.txt", to = "data/data.txt" }] # v0.6.23：可选，构建产物生成后按清单复制文件到输出目录

[plugins.math]
abi = "dist/math/math.tessabi.json"  # 两种模式均必需（引用 tlb 时可省略）
source = "plugins/math/src/math.tess" # static 必需；dynamic 可用于自动构建
tlb = "dist/math/math.tlb"            # v0.6.7：dynamic 只引用 `.tlb` 专用库
output = "out/math"                   # v0.6.10：可选，按插件覆盖输出目录
```

```tess
import plugin::math;

fn main() -> Result<Unit, Error> {
    let sum = math::add(1, 2)?;
    print(format("{}\n", sum));
    return ok(());
}
```

```text
tessrc build --plugin-mode=dynamic plugins/math/src/math.tess  # 独立插件库 -> plugins/math/src/math.tlb（无需 `main`）
tessrc build --plugin-mode=dynamic host.tess  # 宿主 exe + 插件库（source 或 `.tlb`）
tessrc build --plugin-mode=static  host.tess  # 单个 exe，插件源码编入
```

v0.6.7 起插件库不再要求 `main`：当输入 `.tess` 文件对应清单 `[plugins.<别名>].source` 或 `[lib] root` 时，`build --plugin-mode=dynamic` 只在源文件旁（或 `-o`）产出 `<stem>.tlb`。宿主清单不再接受 `path`，`dynamic` 只允许 `source` 或 `tlb`，并由 `.tlb` 内的 `plugin.mb` 生成 `.dll`/`.so`。显式 `--plugin-mode` 预先校验取值（`dynamic`/`static`）；无清单、清单无 `[plugins.*]` 或输入未匹配且无 `main` 时以 `E4020` 明确失败。

编译器根据 `.tessabi.json` 重建 `plugin::<别名>` 调用面，无需新增语法即可保持类型安全。`dynamic` 在首次调用时惰性加载，失败给出 `R1101`/`R1102`/`R1103`/`R1104`；`static` 把插件源码加入宿主模块图并只产一个可执行文件。缺项一律以 `E9007`/`E9008` 失败，不静默回退。

自 v0.6.6 起插件编译先产出 `.mb`（MIR 二进制压缩容器），再打包为 `.tlb`（Tess 专用库，确定性 STORE zip，固定 1980-01-01 时间戳）：内含 `tlb.json`、`<别名>.tessabi.json`、`<别名>.h`、`plugin.mb` 以及 `src/` 下入口 `.tess` 与其模块图中全部相关源码；引用其它 `.tlb` 时仅在 `tlb.json` 的 `references` 中记录引用信息。宿主清单可用 `tlb = "dist/<别名>/<别名>.tlb"` 替代 `source`/`abi` 引用预构建库：`static`（单文件）编译解包 `.tlb` 内全部 `.tess` 源码组合编译为单个可执行文件；`dynamic`（非单文件）编译由 `.tlb` 中的 `plugin.mb` 生成 `.dll`/`.so` 再由主程序调用。损坏或不匹配目标的 `.tlb` 以 `E9007` 失败闭合，不落半成品。

自 v0.6.9 起动态插件与共享库构建会把声明的 `extern [ "库名" ] fn` 导入透传给 `tess-link`（`--allow-import` / `--allow-import-from`）：源码构建从模块图 AST 收集，仅引用 `.tlb` 的动态重建则从归档打包的 `.tess` 源码收集，既有归档中调用平台或第三方 DLL/SO 符号（如 `ws2_32.dll`、或 `kernel32.dll` 的 `GetProcessHeap`）的插件不再报 `undefined symbol`。

自 v0.6.10 起动态插件共享库按 `<别名>.<版本>.<扩展名>` 命名（`<版本>` 取 `[package] version`，缺省 `0.0.0`）。`[build] plugin-output` 设置全局输出目录，`[plugins.<别名>] output` 按插件覆盖（均为相对 `tess.toml` 的目录；绝对路径与 `..` 以 `E9007` 失败）。未配置时 `build` 把库写在主程序同目录（`-o` 或默认 `<源码名>.exe` 路径），`run` 保持 `dist/<别名>/<target>/`，配置了目录时 `run` 同样遵循；包元数据（`<别名>.h`、`<别名>.tessabi.json`、`<别名>.tlb`、`tess_abi.h`）仍保存在 `dist/` 下。

自 v0.6.21 起 `[build] plugin-dirs = ["../shared/plugins", ...]` 声明外部插件目录清单（相对 `tess.toml` 所在目录或绝对路径）。`[plugins.<别名>]` 声明的 `source`、`abi`、`tlb` 逐文件独立解析：先按清单顺序在各外部目录中查找，全部未命中时才回退项目目录（`tess.toml` 所在目录）；清单须为字符串数组且元素非空，否则报 `E9007`。`[lib] root` 不属于插件声明，不受影响。

自 v0.6.22 起 `[package] plugins_dir = "~/.tailor/plugins/"` 声明全局插件目录（tailor 安装约定）。前导 `~`（单独 `~`、`~/` 或 `~\`）展开为家目录（Windows 优先 `USERPROFILE`，其它平台优先 `HOME`，另一变量兜底；两者均未设置时按原样处理）；`[build] plugin-dirs` 条目同样支持 `~` 展开。查找顺序为 `[build] plugin-dirs` 各项 → `[package] plugins_dir` → 项目目录；`plugins_dir` 非字符串或为空串报 `E9007`，`[lib] root` 不受影响。独立插件库构建（`build <插件源码或 [lib] root>`）同时接受 `--plugin-mode=static` 与 `dynamic`：static 产出与 dynamic 同构的 `.tlb` 归档（契约、头文件、`plugin.mb`、打包源码与依赖），依赖中声明 `export = "dynamic"` 时仍报 `E4020`（请改用 `--plugin-mode=dynamic`）。

自 v0.6.23 起 `[build] copy = [{ from = "assets/data.txt", to = "data/data.txt" }]` 声明复制文件清单：每个条目为内联表 `{ from = "...", to = "..." }`，`from` 相对 `tess.toml` 所在目录、`to` 相对输出目录（完整目标文件路径，父目录自动创建）；两者不得为空、不得为绝对路径、含 `..` 或盘符，否则报 `E9007`；未知键报 `E9004`。清单在 `build`、`run`、`build --lib` 以及独立/动态插件库构建成功后执行复制（`run` 无 `-o` 时复制到清单目录，否则复制到 `-o` 所在目录）；仅支持单文件条目（不含目录/通配符），源文件缺失或复制失败报 `E9007`（退出码 2）且不产出构建产物。

自 v0.6.16 起 MIR 后端回收新分配的 `String` 值（`+` 拼接、`format` 中间片段与参数转换、`trim`/`to_upper`/`to_lower`/`to_string`、`std::string::byte_slice`、`std::json::stringify` 等临时值在使用、丢弃或重赋值时释放）；自有 `String` 局部变量在作用域退出/`return`/`break`/`continue`/重赋值时释放，函数级别名预扫描对可能被别名的变量保持泄漏安全（不悬垂），插件桥接 `__tess_ffi_*` 返回的 `Result` 块按新鲜对象回收。Win64 大栈帧探测补齐末页访问，COFF 单节重定位超过 65,535 条时使用标准溢出编码（`IMAGE_SCN_LNK_NRELOC_OVFL`）。

自 v0.6.11 起插件可调用另一个插件：`tess.toml` 的 `[plugins.<别名>]` 新增 `export = "static" | "dynamic"` 声明依赖插件的编译时导出方式（构建插件库时必填，缺失或非法报 `E9008`）。`static` 把依赖插件源码合并进当前插件模块图并打包到当前 `.tlb` 的 `src/deps/<别名>/`（源码中用 `import plugin::<别名>;` 直接调用）；`dynamic` 把依赖插件的 `plugin.mb` 与合约复制到当前 `.tlb` 的 `deps/<别名>/`，当前插件共享库通过动态桥接加载由该 `.mb` 生成的依赖库（`<别名>.<版本>.<扩展名>`，默认位于 `dist/<别名>/<target>/`）；动态依赖所需的桥接辅助汇编保存在 `.tlb` 的 `bridge.s` 条目。`.tlb` 的 `tlb.json` 新增 `deps` 数组记录依赖别名、导出方式、哈希与入口。自 v0.6.12 起，若依赖插件导出方式为 `dynamic`，引用它的主体插件也必须使用 `--plugin-mode=dynamic` 编译；static 构建命中 `dynamic` 依赖（无论由 `tess.toml` 声明还是内嵌于 `.tlb` 归档）时报 `E4020` 拒绝。自 v0.6.13 起，自举端 `tessc` 的独立插件库构建路径（`build --plugin-mode=dynamic <插件源码>`）同步解析并注册带 `tlb`/`source` + `abi` + `export` 的 `[plugins.<别名>]` 依赖，使插件源码中的 `import plugin::<别名>;` 在构建阶段与 `tessc check` 一致可用，并生成与参考端一致的静态合并（`src/deps/<别名>/`）、动态嵌入（`deps/<别名>/plugin.mb` + 合约 + `bridge.s`）与 `deps` 元数据；自 v0.6.14 起，`[lib] root` 独立插件库 `.tlb` 构建（`build --plugin-mode=dynamic <[lib] root>`）同样解析并注册 `[plugins.<别名>]` 依赖（`current_alias` 取 `[package] name`，跳过自引用条目），`static` 合并/解包依赖源码（含多文件依赖的相对导入）到 `src/deps/<别名>/`，`dynamic` 嵌入 `plugin.mb` + 合约与 `bridge.s`，并生成 `deps` 元数据，与 `[plugins.<别名>] source` 路径及 Rust 参考端一致；自 v0.6.15 起，自举端宿主静态消费 `.tlb`（`plugin-mode = "static"`）时同样注册归档内嵌的静态依赖（源码位于 `dist/<别名>/src/deps/<依赖>/`，合约 `deps/<依赖>/<依赖>.tessabi.json`），使解包插件源码中的 `import plugin::<依赖>;` 可解析且依赖计入 `bundled` 输出，与 Rust 参考端一致；自举端宿主动态依赖物化仍待后续切片。

自 v0.6.8 起目录创建改用运行时原生 `std::fs.mkdir`（Windows 走 `CreateDirectoryW`，Linux 走 `mkdir(2)`），不再派生 `cmd`/`mkdir` 子进程；自举端 `tessc` 在空或受限 `PATH` 下也能正常解包 `.tlb` 源码并创建构建目录，不再受 `call "mkdir"` 外部命令解析影响。

### C ABI 示例：从 Rust、Python、C# 调用 Tess

[`demo/clib/`](demo/clib/) 用 Tess 编写 `add`，由自举编译器构建为 cdylib，并由 Rust、Python、C# 三个消费端在运行时加载同一个库：

```bash
compiler-tess/build.sh            # Windows：compiler-tess\build.ps1
cd demo/clib
./build.sh                        # Windows：.\build.ps1 -> build/tess_clib/

python python/add_demo.py
cargo run --manifest-path rust/Cargo.toml
dotnet run --project csharp
```

清单把 `tess_clib_add` 导出为 `TessStatus tess_clib_add(int64_t a, int64_t b, int64_t *out_ret)`：`Int` 映射为 `int64_t`，结果经 `out_ret` 写出。三个消费端都先检查状态码；整数溢出（`INT64_MAX + 1`）表现为状态码 `1`（panic），而不是补码回绕。该示例仅在 Windows 验证；Unix 脚本已提供但尚未在本仓库验证，详见 [`demo/clib/README.md`](demo/clib/README.md)。

## 能力总览

| 领域 | 当前已支持 |
| --- | --- |
| **核心类型** | `Int8/16/32/64`、`UInt8/16/32/64`（`Int` 默认 `Int64`）、`Bool`、`Float32`/`Float64`、`Char`、`String`、`Option`、`Result`；结构体/枚举可组合出复合类型。 |
| **声明** | 函数（含递归）、`let`/`var`、`const`、`type` 别名、`struct` + `impl`、`enum`、`trait`（静态派发）、泛型函数与泛型类型的单态化、非捕获 lambda、`unsafe` 块。 |
| **模块（v0.4）** | 相对路径文件引入（`import "util.tess" as util;`）、`pub` 可见性、静态模块图、按模块键限定类型身份与符号，以及可配置标准库根（`--stdlib-dir`、`TESS_STDLIB`、`tessrc stdlib`）。已在 Rust 参考实现 `tessrc` 与自举编译器 `compiler-tess` 双端落地，错误码与行列区间一致。 |
| **插件（v0.3）** | `tess.toml` 插件声明、编译器注入 `plugin::<别名>` 模块、惰性 `LoadLibraryW`/`dlopen`、`R1101`–`R1105`、源码插件与 `--plugin-mode=dynamic|static`。已在 Rust 参考实现 `tessrc` 与自举编译器 `compiler-tess` 双端落地。 |
| **MIR + x86-64 后端（v0.5 M18–M24，M24 进行中）** | 目标无关 MIR 与 SSA 校验器、确定性 `.mir` 文本，自研 x86-64 System V 汇编后端（已接入默认 `build`/`run`），以及自研汇编器与 ELF64/COFF x64 目标文件写入器；支持 `--emit-mir`/`--emit-asm`/`--emit-obj`/`--no-link`，`tess-objdump` 可回读产物。ELF 在 Linux 上已做端到端验证（M22D 起由自研 `tessrc link` 链接；早期切片用 `cc`）；M22J 起自研 `tess-link` 也能把 COFF x64 对象/归档链接为 Windows PE32+ 可执行文件，M22M 起 Win64 ABI 汇编后端配合 `runtime/platform/windows` 垫片与 `runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib`，使最小 Tess 程序（字符串、数组、结构体/枚举、浮点、panic 与 `tessrc test`）可在 Windows x86-64 宿主构建运行；M22T 起 Windows x86-64 的 `--debug` 构建在 PE 映像中直接携带 DWARF 4（`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str`，经 `/offset` 长节名与文件尾 COFF 字符串表保存，不生成 PDB，`.pdata`/`.xdata` 继续承担回溯），M22O 起 `std::fs` 的读写/复制/删除/列目录、M22P 起 `std::process` 的 run/spawn/管道捕获、M22R 起 plugin 运行时与桥接已可在 Windows x86-64 使用；M22U 起控制台 stdout/stderr 先经 `GetConsoleMode` 检测，再用 `WriteConsoleW` 写 UTF-16（UTF-8 解码后），非 ASCII 输出无需 `chcp 65001`，重定向管道/文件仍保持原始 UTF-8 字节。M22V 起 `--debug` 构建为参数与源码级局部变量生成 DWARF DIE 与 `DW_OP_fbreg` 帧位置（ELF 与 PE 共用），内部降级临时槽不进入调试信息；M22W 起嵌套词法作用域局部使用 `.debug_loc` 位置列表限定可见区间（ELF 与 PE 共用）。M22D 起默认 `build`/`run`/`test` 由自研汇编器编码并用 `tessrc link` 链接 `libtessrt.a`，不再调用 `as`/`cc`/`runtime.c`。M21A 新增 `unsafe` 内存内建（`ptr_from_int`/`load_u8`/`store_i64`/`memcpy` 等）、宽窄 load/store、确定性 `ar` 归档写入器与 `tessrc build-runtime`。M21B 把固定 64 KiB 竞技场改为 mmap 按需增长的首次适配分配器（块切分、相邻空闲块合并、>64 KiB 独立映射并在释放时 `munmap`），并新增 `runtime/core/string.tess`（ARC 字符串核心）与 `runtime/core/format.tess`（i64/bool/char），按模块分别编入 `libtessrt.a`；M21C 新增 `runtime/core/array.tess`（COW 缓冲核心：分配/扩容/释放/克隆/写时复制/切片/contains/排序及 MIR 数组辅助）与 `tess_f64_to_str`/`tess_f32_to_str`（不依赖 `printf` 的 `%g` 风格固定精度格式化，denormals 末位差异已声明），归档为 `array.o`；M21D 新增 `runtime/core/panic.tess`（人类可读与 JSON Lines panic 报告、帧栈、退出码 1）、`runtime/core/io.tess`（raw `read`/`write`）与 `runtime/core/path.tess`（join/basename/dirname/extension），归档新增 `panic.o`/`io.o`/`path.o`；M21E 新增 `runtime/core/fs.tess`（读/写/复制/存在/目录判定/删除/列目录与 `tess_last_error`，raw 系统调用，`getdents64` 取代 `ls`）与 `runtime/core/cli.tess`（argv/envp/exit/test index，`_start` 现把 argc/argv 传给 `main`），归档新增 `fs.o`/`cli.o`；M21F 新增 `runtime/core/process.tess`（`tess_process_run` 经 `/bin/sh -c` 捕获 stdout/stderr；`tess_proc_spawn`/`read_chunk`/`write_str`/`close_stdin`/`wait`/`tess_stdio_poll`/`tess_stdin_read_chunk`/`tess_stdout_write_str` 经 raw `pipe`/`fork`/`dup2`/`execve`/`wait4`/`poll` 实现，不依赖 libc）与 `build`/`run`/`test --rebuild-runtime`，归档新增 `process.o`；M21G 新增 `runtime/core/ffi.tess`（按 runtime.c 转义规则构造 JSON 错误记录、`tess_array_from_view`、ABI 释放函数、`tess_abi_result_ok`/`from_status` 与最小 JSON 字段扫描），`shim.s` 新增按 SysV `rax:rdx` 返回的 16 字节视图函数（`tess_abi_last_error`/`string_view`/`array_view`），归档新增 `ffi.o`；M21H 新增 FFI 边界守卫（`runtime/platform/linux/ffi_guard.s`：`tess_ffi_jmp_buffer`/`tess_ffi_guard_arm`/`tess_ffi_guard_disarm` 与按需拉取的 `longjmp` thunk），并把 `panic.tess` 接线为记录 `{"code":"R1xxx",...}` 后 longjmp 回 C 包装，归档新增 `ffi_guard.o`（纯程序不拉取该成员，仍无 libc 依赖）；M21I 新增 plugin 模块：`runtime/core/plugin.tess`（按 path 缓存句柄、SHA-256 文件校验、1101/1102/1103/1105 错误记录与 `tess_plugin_open`/`symbol`/`error_result`/`panic_result`）与 `runtime/platform/linux/plugin_os.s`（`dlopen`/`dlsym`/`dlerror` 封装、dlsym 函数指针 thunk、SHA-256 K 表与 16 字节视图），归档新增 `plugin.o`/`plugin_os.o`，其中 `plugin_os.o` 仅在引用 plugin 符号时拉取；M22D 起默认链接切换为自研链接器。M22A 新增 Linux x86-64 自研 ELF64 静态链接器（`tess-link` 与 `tessrc link --entry/--print-map`）：全局符号解析、`ar` 成员按需拉取、`Pc32`/`Plt32`/`Abs64`/`Abs32` 重定位与 `ET_EXEC` 写出，并在 `libtessrt.a` 中加入 `_start` 启动垫片（M22D 起 `tess_exit` 由 `cli.o` 提供）；`--emit-obj` + `build-runtime` + `link` 可在不调用 `cc`/`ld` 的情况下产出并运行可执行文件（Windows PE/COFF 链接已由 M22J 交付）。M22B 新增 libc 动态导入（仅当引用 runtime 的 `dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp` 时）：生成头部 `PT_LOAD`（供 `AT_PHDR`）、`PT_INTERP`、`PT_DYNAMIC`、`DT_NEEDED=libc.so.6`、SysV `.hash`、`.dynsym`/`.dynstr`、`.rela.plt`（`R_X86_64_JUMP_SLOT`）与（M22S 起）惰性 PLT0 + 每导入桩；其余未定义符号仍失败闭合，纯程序保持静态且无 libc；`dlerror`、`dlopen("libc.so.6")` 与 runtime `plugin_os.o` 插件加载对象均可经 `tessrc link` 链接运行，两遍产物逐字节一致。M22C 在 MIR 后端恢复 `tessrc test`：根模块 `test` 块按源码顺序降级为 `tess_test_<index>`，后端生成专用 `main` 包装经 `tess_test_index`（`argv[1]`）选择用例、未知序号退出 2，M22C 时 `build_test_executable_with` 复用 `as`+`cc`+`runtime.c` 路径；M22D 起测试执行切换到自研汇编器 + `tessrc link` + `libtessrt.a`。普通构建仍跳过 test 块。M22D 已交付默认链接切换：Linux x86-64 的 `build`/`run`/`test` 由自研汇编器 + `tessrc link` + `libtessrt.a` 完成（`CodegenOptions.runtime_archive`，CLI 自动定位并按 mtime 增量重建归档），不再调用 `as`/`cc`/`runtime.c`；runtime 补齐 `print`/`eprint`/`eprintln` 与 `String::split`/`chars`，`--link-arg` 在自研路径报 `E4020`。M22E 新增自研 DWARF 4 调试信息：`--debug` 降级时发射 MIR `source_loc`，后端写 `.file`/`.loc`，新增 `debug.rs` 生成 `.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` 与最小 `.eh_frame`（每函数一条 `rbp` 帧 FDE），由 `tessrc link` 合并并重定位到最终地址；`build --debug` 与 `tessrc dap` 均走自研路径，不再需要 `as` 或 C 编译器。M22F 新增 Linux 共享库：`tess-link --shared` / `tessrc link --shared` 写出 `ET_DYN`，含头部 `PT_LOAD`、`PT_DYNAMIC`、SysV `.hash`、`.dynsym`/`.dynstr`、最小节头表与 `.rela.dyn`（`R_X86_64_RELATIVE`）；只导出命令行输入对象的全局符号（Tess `pub fn` 与 `main`），归档 runtime 成员保持内部可见，libc 导入写 `DT_NEEDED=libc.so.6` 与 PLT/GOT，纯程序共享库无 `PT_INTERP`/`DT_NEEDED`；C `dlopen`/`dlsym` 探针可加载并调用 `tess_fn_add(20,22)=42`。M22G 新增 Linux 自研 cdylib 代码生成：`tessrc build --lib` 为每个清单导出生成 C ABI 包装（libc `setjmp` panic 边界与 `ffi_guard.s` 的 `longjmp` thunk 配对、Bool/Char/字符串/切片校验与复制、`Result` 解包、`TessStatus` 0/1/2/3）、MIR `tess_abi_version` 与按 `rax:rdx` 返回 16 字节视图的汇编 `tess_abi_info`；内部 Tess 函数不导出，`LinkOptions.exports` 受控拉取 `tess_abi_*` runtime 辅助符号，`setjmp` 加入 libc 导入白名单，产物经自研汇编器 + `tess-link --shared` + `libtessrt.a` 链接，不调用 clang/LLVM/`as`/`cc`。M22H 用 MIR 桥接取代编译器生成的 C 桥接：dynamic 经 `tess_plugin_open`/`tess_plugin_symbol` 缓存句柄/符号并间接调用 C ABI 包装，`&String`/`&[T]` 按 `{data,len}` 两个寄存器参数编组，非零 `TessStatus` 经插件 `tess_abi_last_error` 转为错误 `Result`；static 在 `setjmp` panic 守卫下直调编入函数并用 `tess_abi_result_ok` 包装。MIR 同时补齐 `?` 传播、`Result<Unit, Error>` main（Err 打印 `error: <message>` 并退出 1）、`Result::unwrap_err` 与 `Error` 字段访问，16 字节视图由汇编助手按字段复制而非 `rax:rdx` 返回；插件宿主在 `PATH`/`TESS_AS`/`TESS_CC` 失效时仍可构建运行，且不再生成 C。降级覆盖非泛型函数、结构体/枚举、数组、`match`、`String`/数组方法、`Option`/`Result` 的 `unwrap`/`unwrap_err`/`is_*`、`?` 传播、`Result<Unit, Error>` main、`format` 与 `assert`，并补齐 `Error::new` 与引用接收者的字段/方法访问；泛型、动态 trait 派发与闭包报 `E4008`。插件桥接构建自 M22H 起由 MIR 生成。M22I 让 `abi verify --library` 直接读取 ELF64 `ET_DYN` 的节表、`.dynsym`/`.dynstr` 导出、`DT_NEEDED` 与内嵌清单 JSON——不执行库、不调用 C 编译器；非 ELF、截断或不匹配输入均失败闭合。M22J 新增 Windows x64 PE32+ 可执行文件：`link/pe.rs` 链接 COFF x64 对象与 COFF/GNU 归档，生成 `kernel32.dll` 导入（ILT/IAT/hint-name/thunk）、`.pdata` 异常目录与 `.reloc` `DIR64`，并对调试/展开节、ELF 输入与白名单外符号失败闭合；最小 `ExitProcess` 程序已在 Windows x86-64 宿主运行。M22K 新增 `--shared` DLL 输出：`IMAGE_FILE_DLL`、无默认入口，以及按名称排序的 `.edata` 导出目录（命令行输入对象的全局符号，加 `LinkOptions.exports` 指定的归档 ABI 辅助符号；其余归档成员保持内部可见）。M22L 新增自研 `tess-res` 资源编译器（`tessrc res`），把 `resources/tess.rc` 的 `ICON`/`VERSIONINFO` 子集编译为 COFF `.rsrc` 对象，并由自研 PE 链接器合并、写出资源数据目录，不再调用 `llvm-rc`。M22M 为 x86-64 汇编后端补齐 Win64 调用约定（参数寄存器、32 字节 shadow space、栈参数偏移、`rdi`/`rsi` 帧槽保存）与 `runtime/platform/windows/{shim,start}.s`（kernel32 `VirtualAlloc`/`VirtualFree`、`GetStdHandle`+`WriteFile`/`ReadFile`、`ExitProcess`、`GetCommandLineA` 命令行解析），`build-runtime --target x86_64-pc-windows-msvc` 产出确定性 COFF `tessrt.lib`，Windows 宿主默认 `build`/`run`/`test` 切换为自研汇编器 + `tess-link` + `tessrt.lib`；当时 `--debug`、Windows 调试信息与跨目标构建以 `E4020` 失败闭合（M22T 起 Windows `--debug` 已支持）。M22Q 把自研 cdylib 代码生成扩展到 Windows x64：Win64 视图参数按引用传递、经隐藏 sret 指针返回 `tess_abi_*` 视图、无 CRT 的 `setjmp`/`longjmp` panic 边界（`ffi_guard.obj` 纳入 `tessrt.lib`），`tessrc build --lib` 产出 PE32+ DLL，并由 `LoadLibraryW`/`GetProcAddress` 与 `abi verify --library` 端到端验证。M22N 新增只读 PE32+ 解析器（`obj/pe.rs`），`abi verify --library` 也可静态校验 Windows DLL 导出表与内嵌 ABI 清单（不加载映像）。M22P 新增 Windows x64 进程运行时（`CreatePipe`/`CreateProcessW`/`PeekNamedPipe`/`WaitForSingleObject`/`GetExitCodeProcess`，`process.obj` 纳入 `tessrt.lib`）与 `std::process` MIR 降级。M22R 补齐 Windows x64 插件运行时：`runtime/platform/windows/plugin_os.s` 以 kernel32 `LoadLibraryW`/`GetProcAddress`/`FormatMessageW` 实现加载器，`plugin.obj`/`plugin_os.obj` 纳入 `tessrt.lib`，MIR 插件桥接按 Win64 规则以引用传递 `TessStrView`/`TessSliceView`，dynamic 与 static 插件均可在 Windows 运行。M23A 在自举端镜像 MIR 数据模型、确定性打印与结构校验器（`compiler-tess/src/100_mir.tess`/`110_lower.tess`，`build --emit-mir`）；M23B 第一切片镜像栈槽式 System V 指令选择与 AT&T 汇编发射（`120_target.tess`/`130_asm.tess`，`--emit-asm --no-link`），第二切片镜像编码器与 ELF64 目标文件写入（`140_encode.tess`/`150_obj.tess`，`--emit-obj --no-link`），第三切片补齐 Win64 ABI（参数寄存器、32 字节影子空间、栈参数偏移 48、`rdi`/`rsi` 保存），四者均与参考后端逐字节一致，Linux SysV 字节不变；第四切片新增 Win64 COFF 目标文件写入（`.rdata` 改名、合成 `.pdata`/`.xdata` 展开表、COFF 符号/重定位/字符串表布局），`--emit-obj --no-link` 在 Windows 宿主产出 `.obj`，hello/arith 与参考 `obj/coff.rs` 逐字节一致。 |
| **控制流** | `if`/`else if`/`else`、`while`、`for`（区间与数组）、`break`、`continue`、`return`、带穷尽性检查的 `match`。 |
| **错误处理** | `Option`、`Result`、`?` 传播、`unwrap`/`is_some`/`is_none`/`is_ok`/`is_err`/`unwrap_err`。 |
| **集合** | 定长与动态数组，`len`、`is_empty`、`get`、`push`、`set`、`pop`、`slice`、`contains`、`sort`；COW 值语义。 |
| **字符串** | ARC 值语义、拼接、`len`、`contains`、`starts_with`、`ends_with`、`trim`、`to_upper`、`to_lower`、`to_string`、`chars`、`split`、`parse_int`。 |
| **标准库** | `std::cli`、`std::fs`、`std::io`、`std::process`、`std::path`（面向 CLI 的子集）、`std::string`、`std::vec`、`std::map`、`std::json`，以及 `std::dynlib` 检查 API（双端编译器）。 |
| **工具链** | `check`、`build`、`run`、`test`、`fmt`、`doc`、`dap`；目录递归；按需输出 MIR（`--emit-mir`）与汇编（`--emit-asm`）；结构化 panic 报告。 |
| **诊断** | `E1xxx`–`E9xxx` 编译诊断与 `R1xxx`/`R11xx` 运行期错误，支持人类可读与 JSON Lines。 |

## 里程碑与路线图

| 里程碑 | 范围 | 状态 |
| --- | --- | --- |
| **M0** | 前端骨架：词法、语法、AST、诊断与 `check` CLI。 | ✅ |
| **M1** | 语义检查：名称解析、HM 类型推导、泛型、trait、借用基础、`match` 穷尽性。 | ✅ |
| **M2** | 原生代码生成：ARC 字符串、`build`/`run`（历史 LLVM 路径，现由 M19 MIR 后端替代）。 | ✅ |
| **M3** | 完整语言代码生成：`struct`/`impl`、`enum`/`match`、泛型、`Option`/`Result`、数组、标准库、`tessrc test`。 | ✅ |
| **M4** | 工具链：DWARF、结构化 panic、DAP、`fmt`、`doc`、标准库补全。 | ✅ |
| **M5** | 性能与自举前端：COW 数组、缓冲回收、`String +`/`chars`、`compiler-tess` 前端。 | ✅ |
| **M6** | 自举语义检查，与参考实现 `check_source_full` 对齐。 | ✅ |
| **M7** | 自举 LLVM IR 后端与原生可执行文件。 | ✅ |
| **M8** | 自举工具链：`test`、`fmt`、`doc`、`dap`、调试信息、JSON 错误。 | ✅ |
| **v0.2** | 运行时正确性、行为对齐与语义/体验改进（[计划](design/plan/v0.2升级计划.md)）。 | ✅ |
| **v0.3** | 动态库与类型安全动态模块：稳定 C ABI、`tess.toml` 导出清单、生成的头文件/ABI 契约，以及 dynamic/static 双构建模式的 L2 插件。M10–M12B 已在 `tessrc` 与 `compiler-tess` 双端落地（[计划](design/plan/v0.3升级计划.md)）。 | ✅ |
| **v0.4** | 文件引入：显式相对路径模块导入、`pub` 可见性、静态模块图、跨模块类型身份与可配置标准库根。M13–M17 已在 Rust 参考实现（`tessrc`）与自举编译器（`compiler-tess`）双端落地（[计划](design/plan/v0.4升级计划.md)）。 | ✅ |
| **v0.5** | 完全自主可控编译器（AI 友好）。**M18（MIR/校验器）、M19（自研 x86-64 汇编后端）、M20（自研汇编器 + ELF64/COFF 目标文件写入器）、M21A（unsafe 内存内建、归档库写入、`tessrc build-runtime` 与首个 Tess 分配器）、M21B（mmap 分配器与字符串/标量格式化模块）、M21C（数组 COW 核心与浮点格式化）、M21D（panic/io/path runtime 模块）、M21E（文件系统与命令行 runtime 模块及启动参数捕获）、M21F（process runtime 模块与 `--rebuild-runtime`）、M21G（FFI 边界模块与 16 字节 C ABI 视图）、M21H（FFI 边界守卫、按需拉取的 longjmp thunk 与 panic 接线）、M21I（plugin 运行时、SHA-256 与 libc 隔离的 `plugin_os.o`）、M22A（Linux ELF64 自研静态链接器 `tess-link`/`tessrc link` 与 `_start` 启动垫片）、M22B（libc 动态导入，打通 plugin 程序的 `tessrc link` 链接）、M22C（恢复 `tessrc test`：按序降级测试函数 + 测试分发包装）、M22D（默认 `build`/`run`/`test` 切换为自研汇编器 + `tessrc link` + `libtessrt.a`，无需 `as`/`cc`）与 M22E（自研 DWARF 4 行表/函数信息与 `.eh_frame`，`build --debug` 与 `tessrc dap` 不再依赖 `as`/`cc`）与 M22F（自研 Linux `ET_DYN` 共享库：导出表、`R_X86_64_RELATIVE` 与可选 libc 导入）与 M22G（Linux cdylib 代码生成：MIR C ABI 导出包装、`tess_abi_version`/`tess_abi_info`、受控 `tess_abi_*` 导出与不经 clang/LLVM/`as`/`cc` 的 `tess-link --shared` 链接）与 M22H（自研插件桥接代码生成：dynamic/static 的 MIR 桥接、`?` 传播与 `Result<Unit, Error>` main）与 M22I（静态 ELF ABI 校验：`abi verify --library` 直接读取导出表与内嵌清单，不再调用 C 编译器）与 M22J（Windows x64 PE32+ 可执行文件：COFF 对象/归档、`kernel32.dll` 导入、`.pdata` 与 `.reloc`）与 M22K（Windows x64 `--shared` PE32+ DLL 与名称排序 `.edata` 导出表）与 M22L（自研 `tess-res` 资源编译器与 PE `.rsrc` 合并，替代 `llvm-rc`）与 M22M（Win64 ABI 汇编后端、Windows kernel32 垫片与 `tessrt.lib`，打通 Windows 默认构建）与 M22N（只读 PE32+ 导出目录解析与 Windows DLL 静态 ABI 校验，不加载映像）M22O（Windows x64 文件系统运行时：kernel32 W API 垫片、`fs.obj` 纳入 `tessrt.lib`、`std::fs` MIR 降级）、M22P（Windows x64 进程运行时：`CreatePipe`/`CreateProcessW`/`PeekNamedPipe`/`WaitForSingleObject`、`process.obj` 纳入 `tessrt.lib`、`std::process` MIR 降级）、M22Q（Windows x64 cdylib：Win64 视图按引用与无 CRT panic 边界）、M22R（Windows x64 plugin 运行时与桥接）、M22S（ELF 惰性 PLT 绑定）与 M22T（Windows x64 PE 调试信息：`.debug_*` 节、`/offset` 长节名与文件尾 COFF 字符串表、`--debug` 构建）与 M22X（Windows 结构化异常表 `.pdata`/`.xdata` 静态校验与 `UNWIND_INFO` 编码修正）已在 `tessrc` 落地，Rust 编译器已移除 LLVM/inkwell/llvm-sys/clang 依赖。** M21 其余项（移除 `runtime.c`）与 M22 其余项（PDB）与 M22X（Windows 结构化异常表 `.pdata`/`.xdata` 静态校验与 `UNWIND_INFO` 编码修正）与 M23A 自举端 MIR 镜像（`100_mir.tess`/`110_lower.tess`、`--emit-mir`/`--no-link`，标量/控制流核心子集）、M23B 第一切片（`120_target.tess`/`130_asm.tess`、`--emit-asm`）、第二切片（`140_encode.tess`/`150_obj.tess`、`--emit-obj`、ELF64 目标文件逐字节对拍）、第三切片（Win64 ABI、影子空间与 `rdi`/`rsi` 保存、`x86_64-pc-windows-msvc` 汇编逐字节对拍）、第四切片（Win64 COFF 目标文件、`.pdata`/`.xdata` 展开表逐字节对拍）与 M23C 第一切片（`std::cli`/`std::path`/`std::string` 字节函数/`std::dynlib` 的 MIR 运行时映射、`runtime/core/dynlib.tess`、自举端 `build`/`run` 接入自研目标文件 + `tess-link` + runtime 归档）已在 `tessrc`/`compiler-tess` 落地；M23C 第二切片（自举端 `test` 模式：根模块 `test` 块降级为 `tess_test_<index>`、`assert` 内建失败经 `tess_panic` 退出非零、按 `argv[1]` 分派的测试包装在 SysV/Win64 与 Rust M22C 逐字节一致，自举 `tessrc test` 的 TAP 输出、失败续跑与退出码同 `tessrc test`）已交付；M23C 第三切片（unsafe 内存内建与 `build-runtime` runtime 重建）、第四切片（`format` 内建、range 形式 `for`、字符字面量的基础语料子集）、第五切片（数组字面量与重复、下标读取、`.len()`/`.is_empty()`、`for-in` 数组迭代的数组语料子集）、第六切片（结构体字面量与默认字段、字段读取、字段赋值的结构体语料子集）、第七切片（非泛型用户枚举、单元与带载荷变体构造、`match` 变体/字面量/通配模式与简单载荷绑定的枚举与 `match` 语料子集）第八切片（内置 Option/Result 的 `some`/`ok`/`err`/`none` 构造、`some`/`none` 匹配、`?` 传播与 `Error::new`）、第九切片（全部数组方法 `push`/`set`/`pop`/`sort`/`contains`/`slice`，覆盖 Int/String/Float64/Bool/UInt8 元素与空数组 `pop` 的 `none` 分支）、第十切片（数组下标赋值 `xs[i] = v`，参考端与自举端同时降级为 `ArraySet`）、第十一切片（复合下标赋值 `xs[i] += v`/`-=`/`*=`/`/=`/`%=`，参考端与自举端按 `ArrayGet → Binary → ArraySet` 降级，定长数组元素复合赋值仍 `E4008` 失败闭合）与第十二切片（内置 `Option`/`Result` 方法 `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`，逐指令镜像参考端，`unwrap_or` 等未支持方法 `E4008` 失败闭合）、第十三切片（String 方法 `len`/`trim`/`to_upper`/`to_lower`/`to_string`/`contains`/`starts_with`/`ends_with`/`split`/`chars`/`parse_int` 与标量 `to_string`，逐指令镜像参考端，`String.is_empty()` 等未支持方法 `E4008` 失败闭合）与第十四切片（`std::cli` 的 `args`/`env`/`exit`、`std::path` 的 `join`/`basename`/`dirname`/`extension`、`std::string` 的 `byte_slice`/`byte_find` 调用，逐指令镜像参考端，其余 `std::process`/`std::dynlib` 调用 `E4008` 失败闭合）与第十五切片（`std::fs` 的 `read_text`/`write_text`/`write_bytes`/`copy`/`exists`/`is_dir`/`remove`/`list_dir` 调用，`Result<Unit|String, Error>` 经共享 `Result` 助手构造并通过 `?` 传播，逐指令镜像参考端）与第十六切片（`std::process` 的 `run`/`spawn`/`poll`/`read`/`write`/`wait`/`close_stdin`/`stdin_read`/`stdout_write` 调用，`Result<Output, Error>` 经共享 `Result` 助手构造，`Output`/`Error` 不透明字段按固定偏移读取，String `+`/比较降级为 `tess_str_concat`/`tess_str_cmp`，逐指令镜像参考端）与第十七切片（`std::dynlib` 的 `open`/`close`/`abi_version`/`info`/`has_symbol`/`last_error` 调用，`&`/`&var` 模块参数在降级时解引用为模块指针以匹配运行时单元格约定，逐指令镜像参考端并针对 `libc.so.6` 端到端运行）与第十八切片（`std::io` 的 `stdin`/`stdout`/`stderr`/`read_line`/`write`/`flush` 调用，`read_line` 空缓冲区映射错误、`write`/`flush` 非零状态映射失败，逐指令镜像参考端并带标准输入端到端运行）与第十九切片（泛型枚举的类型实参标注如 `Pair<Int, String>`、无标注构造推断如 `Holder::Has(5)` → `Holder<i64>`、函数参数/返回值标注与泛型枚举作为载荷类型；声明槽类型保持 `ptr<struct<T>>`，表达式类型使用单态化实参类型，嵌套泛型载荷如 `[T]` 失败闭合）与第二十切片（`impl` 方法与静态方法：方法收集为 `tess_m_<Type>_<method>` 符号、`self: &Self`/`&var Self` 接收者经 `ptr<ptr<struct>>` 槽降级、`self.field`/`self.method()` 与 `Type::new` 静态构造、跨模块 `a::S` 符号一致，逐指令镜像参考端并完成 MIR/SysV/Win64 汇编对拍与端到端运行）与第二十一切片（引用接收者方法分派：`&var [T]`/`&String`/`&Option`/`&Result` 在进入内建方法体前按参考端自动 `load` 一次；调用实参类型提示来自自由函数、静态方法与枚举构造的声明参数/载荷类型，使 `[]` 与 `none` 无需类型表即可定型；内建调用结果类型补齐 `format`/`panic` 等；另将 MIR 与汇编文本渲染改为分片收集后平衡两两合并，消除逐指令字符串拼接的 O(n²) 复制，自举端对自身源码 `--emit-mir --no-link` 由 282 条诊断收敛到零诊断、峰值内存约 1.2GB 且两遍逐字节一致）已交付；第二十二切片为 `std::string` 增加 `byte_at`，汇编解析改为字节游标，标签/符号查找改为哈希索引，符号排序改为归并排序，目标文件字符串按 UTF-8 字节发射，自举端已能为自身模块图产出与参考端逐字节一致的汇编与 ELF64 目标文件（汇编峰值约 1.6GB、目标文件约 2.8GB，8GB 机器上自举测试须单线程运行）；M23C 的 `std::vec`/`std::map` 模块限定调用已分别由 0.5.81/0.5.82 交付，`std::map` 方法语法与 `Map::new()` 静态形式由 0.5.83 交付；M23D 第一/第二/第三/第四切片（固定点、cdylib、插件桥接与 Windows x64 插件桥接）已交付（Linux 与 Windows x86-64 均已验收）；M24 移除 Rust 参考端 `runtime.c`/`as`+`cc` 回退、裁剪自举端 LLVM IR 死代码，第六切片收口文档与验收脚本（0.5.75），第七切片落地性能基准与回归门槛（0.5.76），第八切片移除自举 DAP 适配器残留的 `TESS_LLVM_PREFIX`/`LLVM_SYS_231_PREFIX` 探测（仅保留 `TESS_LLDB_DAP`/`PATH` 与 Windows 默认 LLVM 安装目录）、新增 `tessrc build --link-object` 合并 `tessrc res` 等额外目标文件，并为自举降级补齐类型别名标注与模块级常量（0.5.77），M24 仍进行中（[计划](design/plan/v0.5升级计划.md)）。 | 🚧 |

状态说明：✅ 已完成 · 🚧 进行中 · 📋 规划中。

### M5 — 性能与自举前端

- 动态数组使用**引用计数缓冲 + 写时复制（COW）**：值拷贝 O(1) 共享缓冲，`push`/`set`/`sort`/索引赋值前先调用 `ensure_unique`。数组局部变量在作用域退出时释放缓冲；`[String]` 缓冲引用计数归零时逐元素释放全部字符串载荷。
- `for ... in` 迭代共享缓冲快照，循环体内重赋值源变量不会使迭代失效。
- M19 后端采用栈槽式寄存器分配，暂不做内联、标量替换与逃逸分析；优化 pass 留待 v0.6。
- 新增 `String + String` 拼接与 `String::chars()`（UTF-8 标量数组），支撑用 Tess 编写字符级前端。
- **前端自举**：[`compiler-tess/`](compiler-tess/README.md) 用 Tess 重写词法 + 语法分析前端（E1xxx/E2xxx、JSONL 诊断），由 `tessrc` 构建；在全部语法 fixtures 上与参考实现保持**错误码 + 行列区间一致**，并能检查自身源码。

### M6 — 自举语义检查

- `compiler-tess/` 在词法 + 语法之上新增 AST 解析与核心语义检查：名称解析、合一式类型推断/检查、可变性与借用基础、`match` 穷尽性，产出 `E3xxx`–`E6xxx` 诊断。
- `check` 默认执行完整语义管线，`--syntax-only` 退回纯语法；诊断仍按**错误码 + 行列区间**与参考实现 `check_source_full` 对齐。
- 语义语料位于 [`compiler/tests/fixtures/semantics/`](compiler/tests/fixtures/semantics/)，由 `compiler/tests/m6.rs` 覆盖；自举前端以完整管线检查自身源码零诊断。

### M7 — 自举代码生成

- `compiler-tess/` 最初新增直接生成**文本 LLVM IR** 的后端；该路径已在 v0.5 M24 删除并替换为自研 MIR → x86-64 汇编 → 目标文件 → `tess-link` 管线。`tessrc run` 构建并运行，透传参数与退出码。
- 覆盖 `Int`/`Bool`/`String`、函数、控制流、`struct` + `impl`、`enum`/`match`、`Option`/`Result`/`?`、动态数组（COW 值语义）、泛型单态化，以及最小标准库（`std::cli`、`std::fs`、`std::process`、`std::path`）。
- 代码生成复用语义阶段记录的表达式类型表（按 span 查询），并按调用点实参类型做泛型单态化。
- 端到端语料位于 [`compiler/tests/fixtures/run/m7/`](compiler/tests/fixtures/run/m7/)，由 `compiler/tests/m7.rs` 在自研原生后端上覆盖（v0.5 M24 起不再需要 `clang`）。

### M8 — 自举工具链

- `compiler-tess/` 补齐参考实现 M3/M4 的工具链条目：`tessrc test`（TAP/JSON、子进程隔离）、`tessrc fmt`（token 级、`--check`）、`tessrc doc`（`///` → Markdown/HTML）、`tessrc dap`（代理 `lldb-dap` 并改写 `launch`）。
- `check`/`test`/`fmt`/`doc` 支持目录递归；`build`/`run` 新增 `--debug`（DWARF 行表）与 `--json-errors`（含位置与帧栈的 JSON Lines panic）。
- Tess runtime 新增 `is_dir`、字节串切片/查找与进程管道原语（`tess_proc_*`、`tess_stdio_poll`），并同步注册到参考实现以支持自举源码构建（当时实现在 `runtime.c`；v0.5 M24 已删除该 C runtime）。
- 端到端验收位于 `compiler/tests/m8.rs`；原生后端或 `lldb-dap` 不可用时对应用例跳过。

## 自举编译器

[`compiler-tess/`](compiler-tess/README.md) 是一个用 Tess 编写、面向 Tess 的编译器：

- 源码是普通 `.tess` 模块，通过 `import "..." as ...;` 关联（根为 `compiler-tess/src/90_main.tess`），经 Rust 参考编译器构建为原生 `tessrc` 可执行文件；不再文本拼接。
- [`verify.sh`](compiler-tess/verify.sh) 构建自举编译器并运行 M5–M17 一致性与自举测试、v0.4 双端对照与 C ABI 产物校验。
- 一致性契约按**错误码与行列区间**与参考实现比较；诊断消息文本允许差异。
- 自举编译器链接预构建的 Tess runtime 归档（`libtessrt.a`/`tessrt.lib`），因此产出的 `tessrc` 可执行文件可独立运行；`compiler/src/runtime.c` 与内嵌 runtime 路径已在 v0.5 M24 删除。
- v0.4 文件引入与可配置标准库根在双端落地；自举编译器以完整管线检查自身模块图（零诊断）。

## 诊断

Tess 使用稳定分段的错误码：

| 分段 | 含义 |
| --- | --- |
| `E1xxx` | 词法错误 |
| `E2xxx` | 语法错误 |
| `E3xxx` | 名称解析 |
| `E4xxx` | 类型推导与类型检查 |
| `E5xxx` | 可变性与借用 |
| `E6xxx` | `match` 穷尽性 |
| `E9xxx` | FFI / 动态库契约（`E9001`–`E9008`） |
| `R1xxx` | 运行期 panic（溢出、除零、越界、收窄转换） |
| `R11xx` | 动态库运行期（`R1101`–`R1105`） |

每条诊断都携带 1-based 行列区间，按确定性规则排序并去重，提供两种格式：

- **人类可读**输出，用于终端与编辑器。
- **JSON Lines**（`code`、`severity`、`message`、`span`、`notes`、`fixes`），供 AI 代理与工具链消费，遵循[语言规范](design/grammar/Tess基础语法规范.md) §7.3。

## 文档

- [语言规范](design/grammar/Tess基础语法规范.md) —— 语法、类型系统、内存模型、诊断与标准库。
- [参考编译器](compiler/README.md) —— 构建说明、CLI 参考、支持范围与测试。
- [自举编译器](compiler-tess/README.md) —— 自举细节、一致性验收与限制。
- [v0.2 升级计划](design/plan/v0.2升级计划.md) —— 已完成的运行时正确性、行为对齐与体验改进。
- [v0.3 升级计划](design/plan/v0.3升级计划.md) —— 稳定 C ABI 导出、生成头文件/ABI 契约，以及 dynamic/static 双模式的 L2 插件（M10–M12B 已在 `tessrc` 与 `compiler-tess` 双端落地）。
- [v0.4 升级计划](design/plan/v0.4升级计划.md) —— 显式相对路径文件引入、`pub` 可见性、静态多文件模块图与可配置标准库根（`tessrc` 与 `compiler-tess` 均已实现）。
- [v0.5 升级计划](design/plan/v0.5升级计划.md) —— 自研 MIR、x86-64 后端、COFF/ELF 目标文件、`tess-link` 与 Tess runtime；M18（`--emit-mir`）、M19（x86-64 汇编）、M20（`--emit-obj`/`tess-objdump`）、M21A–M21I（`build-runtime`、mmap 分配器、字符串/数组、标量/浮点格式化、panic/io/path、fs/cli、process、ffi、FFI 守卫、plugin 与 `--rebuild-runtime`）与 M22A–M22O（`tess-link`/`tessrc link`，Linux ELF 静态链接、libc 动态导入、恢复的 `tessrc test`、默认自研链接路径、自研 DWARF/`.eh_frame` 调试构建、`--shared` Linux `ET_DYN` 共享库、Linux cdylib 代码生成、自研插件桥接、静态 ELF ABI 校验、Windows x64 PE32+ 可执行文件/DLL、`tess-res` 资源编译、Windows 运行垫片、PE 导出表静态校验与 Windows x64 文件系统运行时及 `std::fs` 降级）已落地；M23A–M23C 自举切片（MIR 镜像、System V/Win64 汇编、ELF64/COFF 目标文件、`test` 模式、unsafe 内建与 `build-runtime`）已交付至 M23C 第十一切片（数组语料子集：数组字面量与重复、下标读取、`.len()`/`.is_empty()` 与 `for-in` 迭代；结构体语料子集：结构体字面量与默认字段、字段读取、字段赋值；枚举与 `match` 语料子集；内置 Option/Result 构造、匹配与 `?` 传播；全部数组方法 `push`/`set`/`pop`/`sort`/`contains`/`slice`；数组下标赋值 `xs[i] = v`、复合下标赋值 `xs[i] += v`/`-=`/`*=`/`/=`/`%=` 与内置 `Option`/`Result` 方法 `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`），泛型枚举、std 调用等全量语料降低与 M24 进行中（第一至第七切片已交付：移除自举端旧 LLVM-IR/clang 路径与 Rust 端 `runtime.c`/`as`+`cc`、COW 数组值语义与 Windows `std::cli::env`、panic 源位置/帧栈、`80_codegen` LLVM IR 死代码裁剪、文档与验收脚本收口、性能基准与回归门槛）；M23D 第一/第二/第三切片（固定点、cdylib 与插件桥接）已交付。
- [Hello-world 示例](demo/hello/hello.tess) —— 最小的可执行程序。
- [C ABI 跨语言示例](demo/clib/README.md) —— Tess 导出的 `add` cdylib 由 Rust、Python、C# 运行时加载调用。

## 已知限制

- **系统库与第三方库调用（v0.6.1/v0.6.2）。** 顶层 `extern ["库名"] fn name(params) -> Ret;` 声明外部函数（`extern` 为上下文标识符，不新增关键字），仅在 `unsafe` 块内可调用，否则报 `E4008`。`extern` 与 `fn` 之间可选的字符串字面量把符号绑定到第三方 `.dll`（Windows）或 `.so`（Linux），如 `extern "user32.dll" fn GetDoubleClickTime() -> Int;`；库名为空、为 `.`/`..` 或含路径分隔符、`:`、空白时非法，报 `E9009`。省略库名时保持 v0.6.1 默认映射（Linux `libc.so.6`、Windows `kernel32.dll`）。参数与返回仅支持 `Int` / `Float64`（返回可为 `Unit`），不支持 `String`、指针、结构体、变参或回调，非法签名报 `E9002`。调用降级为对裸 C 符号名的直接调用，链接器仅放行程序显式声明的符号并按声明的库导入（Linux 生成多个 `DT_NEEDED` 条目，Windows 每个 DLL 一个 PE 导入描述符）。Linux 产物不写 RPATH 与绝对路径，第三方 `.so` 需由系统加载器按默认搜索路径或 `LD_LIBRARY_PATH` 找到；Windows `.dll` 遵循系统加载器默认搜索顺序（可执行文件目录、PATH 等）。不宣称支持其他平台。
- **v0.5 后端覆盖范围。** 默认 `build`/`run`/`test` 现走 MIR + 自研 x86-64 汇编 + 自研汇编器 + `tessrc link`：Linux x86-64 链接 `libtessrt.a`（M22D，无需 `as`/`cc`），Windows x86-64 链接 `tessrt.lib` 并运行 PE32+ 程序（M22M）；`--emit-obj` 由自研编码器产出 ELF64/COFF 目标文件。M21A 新增仅限 `unsafe` 块使用的内存内建、确定性归档写入器与 `tessrc build-runtime`（首个 Tess 分配器）；M21B 新增 mmap 按需增长分配器（块切分/合并、大块独立映射）与 `runtime/core/string.tess`、`runtime/core/format.tess`（i64/bool/char），并按模块编入归档；M21C 新增 `runtime/core/array.tess`（COW 缓冲核心、切片、contains、排序与 MIR 数组辅助）与 `tess_f64_to_str`/`tess_f32_to_str` 浮点格式化；M21D 新增 `runtime/core/panic.tess`（人类可读/JSON panic 报告、帧栈、退出码 1）、`runtime/core/io.tess`（raw read/write）与 `runtime/core/path.tess`（join/basename/dirname/extension）；M21E 新增 `runtime/core/fs.tess`（raw 系统调用的文件操作与 `getdents64` 目录列举）与 `runtime/core/cli.tess`（argv/envp/exit/test index），`_start` 现把 argc/argv 传给 `main`；M21F 新增 `runtime/core/process.tess`（`tess_process_run` shell 捕获与基于 raw `pipe`/`fork`/`dup2`/`execve`/`wait4`/`poll` 的 `tess_proc_*`）与 `build`/`run`/`test --rebuild-runtime` 预编译归档重建；M21G 新增 `runtime/core/ffi.tess`（错误记录、借用切片收编、Result 构造与最小 JSON 扫描），16 字节视图由 Linux 垫片实现；M21H 新增 FFI 边界守卫（`tess_ffi_jmp_buffer`/`tess_ffi_guard_arm`/`tess_ffi_guard_disarm` 与 `ffi_guard.o` 中按需拉取的 longjmp thunk），并把 `panic.tess` 接线为记录错误后 longjmp 回 C 包装，纯程序仍无 libc 依赖；M21I 新增 plugin 运行时（`runtime/core/plugin.tess` 的句柄缓存、SHA-256 校验与 1101/1102/1103/1105 错误，`plugin_os.s` 的 `dlopen`/`dlsym`/`dlerror`、dlsym thunk、K 表与 16 字节视图；`plugin_os.o` 仅被 plugin 使用者拉取，纯程序仍无 libc）；M22A 新增自研 ELF64 静态链接器（`tess-link`、`tessrc link`、`--entry`、`--print-map`），可把 `--emit-obj` 产物与 `libtessrt.a` 在不经 `cc`/`ld` 的情况下链接为可运行 Linux 可执行文件。M22D 起默认链接不再经 `as`/`cc`/`runtime.c`（`tessrc dap` 自 M22E 起同走自研路径，显式 `--link-arg` 被自研链接器以 `E4020` 拒绝，资源等额外目标文件改用 `--link-object`）；M22B 已为 `tessrc link` 增加 libc 动态导入（白名单 `dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp`，仅调用点引用、急切绑定），plugin 程序与 `plugin_os.o` 加载器可不经 `cc`/`ld` 链接运行，纯程序仍保持静态且无 libc；M22C 恢复 `tessrc test`（根模块 test 块降级为 `tess_test_<index>`，测试分发包装经 `tess_test_index` 选择 `argv[1]`，缺失/未知序号退出 2）；M22D 将自研汇编器 + `tessrc link` + `libtessrt.a` 设为 Linux x86-64 默认 `build`/`run`/`test` 路径，补齐 `print`/`eprint`/`eprintln` 与 `String::split`/`chars`，并在 runtime 源码变化时自动重建归档。M22E 新增自研 DWARF 4 调试信息（`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` 与最小 `.eh_frame`），由 `tessrc link` 合并并重定位到最终地址；`build --debug` 与 `tessrc dap` 走自研路径，不再需要 `as` 或 C 编译器，行表按 MIR `source_loc` 语句映射；M22V 起 `--debug` 构建还会为参数与源码级局部变量生成 `DW_TAG_formal_parameter`/`DW_TAG_variable` DIE 与 `DW_OP_fbreg` 帧位置（ELF 与 PE 共用），内部降级临时槽不进入调试信息；M22W 起嵌套词法作用域局部使用 `.debug_loc` 位置列表，`.debug_ranges`/PDB 仍未实现。M22T 起同一 DWARF 4 调试节可由自研 PE 链接器合并进 Windows PE 映像（`/offset` 长节名 + 文件尾 COFF 字符串表，不生成 PDB，回溯仍用 `.pdata`/`.xdata`），Windows x86-64 的 `--debug` 构建与 `--emit-obj --debug` 可用。M22J 起 PE/COFF 链接已交付、M22K 起 Windows DLL 输出结构已验证、M22L 起 `tess-res` 可把 `resources/tess.rc` 编译为 COFF `.rsrc` 并由 PE 链接器合并；M22M/M22O/M22P 起 Windows 运行时垫片（含文件系统与进程支持）已交付，完整 Tess 程序、`tessrc test`、`std::fs` 与 `std::process` 可在 Windows x86-64 运行；Windows 宿主 DLL 加载验证由 M22Q/M22R 交付，Rust `tessrc` release 构建的资源接线（图标/`VERSIONINFO` 嵌入；自举 `build.ps1` 已用 `tessrc res` 接线）尚未实现。WinDbg 原生 PDB 调试与非连续 `.debug_ranges` 区间尚未实现；未支持特性以显式错误报出（例如捕获外层变量的 lambda 以 `E4008` 拒绝），泛型函数、非捕获 lambda、跨模块常量、`std::io` 与自研资源编译器均已实现；`?` 传播、`Result<Unit, Error>` main 与插件桥接构建已由 M22H 交付；M22I 起 `abi verify --library` 在 Linux ELF 上静态读取导出表与内嵌清单，不再调用 C 编译器。M23A 已交付自举端 MIR 数据模型、确定性打印与结构校验器（`compiler-tess/src/100_mir.tess`），以及标量/控制流核心的 AST→MIR 降级与 `build --emit-mir`/`--no-link`（`110_lower.tess`）；hello 与函数/循环/if/call 两例的 `.mir` 与 Rust 端逐字节一致。M23B 第一切片（`120_target.tess`/`130_asm.tess`、`--emit-asm`）、第二切片（`140_encode.tess`/`150_obj.tess`、`--emit-obj`、ELF64 目标文件逐字节对拍，另新增 `std::fs::write_bytes`）、第三切片（Win64 ABI 与汇编发射）、第四切片（Win64 COFF 目标文件、`.pdata`/`.xdata` 展开表逐字节对拍）与 M23C 第一切片（补齐 `std::cli`/`std::path`/`std::string` 字节函数/`std::dynlib` 的运行时映射与 `runtime/core/dynlib.tess`，使 `tessrc` 可全量构建 `compiler-tess` 且自检零诊断；自举端 `build`/`run` 接入自研目标文件 + `tess-link` + runtime 归档）已交付；M23C 第二切片（自举端 `test` 模式：`test` 块降级为 `tess_test_<index>`、`assert` 内建、`argv[1]` 分派包装与 Rust M22C 逐字节一致，TAP 输出与退出码同 `tessrc test`）已交付；M23C 第三至第十二切片（unsafe 内建与 `build-runtime`、`format`/range `for`/字符字面量、数组语料、结构体语料、非泛型用户枚举与 `match` 语料、内置 Option/Result 构造/匹配与 `?` 传播、全部数组方法 `push`/`set`/`pop`/`sort`/`contains`/`slice`、数组下标赋值 `xs[i] = v`、复合下标赋值 `xs[i] += v`/`-=`/`*=`/`/=`/`%=`、内置 Option/Result 方法 `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`）已交付，整元素下标赋值降级为 `ArraySet`、复合下标赋值降级为 `ArrayGet → Binary → ArraySet`，内置 Option/Result 方法逐指令镜像参考端；M23C 第二十三切片（0.5.63）已交付双端安全数组索引 `arr.get(i) -> Option<T>`（越界与负下标返回 `none`）、自举端 Int64 最小值字面量解析与 runtime `tess_str_parse_int` 溢出修正，关闭 `m3/array_value_semantics`、`m3/arrays_for`、`m7/arrays_for`、`ok/cast` 四个语料缺口；M23C 第二十四切片（0.5.64）已交付双端嵌套 `match` 载荷模式（`Wrap(Yes(n))`、`Wrap(No)` 等变体嵌套，嵌套绑定在链式块内落栈），关闭 `m3/enum_match` 与 `m7/enum_match`；M23C 第二十五切片（0.5.65）已交付双端 `Float32` 字面量（`1.5f32` 后缀、`Float32` 标注提示与 f64→f32 最近偶数舍入）与 `Int ↔ Char` 显式转换，关闭 `m7/float_char`，基线提升为 43 个中 40 个可构建、3 个已知缺口；M23C 第二十六切片（0.5.66）已交付双端非捕获 lambda（提升为 `tess_lambda_<n>` 顶层函数、`GlobalAddr` 取函数地址、`CallIndirect` 间接调用，捕获变量 `E4008` 失败闭合），关闭 `m7/lambda_unsafe`，基线提升为 43 个中 41 个可构建、2 个已知缺口；M23C 第二十七切片（0.5.67）已交付最小推断式泛型函数单态化与 trait 静态分派（调用点按实参类型推断类型实参，生成 `tess_fn_<name>__<sanitized args>` 特化并按程序级去重、深度优先前序追加；函数体类型经替换表降级，trait 方法按具体 `impl` 静态解析），关闭 `m3/generic_trait` 与 `m7/generic_trait`，基线提升为 43 个中 43 个可构建、0 个已知缺口；无法推断的泛型形态仍 `E4008` 失败闭合；泛型 `impl` 方法、泛型结构体与 `impl<T> Type<T>`、trait 默认方法与泛型 trait impl 已分别由 0.5.87–0.5.90 交付；M23C 的 `std::vec`/`std::map` 模块限定调用已分别由 0.5.81/0.5.82 交付，`std::map` 方法语法与 `Map::new()` 静态形式由 0.5.83 交付，Map 对象与直接嵌套聚合体回收由 0.5.91/0.5.92 交付，两层及以上聚合体 Map 回收与 `slice` 返回 `[Map]` 所有权由 0.5.93 交付，`[聚合体]` 数组元素的 Map 回收由 0.5.94 交付；结构体与用户枚举对象本体自 0.5.95 起在作用域退出/重赋值时释放（Option/Result 对象本体自 0.5.96 起回收；局部数组 16 字节外壳自 0.5.97 起回收，按值数组参数外壳自 0.5.98 起在函数出口释放，`for (x in [..])` 迭代临时外壳自 0.5.99 起在循环结束/`break`/`continue`/`return` 早退时释放，自引用类型环与 `std::json` 节点仍不回收）；M23D 第一切片（0.5.62）已交付 stage1→stage2→stage3 逐字节固定点、`--version`/`--diag-digest` 一致与 run 语料基线（0.5.67 起为 43 个中 43 个可构建、0 个已知缺口），由 `compiler/tests/m23d.rs` 与 `compiler-tess/verify_stage2.sh` 固化。M23D 第二切片（0.5.68）交付自举 cdylib（`88_cdylib.tess`），第三切片（0.5.69）交付插件桥接 MIR 镜像（`89_bridge.tess`）：`build --manifest` 以空 `PATH` 构建 dynamic/static 插件宿主，双端 `.mir`/`.s`/`.so` 逐字节一致，运行 `math` 夹具（含 panic 1104 往返），`--debug` 以 `E4020` 失败闭合；Windows 宿主插件桥接已由 M23D 第四切片交付并验收。 M24 已删除 Rust 参考端 `runtime.c`/`as`+`cc` 回退并恢复原生测试门控（0.5.71）；`find_clang`/`find_cc` 与 C 探针编译均已移除。M24 第三切片（0.5.72）双端补齐 COW 数组值语义（`let`/赋值/按值参数克隆壳，下标赋值/`set`/`push`/`sort` 写前 `tess_array_ensure_unique`），Windows 垫片 `tess_rt_envp` 经 `GetEnvironmentStringsW` 构造 UTF-8 envp，`std::cli::env` 在 Windows 可用；M24 第四切片（0.5.73）双端无条件发射 `source_loc`，panic 点内联写入平台垫片导出的 panic 状态并在函数入口/返回内联维护帧栈，`m4` 的 panic 位置/帧栈与 JSON 用例通过，双端 `.mir`/`.s`/`.obj` 逐字节一致。
- **交叉编译（v0.6.4）。** `--target` 支持 `x86_64-unknown-linux-gnu` 与 `x86_64-pc-windows-msvc` 两个 x86-64 目标互相交叉：`build`（含 `--emit-mir`/`--emit-asm`/`--emit-obj` 与 `.mir` 输入）、`build-runtime` 与 `link` 按目标产出 ELF64 或 COFF/PE32+；`run`/`test`、`build --lib` 与插件桥接仍仅接受宿主目标（非宿主目标 `E4020` 退出 2），未知目标（包括 macOS、aarch64）同样报 `E4020`。自举 `tessc` 已全量镜像同一能力。跨目标产物已完成结构、确定性与双端逐字节一致验证，未在目标系统实机运行。
- **MIR 二进制容器（v0.6.5）。** `build --emit-mb` 输出 `<输出stem>.mb`：`.mir` 文本的压缩二进制容器（`TMB1` 魔数、版本、原长、FNV-1a 32 位校验、负载长度与确定性 LZSS 负载）；解码逐字节还原 `.mir` 文本（完全 1:1 对映），`build <file.mb>` 复用 `.mir` 输入链路（支持 `--emit-asm`/`--emit-obj`/`--no-link`/`--target`），唯一目的是减少文件占用。`.mir`/`.mb` 输入均拒绝 `--emit-mir`/`--emit-mb`/`--debug`/清单/插件（`E4020`）；损坏容器退出码 2 且不落半成品产物。自举 `tessc` 已全量镜像编码器、解码器与构建链路，双端逐字节一致。
- **Win64 栈探测（v0.5 M23D 第七切片）。** 帧超过 4 KiB 的函数在序言内联 `__chkstk` 式逐页探测（仅用 `%r11` 逐页触页，`%rsp` 仍单次调整），PE32+ 可执行文件恢复 Windows 默认 4 KiB 栈提交，8 MiB 预留仍覆盖深递归；SysV 汇编字节不变。
- **借用检查为保守实现。** 目前覆盖赋值目标可变性、`&var` 合法性、同一调用内的借用冲突、引用仅限函数参数（把借用存入局部变量会被拒绝），以及存储借用在作用域内的跨语句活跃性；不做控制流敏感分析。
- **多文件模块已由双端支持。** 两个编译器都加载静态模块图：相对路径引入（`import "util.tess" as util;`）、`pub` 可见性（`E3002`）、环/别名诊断（`E3007`/`E3008`）、按模块键限定的类型与符号，以及 `E3010`/`E3011`。`--stdlib-dir <dir>`（可重复、必须绝对路径）或 `TESS_STDLIB`（`;` 分隔）把 `import std::<name>;` 解析为 `<根>/<name>.tess`；`tessrc stdlib [std::<name>]` 可查看解析结果。`compiler-tess` 镜像同一套规则，并以 `import` 关联自身源码（[计划](design/plan/v0.4升级计划.md)）。
- **部分语言特性支持有限。** `unsafe` 块与非捕获 lambda 已支持；捕获外层变量的 lambda 仍以 `E4008` 拒绝。`std::map` 模块限定调用（`map::new`/`insert`/`get`/`remove`/`len`/`keys`）、`m.insert(...)`/`m.get(...)`/`m.remove(...)`/`m.len()`/`m.keys()` 方法语法与 `Map::new()` 已实现，键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`，其余组合以 `E4008` 失败闭合，Map 内键/值字符串已随插入、替换与删除 retain/release。`std::json` 提供不透明 `Json` 值，仅含 `json::parse(text)`（校验整份文档并返回 `Result<Json, Error>`）与 `json::stringify(value)`（紧凑重编码：数字保留源 token、对象成员保持源顺序、重复键保留、字符串最小转义）；`Json` 不可构造/不可读字段，节点不回收。Map 对象已按引用计数回收：直接局部 Map 在复制时 retain，在作用域退出、重新赋值、函数返回、`break`/`continue` 与丢弃 owned 临时值时 release；直接存放在结构体字段、`[Map]` 数组元素、用户枚举/`Option`/`Result` 载荷中的 Map 由承载它的局部绑定在作用域退出、重赋值、`break`/`continue`/`return` 时释放（结构体字段按绑定快照、枚举载荷按 tag、`[Map]` 缓冲按引用计数）。经两层及以上聚合（如结构体字段为另一结构体、`option(option(map))`、结构体内 `[Map]` 或嵌套 `Result`）到达的 Map 自 0.5.93 起同样由承载绑定按叶子快照/tag 释放，`slice()` 返回的 `[Map]` 缓冲转移所有权；结构体与用户枚举对象本体自 0.5.95 起、内置 `Option`/`Result` 对象本体自 0.5.96 起，在绑定为构造表达式产生且未逃逸时于作用域退出/重赋值/`break`/`continue` 释放；对控制流体外声明绑定的分支内重赋值保持泄漏安全，局部数组 16 字节外壳自 0.5.97 起随作用域退出/重赋值/`break`/`continue` 释放；按值数组参数外壳自 0.5.98 起在函数落空、`return` 与 `?` 早退时释放（`[String]` 参数只回收外壳）；`for (x in [..])` 迭代临时外壳自 0.5.99 起在循环结束、`break`/`continue` 与 `return` 早退时释放（`[String]` 只回收外壳）；调用实参中的直接数组字面量外壳自 0.5.100 起在调用返回后由调用方释放（`[String]` 只回收外壳）；嵌套数组元素外壳自 0.5.101 起由外层数组缓冲在最后持有者释放时回收——外层缓冲按元素种类 3/4 拥有内层 16 字节外壳，构造时仅直接字面量转移外壳、其余克隆，COW 复制、扩容与 `slice()` 逐元素克隆内层外壳，内层 `[String]` 数组只回收外壳、其缓冲与字符串仍按进程生命周期保留；自引用类型环与 `std::json` 节点仍不释放。JSON 访问器尚未实现。方法级泛型参数的 `impl` 方法（如 `fn echo<T>(self: &Self, item: T) -> T`）已由双端支持并按需单态化。泛型结构体（`struct Box<T>`）与 impl 级泛型（`impl<T> Box<T>`）同样已支持：字段读取/赋值、结构体字面量、默认字段与嵌套字段类型（`[T]`、`Option<T>`）在双端降级，impl 级类型参数由接收者/实参类型绑定并按具体自类型单态化。trait 声明可带默认方法（`fn f(...) { ... }`）：impl 可省略，双端按具体 impl 类型实例化默认方法体（替换 `Self` 与 trait 类型实参），impl 显式提供的方法覆盖默认方法；默认方法体内的局部标注可用 `Self` 与 trait 类型参数，并按 impl 实参替换。泛型 trait impl 已由双端支持（`impl<T> Trait for Type<T>` 与 `impl<T, A> Trait<A> for Type<T>`）：出现在自类型中的 impl 参数由接收者绑定，其余参数由调用实参/返回类型推断，默认方法按具体 impl 单态化；无法推断的调用以 `E4003`（检查期）或 `E4008`（降级期）失败闭合。浮点数与字符字面量（含算术、比较、转换与格式化）已支持。
- **复合字段递归回收但保留边界。** 存放在 `struct`/`enum` 字段中的 String/数组（含嵌套 struct/enum 与 enum/Option/Result 载荷）会在复制时 retain、在作用域退出/重赋值/字段替换时 release；数组元素本身为 struct/enum 时的字段、容器内嵌套的数组外壳随外层缓冲回收，嵌套数组元素的临时外壳自 0.5.144 起直接转移进外层缓冲（`for (x in [..])` 迭代临时外壳自 0.5.99 起在循环出口释放；数组字面量中的嵌套数组元素外壳自 0.5.101 起由外层缓冲在最后持有者释放时回收，内层 `[String]` 只回收外壳；本地构造且未逃逸的结构体/枚举对象本体的直接数组字段/载荷外壳自 0.5.102 起在对象释放前回收，一层嵌套结构体字段/枚举载荷的直接数组外壳自 0.5.103 起随根对象释放，一层嵌套对象块本身自 0.5.104 起在未被读取/赋值/投影/匹配时随根对象释放，0.5.105 起任意深度的新构造嵌套对象树按后序递归回收（子层先于本层），0.5.106 起整值重赋值时释放旧绑定的未逃逸嵌套对象树并重新登记新构造值的嵌套槽（旧树逃逸与控制流体外重赋值保持泄漏安全），0.5.107 起结构体直接字段赋值释放被替换字段未逃逸的嵌套对象子树并重新登记新构造值的嵌套槽；0.5.108 起嵌套路径字段赋值 `r.mid.leaf = <新构造表达式>` 解析字段链、释放被替换嵌套子树、移除并重映射旧槽、登记被替换字段自身槽与新构造子槽，并修复直接字段替换缺少被替换字段自身槽的登记（旧树逃逸、借用右值、借用中间父对象、调用结果与控制流体外绑定保持泄漏安全），0.5.109 起对象值字段读取、`&` 字段取址、未替换字段赋值与 `return` 投影仅从所有权槽表移除被别名化的目标槽子树，兄弟子树与根仍释放（字段读取接收者降级期间暂缓逃逸标记），整树逃逸/下标 place 保持原泄漏安全边界，0.5.110 起枚举 `match` 仅移除各分支模式实际绑定的载荷槽及其子树（含嵌套模式链），未绑定兄弟载荷与普通字段槽仍照常释放（非 place/非枚举/无法解析模式回退整树逃逸），0.5.111 起根绑定取址 `&r`/`&var r` 将整棵嵌套对象树标记为泄漏安全、根对象本体仍释放（字段路径取址保持按槽精确），0.5.112 起 `Option`/`Result` 载荷提取（`?`/`unwrap`/`unwrap_err`）仅从归属绑定槽表移除被提取载荷槽及其子树（字段路径接收者降级期间暂缓逃逸标记），枚举根块、外层结构体根与兄弟槽照常释放，无法解析的 place 或非 Option/Result 编码回退保守逃逸，0.5.113 起函数/方法/枚举构造调用实参与对象返回值方法接收者中的嵌套对象字段投影仅从归属绑定槽表移除被传递/别名化字段槽及其子树（根对象、父对象与兄弟槽照常释放），0.5.114 起数组字面量、重复数组、结构体字面量字段/默认值、数组元素赋值与 `push`/`set`、结构体字段赋值右值中的嵌套对象字段投影仅从归属绑定槽表移除被写入字段槽及其子树（根对象、父对象与兄弟槽照常释放），标量字段投影无需逃逸（根路径、携带 Map 的字段类型与无法解析类型保持整根逃逸回退），0.5.115 起未替换嵌套字段写入（右值为字段投影/绑定/调用结果等非新构造表达式）在目标字段为不携带 Map 的对象值时仅从归属绑定槽表移除目标字段槽及其子树（被覆盖的旧子树泄漏安全），赋值目标根对象、父对象与兄弟槽照常释放（携带 Map 的目标字段与非对象目标保持整根逃逸回退，新构造表达式替换仍释放旧子树并重新登记槽），0.5.116 起 `String` 句柄与函数指针等复制型非标量字段投影在调用实参、方法实参与容器/聚合写入中同样无需逃逸（根对象、父对象与兄弟槽照常释放）；0.5.117 起携带 `Map` 的字段投影（直接 `Map`/`[Map]`、携带 Map 的嵌套对象与 `Option`/`Result`/用户枚举字段，含嵌套字段路径）仅按字段路径前缀把匹配的 Map 快照槽（及对象值对应的嵌套槽子树）标记泄漏安全，根对象、兄弟槽与非匹配快照照常释放（数组字段投影、根路径与无法解析类型保持整根逃逸回退）；0.5.118 起泛型调用（泛型自由函数、泛型关联方法与 impl 级泛型关联调用）实参与普通调用及自举端一样执行逃逸标记，泛型被调用方返回或转存的实参别名不再被提前释放，精确字段投影下根对象块与兄弟槽仍照常释放。0.5.119 起经字段/下标投影读取的数组值在 `return` 时按值克隆 16 字节外壳（`tess_array_clone`），避免本地结构体/枚举释放直接数组字段/载荷后返回数组悬垂，根对象、嵌套对象与兄弟数组外壳仍照常释放（直接局部/参数数组返回继续转移外壳，携带 `Map` 的数组投影保持既有克隆路径）。0.5.120 起经 `Option`/`Result` 的 `unwrap`/`unwrap_err` 提取的数组值（含括号包裹）在 `return` 时同样先按值克隆 16 字节外壳（`tess_array_clone`），本地枚举对象块与直接数组载荷外壳照常释放（直接局部/参数数组返回继续转移外壳，携带 `Map` 的值保持既有克隆路径）。0.5.121 起直接函数/方法调用返回的数组由调用方拥有新的 16 字节外壳与缓冲引用：绑定与重赋值直接接管外壳（不再冗余 `tess_array_clone`），在作用域退出、重赋值、`break`/`continue`、`return` 转移、`for` 迭代结束与调用实参返回后释放（除 `[String]` 只回收外壳外先归还缓冲引用再 `tess_free`）；0.5.122 起 lambda 数组值参数与普通函数一致按值克隆，本地函数指针间接调用（`CallIndirect`）返回的数组同样由调用方拥有 16 字节外壳并在绑定、`for` 迭代与调用实参临时路径释放；0.5.123 起非 `Option`/`Result` 接收者的零参 `unwrap`/`unwrap_err` 方法调用按普通用户方法返回调用方自有新外壳，临时构造的 `some`/`ok`/`err` 接收者及 `?` 临时操作数提取数组载荷时由绑定直接接管载荷外壳，本地绑定/字段投影/调用结果接收者的 `Option`/`Result` 载荷提取保持保守克隆路径（源载荷外壳仍由接收者释放）；0.5.124 起上述载荷提取以及非临时操作数的 `?` 在绑定/重赋值时产生的克隆 16 字节外壳于作用域退出与重赋值时回收；0.5.125 起表达式语句丢弃的自有数组临时值（直接/重复/括号数组字面量、`Call` 与方法结果、临时构造 `Option`/`Result` 载荷提取与临时 `?`）在语句结束时立即回收 16 字节外壳与缓冲引用（`[String]` 只回收外壳，`[Map]`/聚合数组沿用既有 buffer/walk 顺序，嵌套数组随外层缓冲回收内层外壳），本地绑定/字段/下标读取与非临时 `Option`/`Result` 载荷提取语句保持借用不释放。0.5.126 起表达式语句丢弃的新构造结构体/枚举对象临时值（结构体字面量、`none`/单元变体、`some`/`ok`/`err` 与 `Type::Variant(...)` 构造）立即释放携带的 `Map` 快照、新构造嵌套对象树与直接数组外壳并 `tess_free` 对象块本身，普通函数/方法返回对象、字段/下标投影与外层临时 `?` 枚举块保持泄漏安全。0.5.127 起表达式语句丢弃的临时 `Option`/`Result` 构造经 `unwrap`/`unwrap_err` 或 `?` 提取的对象载荷立即释放其携带的 `Map` 快照、新构造嵌套对象树与直接数组外壳并 `tess_free` 载荷对象块本身，外层临时枚举块、非临时接收者与普通函数/方法返回对象保持泄漏安全。0.5.128 起表达式语句丢弃的临时 `Option`/`Result` 构造载荷提取在载荷清理后同时 `tess_free` 外层临时枚举块（`?` 错误路径返回转移不释放）；非临时接收者、字段/下标投影与普通函数/方法返回对象保持泄漏安全。0.5.129 起表达式语句丢弃的临时 `Option`/`Result` 构造经 `unwrap`/`unwrap_err` 或 `?` 提取的 `Map` 载荷在释放外层临时枚举块前 release 构造器持有的 Map 引用（借用来源在构造时已 retain，仍可继续使用；非临时接收者、同名用户方法与字段/下标投影保持泄漏安全）。0.5.130 起，fresh 临时 `Option`/`Result` 构造经 `unwrap`/`unwrap_err` 或 `?` 提取的 `Map` 载荷在 `let` 绑定、重赋值、`return` 与聚合字段存储中直接接管构造器的单次引用（不再额外 `tess_map_retain`），由新所有者按单次引用释放；非 fresh 接收者、本地 `Option` 绑定、字段/下标投影、普通函数/方法返回与同名用户方法保持借用/保守 retain。自引用类型环与 `std::json` 节点仍保持进程生命周期）。0.5.131 起调用实参中的自有临时 `Map`（`Map::new()`、函数/方法返回 `Map`、fresh 临时 `Option`/`Result` 载荷提取等）在直接/间接/泛型/方法调用返回后由调用方 `tess_map_release` 释放，借用来源（路径/字段/下标/非 fresh 方法结果）不释放；被调用方按借用参数处理并在返回/存储时保留引用。0.5.132 起内置 `Map` 方法（`insert`/`get`/`remove`/`len`/`keys`）的 owned 临时接收者（返回 `Map` 的调用、fresh 临时 `Option`/`Result` 载荷提取等）在方法返回后由调用方 `tess_map_release` 释放，借用本地/路径/字段投影不释放，方法返回值不别名接收者 Map 本体。0.5.133 起，当上述 owned 临时接收者来自 fresh 临时 `Option`/`Result` 构造器载荷提取时，在 Map 载荷引用释放后一并 `tess_free` 外层临时枚举块；`?` 错误路径、借用本地与本地 `Option`/`Result` 接收者保持泄漏安全。0.5.134 起，用户定义实例方法返回的 `Map` 视为调用方拥有的新引用（返回路径转移本地绑定引用或对字段/投影 `tess_map_retain`），丢弃表达式语句、内置 `Map` 方法临时接收者、调用实参、局部绑定、重赋值与返回均按单次引用释放；借用本地/字段与非 fresh `Option`/`Result` 载荷提取保持泄漏安全。0.5.135 起，丢弃表达式语句之外的 fresh 临时 `Option`/`Result` 构造器载荷提取（`unwrap`/`unwrap_err` 或 `?`）在载荷字提取后一并 `tess_free` 外层临时枚举块；丢弃表达式语句与链式接收者保持既有捕获路径，`?` 错误路径仍随返回值转移。0.5.136 起，只读且返回标量的内置数组方法（`len`/`is_empty`/`contains`）在返回后释放调用方拥有的临时数组接收者的 16 字节外壳与缓冲引用（fresh 数组字面量/重复字面量、直接调用/方法返回的数组、fresh 临时 `Option`/`Result` 载荷提取；`[String]` 只回收外壳，聚合数组走 `emit_agg_array_release`，嵌套数组由缓冲元素种类回收内层外壳）；借用本地/路径/字段/下标投影与非 fresh 接收者保持由原绑定持有。0.5.137 起，可变与返回结果的内置数组方法（`push`/`set`/`pop`/`sort`/`slice`）在返回后同样释放调用方拥有的临时数组接收者（范围同 0.5.136）的 16 字节外壳与缓冲引用（`[String]` 只回收外壳，聚合数组走 `emit_agg_array_release`，嵌套数组由缓冲元素种类回收内层外壳；`pop` 载荷已从缓冲移出、`slice` 结果独立复制并 retain 元素、`push`/`set`/`sort` 返回 `Unit`，结果不别名接收者；`std::vec` 模块限定调用同口径）；0.5.138 起，内置数组 `get` 在元素为标量、`String` 或函数指针时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）的 16 字节外壳与缓冲引用（`Option` 载荷为值拷贝或字符串句柄，`[String]` 仍只回收外壳）；嵌套数组、`Map` 与携带 `Map` 的聚合元素因载荷可能别名缓冲释放的外层/内层外壳或映射而不纳入，借用本地/路径/字段/下标投影与非 fresh 接收者保持由原绑定持有。0.5.139 起，内置数组 `get` 对元素为不携带 `Map` 叶子的普通结构体/枚举对象值同样释放调用方拥有的临时数组接收者（缓冲 `elem_kind = 0` 只释放缓冲与 16 字节外壳、不遍历释放元素对象，载荷指针保持有效）；携带 `Map` 的聚合元素、嵌套数组与 `Map` 元素保持不释放。0.5.140 起，内置数组 `get` 对元素为 `Map<K, V>` 时同样释放调用方拥有的临时数组接收者（范围同 0.5.136），命中路径在创建 `Option` 载荷前先 `tess_map_retain` 提取的 Map，缓冲释放元素引用后载荷仍有效（多出的引用按泄漏安全保留）；嵌套数组与携带 `Map` 的聚合元素保持不释放。0.5.141 起，内置数组 `get` 在元素为携带 `Map` 叶子的结构体/枚举聚合值时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）；命中路径在释放接收者前先保留提取载荷携带的 `Map` 与数组引用，使缓冲释放元素叶子后载荷仍有效（多出的引用按泄漏安全保留）；嵌套数组保持不释放。0.5.142 起，内置数组 `get` 在元素为嵌套数组值时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）；命中路径在释放接收者前先克隆提取的内层外壳（`tess_array_clone` 共享内层缓冲），使接收者缓冲回收元素外壳后载荷仍保有自己的外壳与内层缓冲引用；`unwrap`/`unwrap_err` 提取 fresh 数组接收者内置 `get` 的数组载荷时由绑定直接接管该克隆外壳。0.5.143 起，内置数组 `get` 在元素为不透明 `Json` 句柄时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）：`Json` 节点与解码字符串按进程生命周期保留，`[Json]` 缓冲 `elem_kind = 0` 释放时只归还缓冲引用并回收 16 字节外壳、不遍历或释放元素句柄，提取的 `Json` 句柄值拷贝在接收者释放后保持有效；借用本地/路径/字段/下标投影与非 fresh 接收者保持不释放。0.5.144 起，嵌套数组字面量/`push`/`set`/结构体字段中拥有新外壳的元素（直接调用/方法结果与 fresh 临时 `Option`/`Result` 载荷提取）把该外壳直接转移进外层缓冲，不再克隆后泄漏原临时外壳与缓冲引用；借用元素读取仍克隆。0.5.145 起，直接 fresh `Map::new()`/`map::new()` 的 K/V 无关 `len()` 接收者将仍未约束的 K/V 默认推断为 `Int`（`Map<Int, Int>`），无需类型标注即可检查并在方法返回后释放临时 Map 接收者；绑定接收者与未标注绑定保持原有推断与 `E4003` 规则。0.5.146 起，同模块非泛型函数与具体 `impl` 方法若所有显式 `return` 均可保守证明为新构造对象、已证明新返回的转发调用或 `self` 方法调用（且函数体不含 `?`/unsafe 阻断），则其返回对象所有权转移给调用方：丢弃调用释放对象块并执行携带的 Map/数组清理，绑定在作用域退出释放，包装函数与嵌套槽沿用同一规则；可能返回别名或未能证明的调用保持泄漏安全。0.5.147 起，`?` 的操作数本身可保守证明为 fresh（`some`/`ok`/`err`/`none`、枚举构造器、已证明 fresh 的函数/方法/`self` 调用或括号形式）时不再阻断新鲜返回证明：错误路径返回该 fresh 枚举块给调用方，丢弃与绑定调用结果都会释放枚举根块；`?` 操作数为本地绑定、字段/下标投影或未证明调用时保持泄漏安全并继续阻断证明。0.5.148 起，fresh 临时 `Option`/`Result` 构造器经零参 `unwrap`/`unwrap_err` 或 `?` 提取对象本体载荷（载荷实参与提取结果类型一致且为对象值）在所有非丢弃上下文（`let` 绑定、重赋值、嵌套对象槽与返回）由调用方/绑定拥有：作用域退出或重赋值释放载荷对象块及其嵌套对象、数组外壳与 Map 快照；返回值为此类载荷提取且载荷实参为 fresh 对象的同模块函数/方法纳入新鲜返回证明（包装函数经不动点转发）；借用载荷、非 fresh 接收者与未证明调用保持泄漏安全。0.5.149 起，省略的 trait 默认方法按具体 `impl`（`Type::method` 键）纳入同一新鲜返回不动点证明：返回新构造对象或已证明 fresh 调用的默认方法将所有权转移给调用方，可能返回别名或未能证明的默认方法保持泄漏安全。0.5.150 起，泛型自由函数与方法级泛型方法纳入同一新鲜返回证明：返回新构造对象或已证明 fresh 调用的调用将所有权转移给调用方；impl 级泛型块、返回别名或未能证明的泛型调用保持泄漏安全。0.5.151 起，impl 级泛型块方法（`impl<T> Box<T>`）按基础类型名（`Box::method`）纳入同一新鲜返回证明：已证明的静态与实例方法将所有权转移给调用方；返回别名、未能证明的方法与具体 `impl` 覆盖（保持优先级）仍按泄漏安全边界处理。0.5.153 起，由已证明 fresh 表达式初始化的本地 `let` 绑定直接返回（`return b;`）以及接收者类型已知（参数、显式标注局部、结构体字面量或路径拷贝）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；重赋值/遮蔽的本地绑定、未证明方法与未知接收者类型仍按泄漏安全边界处理。0.5.154 起，接收者为字段投影（`self.field`、已知类型本地/参数的 `local.field`、链式字段及经 `let` 字段投影推导的本地接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知字段、泛型类型参数字段、未证明方法与返回别名仍按泄漏安全边界处理。0.5.155 起，接收者为下标投影（`xs[i]`、嵌套下标、字段数组、数组字面量/重复数组及经 `let x = xs[i];` 推导的本地接收者）以及声明返回类型已知的函数/方法调用结果（`make().method()`、`h.inner().method()`、`Type::make().method()`、`GWrap::make().method()` 及经 `let x = call();` 推导的本地接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知返回类型、泛型类型参数、未知字段/下标、未证明方法与返回别名仍按泄漏安全边界处理。0.5.156 起，接收者为载荷提取结果（fresh 临时 `Option`/`Result` 构造器载荷表达式上的零参 `unwrap`/`unwrap_err`、括号与链式字段/下标投影，或来自参数、标注/推导本地（含 `let o = some(payload);`）、字段与调用结果的已知类型 `Option`/`Result` 接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知载荷类型、泛型类型参数、非 `Option`/`Result` 接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.157 起，接收者为 `for` 循环变量（数组迭代由迭代表达式的已知接收者类型绑定元素类型）与 `match` 模式绑定（`Option`/`Result` 的 `some`/`ok`/`err` 载荷与声明非泛型枚举变体载荷）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知或冲突的绑定类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.158 起，接收者为 `Option` 语法糖类型标注（参数、标注局部、字段与嵌套语法糖的 `T?` 规范化为 `Option<T>`）载荷提取结果，以及声明非泛型枚举变体构造调用（`Wrap::Full(...)` 直接作为 `match` scrutinee 或经 `let` 推导本地）模式绑定的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未证明方法与返回别名仍按泄漏安全边界处理。0.5.159 起，接收者为 `?` 载荷提取结果（fresh `some`/`ok` 构造器、已证明 fresh 函数调用与嵌套 `?`，含经 `let` 推导本地）以及一元引用表达式（`&param`、`&local`、`&field`、`&self.field` 与链式字段借用）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非 fresh `?` 操作数、未证明方法与返回别名仍按泄漏安全边界处理。0.5.160 起，接收者为声明非泛型枚举单元变体路径（`Wrap::Empty`，直接、经 `let` 推导/标注本地或数组元素）以及经 `Self` 解析类型的接收者（`-> Self` 方法返回链、`Self` 类型参数、`Self` 标注本地，枚举 impl 的 `Self` 解析为枚举类型）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；泛型枚举、载荷变体路径、未知变体、未证明方法与返回别名仍按泄漏安全边界处理。0.5.161 起，接收者为经泛型实参替换解析类型的类型（泛型结构体字段投影与泛型方法 `-> T` 返回类型，以及泛型枚举 `match` 模式载荷绑定）以及经类型别名展开解析类型的接收者（参数、标注/推导本地、字段、数组元素、泛型实例与 `Result` 载荷）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知类型实参、未证明方法与返回别名仍按泄漏安全边界处理。0.5.162 起，接收者类型来自内置数组方法返回（`get`/`pop` 返回 `Option<T>`、`slice` 返回 `[T]`，含 `std::vec` 模块限定调用）、来自声明泛型枚举变体构造调用（`Opt::Full(x)` 推断为 `Opt<Inner>`，含直接 `match` scrutinee、`let` 推导本地与数组元素）以及来自按调用实参接收者类型推断的方法级泛型实参（`x.boxed(y)` / `Inner::make_box(y)` 返回 `Box<Inner>`）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知元素/实参类型、复合泛型载荷、未证明方法与返回别名仍按泄漏安全边界处理。0.5.163 起，接收者类型来自按实参接收者类型推断的泛型自由函数返回类型（`wrap(x)` 返回 `Box<Inner>`、`pair_of(a, b)` 返回 `Pair<Inner, Inner>`）、来自按字段初始化表达式接收者类型推断的泛型结构体字面量实例化（`Box { value: x }` 推断为 `Box<Inner>`，跳过具体类型字段）以及来自按实参接收者类型推断的 impl 级泛型块静态方法调用返回类型（`Box::wrap(x)` / `Pair::make(a, b)` 返回 `Box<Inner>` / `Pair<Inner, Inner>`，含 `-> Self` 返回）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；复合泛型参数、未知实参类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.164 起，接收者类型来自复合泛型参数位置（`Box<T>`、`Option<T>` 按实参接收者类型推断，如 `wrap_boxed(Box { value: x })` 返回 `Holder<Inner>`）的泛型自由函数与方法级泛型方法、来自复合泛型参数模式的 impl 级泛型块静态方法与泛型结构体字面量字段（`Box::wrap_holder(Box { value: x })` / `Wrapped { inner: Box { value: x } }`）以及来自 impl 级泛型块内声明的方法级泛型方法（`b.boxed(y)` 返回 `Box<Inner>`、`b.paired(y)` / `Box::make_pair(b, y)` 返回 `Holder<Inner, Inner>`）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知或不匹配实参类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.165 起，泛型枚举变体构造调用的复合泛型载荷模式（`Box<T>`、`Option<T>`、`[T]`，如 `Wrapped::Full(Box { value: x })` 推断为 `Wrapped<Inner>`、`WrapOpt::SomeOpt(some(x))` 推断为 `WrapOpt<Inner>`）与函数指针（函数指针参数、lambda 局部变量与返回函数指针的调用结果，以 `fn()->Ret` 拼写）调用返回类型可解析，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知实参类型、冲突/不匹配模式、未证明方法与返回别名仍按泄漏安全边界处理；同时补充 Map 传递/返回/聚合存储逃逸与别名边界夹具核验（函数/方法返回 Map、结构体/`[Map]`/`Option<Map>` 聚合存储、字段别名与替换、借用参数别名返回），可回收路径 1M 循环保持 128 MiB 上限。0.5.166 起，泛型实例化中的复合类型实参（`T?` 语法糖、`[T]` 数组与 `fn(...) -> T` 函数指针拼写）按其接收者拼写规范化（`Box<Inner?>` 规范化为 `Box<Option<Inner>>`、`Box<[Inner]>` 保持为 `Box<[Inner]>`），内置 `String` 方法返回类型（`len`/谓词/`split`/`chars`/变换/`parse_int`）与内置数组/`std::vec` 标量谓词方法（`len`/`is_empty`/`contains`）接入泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非字符串/非数组接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.167 起，内置 `Option`/`Result` 布尔谓词方法（`is_some`/`is_none`/`is_ok`/`is_err` → `Bool`）、原始标量 `to_string()`（整数/浮点/`Bool`/`Char` → `String`）、内置 `Map<K, V>` 方法返回类型（`get` → `Option<V>`、`keys` → `[K]`、`len` → `Int`）与 `std::string` 模块限定调用返回类型（`byte_slice` → `String`、`byte_find`/`byte_at` → `Int`）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.168 起，一元运算符接收者（`!` → `Bool`、`-`/`+`/`~` 保持操作数类型）、二元运算符接收者（比较/逻辑 → `Bool`；算术/位运算/字符串拼接取左操作数类型，未知时回退右操作数）与类型转换/字面量接收者（`x as T` → `T`、字符串/字符/布尔字面量）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未证明方法与返回别名仍按泄漏安全边界处理。0.5.169 起，模块限定调用返回类型 `std::map`（`get` → `Option<V>`、`keys` → `[K]`、`len` → `Int`，首参 `Map<K, V>`）、`std::path`（`join`/`basename`/`dirname` → `String`、`extension` → `Option<String>`，首参字符串接收者）、`std::cli`（`args` → `[String]`、`env` → `Option<String>`，`env` 首参字符串接收者）、`std::fs`（`exists`/`is_dir` → `Bool`、`read_text` → `Result<String,Error>`、`list_dir` → `Result<[String],Error>`、`write_text`/`write_bytes`/`copy`/`remove` → `Result<Unit,Error>`，首参字符串接收者）与 `std::io`（`read_line` → `Result<String,Error>`、`stdin`/`stdout`/`stderr` → `Result<Int,Error>`、`write`/`flush` → `Result<Unit,Error>`）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.170 起，模块限定调用返回类型 `std::process`（`run` → `Result<Output,Error>`、`spawn`/`stdout_write` → `Int`，首参字符串接收者；`poll`/`write`/`wait` → `Int`、`read`/`stdin_read` → `String`、`close_stdin` → `Unit`，首参 `Int` 句柄）、`std::json`（`parse` → `Result<Json,Error>`，首参字符串接收者；`stringify` → `String`，首参 `Json` 接收者）与 `std::dynlib`（`open` → `Result<Module,Error>`，首参字符串接收者；`close` → `Unit`、`abi_version`/`info`/`has_symbol` → `Result<...,Error>`、`last_error` → `String`，首参 `Module` 接收者）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.170 同时补充 Map 传递/返回/泛型转发/聚合存储（含 `[Map]`/`Option<Map>`/嵌套结构体）逃逸与别名边界扩展夹具核验（字段别名与替换、数组元素别名跨数组替换、转发/借用参数别名返回），双端输出一致。
- **双端均已支持 C ABI 共享库与 L2 插件。** `tessrc build --lib` 产出 cdylib 与确定性的 `<name>.h`、`<name>.tessabi.json`；导出仅限 FFI 安全子集（标量、`&String`、`&[T]`、`&Struct`、`String`、`[T]`、`Result<T, Error>`），输入在边界复制、输出由库持有。`tessrc build --plugin-mode=dynamic|static` 支持惰性插件加载与源码编入，提供 `R1101`–`R1105` 与 `std::dynlib` 检查 API。自举编译器 `compiler-tess` 镜像同一套 `R1101`–`R1105`；Linux 上 `abi verify --library` 以静态方式交叉校验导出 ABI 与清单。自举端 `tessrc build --lib` 现同样走自研 MIR/目标文件/`tess-link --shared` 路径（不调用 clang；`--debug` 与 `--link-arg` 返回 `E4020`），`math`/`point`/`flags` 夹具的 `.s` 与 `.so` 与参考端逐字节一致。
- **L2 插件限制（v0.3）。** 插件导出不可使用结构体引用（`&Struct`/`&var Struct`），枚举与 `Option` 不能跨边界。调用为单向（插件不能回调宿主），库不会卸载，panic 被捕获时可能跳过部分 ARC 清理（泄漏而非悬挂）。`static` 必须有插件源码；只有库文件的插件只能走 `dynamic`。同一次构建不能混用 `dynamic` 与 `static`。`std::dynlib` 只提供检查能力（不返回裸函数指针）。
- **自举编译器实现的是核心语义子集。** trait bound 合并与作用域内借用活跃性已与参考实现对齐，trait 继承/关联类型推导仍不在范围内，详见[其限制](compiler-tess/README.md#限制)。

## 参与贡献

欢迎提交 Issue 与 Pull Request。提交前请：

1. 构建并测试参考编译器：

   ```bash
   cd compiler
   cargo build
   cargo test
   cargo fmt --check
   cargo clippy --all-targets
   ```

2. 若改动涉及语言行为、fixtures、诊断或 CLI，请确认两个编译器保持一致：

   ```bash
   compiler-tess/verify.sh
   ```

3. 公共接口发生变化时，同步更新[语言规范](design/grammar/Tess基础语法规范.md)与中英两份 README。
4. 保持测试语料成对：每个特性需要正例，每个关键错误码需要负例。

### 面向 AI Agent 与 AI 辅助贡献者

AI Agent 是 Tess 的一等贡献者：机器生成的 Issue、补丁、语料与文档改进都受欢迎，前提是可验证、可审查。提交前请以工具链为准：

```bash
cd compiler
cargo build
cargo test
cargo clippy --all-targets
cargo run -- check --diagnostics=json <文件或目录>
cargo run -- test --format=json <文件或目录>
cargo fmt --check
```

若改动涉及语言行为、诊断、fixtures 或 CLI，请同时运行 `compiler-tess/verify.sh`，并保持两个编译器在**错误码 + 行列区间**上一致。

可参与的切入点：

- 特性或关键错误码变化时，补齐成对的正例与负例 fixtures。
- 在不改变错误码与行列区间的前提下，完善诊断的 `notes`/`fixes`。
- 反馈规范中含糊或定义不充分的语法与类型系统规则。
- 保持中英文文档同步。
- 编写压测语法、类型系统与标准库的 Tess 程序，并为失败提交最小复现。

请在 Pull Request 描述中说明改动由 AI 生成，保持 diff 最小，并不要宣称编译器尚未实现的行为——`cargo test` 与 `compiler-tess/verify.sh` 才是事实基准。

## 许可证

基于 [MIT License](LICENSE) 发布。Copyright © 2026 delly.net。
