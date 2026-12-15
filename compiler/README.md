# tessc — Tess 编译器（M0–M22S：前端、语义、MIR + x86-64 后端、目标文件、runtime 先行切片、ELF 静态/动态链接器（含 lazy binding）、Linux/Windows 共享库与 cdylib、Windows PE/COFF 链接、DLL 与 x64 运行链路（含文件系统与进程）、静态 ELF/PE ABI 校验、测试运行器、DWARF 调试信息、工具链、自举、v0.3 动态库与 L2 插件、v0.4 文件引入）

Tess 语言规范（[`../design/grammar/Tess基础语法规范.md`](../design/grammar/Tess基础语法规范.md)）的 Rust 参考实现。当前完成 **M0 前端骨架**、**M1 语义检查**、**M2 原生代码生成**、**M3 完整语言（含最小标准库与 `tess test`）**、**M4 工具链** 与 **M5 性能与前端自举**：

- 词法分析：完整覆盖规范 §3（嵌套块注释、文档注释、进制/下划线/后缀数字、原始字符串、转义、Unicode 字符）。
- 语法分析：递归下降 + 优先级爬升，覆盖规范 §4 的全部 EBNF。
- AST：结构对齐规范，供语义检查与代码生成复用。
- **名称解析（E3xxx）**：变量/参数/常量/函数/结构体/枚举/trait/模块别名解析，重复定义检测。
- **HM 类型推导与类型检查（E4xxx）**：类型变量 + 合一 + 发生检查；整数字面量按上下文定型；泛型实参推导；空数组、`none` 等无信息表达式必须由上下文定型，否则报 E4003。
- **泛型与 trait 约束**：单态化前的类型检查、`where`/内联约束合并、trait 方法在泛型参数上的解析、trait 实现查找。
- **match 穷尽性（E6001）**：枚举、`Option`、`Result`、`Bool` 与兜底分支检查。
- **可变性与借用（E5xxx）**：赋值目标可变性、`&var` 借用合法性、同一调用内的可变借用冲突、引用类型仅限函数参数。
- 结构化诊断：E1xxx（词法）/ E2xxx（语法）/ E3xxx–E6xxx（语义），1-based 行列 span，人类可读与 JSON Lines（§7.3）两种输出。
- **M2/M19 原生代码生成**：AST 先降级为目标无关 MIR，再由自研 x86-64 System V 汇编后端生成 AT&T 汇编。M22D 起默认 `build`/`run`/`test` 由自研汇编器编码为 ELF64 目标文件，再用自研链接器 `tess-link` 与 Tess runtime `libtessrt.a` 链接为原生可执行文件（Linux x86-64），不再调用 `as`/`cc`/`runtime.c`；M22E 起 `--debug` 由自研路径生成 DWARF 4 与 `.eh_frame`，`tess dap` 也不再依赖 `as`+`cc`，仅显式 `--link-arg` 仍走过渡路径并报 `E4020`。Rust 编译器不再依赖 LLVM、`inkwell`、`llvm-sys` 或 `clang`。
  - 支持：`Int8/16/32/64`、`UInt8/16/32/64`（`Int` 默认 `Int64`）、`Bool`、`String`、函数（含递归）、`let`/`var`、赋值与复合赋值、`if`/`else if`/`else`、`while`、`break`/`continue`、`return`、算术（带溢出/除零检查）、比较、短路逻辑、数值 `as` 转换（含有无符号互转，收窄越界 panic）；整数字面量按目标类型范围校验。
  - 内置：`print`/`eprint`/`eprintln`/`format`/`panic`/`assert`；String 方法 `len`/`contains`/`starts_with`/`ends_with`/`trim`/`to_upper`/`to_lower`/`to_string`；M5 增加 `String + String` 拼接与 `chars()`。
  - 运行时：`String` 采用 ARC 引用计数 + 值语义；编译器在作用域退出、重赋值、`return`/`break`/`continue` 处插入 retain/release。
  - `tessc build` 产出原生可执行文件，`tessc run` 构建后运行并透传退出码；`tess` 为同一实现的别名。
- **M18 目标无关 MIR（v0.5 初始切片）**：新增 `mir`（`MirTy`、基本块、SSA 虚拟寄存器、终结符与确定性 `.mir` 文本）、`mir::verify`（定义支配、基本块终结、跳转目标、操作数类型与调用签名）与 `lower`（AST→MIR）。`tessc build --emit-mir` 先写 `<output>.mir` 再继续既有流程；`--no-link` 在最高请求产物处停止。
  - 降级覆盖：非泛型函数与 impl 方法、标量/`String`/数组/结构体/枚举、`let`/`var`/赋值/复合赋值、`if`/`while`/`for`（区间与数组）、`match`（字面量、`none`、变体与单载荷绑定）、字段/索引、一元/二元运算、`as` 转换、数组/结构体字面量、引用 `&x`。
  - 泛型自由函数按调用点实参类型推断并单态化（`tess_fn_<name>__<sanitized args>`，程序级去重、深度优先前序追加），trait 方法按具体 `impl` 静态派发；`?` 传播与非捕获闭包已支持。尚未覆盖：捕获外层变量的闭包、泛型 `impl` 方法与泛型 trait 默认方法（报 `E4008`，不做静默降级）。
  - M19 已实现自研 x86-64 汇编后端并接入默认 `build`/`run`（Linux x86-64）；M20 已实现自研汇编器与 ELF64/COFF x64 目标文件写入/读取，M21A 已实现 unsafe 内存内建、归档库与首个 Tess runtime 模块，M21B 已实现 mmap 分配器、字符串与标量格式化模块，M21C 已实现数组 COW 缓冲与浮点格式化模块，M21D 已实现 panic/io/path 模块，M21E 已实现文件系统与命令行模块并把进程参数传入 `main`，M21F 已实现 process 模块与 `--rebuild-runtime`，M21G 已实现 FFI 边界模块（错误记录/array 收编/Result 构造与 16 字节 ABI 视图），M21H 已实现 FFI 边界守卫（panic 接线、`ffi_guard.o` 按需拉取的 longjmp thunk），M21I 已实现 plugin 模块（`plugin.tess`、`plugin_os.s` 与 SHA-256），M22A 已实现 Linux ELF64 自研静态链接器与 `_start` 启动垫片，M22B 已实现 libc 动态导入（`PT_INTERP`/`PT_DYNAMIC`/PLT/GOT，见下），M22C 已在 MIR 后端恢复 `tess test`（test 块降级与测试分发包装），M22D 已把默认 `build`/`run`/`test` 切换到自研汇编器 + `tess-link` + `libtessrt.a`，M22E 已由自研路径生成 DWARF 4 行表/函数信息与 `.eh_frame` 并让 `tess dap` 摆脱 `as`+`cc`，M22F 已支持 `tess-link --shared` 输出 Linux `ET_DYN` 共享库（导出表、`R_X86_64_RELATIVE` 与 libc 动态导入），M22G 已实现 Linux cdylib 代码生成（MIR C ABI 导出包装、`tess_abi_version`/`tess_abi_info`、libc `setjmp` panic 边界与 `tess-link --shared` 链接），M22H 已用 MIR 桥接替代编译器生成的 C 桥接（dynamic 经 `tess_plugin_open`/`tess_plugin_symbol` + 间接调用，static 直调插件内部符号并安装 `setjmp` 守卫），宿主构建不再生成 C 源码，M22I 已让 `abi verify --library` 直接读取 ELF 共享库导出表与内嵌 ABI 清单（不执行库、不依赖 C 编译器），M22J 已支持 `tess-link`/`tessc link --target x86_64-pc-windows-msvc` 把 COFF x64 对象/归档链接为 PE32+ 可执行文件，M22K 已支持 `tess-link --shared` 输出 PE32+ DLL（`IMAGE_FILE_DLL`、`.edata` 名称排序导出表、可选入口），M22L 已实现自研 `tess-res` 资源编译器（`tessc res`/`tess-res`）并在 PE 链接器中合并 `.rsrc` 与资源数据目录，M22M 已在汇编后端补齐 Win64 ABI，并用 Tess runtime + kernel32 平台垫片（`runtime/platform/windows/{shim,start}.s`）与 `runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib` 打通 Windows x64 默认 `build`/`run`/`test`（最小 Tess 程序可在 Windows 宿主构建运行），M22N 新增 PE32+ 只读解析器（`obj/pe.rs`），`abi verify --library` 可静态读取 Windows DLL 导出表与内嵌 ABI 清单，M22O 补齐 Windows x64 文件系统运行时并把 `std::fs` 接入 MIR 降级，M22P 补齐 Windows x64 进程运行时（`CreatePipe`/`CreateProcessW`/`PeekNamedPipe`/`WaitForSingleObject`/`GetExitCodeProcess`）并把 `std::process` 接入 MIR 降级，M22Q 实现 Windows x64 cdylib 代码生成（Win64 视图按引用、隐藏 sret 视图返回、无 CRT `setjmp`/`longjmp` panic 边界与 `tess-link --shared` DLL）；M22R 已交付 Windows x64 plugin 运行时与桥接；M22S 已交付 Linux ELF lazy binding（动态可执行文件与 `--shared` 共享库改用 PLT0 + 逐导入惰性桩，移除 `DF_BIND_NOW`/`DT_BIND_NOW`/`DT_FLAGS_1`）；M22T 已交付 Windows x64 DWARF 调试信息（PE 直接携带 `.debug_*`，`/offset` 长节名 + 尾部 COFF 字符串表，`--debug` 在 Windows x64 可用，不生成 PDB）；M22U 已交付 Windows x64 控制台输出（`GetConsoleMode` 检测 + UTF-8→UTF-16 + `WriteConsoleW`，纯 ASCII 与重定向句柄保持 `WriteFile`）；M22V 已交付局部变量 DWARF（`DW_TAG_formal_parameter`/`DW_TAG_variable`、`DW_OP_fbreg` 帧位置、基础/指针类型 DIE，ELF 与 PE 共用）；M22W 已交付局部变量作用域区间（嵌套词法作用域 `.debug_loc` 位置列表，ELF 与 PE 共用）；M23A 已交付自举端 MIR 镜像第一切片：`compiler-tess/src/100_mir.tess`（MIR 数据模型、确定性 `.mir` 打印与重复定义/分支目标/SSA 使用校验）与 `110_lower.tess`（标量/控制流核心 AST→MIR 降级、`build --emit-mir`/`--no-link`），`tests/m23a.rs` 在空 `PATH` 下构建自检驱动并对 hello 与函数/循环/if/call 两例做逐字节对拍，且验证 `compiler-tess` 全模块图可降级为 MIR；M23B 第一切片已交付自举端汇编发射：`compiler-tess/src/120_target.tess`（目标/ABI/布局表）与 `130_asm.tess`（栈槽式指令选择、参数寄存器分配与 AT&T 汇编打印），`build --emit-asm --no-link` 在 Linux x86-64 SysV 与 M23A 子集内与参考后端逐字节一致（`tests/m23b.rs`），未支持指令 `E4008`、`--debug` 与非 msvc Windows 目标 `E4020` 失败闭合；M23B 第二切片已交付自举端编码器与 ELF64 目标文件：`compiler-tess/src/140_encode.tess`（AT&T 子集解析、两遍布局、x86-64 编码与重定位）与 `150_obj.tess`（`ET_REL` 写入），`build --emit-obj --no-link` 的 hello/arith 目标文件与参考实现逐字节一致，未支持指令/操作数组合 `E4020` 失败闭合，并新增 `std::fs::write_bytes(path, [UInt8])` 供二进制落盘；M23B 第三切片已交付自举端 Win64 汇编发射：`120_target.tess` 补齐 `AbiWin64`（参数寄存器、32 字节影子空间、栈参数偏移 48、`rdi`/`rsi` 保存标记），`130_asm.tess` 镜像保存区/序言尾声/调用帧/`main` 帧，`--emit-asm --no-link` 在 `x86_64-pc-windows-msvc` 下 hello/arith 与参考后端逐字节一致且 Linux SysV 字节不变；M23B 第四切片已交付自举端 Win64 COFF 目标文件：`150_obj.tess` 镜像 `obj/coff.rs`（`.rdata` 改名、合成 `.pdata`/`.xdata` 展开表、COFF 符号/重定位/字符串表布局），`140_encode.tess` 记录函数 `stack_size`/`prologue_size`，`--emit-obj --no-link` 在 Windows 宿主产出 `.obj`，hello/arith 与参考端逐字节一致（`tests/m23b.rs`），两遍输出一致且 Linux ELF64 字节不变；M22 其余项（仅 PDB）尚未实现；M22X 已交付 Windows 结构化异常表（`.pdata`/`.xdata`）静态校验与 `UNWIND_INFO` 编码修正；M23C 第一切片已交付 `std::cli`/`std::path`/`std::string` 字节函数/`std::dynlib` 的 MIR 运行时映射与 `runtime/core/dynlib.tess`，`tessc` 可全量构建 `compiler-tess` 且自检零诊断，自举端 `build`/`run` 已接入自研目标文件 + `tess-link` + runtime 归档；M23C 第二切片已交付自举端 `test` 模式（`test` 块降级为 `tess_test_<index>`、`assert` 内建失败经 `tess_panic` 退出非零、按 `argv[1]` 分派的测试包装与 Rust M22C 在 SysV/Win64 逐字节一致，自举 `tess test` 的 TAP 输出与退出码同 `tessc test`，`tests/m23c.rs` 覆盖）；M23C 第三切片已交付自举端 unsafe 内建与 runtime 重建：`70_sema.tess` 注册 10 个 M21A 内存内建并只在 `unsafe` 块内放行（块外 `E4008`），`110_lower.tess` 将其降级为 `Load`/`Store`/`MemCopy`/`MemMove`/`MemSet`、支持 `EUnsafe` 块并新增 Decimal `Float64` 字面量的 IEEE-754 位模式整数转换，`130_asm.tess` 新增无 `main` 的 `emit_module` 与内存内建指令序列；自举 `build-runtime` 按与 `tessc` 相同的 13 个 core 模块与 extern 表面表，经 `lower_program_with_externs`/`runtime_rewrite`、`150_obj.tess` 的 ELF64 符号读取与确定性 GNU `ar` 写入产出 `libtessrt.a`（Linux x86-64 两次构建逐字节一致、17 个成员可解析，链接运行与浮点格式化正确，Windows 目标显式 `E4020`）。M23C 第四切片已交付基础语料子集：`110_lower.tess` 新增 `format` 模板拆分与逐段拼接（按实参类型调用 `tess_*_to_str` 并用 `tess_str_concat` 拼接）、range 形式 `for` 与字符字面量（简单转义）降级，`130_asm.tess` 的字符常量改为最小十六进制宽度；`run/m7/basics.tess` 的 `.mir`/`.s` 与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `5 13`（`tests/m23c.rs`）。M23C 第五切片已交付数组语料子集：`110_lower.tess` 新增数组字面量（标注/推断）、未标注 `[v; N]` 重复、下标读取、`.len()`/`.is_empty()` 与 `for (x in arr)` 降级，`130_asm.tess` 新增 `array_new`/`array_len`/`array_get` 发射与 Win64 影子空间；SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `80 3 true b 10`（`tests/m23c.rs` 覆盖 MIR/汇编对拍、端到端运行、负例与两遍确定性），下标赋值与数组方法仍 `E4008`。M23C 第六切片已交付结构体语料子集：`110_lower.tess` 新增结构体符号表与结构体字面量（声明顺序、默认字段回退）、字段读取、字段赋值降级，`130_asm.tess` 新增 `struct_new`/`field_get`/`field_set`/`ptr_offset` 发射，SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `3 4 5 7 9`。M23C 第七切片已交付枚举与 `match` 语料子集：`110_lower.tess` 新增非泛型枚举符号表（`MirEnumInfo`/`MirEnumVariant`、`collect_enums`、`find_enum`/`enum_variant_index`/`enum_payload_types`）与 `ptr<enum<Name>>` 类型解析，单元变体与 `Type::Variant(args)` 构造、`match` 变体模式（简单载荷绑定）、通配/`default` 与字面量模式按参考端块/临时/槽位顺序降级；`130_asm.tess` 新增 `enum_new`/`enum_tag`/`enum_payload` 发射并登记结果类型，SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `5 23 0 7`，泛型枚举与嵌套变体模式 `E4008` 失败闭合（`tests/m23c.rs`）。M23C 已推进至第二十八切片（内置 `Option`/`Result`、数组方法与下标赋值、String/std 调用、泛型枚举、`impl` 方法与引用接收者、数组 `get`、Int64 最小值字面量、嵌套 `match` 载荷模式、`Float32` 字面量、`Int ↔ Char` 显式转换、非捕获 lambda、最小推断式泛型单态化与 `std::vec` 模块限定调用等），其余 `std::map` 调用尚未实现；M23D 第一切片（0.5.62）已交付 stage1→stage2→stage3 逐字节固定点与 run 语料基线（0.5.67 起为 43 个可构建、0 个已知缺口；`tests/m23d.rs`、`compiler-tess/verify_stage2.sh`）。
- **M20 自研汇编器与目标文件**：新增 `asm`（解析 M19 发射的 AT&T 子集并编码 x86-64 机器码，两级布局，同节本地标签直接解析）、`obj`（共享对象模型 + ELF64 `ET_REL` 与 COFF x64 写入/读取）、`bin/tess-objdump`（不依赖 binutils 打印节区/符号/重定位）。`tessc build --emit-obj [--no-link]` 产出 `.o`/`.obj`；COFF 输出为每个函数合成 `.pdata`/`.xdata` 最小 unwind 信息。目标文件确定性：两遍构建逐字节一致。
  - 验证边界：ELF 产物在 Linux 上由自研链接器 `tess-link` 链接并运行（M22D；此前用系统 `cc` 验证）；M22J 起 COFF 对象/归档可由自研 PE 链接器产出 PE32+ 可执行文件，最小 `kernel32` 程序已在 Windows x86-64 宿主运行；M22K 起 `--shared` 可产出带 `.edata` 导出表的 DLL（结构由测试校验），M22L 起 `tessc res` 把资源脚本编译为 COFF `.rsrc` 对象并由 PE 链接器合并；M22M 起完整的最小 Tess 程序（字符串/数组/结构体/枚举/浮点/递归/panic/`tess test`）已在 Windows x86-64 宿主构建运行，M22O 起 `std::fs`、M22P 起 `std::process` 亦可在 Windows 使用；`plugin` 模块自 M22R 起可在 Windows 使用；M22T 起 Windows `--debug` 构建在 PE 中携带 DWARF 4 调试节（不生成 PDB，回溯仍用 `.pdata`/`.xdata`）；M22N 起 `abi verify --library` 可静态读取 PE32+ DLL 的 `.edata` 导出目录与 `.rdata`/`.data` 内嵌清单（不加载映像）；M22Q 起 `tessc build --lib` 在 Windows x64 产出 PE32+ DLL，并已由 `LoadLibraryW`/`GetProcAddress` 端到端调用验证；M22X 起读取 PE 映像会静态校验 `.pdata`/`.xdata` 结构化异常表，结构不合法即失败闭合。
- **M22A 自研 ELF64 静态链接器（0.5.3）**：新增 `link`（读取 ELF64 `ET_REL` 与 GNU `ar`，全局符号解析、按需拉取归档成员、`Pc32`/`Plt32`/`Abs64`/`Abs32` 重定位、静态 `ET_EXEC` 与 `PT_LOAD`/`PT_GNU_STACK` 写出）、`bin/tess-link` 与 `tessc link`（`--entry`、`--print-map`）；`obj::archive::read_archive` 回读归档；`asm` 新增 `syscall` 编码；`runtime/platform/linux/start.s` 提供 `_start`（`tess_set_args` 自 M21E 起位于 shim.s；`tess_exit` 自 M22D 起由 `cli.o` 提供），`build-runtime` 将其作为 `start.o` 编入 `libtessrt.a`。验收：`--emit-obj --no-link` + `build-runtime` + `link` 不经 `cc`/`ld` 产出可运行可执行文件，两遍逐字节一致。
  - `tessc link [-o <out>] [--entry <symbol>] [--shared] [--export <symbol>]... [--print-map] <object-or-archive>...` 使用自研链接器；Linux x86-64 支持静态、M22B libc 动态导入与 M22F `--shared` 共享库，Windows x64 支持 M22J PE32+ 可执行文件与 M22K `--shared` DLL；交叉目标报 `E4020`；M22D 起默认 `build`/`run` 改走此路径。
- **M22B libc 动态导入（0.5.12）**：`link` 把未定义符号中的 runtime libc 依赖（`dlopen`/`dlsym`/`dlerror`/`dlclose`/`longjmp`）解析为动态导入，生成头部 `PT_LOAD`（映射 ELF/程序头供 `AT_PHDR`）、`PT_INTERP`（`/lib64/ld-linux-x86-64.so.2`）、`PT_DYNAMIC`、`DT_NEEDED=libc.so.6`、SysV `.hash`、`.dynsym`/`.dynstr`、`.rela.plt`（`R_X86_64_JUMP_SLOT`）与（M22S 起）惰性 PLT0 + 每导入 16 字节桩；仅允许调用点（`Plt32`/`Pc32`）引用动态符号，数据类重定位明确报错，白名单外的未定义符号仍按 `undefined symbol` 失败闭合。纯程序保持 M22A 静态镜像，不含 `.interp`/`DT_NEEDED`。验收：`dlerror`、`dlopen("libc.so.6")` 与引用 `plugin_os.o` 的 runtime 插件加载对象均可经 `tessc link` 链接运行，动态产物两遍逐字节一致。
- **M22C 恢复 `tess test`（0.5.13）**：根模块 `test` 块按源码顺序降级为 `tess_test_<index>`（Unit、无参数、非导出）；后端为测试模式生成专用 `main(i32 argc, char **argv)` 包装——先保存 `edi/rsi`，调用 `tess_set_args`、可选 `tess_set_json_errors`，`tess_test_index` 读取 `argv[1]`，按序号 `cmp`/`je` 调用对应用例后退出 0，缺失/越界序号退出 2；M22C 时 `codegen::build_test_executable_with` 复用 MIR→AT&T→`as`→`cc` + `runtime.c` 路径；M22D 起同一测试路径切换到自研汇编器 + `tess-link` + `libtessrt.a`。普通 `build`/`run` 跳过 test 块。验收：`fixtures/test/ok.tess` 退出 0、TAP 1..2；`fail.tess` 第 2 例 not ok 且第 3 例继续执行、退出 1；`--format=json` 计数正确；未知/缺失用例序号退出 2；`m15::imported_tests_are_not_run` 由失败转通过。
  - 已声明边界：MIR 后端仍不发射 `tess_frame_push`，测试 panic 的帧列表不含测试描述；M22D 起测试执行已走 `tess-link`。
- **M22D 默认自研链接（0.5.14）**：Linux x86-64 的默认 `build`/`run`/`test` 切换到「自研汇编器 + `tessc link` + `runtime/prebuilt/<triple>/libtessrt.a`」，不再调用 `as`/`cc` 或编译 `runtime.c`。`codegen::CodegenOptions::runtime_archive` 驱动 `asm::assemble` → `obj` → `link::link`（入口 `_start`）；CLI 自动定位 runtime 源树（`TESS_RUNTIME_DIR` 或仓库布局），按源码 mtime 增量重建归档并原子安装（静默），`--rebuild-runtime` 强制重建。runtime 补齐 `tess_print`/`tess_eprint`/`tess_eprintln`（raw `write(2)`）与 `tess_str_split`/`tess_str_chars`（复用 `tess_array_buf_new`，`[String]` 载荷按 is_string=1 释放）；`start.s` 不再定义 `tess_exit`，改由 `cli.o` 提供以消除重复符号。`--link-arg` 在自研路径报 `E4020`。M22E 起 `tess dap` 也走自研路径并生成 DWARF。验收：`PATH` 为空且 `TESS_AS`/`TESS_CC` 指向不存在路径时 `build`/`run`/`test` 仍成功；两遍构建逐字节一致；纯程序为静态 ELF（无 `PT_INTERP`）；`tests/m22d.rs` 覆盖上述行为。
- **M22E 自研 DWARF 与 `.eh_frame`（0.5.15）**：`--debug` 降级时为每条语句发射 MIR `source_loc`，后端写成 `.file`/`.loc`，自研汇编器解析为节内偏移；新增 `compiler/src/debug.rs` 生成 DWARF 4 `.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` 与最小 `.eh_frame`（每函数一条 FDE，`rbp` 帧规则、返回地址 `cfa-8`）。`tessc link` 合并 `.debug_*`/`.eh_frame` 文件级节、按最终地址应用重定位，并在有调试节时写出 ELF 节头表（无调试节时仍不写节头，保持既有静态镜像逐字节不变）。`codegen::CodegenOptions::debug` 驱动自研汇编器/链接器路径；`tess dap` 改用 `host_runtime_archive()` 走同一路径。验收：`PATH` 为空且 `TESS_AS`/`TESS_CC` 缺失时 `build --debug`、`--emit-obj --debug`、`test --debug` 成功；`readelf --debug-dump=decodedline` 能解码 `source.tess` 行号，`llvm-dwarfdump --verify` 零错误；`.eh_frame` 被 `readelf`/`llvm-dwarfdump` 正确解析；调试产物两遍逐字节一致；`tests/m22e.rs` 覆盖上述行为。
- **M22F 自研 Linux 共享库（0.5.16）**：`tess-link --shared` / `tessc link --shared` 把 ELF64 对象与 `ar` 归档链接为 `ET_DYN` 共享库：头部 `PT_LOAD`（vaddr 0）覆盖 ELF/程序头，写 `PT_DYNAMIC`、SysV `.hash`、`.dynsym`/`.dynstr`、最小节头表与 `.rela.dyn`（`R_X86_64_RELATIVE`，加载器按基址修正 `.data`/`.rodata` 中的绝对 64 位地址）。导出面只包含命令行输入对象的全局符号（Tess `pub fn` 的 `.globl` 符号与 `main`），按需拉取的归档 runtime 成员保持内部可见；含 libc 导入时写 `DT_NEEDED=libc.so.6`、`.rela.plt` 与（M22S 起惰性）PLT/GOT，纯程序共享库无 `PT_INTERP`/`DT_NEEDED`；`Abs32` 与共享库调试节明确失败闭合。验收：C 探针 `dlopen`/`dlsym` 加载 `.so` 并调用 `tess_fn_add(20,22)=42`，非 `pub` 与 runtime 符号不可见，`.rela.dyn` 由加载器正确重定位，libc 导入库可加载；两遍链接逐字节一致；`tests/m22f.rs` 覆盖上述行为。
- **M22G 自研 cdylib 代码生成（0.5.17）**：`tessc build --lib` 在 Linux x86-64 用 MIR 后端生成 C ABI 导出包装，经自研汇编器与 `tess-link --shared` 链接为 `.so`，不调用 clang/LLVM/`as`/`cc`。每个导出包装建立 libc `setjmp` panic 边界（与 `ffi_guard.s` 的 `longjmp` thunk 配对）、校验 Bool/Char/字符串/切片参数、用 `tess_str_new`/`tess_array_from_view` 复制借用值、按返回类型写 out 参数或解包 `Result`（错误经 `tess_ffi_set_error_from_handle` 记录），返回 `TessStatus`（0/1/2/3）；`tess_abi_version` 为 MIR 函数，`tess_abi_info` 以手写汇编按 SysV `rax:rdx` 返回 16 字节视图。整模块 Tess 函数不导出，`LinkOptions.exports` 受控拉取并导出 `tess_abi_*` runtime 辅助符号，其余归档成员保持内部可见；`setjmp` 加入 libc 动态导入白名单。`build --lib` 的 `E4008` 占位由真实 cdylib 路径取代（M22G），插件桥接已由 M22H 的 MIR 生成路径交付；`--debug` 与 `--link-arg` 仍显式报错；Windows DLL 由 M22Q 交付。验收：C 探针 `dlopen`/`dlsym` 调用 `tess_math_add(2,3)=5`、`greet` 返回 `Hello, 3!`、`always_err` 返回 3、`boom` 返回 1，`&Struct`/`&[Int]` 导出可调用，非导出与 runtime 内部符号不可见，空 `PATH` 构建成功且两遍逐字节一致；`tests/m22g.rs` 覆盖上述行为。
- **M22H 自研插件桥接（0.5.18）**：`tessc build --manifest` 的 dynamic/static 插件宿主不再生成或链接 C 桥接。每个导出在 MIR 中生成桥接函数：dynamic 经 `tess_plugin_open`/`tess_plugin_symbol` 缓存句柄与符号并 `CallIndirect` 调用插件的 C ABI 包装，`&String`/`&[T]` 以 `{data,len}` 两个寄存器参数编组，非零 `TessStatus` 经插件 `tess_abi_last_error` 与 `tess_bridge_from_status_view` 转为错误 `Result`，Ok 的 `String`/`[T]` 复制后释放插件侧对象；static 直接调用编入的插件函数并在 `setjmp(*tess_ffi_jmp_buffer())` 守卫下用 `tess_abi_result_ok` 包装。MIR 同时补齐 `?` 传播（`Result`/`Option`，tag 1 提前返回）与 `Result<Unit, Error>` main（Err 打印 `error: <message>` 并退出 1），并补上 `Result::unwrap_err` 与 `Error` 的 `code`/`message` 字段访问。16 字节 `TessStrView`/`TessSliceView` 由追加汇编助手按字段写入栈槽，避免 `rax:rdx` 聚合返回。宿主经自研汇编器与 `tess-link` + `libtessrt.a` 链接，空 `PATH` 下 dynamic/static 均可构建运行。验收：`tests/m22h.rs` 覆盖两种模式、R1101/R1103/R1104/R1105、`?` 传播与 Result main、两遍产物逐字节一致。
- **M22I 静态 ABI 校验（0.5.19）**：`tessc abi verify <manifest> --library <so>` 不再编译/执行 C 探针。`obj::elf::read_dynamic` 读取 ELF64 `ET_DYN` 的节头表、`.dynsym`/`.dynstr` 与 `DT_NEEDED`，`abi::verify_contract_in_image` 在 `.rodata`/`.data` 中定位内嵌清单 JSON，并交叉校验 `tess_abi_version`/`tess_abi_info` 导出、ABI 版本、内容哈希与导出符号集合。非 ELF/截断/非 `ET_DYN` 输入退出 2；清单或库不匹配退出 1；空 `PATH` 与失效 `TESS_CC`/`TESS_AS` 下仍可完成校验。Windows PE 导出表读取已由 M22N 交付（见下条）。验收：`tests/m22i.rs` 覆盖成功、哈希/版本/符号篡改、非 ELF、截断与无 ABI 符号。
- **M22J Windows PE/COFF 链接（0.5.20）**：新增 `link/pe.rs`，`tess-link` / `tessc link --target x86_64-pc-windows-msvc` 读取 COFF x64 对象与 COFF/GNU 归档，解析全局/本地符号并按需拉取归档成员，合并 `.text`/`.rdata`/`.data`/`.bss`/`.pdata`/`.xdata`/`.idata`/`.reloc` 后写出 PE32+ 控制台可执行文件（ImageBase `0x140000000`、SectionAlignment `0x1000`、FileAlignment `0x200`、`TimeDateStamp=0`、`CheckSum=0`）。`kernel32.dll` 导入面由 `runtime/platform/windows/kernel32.imports` 白名单驱动，生成导入描述符/ILT/IAT/hint-name 与 `jmp qword ptr [rip+disp32]` thunk（`__imp_` 引用落到 IAT 槽）；`.pdata` 经 `ADDR32NB` 发布为异常目录，绝对 64 位站点写入 `.reloc` 的 `DIR64`。`obj/archive.rs` 新增确定性 COFF archive 读写与 `//` 长名表，`obj/coff.rs` 修复长名称偏移；`main.rs` 与多个集成测试删除残留的 `#[link(name="LLVM-C")]`（v0.5 已无 LLVM 依赖）。Linux ELF 路径字节不变；当时 `--shared`（Windows DLL）尚未实现，`.debug_*`/`.eh_frame`、ELF 输入与白名单外符号失败闭合（DLL 由 M22K 交付）。验收：`tests/m22j.rs` 覆盖 PE 头/节/入口、导入表与 thunk、`.pdata`、`DIR64`、COFF `.lib` 按需拉取、两遍逐字节一致、`--print-map`、失败闭合与 CLI；Windows 宿主实际运行最小 `ExitProcess` PE 退出 0。
- **M22K Windows DLL 与 PE 导出表（0.5.21）**：`tess-link --shared` / `tessc link --shared --target x86_64-pc-windows-msvc` 写出 PE32+ DLL：`IMAGE_FILE_DLL` 特性、无默认入口（显式 `--entry` 仍解析）、`.edata` 导出目录（`IMAGE_EXPORT_DIRECTORY`、EAT、名称指针表、按名称排序的 1-based 序号、DLL 名取输出文件名）。导出面为命令行输入对象的全局符号，`LinkOptions.exports` 额外拉取并导出归档成员（`tess_abi_*`），其余归档符号保持内部可见；`TimeDateStamp=0`、无时间戳/绝对路径，两遍产物逐字节一致；无导出符号、缺失请求导出、ELF 输入与非白名单未定义符号失败闭合。可执行文件输出字节与 M22J 保持一致。验收：`tests/m22k.rs` 覆盖导出排序/序号/EAT、归档导出、可选入口、确定性与 CLI；`tests/m22j.rs` 的 `--shared` 失败断言迁移至 M22K。
- **M22L 资源编译器与 PE `.rsrc`（0.5.22）**：新增 `res.rs`、`bin/tess-res.rs` 与 `tessc res` 子命令，解析 `ICON`/`VERSIONINFO`（含 `StringFileInfo`/`VarFileInfo`）受限子集，解析 ICO、生成 `GRPICONDIR` 与 DWORD 对齐的 `VS_VERSIONINFO`，输出单个 `.rsrc` 节的 COFF x64 对象（资源 RVA 字段用 `Abs32Nb` 引用 `.rsrc` 节符号）。`link/pe.rs` 合并 `.rsrc` 并在 PE32+ 可选头写入资源数据目录（索引 2）；无资源输入时目录为 0、不输出 `.rsrc` 节，既有 PE 字节不变。`compiler-tess/build.ps1` 改用 `tessc res`，仓库不再调用 `llvm-rc`。验收：`tests/m22l.rs` 覆盖两遍逐字节一致、PE 资源目录遍历、图标组、`VS_FIXEDFILEINFO` 版本/字符串、无资源目录为 0、失败闭合与 CLI。
- **M22M Windows x64 运行链路（0.5.23）**：`backend/x86_64.rs` 新增 `TargetAbi`，Win64 目标使用 `rcx/rdx/r8/r9` + `xmm0..3` 参数寄存器、每次调用 32 字节 shadow space、栈参数 `rsp+32+8*i`（被调方 `rbp+48+8*i`），`rdi/rsi` 作为 nonvolatile 由帧槽保存/恢复；`runtime/platform/windows/{shim,start}.s` 用 kernel32 导入实现 `VirtualAlloc`/`VirtualFree`、`GetStdHandle`+`WriteFile`/`ReadFile`、`ExitProcess`、`GetCommandLineA` 命令行解析与 panic/CLI/FFI 状态区；`tessc build-runtime --target x86_64-pc-windows-msvc` 输出确定性 COFF `tessrt.lib`，Windows 宿主默认 `build`/`run`/`test` 走自研汇编器 + `tess-link` + `tessrt.lib`。已知边界：Windows 归档不含 `process`/`plugin`（M22O 起含 `fs`；引用未提供的成员即链接失败）；`--debug`、插件桥接与跨目标构建报 `E4020`（Windows cdylib 已由 M22Q 交付）；控制台输出自 M22U 起改走 `WriteConsoleW`（非 ASCII 无需 `chcp 65001`），命令行参数仍受 ANSI 代码页限制，`tess_cli_env` 返回未设置；`.pdata` 不描述 `rdi/rsi` 恢复。验收：`tests/m22m.rs` 覆盖归档确定性/成员集合、空 `PATH` 下构建运行与 PE32+ 头、`tess test` TAP/失败用例、panic/JSON 退出 1、COFF 对象确定性、失败闭合与按需重建。
- **M24 第三切片 COW 数组值语义与 Windows `std::cli::env`（0.5.72）**：`compiler/src/lower.rs` 与 `compiler-tess/src/110_lower.tess` 双端在 `let` 绑定、普通赋值与按值函数参数处发射 `tess_array_clone`（O(1) 克隆 16 字节壳、共享缓冲），在下标赋值、`ArraySet`（`set`）、`push` 与 `sort` 写前发射 `tess_array_ensure_unique`，恢复数组值语义（`var b = a` 后写入互不可见）；MIR 仍不含 ARC，数组壳按既有设计泄漏，不新增 release。`runtime/platform/windows/shim.s` 的 `tess_rt_envp` 首次调用时经 `GetEnvironmentStringsW` + `WideCharToMultiByte(CP_UTF8)` 构造 `NAME=value` 指针数组并缓存（`.bss` 静态缓冲），`kernel32.imports` 与 `KERNEL32_IMPORTS` 增加 `GetEnvironmentStringsW`，Windows `std::cli::env` 与 Linux 行为一致。验收：`m3/array_value_semantics`、`m5/cow_*` 与 Windows `run/m4/std_path_env.tess` 通过，双端数组夹具 `--emit-mir`/`--emit-asm` 逐字节一致；MIR 后端 panic 源位置/帧栈仍待后续 M24 切片。

- **M24 第四切片 MIR 后端 panic 源位置与帧栈（0.5.73）**：`compiler/src/lower.rs` 与 `compiler-tess/src/110_lower.tess` 无条件发射 `source_loc`（函数入口与每条语句）；`backend/x86_64.rs` 与 `130_asm.tess` 在 panic 点内联写 `tess_panic_state_area` 的 file/line/column，并在函数入口/返回内联维护 `tess_panic_frame_names`/`tess_panic_frame_lines` 帧栈（平台垫片 `.globl` 导出；`emit_module` 的 runtime/cdylib/桥接不插桩），panic 报告恢复 `--> file:line:col` 与 `stack:`。验收：`m4` 三个 panic 用例通过，双端 Win64 `.mir`/`.s`/`.obj` 逐字节一致，bootstrap 连续 80 次构建无崩溃；Windows 宿主全量自举 emit 仍为既有平台限制，Linux 专属 m9/m23 套件在 Linux 验收。

- **M24 第五切片 裁剪自举端 LLVM IR 死代码（0.5.74）**：`compiler-tess/src/80_codegen.tess` 由 6158 行裁剪为仅保留 `CgExtern`/`CgOptions`/`cg_pick_str` 三个仍被 `90_main.tess` 引用的符号；删除全部 M7 文本 LLVM IR 发射、`Cg` 结构与相关 import。模块图、MIR/汇编/目标文件/链接器与自举固定点行为不变；`compiler-tess/README.md` 同步修正“文本 LLVM IR 代码生成”的过期描述。

- **M24 第六切片 文档与验收脚本去 LLVM/clang 收口（0.5.75）**：根中英 README 删除 GNU binutils/`cc`/`clang` 前置与 `runtime.c` 项目结构，环境变量仅保留实际读取者；语法规范 §6.4/§7.1/§10/§11 同步自研管线、`E4020` 与 M18–M24 里程碑；`compiler-tess/verify.sh`/`verify.ps1` 删除已失效的 clang/C 探针（`cdylib_consumer.c`、`cdylib_consumer_struct.c`、`plugin_symbol_probe.c` 已删除），Python `ctypes` 消费与插件 dynamic/static 测试不再受 clang 门控，并以失效 `TESS_AS`/`TESS_CC`/`TESS_CLANG` 固化不回退基线。无运行时代码与产物行为变化；M24 仍进行中。

- **M24 第七切片 性能基准与门槛（0.5.76）**：新增 `compiler/tests/fixtures/bench/`（`startup`/`arrays`/`strings`/`structs_enums`/`generics` 五个夹具）与 `compiler/tests/bench.rs`。默认 `cargo test` 的 `bench_programs_build_and_run` 用 `tessc build` 构建并运行五个夹具、断言固定校验值；`#[ignore]` 的 `performance_gate` 经 `cargo test --release --test bench -- --ignored --nocapture` 触发，测量运行时中位数、空程序启动与 16 模块 6400+ 行生成项目的编译中位数（各含 warmup）。门槛：每项相对基线 ≤2×、编译 ≤1500ms；启动在 Linux 执行 ≤5ms 绝对门槛，Windows 因进程创建 + PE 加载下限（空程序的外部计时下限已高于 5ms）打印说明并只执行相对门槛。计划要求的 clang `-O2` 基线随 LLVM 删除不可复现（§12.6 禁止默认构建探测 clang），改为 v0.5 自基线：`compiler/target/bench-baseline.txt` 首次运行记录、`TESS_BENCH_UPDATE=1` 重录、`TESS_BENCH_BASELINE` 可改路径，基线/报告均不入库。无编译器行为与产物字节变化；M24 仍进行中。

- **M23D 第四切片 自举端 Windows x64 插件桥接（0.5.78）**：自举端 `compiler-tess/src/89_bridge.tess` 镜像参考端 `bridge.rs` 的 Win64 dynamic 路径（16 字节 `TessStrView`/`TessSliceView` 经 `tess_alloc`/`tess_free` 按引用传递，使用 `BRIDGE_HELPERS_WINDOWS` 同款 `tess_bridge_*` 助手）；`compiler-tess/src/90_main.tess` 的 `plugin_build_lib` 在 Windows 写 COFF 并链接 PE32+ `.dll`，`plugin_lower_host` 解除 Linux-only `E4020`；`compiler-tess/src/110_lower.tess` 新增 `MirLineUnit` 窗口，使合并模块图按文件内行号发射 `source_loc`。Rust 参考端行为不变；新增 `compiler/tests/m23d_windows.rs` 在空 `PATH` 下对 dynamic/static 插件宿主断言双端 MIR 一致、静态汇编逐字节一致、动态汇编除插件库路径字面量（参考端 canonicalize 的 `\\?\` 前缀）外一致、`math.dll`/插件汇编逐字节一致、运行与 panic 输出一致，`--debug` 仍 `E4020`。M24 仍进行中。

- **M23D 第五切片 Windows x64 自举内存治理（0.5.79）**：`compiler/src/link/pe.rs` 的 PE32+ `SizeOfStackReserve` 由 1 MiB 提升为 8 MiB，修复自举编译器对本项目完整模块图 emit 时静默退出 127（Windows 主线程栈溢出）；`compiler-tess/src/90_main.tess` 的目标对象写入按宿主二选一（此前 Windows 先编码 ELF 再编码 COFF，整图编码两遍）；自举编码器把 `.relocs`、`.pdata`/`.xdata` 与 COFF addend 改为局部数组收集/唯一缓冲后一次写回，整图 `--emit-obj` 峰值由 >24 GiB 降至约 4.5 GiB，Windows 自举 `build` 可在 16 GiB 上限内完成。新增测试侧内存预算守卫 `compiler/tests/support/memguard.rs`：重内存子进程在 Windows 用 Job Object、Linux 用 `RLIMIT_AS` 限制在「可用物理内存 − 20% 系统预留」内，`m23d`/`m23d_windows`/`m23c` 与 `verify.ps1`/`verify_stage2.sh` 已接入。剩余缺口：Windows 自举产物与参考端仅 `source_loc` 行号不同（合并模块图行窗口存在小偏移），stage1/stage2 固定点尚未逐字节相等（已由第六切片 0.5.80 关闭）。

- **M23D 第六切片 Windows x64 固定点（0.5.80）**：`compiler-tess/src/45_ast_parser.tess` 的 `if` 语句改用 `parse_if()` 返回的语句自身 span（此前包装时取 `cur_span()`，捕获到后续 token，使 `source_loc` 行号偏移）；`compiler-tess/src/90_main.tess` 的默认 `build`/`run`/`test` 对象路径与插件库路径也传入合并模块图行窗口，与 `--emit-*` 路径一致。Windows x86-64 上 stage1→stage2→stage3 逐字节一致，自建 `.mir`/`.s` 与参考端逐字节一致，run 语料 43/43；新增 `compiler/tests/m23d_windows.rs` 固定点、双端 emit 与语料基线用例。M24 仍进行中。

- **M23C 第二十八切片 `std::vec` 模块限定调用（0.5.81）**：`std::vec` 从空模块变为 `[T]` 扩展方法的模块限定形式——参考端 `check.rs` 以 `Ty::Generic("T")` 注册 `len`/`push`/`set`/`pop`/`get`/`contains`/`slice`/`sort` 的泛型签名（经 `call_fn` 按实参实例化），`lower.rs` 新增 `lower_std_vec` 复用 `lower_array_method`，使 `vec::push(xs, v)` 与 `xs.push(v)` 的 MIR 逐指令一致（元素提示、COW 写屏障与临时编号顺序相同）；自举端 `70_sema.tess` 新增 `generic_fn` 并注册同一组泛型签名，`110_lower.tess` 新增 `std::vec` 分派、`vec_call_ty`（由首参静态数组类型推导 `Option<T>`/`[T]` 返回）与 `lower_std_vec`（合成方法名后委托 `lower_array_method`）。`compiler/tests/fixtures/m23c/std_vec.tess` 覆盖 Int/String 元素、空数组与全部八个函数，`tests/m23c.rs` 新增 MIR/SysV/Win64 汇编对拍、端到端运行与两遍确定性用例，原 `std::vec::push` 失败闭合负例迁移为 `std::map::insert`；`tests/m23d_windows.rs` 在 Windows x86-64 上对同一夹具断言自举与参考端 `.mir`/`.s` 逐字节一致并运行输出一致。`std::map` 模块限定调用由下一（第二十九）切片交付。M24 仍进行中。

- **M23C 第二十九切片 `std::map` 模块限定调用（0.5.82）**：`Map<K, V>` 解析为不透明内建结构（`Ty::Struct("Map", [K, V])`，MIR 为 `ptr<struct<Map<k,v>>>`），不新增 `Ty` 变体；参考端 `check.rs` 注册 `new`/`insert`/`get`/`remove`/`len`/`keys` 的泛型签名，`lower.rs` 新增 `lower_std_map`：线性表运行时调用 `tess_map_*`，键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`，其余组合在发射 MIR 前 `E4008` 失败闭合；`Float64` 值先 bitcast 到 `I64` 再走整数寄存器 ABI。新增 `runtime/core/map.tess`（32 字节头 + 16 字节插入序条目、复用数组缓冲扩容、`get` 返回内联 `Option` 记录）并纳入两平台 `build-runtime` 归档。`compiler/tests/fixtures/m23c/std_map.tess` 覆盖两种键、六种值、六个 API 与替换/删除/缺失/空表；`tests/m23d_windows.rs` 在 Windows x86-64 上断言自举与参考端 `.mir`/`.s` 逐字节一致并运行输出一致。含 `std::map` 的既有失败闭合负例迁移为 `map::sort`（未知成员仍 `E3001`）。M24 仍进行中。

- **M23C 第三十切片 `std::map` 方法语法与 `Map::new()`（0.5.83）**：`check.rs::infer_method_call` 对 `Ty::Struct("Map", [K, V])` 直接按 K/V 校验 `insert`/`get`/`remove`/`len`/`keys` 的参数与返回类型；`infer_path_call` 识别 `Map::new()` 并返回 `Ty::Struct("Map", [fresh, fresh])`，由注解/上下文统一。`lower.rs` 新增 `map_kv_mir` 与 `lower_map_method`：方法接收者降级后按 key/value 类型提示降级实参，`Float64` 值先 bitcast 到 `I64`，`Map::new` 委托 `lower_std_map` 与 `map::new()` 逐指令一致。`compiler/tests/fixtures/m23c/std_map_methods.tess` 覆盖 `Map::new()` 与五个方法、两种键、六种值；Windows x86-64 上自举与参考端 `.mir`/`.s` 逐字节一致并运行输出一致。同时修复 Windows x64 自举的 ASLR 敏感崩溃：后端不发射栈探测时，大于 4 KiB 的栈帧在 ASLR 下可能越过单个 guard page 首次触页；PE 链接器当时把 `SizeOfStackCommit` 提升到 8 MiB（与 reserve 相同，提交量而非常驻内存），首次触页落在已提交区域（M23D 第七切片 0.5.85 已改为函数序言内联 `__chkstk` 式按页探测，`SizeOfStackCommit` 恢复默认 4 KiB）。Map 内存回收、键值字符串 retain/release 与 `std::json` 仍未实现。
- **M23C 第三十二切片 `std::json` 内置模块（0.5.86）**：新增 `runtime/core/json.tess`（严格 JSON 解析 + 紧凑序列化；24 字节节点 `{kind, payload, reserved}`、16 字节容器 `{len, data}` 复用 `tess_array_buf_reserve`；错误写共享 last-error 缓冲区 `json: <reason> at byte <n>`；节点与解码字符串不回收）。参考端 `check.rs` 注册 `std::json` 签名并把 `Json` 作为不透明 `Ty::Struct("Json", [])`；`lower.rs::lower_std_json` 以 `tess_json_parse`（返回 0 判 `Err`，Ok 载荷 bitcast 为 `ptr<struct<Json>>`）与 `tess_json_stringify` 降级。自举端 `70_sema.tess`/`110_lower.tess` 逐条镜像（`build_std_result` 新增 `"json"` 载荷）。`stringify` 输出紧凑形式、数字保留源词法、对象成员保持源顺序与重复键、字符串最小转义。夹具 `std_json.tess` 双端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十三切片 `impl` 泛型方法（0.5.87）**：参考端 `lower.rs` 的 `DeclInfo` 新增 `generic_methods` 表（键 `Type::method`），带类型参数的 `impl` 方法不再于声明处 `E4008`，而在调用点按「非 self 形参 × 实参类型 + 调用静态返回类型」推断类型实参并单态化，符号为 `tess_m_<Type>_<method>__<实参类型>`（非泛型符号字节不变）；实例方法与 `Type::method` 泛型静态方法均支持，递归与泛型自由函数互调可用。自举端 `110_lower.tess` 新增 `MirGenericMethod`/`collect_generic_methods`、`infer_generic_method_subst`、`instantiate_generic_method` 与 `expr_ty` 返回类型解析，逐条镜像参考端，特化函数不导出。新增 `generic_impl_methods.tess` 夹具与 Win64 自检驱动，覆盖 `Int`/`String`/`Bool`、双泛型参数、递归、静态形式与双向互调；无法推断的调用以检查器 `E4003` 退出 1 且不落半成品 MIR。`impl<T> Type<T>` 形式的 impl 级泛型仍不支持（解析器报 `E2002`）。
- **M23C 第三十四切片 泛型结构体与 impl 级泛型（0.5.88）**：`StructDef` 保留声明顺序类型参数；规范化结构体名（`Box<i64>`）按基础名查表并用声明实参替换字段类型（递归覆盖 `[T]`/`Option<T>`/嵌套结构体），结构体字面量优先按上下文提示、否则由字段初始化表达式推断实参；`ImplDecl` 新增 impl 级泛型，`impl<T> Box<T>` 的实例方法与 `Type::method` 静态形式按接收者/实参绑定 impl 类型参数并按具体自类型单态化，符号为 `tess_m_<base>_<method>__<impl 实参>_<方法实参>`，非泛型符号字节不变；`Self` 解析为具体规范化自类型，具体 impl 优先于泛型 impl，`impl<T> Trait for Type<T>` 以 `E4008` 失败闭合。自举端 `15_ast`/`40_parser`/`45_ast_parser`/`70_sema`/`110_lower` 逐条镜像。新增 `generic_struct_impl.tess` 夹具与 Win64 自检驱动；双端 `.mir`/`.s` 逐字节一致、构建产物输出一致。
- **M23C 第三十五切片 trait 默认方法（0.5.89）**：`TraitDecl.methods` 改为 `TraitMethod { sig, default }`，trait 内 `fn ... { ... }` 为默认方法体；`TraitInfo` 记录 trait 泛型、bounds 与默认方法体，默认体在 trait 上下文**只检查一次**（`Self` 为受该 trait 约束的刚体类型），避免 span 键控类型表被逐 impl 覆盖。`ImplInfo` 记录 trait 类型实参；注册后为每个 impl 合成未覆盖默认方法的 `MethodDef`（`Self` 与 trait 参数替换为具体类型），显式方法优先。降级端 `DeclInfo` 预收集 trait 默认方法与泛型参数，impl 显式方法之后按 trait 声明顺序发射未覆盖默认方法（合成 `FnDecl`，`generic_subst` 注入 `Self` 与 trait 实参），符号保持 `tess_m_<Type>_<method>`；模块重写与 `doc` 渲染同步适配。新增 `trait_default_methods.tess` 夹具覆盖默认/覆盖/默认互调/泛型 trait `Wrap<T>` 默认返回 `[T]`/泛型函数单态化派发；双端 `.mir`/`.s` 逐字节一致、构建产物输出一致。另将 `tessc` 驱动置于 64 MiB 栈线程，检查自举模块图不再触顶默认 8 MiB 主线程栈。
- **M23C 第三十六切片 泛型 trait impl（0.5.90）**：删除 `check.rs` 对 `impl<T> Trait for Type<T>` 的 `E4008` 拒绝（注册与正文检查两处）。`ImplInfo.trait_args` 与 `synthesize_trait_defaults` 直接覆盖泛型 impl：trait 实参按 impl 泛型解析，默认方法签名保留未绑定的 impl 泛型。`infer_method_call` 只移除接收者已绑定的 impl 泛型，未出现在自类型中的参数（如 `impl<T, U> Trait<U> for Type<T>` 的 `U`）作为 fresh 变量由实参/返回类型推断，无法唯一确定时 `E4003`。降级端 `ImplGenericMethod` 增加 `trait_subst`：泛型 impl 的未覆盖默认方法先以 impl 头的 trait 实参替换签名，降级时再绑定 body 内的 trait 参数；`infer_impl_method_subst` 接受接收者已绑定的初始替换表，`instantiate_impl_generic_method` 注入 `Self` 与 trait 实参。`bind_impl_type_mir` 由已解析 MIR 接收者绑定 impl 参数（trait 上下文里的 `Self` 为刚体，AST 类型不可用）。符号规则沿用 `tess_m_<base>_<method>__<impl实参>_<方法实参>`，实例与 `Type::method` 静态形式共用。新增 `generic_trait_impl.tess` 夹具与 Win64 自检驱动；双端 `.mir`/`.s` 逐字节一致、运行输出一致，非泛型 impl 字节不变。
- **M23C 第三十七切片 Map 对象回收（0.5.91）**：`runtime/core/map.tess` 的 Map 头扩展为 40 字节并在第 5 槽记录 `rc`，新增 `tess_map_retain`/`tess_map_release`（归零时释放条目字符串、`tess_array_buf_release` 归还缓冲、`__tess_free` 释放对象）；`runtime/core/array.tess` 新增 `tess_array_buf_release`，`cli.rs` 的 map 运行时 extern 表补 `__tess_free`/`__tess_array_buf_release`。`lower.rs` 为 `VarInfo`/`ScopeFrame`/`LoopContext` 增加 Map 所有权状态，在 let 复制、赋值、返回、作用域退出、`break`/`continue` 与丢弃临时值处插入 retain/release；函数参数按借用处理；存入结构体字段、数组元素、枚举与 Option/Result 负载的 Map 在构造点 retain（聚合体不回收，逃逸 Map 永久存活）。自举端 `110_lower.tess` 逐指令镜像。新增 `map_reclaim.tess`/`map_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s` 逐字节一致、运行输出一致，受限内存用例证明对象被回收。
- **M23C 第三十八切片 嵌套聚合体 Map 回收（0.5.92）**：`lower.rs` 为直接持有 Map 的结构体绑定分配隐藏快照槽（`VarInfo.agg`/`AggKind`、`ScopeFrame.aggs`），借用复制 retain、作用域退出/重赋值/`break`/`continue`/`return` 按快照 release，`s.m = x` 同步改写快照；用户枚举与 `Option`/`Result` 的 Map 载荷按 tag 分发 retain/release；`[Map]` 局部按数组所有者跟踪。构造/存储点新增 `store_carried_value`：owned 源直接转移、借用源 retain 或克隆外壳；可变结构体作为用户调用实参或复合存储值时标记 escaped，宁泄漏不悬垂。数组缓冲头第 4 槽由 `is_string` 扩展为 `elem_kind`（1 String / 2 Map），`tess_array_buf_release`/`ensure_unique`/`buf_reserve`/`slice`/`tess_mir_array_push(array, value, elem_kind)` 对 Map 元素释放/retain，`ArrayNew` 双端按元素类型编码 kind。自举端 `110_lower.tess`/`130_asm.tess` 逐条镜像。新增 `agg_map_reclaim.tess`/`agg_map_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行输出一致，受限内存用例证明直接嵌套的 Map 被回收。边界：结构体/枚举对象与 16 字节数组外壳仍不释放（两层以上聚合 Map 由第三十九切片收口；局部数组外壳自 0.5.97 起回收）。
- **M23C 第三十九切片 两层及以上聚合体 Map 回收（0.5.93）**：`lower.rs` 新增 `struct_map_leaves`/`collect_struct_map_leaves` 与 `enum_carried_payloads`/`enum_payload_spec`，递归发现嵌套结构体、`struct` 内 `[Map]`、`Option<Option<Map>>`/嵌套 `Result` 的 Map 叶子；快照按叶子路径保存并按 `LeafKind`（Map/Array/Enum）逆序释放，直接一层 `s.m = x` 继续改写快照，嵌套字段赋值标记根 `escaped`（泄漏安全边界）。新增 `array_expr_owned`：`slice()` 等方法返回的 `[Map]` 视为 owned，`let`/返回/存储点直接转移而非克隆外壳。`borrow_carried_value`/`store_carried_value`/`retain_carried_args`/`setup_agg_binding`/`release_agg_binding` 全部递归化，构造点对嵌套叶子 retain/克隆，枚举 `Option`/`Result` 载荷按 tag 递归 retain/release（不穿透结构体载荷，避免可变别名双重释放）。自举端 `110_lower.tess` 逐指令镜像（`MirMapField.offsets/step_tys/kind`、`MirEnumMapVariant.kinds`、`MirVar/MirAggSetup.snap_kinds`）。新增 `nested_agg_map_reclaim.tess`/`nested_agg_map_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行输出一致，20 万次嵌套构造在 128 MiB 上限内完成；既有 `map_reclaim`/`agg_map_reclaim`/`std_map*` 夹具 MIR 字节不变。边界：结构体/枚举对象、数组 16 字节外壳、`[聚合体]` 数组元素、自引用类型环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第四十切片 `[聚合体]` 数组元素的 Map 回收（0.5.94）**：`lower.rs` 新增 `is_agg_array`/`value_carries_map`/`mark_agg_array_escape`/`emit_agg_array_release`/`emit_array_buffer_release`；`aggregate_carries_map` 纳入元素为携带 Map 的结构体/枚举的数组，自拥有字面量/调用结果按 `AggKind::Array` 跟踪，借用源克隆壳但不再跟踪；退出作用域时经新增 runtime `tess_array_buf_rc` 判断缓冲最后持有者（`rc==1`）后逐元素经字段路径/枚举 tag 释放携带 Map，再 `tess_array_release` 归还缓冲；复制、存入容器、传给用户调用、`return` 与 `push`/`set`/`sort`/`xs[i]=v` 等别名/变更点标记 `escaped`（泄漏安全边界）；`[v; N]` 聚合元素按槽 retain。新增 `agg_array_map_reclaim*` 夹具与 Win64 自检驱动，双端 `.mir`/`.s` 逐字节一致、运行一致，128 MiB 受限内存下 15 万次循环通过；既有 `map_reclaim`/`agg_map_reclaim`/`nested_agg_map_reclaim`/`std_map*` MIR 字节不变。
- **M23C 第四十一切片 结构体与用户枚举对象本体回收（0.5.95）**：`lower.rs` 的 `VarInfo` 增加 `owned_obj`、`AggBinding` 增加 `object`；新增 `is_object_value`/`fresh_object_expr`，仅跟踪由 `StructLiteral`、`Enum::Variant`、`some`/`ok`/`err`/`None` 直接构造且未逃逸的局部绑定；`release_agg_binding` 先按既有快照/tag 释放携带 Map，再以 `tess_free` 归还对象块；`let y = x`、存入结构体/枚举/数组、用户调用实参、方法接收者返回对象值时标记 `escaped`，`return x` 直接路径转移所有权并跳过释放。内置 `Option`/`Result` 对象本体仍按进程生命周期保留（`is_builtin_enum_object_ty`）。新增 `struct_enum_object_reclaim*` 夹具与 Win64 自检驱动；双端 `.mir`/`.s` 逐字节一致、运行一致，2M 次循环在 128 MiB 上限内完成。
- **M23C 第四十二切片 内置 Option/Result 对象本体回收（0.5.96）**：移除 0.5.95 对内置枚举对象块的排除。根因是所有权标记路径不敏感：`lower_call` 的 `var ret = hint;` 借用参数别名后，兄弟分支中的 `ret = some(...)` 在静态线性降级中把 `owned_obj` 置真，另一分支再按旧值释放时释放了调用方借用的 `hint` 块（自举全量 lower 触发 `ud2`/`0xC000001D`）。参考端新增 `Lowerer.control_depths` 与 `binding_is_outer`/`mark_agg_escaped`：在对 `if`/`while`/`for`/`match` 分支体外声明的绑定于分支体内赋值时，跳过旧值释放并保持 `escaped`（泄漏安全），直线代码的 `let x = some(...)` 仍精确回收；`some`/`ok`/`err` 与 `Type::Variant` 构造实参补 `mark_struct_escape`。自举端 `110_lower.tess` 直接以 `vars.len()` 深度栈逐指令镜像（`binding_is_outer`/`mark_var_escaped`），两处 `is_builtin_enum_ty` 排除删除。新增 `option_result_object_reclaim.tess`/`option_result_object_reclaim_memory.tess` 与 Win64 自检驱动，覆盖直线释放、别名、传参、数组/字段存储、`?` 传播、`unwrap`、分支内重赋值、循环与 `break`/`continue`；3M 次循环在 128 MiB 上限内完成。`map_reclaim` 与 `struct_enum_object_reclaim` 夹具 MIR 新增内置枚举块释放（每个夹具一处），其余既有夹具字节不变。
- **M23C 第四十三切片 数组 16 字节外壳回收（0.5.97）**：`VarInfo` 增加 `owned_shell`、`AggBinding` 增加 `shell`/`walk`；新增 `is_array_value`/`fresh_array_expr`/`shell_owned_expr`/`mark_array_escape`。局部数组绑定在作用域退出/重赋值/`break`/`continue` 时先释放缓冲引用再 `tess_free` 外壳；`let xs = [...]`/`[v; N]` 直接接管字面量外壳，不再冗余克隆；传参、容器存储与控制流体外重赋值标记 `escaped`，`return x` 转移所有权。`Call`/方法结果为所有者的聚合数组不释放外壳（可能返回参数别名）。不新增 runtime 符号；嵌套/迭代临时外壳、自引用环与 `std::json` 节点仍不回收。
- **M23C 第四十四切片 函数参数数组外壳回收（0.5.98）**：`Lowerer` 增加 `param_shells`，`install_params` 增加 `own_shell` 形参；普通函数/泛型单例化/impl 方法的按值数组参数记录 `owned_shell`（lambdas 与 `&[T]` 不记录）。新增 `release_param_shells`，在函数落空、`return`（按 `skip_slot` 转移直接返回参数的克隆外壳）与 `?` 早退时按声明顺序释放：非 `[String]` 元素先 `tess_array_release` 再 `tess_free`，`[String]` 只 `tess_free` 外壳；转发的参数沿用 `escaped` 保持泄漏安全。不新增 MIR 指令/runtime 符号；嵌套/迭代临时外壳、自引用环、`std::json` 节点与 lambda 参数仍不回收。
- **M23C 第四十六切片 调用实参临时数组外壳回收（0.5.100）**：`lower_call`/`lower_method_call` 在直接 `Call` 返回后释放由 `fresh_array_expr` 识别的直接/重复数组字面量实参外壳：聚合体数组走 `emit_agg_array_release` 后 `tess_free`，非 `[String]` 先 `tess_array_release` 再 `tess_free`，`[String]` 只回收外壳；绑定变量实参、`&[T]`、`Call`/方法结果与 `CallIndirect` 不释放。callee 由 `install_params` 克隆每个按值数组参数，调用方与 callee 外壳相互独立。自举端 `110_lower.tess` 的 `release_fresh_array_args`/`release_array_temp` 逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `arg_shell_reclaim.tess`/`arg_shell_reclaim_memory.tess` 与 Win64 自检驱动，双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，3M 次字面量实参在 128 MiB 上限内完成。边界：嵌套临时外壳、自引用环、`std::json` 节点与 `Call` 来源数组仍不回收。

- **M23C 第四十七切片 嵌套数组元素外壳回收（0.5.101）**：数组缓冲新增元素种类 `elem_kind = 3/4`——内层数组元素类型非 `String` 的缓冲在最后持有者释放时先 `tess_array_release` 归还内层缓冲引用再 `tess_free` 内层 16 字节外壳，内层 `[String]` 只回收外壳（缓冲与字符串按进程生命周期保留）。`lower.rs` 新增 `is_nested_array`/`array_elem_kind`/`element_owned`：数组字面量、重复字面量（每槽独立外壳：直接字面量转移首槽、其余克隆）、`push`/`set`/下标赋值与结构体/枚举存储只让直接数组字面量转移外壳，其余来源一律 `tess_array_clone`；`borrow_carried_value` 对任意数组值克隆外壳；`shell_owned_expr` 对下标/字段读取返回 false（元素外壳归容器所有）。`runtime/core/array.tess` 的 `tess_array_buf_reserve`/`tess_array_ensure_unique`/`tess_array_slice` 对 kind 3/4 逐元素克隆内层外壳，`rt_buf_release` 按 kind 回收。后端与自举端 `130_asm.tess::emit_array_new` 同步 kind 3/4；自举 `110_lower.tess` 逐指令镜像 `nested_array_ty`/`elem_kind_for`/`element_owned` 与重复字面量分支。不新增 MIR 指令/runtime 符号；新增 `nested_shell_reclaim.tess`/`nested_shell_reclaim_memory.tess` 与 Win64 自检驱动，双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，3M 次嵌套字面量在 128 MiB 上限内完成。边界：`Call`/方法结果来源的数组外壳、结构体字段/枚举载荷中的数组外壳、自引用类型环与 `std::json` 节点仍不回收。- **M23C 第四十五切片 迭代临时数组外壳回收（0.5.99）**：`lower_for_iterable` 对 `for (x in [..])` 直接/重复数组字面量产生的 16 字节外壳建立隐藏作用域，并以 `owned_shell` 聚合绑定跟踪：正常结束、`break`/`continue` 与 `return` 早退时复用既有释放路径（非 `[String]` 元素先 `tess_array_release` 再 `tess_free`；`[String]` 只回收外壳；`[Map]`/`[Struct]` 数组按既有缓冲/元素路径释放），`Call`/方法结果与 `&[T]` 借用不登记，`?` 早退沿用仅参数外壳释放的泄漏安全口径。自举端 `110_lower.tess` 的 `lower_for_array` 以 `fresh_array_expr`/`is_array_value_ty`、`MirVar.owned_shell` 与 `pop_scope` 逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `iter_shell_reclaim.tess`/`iter_shell_reclaim_memory.tess` 与 Win64 自检驱动，双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，3M 次字面量迭代在 128 MiB 上限内完成。边界：嵌套临时外壳、自引用环、`std::json` 节点与 `?` 早退的迭代外壳仍不回收。

- **M23C 第四十八切片（0.5.102）结构体/枚举载荷数组外壳回收**：本地构造且未逃逸的结构体/用户枚举/内置 `Option`/`Result` 对象在释放对象本体前，回收其**直接数组字段/载荷**的 16 字节外壳——非 `[String]` 先 `tess_array_release` 归还缓冲引用再 `tess_free` 外壳，`[String]` 只回收外壳；`[Map]` 字段继续由 Map 快照释放缓冲并在快照释放时补 `tess_free` 外壳。新增独立的 `struct_array_fields`/`enum_array_payloads`/`emit_array_shell_release`/`emit_enum_array_release`（自举端 `110_lower.tess` 逐指令镜像，含重赋值旧值释放路径），不扩展 `struct_map_leaves`/`enum_carried_payloads` 谓词，避免改变既有聚合 Map 数组语义；不新增 MIR 指令/runtime 符号。嵌套结构体字段、嵌套枚举载荷、`Call`/方法结果来源、自引用类型环与 `std::json` 节点仍不回收。新增 `struct_enum_array_shell_reclaim.tess`/`struct_enum_array_shell_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，3M 次结构体/枚举数组载荷在 128 MiB 上限内完成。
- **M23C 第四十九切片（0.5.103）一层嵌套结构体字段/枚举载荷数组外壳回收**：`lower.rs` 新增 `OwnedNested` 与 `owned_nested_slots`/`mark_nested_escape`/`release_nested_direct`/`emit_nested_array_release`；`VarInfo.nested_owned` 与 `AggBinding.nested_fields`/`nested_payloads`/`nested_escaped` 跟踪由新构造表达式（结构体字面量、`some`/`ok`/`err`、`Type::Variant(...)`）直接写入的一层嵌套对象：结构体根按 `(offset, ty)` 释放嵌套字段的直接数组外壳，枚举根按 `(tag, index, ty)` 经 `EnumTag`/`EnumPayload` 释放载荷对象的直接数组外壳，均复用 `struct_array_fields`/`enum_array_payloads`/`emit_array_shell_release`/`emit_enum_array_release`。对象值字段读取（`lower_field`）、字段赋值（`lower_place`）、`return` 投影与枚举 `match` 标记根绑定 `nested_escaped`；借用来源/调用结果不登记，整体重赋值不继承嵌套槽。嵌套对象块、更深层嵌套、`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。自举端 `110_lower.tess` 逐指令镜像（`MirVar` 新增并行嵌套数组与 `MirOwnedNested`）；不新增 MIR 指令/runtime 符号。新增 `nested_struct_array_shell_reclaim.tess`/`..._memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十切片（0.5.104）一层嵌套对象本体回收**：`owned_nested_slots` 不再以「嵌套对象是否持有直接数组」为登记门槛，结构体根的所有对象值字段、枚举根的所有对象值载荷只要由新构造表达式直接初始化即登记；`release_nested_direct` 在释放该嵌套对象的直接数组外壳后调用 `tess_free` 归还嵌套对象块，结构体字段槽与枚举载荷槽均适用。释放顺序保持 Map 快照 → 嵌套槽外壳/对象块 → 根直接数组字段/载荷 → 根对象块；对象值字段读取、字段赋值、`return` 投影与枚举 `match` 仍标记 `nested_escaped`，借用来源、调用结果与整体重赋值不登记（自举端补齐整值重赋值清空嵌套槽，与参考端一致）。不新增 MIR 指令/runtime 符号；两层及以上嵌套对象块、`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。新增 `nested_object_reclaim.tess`/`nested_object_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次 20 字段嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十一切片（0.5.105）两层及以上嵌套对象本体回收**：`owned_nested_slots` 改为扁平槽数组 `OwnedNestedSlot { parent, offset, index, ty }`（`parent = -1` 为根绑定）并递归遍历新构造初始化表达式（表达式树有限，天然终止）：结构体字面量按字段偏移、枚举/Option/Result 构造按 tag 与载荷下标登记，每一层递归其子槽。释放时 `emit_nested_children_release`/`release_nested_object` 按后序先释放子槽，再释放本层直接数组字段/载荷外壳并 `tess_free` 本层对象块；根对象保持「嵌套槽 → 根直接数组 → 根对象块」顺序，单层夹具 MIR 字节不变。对象值字段读取、字段赋值、`return` 投影与枚举 `match` 仍标记 `nested_escaped`（整棵嵌套树泄漏安全）；借用来源、`Call`/方法结果、整体重赋值后的嵌套槽不登记。不新增 MIR 指令/runtime 符号；`Call`/方法结果、自引用类型环与 `std::json` 节点仍按进程生命周期保留。自举端 `110_lower.tess` 以 `MirVar`/`MirOwnedNested` 四数组 `nested_parents/nested_offsets/nested_indices/nested_tys` 与 `&var MirOwnedNested` 递归收集逐指令镜像。新增 `deep_nested_object_reclaim.tess`/`deep_nested_object_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次三层嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十二切片（0.5.106）整体重赋值的嵌套对象槽释放与重新登记**：局部对象绑定发生整值重赋值（`r = <新值>`）时，先读取旧绑定的 `nested_slots`/`nested_escaped` 并传入 `release_agg_slot`，使被替换旧值的嵌套对象树按既有后序路径释放（身份未逃逸时）；旧绑定 `nested_escaped` 时跳过旧树释放（仅释放根直接数组与根块，泄漏安全）；对控制流体外绑定的重赋值继续路径敏感地不释放旧值并保持 `escaped`。新值由新构造表达式产生时调用 `owned_nested_slots` 重新登记嵌套槽并复位 `nested_escaped`，借用来源与 `Call`/方法结果不登记。自举端 `110_lower.tess` 的 `lower_assign` 整值重赋值分支拷贝旧四数组与 `nested_escaped`，在旧 `owned_obj` 根直接数组释放前逐指令镜像 `emit_nested_children_release`，新值侧重新登记四数组。不新增 MIR 指令/runtime 符号；新增 `nested_object_reassign.tess`/`nested_object_reassign_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内重赋值三层嵌套对象在 128 MiB 上限内完成。

- **M23C 第五十三切片（0.5.107）结构体字段赋值的嵌套对象旧槽释放与新槽登记**：`lower.rs` 新增 `agg_binding_state` 与 `try_replace_nested_field`；局部结构体对象的直接字段赋值（`r.field = <新构造表达式>`）在根绑定 `owned_obj`、未 `escaped`/`nested_escaped`/`binding_is_outer` 时，定位根字段槽并调用 `release_nested_object` 后序释放旧嵌套子树，移除旧槽子树并重映射保留槽的 parent 索引，再调用 `owned_nested_slots` 追加新槽并更新 `VarInfo.nested_owned`/`AggBinding.nested_slots`；成功路径不再 `mark_struct_escape(&target)`，`lower_place` 的字段路径移除无条件 `mark_nested_escape` 并由 `&` 字段取址与其他未替换字段赋值路径补回。自举端 `110_lower.tess` 新增 `replace_nested_field_slots` 逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `nested_field_reassign.tess`/`nested_field_reassign_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内三层字段替换在 128 MiB 上限内完成。
- **M23C 第五十四切片（0.5.108）嵌套路径字段赋值的嵌套对象旧槽释放与新槽登记**：`lower.rs` 新增 `field_path_name` 与 `Lowerer.suppress_nested_escape`（`lower_place` 字段路径求址期间抑制 `mark_nested_escape`，未替换路径回退补回）；泛化 `try_replace_nested_field` 支持任意结构体字段链 `r.a.b = <新构造表达式>`：逐段解析偏移/类型并校验中间对象为结构体值，在旧槽中按 `parent → offset` 链定位父槽与目标槽（父槽链缺失回退泄漏安全），释放旧目标子树、移除目标子树并重映射保留槽，登记被替换字段自身槽（`parent` 为重映射后的父槽或 `-1`）并将新构造值的顶层槽挂到该字段槽、内部槽按新槽偏移重挂；同时修复第五十三切片直接字段替换只追加内部槽而缺少被替换字段自身槽的登记问题。自举端 `110_lower.tess` 新增 `collect_field_path`/`resolve_struct_field_path` 并逐指令镜像 `replace_nested_field_slots`。不新增 MIR 指令/runtime 符号；新增 `nested_field_path_reassign.tess`/`nested_field_path_reassign_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内嵌套路径替换在 128 MiB 上限内完成；`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十五切片（0.5.109）嵌套对象逃逸标记按槽精确化**：`lower.rs` 新增 `drop_nested_slot_path` 与 `mark_nested_escape_whole`，`mark_nested_escape` 对字段路径按 `field_path_name` 逐段解析偏移并沿 `parent → offset/index` 链定位目标槽，移除目标槽及其后代并重映射保留槽 parent 索引（被别名化子树泄漏安全，根与兄弟子树照常释放）；字段链为空、根路径或非字段 place 退回整树 `nested_escaped`；`lower_field` 接收者降级期间保存/置位/恢复 `suppress_nested_escape` 并将读取逃逸标记改为完整表达式，`lower_unary` 的 `&` 与 `lower_assign` 未替换字段写回退分别改标记 `operand`/`target`。自举端 `110_lower.tess` 重写 `mark_nested_escape` 并逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `nested_field_escape.tess`/`nested_field_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内字段读取别名按槽逃逸在 128 MiB 上限内完成；`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十六切片（0.5.110）枚举 match 嵌套对象逃逸按载荷槽精确化**：`lower.rs` 新增 `remove_nested_slot_targets`、`collect_match_pattern_targets` 与 `mark_match_nested_escape`，`lower_match` 以分支模式收集被载荷绑定别名化的槽目标（顶层与嵌套变体按 tag/载荷下标定位，通配/单元变体/标量绑定不产生目标，多分支取并集），移除目标槽及其后代并重映射保留槽 parent 索引；字段路径 scrutinee 先解析 base 槽，非 place/非枚举 base/无法解析模式回退 `mark_nested_escape`。自举端 `110_lower.tess` 新增 `find_nested_slot`/`remove_nested_target_slots`/`collect_match_pattern_targets`/`mark_match_nested_escape` 逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `match_payload_escape.tess`/`match_payload_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内匹配仅绑定一个载荷而同时释放两个兄弟载荷在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十七切片（0.5.111）根对象取址嵌套对象逃逸标记**：`lower_unary` 的 `UnaryOp::Ref` → `ExprKind::Path` 分支在 `lower_place` 前调用 `mark_nested_escape(operand)`，`&r`/`&var r` 根绑定将整棵嵌套对象槽表标记 `nested_escaped`（被借用子树泄漏安全、根对象本体仍 `tess_free`），`&r.field` 字段路径继续沿用按槽精确移除；自举端 `110_lower.tess` 同步在 `&`/`&var` 的 `EPath` 分支调用 `mark_nested_escape` 逐指令镜像。不新增 MIR 指令/runtime 符号；新增 `borrow_root_escape.tess`/`borrow_root_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内大根对象取址返回小嵌套别名仍释放根对象块并在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十八切片（0.5.112）Option/Result 载荷提取嵌套对象逃逸按载荷槽精确化**：`lower.rs` 新增 `option_result_enum_base` 与 `mark_nested_payload_escape`；`lower_try` 在 `?` 操作数为 place 时于降级期间设置 `suppress_nested_escape`，完成后从归属绑定槽表移除 tag 0/载荷下标 0 的目标槽及其后代并重映射保留槽 parent 索引；`lower_method_call` 对 `Option`/`Result` 的 `unwrap`/`unwrap_err` 同样暂缓接收者降级期间的字段逃逸标记，并按目标 tag（`unwrap` 为 0、`unwrap_err` 为 1）/载荷下标 0 精确移除载荷槽，枚举根块、外层结构体根与兄弟槽照常释放；无法解析的 place、字段链或非 Option/Result 编码回退 `mark_nested_escape`，对象结果再补 `mark_struct_escape` 保持泄漏安全；自举端 `110_lower.tess` 新增 `mark_nested_payload_escape` 并在 `lower_try` 与 `EMethod` 逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `payload_extract_escape.tess`/`payload_extract_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，500k 次循环内 64 字段持有者字段路径 `?`/`unwrap` 提取小载荷在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十九切片（0.5.113）调用实参与对象返回值方法接收者的嵌套对象字段逃逸按槽精确化**：`lower.rs` 新增 `mark_object_arg_escape`，对非空字段路径且类型为不携带 `Map` 的对象值表达式调用 `mark_nested_escape`（仅移除目标槽子树并重排保留槽 parent 索引），根对象、父对象与兄弟槽照常释放；根路径、非对象值、携带 `Map` 类型与无法解析类型回退 `mark_struct_escape` 整根泄漏安全。替换 `lower_call` 通用/枚举构造/`some`/`ok`/`err` 实参循环与 `retain_carried_args`、`lower_method_call` 实参循环及对象返回值方法接收者（含 `Option`/`Result` 载荷提取回退路径）；自举端 `110_lower.tess` 新增 `mark_object_arg_escape` 并在 `EMethod`/`lower_call` 对应调用点逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `call_arg_escape.tess`/`call_arg_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环按值传递嵌套字段实参在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十切片（0.5.114）容器/聚合写入来源的嵌套对象字段逃逸按槽精确化**：`lower.rs` 的 `mark_object_arg_escape` 对非空字段路径补充分支——标量类型字段投影直接返回（不再整根逃逸），不携带 `Map` 的对象值字段投影调用 `mark_nested_escape` 仅移除目标槽子树并重排保留槽 parent 索引，根对象、父对象与兄弟槽照常释放；根路径、携带 `Map`/数组类型与无法解析类型回退 `mark_struct_escape`。替换 `lower_array` 元素、`lower_array_repeat` 元素、`lower_struct_literal` 字段/默认值、数组下标赋值、内置数组 `push`/`set` 实参与结构体字段赋值（替换/未替换分支）右值的逃逸标记；自举端 `110_lower.tess` 新增 `is_scalar_mir_ty` 并镜像 `mark_object_arg_escape` 与上述调用点。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `container_escape.tess`/`container_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内结构体字面量字段与数组字面量写入嵌套字段来源在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23C 第六十一切片（0.5.115）未替换嵌套字段写入的目标根逃逸按槽精确化**：`lower.rs` 的 `lower_assign` 在目标字段替换失败（右值为非新构造表达式）且目标类型为不携带 `Map` 的对象值时，不再对赋值目标根绑定调用 `mark_struct_escape`，改由末尾既有的 `mark_nested_escape(target)` 从归属绑定槽表移除目标字段槽及其子树（被覆盖的旧子树泄漏安全），赋值目标根对象、父对象与兄弟槽照常释放；携带 `Map` 的目标字段类型与非对象目标（数组字段等）保留整根逃逸回退，右值继续走 `mark_object_arg_escape`/`mark_array_escape`。自举端 `110_lower.tess` 同位置按 `is_object_value_ty(place.ty) && !aggregate_carries_map_ty(place.ty)` 条件逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `nested_field_write_escape.tess`/`nested_field_write_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内借用字段投影覆盖嵌套字段在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十二切片（0.5.116）复制型非标量字段投影逃逸短路精确化**：`lower.rs` 的 `mark_object_arg_escape` 在标量字段投影短路匹配中加入 `MirTy::String` 与 `MirTy::FnPtr(..)`，复制型非标量字段投影（字符串句柄与函数指针）通过调用实参、方法实参与容器/聚合写入来源传递时不再整根标记目标根绑定逃逸，根对象、父对象与兄弟槽照常释放；Map 携带类型、数组字段投影、根路径与无法解析类型仍回退 `mark_struct_escape`。自举端 `110_lower.tess` 的 `is_scalar_mir_ty` 同步增加 `MString`/`MFnPtr` 分支并逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `copy_field_escape.tess`/`copy_field_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环传递/存储字符串与函数指针字段在 128 MiB 上限内完成。
- **M23C 第六十三切片（0.5.117）携带 Map 的字段投影逃逸按快照槽精确化**：`lower.rs` 的 `AggSnapshot` 增加 `escaped` 标记，`release_agg_binding` 跳过已逃逸快照；新增 `mark_map_snapshot_escape` 按 `field_path_name` 对归属绑定的 Map 快照做路径前缀匹配（同步更新 `VarInfo.agg` 与 scope frame 快照）；`mark_object_arg_escape` 对 `Map`/携带 `Map` 字段投影：对象值先 `mark_nested_escape` 移除嵌套槽子树，快照命中则仅跳过匹配快照并保留根对象、兄弟槽与非匹配快照释放，未命中回退 `mark_struct_escape`；`update_struct_map_snapshot` 跳过已逃逸旧快照释放并重置新快照 `escaped=false`。自举端 `110_lower.tess` 增加 `MirVar.snap_escaped` 与 `MirMapField.path`（点分路径，槽名保持下划线不变）并逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `map_field_projection_escape.tess`/`map_field_projection_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环经 `r.m`/`r.inner.m` 字段投影传参在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十四切片（0.5.118）泛型调用实参逃逸标记补齐**：`lower.rs` 的 `lower_call` 在泛型自由函数、泛型关联方法（`Type::method`）与 impl 级泛型关联调用（`Box::make`）三个早返回分支中，于实参降级后、`Call` 发射前补齐 `mark_object_arg_escape`/`mark_agg_array_escape`/`mark_array_escape` 三连标记，与普通调用及自举端 `110_lower.tess` 的 `skip_escape` 统一标记逐指令对齐；修复泛型调用返回/转存实参别名（根对象、嵌套字段、`Map` 字段快照）后源作用域释放导致的 MIR 分歧与悬垂读取。自举端既有统一标记无需改动。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `generic_call_arg_escape.tess`/`generic_call_arg_escape_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环经泛型调用传递 `r.m` 字段投影在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23C 第六十六切片（0.5.120）Option/Result 载荷数组提取返回值复制语义补齐**：`lower.rs` 新增 `array_payload_extract_expr`（`unwrap`/`unwrap_err` 且接收者静态或实际类型为 `Option`/`Result`，含括号递归），`lower_return` 在返回不携带 `Map` 的数组值且表达式为该类载荷提取时先调用 `clone_array_value`（`tess_array_clone`）再释放源绑定，修复本地 `Option`/`Result` 返回载荷数组（如 `return o.unwrap()`）时源对象先回收直接数组载荷外壳导致返回数组悬垂；直接局部/参数数组返回继续转移外壳，携带 `Map` 的提取沿用既有 `aggregate_carries_map` 克隆路径。自举端 `110_lower.tess` 新增 `is_option_result_ty` 与同名方法并在 `lower_return` 逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `array_payload_return.tess`/`array_payload_return_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，500k 次循环返回 `Option<[Int]>` 载荷数组在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十五切片（0.5.119）数组字段/下标投影返回值复制语义补齐**：`lower.rs` 新增 `array_projection_expr`，`lower_return` 在返回不携带 `Map` 的数组值且表达式为字段/下标投影（含括号包裹）时先调用 `clone_array_value`（`tess_array_clone`）再释放源绑定，修复本地构造结构体/枚举返回数组字段/下标元素时源对象先回收直接数组字段/载荷外壳导致返回数组悬垂；直接局部/参数数组返回继续转移外壳，Map 携带数组投影沿用既有 `aggregate_carries_map` 克隆路径。自举端 `110_lower.tess` 新增同名助手并在 `lower_return` 逐指令镜像。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `array_field_return.tess`/`array_field_return_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，500k 次循环返回结构体数组字段在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23D 第七切片 Win64 `__chkstk` 式栈探测（0.5.85）**：`backend/x86_64.rs` 在 Win64 函数帧 `frame > 4096` 时，于 `pushq %rbp; movq %rsp, %rbp` 与单次 `subq $frame, %rsp` 之间内联逐页探测（`%r11` 保存负偏移，`testq (%rsp, %r11), %r11` 逐页触页，`subq $4096, %r11` 与 `cmpq $-<frame>, %r11` + `jg` 循环），只改 `%r11`、不改 `%rsp`，`.pdata` 的 `UWOP_ALLOC_*` 仍记录单次 `subq` 末尾；`compiler-tess/src/120_target.tess` 新增 `probes_stack`、`130_asm.tess` 逐字符镜像。`link/pe.rs` 的 `SizeOfStackCommit` 由 8 MiB 恢复 Windows 默认 `0x1000`（`SizeOfStackReserve` 保持 8 MiB），撤销第三十切片的提交规避。SysV 目标不发射探测、既有汇编字节不变；`compiler/tests/m23d_windows.rs` 以约 120 个整型局部的大帧夹具断言双端 `--emit-mir`/`--emit-asm` 逐字节一致、探测序列存在、双端产物输出一致与 PE 头字段。

- **M24 第八切片 收口：`--link-object` 与自举别名/常量（0.5.77）**：新增 `tessc build --link-object <path>`（可重复）把额外目标文件交给自研链接器；`compiler-tess/build.ps1` 用它合并 `tessc res` 的 COFF `.rsrc` 对象（原始 `--link-arg` 仍以 `E4020`/退出码 2 拒绝），修复 `verify.ps1` 首步失败。自举端 `compiler-tess/src/110_lower.tess` 补齐类型别名展开（`collect_structs` 的别名条目、`find_alias_target`）与模块级常量引用（`collect_consts`/`find_const`），`verify_v04.sh` 自行解析 `TESS_LINK`/`TESS_RUNTIME_ARCHIVE`；自举端 `dap_find_lldb` 删除 `TESS_LLVM_PREFIX`/`LLVM_SYS_231_PREFIX` 探测。验收：`tests/m22l.rs` 新增 CLI 级 PE 资源合并/运行/`--link-arg` 拒绝断言；Windows x86-64 全量 `cargo test` 与 `verify.ps1` 通过，v0.4 `types` 夹具恢复一致；Linux 专属套件仍需 Linux x86-64 复跑。M24 仍进行中。

- **M22N PE 导出表读取与 `abi verify` Windows 路径（0.5.24）**：新增 `obj/pe.rs` 的 PE32+ 只读解析器，校验 DOS/`PE\0\0`/`Machine=0x8664`/PE32+ 可选头与 `IMAGE_FILE_DLL`，解析节区表、RVA→文件偏移、`.edata` 导出目录（DLL 名、EAT、名称 RVA 表、序号表、`Base + 索引` 序号），以 `IMAGE_SCN_MEM_EXECUTE` 判定函数导出并按名称排序；`abi.rs` 抽取格式中立的 `LibraryImage`，ELF 与 PE 共用 `verify_contract_in_library`（保留 `verify_contract_in_image`，新增 `verify_contract_in_pe_image`），内嵌清单优先搜索 `.rodata`/`.rdata`/`.data`；`abi verify --library` 按 `MZ` 魔数分派，非 PE/截断/非 DLL 退出 2，清单/导出不匹配退出 1。验收：`tests/m22n.rs` 覆盖导出排序/序号/函数判定、`.rdata` 清单、成功校验、哈希/版本/导出篡改、非 PE/截断/EXE 失败闭合。
- **M22O Windows x64 文件系统运行时（0.5.25）**：`runtime/platform/windows/shim.s` 新增 `tess_rt_open/close/lseek/unlink/rmdir/getdents64/error_buffer/error_default` 与路径转换、错误映射助手，用 kernel32 W API（`CreateFileW`/`ReadFile`/`WriteFile`/`SetFilePointerEx`/`DeleteFileW`/`RemoveDirectoryW`/`GetFileAttributesW`/`FindFirstFileW`/`FindNextFileW`/`MultiByteToWideChar`/`WideCharToMultiByte`）实现 `fs.tess` 所需的 POSIX 形状原语，UTF-8 ↔ UTF-16 转换；`tessrt.lib` 纳入 `fs.obj`，`std::fs` 的读写/复制/存在/目录判定/删除/列目录在 Windows x64 走自研 runtime。MIR 降级新增 `std::fs` 内建调用（字符串 `(data,len)` 编组、`Result` 以显式控制流与栈槽合并构造、`tess_cstr_len` 生成 `Error` 消息），并修复 `[T].len` 的 MIR 结果类型。目录枚举使用单线程单上下文（`std::fs` 不暴露目录句柄），列出记录由垫片合成 `dirent64`，`fs.tess` 继续负责过滤点号项与排序；`DeleteFileW` 对目录返回 `ACCESS_DENIED` 时映射为 `EISDIR` 以触发 `rmdir` 回退。已知边界：路径按 UTF-8 解释，非 ASCII 命令行参数仍需 `chcp 65001`；不支持符号链接语义。验收：`tests/m22o.rs` 在空 `PATH` 与失效 `TESS_AS`/`TESS_CC` 下覆盖往返、复制、存在/目录判定、排序与点号项过滤、空目录删除、错误文本、两遍构建逐字节一致。

- **M22P Windows x64 进程运行时与 `std::process`（0.5.26）**：`runtime/core/process.tess` 改为调用平台中立的 `tess_rt_pipe`/`tess_rt_spawn_shell`/`tess_rt_spawn_program`/`tess_rt_wait4`/`tess_rt_poll`/`tess_rt_set_noinherit`/`tess_rt_shell_quote_char`。`runtime/platform/windows/shim.s` 用 kernel32 实现：`CreatePipe`（可继承句柄与 64 位槽）、`CreateProcessW`（`STARTUPINFOW`/`PROCESS_INFORMATION`、UTF-8→UTF-16、`cmd.exe /C call` 与 MSVCRT 双引号拼接）、`PeekNamedPipe`/`GetFileType`/`WaitForSingleObject`/`GetExitCodeProcess`（退出码编码为 `code << 8` 并关闭进程句柄）与 `SetHandleInformation`；`runtime/platform/linux/shim.s` 以 fork+execve 保持 `/bin/sh -c` 与 `sh -c 'exec "$0" "$@"'` 语义并在子进程关闭 3..255 描述符。`kernel32.imports` 增加 `CreatePipe`/`GetFileType`/`PeekNamedPipe`/`SetHandleInformation`，`tessrt.lib` 纳入 `process.obj`；MIR 降级新增 `std::process` 的 `run`/`spawn`/`poll`/`read`/`write`/`wait`/`close_stdin`/`stdin_read`/`stdout_write` 与 `Output { code, stdout, stderr }` 字段访问。同时修正 Win64 汇编器的 SIB 扩展索引 REX.X（`r8`–`r15` 作 index）与 `ReadFile`/`WriteFile` 返回长度只读 32 位的问题。已知边界：Windows 退出码按 `(code & 0xFF) << 8` 编码，>255 被截断；Windows 控制台/命令行仍受代码页影响。验收：`tests/m22p.rs` 在空 `PATH` 与失效 `TESS_AS`/`TESS_CC` 下覆盖 `process::run` 捕获/失败退出、`spawn`+`poll`+`read`+`write`+`close_stdin`+`wait` 管道交互、两遍构建确定性、归档成员与双平台垫片汇编。

- **M22Q Windows x64 cdylib 代码生成（0.5.27）**：`tessc build --lib`/`abi --lib` 在 Windows 宿主把导出契约编译为 PE32+ DLL，不调用 clang/LLVM/`as`/`cc`。包装按 Win64 规则生成：16 字节 `TessStrView`/`TessSliceView` 参数由调用方按引用传递，包装从视图指针载入 `{data,len}` 后复用 Unix 侧的校验/复制/释放路径；`TessStatus` 返回 `eax`，`out_ret` 为普通指针参数；`tess_abi_info`/`tess_abi_last_error`/`tess_abi_string_view`/`tess_abi_array_view` 经隐藏 sret 指针写回 16 字节视图（Win64 超过 8 字节的聚合不走 `rax:rdx`）。panic 边界由 `runtime/platform/windows/ffi_guard.s` 的自研 `setjmp`/`longjmp` 实现（保存 `rbx/rbp/rdi/rsi/r12-r15`、`rsp`、`rip`，不依赖 MSVCRT；后端不使用 `xmm6-xmm15`，为该切片的已声明边界），panic 在包装内返回状态 1 并经 `tess_abi_last_error` 暴露错误 JSON。`tessrt.lib` 纳入 `ffi_guard.obj`（仍不含 `plugin.obj`/`plugin_os.obj`）。验收：`tests/m22q.rs` 覆盖 PE 头/`IMAGE_FILE_DLL`/`.edata` 导出表、内部符号隐藏、`abi verify --library`、两遍逐字节一致、`--debug`/`--link-arg` 失败闭合，以及 `LoadLibraryW`/`GetProcAddress` 端到端调用 `add`/`greet`（视图参数）/`always_ok`/`always_err`（状态 3）/`boom`（状态 1 + 错误记录）/`version`/`info` 与 `&Struct`/`&[Int]` 导出。

- **M22R Windows x64 plugin 运行时与桥接（0.5.28）**：新增 `runtime/platform/windows/plugin_os.s`，以 kernel32 `LoadLibraryW`/`GetProcAddress`/`GetLastError`/`FormatMessageW`/`WideCharToMultiByte`/`MultiByteToWideChar` 实现 `tess_rt_plugin_os_open`/`symbol`/`error`、`tess_rt_plugin_state`/`sha256_k` 与 `tess_rt_plugin_call_version`/`call_info`/`call_last_error`（16 字节视图按 Win64 隐藏 sret 经 `rcx` 写回）。路径 UTF-8→UTF-16 写入静态缓冲，加载失败文本由 `FormatMessageW` + `WideCharToMultiByte` 生成；`kernel32.imports` 增加 `FormatMessageW`。`tessrt.lib` 纳入 `plugin.obj`/`plugin_os.obj`，Windows 目标不再排除 `plugin.tess`。`compiler/src/bridge.rs` 支持 Win64：`TessStrView`/`TessSliceView` 参数按引用传递（每次调用用 `tess_alloc(16)` 承载 `{data,len}` 并在调用后释放）、新增 Win64 版 `tess_bridge_str_fields`/`array_fields`/`from_status_view`（rcx/rdx/r8、32 字节 shadow、`tess_abi_last_error` 隐藏 sret）；移除 Windows + plugin 的 `E4020`。验收：`tests/m22r.rs` 在空 `PATH` 与失效 `TESS_AS`/`TESS_CC` 下覆盖归档成员与两遍确定性、dynamic/static 插件宿主、`&String` 视图与 `String` 返回值复制、panic 状态 1104、R1101/R1103/R1105，以及 `abi verify --library` 对 PE32+ 插件 DLL 的静态校验。

- **M22S Linux ELF lazy binding（0.5.29）**：`compiler/src/link/mod.rs` 对动态可执行文件与 `--shared` 共享库移除 `DF_BIND_NOW`/`DT_BIND_NOW`/`DT_FLAGS_1`，改为标准惰性 PLT：`PLT0` 以 `push GOT[1]` + `jmp *GOT[2]` 进入加载器解析器，每导入 16 字节 `jmp *GOT`/`push index`/`jmp PLT0` 桩；`R_X86_64_JUMP_SLOT` 保持按需解析，GOT[0]=`.dynamic`、GOT[1]/GOT[2] 由加载器填充、槽初值指向桩内 `push`（`ET_DYN` 由加载器加装载基址）。动态表保留 `DT_PLTGOT`/`DT_JMPREL`/`DT_PLTRELSZ`/`DT_PLTREL`，可执行文件动态项数 14→11、共享库导入分支 8→5。验收：`tests/m22s.rs` 校验动态段无立即绑定标签、PLT0/桩字节、GOT 初值、`dlopen(RTLD_LAZY)` 调用、动态可执行文件运行与两遍逐字节一致；既有 `link.rs`/m22d/m22f/m22g 回归通过。

- **M22T Windows x64 DWARF 调试信息（0.5.30）**：`compiler/src/debug.rs::attach` 接受 COFF x64 对象，仅 ELF64 追加 `.eh_frame`；Windows 生成 `.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str` 并使用既有 `.pdata`/`.xdata` 回溯。`compiler/src/link/pe.rs` 预扫描并按名合并 `SectionKind::Debug` 为 `CNT_INITIALIZED_DATA|MEM_READ|MEM_DISCARDABLE` 输出节（附在固定输出节之后，节表按 RVA 稳定排序），`Abs64` 调试重定位按 `IMAGE_BASE+RVA` 写入并登记 `DIR64`；PE 节头用 `/offset` 长名，文件尾追加非标准 COFF 字符串表（`PointerToSymbolTable` 指向表首、`NumberOfSymbols=0`），供 LLDB/GDB 读取完整 `.debug_*` 名称（不生成 PDB）。`compiler/src/codegen.rs` 删除 Windows `--debug` 的 `E4020`，`build`/`run`/`test --debug` 与 `--emit-obj --debug` 在 Windows x64 可用；插件+debug、cdylib+debug、`--link-arg` 仍失败闭合。`compiler/src/obj/pe.rs` 新增 `read_image`（EXE/DLL，导出目录可选）并解析 `/offset` 长节名，`read_dynamic` 保持 DLL 严格校验。验收：`tests/m22t.rs` 覆盖 PE 调试节与长名、`.debug_line` 的 `DW_LNE_set_address` 落在 `.text` VA、程序运行、两遍逐字节一致、非调试无 `.debug_*`、`--emit-obj --debug` COFF 与 `test --debug`；`tests/m22j.rs`/`tests/m22m.rs` 旧“拒绝 debug”断言同批更新。`tess dap` 的构建阶段可用，实际调试仍依赖本机 `lldb-dap`。

- **M22U Windows x64 控制台输出（0.5.31）**：`runtime/platform/windows/shim.s` 的 `tess_rt_write` 在 fd 1/2 经 `GetStdHandle` 取句柄后调用 `GetConsoleMode` 判定是否为控制台；控制台句柄中含非 ASCII 字节时，`tess_console_encode` 用 `MultiByteToWideChar(CP_UTF8, 0, ...)` 转换到 `VirtualAlloc` 暂存区，`WriteConsoleW` 按 8192 单元分块写出（短写按已写单元推进），完成后 `VirtualFree`；纯 ASCII 缓冲与重定向到管道/文件/无控制台的句柄继续走 `WriteFile`，保持原始 UTF-8 字节与可捕获性。`kernel32.imports`/`KERNEL32_IMPORTS` 增加 `GetConsoleMode`。`runtime/core/panic.tess` 的 JSON 转义器把连续非转义字节合并为一次 `rt_write`，避免多字节 UTF-8 被逐字节调用拆分。验收：`tests/m22u.rs` 覆盖白名单/垫片结构、`tess_console_encode` 的 ASCII/2/3/4 字节与非法序列码元（含代理对）、管道下精确 UTF-8 输出、PE 导入名与中文 JSON panic 消息。

- **M22V 局部变量 DWARF（0.5.32）**：`MirLocal` 新增 `debug` 标记（参数走 `MirParam`，内部降级临时槽不暴露），后端在 `--debug` 下发射 `.tessdbgvar <函数> <p|v> <偏移> <大小> <编码> <类型标签> <名称>`，自研汇编器收集为 `DebugInfo.vars`；`debug.rs` 新增带子节点 subprogram 与 `DW_TAG_formal_parameter`/`DW_TAG_variable`/`DW_TAG_base_type`/`DW_TAG_pointer_type`，帧基址 `DW_OP_reg6`（rbp）、位置 `DW_OP_fbreg -offset`、类型 `DW_FORM_ref4` 指向 CU 内类型 DIE；标量按精确宽度与 `DW_ATE_*` 编码，字符串/数组/结构/枚举/函数指针按 8 字节不透明指针描述；变量作用域为函数级，不生成 `.debug_ranges`/PDB。验收：`tests/m22v.rs` 覆盖参数/用户局部 DIE、类型引用、负 `fbreg` 偏移、内部临时不泄漏、运行、两遍确定性与非 debug 无调试节。
- **M22W 局部变量作用域区间（0.5.33）**：嵌套词法作用域（块、`for`/`for-in` 变量、`match` 绑定）的源码级局部生成 `.debug_loc` 位置列表，`DW_AT_location` 使用 `DW_FORM_sec_offset`（abbrev 8）；列表以基址选择项绑定所属函数（`Abs64` 重定位），起止偏移相对函数起点并内联 `DW_OP_fbreg` 表达式。MIR `MirLocal` 新增 `scope`（起止块/指令），`lower.rs` 用词法作用域帧记录区间，后端按位置发射 `.tessdbgscope`，汇编器收集为 `DebugInfo.scopes`；`.tessdbgvar` 记录追加槽号以关联位置列表。ELF extras 分支新增 `SECREL` 节内偏移解析，PE `SECREL` 补上输入节放置偏移。函数体顶层局部与参数保持表达式位置；无嵌套局部不输出 `.debug_loc`。验收：`tests/m22w.rs` 覆盖位置列表、基址/区间/表达式、顶层与参数表达式位置、`.tessdbgscope`、非 debug 无 `.debug_loc`、运行与两遍确定性。
- **M22X Windows 结构化异常表静态校验（0.5.40）**：`obj/pe.rs` 在读取 PE32+ 映像时解析异常目录与 `.pdata`/`.xdata`，校验 `RUNTIME_FUNCTION` 范围（可执行节、`begin<end`、按 `begin` 递增）、`UNWIND_INFO`（版本 1/2、标志低 3 位、`CountOfCodes`≤15、帧寄存器/偏移、`UWOP_SET_FPREG` 需帧寄存器）与 `UNWIND_CODE`（操作 0–10、槽数含 `UWOP_ALLOC_LARGE`/`UWOP_SAVE_*` 额外槽、偏移降序且不超过序言、`UNW_FLAG_CHAININFO` 链记录递归校验且禁止自链）；结构不合法的 DLL/EXE 由 `read_dynamic`/`read_image` 返回稳定错误，`abi verify --library` 退出 2。同时修正 Rust 与 `compiler-tess/src/150_obj.tess` 的 `encode_unwind_info`：展开码按降序、`CodeOffset` 取指令结束偏移（1/4/prologue_size）、`UWOP_ALLOC_LARGE` 额外槽计入 `CountOfCodes`、帧寄存器字节 `0x05`（rbp/offset 0）；`tests/m22x.rs` 覆盖编译器产物、大栈帧、篡改拒绝与两遍确定性。
- **M21A runtime 先行切片（0.5.2）**：新增 `unsafe` 内存内建（`ptr_from_int`/`ptr_to_int`/`ptr_add`/`load_u8`/`store_u8`/`load_i64`/`store_i64`/`memcpy`/`memmove`/`memset`，块外使用报 `E4008`）、MIR `MemCopy`/`MemMove`/`MemSet` 与宽窄 `load`/`store`、`obj::archive`（确定性 GNU `ar` 写入器，含符号索引）、`tessc build-runtime`、`runtime/core/mem.tess`（固定 64 KiB 竞技场 + 首次适配空闲链表）与 `runtime/platform/linux/shim.s`。
  - `tessc build-runtime --target <triple> [-o <archive>]`：Linux x86-64 宿主产出 `runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a`（M21A 起），Windows x86-64 宿主产出 `runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib`（M22M 起，COFF archive，成员为 mem/string/format/array/panic/io/path/cli/ffi + shim/start；M22O 起增加 `fs`、M22P 起增加 `process`、M22Q 起增加 `ffi_guard`、M22R 起增加 `plugin`/`plugin_os`）；交叉目标报 `E4020`。
  - 默认 `build`/`run` 不再编译或链接 `runtime.c`（v0.5 M24 删除）。
- **M21B runtime 第二切片（0.5.4）**：`runtime/core/mem.tess` 改为 mmap 按需增长的首次适配分配器（16 字节对齐、块切分、相邻空闲块合并、>64 KiB 独立 mmap 并在释放时 munmap）；`runtime/platform/linux/shim.s` 新增 `tess_rt_mmap`/`tess_rt_munmap` 系统调用；新增 `runtime/core/string.tess`（`tess_str_new/retain/release/len/concat/eq/cmp/contains/starts_with/ends_with/trim/to_upper/to_lower`，`TessStr {rc,len,data}` 与 `runtime.c` 一致）与 `runtime/core/format.tess`（`tess_i64_to_str`/`tess_bool_to_str`/`tess_char_to_str`，char 走 UTF-8 与 U+FFFD）。`build-runtime` 按模块独立编译并归档 `mem.o`/`string.o`/`format.o`/`shim.o`/`start.o`，跨模块调用经注入 extern 解析；归档两遍逐字节一致，C 探针覆盖分配/合并/大块/多块、字符串与标量格式化。
  - 后续切片：array 与浮点格式化已由 M21C 交付，panic/io/path 已由 M21D 交付，fs/cli 已由 M21E 交付，process 与 `--rebuild-runtime` 已由 M21F 交付，ffi 已由 M21G 交付，FFI 守卫已由 M21H 交付，plugin 模块已由 M21I 交付；Linux 默认链接由 M22D 交付，Windows 内存/IO/退出/命令行垫片与默认链接由 M22M 交付，Windows `fs` 由 M22O、Windows `process` 由 M22P 交付、Windows cdylib 由 M22Q 交付、Windows `plugin` 由 M22R 交付。
- **M21C runtime 第三切片（0.5.5）**：新增 `runtime/core/array.tess`——Tess 实现的数组 COW 缓冲区（`tess_array_buf_new`/`tess_array_buf_reserve`/`tess_array_release`/`tess_array_release_temp`/`tess_array_clone`/`tess_array_ensure_unique`/`tess_array_slice`/`tess_array_contains_int|str|ptr`/`tess_array_sort`，以及 MIR 辅助 `tess_mir_alloc`/`tess_mir_array_new`/`tess_mir_array_push`），`TessArray {len,data}` 与 `TessArrayBuf {rc,elem_size,cap,is_string,reserved}` 与 `runtime.c` 逐字节一致；`runtime/core/format.tess` 补齐 `tess_f64_to_str`/`tess_f32_to_str`：纯浮点算术的固定精度十进制转换（15/7 位有效数字、四舍六入五成双、`%g` 风格指数规则），不调用 `printf`；`build-runtime` 归档新增 `array.o`。C 探针覆盖数组创建/push/克隆共享/写时复制/切片/contains/排序/`[String]` 载荷释放与浮点格式化对拍 glibc `%.15g`/`%.7g`。
  - 已声明边界：Tess 无法读取 f64 位模式，denormals 以及距 15 位舍入边界仅数 ulp 的数值，末位可能相差 1；常用值与边界值（0、-0、NaN、±Inf、极大/极小）逐项对齐。
- **M21D runtime 第四切片（0.5.6）**：新增 `runtime/core/panic.tess`（`tess_set_loc`/`tess_set_json_errors`/`tess_frame_push`/`tess_frame_pop`/`tess_panic`/`tess_panic_overflow`/`tess_panic_div_zero`/`tess_panic_bounds`，人类可读与 JSON Lines 报告、帧栈、退出码 1 与 `runtime.c` 对齐）、`runtime/core/io.tess`（`tess_io_std_handle`/`tess_io_write`/`tess_io_flush`/`tess_io_read_line`，raw Linux `read`/`write` 系统调用）与 `runtime/core/path.tess`（`tess_path_join`/`basename`/`dirname`/`extension`）；`shim.s` 新增 `tess_rt_write`/`tess_rt_read`/`tess_rt_exit` 与 panic 状态区访问器，`start.s` 不再提供 `tess_set_json_errors` 空桩，`string.tess` 补齐 `tess_str_data`；归档新增 `panic.o`/`io.o`/`path.o`。C 探针覆盖 stdout 写入、非法 fd、`read_line`（CRLF/EOF）、path 四函数、panic 人类可读/JSON 文本、帧栈与退出码。
  - 已声明边界：M21D 时 `tess_last_error` 仍由 `runtime.c` 提供，io 失败只返回空/负值；M21E 已在 `fs.tess` 提供 Tess 端的 `tess_last_error`（`core/io.tess` 尚未接线）；`read_line` 逐字节读取，性能非目标。
- **M21E runtime 第五切片（0.5.7）**：新增 `runtime/core/fs.tess`（`tess_fs_read_text`/`tess_fs_write_text`/`tess_fs_copy`/`tess_fs_exists`/`tess_fs_is_dir`/`tess_fs_remove`/`tess_fs_list_dir` 与 `tess_last_error`，全部经 raw `open`/`read`/`write`/`close`/`lseek`/`unlink`/`rmdir`/`getdents64` 系统调用，`list_dir` 以 `getdents64` 取代 `ls`，跳过点号项并按字节序排序）与 `runtime/core/cli.tess`（`tess_cli_args`/`tess_cli_env`/`tess_exit`/`tess_test_index`）；`shim.s` 新增 CLI 状态区、512 字节错误缓冲区、文件/目录系统调用与 `tess_set_args`（从 `start.s` 迁入，避免 C 探针拉入 `_start`），`start.s` 的 `_start` 现在把内核栈上的 argc/argv 传给 `main`；归档新增 `fs.o`/`cli.o`。C 探针覆盖读写/复制/存在/目录判定/列目录/删除/错误文本与 argv/envp/exit 退出码。
  - 已声明边界：`list_dir` 返回字节序排序且不含点号开头项（对齐 `ls -1` 的 C locale 行为）；`tess_last_error` 对未知 errno 回落 `Unknown error`（glibc 会附加编号）；`read_text` 缓冲区由 `tess_alloc` 分配，调用方须用 `tess_free`。默认 `build`/`run` 仍链接 `runtime.c`。
- **M21F runtime 第六切片（0.5.8）**：新增 `runtime/core/process.tess`——`tess_process_run` 经 `/bin/sh -c` 执行并分别捕获 stdout/stderr，返回 `{code,out,err}`；`tess_proc_spawn` 用 `sh -c 'exec "$0" "$@"'` 保持 `execvp` 的 PATH 查找与 argv 语义；`tess_proc_read_chunk`/`tess_proc_write_str`/`tess_proc_close_stdin`/`tess_proc_wait`/`tess_stdio_poll`/`tess_stdin_read_chunk`/`tess_stdout_write_str` 全部基于 raw `pipe`/`fork`/`dup2`/`execve`/`wait4`/`poll`，不依赖 libc。`shim.s` 新增对应系统调用封装（`wait4` 的第四参数按 syscall ABI 移入 `r10`），归档新增 `process.o`。新增 `build`/`run`/`test --rebuild-runtime`：编译前重建 `runtime/prebuilt/<triple>/libtessrt.a`，忽略 `-o`；默认链接仍使用 `runtime.c`。C 探针覆盖 shell 捕获（code/out/err）、spawn+stdout poll+wait、stdin 写入+close+EOF、stdin EOF 与 stdout 写入。
  - 已声明边界：`tess_process_run` 的 shell 语义与 `runtime.c` 一致（经系统 shell）；`TessProc` 为不透明句柄，内部采用 8 字节字段布局；本切片不含 ffi/plugin、Windows 与默认链接切换。
- **M21G runtime 第七切片（0.5.9）**：新增 `runtime/core/ffi.tess`——`tess_ffi_set_error`/`tess_ffi_set_error_from_handle`/`tess_ffi_set_invalid` 按 `runtime.c` 的转义规则构造 `{"code":N,"message":"..."}` 错误记录，`tess_array_from_view` 把借用 C 切片收编为自有 `TessArray`，`tess_abi_string_release`/`tess_abi_array_release` 释放跨界对象，`tess_abi_result_ok`/`tess_abi_result_from_status` 构造 Result/Error 堆对象并做最小 JSON 字段扫描（`message`/`code`，512 字节截断）。`runtime/platform/linux/shim.s` 新增 FFI 状态区与 `tess_abi_last_error`/`tess_abi_string_view`/`tess_abi_array_view`：Tess 内部聚合返回走隐藏 sret，无法表达 C ABI 的 16 字节寄存器返回，故这三个视图由垫片按 SysV `rax:rdx` 实现；归档新增 `ffi.o`。C 探针覆盖字符串/数组视图（含 NULL）、错误 JSON 转义、handle/invalid 错误、`array_from_view` 数据复制与释放、Result 状态 1/2/3/4/其它。
  - 已声明边界：FFI 守卫已由 M21H 交付；plugin 模块已由 M21I 交付，M22B 起 `tessc link` 已支持其 libc `dlopen`/`dlsym`/`dlerror` 动态导入，无需默认 `as`/`cc` 路径。默认 `build`/`run` 仍链接 `runtime.c`。
- **M21H runtime 第八切片（0.5.10）**：新增 `runtime/platform/linux/ffi_guard.s`（`tess_ffi_jmp_buffer`/`tess_ffi_guard_arm`/`tess_ffi_guard_disarm` 与 `longjmp` thunk，独立归档成员 `ffi_guard.o`；仅引用守卫符号的 cdylib/插件包装会拉取它，纯程序不继承 libc）；`shim.s` 把 FFI 状态区扩展为「error 指针 + guard 标志 + jump hook + 256 字节 jmp_buf 缓冲区」，新增无 libc 的 `tess_rt_ffi_guard_active`/`tess_rt_ffi_guard_jump`（经 hook 间接跳转）；`ffi.tess` 新增 `tess_ffi_set_guard_error` 构造 `{"code":"R1xxx","message":"..."}`；`panic.tess` 在报告前接线：守卫激活时记录错误并 longjmp 回 C 包装的 `setjmp`，未激活时保持原人类可读/JSON 报告与退出码 1。C 探针覆盖 overflow/div_zero/bounds 的 longjmp 落回、错误 JSON 精确匹配、二次 arm 复用缓冲区与未 arm 时 panic 仍退出 1。
  - 已声明边界：生成的 C ABI 包装继续在调用现场使用平台 `setjmp`（C 标准要求），`ffi_guard.o` 提供配套 `longjmp`；`tessc link` 的 libc 动态导入、Windows 垫片与默认链接切换仍留后续。默认 `build`/`run` 仍链接 `runtime.c`。
- **M21I runtime 第九切片（0.5.11）**：新增 `runtime/core/plugin.tess`——按 path 缓存插件句柄，`tess_plugin_open` 可选校验文件 SHA-256，经 `dlopen` 加载后检查 `tess_abi_version` 与 `tess_abi_info` 的 `schema`/`layout`/`hash`，错误码对齐 `runtime.c` 的 1101/1102/1103/1105；`tess_plugin_symbol` 解析符号，`tess_plugin_error_result`/`tess_plugin_panic_result` 构造 Result/Error。新增 `runtime/platform/linux/plugin_os.s`：`dlopen`/`dlsym`/`dlerror` 封装、dlsym 函数指针 thunk（Tess 无函数指针类型）、SHA-256 K 表、plugin 状态区与 `tess_plugin_string_view`/`tess_plugin_array_view` 的 16 字节 SysV 视图。`plugin_os.o` 为独立归档成员，仅 `plugin.o` 引用时拉取，纯程序仍无 libc；归档新增 `plugin.o`/`plugin_os.o`。修复后端 `reg_count` 未统计末尾“定义但未使用”的 VReg，避免其帧槽与局部槽 0 冲突。C 探针覆盖 SHA-256 空串/`abc` 向量、文件摘要、插件打开/句柄缓存/缺符号/版本/contract/sha256 错误。
  - 已声明边界：M22B 起 `tessc link` 支持 libc 动态导入，引用 plugin 的可执行文件可直接由自研链接器产出；plugin 程序会拉取 libc（`dlopen`），纯程序不受影响。默认 `build`/`run` 仍链接 `runtime.c`。
- **M3 完整语言**：复用 M1 的表达式类型表（`check::TypeTable`）驱动代码生成，不再重复推导。
  - struct / enum / `match`（字面量、通配、`none`、变体与嵌套绑定、`default`）。
  - 定长与动态数组 `[T]`/`[T; N]`、数组字面量、索引、`for ... in` 与 `for (i in a..b)`；数组方法 `len`/`is_empty`/`get`/`push`/`set`/`pop`。
  - `Option` / `Result` 构造、`?` 错误传播、`unwrap`/`is_some`/`is_none`/`is_ok`/`is_err`/`unwrap_err`。
  - 泛型单态化：泛型函数、泛型结构体/枚举、impl 方法按调用点具体类型懒生成；trait 方法按接收者类型静态派发。
  - 结构体方法（`self` / `&Self` / `&var Self`）、字段访问与赋值、关联函数 `Type::func`、`Error::new`。
  - 最小标准库运行时：`std::cli::{args,exit}`、`std::fs::{read_text,write_text,write_bytes,copy,exists}`、`Error`。
  - `fn main() -> Result<Unit, Error>`：`err` 时打印 `error: <message>` 并以 1 退出。
  - `tess test`：每个 `test` 块编译为独立函数，子进程隔离 panic；默认 TAP，`--format=json` 输出 JSON Lines。
- **M5 性能与前端自举**：
  - 动态数组 `[T]` 改为**引用计数缓冲 + 写时复制（COW）**：值拷贝 O(1) 共享缓冲，`push`/`set`/`sort`/索引赋值前自动 `ensure_unique`；数组局部变量在作用域退出/重赋值时释放缓冲，`[String]` 缓冲归零时递归释放全部字符串载荷。
  - `for ... in` 迭代期间持有缓冲引用，循环体内重赋值不会使迭代失效。
  - M19 后端采用栈槽式寄存器分配，暂无内联、标量替换、逃逸分析与优化 pass（留待 v0.6）；M20 的汇编器不实现短跳转收缩，所有分支固定 32 位位移。
  - 新增 `String + String` 拼接与 `String::chars()` 代码生成，支撑用 Tess 编写字符级前端。
  - **前端自举**：[`../compiler-tess/`](../compiler-tess/) 用 Tess 重写词法 + 语法分析前端（E1xxx/E2xxx、JSONL 诊断），由 `tessc` 构建为 `tess`，在全部语法 fixtures 上与参考实现**错误码 + 行列区间一致**，并能检查自身源码。
- **M4 工具链**：
  - **DWARF**：M22E 起 `tess build --debug` 由自研后端/汇编器/链接器生成 DWARF 4 compile unit、函数 DIE 与逐语句行表（`.debug_abbrev`/`.debug_info`/`.debug_line`/`.debug_str`），并生成最小 `.eh_frame`（`rbp` 帧规则）；M22V 起补充参数/源码级局部变量 DIE（`DW_OP_fbreg` 位置），M22W 起嵌套词法作用域局部使用 `.debug_loc` 位置列表限定可见区间；仍不生成 `.debug_ranges`/PDB，可配合 lldb 下断点单步。
  - **panic 结构化报告**：运行期 panic/溢出/越界/除零输出 `panic[R10xx]: message` + `--> file:line:col` + Tess 层 `stack:`；`--json-errors` 输出 §7.3 JSON 字段（附 `stack`）。
  - **DAP**：`tess dap [<file.tess>]` 构建 `--debug` 产物并代理本机 `lldb-dap` 的 DAP 流；给出源文件时自动注入 `launch` 的 `program`/`args`。
  - **`tess fmt`**：token 级规范格式化（保留注释与空行、幂等），`--check` 仅检查；词法/语法有错时拒绝改写。
  - **`tess doc`**：读取 `///` 文档注释生成 Markdown/HTML API 文档。
  - **标准库补全（CLI 子集）**：`std::cli::env`、`std::io::{read_line,stdin,stdout,stderr,write,flush}`、`std::fs::{remove,list_dir}`、`std::process::run + Output`、`String::{split,parse_int}`、`[T]::{slice,contains,sort}`、`std::path::{join,basename,dirname,extension}`。
  - **自举工具链原语**：为 `compiler-tess` 的目录递归与 DAP 代理补充 `std::fs::is_dir`、`std::string::{byte_slice,byte_find}`、`std::process::{spawn,poll,read,write,wait,close_stdin,stdin_read,stdout_write}`，对应 `runtime/core/*.tess` 的字节级字符串操作与进程管道原语。
- Rust 编译器无第三方依赖；外部工具链仅需 GNU binutils（`as`）与系统 C 编译器（`cc`/`gcc`）。

## 环境要求

- Rust 工具链（edition 2021）。
- **无外部汇编器/链接器依赖**：`tessc build/run/test` 默认使用自研汇编器、`tess-link` 与 `runtime/prebuilt/<triple>` 归档，不再调用 `as`/`cc` 或编译 `runtime.c`（v0.5 M24）。仅部分测试把 GNU `as` 当作指令编码对照。
- 不再需要 LLVM、`clang` 或 `LLVM-C`；Windows 图标/VERSIONINFO 资源由自研 `tessc res`（M22L）编译为 COFF `.rsrc` 并由 PE 链接器合并，不再调用 `llvm-rc`。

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
cargo run -- build -o hello --emit-asm tests/fixtures/run/ok/hello.tess
./hello.exe

# 合并额外目标文件（可重复；例如 `tessc res` 产出的 `.rsrc` 对象）
cargo run -- res -o hello.obj resources/hello.rc
cargo run -- build --link-object hello.obj -o hello.exe tests/fixtures/run/ok/hello.tess

# M3：结构体/枚举/泛型/标准库
cargo run -- run tests/fixtures/run/m3/struct_impl.tess
cargo run -- run tests/fixtures/run/m3/std_args.tess -- Alice

# M3：测试运行（默认 TAP，`--format=json` 输出 JSON Lines）
cargo run -- test tests/fixtures/test/ok.tess
cargo run -- test --format=json tests/fixtures/test/fail.tess

# M4：格式化 / 文档 / 调试
cargo run -- fmt --check tests/fixtures/fmt/messy.expected.tess
cargo run -- fmt tests/fixtures/fmt/messy.tess
cargo run -- doc --format=md -o docs tests/fixtures/doc
cargo run -- build --debug --emit-asm -o hello tests/fixtures/run/ok/hello.tess
cargo run -- dap tests/fixtures/run/ok/hello.tess

# M4：结构化 panic（--json-errors 输出 JSON Lines）
cargo run -- run tests/fixtures/run/err/nested_panic.tess
cargo run -- build --json-errors -o panic.exe tests/fixtures/run/err/panic.tess

# M4：标准库 CLI 子集
cargo run -- run tests/fixtures/run/m4/std_string_vec.tess
cargo run -- run tests/fixtures/run/m4/std_fs_more.tess -- <temp-dir>

# 也可使用 tess 别名
cargo run --bin tess -- run tests/fixtures/run/ok/arith.tess
```

`tess dap` 需要可选的外部 `lldb-dap`：优先 `TESS_LLDB_DAP`，其次从 `PATH` 查找；缺失时以退出码 2 报错。M22E 起调试构建由自研汇编器/链接器完成并生成 DWARF 行表，不再依赖 `as`/`cc`。

退出码：

- `check`：`0` 无错误；`1` 存在编译错误；`2` 参数/IO 错误。
- `build`：`0` 成功；`1` 编译错误；`2` 参数/IO/工具链错误。
- `run`：编译成功后透传程序退出码；`panic` 以 `1` 退出。
- `test`：全部测试通过 `0`；存在失败或编译错误 `1`；参数/IO/工具链错误 `2`。
- `fmt`：成功 `0`；解析/IO 错误或 `--check` 发现未格式化文件 `1`；参数错误 `2`。
- `doc`：生成成功 `0`；编译错误 `1`；参数/IO 错误 `2`。
- `dap`：适配器正常退出透传其退出码；`lldb-dap` 缺失或启动失败 `2`。

## 目录结构

```
compiler/
├── Cargo.toml
├── build.rs            # 只声明 rerun-if-changed（已不再链接 LLVM）
├── src/
│   ├── lib.rs          # check_source / check_source_typed / check_source_full
│   ├── main.rs         # tessc 二进制入口
│   ├── bin/tess.rs     # tess 别名入口
│   ├── cli.rs          # check / build / run / test / fmt / doc / dap 子命令
│   ├── fmt.rs          # M4：token 级规范格式化
│   ├── doc.rs          # M4：/// 文档注释 → Markdown/HTML
│   ├── dap.rs          # M4：DAP 代理（lldb-dap）
│   ├── span.rs         # Pos / Span（offset + 1-based 行列）
│   ├── token.rs        # TokenKind、33 个关键字、Token
│   ├── lexer.rs        # 词法分析（E1xxx）
│   ├── ast.rs          # AST 定义
│   ├── parser.rs       # 递归下降解析（E2xxx）
│   ├── ty.rs           # 语义类型 Ty、整数/浮点种类、类型显示
│   ├── check.rs        # M1：环境收集、名称解析、HM 推导、泛型/trait、穷尽性、借用、TypeTable
│   ├── codegen.rs      # M19/M20：MIR → 汇编 → as/cc；--emit-obj 走自研编码器
│   ├── backend/        # M19：自研 x86-64 System V 汇编发射器
│   ├── asm/            # M20：AT&T 子集解析与 x86-64 机器码编码
│   ├── obj/            # M20：对象模型 + ELF64/COFF x64 写入与读取；M21A 归档库读写
│   ├── link/           # M22A/M22B：ELF64 自研链接器（符号解析/重定位/ET_EXEC；libc 动态导入、PT_INTERP/DYNAMIC、PLT/GOT）
│   ├── bin/tess-objdump.rs # M20：只读对象查看器
│   ├── bin/tess-link.rs # M22A/M22B：自研链接器入口
│   ├── diagnostic.rs   # 诊断结构与人类/JSON 渲染
│   └── json.rs         # 手写 JSON 转义
└── tests/
    ├── frontend.rs     # M0/M1 集成测试 + CLI 测试
    ├── codegen.rs      # M2 端到端测试（无 LLVM；原生后端不可用时跳过）
    ├── backend.rs      # M19 MIR 后端端到端测试（hello/算术/控制流/结构体/枚举/数组）
    ├── obj.rs          # M20 汇编器/目标文件测试（as 字节对拍、链接运行、COFF .pdata、确定性）
    ├── m21.rs          # M21A–M21I：unsafe 内建、build-runtime 归档、分配器/字符串/数组/panic/io/path/fs/cli/process/ffi/FFI 守卫/plugin 链接运行
    ├── link.rs         # M22A/M22B：tess-link 静态与动态导入端到端运行、确定性、未定义/重复符号/目标负例
    ├── m22.rs          # M22C：tess test TAP/JSON、失败隔离、未知用例序号退出 2、普通构建不引入测试
    ├── m22e.rs         # M22E：自研 DWARF/.eh_frame 节、行表、确定性、readelf 解码与无 as/cc 调试构建
    ├── m3.rs           # M3 端到端测试（聚合/泛型/标准库/tess test）
    ├── m4.rs           # M4 端到端测试（fmt/doc/DWARF/panic/DAP/标准库）
    └── fixtures/
        ├── ok/         # 纯语法正例（--syntax-only）
        ├── err/        # 词法/语法负例（断言错误码）
        ├── types/
        │   ├── ok/     # 语义正例：规范 §9.1–9.6 + 结构体/枚举/泛型/推导
        │   └── err/    # 语义负例：E3001/E3003/E4001/E4003/E4007/E5001/E5002/E5003/E6001
        ├── run/
        │   ├── ok/     # M2 可编译运行正例（hello/arith/control/string/bool/cast）
        │   ├── err/    # M2/M4 运行期负例（panic/overflow/divzero/cast_overflow/嵌套栈/越界）
        │   ├── m3/     # M3 正例（struct/enum/match/数组/泛型/标准库/§9.4 命令）
        │   └── m4/     # M4 标准库正例（split/slice/sort/path/env/fs/io/process）
        ├── fmt/        # 格式化用例（messy.tess + golden）
        ├── doc/        # 文档生成用例
        └── test/       # tess test 用例（通过/失败隔离）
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
| R1xxx | 运行期 | R1001 整数溢出、R1002 数组越界、R1003 panic/除零（M4 起附源位置与 Tess 栈） |

JSON Lines 字段与规范 §7.3 一致：`code`、`severity`、`message`、`span`（`file` + `start`/`end` 的 `line`/`column`）、`notes`、`fixes`。

> 说明：单文件即单模块，因此同一文件内私有成员的访问不会触发 E3002；跨模块可见性检查依赖后续的多文件模块解析。

## M4 工具链说明

- **fmt**：token 级规范化，不重排语义；仅在词法/语法零错误时改写。规则包括 4 空格缩进、`{}` 空块折叠、`else` 同行、运算符/逗号/冒号空格、泛型角括号紧凑、保留注释与至多一个空行；格式化两次结果字节一致。
- **doc**：紧邻声明的连续 `///` 行归属该声明；支持 struct/enum/trait/fn/const/type/test/import 与 impl 方法；私有项标记 `(private)`；HTML 对 `& < > "` 转义。
- **panic**：`tess_set_loc`/`tess_frame_push` 由 codegen 注入；frame 记录函数定义行，panic 位置为出错表达式所在行列。JSON 模式字段为 `code/severity/message/span/notes/fixes` 并附 `stack`。
- **DAP**：`tess dap <file>` 先用 `--debug` 构建到临时目录，再代理 `lldb-dap`；断点/单步/变量由 lldb 提供。无源文件时为纯代理。
- **标准库**：`std::io` 的 `stdin/stdout/stderr` 返回 `Result<Int, Error>` 流句柄（0/1/2），配合 `write`/`flush` 使用；`process::run` 通过系统 shell 执行并捕获 stdout/stderr/退出码；`list_dir` 返回非空行条目；`slice` 越界按 clamp 处理；`contains` 对复合元素按指针相等。

## M5 性能与前端自举说明

- **COW 数组**：数据缓冲前置 `TessArrayBuf { rc, elem_size, cap, elem_kind }` 头（kind 0 普通 / 1 String / 2 Map）；`tess_array_clone` 仅共享缓冲并 `rc++`（O(1)）。`push`/`set`/`sort`/索引赋值先调用 `tess_array_ensure_unique`，共享时复制缓冲并按 kind 为字符串/Map 元素 retain。
- **容量增长**：`push` 在唯一化后调用 `tess_array_buf_reserve`，容量不足时按 `max(需要长度, cap×2)` 分配新缓冲并搬移存活元素，后续 `push` 复用该缓冲；空数组首次 `push` 分配初始容量 4。重复 `push` 摊还为 O(1)，缓冲总占用按几何级数收敛为 O(n)。增长后的旧缓冲引用由 `tess_mir_array_push` 释放；kind=1/2 的拷贝元素先 retain，避免悬垂。
- **回收**：数组类型的局部变量与参数在作用域退出、`break`/`continue`/`return` 及重赋值时调用 `tess_array_release`；String 局部变量重赋值时先 `ensure_owned` 新值再 `tess_str_release` 旧值（`s = s` 安全）。缓冲 `rc` 归零时 free，`[String]` 缓冲会逐元素释放字符串。struct/enum 字段中的 String、数组与嵌套 struct/enum（含 enum/Option/Result 载荷）随值复制递归 retain/clone、随作用域退出/重赋值/字段替换递归 release；数组对象壳（16 字节）与数组元素为 struct/enum 时的字段仍不递归释放。
- **迭代安全**：`for ... in` 迭代共享缓冲的数组快照（`tess_array_clone`），循环体内 `push` 或替换源变量不会造成悬垂，循环结束后释放快照引用。
- **优化**：M19 后端采用栈槽式寄存器分配，暂不做内联、逃逸分析与标量替换；优化 pass 留待 v0.6。
- **语言补充**：新增 `String + String` 拼接与 `String::chars()`（UTF-8 标量数组）。
- **自举前端**：见 [`../compiler-tess/README.md`](../compiler-tess/README.md)。`tests/m5.rs` 构建该前端并校验其在全部语法 fixtures 上的诊断 `code + 行列区间` 与参考实现一致，同时通过自身源码检查。

## M3 支持范围与限制

- 复合值（struct/enum/Option/Result/数组）以堆对象 + 指针表示；绑定、按值传参、按值返回与字段读取通过浅拷贝保证值语义；`&`/`&var` 以指针传递，`&var Self` 方法原地修改调用方对象。
- **内存回收**：String 使用 ARC；M5 起动态数组使用引用计数缓冲 + COW，数组局部变量退出作用域/重赋值时释放缓冲（`push` 按容量翻倍复用缓冲，摊还 O(1)），`[String]` 缓冲归零时递归释放元素；String 局部变量重赋值时释放旧值（先 retain 新值，`s = s` 安全）。数组对象壳（16 字节）以及数组元素为 struct/enum 时的字段仍不递归释放（由进程生命周期回收）；struct/enum 字段本身（含嵌套与 enum 载荷）已递归回收。MIR 后端尚未插入 ARC 释放点，长循环程序可能保留字符串与数组缓冲（已知限制）。详见下节 M5 说明。不会产生悬垂或双重释放。
- 泛型单态化按调用点具体类型懒生成；`impl<T>` 的泛型参数由接收者类型实参绑定（0.5.88 起）；泛型 trait impl 自 0.5.90 起支持：自类型中的 impl 参数由接收者绑定，其余参数由实参/返回类型推断，无法唯一确定时报 `E4003`/`E4008` 失败闭合；默认方法按具体 impl 单态化。
- M1 的类型推导限制同样作用于 M3：无法从上下文推断类型实参的裸泛型变体（如 `Maybe::No` 无载荷且无注释）会报 E4003/E4001，需显式标注或构造带载荷的值。
- `format` 目前要求字面量模板；`{}` 占位符数量必须与参数一致，参数支持 String/Int/Bool/Float/Char。
- 标准库实现 §8 的 CLI 关键子集（见 M4 说明）；`std::map` 模块限定调用（`new`/`insert`/`get`/`remove`/`len`/`keys`）与 `Map::new()`/方法语法（`m.insert` 等）已实现，键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`，其余组合以 `E4008` 失败闭合；键/值字符串已随插入、替换与删除 retain/release；Map 对象按引用计数回收（直接局部在复制时 retain、作用域退出/重新赋值/返回/`break`/`continue`/丢弃临时值时 release；直接存入结构体字段、`[Map]` 元素、用户枚举/`Option`/`Result` 载荷的 Map 由承载绑定按快照/tag/缓冲引用计数释放；两层及以上聚合可达的 Map 自 0.5.93 起按叶子快照/tag 回收，`[聚合体]` 数组元素中的 Map 自 0.5.94 起在缓冲最后持有者退出作用域时逐元素回收（别名/变更点按 `escaped` 保留）；结构体与用户枚举对象本体自 0.5.95 起在未逃逸时于作用域退出/重赋值/`break`/`continue` 释放，`Option`/`Result` 对象本体自 0.5.96 起在未逃逸时释放（分支内重赋值保持泄漏安全）；局部数组 16 字节外壳自 0.5.97 起释放，嵌套/迭代临时外壳、自引用类型环与 `std::json` 节点仍不释放；`slice()` 等数组返回方法产生的 `[Map]` 自 0.5.93 起转移所有权）。`std::json` 提供 `parse(text) -> Result<Json, Error>` 与 `stringify(value) -> String`（不透明 `Json`；紧凑输出、数字保留源词法、对象成员保持源顺序与重复键、最小转义；解析失败消息 `json: <reason> at byte <n>`；节点不回收）。
- 浮点数与字符字面量已支持代码生成：`Float32`/`Float64` 字面量、浮点算术与比较、`Char` 字面量与比较、`as` 数值转换（含浮点↔整数、整数↔字符的越界检查）、`format` 与 `to_string` 的浮点/字符格式化。`unsafe` 块与**非捕获 lambda** 已支持代码生成（函数类型值可作为参数、返回值与局部变量并间接调用）；引用外层变量的 lambda 仍以 `E4008` 拒绝。
- 整数溢出、除零、`as` 收窄越界与数组越界通过运行时 `panic[R1001]/panic[R1003]` 报告，退出码 1。
- Windows 下自研 runtime 在控制台句柄上经 `WriteConsoleW` 写 UTF-16（UTF-8 解码后），交互式显示非 ASCII 文本无需 `chcp 65001`；重定向到管道/文件时仍经 `WriteFile` 写原始 UTF-8 字节。`\n` 原样输出（不转 `\r\n`）。控制台输入的字节语义与 `GetCommandLineA` 的 ANSI 命令行限制不变。
- `main` 支持 `fn main() -> Unit` 与 `fn main() -> Result<Unit, Error>`。

## 测试

```bash
cargo test
```

- `ok/` 下全部 fixture 必须零诊断解析成功（`check_source`，纯语法）。
- `err/` 下负例断言稳定的词法/语法错误码。
- `types/ok/` 下全部 fixture 必须零诊断通过 `check_source_full`（含 §9.1–9.6）。
- `types/err/` 下负例断言稳定的语义错误码。
- `run/ok/` 的核心用例由 `tests/backend.rs` 走 MIR 后端端到端覆盖；`run/m3/`–`run/m5/` 断言由原生 MIR 后端门控（x86-64 Linux/Windows），不以 `clang` 为门控。
- `test/` 用例校验 `tess test` 的 TAP/JSON 输出、失败隔离与退出码。
- `fmt/` 校验 golden 输出、注释保留、`--check` 退出码与幂等性。
- `doc/` 校验 Markdown 内容与 HTML 转义。
- M4 用例同时覆盖 DWARF（IR `!DILocation` + 二进制 `.debug_info`）、结构化 panic（位置/栈/JSON）与 DAP `initialize` 握手（无 `lldb-dap` 时跳过）。
- `m22d.rs` 在 `PATH` 为空、`TESS_AS`/`TESS_CC` 不可用时验证默认 `build`/`run`/`test` 只经自研链接器完成，并覆盖自动重建 runtime 归档、确定性输出与纯程序静态产物。
- `m22n.rs` 用自研汇编器与 `tess-link --shared` 合成 PE32+ DLL（`.text` 导出 + `.rdata` 内嵌清单），校验导出按名排序/1-based 序号/函数判定、`abi verify --library` 成功路径，以及哈希/ABI 版本/缺失导出/非 PE/截断/非 DLL 的失败闭合。
- `m22q.rs`（Windows x64 宿主动态加载）通过 MIR 后端与 `tess-link --shared` 构建 `math`/`point` DLL，静态度量 PE 导出表与内部符号隐藏、`abi verify --library`、两遍逐字节一致与 `--debug`/`--link-arg` 失败闭合，并用 kernel32 `LoadLibraryW`/`GetProcAddress` 端到端调用标量、`TessStrView`、`TessSliceView`、`&Struct`、`Result` 与 panic 导出（状态 3/1 与错误记录）。
- M5 用例覆盖 COW 值语义/重赋值/迭代安全/字符串缓冲回收，以及 `compiler-tess` 的构建、全语料诊断一致性、JSONL 形状与自举自检。
- CLI 集成测试校验退出码、JSON Lines 输出与 `--syntax-only`。
- `m13.rs`–`m15.rs` 覆盖文件导入解析、路径/环/别名诊断、跨模块类型与运行输出、符号改写与 IR 确定性；`m17.rs` 覆盖标准库根解析、歧义、内置优先、CLI 覆盖环境变量与逻辑路径。
- `m10.rs` 校验头文件/清单黄金文件、确定性、`abi verify/diff` 与 E9001–E9006 负例；`m11.rs` 构建 cdylib 并用 Python `ctypes` 消费者覆盖 panic 边界与 10⁵ 次字符串/切片往返，导出符号集合由自研对象读取器检查（不再编译 C 夹具、不再使用 `llvm-readobj`）。`m12a.rs` 的 `R1102` 由插件运行时与 R1101/R1103/R1105 桥接回归覆盖（v0.5 M24 删除了白盒 C 探针）。

## v0.3 M10–M11：动态库（C ABI）

以仓库根目录的 `tess.toml` 为唯一导出事实源（严格 TOML 子集，不新增关键字）：

```bash
# 校验清单与 FFI 安全签名（E9001–E9006），不产代码
cargo run -- check --lib --manifest path/to/tess.toml

# 生成 dist/<name>/<name>.h、<name>.tessabi.json 与 cdylib
cargo run -- build --lib --manifest path/to/tess.toml -o dist

# 校验契约 / 对比版本
cargo run -- abi verify dist/math/math.tessabi.json
cargo run -- abi diff old.json new.json
```

- 导出仅限受限 FFI 子集：标量、`&String`、`&[T]`、`&Struct`/`&var Struct`、`String`、`[T]`、`Result<T, Error>`。
- 输入视图在包装内复制为 Tess 值；输出句柄由库持有，经同库的 `tess_abi_*_release` 释放。
- 所有导出统一返回 `TessStatus`（0 成功 / 1 panic / 2 参数非法 / 3 Tess 错误 / 4 内部错误）。
- 生成物确定：导出按名称排序、JSON 键顺序固定、FNV-1a 64 内容哈希、无时间戳；Rust 与自举端逐字节一致。
- panic 在导出边界被捕获为状态 1；守卫可能跳过部分 ARC 清理（泄漏而非悬挂）。
- **M12A/M12B（L2 插件）**：宿主 `[plugins.<别名>]` 与 `[build] plugin-mode`；编译器按 `.tessabi.json` 注入合成模块 `plugin::<别名>`，调用面统一为 `Result<T, Error>`；每个导出生成桥接函数（M22H 起为 MIR 生成：dynamic 负责视图编组/句柄复制/状态码映射，static 直接调用插件内部符号并安装 panic 守卫）。`dynamic` 惰性 `LoadLibraryW`/`dlopen` 并给出 `R1101`–`R1105`；`static` 以 `plugin/<别名>` 编入 v0.4 模块图、只产单 exe。缺项报 `E9007`/`E9008`；可选 `sha256` 在 dynamic 加载前校验文件哈希（`R1105`），无静默回退。
- `std::dynlib` 提供 `open`/`close`/`abi_version`/`info`/`has_symbol`/`last_error` 检查 API；不返回裸函数指针。插件导出暂不支持 `&Struct`/`&var Struct`（明确报错）。

```bash
# dynamic：exe + 插件库；仅有 source 时先自动构建 cdylib
cargo run -- build --manifest host/tess.toml --plugin-mode=dynamic host/src/main.tess
# static：源码编入，只产单个 exe
cargo run -- build --manifest host/tess.toml --plugin-mode=static host/src/main.tess
# 带库静态交叉校验清单（Linux ELF，读取导出表与内嵌 JSON，无需 clang）
cargo run -- abi verify dist/math/math.tessabi.json --library dist/math/math.so
```

## v0.4 M13–M17：文件引入与标准库目录

- **文件引入**：`import "相对路径.tess" as 别名;`。路径相对引用文件所在目录，只接受 `/`、必须以 `.tess` 结尾、禁止绝对路径；规范化后去重，环报 `E3007`，别名冲突报 `E3008`，重导出报 `E3005`。
- **模块图与降级**：`src/module.rs` 以偏移基址解析每个模块，解析别名与 `pub` 可见性后把 AST 规范名化为单一 Program（非根模块类型/函数带模块键），复用既有检查器与代码生成器；诊断按偏移回映射到源文件。
- **可见性**：跨模块仅 `pub` 声明可访问（`E3002`），含字段与方法；公开签名暴露私有类型报 `E3010`；为其他模块类型写 `impl` 报 `E3011`。
- **符号**：根模块保持 `tess_fn_*` / `tess_m_*`；非根函数为 `tess_m<id>_fn_*`，方法为 `tess_m<id>_m_*`。
- **标准库目录**：`--stdlib-dir <dir>`（可重复，必须绝对路径，出现即替代 `TESS_STDLIB`）或 `TESS_STDLIB`（`;` 分隔）；`import std::<name>;` 在内置模块之外解析 `<根>/<name>.tess`，0 命中报 `E3005`、多根命中报 `E3009`，内置模块永远优先。`tess stdlib [std::<name>]` 打印根与解析结果（退出码 0/1/2）。
- **工具链**：`check/build/run/test/dap/abi --lib` 图感知；`fmt/doc/--syntax-only` 保持单文件口径。

```bash
# 检查多文件程序
cargo run -- check tests/v04_fixtures/ok/basic/main.tess
# 运行并解析标准库根
cargo run -- run --stdlib-dir D:/tess/std tests/v04_fixtures/stdlib/main/ok.tess
# 查看当前环境解析到什么
cargo run -- stdlib
cargo run -- stdlib std::math
```

## 后续里程碑

| 阶段 | 范围 |
| --- | --- |
| M4 ✅ | DWARF、panic 结构化报告、DAP、`tess fmt`/`doc`、标准库补全 |
| M5 ✅ | 动态数组 COW 与缓冲回收、`String +`/`chars()`、`compiler-tess` 前端自举（MIR 后端暂未插入 ARC 释放点） |
| M10 ✅ | `tess.toml` 契约、E9001–E9006、`tess_abi.h` / `<name>.h` / `.tessabi.json` 生成、`check --lib`、`abi verify/diff` |
| M11 ✅ | cdylib 代码生成、导出包装、可见性、共享链接、panic 边界、句柄释放、C/Python 消费与符号检查 |
| M12A/M12B ✅（双端） | L2 插件：合成模块、MIR 桥接（M22H，旧版为 C 桥接）、加载器、R11xx、`std::dynlib`、源码插件与 dynamic/static |
| M13–M15 ✅ | 文件引入语法、模块图加载、跨模块名称解析/可见性/类型身份、图感知代码生成与工具链 |
| M17 ✅ | 标准库目录查找、`E3009`、`tess stdlib` |
| 后续 | 闭包捕获（非捕获 lambda 与 `unsafe` 已支持）；两层以上聚合中的 Map 回收；`Json` 只读访问器 |
