# Tess 开发手册（v0.5.171）

| 项目 | 内容 |
| --- | --- |
| 文档名称 | Tess 开发手册 |
| 适用版本 | v0.5.171（Windows 资源版本 0.5.171.0） |
| 版本事实源 | `compiler/Cargo.toml` 的 `version` 字段 |
| 编写日期 | 2026-12-22 |
| 读者对象 | 参与 Tess 语言、编译器、自举端、runtime、工具链与打包发布的开发者 |
| 文档定位 | 完整开发手册：项目概览、仓库结构、架构与流水线、环境搭建与构建、测试与验收、双端镜像流程、版本与文档同步、打包发布、排障要点 |

> 说明：本手册依据 v0.5.171 仓库现状与项目规范整理。涉及“未交付 / 已知限制 / 泄漏安全边界”的内容按当前实现如实记载，不得据本手册推断尚未实现的能力。语言语义的最终事实源是 `design/grammar/Tess基础语法规范.md`，行为的事实基准是 `cargo test` 与 `compiler-tess/verify.sh`（Windows 为 `verify.ps1`）。

---

## 1. 项目概览

### 1.1 Tess 是什么

Tess 是一门静态类型、提前编译（AOT）的编程语言，面向 AI 编写、阅读与修复代码的可靠性设计：

- **零歧义语法**：显式 `{}` 块、强制 `;`、条件必须加括号；禁止自动分号插入（ASI）与缩进语义；没有宏、重载、隐式转换、继承、truthiness、`null`、异常与隐式返回。
- **全量静态类型**：函数体类型全量推导，签名与字段显式声明，泛型单态化，`Option`/`Result` 配合 `?` 传播错误。
- **AOT 原生代码生成**：源程序经目标无关 MIR、自研 x86-64 后端、自研汇编器与目标文件写入器，由自研链接器 `tess-link` 链接 Tess runtime 归档为原生可执行文件；不依赖 LLVM、`clang`、GNU `as`、`cc`，没有解释器与运行期 JIT。
- **可预期的内存管理**：`String` 采用 ARC 引用计数 + 值语义；动态数组采用引用计数缓冲 + 写时复制（COW）；MIR 后端为字符串、数组缓冲/外壳、`Map`、结构体/枚举对象本体与 fresh 临时值插入回收点，未证明/逃逸路径按“宁泄漏不悬垂”保留。
- **结构化诊断**：稳定错误码分段、1-based 行列区间、确定性排序；支持人类可读与 JSON Lines（`--diagnostics=json`）两种输出。
- **完整工具链**：`check`、`build`、`run`、`test`、`fmt`、`doc`、`dap`，以及 `abi`、`res`、`stdlib`、`build-runtime`、`link` 等子命令。
- **双实现**：Rust 参考编译器 `tessrc` 与用 Tess 自身编写的自举编译器 `tessc`，两者在错误码 + 行列区间上保持一致，目标产物 `.mir`/`.s`/`.o`/`.so` 逐字节一致。

### 1.2 仓库组成

| 组成 | 位置 | 说明 |
| --- | --- | --- |
| Rust 参考编译器（`tessrc`） | `compiler/` | crate 名 `tessrc`，二进制 `tessrc`，附 `tess-link`、`tess-res`、`tess-objdump`；Rust 2021，零第三方 crate 依赖 |
| 自举编译器（`tessc`） | `compiler-tess/` | 用 Tess 编写的编译器模块图，根模块 `src/90_main.tess`，由 `tessrc` 构建为 `build/tessc[.exe]` |
| Tess runtime | `runtime/` | `runtime/core/*.tess`（Tess 编写的核心 runtime）、`runtime/platform/{linux,windows}` 平台垫片、`runtime/prebuilt/<triple>` 预构建归档 |
| 语言规范与计划 | `design/` | `design/grammar/Tess基础语法规范.md` 与 `design/plan/v0.2~v0.5升级计划.md` |
| 示例工程 | `demo/` | `demo/hello`、`demo/clib`（C ABI cdylib 及 Rust/Python/C# 消费端） |
| 打包部署脚本 | `deploy/` | `deploy/debain/build-deb.sh`（Linux deb）、`deploy/win64/build-msi.ps1`（Windows MSI） |
| 文档 | `README.md`、`README.zh-CN.md`、`compiler/README.md`、`compiler-tess/README.md`、`doc/` | 根 README 中英双份；`doc/开发手册/` 存放本手册 |

### 1.3 术语表

| 术语 | 含义 |
| --- | --- |
| 参考端 / Rust 端 | `compiler/` 下的 Rust 实现（`tessrc`），语义与行为基准 |
| 自举端 / Tess 端 | `compiler-tess/` 下用 Tess 编写的实现（`tessc`） |
| 双端镜像 | 参考端与自举端同名同序实现同一逻辑，产出的 `.mir`/`.s`/`.o`/`.so` 逐字节一致 |
| MIR | 目标无关中间表示（v0.5 M18），含文本格式、校验器与确定性打印 |
| fresh 返回证明 | 判定函数/方法返回值是否为新构造对象（可转移所有权）的不动点证明机制 |
| 切片（slice） | v0.5 中以小步方式交付的增量任务，通常伴随定向夹具与版本提升 |
| `84_version.tess` | 自举端版本片段，由 `compiler-tess/build.sh` 从 `compiler/Cargo.toml` 自动生成，禁止手改 |
| 生成物 / 产物 | 目标文件、可执行文件、归档、MSI/DEB、`tessres` 等构建产物，不入库、禁手改 |
| 宿主 | 运行编译器/测试的操作系统环境（Linux x86-64 或 Windows x86-64） |

---

## 2. 仓库结构

### 2.1 顶层目录

```text
Tess/
├── compiler/                 # Rust 参考编译器 crate `tessrc`
│   ├── Cargo.toml            # 版本事实源
│   ├── Cargo.lock
│   ├── build.rs              # 仅声明 rerun-if-changed（不再链接 LLVM）
│   ├── README.md             # 参考编译器构建、CLI 与支持范围说明
│   ├── src/                  # 编译器源码
│   └── tests/                # 集成测试与 fixtures
├── compiler-tess/            # Tess 自举编译器（模块图根 src/90_main.tess）
│   ├── src/*.tess            # 自举源码片段
│   ├── resources/tess.rc     # Windows 图标与 VERSIONINFO 资源脚本
│   ├── build.sh / build.ps1  # 构建 tessc（Linux / Windows）
│   ├── verify.sh / verify.ps1 / verify_stage2.sh / verify_v04.sh
│   ├── README.md
│   └── build/                # 构建产物（gitignore）
├── runtime/
│   ├── core/                 # Tess 编写的 core runtime 模块（*.tess）
│   ├── platform/linux/       # Linux 平台垫片（汇编）
│   ├── platform/windows/     # Windows 平台垫片（汇编）
│   └── prebuilt/             # 预构建 runtime 归档（gitignore，按 triple 分目录）
├── design/
│   ├── grammar/Tess基础语法规范.md
│   ├── plan/v0.2升级计划.md … v0.5升级计划.md
│   └── icon/                 # logo（svg/png/ico）
├── demo/
│   ├── hello/                # Hello-world 示例
│   └── clib/                 # C ABI cdylib 示例与 Rust/Python/C# 消费端
├── deploy/
│   ├── debain/build-deb.sh   # Debian 打包脚本（目录名拼写沿用 debain）
│   └── win64/build-msi.ps1   # Windows x64 MSI 打包脚本
├── doc/开发手册/             # 开发手册（md + docx）
├── README.md / README.zh-CN.md
└── LICENSE                   # MIT
```

### 2.2 `compiler/src` 源码地图（Rust 参考端）

| 文件 | 职责 |
| --- | --- |
| `main.rs` / `lib.rs` | `tessrc` 入口；库入口 `check_source` / `check_source_typed` / `check_source_full` |
| `cli.rs` | 子命令与参数解析：`check`/`build`/`run`/`test`/`fmt`/`doc`/`dap`/`abi`/`res`/`stdlib`/`build-runtime`/`link` 等 |
| `span.rs` / `token.rs` / `lexer.rs` | span（1-based 行列）、33 个关键字与 token、词法分析（E1xxx） |
| `ast.rs` / `parser.rs` | AST 定义与递归下降解析（E2xxx） |
| `module.rs` | v0.4 文件引入：模块图加载、路径规范化、`pub` 可见性、符号改写（E3002/E3005/E3007–E3011） |
| `ty.rs` / `check.rs` | 类型模型 `Ty`、环境收集、名称解析、HM 类型推导、泛型/trait、`match` 穷尽性、借用保守检查、`TypeTable`（E3xxx–E6xxx） |
| `diagnostic.rs` / `json.rs` | 诊断结构、人类可读与 JSON Lines 渲染、确定性排序去重 |
| `mir.rs` / `mir/verify.rs` | v0.5 MIR 数据模型、确定性文本打印、校验器 |
| `lower.rs` | AST → MIR 降级（M23A–M23C），含内存回收、fresh 返回证明、泛型单态化等 |
| `backend/x86_64.rs` | 自研 x86-64 后端（System V 与 Win64 ABI），栈槽式指令选择与 AT&T 汇编发射 |
| `asm/mod.rs` | AT&T 子集解析与 x86-64 机器码编码、重定位 |
| `obj/{elf,coff,pe,archive,mod}.rs` | ELF64 / COFF x64 / PE32+ 只读解析，目标文件写入与确定性 `ar` 归档读写 |
| `link/{elf,pe,mod}.rs` | 自研链接器 `tess-link`：ELF64（`ET_EXEC`/`ET_DYN`、PLT/GOT、libc 白名单）与 PE32+（exe/DLL、`.pdata`/`.xdata`、`.rsrc`） |
| `codegen.rs` | MIR → 汇编/目标文件 → 调 `tess-link` 与 runtime 归档的总装（含 `--emit-*`、`--debug`、`--lib`） |
| `debug.rs` | 自研 DWARF 4 调试信息（`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str`/`.debug_loc`、`.eh_frame`，ELF 与 PE 共用） |
| `dap.rs` | DAP 代理（`lldb-dap`，改写 `launch` 参数） |
| `fmt.rs` / `doc.rs` | token 级格式化与 `///` 文档注释生成 Markdown/HTML |
| `abi.rs` / `cdylib.rs` / `plugin.rs` / `bridge.rs` | C ABI 清单校验/generate、cdylib 导出包装、L2 插件与 MIR 桥接 |
| `res.rs` | 自研资源编译器：`ICON`/`VERSIONINFO` → COFF `.rsrc` |
| `bin/tess-link.rs`、`bin/tess-res.rs`、`bin/tess-objdump.rs` | 链接器、资源编译器、只读对象查看器 |

### 2.3 `compiler-tess/src` 源码地图（自举端）

| 文件 | 职责 |
| --- | --- |
| `00_prelude.tess` | 公共类型与助手 |
| `10_token.tess` / `30_lexer.tess` / `20_diag.tess` | token、词法分析、诊断（镜像 `lexer.rs` 等） |
| `15_ast.tess` / `40_parser.tess` / `45_ast_parser.tess` | AST、递归下降语法分析与 AST 物化（`--syntax-only` 不改 `40_parser.tess` 口径） |
| `46_modules.tess` | 模块图与 `pub` 可见性（镜像 `module.rs`） |
| `50_json.tess` | JSON 序列化助手 |
| `55_fmt.tess` / `58_doc.tess` | 格式化与文档生成镜像 |
| `60_ty.tess` / `70_sema.tess` | 类型与语义检查（镜像 `check.rs` / `ty.rs`） |
| `80_codegen.tess` | 仅保留共享的 `CgOptions`/`CgExtern`/`cg_pick_str`，LLVM IR 死代码已于 M24 裁剪 |
| `84_version.tess` | 版本片段（`build.sh` 生成，禁止手改） |
| `87_abi.tess` / `88_cdylib.tess` | C ABI 清单与 cdylib 镜像 |
| `87_plugin.tess` / `89_bridge.tess` | 插件与 MIR 桥接镜像 |
| `90_main.tess` | CLI 驱动与模块图根，含 `runtime_specs()` 等运行时表 |
| `100_mir.tess` / `110_lower.tess` | MIR 模型/打印/校验与 AST→MIR 降级（双端镜像重点） |
| `120_target.tess` / `130_asm.tess` | 目标/ABI/布局表与 x86-64 汇编发射 |
| `140_encode.tess` / `150_obj.tess` | 机器码编码、ELF64/COFF 目标文件与归档写入 |

### 2.4 `runtime/` 结构

- `runtime/core/*.tess`：`array`、`cli`、`dynlib`、`ffi`、`format`、`fs`、`io`、`json`、`map`、`mem`、`panic`、`path`、`plugin`、`process`、`string` 等 Tess 编写的 core runtime 模块，由 `build-runtime` 编译并归档为 `libtessrt.a`（Linux）或 `tessrt.lib`（Windows）。
- `runtime/platform/linux`、`runtime/platform/windows`：平台垫片汇编（`shim.s`/`start.s`、`ffi_guard.s`、`plugin_os.s` 等），提供 syscall 或 kernel32 API 接线。
- `runtime/prebuilt/<triple>/`：预构建归档（`x86_64-unknown-linux-gnu/libtessrt.a`、`x86_64-pc-windows-msvc/tessrt.lib`），不纳入 git（见 `.gitignore`）。
- 默认构建链路不再编译 `runtime.c`；`runtime.c` 与内嵌 runtime 路径已在 v0.5 M24 删除。

### 2.5 测试与夹具目录

```text
compiler/tests/
├── frontend.rs / codegen.rs / backend.rs / obj.rs / link.rs
├── m3.rs / m4.rs / m5.rs … m17.rs / m21.rs / m22*.rs / m23a.rs … m23d.rs / m23d_windows.rs
├── mir.rs / cdylib_consumer*.py / shared_probe.py / support/memguard.rs
├── fixtures/          # ok / err / types / run / fmt / doc / test / semantics / m23a / m23c / ...
└── v04_fixtures/      # v0.4 多文件模块夹具
```

---

## 3. 架构与编译流水线

### 3.1 总体流水线

```text
源文件（.tess）
  │  模块图加载（import "x.tess" as x; / import std::name; / plugin::<别名>）
  ▼
词法分析（lexer） ── E1xxx
  ▼
语法分析（parser，递归下降、错误恢复） ── E2xxx
  ▼
AST 物化
  ▼
语义检查（名称解析、类型推导、泛型单态化校验、trait、借用、match 穷尽性） ── E3xxx–E6xxx
  ▼
AST → MIR 降级（lower，含 ARC/COW/Map/对象/数组外壳回收、fresh 返回证明、测试块降级） ── E4008/E4020/E4003
  ▼
MIR 校验器 + 确定性 .mir 文本
  ▼
x86-64 后端（System V / Win64，栈槽式寄存器分配、AT&T 汇编） ── .s
  ▼
自研汇编器编码 + 目标文件写入器（ELF64 .o / COFF .obj；确定性布局）
  ▼
tess-link + runtime 归档（libtessrt.a / tessrt.lib）
  ▼
原生可执行文件（ELF64 ET_EXEC / PE32+） 或共享库（ET_DYN .so / PE32+ DLL）
```

可在任一点停下来的诊断/检查选项：`--syntax-only`（停在语法）、`--emit-mir`（写 `.mir`）、`--emit-asm`（写 `.s`）、`--emit-obj`（写目标文件），配合 `--no-link` 只产出到该阶段。

### 3.2 双端实现映射（修改时必须成对查看）

| 关注点 | Rust 参考端 | Tess 自举端 |
| --- | --- | --- |
| 词法 | `compiler/src/lexer.rs`、`token.rs` | `10_token.tess`、`30_lexer.tess` |
| 语法 / AST | `parser.rs`、`ast.rs` | `15_ast.tess`、`40_parser.tess`、`45_ast_parser.tess` |
| 模块图 | `module.rs` | `46_modules.tess` |
| 语义检查 | `check.rs`、`ty.rs` | `60_ty.tess`、`70_sema.tess` |
| MIR 模型/打印/校验 | `mir.rs`、`mir/verify.rs` | `100_mir.tess` |
| AST→MIR 降级 | `lower.rs` | `110_lower.tess` |
| 目标/ABI/汇编 | `backend/x86_64.rs` | `120_target.tess`、`130_asm.tess` |
| 编码/目标文件 | `asm/mod.rs`、`obj/*.rs` | `140_encode.tess`、`150_obj.tess` |
| C ABI / cdylib | `abi.rs`、`cdylib.rs`、`gen_abi*` | `87_abi.tess`、`88_cdylib.tess` |
| 插件桥接 | `plugin.rs`、`bridge.rs` | `87_plugin.tess`、`89_bridge.tess` |
| CLI 与运行时表 | `cli.rs` | `90_main.tess` |
| 版本 | `Cargo.toml`、`cli.rs` 文案 | `84_version.tess`（生成）、`90_main.tess` 文案 |

**镜像铁律**：双端同名同序，函数与分支顺序一致；未支持构造统一以 `E4008`/`E4020` 失败闭合，不落半成品 `.mir`；不新增 MIR 指令、`Ty`、`MirTy`、runtime 符号或 ABI 的切片必须保持既有指令集不变；自举端改动后必须重跑双端对拍（`.mir`/`.s`/`.o`/`.so` 逐字节），不能只跑定向单测。

### 3.3 MIR 与后端要点

- **MIR**：目标无关、确定性文本格式；字符串池按首次出现编号，函数按符号排序；拥有 SSA 校验（重复定义、分支目标、使用前定义）。测试块降级为 `tess_test_<index>`，由测试包装按 `argv[1]` 分派。
- **架构**：当前仅 x86-64，目标三元组 `x86_64-unknown-linux-gnu`（System V）与 `x86_64-pc-windows-msvc`（Win64）；其它目标以 `E4020` 失败闭合。
- **后端**：栈槽式寄存器分配，暂不做内联/标量替换/逃逸分析（优化留待 v0.6）；每个 MIR 块唯一终结；Win64 遵守 32 字节 shadow space + `%rsp` 16 字节对齐；帧 > 4 KiB 的 Win64 函数在序言内联逐页栈探测（仅用 `%r11`，不改 `%rsp`，`.pdata`/`UNWIND_INFO` 的 `alloc.offset == prolog_size`）且不引入 `__chkstk`。
- **目标文件与链接器**：自研写入器产出 ELF64 `ET_REL` 与 COFF x64；COFF `TimeDateStamp = 0`；`tess-link` 支持静态 `ET_EXEC`、共享库 `ET_DYN`（延迟 PLT 绑定、`R_X86_64_RELATIVE`）、PE32+ 可执行文件与 DLL（`.edata`、`.pdata`/`.xdata`、`.reloc`、`.rsrc`）。
- **libc 导入白名单**：`dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp`（以及 cdylib 所需的 `setjmp` 等受控符号），纯 Tess 程序保持静态且无 libc；白名单外符号失败闭合。
- **资源编译**：Windows 图标/VERSIONINFO 由 `tess-res`（`tessrc res`）编译为 COFF `.rsrc` 对象，经 `--link-object` 合并；`--link-arg` 被自研链接器以 `E4020` 拒绝。

### 3.4 Runtime 与标准库

- **core runtime** 使用 Tess 源码 + `unsafe` 内建原语编写，平台差异封装在 `runtime/platform/*` 垫片汇编中；`build-runtime` 重建归档，`--rebuild-runtime` 供 build/run/test 触发自动重建。
- **标准库**：`std::cli`、`std::fs`、`std::io`、`std::process`、`std::path`、`std::string`、`std::vec`、`std::map`、`std::json`（不透明 `Json`，仅有 `parse`/`stringify`，节点不回收）、`std::dynlib`（检查 API）。
- **可配置标准库根**：`--stdlib-dir <绝对路径>`（可重复，出现即替代 `TESS_STDLIB`）或 `TESS_STDLIB`（`;` 分隔，忽略空段、去重保序）；`import std::<name>;` 在内置模块之外查找 `<根>/<name>.tess`；不扫描 cwd/PATH/安装目录；根缺失退 2，多根命中 `E3009`，未找到/三段路径/非 `pub` 报 `E3005`。
- **C ABI 与插件**（v0.3）：`tess.toml` 导出清单、`<name>.h` 与 `<name>.tessabi.json`（FNV-1a 内容哈希，确定性生成）、`abi verify`/`abi diff`；插件 `dynamic`/`static` 双模式，`R1101`–`R1105` 运行期错误；`abi verify --library` 静态读取 ELF/PE 导出表与内嵌清单，不执行库。

### 3.5 诊断体系

| 分段 | 含义 | 示例 |
| --- | --- | --- |
| `E1xxx` | 词法错误 | `E1001` 非法字符、`E1002` 未闭合字符串、`E1009` 未闭合原始字符串 |
| `E2xxx` | 语法错误 | `E2001` 缺少 `;`、`E2009` 条件缺括号 |
| `E3xxx` | 名称解析 | `E3001` 未定义标识符、`E3005` 模块成员缺失、`E3009` 多标准库根 |
| `E4xxx` | 类型推导与检查 | `E4001` 类型不匹配、`E4003` 推导不唯一、`E4006` 方法不存在、`E4008` 不支持构造、`E4020` 链接/目标/选项不支持 |
| `E5xxx` | 可变性与借用 | `E5001` 可变借用冲突、`E5002` 对不可变位置赋值、`E5003` 引用出现在非参数位置 |
| `E6xxx` | `match` 穷尽性 | `E6001` 未穷尽 |
| `E9xxx` | FFI / 动态库契约 | `E9001`–`E9008` |
| `R1xxx` | 运行期 panic | `R1001` 溢出/收窄转换越界/NaN、`R1002` 数组越界、`R1003` panic/除零 |
| `R11xx` | 动态库运行期 | `R1101`–`R1105` |

- span 为 1-based 行列区间；诊断按 `(line, column, code)` 确定性排序并去重；错误前缀统一为 `tess`。
- JSON Lines 字段：`code`、`severity`、`message`、`span`（`file` + `start`/`end` 的 `line`/`column`）、`notes`、`fixes`。
- 无错误时输出走 stdout，有错误时诊断走 stderr；`--check` 类命令按退出码表达结果。

---

## 4. 环境搭建与构建

### 4.1 环境要求

| 依赖 | 说明 |
| --- | --- |
| Rust 工具链（edition 2021） | 构建 `tessrc` 及其配套二进制；无需 LLVM/clang/`as`/`cc` |
| Linux x86-64 或 Windows x86-64 宿主 | 两平台均为已支持宿主；跨目标生成按 `E4020` 失败闭合 |
| `lldb-dap`（可选） | 仅 `tessrc dap` / `tessc dap` 需要；优先 `TESS_LLDB_DAP`，其次 `PATH`；缺失时 `dap` 以退出码 2 报错，相关测试打印 `skipping` |
| `dpkg-deb`（可选） | 仅 Linux deb 打包 |
| Windows 内置工具（可选） | MSI 打包只需 `makecab.exe`、WindowsInstaller COM、`msi.dll`、`msiexec.exe` |

### 4.2 构建 Rust 参考编译器

```bash
cd compiler
cargo build
cargo test --no-fail-fast -- --test-threads=1

# 常用验证
cargo run --bin tessrc -- --version
cargo run --bin tessrc -- check tests/fixtures/types/ok
cargo run --bin tessrc -- run ../demo/hello/hello.tess
cargo run --bin tessrc -- build --emit-asm -o hello ../demo/hello/hello.tess
```

发布构建（打包脚本所用）：

```bash
cargo build --manifest-path compiler/Cargo.toml --release --locked \
    --bin tessrc --bin tess-link --bin tess-res --bin tess-objdump
```

> 提示：`cargo run --` 默认运行默认二进制 `tessrc`；也可显式写 `cargo run --bin tessrc -- ...`。

### 4.3 构建自举编译器 `tessc`

自举编译器以 `compiler-tess/src/90_main.tess` 为模块图根，由已构建的 `tessrc` 编译。

**Linux（`compiler-tess/build.sh`）**：

```bash
# 在仓库根目录执行；默认使用 compiler/target/debug/tessrc
compiler-tess/build.sh

# 或显式指定参考编译器
TESS__TESSRC=/path/to/tessrc compiler-tess/build.sh
```

`build.sh` 的职责：

1. 校验 `tessrc` 存在（默认 `<root>/compiler/target/debug/tessrc`，可用 `TESS__TESSRC` 覆盖），缺失退 2；
2. 从 `compiler/Cargo.toml` 读取版本，按四段式（如 `0.5.171.0`）**重新生成** `src/84_version.tess`；
3. 调用 `tessrc build -o compiler-tess/build/tessc src/90_main.tess`；
4. 用 `build/tessc --diag-digest src/90_main.tess` 自检，要求零诊断。

**Windows（`compiler-tess/build.ps1`）**：

```powershell
# 默认：查找/必要时构建 debug tessrc，编译资源并产出 build/tessc.exe
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1

# 最小构建（跳过图标/VERSIONINFO 资源）
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1 -NoResources

# 指定参考编译器与输出
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1 -Tessrc C:\path\tessrc.exe -Output C:\out\tessc.exe
```

注意：

- `build.ps1` 支持 `-Tessrc`（默认读 `TESS__TESSRC`，否则 `compiler/target/debug/tessrc.exe`）、`-Output`、`-NoResources`；默认在 Windows 上用 `tessrc res` 把 `resources/tess.rc` + `design/icon/tess.ico` 编成 `build/tessc.obj` 再以 `--link-object` 合并。
- `build.ps1` **不负责**重新生成 `84_version.tess` 与自检（这些由 `build.sh` 负责）；跨平台改版本时请确保 `84_version.tess` 已由 `build.sh` 在正确版本上重新生成，不能手改。
- 自举端构建与运行 `tessc` 需要 `TESS_LINK` 与 `TESS_RUNTIME_ARCHIVE`/`TESS_RUNTIME_DIR` 指向自研链接器与对应平台的 runtime 归档。

### 4.4 环境变量

| 变量 | 用途 |
| --- | --- |
| `TESS__TESSRC` | 指定构建 `tessc` 时使用的 `tessrc` 路径（`build.sh`/`build.ps1`/打包脚本读取） |
| `TESS_LINK` | 指定自举编译器（及必要时的链接路径）使用的自研 `tess-link` 路径 |
| `TESS_RUNTIME_ARCHIVE` | 覆盖链接时使用的 runtime 归档（`libtessrt.a`/`tessrt.lib`） |
| `TESS_RUNTIME_DIR` | 指定 runtime 目录（安装包 wrapper 会注入该变量；运行时按 `TESS_RUNTIME_DIR` → 可执行同级 `runtime/` 解析） |
| `TESS_LLDB_DAP` | 显式指定 `lldb-dap` 路径（`dap` 命令优先使用） |
| `TESS_STDLIB` | `;` 分隔的标准库根目录列表（`--stdlib-dir` 出现时被替代） |
| `TESS_AS` / `TESS_CC` / `TESS_CLANG` | 历史回退变量，已在 v0.5 移除；测试会把它们设为失效值以固化“不回退”基线 |

> Windows 下运行测试时，如 `TMP`/`TEMP` 指向含非 ASCII 的路径可能导致自举/夹具异常，建议指向仓库内 ASCII 临时目录（项目注意事项中的约定）。

### 4.5 运行示例

```bash
# hello
cd compiler
cargo run -- run ../demo/hello/hello.tess

# C ABI 示例（Windows）
compiler-tess\build.ps1
cd demo\clib
.\build.ps1
python python/add_demo.py
cargo run --manifest-path rust/Cargo.toml
dotnet run --project csharp
```

C ABI 示例当前仅在 Windows 验证；Unix 脚本已提供但仓库内尚未验证，详见 `demo/clib/README.md`。

---

## 5. CLI 工具链速览

### 5.1 子命令

| 命令 | 说明 |
| --- | --- |
| `tessrc check <file\|dir>` | 词法、语法与语义检查。`--syntax-only` 停在语法；`--diagnostics=json` 输出 JSON Lines |
| `tessrc build <file>` | 经 MIR 与自研 x86-64 后端编译为原生可执行文件。支持 `-o`、`--emit-mir`、`--emit-asm`、`--emit-obj`、`--no-link`、`--debug`、`--json-errors`、`--link-object`、`--rebuild-runtime` |
| `tessrc check --lib [--manifest <path>]` | 校验 `tess.toml` 导出清单与 FFI 安全签名，不产代码 |
| `tessrc build --lib [--manifest <path>] [-o <dir>]` | 构建 C ABI 共享库（`.dll`/`.so`），并生成 `<name>.h` 与 `<name>.tessabi.json` |
| `tessrc build --plugin-mode=dynamic\|static <file>` | 构建插件宿主；CLI 覆盖 `[build] plugin-mode`，默认 `dynamic` |
| `tessrc abi verify <file.tessabi.json> [--library <path>]` | 校验 schema、ABI 版本与 FNV-1a 内容哈希；带 `--library` 时静态读取 ELF/PE 导出表与内嵌清单（不加载库） |
| `tessrc abi diff <a.json> <b.json>` | 对比两份 ABI 清单的导出差异 |
| `tessrc res <script.rc> [-o <out.obj>]` | 把 `ICON`/`VERSIONINFO` 受限资源脚本编译为 COFF `.rsrc` 对象 |
| `tessrc run <file> [-- args...]` | 构建并运行，透传参数与程序退出码 |
| `tessrc test <file\|dir>` | 在独立子进程运行 `test` 块，默认 TAP，`--format=json` 输出 JSON Lines |
| `tessrc fmt <file\|dir>` | token 级规范格式化；`--check` 只报告将被修改的文件 |
| `tessrc doc <file\|dir>` | 从 `///` 注释生成 Markdown 或 HTML（`--format=html`、`-o <dir>`） |
| `tessrc dap <file> [-- args...]` | 构建带调试信息的产物并代理 `lldb-dap`，改写 `launch` 配置（仅读 `arguments` 内 `program`/`args`/`launchCommands`） |
| `tessrc stdlib [std::<name>]` | 打印标准库根与模块解析结果 |
| `tessrc build-runtime` | 重建当前目标平台 runtime 归档；`--target x86_64-pc-windows-msvc` 在 Windows 产出 `tessrt.lib`；非 Linux 的某些目标报 `E4020` |
| `tessrc link ...` / `tess-link ...` | 自研链接器入口（`--entry`、`--print-map`、`--shared` 等） |
| `tessrc --version` / `--diag-digest <root>` | 版本输出；自举端/参考端诊断摘要（用于自检零诊断） |
| `tess-objdump` | 只读目标文件/归档查看器 |

### 5.2 选项与行为约定

- `--emit-mir` / `--emit-asm` / `--emit-obj`：输出 `<stem>.mir` / `<stem>.s` / `<stem>.o`（Windows COFF 为 `.obj`）；与 `--no-link` 组合时停在对应阶段。
- `--debug`：生成 DWARF 4 调试信息（ELF 与 PE 均支持）；**自举端 Windows `--debug` 未支持，报 `E4020`**。
- `--link-object <obj>`：可重复，合并额外目标文件（如 `tessrc res` 的 `.rsrc`）；`--link-arg` 已被自研链接器以 `E4020` 拒绝（仅历史路径保留报错语义）。
- `--json-errors`：panic 输出 JSON Lines（含位置与帧栈）。
- `--target`：仅支持 `x86_64-unknown-linux-gnu` 与 `x86_64-pc-windows-msvc`；其他目标 `E4020`。
- `--stdlib-dir <dir>`：只接受绝对路径，可重复；出现即替代 `TESS_STDLIB`。
- `--format=json`（`test`）/`--diagnostics=json`（`check` 等）：机器可读输出，用于 AI/工具链闭环。

### 5.3 退出码

| 命令 | 0 | 1 | 2 |
| --- | --- | --- | --- |
| `check` | 无错误 | 编译错误 | 参数/IO 错误 |
| `build` | 成功 | 编译错误 | 参数/IO/工具链错误 |
| `run` | — | 透传程序退出码（panic 为 1） | 同 build |
| `test` | 全部通过 | 存在失败或编译错误 | 参数/IO/工具链错误 |
| `fmt` | 成功/无需修改 | 解析/IO 错误或 `--check` 发现未格式化 | 参数错误 |
| `doc` | 生成成功 | 编译错误 | 参数/IO 错误 |
| `dap` | 透传适配器退出码 | — | `lldb-dap` 缺失或启动失败 |
| `stdlib` | 解析成功 | 模块未找到 | 参数/根缺失 |

### 5.4 产物命名与位置

- 默认构建产物：`build/tess[.exe]`（脚本/测试中常见 `-o` 显式指定）。
- 自举编译器产物：`compiler-tess/build/tessc[.exe]`；资源中间件 `compiler-tess/build/tessc.obj`。
- Rust 二进制：`compiler/target/{debug,release}/tessrc[.exe]`、`tess-link[.exe]`、`tess-res[.exe]`、`tess-objdump[.exe]`。
- 安装包：`deploy/debain/output/tess-<version>.deb`、`deploy/win64/output/tess-<version>-x64.msi`。
- 上述构建产物、归档、`tess.res`/`tess.obj`、`output/`、`dist/`、`runtime/prebuilt/` 等均不入库（见 `.gitignore`）。

---

## 6. 测试与验收

### 6.1 提交前必做检查

```bash
# Rust 参考端（8GB 环境必须单线程，避免多个自举/大夹具并发吃满内存）
cd compiler
cargo test --no-fail-fast -- --test-threads=1

# 编译检查与自举自检（示例）
cargo run --bin tessrc -- check 90_main.tess 路径按实际调整
compiler-tess/build.sh        # Linux：含 84 版本重生成 + tessc --diag-digest 自检
```

验收要点：

- `cargo test --no-fail-fast -- --test-threads=1` 全部通过（或如实记录宿主门槛导致的跳过/失败，不得记为通过）；
- `tessc check`/`tessrc check` 对应源码零诊断；自举 `--diag-digest` 自检零诊断；
- 确定性产物两遍运行逐字节一致（`cmp`/哈希）；
- 改动夹具时同步 Win64 自检内嵌源码（`compiler-tess/tests/*_win64.tess` 等），逐字一致。

### 6.2 测试套件分层

| 测试 | 覆盖 |
| --- | --- |
| `frontend.rs` | M0/M1 语法与语义 fixtures、CLI 退出码、JSON Lines、`--syntax-only` |
| `codegen.rs` / `backend.rs` | M2–M3 端到端与 M19 MIR 后端（hello/算术/控制流/结构体/枚举/数组） |
| `obj.rs` | M20 汇编器编码（含 GNU `as` 字节对照，可选）、目标文件与归档、`tess-objdump`、COFF `.pdata`、确定性 |
| `link.rs` | M22A/M22B `tess-link` 静态与 libc 动态导入、负例（未定义/重复符号）、确定性 |
| `m3.rs` / `m4.rs` / `m5.rs`–`m17.rs` | 语言端到端、工具链、COW、自举前端一致性、ABI 产物、模块图/标准库根 |
| `m21.rs` | unsafe 内建、`build-runtime`、分配器、字符串/数组/panic/io/path/fs/cli/process/ffi/plugin |
| `m22*.rs` | M22 各切片：自研 DWARF、`tessrc test`、Linux 共享库/cdylib、插件桥接、PE/COFF 链接、资源、Windows DLL/文件系统/进程/调试与异常表等 |
| `m23a.rs`–`m23d.rs` | 自举 MIR/汇编/目标文件双端逐字节对拍、cdylib/插件桥接镜像、stage1→2→3 固定点、run 语料基线 |
| `m23c.rs` / `m23d_windows.rs` | Windows 宿主上的 M23C/M23D 双端对拍与 Win64 自检驱动、固定点 |
| `mir.rs` | MIR 文本打印与校验器 |

### 6.3 夹具约定

- 正例与负例成对：每项特性有正例，每个关键错误码有负例；**不得放宽黄金值或删除负例**。
- 负例断言稳定错误码（必要时断言行列区间）；双端一致性契约按“错误码 + 行列区间”比较，消息文本允许差异。
- 内存回收夹具成对：`*_reclaim.tess`（功能/回收语义）+ `*_memory.tess`（受限内存，1M 次循环、128 MiB 上限、单线程），并配 `m23c_selfcheck_*_win64.tess` 内嵌源码；夹具内嵌 Win64 源码必须与主夹具逐字一致。
- 测试中缺工具（例如无 `lldb-dap`、Windows 宿主上的 Linux-only 用例）打印 `skipping` 或显示 0 tests，**不记通过**；需要在真实 Linux x86-64 宿主复跑并记录。

### 6.4 确定性验收

- 生成物排序、两遍生成逐字节一致（`.mir`/`.s`/`.o`/`.obj`/`.so`/`.dll`/归档/头文件/清单）。
- 禁止时间戳、随机 build-id、绝对路径进入产物；COFF `TimeDateStamp = 0`；PE/ELF 布局按固定规则排序。
- 版本与路径变化不得改变产物字节（除源文件名等已声明差异）。
- 验收方式：同输入运行两次并 `cmp`/`sha256sum`；必要时对 stage1/stage2/stage3 固定点做逐字节比对（sha256 仅记录，不作为相等标准）。

### 6.5 自举验收与 memory guard

- `compiler-tess/verify.sh`（Linux）与 `verify.ps1`（Windows）：
  - `verify.sh`：先 `build.sh` 构建 `tessc`，再 `cargo build --bins`，串行运行 `m5`–`m17` 等测试、`verify_v04.sh`、ABI 产物双端字节对比与负例；
  - `verify.ps1`：Windows 对应脚本，包含 M5–M17 一致性、v0.4 双端对照与 C ABI 产物校验（PowerShell 5.1 安全）；需预留内存 ≥ 6144 MiB；
  - `verify_stage2.sh`：Linux 自举固定点（stage1→stage2→stage3）与 run 语料基线，需 Linux x86-64，可用内存 × 0.8 ≥ 4 GiB，否则 memguard 退出 2；
  - `verify_v04.sh`：v0.4 模块图双端诊断与运行对照。
- `compiler/tests/support/memguard.rs`：Windows 用 Job Object、Linux 用 `RLIMIT_AS`，预留 20% 可用内存作为安全余量；**不得修改或放宽预算**。
- 8 GiB 开发机经验：`cargo test`、`m23c`、`m23d`、stage 与自举运行一律 `--test-threads=1`；`bench::performance_gate` 默认 ignored，需 `--ignored` 运行，基线文件 `compiler/target/bench-baseline.txt` 不入库。

### 6.6 平台差异与验收口径

- **Linux x86-64**：固定点 stage1→2→3、`verify_stage2.sh`、Linux 专属 m23c/m23d 用例的权威宿主；
- **Windows x86-64**：`m23d_windows.rs` 与 `verify.ps1`；`m23d.rs` 等 Linux-only 套件在 Windows 上 0 tests，**必须到 Linux 宿主复跑后才可勾选/宣称通过**；
- Windows 自举 `--debug` 返回 `E4020`；DAP 握手成功不代表 Windows 自举调试已支持；
- 缺 WSL/Docker/SSH 等外部 Linux 宿主时，如实记录宿主证据与阻塞原因，不提前勾选依赖外部门槛的条目；Windows 全绿 ≠ Linux 通过。

---

## 7. 双端镜像开发流程

### 7.1 标准工作流（以一次特性/修复切片为例）

1. **明确范围与边界**：确定是否新增 MIR 指令/`Ty`/runtime 符号/ABI（默认不新增）；列出需要双端镜像的文件与夹具。
2. **先改 Rust 参考端**：
   - 语义/诊断：`check.rs`、`ty.rs`；
   - 降级与回收：`lower.rs`（必要时 `mir.rs`、`mir/verify.rs`）；
   - 后端/编码/目标文件：`backend/x86_64.rs`、`asm/mod.rs`、`obj/*.rs`、`link/*.rs`；
   - CLI/工具链：`cli.rs`、`codegen.rs`、`debug.rs` 等。
3. **镜像自举端**：按同名同序原则修改 `compiler-tess/src/*`（常见：`70_sema.tess`、`110_lower.tess`、`100_mir.tess`、`130_asm.tess`、`140_encode.tess`、`150_obj.tess`、`90_main.tess`）。新结构体字段/声明结构（如 `DImpl` 新字段）需同步涉及 `40_parser`/`46_modules`/`58_doc`/`88_cdylib`/`89_bridge`/`90_main`，否则 `tessc check 90_main.tess` 失败。
4. **新增/更新夹具**：
   - 功能夹具：`compiler/tests/fixtures/...`（正例 + 负例断言错误码）；
   - M23C：夹具 + `*_memory.tess`（1M 循环 / 128 MiB）+ `m23c_selfcheck_*_win64.tess`，并接入 `m23c.rs` 与 `m23d_windows.rs`（通常各加定向断言）；
   - 若修改了语法或行为，评估是否需要更新 `README.md`/`README.zh-CN.md`、语法规范与升级计划 §17/§18 回显。
5. **定向回归**：先跑 `cargo test --test <相关测试> -- --test-threads=1`、自举 `build`/`check` 双端对拍（`--emit-mir`/`--emit-asm`/`--emit-obj` 两遍 `cmp`）。
6. **双端一致性验证**：确认 `.mir`/`.s`/`.o`/`.so` 逐字节一致（Windows 宿主由 `m23d_windows.rs`/`m23c.rs` 的 Win64 自检或手工对拍覆盖；注意自举源码改动必须重跑 `m23d_windows` 固定点与双端对拍，不能只跑定向单测）。
7. **版本与文档同步**：按第 8 节六处同步升版；纯文档不升版。
8. **收口**：提交前 `cargo test --no-fail-fast -- --test-threads=1`、`tessrc check`、自举 `--diag-digest` 零诊断；报告真实结果（跳过/失败如实标注）。

### 7.2 双端易错点清单

- `lower.rs` 与 `110_lower.tess`：逃逸判定、快照槽、释放顺序必须同名同序；漏改一处即导致 `.mir` 不一致或可回收路径泄漏/悬垂。
- fresh 返回证明：`FreshReturnCtx`/`FreshTypeTables` 与自举端 `fresh_*` 系列函数成对；证明不足时保守泄漏，不误放行；`DeclInfo` 的 `fresh_functions`/`fresh_methods`、`MirFnSig`/`MirMethodSig` 的 `fresh` 字段双端顺序一致。
- 新增 `Ty`/`MirTy`/MIR 指令/runtime 符号/ABI 需专项计划；默认切片禁止扩散。
- AST span 取构造返回的 span（如 `parse_if()`），不能取 `cur_span()`，否则 `source_loc` 行号偏移、固定点不一致。
- 自举端 `84_version.tess` 仅由 `build.sh` 生成；`tess.rc` 版本四段需同步。
- 字符串/数组/Map 回收相关修改须符合“宁泄漏不可悬垂”；未列回收边界不得宣称全量回收。
- 修改夹具时同步内嵌 Win64 自检源码；不得放宽黄金值或删负例。

### 7.3 常见改动落点速查

| 改动类型 | Rust 端 | 自举端 |
| --- | --- | --- |
| 新增诊断/错误码 | `check.rs`、`diagnostic.rs` | `70_sema.tess`、`20_diag.tess` |
| 表达式类型/推断 | `check.rs`、`ty.rs` | `60_ty.tess`、`70_sema.tess` |
| 降级/回收/泛型单态化 | `lower.rs` | `110_lower.tess` |
| MIR 文本/校验 | `mir.rs`、`mir/verify.rs` | `100_mir.tess` |
| ABI/寄存器/栈帧 | `backend/x86_64.rs` | `120_target.tess`、`130_asm.tess` |
| 机器码/重定位 | `asm/mod.rs` | `140_encode.tess` |
| 目标文件/归档 | `obj/*.rs` | `150_obj.tess` |
| 链接/PE/ELF 输出 | `link/*.rs` | `90_main.tess` 调用自研 `tess-link`（自举端不重写链接器） |
| CLI/选项 | `cli.rs` | `90_main.tess` |
| cdylib/插件桥接 | `cdylib.rs`、`bridge.rs`、`plugin.rs` | `88_cdylib.tess`、`89_bridge.tess`、`87_plugin.tess` |

---

## 8. 版本与文档同步

### 8.1 版本号事实源

- 唯一事实源：`compiler/Cargo.toml` 的 `version`（当前 `0.5.171`）。
- 四段版本：`0.5.171.0`（用于 Windows VERSIONINFO 与自举端 `84_version.tess`）。
- 打包脚本（deb/MSI）只读 `compiler/Cargo.toml`，不得硬编码版本号。

### 8.2 升版同步清单（六处）

1. `compiler/Cargo.toml` 的 `version`；
2. `compiler/Cargo.lock`（仅 `tessrc` 包版本随 Cargo 变更）；
3. `compiler-tess/build.sh` 经运行重新生成 `compiler-tess/src/84_version.tess`（**禁止手改**，且 `build.sh` 校验版本一致性）；
4. `compiler-tess/resources/tess.rc` 的 `FILEVERSION`/`PRODUCTVERSION`（四段式，如 `0, 5, 171, 0`，共四段，含文件/产品版本字符串）；
5. 双 README（`README.md`/`README.zh-CN.md`）与子 README（`compiler/README.md`、`compiler-tess/README.md`）中的版本/能力描述；
6. `compiler/tests/m23d.rs` 与 `compiler/tests/m23d_windows.rs` 的版本断言，以及语法规范与升级计划（`design/plan/v0.5升级计划.md`）中的核验段/回显。

补充：

- `compiler-tess/src/90_main.tess` 的 CLI usage/version/错误前缀文案需与 `cli.rs` 同步；
- `.gitattributes` 固定 LF 行尾；版本同步后可运行 `git diff --check` 确认无空白/行尾问题；
- 升版后需重新构建资源（`tessrc res` → `--link-object`）并复跑受版本断言影响的测试；
- 纯文档改动**不升版**，只做 `git diff`/`git diff --check` 核验。

### 8.3 文档与代码一致性规则

- 公共接口（语法、类型、CLI、诊断、标准库行为）变化必须同步：
  - `design/grammar/Tess基础语法规范.md`；
  - `README.md` 与 `README.zh-CN.md`（中英手工同步，章节锚点/表格/CLI 表逐行一致，不新增顶级章节、不重排）；
  - 对应子 README（`compiler/README.md`、`compiler-tess/README.md`）；
  - `design/plan/v0.5升级计划.md` 的 §16/§17/§18 待办与完成记录（未完成不勾选，泄漏边界不得写成“已完全回收”）。
- 文档只写已交付行为；未交付（如 PDB、捕获外层变量的 lambda、trait 对象/动态派发、`std::json` 访问器、递归类型环 Map 叶子回收等）必须明确标注为未实现/限制。
- 生成物禁手改：`84_version.tess` 由 `build.sh` 重建；runtime 相关生成物改后运行 `compiler-tess/build.sh` 与 `build-runtime`（或 `--rebuild-runtime`）。
- 历史版本片段 `85_runtime_src.tess` 已删除，不再生成；文档与脚本中不得恢复 `LLVM`/`clang`/`runtime.c`/`as`/`cc` 当前路径描述。

---

## 9. 打包与发布

### 9.1 Linux deb 包

脚本：`deploy/debain/build-deb.sh`（目录名拼写 `debain` 沿用，勿擅改）。

- 前置条件：Linux x86-64（`amd64`）、`dpkg-deb`、已安装 Rust 工具链、预构建 `runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a`（且不旧于 runtime 源码）。
- 流程：
  1. 从 `compiler/Cargo.toml` 读取版本（失败退 2）；
  2. `cargo build --release --locked --bin tessrc --bin tess-link`；
  3. 以 `TESS__TESSRC=<release tessrc>` 调用 `compiler-tess/build.sh` 生成 `tessc`；
  4. 组装 staging：`/usr/bin` wrapper、`/usr/lib/tess/bin` 真实二进制（`tessrc`/`tessc`/`tess-link` 等）、`/usr/lib/tess/runtime`（runtime 源码与归档）；
  5. 校正 mtime（runtime 源文件归零、`libtessrt.a` 最新），`dpkg-deb --root-owner-group --build`；
  6. `trap` 清理临时文件，失败非 0 且不产半成品。
- 产物：`deploy/debain/output/tess-<version>.deb`（`output/` 与 `packages/` 已 gitignore）。
- 安装后 wrapper：未设置 `TESS_RUNTIME_DIR`/`TESS_LINK` 时注入默认 `/usr/lib/tess/runtime`、`/usr/lib/tess/bin/tess-link`；用户显式环境变量优先。
- 已知验证范围：仅 amd64、仅验证解包后 `tessrc`/`tessc --version` 与 hello；未做真实 `dpkg -i` 与其它架构，元数据/权限未复核。

### 9.2 Windows MSI 包

脚本：`deploy/win64/build-msi.ps1`。

- 前置条件：Windows x64、PowerShell 5.1 兼容（脚本注释与输出用 ASCII）、内置 `makecab.exe`、WindowsInstaller COM、`msi.dll` P/Invoke、`msiexec.exe`；不引入 WiX 或网络下载，缺工具/文件显式非 0 退出。
- 参数：`-Configuration Release|Debug`（默认 Release）、`-Output <msi>`、`-SkipBuild`（复用已构建产物）、`-KeepStaging`、`-Manufacturer`（默认 `delly-net`）。
- 流程：`cargo build --release --locked` 构建 `tessrc`/`tess-link`/`tess-res`/`tess-objdump` → 经 `TESS__TESSRC` 调用 `compiler-tess/build.ps1` 生成 `tessc.exe` → 运行 `tessc --diag-digest compiler-tess/src/90_main.tess` 自检 → 组装 staging（五个 exe + runtime/core、runtime/platform、`runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib` + `README.md`/`README.zh-CN.md`/`LICENSE`）→ makecab 生成单 CAB（`MaxDiskSize=0`、LZX）→ 手建 MSI 表（标准动作序列、`_Streams`、SummaryInformation、确定性 GUID + 固定 UpgradeCode + `RemoveExistingProducts` UI）→ `msiexec /a` 校验。
- 产物：`deploy/win64/output/tess-<version>-x64.msi`；staging 在 `deploy/win64/packages/staging`（`-KeepStaging` 可保留）；`output/` 与 `packages/` 均不入库。
- 安装模式：
  - 默认每用户：`ALLUSERS=2` + `MSIINSTALLPERUSER=1`，安装到 `%LOCALAPPDATA%\Programs\Tess`（无需管理员）；
  - 每机器：`ALLUSERS=1`（或 `MSIINSTALLPERUSER=""`），安装到 `Program Files\Tess`（需管理员）。
- 安装内容与运行环境：写入 `TESS_RUNTIME_DIR`、`TESS_LINK`、`TESS_RUNTIME_ARCHIVE`；`PATH` 追加 `[~];[INSTALLDIR]` 并在卸载时恢复/移除；不残留 `HKCU Software\Tess` 等。
- 安装后依赖关系：runtime 解析 `TESS_RUNTIME_DIR` → 可执行同级 `runtime/`；`tessc` 需 `TESS_LINK` 与 `TESS_RUNTIME_ARCHIVE`/`TESS_RUNTIME_DIR`；安装根须与 `runtime/` 同级；`tessrc` 进程内链接无需 `tess-link`。
- 归档时间戳约定：runtime 源 2000-01-01、`tessrt.lib` 2000-01-02，避免只读安装目录触发归档重建。
- 已知验证范围：仅 Windows x64；每机器全流程需管理员会话；纯打包不升版、不改生成物。

### 9.3 发布前检查

- 版本同步六处全部核对一致；`tessrc --version` 与 `tessc --version` 输出一致（四段式）。
- 两份安装包脚本在对应宿主上完整跑通，且产物版本号与文件名一致。
- 不提交任何产物/归档到 git；`git status` 干净仅含预期源码/文档变更。

---

## 10. 内存模型与回收边界

### 10.1 基本模型

- **String**：ARC 引用计数 + 值语义，拥有值作用域内 retain/release；immortal 字符串有特殊处理。
- **数组**：16 字节外壳 `TessArray { len, data }` + 引用计数缓冲；写时复制（`push`/`set`/`sort`/下标赋值前 `ensure_unique`）；`[String]` 缓冲归零时逐元素释放字符串。
- **Map**：运行期对象带引用计数（头 40B，rc 偏移 32），插入序稳定；键/值字符串随插入/替换/删除 retain/release。
- **对象块**：结构体/枚举/`Option`/`Result` 对象本体，新构造且未逃逸时可在作用域退出/重赋值/`break`/`continue` 回收。
- **嵌套对象/数组外壳**：按所有权槽表（`nested_*` 数组、Map 快照、对象槽）精确跟踪，逃逸按槽/按路径前缀移除；无法精确解析时回退保守泄漏。

### 10.2 fresh 返回证明

- 对同模块非泛型函数、具体 `impl` 方法、trait 默认方法、泛型函数/方法/impl 级泛型方法、接收者形态（字段/下标/调用结果/载荷提取/循环与模式绑定/运算符/字面量/类型转换/模块限定调用等）逐步扩展的不动点证明：返回值若为新构造对象或转发已证明 fresh 的调用，则所有权转移给调用方，调用方按作用域回收对象本体。
- 证明不足（返回别名、未证明调用、泛型类型参数、非 fresh `?`、`unsafe` 阻断、重赋值/遮蔽污染等）一律保守：保持泄漏安全，不释放。
- 相关表：`DeclInfo.fresh_functions`/`fresh_methods`、`MirFnSig`/`MirMethodSig` 的 `fresh`、`FreshReturnCtx`/`FreshTypeTables`（`fresh_functions`/`fresh_methods`/`fresh_generic_functions`/`fresh_generic_methods`/`impl_generic_methods`）；自举端同名同序镜像。

### 10.3 明确保留（不回收/泄漏安全）的边界

- 自引用/递归类型环、递归环中的 Map 叶子；
- `std::json` 节点及其解码字符串、`[String]` 的缓冲按进程生命周期保留；
- `Call`/方法结果中未证明 fresh 的对象本体、未证明返回别名；
- lambda 参数外壳（不克隆、不释放）；
- 列表未覆盖的更深深嵌套/嵌套数组内层缓冲等（以 `design/plan/v0.5升级计划.md` §18 待办与代码注释为准）；
- 部分容器投影/借用/非 fresh 接收者的数组外壳与临时值按保守路径保留。

**总原则**：宁可泄漏，不可悬垂；只释放“已拥有且可证明不会仍被引用”的值；未明确列入回收清单的路径不得对外宣称已全量回收。MIR 后端不做 ARC 插入以外的通用优化，回收依赖降级阶段的显式释放点。

---

## 11. 排障与常见问题

### 11.1 构建与自举

| 现象 | 原因与处理 |
| --- | --- |
| `tessrc not found: ...` | `compiler-tess/build.sh`/`build.ps1` 未找到参考编译器：先在 `compiler/` 执行 `cargo build`，或设置 `TESS__TESSRC` 指向已构建的 `tessrc[.exe]` |
| 自举端构建时找不到 `tess-link` / runtime 归档 | 构建 `tessc` 或其产物需要 `TESS_LINK`、`TESS_RUNTIME_ARCHIVE`（Linux `prebuilt/x86_64-unknown-linux-gnu/libtessrt.a`、Windows `prebuilt/x86_64-pc-windows-msvc/tessrt.lib`），或 `TESS_RUNTIME_DIR` 布局正确 |
| 版本号不一致导致 m22l/m23d 失败 | 升版后重新运行 `build.sh` 生成 `84_version.tess`，同步 `tess.rc` 四段并重建资源/`tessc`；不要手改 `84_version.tess` |
| Windows 下缺少资源相关报错 | `build.ps1` 默认嵌入 `resources/tess.rc` 与 `design/icon/tess.ico`；排查路径或加 `-NoResources` 做最小构建（确认不是代码问题） |
| Windows 上 `84_version.tess` 未更新 | `build.ps1` 不会重生成它；需由 `build.sh`（Git Bash/WSL/Linux）重新生成，或在正确版本上重新产出后再构建 |
| `--link-arg` 报 `E4020` | 自研链接器不再接受原始链接参数；额外目标文件改用 `--link-object`（可重复），例如 `tessrc res` 产出的 `.rsrc` 对象 |
| 回退相关旧环境变量无效 | `TESS_AS`/`TESS_CC`/`TESS_CLANG`/旧 `--emit-llvm`/`--llvm-only` 已移除或明文失败（退出 2）；不要试图恢复 clang/as/cc 回退 |
| 大规模重构后需要全仓库替换 | 按区域替换（如 CLI 文案、Cargo 包名、`CARGO_BIN_EXE_*`、脚本路径），禁用全仓库无差别 `sed`；改后检索旧名并 `git diff --check` |

### 11.2 测试与内存

| 现象 | 原因与处理 |
| --- | --- |
| m23c/m23d/stage/自举测试 OOM 或超时 | 8 GiB 环境必须单线程：`cargo test --no-fail-fast -- --test-threads=1`；关闭并发自举进程；确认 `memguard.rs` 预算未被修改 |
| m23d 5 项因内存门槛失败（约 1.6 GiB 可用 < 4 GiB） | 并非真实回归，属宿主内存限制；`stage1→2→3` 需可用内存 × 0.8 ≥ 4 GiB，`verify.ps1` 需 ≥ 6144 MiB；如实记录 skipped，不勾选、不记通过、不放宽门槛 |
| Windows 上某些测试 0 tests | 这些是 Linux-only 用例（如 `m23d.rs`），Windows 宿主不会替代 Linux 验收；需在 Linux x86-64 宿主复跑并记录证据 |
| 行尾/空白导致黄金文件不匹配 | 仓库用 `.gitattributes` 固定 LF；检查本地 CRLF 转换；必要时 `git add --renormalize .` 后重新核对（但不要放宽黄金值） |
| 自举源码改动后定向单测通过但后续全量失败 | 自举改动（如 `90_main.tess`）需重跑 `m23d_windows` 固定点与双端对拍，不能只跑定向单测 |
| Windows `TMP`/`TEMP` 含非 ASCII 路径导致奇怪失败 | 将 `TMP`/`TEMP` 指向仓库内或纯 ASCII 临时目录后重试 |
| `bench::performance_gate` 不运行 | 默认 `#[ignore]`，需 `--ignored` 且本地有基线文件 `compiler/target/bench-baseline.txt`（不入库） |

### 11.3 DAP 与调试

- `tessrc dap` / `tessc dap` 依赖 `lldb-dap`：优先 `TESS_LLDB_DAP`，否则 `PATH`；缺失时命令退 2，测试打印 `skipping`。验证 DAP 修复时需确认验证输出不含 `skipping`，且实际会话完成 `initialize → launch → setBreakpoints → configurationDone → stopped → stackTrace` 并退出 0。
- DAP 参数改写严格作用于 `launch` 配置的 `arguments` 内 `program`/`args`/`launchCommands`。
- 自举端 Windows `--debug` 仍报 `E4020`；Windows `--debug` 仅参考端支持（PE 内嵌 DWARF 4，无 PDB）；DAP 握手成功不等于自举 Windows 调试已支持。

### 11.4 诊断定位技巧

```bash
# JSON 诊断（机读）
cargo run --bin tessrc -- check --diagnostics=json <file-or-dir>
# 只到语法阶段（避免语义/类型干扰）
cargo run --bin tessrc -- check --syntax-only <file-or-dir>
# 输出中间产物并停在该阶段
cargo run --bin tessrc -- build --emit-mir --no-link -o /tmp/out <file.tess>
cargo run --bin tessrc -- build --emit-asm --no-link -o /tmp/out <file.tess>
cargo run --bin tessrc -- build --emit-obj --no-link -o /tmp/out <file.tess>
# 只读查看目标文件
cargo run --bin tess-objdump -- <file.o>
# 自举端诊断摘要（构建脚本自检用）
compiler-tess/build/tessc --diag-digest compiler-tess/src/90_main.tess
```

常见错误码速查：

| 错误码 | 常见原因 |
| --- | --- |
| `E2001` | 缺少 `;` |
| `E3001` | 未定义标识符/变体/成员、未知模块成员（如误用未注册的 std 调用） |
| `E3005` | 标准库或模块成员缺失（含 `import std::<name>;` 未解析、非 `pub`） |
| `E3009` | 多个标准库根同时命中同一模块 |
| `E4003` | 类型推导不唯一（典型：未标注的 `let m = Map::new();` 接收者推断） |
| `E4006` | 方法不存在（如未支持的内置方法/接收者类型） |
| `E4008` | 运算/转换/代码生成不支持（未交付语言构造、失败闭合） |
| `E4020` | 目标/链接选项/平台未支持（如自举 Windows `--debug`、`--link-arg`、非支持的 target、`build-runtime` 非 Linux 目标） |
| `E5001` / `E5002` / `E5003` | 借用冲突 / 不可变位置写入 / 引用出现在非参数位置 |
| `E6001` | `match` 未穷尽 |
| `R1001` / `R1002` / `R1003` | 溢出或非法收窄转换 / 数组越界 / panic 或除零 |

---

## 12. 附录：常用命令速查

```bash
# ── Rust 参考端 ──────────────────────────────────────────────
cd compiler
cargo build
cargo test --no-fail-fast -- --test-threads=1
cargo run --bin tessrc -- check tests/fixtures/types/ok
cargo run --bin tessrc -- check --diagnostics=json <path>
cargo run --bin tessrc -- run ../demo/hello/hello.tess
cargo run --bin tessrc -- test tests/fixtures/test/ok.tess
cargo run --bin tessrc -- fmt --check tests/fixtures/fmt/messy.expected.tess
cargo run --bin tessrc -- build --debug --emit-asm -o hello ../demo/hello/hello.tess
cargo run --bin tessrc -- abi verify dist/math/math.tessabi.json --library dist/math/math.so

# ── 自举端（Linux）──────────────────────────────────────────
compiler-tess/build.sh
compiler-tess/verify.sh
compiler-tess/verify_v04.sh
bash compiler-tess/verify_stage2.sh
TESS_LINK=$PWD/compiler/target/debug/tess-link \
TESS_RUNTIME_ARCHIVE=$PWD/runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a \
  compiler-tess/build/tessc --version

# ── 自举端（Windows PowerShell）─────────────────────────────
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\build.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess\verify.ps1
# 固定点 / Windows 自检相关测试（串行）
cargo test --test m23d_windows -- --test-threads=1

# ── 打包 ─────────────────────────────────────────────────────
bash deploy/debain/build-deb.sh
powershell -NoProfile -ExecutionPolicy Bypass -File deploy\win64\build-msi.ps1
```

---

## 13. 参考文档索引

| 文档 | 路径 | 用途 |
| --- | --- | --- |
| 根 README（中文） | `README.zh-CN.md` | 语言特性、快速开始、CLI、能力总览、贡献入口 |
| 根 README（英文） | `README.md` | 与中文 README 手工同步 |
| 语言规范 | `design/grammar/Tess基础语法规范.md` | 词法、语法、类型系统、内存模型、诊断与标准库的最终语义事实源 |
| 参考编译器说明 | `compiler/README.md` | 构建、CLI、目录结构、测试、v0.3/v0.4 说明 |
| 自举编译器说明 | `compiler-tess/README.md` | 自举能力、切片记录、限制与验收 |
| v0.5 升级计划 | `design/plan/v0.5升级计划.md` | MIR、后端、链接器、runtime、M23/M24 里程碑与 §16–§18 待办/完成回显 |
| C ABI 示例 | `demo/clib/README.md` | cdylib 导出与 Rust/Python/C# 消费端构建说明 |
| Windows 打包脚本 | `deploy/win64/build-msi.ps1` | MSI 构建流程与安装模式说明（脚本头注释） |
| Linux 打包脚本 | `deploy/debain/build-deb.sh` | deb 构建流程与安装布局（脚本头注释） |

---

*本手册由项目仓库事实整理，版本 v0.5.171；后续版本请以 `compiler/Cargo.toml` 为准并随版本同步更新。*
