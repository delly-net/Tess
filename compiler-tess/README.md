# tess — Tess 编译器自举

用 Tess 语言重写的编译器：词法分析、语法分析、AST、名称解析与核心类型检查（E1xxx–E6xxx 诊断），基于**自研 MIR 与 x86-64 后端**的代码生成，以及 `check` / `build` / `run` / `test` / `fmt` / `doc` / `dap` 工具链。它既是规范 §11.2 **M5 性能与自举** 的「用 Tess 重写编译器并自举」落地，也在 M6 阶段补齐了与 Rust 参考实现 `compiler/src/check.rs` 对齐的核心语义检查，在 M7 阶段具备独立生成原生可执行文件的能力，并在后续阶段补齐参考实现 M3/M4 的工具链条目。

## 能力

- **词法分析**：镜像 `compiler/src/lexer.rs`（规范 §3）：嵌套块注释、文档注释、进制/下划线/后缀数字、字符串/原始字符串/字符字面量与转义、运算符；全部 E1001–E1009 恢复路径。
- **语法分析**：镜像 `compiler/src/parser.rs`（规范 §4）的递归下降与错误恢复，覆盖 import/const/type/struct/enum/trait/impl/fn/test、语句、表达式优先级、模式、类型与泛型 `>>` 拆分；产出 E2001–E2011。
- **AST**：语法零诊断后用独立 AST 解析器物化与 `compiler/src/ast.rs` 同形的递归语法树（span 沿用 `start.merge(prev)` 口径）。
- **语义检查**（核心子集，镜像 `compiler/src/check.rs`）：
  - 名称解析：类型/函数/常量/枚举变体/impl 方法/模块函数/局部变量（E3001、E3003、E3004、E3006）；
  - 类型推断与检查：HM 风格合一、字面量、调用、方法调用、字段、索引、运算符、`struct` 字面量、`Option`/`Result`/`?`（E4001–E4010）；
  - 可变性与借用：不可变赋值、可变借用（E5002）、同一调用内及跨语句活跃借用的冲突（E5001）；引用仅限函数参数，存入局部变量或容器报 E5003；
  - `match` 穷尽性（E6001）；
  - 泛型/trait 校验：实参数量、泛型实例化、内联与 `where` 约束合并及实参满足性（E4010、E5003）。
- **代码生成（M7，历史）**：自举端早期在 Tess 中直接拼接 **LLVM IR 文本**并以 clang 链接 `runtime.c`。该路径已由 v0.5 M23A–M23D 的自研 MIR/汇编/目标文件/`tess-link` 取代，并在 v0.5 M24 第一切片删除；M24 第五切片（0.5.74）把 `src/80_codegen.tess` 裁剪为仅保留共享的 `CgOptions`/`CgExtern` 类型与 `cg_pick_str` 助手，LLVM IR 发射逻辑已全部移除。
- **MIR 与汇编镜像（v0.5 M23A/M23B/M23C）**：`src/100_mir.tess` 定义与 Rust 端一致的 MIR 数据模型、确定性 `.mir` 打印（字符串池按首次出现编号、函数按符号排序）与结构校验器（重复定义、分支目标、SSA 使用）；`src/110_lower.tess` 提供标量/控制流核心的 AST→MIR 降级（字面量、整数算术/比较/位运算、短路逻辑、参数与局部槽、`let`/`var`、赋值/复合赋值、`if`/`else if`/`else`、`while`、`break`/`continue`、直接调用、`assert`，以及 M23C 第二切片新增的根模块 `test` 块降级），未支持构造以 `E4008` 失败闭合。`tess build --emit-mir [--no-link]` 写 `<stem>.mir`，`--no-link` 在 MIR 处停止；hello 与函数/循环/if/call 两例与 Rust 端逐字节一致（`compiler/tests/m23a.rs`）。M23B 第一切片新增 `src/120_target.tess`（Linux x86-64 SysV 目标/ABI/布局表）与 `src/130_asm.tess`（栈槽式指令选择、参数寄存器分配与 AT&T 汇编打印）；`tess build --emit-asm --no-link` 写 `<stem>.s`，hello 与 arith 两例与 Rust 端逐字节一致（`compiler/tests/m23b.rs`），未支持 MIR 指令 `E4008` 失败闭合。自举端 `--emit-asm` 未带 `--no-link` 时先写 `.s` 再 `E4020` 退出 1（M23C 才接入汇编器/链接器）；`--emit-asm --debug` 与 Windows 目标同样 `E4020`。M23B 第二切片新增 `src/140_encode.tess`（AT&T 子集解析、两遍布局、x86-64 机器码编码与 `Pc32`/`Plt32`/`Abs64` 重定位）与 `src/150_obj.tess`（ELF64 `ET_REL` 写入）；`tess build --emit-obj --no-link` 写 `<stem>.o`，hello/arith 与 Rust 端逐字节一致（`compiler/tests/m23b.rs`），未支持指令/操作数组合 `E4020` 失败闭合，`--emit-obj` 未带 `--no-link` 时写后 `E4020`；另新增 `std::fs::write_bytes(path, [UInt8])`（参考实现与 `runtime/core/fs.tess` 同步）供二进制落盘。M23B 第三切片补齐 Win64 汇编发射：`src/120_target.tess` 增加 `AbiWin64`（`%rcx/%rdx/%r8/%r9` 与 `%xmm0–%xmm3` 参数寄存器、32 字节影子空间、栈参数偏移 48、`rdi`/`rsi` 保存标记、`x86_64-pc-windows-msvc` 目标校验），`src/130_asm.tess` 镜像保存区槽位、序言/尾声保存恢复、调用帧与 `main` 帧；`--emit-asm --no-link` 在 `x86_64-pc-windows-msvc` 下 hello/arith 与 Rust 参考后端逐字节一致（参考文本经库 API 生成），Linux SysV 既有字节不变，非 msvc Windows 目标 `E4020`。M23B 第四切片新增 Win64 COFF 目标文件写入：`src/150_obj.tess` 的 `write_coff` 镜像 `compiler/src/obj/coff.rs`（`.rodata`→`.rdata` 改名、过滤 `.note.GNU-stack`、合成 `.pdata`/`.xdata` 展开表、COFF 头/节头/数据/重定位/符号表/字符串表布局），`src/140_encode.tess` 记录函数 `stack_size`/`prologue_size`（`UNWIND_INFO` 自 M22X 起采用降序展开码、指令结束偏移、计入 `UWOP_ALLOC_LARGE` 额外槽与帧寄存器字节 `0x05`，与 Rust 端一致）；`tess build --emit-obj --no-link` 在 Windows 宿主写 `<stem>.obj`，hello/arith 与 Rust 参考端逐字节一致（`compiler/tests/m23b.rs`），两遍输出一致且 Linux ELF64 字节不变。M23C 第一切片补齐了 std 内建（`std::cli`/`std::path`/`std::string` 字节切片/`std::dynlib`）的 MIR 运行时映射与 `runtime/core/dynlib.tess`，`tessc` 现可通过自研路径构建本目录的完整 `tess` 可执行文件，且该二进制对自己的模块图执行 `--diag-digest` 为零诊断；自举端 `build`/`run` 已改为写自研目标文件并调用 `tess-link` + runtime 归档（MIR 子集）。M23C 第二切片新增自举端 `test` 模式：`lower_program_with_tests`/`lower_test` 把根模块 `test` 块按源码顺序降级为 `tess_test_<index>`，`lower_assert` 在条件为假时调用 `tess_panic`，`emit_test_program`/`emit_test_wrapper` 按 `argv[1]` 分派并让越界序号退出 2；测试包装与 Rust M22C 在 SysV/Win64 逐字节一致（`compiler/tests/m23c.rs`），自举 `tess test` 的 TAP 输出、失败续跑与退出码同 `tessc test`。M23C 第三切片新增自举端 unsafe 内建与 runtime 重建：语义层注册 10 个 M21A 内存内建并只在 `unsafe` 块内放行（块外 `E4008`），MIR 降级为 `Load`/`Store`/`MemCopy`/`MemMove`/`MemSet`，汇编发射 `rep movsb`/`rep stosb` 与反向 `memmove`；新增 Decimal `Float64` 字面量的 IEEE-754 位模式整数转换（`110_lower.tess`）与自举 `tess build-runtime`（`90_main.tess`），按与 `tessc` 相同的 core 模块/extern 表面表编译 runtime 并汇编平台垫片，经 `150_obj.tess` 新增的 ELF64 符号读取与确定性 GNU `ar` 写入产出 `libtessrt.a`（Linux x86-64 两次构建逐字节一致、17 个成员可解析，链接运行与浮点格式化正确；Windows 目标显式 `E4020`）。M23C 第四切片新增基础语料子集：`110_lower.tess` 降级 `format`（模板 `{}`/`{{`/`}}` 拆分、按类型经 `tess_i64_to_str`/`tess_bool_to_str`/`tess_f32_to_str`/`tess_f64_to_str`/`tess_char_to_str` 转换并用 `tess_str_concat` 拼接）、range 形式 `for` 与字符字面量（简单转义），`130_asm.tess` 的字符常量改为最小十六进制宽度；`run/m7/basics.tess` 的 `.mir`/`.s` 与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `5 13`。M23C 第五切片新增数组语料子集：数组字面量（标注与推断）、未标注 `[v; N]` 重复、下标读取、`.len()`/`.is_empty()` 与 `for (x in arr)` 降级，`src/130_asm.tess` 新增 `array_new`/`array_len`/`array_get` 发射（含 Win64 影子空间），SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `80 3 true b 10`；下标赋值、`push`/`get`/`pop` 等数组方法与定长数组标注仍 `E4008`（`compiler/tests/m23c.rs`）。M23C 第六切片新增结构体语料子集：`src/110_lower.tess` 引入结构体符号表与结构体字面量（声明顺序、默认字段回退）、字段读取、字段赋值降级，`src/130_asm.tess` 新增 `struct_new`/`field_get`/`field_set`/`ptr_offset` 发射，SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `3 4 5 7 9`。M23C 第七切片新增枚举与 `match` 语料子集：`src/110_lower.tess` 引入非泛型枚举符号表与 `ptr<enum<Name>>` 类型解析、单元/带载荷变体构造与 `match` 变体/字面量/通配模式（简单载荷绑定）降级，`src/130_asm.tess` 新增 `enum_new`/`enum_tag`/`enum_payload` 发射，SysV/Win64 汇编与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `5 23 0 7`。M23C 第八切片新增内置 Option/Result 语料子集：`src/110_lower.tess` 识别内置 `Error`、补齐 `some`/`ok`/`err`/`none` 构造、`some`/`none` 匹配、`?` 传播与 `Error::new`，SysV/Win64 `.mir`/`.s` 与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `value=42` 与 `8 0 18`。M23C 第九切片新增全部数组方法语料子集：`src/110_lower.tess` 的 `lower_array_method` 支持 `push`/`set`/`pop`/`sort`/`contains`/`slice`（`pop` 返回 `Option<T>`，`contains` 按元素类型选择 str/int/ptr 助手并对浮点先 `Bitcast`，`slice` 对 String 元素 retain），`expr_ty` 补齐方法返回类型；`src/130_asm.tess` 新增 `array_set` 发射（边界检查与 `%r10` 值写入）；`runtime/core/string.tess` 修正 immortal 字符串 retain/release 溢出；Int/String/Float64/Bool/UInt8 语料的 SysV/Win64 `.mir`/`.s` 与 Rust 参考端逐字节一致，自举 `build`/`run` 端到端运行通过，`get` 方法仍 `E4008`。M23C 第十切片新增数组下标赋值：`src/110_lower.tess` 的 `lower_assign` 对 `xs[i] = v` 按数组目标/下标/右值顺序直接发射 `ArraySet`（元素地址不作为 place 建模），并新增第十一切片的复合下标赋值（`lower_assign` 对 `xs[i] += v`/`-=`/`*=`/`/=`/`%=` 在数组目标/下标/右值后按 `ArrayGet → Binary → ArraySet` 降级，`checked` 仅整数元素生效）；两种赋值的 SysV/Win64 `.mir`/`.s` 均与 Rust 参考端逐字节一致，自举 `build`/`run` 输出 `1 20 3`、`1 21 5`、`a z` 与 `1 25 3`、`4 25 2`、`4 5 0`、`15`、`1.75`、`253`；定长数组元素复合赋值仍 `E4008`；泛型枚举、std 全量调用等全量语料的降低/后端子集仍属 M23C 其余项；第二十三切片（0.5.63）已交付双端安全数组索引 `arr.get(i) -> Option<T>`（越界与负下标返回 `none`，命中经 `ArrayGet` 装入 `Some` 槽）、自举端 Int64 最小值字面量补码解析与 runtime `tess_str_parse_int` 溢出修正，关闭 `m3/array_value_semantics`/`m3/arrays_for`/`m7/arrays_for`/`ok/cast`，run 语料基线更新为 43 个中 37 个可构建、6 个已知缺口；第二十四切片（0.5.64）已交付双端嵌套 `match` 载荷模式（链式变体测试与嵌套绑定落栈），关闭 `m3/enum_match` 与 `m7/enum_match`；第二十五切片（0.5.65）已交付双端 `Float32` 字面量（`1.5f32` 后缀、`Float32` 标注提示与 f64→f32 最近偶数舍入）与 `Int ↔ Char` 显式转换，关闭 `m7/float_char`，基线提升为 43 个中 40 个可构建、3 个已知缺口；第二十六切片（0.5.66）已交付双端非捕获 lambda（提升为 `tess_lambda_<n>` 顶层函数、`GlobalAddr` 取函数地址、`CallIndirect` 间接调用，捕获变量 `E4008` 失败闭合），关闭 `m7/lambda_unsafe`，基线提升为 43 个中 41 个可构建、2 个已知缺口；第二十七切片（0.5.67）已交付最小推断式泛型函数单态化与 trait 静态分派（调用点按实参类型推断类型实参并生成 `tess_fn_<name>__<sanitized args>` 特化，程序级去重、深度优先前序追加；函数体类型经替换表降级，trait 方法按具体 `impl` 静态解析），关闭 `m3/generic_trait` 与 `m7/generic_trait`，基线提升为 43 个中 43 个可构建、0 个已知缺口；无法推断的泛型形态、泛型 `impl` 方法与泛型 trait 默认方法仍 `E4008` 失败闭合；M23D 第一切片（0.5.62）已交付 stage1→stage2→stage3 固定点与 run 语料基线（0.5.67 起为 43 个可构建、0 个已知缺口）。M23D 第二切片（0.5.68）已交付自举端 cdylib 完整镜像：`src/88_cdylib.tess` 构造与 Rust 参考端逐指令一致的导出包装，`build --lib` 经自研 MIR/ELF64/`tess-link --shared` 产出 Linux `.so`；`compiler/tests/m23d.rs` 对 `math`/`point`/`flags` 夹具断言双端 `.s` 与 `.so` 逐字节一致并通过 `abi verify`，`--debug`/`--link-arg` 失败闭合。M23D 第三切片（0.5.69）已交付自举端插件桥接 MIR 镜像：新增 `src/89_bridge.tess`（dynamic 经 `tess_plugin_open`/`tess_plugin_symbol` 缓存后 `CallIndirect`、static 直调并置于 `setjmp` panic 边界、`.rodata` 字符串池与 `tess_bridge_*` 助手汇编），`plugin_build_lib` 改走自研 cdylib 路径并回写 contract hash/version，自举 `build`/`run` 对插件宿主做 extern 调用重写并追加桥接函数；`compiler/tests/m23d.rs` 断言 `math` 夹具 dynamic/static 双端 `.mir`/`.s`/`.so` 逐字节一致、运行输出一致（含 panic 1104 往返），`--debug` 报 `E4020`；Windows 宿主插件桥接显式 `E4020`（未验收）。M24 第一切片（0.5.70）删除自举端旧「文本 LLVM IR + clang + `runtime.c`」路径：移除 `TESS_BOOTSTRAP_LEGACY_LLVM`、`85_runtime_src.tess` 嵌入 runtime 与 `--emit-llvm`/`--llvm-only` 接受逻辑（现退出 2 并提示迁移），Rust 参考端 `runtime.c` 与 `as`+`cc` 过渡路径已在 M24 第二切片（0.5.71）删除；M24 第三切片（0.5.72）在 `110_lower.tess` 镜像参考端 COW 数组值语义（`let`/赋值/按值参数克隆壳，下标赋值/`set`/`push`/`sort` 写前 `tess_array_ensure_unique`），双端数组夹具 `.mir`/`.s` 逐字节一致（Windows 宿主已手工复核）。
- **M24 第五切片（0.5.74）裁剪 LLVM IR 死代码**：`src/80_codegen.tess` 由 6158 行裁剪为仅含 `CgExtern`、`CgOptions`、`cg_pick_str` 三个仍被 `90_main.tess` 引用的符号，删除全部文本 LLVM IR 发射与相关结构/import；模块图、MIR/汇编/目标文件/链接器与自举固定点行为不变。
- **M24 第六切片（0.5.75）文档与验收脚本收口**：根中英 README、本 README 与语法规范删除过时的 LLVM/clang/`as`/`cc`/`runtime.c` 当前行为描述；`verify.sh`/`verify.ps1` 删除已失效的 clang/C 探针，Python `ctypes` 消费与插件 dynamic/static 测试不再受 clang 门控，并以失效 `TESS_AS`/`TESS_CC`/`TESS_CLANG` 固化不回退基线。无运行时行为变化；M24 仍进行中。
- **M23D 第四切片（0.5.78）Windows x64 插件桥接**：`src/89_bridge.tess` 增加 Win64 dynamic 桥接（16 字节 `TessStrView`/`TessSliceView` 经 `tess_alloc` 堆块按引用传递、调用后 `tess_free`、Win64 版 `tess_bridge_*` 助手），`src/90_main.tess` 的 `plugin_build_lib` 在 Windows 经 COFF 对象 + `tess-link --shared` 产出 PE32+ `.dll`，`plugin_lower_host` 解除 Linux-only `E4020`；`src/110_lower.tess` 新增 `MirLineUnit` 行号窗口，插件宿主按文件内行号发射 `source_loc`（含函数与测试 span），与参考端 `.mir`/`.s` 逐字节一致。验收：`compiler/tests/m23d_windows.rs` 在空 `PATH` 下对 dynamic/static 插件宿主断言双端 MIR 逐字节一致、静态宿主汇编逐字节一致、动态宿主汇编除插件库路径字面量外一致、`math.dll`/插件汇编逐字节一致、输出与 panic 1104 往返一致，`--debug` 仍 `E4020`；`compiler/tests/m23d.rs` 的 Linux 版本断言升至 0.5.78.0。
- **M23D 第五切片（0.5.79）Windows x64 自举内存治理**：PE32+ 栈预留提升为 8 MiB（`compiler/src/link/pe.rs`），自举编译器不再对自身模块图 emit 时静默退出 127；`src/90_main.tess` 按宿主只编码一种目标文件（Windows 不再先 ELF 后 COFF 编码两遍）；`src/140_encode.tess` 的重定位收集与 `src/150_obj.tess` 的 `.pdata`/`.xdata`、COFF addend 改为局部数组/唯一缓冲后一次写回，整图 `--emit-obj` 峰值由 >24 GiB 降至约 4.5 GiB。测试侧新增 `compiler/tests/support/memguard.rs`（Windows Job Object / Linux `RLIMIT_AS`，预留 20% 物理内存）；`verify.ps1`/`verify_stage2.sh` 增加内存预检。剩余缺口：自举产物与参考端的 `source_loc` 行号存在合并模块图行窗口小偏移，stage1/stage2 固定点尚未逐字节相等（已由第六切片 0.5.80 关闭）。

- **M23D 第六切片（0.5.80）Windows x64 自举固定点**：`src/45_ast_parser.tess` 的 `if` 语句包装改用 `parse_if()` 返回的语句自身 span（取 `cur_span()` 会落到后续 token，导致 `source_loc` 行号偏移）；`src/90_main.tess` 的默认 `build`/`run`/`test` 对象路径与 `plugin_build_lib` 也传入 `graph_line_units` 行窗口，使合并模块图按文件内行号发射 `source_loc`。Windows x86-64 上 stage1→stage2→stage3 逐字节一致，自建 `.mir`/`.s` 与参考端逐字节一致，run 语料 43/43；`compiler/tests/m23d_windows.rs` 新增固定点、双端 emit 与语料基线用例，第五切片的“行窗口小偏移”缺口关闭。M24 仍进行中。

- **M23C 第二十八切片（0.5.81）`std::vec` 模块限定调用**：`src/70_sema.tess` 新增 `generic_fn` 并以 `TGeneric("T")` 注册 `std::vec` 的 `len`/`push`/`set`/`pop`/`get`/`contains`/`slice`/`sort`（镜像参考端 `check.rs` 的泛型签名，经 `call_fn` 按实参实例化）；`src/110_lower.tess` 的 `std_builtin_module` 增加 `vec`，`expr_ty` 与 `lower_call` 分派到新增的 `vec_call_ty`（由首参静态数组类型推导 `Option<T>`/`[T]`）与 `lower_std_vec`（合成方法名后委托 `lower_array_method`），使 `vec::push(xs, v)` 与 `xs.push(v)` 的 MIR 逐指令一致。`compiler/tests/fixtures/m23c/std_vec.tess` 覆盖 Int/String 元素与全部八个函数，`compiler/tests/m23c.rs` 新增 MIR/SysV/Win64 汇编对拍、端到端运行与两遍确定性用例，失败闭合负例迁移为 `std::map::insert`（`E3001`）；`compiler/tests/m23d_windows.rs` 在 Windows x86-64 上断言自举与参考端 `.mir`/`.s` 逐字节一致并运行输出一致。`std::map` 模块限定调用由下一（第二十九）切片交付。

- **M23C 第二十九切片（0.5.82）`std::map` 模块限定调用**：`src/70_sema.tess` 的 `builtin_type` 增加 `Map<K, V>`（`TStruct("Map", …)` 不透明内建类型），并以 `TGeneric("K")`/`TGeneric("V")` 注册 `std::map` 的 `new`/`insert`/`get`/`remove`/`len`/`keys` 泛型签名；`src/110_lower.tess` 的 `lower_type_expr_subst` 增加 `Map` 标注降级，`std_builtin_module` 增加 `map`，`expr_ty`/`lower_call` 分派到新增的 `map_call_ty`（`map::new` 依赖 `Map<K,V>` 上下文提示，`get`/`keys` 由首参静态类型推导）与 `lower_std_map`（键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`，其余 `E4008` 失败闭合；`Float64` 值 bitcast 后插入）；`src/90_main.tess` 的 `runtime_specs()` 纳入 `map.tess`。新增 `compiler-tess/tests/m23c_selfcheck_std_map_win64.tess` 与 `compiler/tests/fixtures/m23c/std_map.tess`；Windows x86-64 上自举与参考端 `.mir`/`.s` 逐字节一致、自举产物运行输出一致，失败闭合负例迁移为 `map::sort`。

- **M23C 第三十切片（0.5.83）`std::map` 方法语法与 `Map::new()`**：`src/70_sema.tess` 的 `infer_method_call` 对 `TStruct("Map", …)` 直接按 K/V 校验 `insert`/`get`/`remove`/`len`/`keys`，`infer_path_call` 识别 `Map::new` 并返回 `TStruct("Map", [fresh, fresh])`；`src/110_lower.tess` 的 `expr_ty` 补齐 Map 方法返回类型与 `Map::new` 的上下文提示，`lower_call` 把 `Map::new` 委托给新增的 `lower_map_new`（内部转 `lower_std_map`），内置方法兜底 `lower_array_method` 在 `String`/`Option`/用户方法之后识别 Map 接收者并调用新增的 `lower_map_method`（接收者先降级，按键/值提示降级实参，`Float64` 值 bitcast 到 `I64`），逐指令镜像参考端。新增 `compiler-tess/tests/m23c_selfcheck_std_map_methods_win64.tess` 与 `compiler/tests/fixtures/m23c/std_map_methods.tess`；Windows x86-64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十二切片（0.5.86）`std::json` 内置模块**：`src/46_modules.tess` 的内置名单加入 `json`；`src/70_sema.tess` 的 `builtin_type` 增加不透明 `Json`（`TStruct("Json", [])`，无类型参数）并注册 `std::json` 的 `parse`/`stringify` 签名；`src/110_lower.tess` 的 `std_builtin_module`、`std_call_ty`、`lower_std_call`、新增 `lower_std_json` 与 `build_std_result` 的 `"json"` 载荷逐条镜像参考端（`tess_json_parse` 返回 0 判 `Err`，Ok 载荷 bitcast 为 `ptr<struct<Json>>`；`tess_json_stringify` 返回 `String`）；`src/90_main.tess` 的 `runtime_specs` 加入 `json.tess` 与外表面。新增 `runtime/core/json.tess`（严格 JSON 解析 + 紧凑序列化、共享 last-error 缓冲区、节点不回收）并纳入两平台 `build-runtime` 归档。夹具 `std_json.tess` 自举与参考端 Win64 `.mir`/`.s` 逐字节一致。
- **M23C 第三十三切片（0.5.87）`impl` 泛型方法**：`src/110_lower.tess` 新增 `MirGenericMethod` 与 `collect_generic_methods`，`MirLower` 增加 `generic_methods` 并在全部构造点传递；`collect_methods` 与 `DImpl` 不再收取/降级泛型方法（移除 `E4008`），改为调用点按需单态化：`infer_generic_method_subst`（跳过 `self`、以调用静态返回类型回退）、`instantiate_generic_method`（先注册后降级、子 lowerer 设置 `self_type`、特化 `export=false`）与 `method_mono_symbol`（`tess_m_<Type>_<method>__<实参类型>`）。`lower_user_method`、`lower_call` 的 `Type::method` 分支与 `expr_ty` 的实例/静态返回类型解析均已接入；`lower_user_method` 的接收者准备移到方法查找之前。新增 `m23c_selfcheck_generic_impl_methods_win64.tess` 与 `generic_impl_methods.tess` 夹具，Win64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十四切片（0.5.88）泛型结构体与 impl 级泛型**：`MirStructInfo` 增加声明顺序泛型参数，`collect_structs` 收录泛型结构体；`find_struct` 支持规范化名（`Box<i64>`）回退基础名，字段索引/字段类型按声明实参替换（`struct_field_subst`，叠加函数级替换）；结构体字面量由上下文提示或字段初始化表达式推断实参并写入具体规范化类型。`DImpl` 增加 impl 泛型参数，`40_parser`/`45_ast_parser` 解析 `impl<T>`，`70_sema` 的 `ImplInfo` 以 impl 泛型作用域解析签名并做接收者绑定替换。`110_lower.tess` 新增 impl 泛型方法注册与按需实例化（`find_impl_generic_method`、`bind_impl_type`、`infer_impl_method_subst`、`impl_method_mono_symbol`、`instantiate_impl_generic_method`），实例/静态分派与 `expr_ty` 返回类型接入，具体 impl 优先；新增 `m23c_selfcheck_generic_struct_impl_win64.tess` 与 `generic_struct_impl.tess` 夹具，Win64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十五切片（0.5.89）trait 默认方法**：`ast::TraitMethod` 增加可选默认方法体，`15_ast`/`40_parser`/`45_ast_parser` 允许 trait 内 `fn ... { ... }`；`46_modules` 按函数体方式重写默认方法体，`58_doc` 仅渲染签名。`70_sema` 的 `TraitInfo` 记录 `generics`/`bounds`/`defaults`，默认体在 trait 上下文只检查一次（`Self` 为 `TGeneric("Self")` 且 bounds 含该 trait），各 impl 注册时把未覆盖默认方法按 `Self` 与 trait 实参替换后合成 `MethodDef`（显式方法优先）；`ImplInfo` 增加 `trait_args`。`110_lower.tess` 新增 `MirTraitDefault`/`collect_trait_defaults`/`find_trait_defaults`/`trait_default_subst`，`collect_methods` 登记默认方法符号，`lower_program_impl_ex` 在显式方法之后按 trait 声明顺序降级未覆盖默认方法（设置 `generic_subst`）。新增 `m23c_selfcheck_trait_default_methods_win64.tess` 与 `trait_default_methods.tess` 夹具，Win64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十六切片（0.5.90）泛型 trait impl**：`70_sema` 删除注册与正文检查两处 `E4008` 拒绝；方法解析只移除接收者已绑定的 impl 泛型，未出现在自类型中的参数保留为 `instantiate_fn` 的 fresh 变量（独立泛型由调用推断）。`110_lower.tess` 的 `MirGenericMethod` 增加 `trait_params`/`trait_args`：`collect_generic_methods` 为泛型 trait impl 追加未覆盖默认方法（签名先经 `subst_type_expr` 以 impl 头实参替换，显式方法优先），`collect_methods` 对 impl 级泛型块跳过普通默认方法登记；`infer_impl_method_subst` 增加初始替换表，`instantiate_impl_generic_method` 注入 `Self` 与 trait 实参，`bind_impl_type` 改由已解析 MIR 接收者绑定。新增 `m23c_selfcheck_generic_trait_impl_win64.tess` 与 `generic_trait_impl.tess` 夹具，Win64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十七切片（0.5.91）Map 对象回收**：`runtime/core/map.tess` 增加 `rc` 与 `tess_map_retain`/`tess_map_release`，`runtime/core/array.tess` 增加 `tess_array_buf_release`，`90_main.tess` 的 map 运行时表同步。`110_lower.tess` 的 `MirVar` 增加 `owned_map`、`MirLoop` 增加 `depth`（`vars` 长度）；新增 `is_map_ty`/`map_expr_owned`/`emit_map_retain`/`emit_map_release`/`emit_map_release_slot`/`release_vars_above`/`release_maps_for_return`，在 let 复制、赋值、返回、作用域退出、`break`/`continue`、丢弃临时值与聚合体构造点逐指令镜像参考端。新增 `m23c_selfcheck_map_reclaim_win64.tess`，Win64 上自举与参考端 `.mir`/`.s` 逐字节一致、运行输出一致。
- **M23C 第三十八切片（0.5.92）嵌套聚合体 Map 回收**：`MirVar` 增加 `agg`/`snap_fields`/`snap_slots`/`snap_tys`/`escaped`；新增 `MirMapField`/`MirEnumMapVariant`/`MirAggSetup` 与 `struct_direct_map_fields`/`enum_direct_map_payloads`/`is_map_array_ty`/`agg_expr_owned`/`value_expr_owned`/`root_path_name`/`mark_struct_escape`/`emit_enum_map_dispatch`/`retain_carried_value`/`store_carried_value`/`setup_agg_binding`/`release_agg_var`/`update_struct_map_snapshot`，并让 `release_vars_above`/`release_maps_for_return` 先释放聚合再释放直接 Map；let/赋值/返回/match 载荷绑定/结构体字面量/数组字面量与重复/枚举构造/`push`/`set`/下标与字段赋值逐条镜像参考端。`130_asm.tess` 的 `array_new` 按元素类型编码 kind（String 1 / Map 2）。`runtime/core/array.tess` 的缓冲 kind、释放/retain、`tess_mir_array_push` 三参形式与 `90_main.tess`/`cli.rs` 的 array 运行时 extern 表同步。新增 `m23c_selfcheck_agg_map_reclaim_win64.tess` 与两个夹具；Windows/Linux 宿主双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行输出一致，受限内存用例证明直接嵌套的 Map 被回收。边界：结构体/枚举对象与 16 字节数组外壳仍不释放（两层以上聚合 Map 由第三十九切片收口）。
- **M23C 第三十九切片（0.5.93）两层及以上聚合体 Map 回收**：新增 `struct_map_leaves`/`collect_struct_map_leaves` 与 `enum_carried_payloads`/`enum_payload_spec`，递归收集嵌套结构体、`struct` 内 `[Map]`、`Option<Option<Map>>`/嵌套 `Result` 可达的 Map 叶子；快照按叶子路径保存并按 `snap_kinds`（0 Map / 1 Array / 2 Enum）逆序释放，直接一层 `s.m = x` 仍同步改写快照，嵌套字段赋值标记根 `escaped`（泄漏安全边界）。新增 `array_expr_owned`：`slice()` 等方法返回的 `[Map]` 视为 owned，`let`/返回/存储点直接转移而非克隆外壳。`MirMapField` 增加 `offsets`/`step_tys`/`kind`，`MirEnumMapVariant` 增加 `kinds`，`MirVar`/`MirAggSetup` 增加 `snap_kinds`；`aggregate_carries_map_ty` 统一聚合判定。新增 `nested_agg_map_reclaim.tess`/`nested_agg_map_reclaim_memory.tess` 与 `m23c_selfcheck_nested_agg_map_reclaim_win64.tess`；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行输出一致，20 万次嵌套构造在 128 MiB 上限内完成。边界：结构体/枚举对象、数组 16 字节外壳、`[聚合体]` 数组元素、自引用类型环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第四十切片（0.5.94）`[聚合体]` 数组元素的 Map 回收**：新增 `value_carries_map_ty`/`is_agg_array_ty`/`mark_agg_array_escape`/`emit_agg_array_release`/`emit_array_buffer_release`/`direct_path_name`；`aggregate_carries_map_ty` 纳入聚合体数组，`setup_agg_binding` 对自拥有源返回 `agg=3`、借用源克隆壳且不跟踪；`release_agg_var`/赋值旧值释放对 `agg=3` 按元素类型分派逐元素遍历（`tess_array_buf_rc` 判断 `rc==1`，字段路径/枚举 tag 释放，`[Map]` 字段经 `tess_array_buf_release` 只递减不归零壳）；复制、存入容器、传参、`return` 与 `push`/`set`/`sort`/`xs[i]=v` 等点标记 `escaped`；`[v; N]` 聚合元素逐槽 retain；`runtime/core/array.tess` 新增 `tess_array_buf_rc`。双端 `.mir`/`.s` 逐字节一致、运行一致，128 MiB 受限内存下 15 万次循环通过；既有 Map 回收夹具 MIR 字节不变。
- **M23C 第四十一切片（0.5.95）结构体与用户枚举对象本体回收**：`MirVar` 增加 `owned_obj`；新增 `is_object_value_ty`/`fresh_object_expr`/`is_builtin_enum_ty`；仅跟踪构造表达式产生且未逃逸的局部对象，`release_agg_var` 在快照/tag 释放后以 `tess_free` 归还对象块；`let y = x`、容器存储、传参与返回借用标记 `escaped`，`return x` 直接路径转移所有权。内置 `Option`/`Result` 对象本体仍保留。双端 `.mir`/`.s` 逐字节一致、运行一致，2M 次循环在 128 MiB 上限内完成。
- **M23C 第四十二切片（0.5.96）内置 Option/Result 对象本体回收**：`MirLower` 增加 `control_depths`（各 `if`/`while`/`for`/`match` 分支体入口的 `vars.len()`），新增 `binding_is_outer`/`mark_var_escaped`；`lower_assign` 对分支体外声明、分支体内赋值的绑定跳过旧值释放并保持 `escaped`，避免兄弟分支误释放调用方借用的对象；`release_agg_var` 与重赋值路径删除 `is_builtin_enum_ty` 排除。新增 `option_result_object_reclaim.tess`/`option_result_object_reclaim_memory.tess` 与 `m23c_selfcheck_option_result_object_reclaim_win64.tess`；双端 `.mir`/`.s` 逐字节一致、运行输出一致，3M 次循环在 128 MiB 上限内完成。
- **M23C 第四十三切片（0.5.97）数组 16 字节外壳回收**：`MirVar` 增加 `owned_shell`；新增 `is_array_value_ty`/`fresh_array_expr`/`shell_owned_expr`/`mark_array_escape`；`release_agg_var`/`release_vars_above`/`release_maps_for_return`、`lower_let`/`lower_assign` 与 `return` 逐指令镜像参考端（含普通数组克隆豁免与旧外壳释放）；内置 std 模块调用不再误标数组实参逃逸。边界：嵌套/迭代临时外壳、自引用环与 `std::json` 节点仍不回收。
- **M23C 第四十四切片（0.5.98）函数参数数组外壳回收**：`MirLower` 增加 `param_end`；`lower_function_mir` 为按值数组参数写 `owned_shell`；新增 `release_param_shells`，`release_maps_for_return` 改为只处理 `vars[param_end..]`，参数在函数落空、`lower_return` 与 `lower_try` 早退时按声明顺序释放（镜像参考端 `tess_array_release`/`tess_free` 与 `[String]` 只回收外壳）；lambda 参数不克隆、不释放。边界：嵌套/迭代临时外壳、自引用环、`std::json` 节点与 lambda 参数仍不回收。
- **M23C 第四十六切片（0.5.100）调用实参临时数组外壳回收**：用户函数/泛型函数/`Type::method` 关联调用/`impl` 级泛型静态调用/用户方法调用的直接 `ICall` 返回后，`release_fresh_array_args` 对 `fresh_array_expr` 识别的字面量实参 `release_array_temp`：`is_agg_array_ty` 走 `emit_agg_array_release` 后 `tess_free`，非 `[String]` 先 `tess_array_release` 再 `tess_free`，`[String]` 只回收外壳；方法调用的 `skip=1` 跳过接收者。`ICallIndirect`、`Call`/方法结果与绑定变量实参不登记。复用 `tess_array_release`/`tess_free`/`emit_agg_array_release`，不新增 runtime 符号。新增 `m23c_selfcheck_arg_shell_reclaim_win64.tess` 与两个夹具；Win64 与 Linux 双端 `.mir`/`.s` 逐字节一致、运行输出一致，内存用例通过。边界：嵌套临时外壳、自引用环、`std::json` 节点与 `Call` 来源数组仍不回收。
- **M23C 第四十七切片（0.5.101）嵌套数组元素外壳回收**：数组缓冲新增 `elem_kind = 3/4`——内层数组元素类型非 `String` 的缓冲最后持有者释放时先 `tess_array_release` 归还内层缓冲引用再 `tess_free` 内层 16 字节外壳（`rt_buf_release`），内层 `[String]` 只回收外壳、缓冲与字符串按进程生命周期保留。`110_lower.tess` 新增 `nested_array_ty`/`elem_kind_for`/`element_owned`：数组字面量与重复字面量（每槽独立外壳：直接字面量转移首槽、其余克隆）、`push`/`set`/下标赋值只让直接数组字面量转移外壳，其余来源 `clone_array_value`；`retain_carried_value` 对任意数组值克隆外壳；`shell_owned_expr` 对 `EIndex`/`EField` 返回 false。`tess_array_buf_reserve`/`tess_array_ensure_unique`/`tess_array_slice` 对 kind 3/4 逐元素克隆内层外壳；`130_asm.tess::emit_array_new` 同步 kind 3/4。参考端 `lower.rs` 与 `backend/x86_64.rs::elem_kind` 逐条镜像。不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_shell_reclaim_win64.tess` 与两个夹具；Win64 与 Linux 双端 `.mir`/`.s` 逐字节一致、运行输出一致，3M 次嵌套字面量在 128 MiB 上限内完成。边界：`Call`/方法结果来源数组、结构体字段/枚举载荷数组、自引用环与 `std::json` 节点仍不回收。
- **M23C 第四十五切片（0.5.99）迭代临时数组外壳回收**：`lower_for_array` 在 `elem_ty` 求出后、`IArrayLen` 之前，对 `is_array_value_ty(array_ty) && fresh_array_expr(iter)` 的迭代对象 `push_scope()`、分配 `<var>_iter` 槽、`setup_agg_binding(..., true)` 存值并登记 `MirVar.owned_shell = true`；循环退出块在循环变量 `pop_scope()` 之后按 `iter_shell` 再 `pop_scope()`，正常结束、`break`/`continue` 释放一次，`return` 经 `release_maps_for_return` 释放；`Call`/方法结果与 `&[T]` 不登记，`?` 早退沿用既有口径。复用 `tess_array_release`/`tess_free`/`emit_agg_array_release`，不新增 runtime 符号。新增 `m23c_selfcheck_iter_shell_reclaim_win64.tess` 与两个夹具；Win64 与 Linux 双端 `.mir`/`.s` 逐字节一致、运行输出一致，内存用例通过。边界：嵌套临时外壳、自引用环、`std::json` 节点与 `?` 早退的迭代外壳仍不回收。

- **M23C 第四十八切片（0.5.102）结构体/枚举载荷数组外壳回收**：本地构造且未逃逸的结构体/用户枚举/内置 `Option`/`Result` 对象在释放对象本体前，回收其**直接数组字段/载荷**的 16 字节外壳——非 `[String]` 先 `tess_array_release` 归还缓冲引用再 `tess_free` 外壳，`[String]` 只回收外壳；`[Map]` 字段继续由 Map 快照释放缓冲并在快照释放时补 `tess_free` 外壳。新增独立的 `struct_array_fields`/`enum_array_payloads`/`emit_array_shell_release`/`emit_enum_array_release`（自举端 `110_lower.tess` 逐指令镜像，含重赋值旧值释放路径），不扩展 `struct_map_leaves`/`enum_carried_payloads` 谓词，避免改变既有聚合 Map 数组语义；不新增 MIR 指令/runtime 符号。嵌套结构体字段、嵌套枚举载荷、`Call`/方法结果来源、自引用类型环与 `std::json` 节点仍不回收。新增 `struct_enum_array_shell_reclaim.tess`/`struct_enum_array_shell_reclaim_memory.tess` 与 Win64 自检驱动；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，3M 次结构体/枚举数组载荷在 128 MiB 上限内完成。

- **M23C 第四十九切片（0.5.103）一层嵌套结构体字段/枚举载荷数组外壳回收**：本地构造且未逃逸的结构体/枚举根对象在回收直接数组字段/载荷后，进一步回收由新构造表达式（结构体字面量、`some`/`ok`/`err`、`Type::Variant(...)`）直接写入的**一层嵌套对象**中的直接数组外壳——结构体根记录 `(offset, ty)` 字段槽、枚举根记录 `(tag, index, ty)` 载荷槽；释放时结构体槽 `FieldGet` 后走 `struct_array_fields`，枚举槽按 tag `EnumPayload` 后走 `enum_array_payloads`，均复用 `emit_array_shell_release`/`emit_enum_array_release`。对象值字段读取、字段赋值、`return` 投影与枚举 `match` 将根绑定标记 `nested_escaped`（泄漏安全）；借用来源与调用结果不登记；整体重赋值不继承嵌套槽。更深层嵌套对象块、`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。新增 `MirOwnedNested` 与 `owned_nested_slots`/`mark_nested_escape`/`release_nested_direct`/`emit_nested_array_release`，`release_agg_var` 在直接字段/载荷前释放；不新增 MIR 指令/runtime 符号。双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致，1M 次嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十切片（0.5.104）一层嵌套对象本体回收**：`owned_nested_slots` 对结构体根的所有对象值字段与枚举根的所有对象值载荷，只要初始化表达式是新构造表达式（结构体字面量、`some`/`ok`/`err`、`Type::Variant(...)`）即登记，不再要求嵌套对象持有直接数组；`release_nested_direct` 在释放嵌套对象的直接数组外壳后发射 `tess_free` 归还嵌套对象块。`lower_assign` 的整值重赋值同步清空 `MirVar` 的嵌套槽并复位 `nested_escaped`，与参考端「重赋值不继承嵌套槽」一致。对象值字段读取、字段赋值、`return` 投影、枚举 `match` 仍标记 `nested_escaped`；借用来源、调用结果不登记。不新增 MIR 指令/runtime 符号；两层及以上嵌套对象块、`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。新增 `m23c_selfcheck_nested_object_reclaim_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次 20 字段嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十一切片（0.5.105）两层及以上嵌套对象本体回收**：`owned_nested_slots` 改为扁平槽数组并递归 `collect_owned_nested`，对结构体字面量、`some`/`ok`/`err`、`Type::Variant(...)` 在任意深度登记新构造子槽（父槽先于子槽）；新增递归 `emit_nested_children_release`/`release_nested_object` 按后序释放子槽、本层直接数组外壳与对象块。自举端 `MirVar`/`MirOwnedNested` 改为 `nested_parents`/`nested_offsets`/`nested_indices`/`nested_tys` 四数组，`lower_assign` 整值重赋值清空四数组并复位 `nested_escaped`；`release_agg_var` 以根 `-1` 调用递归释放。对象值字段读取、字段赋值、`return` 投影与枚举 `match` 仍标记 `nested_escaped`；借用来源、调用结果与整体重赋值后的嵌套槽不登记。不新增 MIR 指令/runtime 符号；`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。新增 `m23c_selfcheck_deep_nested_object_reclaim_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次三层嵌套构造在 128 MiB 上限内完成。

- **M23C 第五十二切片（0.5.106）整体重赋值的嵌套对象槽释放与重新登记**：`lower_assign` 整值重赋值时拷贝旧绑定的 `nested_parents`/`nested_offsets`/`nested_indices`/`nested_tys` 与 `nested_escaped`，在旧 `old_owned_obj` 根直接数组释放前按 `!old_nested_escaped` 调用 `emit_nested_children_release` 释放旧嵌套树（后序）；新值 `owned_obj` 成立时重新调用 `owned_nested_slots` 登记四数组并复位 `nested_escaped`，借用来源与调用结果不登记。与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_object_reassign_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内重赋值三层嵌套对象在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23C 第五十三切片（0.5.107）结构体字段赋值的嵌套对象旧槽释放与新槽登记**：`lower_assign` 直接字段赋值分支在根绑定未逃逸且右值为新构造表达式时调用 `replace_nested_field_slots`：定位根字段槽、`ILoad` 旧字段值并经 `release_nested_object` 后序释放，移除旧槽子树并重排 parent 索引，追加 `owned_nested_slots` 新槽并写回四数组；`lower_place` 移除字段路径的无条件 `mark_nested_escape`，`lower_unary` 的 `&` 字段路径与未替换字段赋值路径补回标记；与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_field_reassign_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内三层字段替换在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十四切片（0.5.108）嵌套路径字段赋值的嵌套对象旧槽释放与新槽登记**：`lower_place` 字段分支保存/置位/恢复 `suppress_nested_escape`，求址期间跳过 `mark_nested_escape`；`replace_nested_field_slots` 先以 `root_path_name` + `collect_field_path` 取得根绑定与完整字段链，经 `resolve_struct_field_path` 逐段解析偏移/类型并校验中间结构体，按父槽链定位目标槽（父槽链缺失回退泄漏安全），`ILoad` 旧值经 `release_nested_object` 后序释放、移除目标子树并重排 parent 索引，再登记被替换字段自身槽（`parent` 为重映射父槽或 `-1`）并把 `owned_nested_slots` 顶层槽挂到该字段槽、内部槽按新槽偏移平移；同时修复直接字段替换缺少字段自身槽的登记；与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_field_path_reassign_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内嵌套路径替换在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十五切片（0.5.109）嵌套对象逃逸标记按槽精确化**：`mark_nested_escape` 对字段路径以 `root_path_name` + `collect_field_path` 取得根绑定与字段链，经 `resolve_struct_field_path` 逐段解析偏移后在 `nested_parents/offsets/indices` 中沿父槽链定位目标槽，移除目标槽及其后代并重排 parent 索引（被别名化子树泄漏安全，兄弟子树与根仍释放）；字段链为空或非字段 place 置 `nested_escaped`；`EField` 降级接收者期间保存/置位/恢复 `suppress_nested_escape`，字段读取、`&` 与未替换字段赋值分别标记完整表达式、`operand` 与 `target`；与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_field_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内字段读取别名按槽逃逸在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十六切片（0.5.110）枚举 match 嵌套对象逃逸按载荷槽精确化**：`110_lower.tess` 新增 `find_nested_slot`、`remove_nested_target_slots`、`collect_match_pattern_targets` 与 `mark_match_nested_escape`；`lower_match` 以分支模式收集被载荷绑定别名化的槽目标（顶层与嵌套变体按 tag/载荷下标定位，通配/单元变体/标量绑定不产生目标，多分支取并集），移除目标槽及其后代并重排 parent 索引；字段路径 scrutinee 先解析 base 槽，非 place/非枚举 base/无法解析模式回退 `mark_nested_escape`；与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_match_payload_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内匹配仅绑定一个载荷而同时释放两个兄弟载荷在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十七切片（0.5.111）根对象取址嵌套对象逃逸标记**：`110_lower.tess` 在 `lower_unary` 的 `&`/`&var` → `EPath` 分支调用 `mark_nested_escape(operand)`，与参考端 `lower.rs` 的 `ExprKind::Path` 取址分支逐指令镜像：根绑定整棵嵌套对象槽表标记 `nested_escaped`（被借用子树泄漏安全、根对象本体仍释放），字段路径 `&r.field` 保持按槽精确移除；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_borrow_root_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内大根对象取址返回小嵌套别名在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十八切片（0.5.112）Option/Result 载荷提取嵌套对象逃逸按载荷槽精确化**：`110_lower.tess` 新增 `mark_nested_payload_escape`；`lower_try` 对 place 操作数在降级期间暂缓字段逃逸标记，完成后按 tag 0/载荷下标 0 从归属绑定槽表移除目标槽及其后代并重排 parent 索引；`EMethod` 在 `Option`/`Result` 的 `unwrap`/`unwrap_err` 接收者降级期间暂缓逃逸标记，调用完成后按目标 tag（`unwrap` 为 0、`unwrap_err` 为 1）/载荷下标 0 精确移除载荷槽，枚举根块、外层结构体根与兄弟槽照常释放；无法解析的 place 或非 Option/Result 编码回退 `mark_nested_escape`，对象结果再补 `mark_struct_escape`；与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_payload_extract_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，500k 次循环内 64 字段持有者字段路径 `?`/`unwrap` 提取小载荷在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第五十九切片（0.5.113）调用实参与对象返回值方法接收者的嵌套对象字段逃逸按槽精确化**：`110_lower.tess` 新增 `mark_object_arg_escape`，非空字段路径且不携带 `Map` 的对象值表达走 `mark_nested_escape` 仅移除字段槽子树，根对象、父对象与兄弟槽照常释放；根路径、非对象值、Map 携带与无法解析类型回退 `mark_struct_escape`；镜像参考端 `EMethod` 实参循环、对象返回值接收者（含载荷提取回退）与 `lower_call` 通用/枚举构造/`some`/`ok`/`err` 实参循环；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_call_arg_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环按值传递嵌套字段实参在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十切片（0.5.114）容器/聚合写入来源的嵌套对象字段逃逸按槽精确化**：`110_lower.tess` 新增 `is_scalar_mir_ty`，`mark_object_arg_escape` 对标量字段投影直接返回、不携带 `Map` 的对象值字段投影走 `mark_nested_escape` 仅移除字段槽子树，根路径、携带 `Map`/数组类型与无法解析类型回退 `mark_struct_escape`；镜像参考端数组字面量、重复数组、结构体字面量字段/默认值、数组下标赋值、数组 `push`/`set` 实参与结构体字段赋值（替换/未替换分支）右值的逃逸标记；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_container_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内结构体字面量字段与数组字面量写入嵌套字段来源在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23C 第六十一切片（0.5.115）未替换嵌套字段写入的目标根逃逸按槽精确化**：`110_lower.tess` 在 `lower_assign` 未替换字段赋值分支中，仅当目标类型不是「不携带 `Map` 的对象值」时调用 `mark_struct_escape(target)`，其余由末尾 `mark_nested_escape(target)` 按槽移除目标字段子树，根对象、父对象与兄弟槽照常释放；携带 `Map` 的目标字段类型与非对象目标保留整根逃逸回退；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_nested_field_write_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环内借用字段投影覆盖嵌套字段在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十二切片（0.5.116）复制型非标量字段投影逃逸短路精确化**：`110_lower.tess` 的 `is_scalar_mir_ty` 增加 `MString` 与 `MFnPtr` 分支，`mark_object_arg_escape` 对字符串句柄与函数指针字段投影直接返回，不再整根标记根绑定逃逸，根对象、父对象与兄弟槽照常释放；Map 携带类型、数组字段投影、根路径与无法解析类型仍回退 `mark_struct_escape`；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_copy_field_escape_win64.tess` 与两个夹具；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环传递/存储字符串与函数指针字段在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十三切片（0.5.117）携带 Map 的字段投影逃逸按快照槽精确化**：`110_lower.tess` 的 `MirVar` 增加 `snap_escaped: [Bool]`、`MirMapField` 增加点分 `path`（槽名保持下划线不变），`release_agg_var` 跳过已逃逸快照；新增 `mark_map_snapshot_escape` 按点分路径前缀匹配设置 `snap_escaped`，`mark_object_arg_escape` 对 `Map`/携带 `Map` 字段投影：对象值先 `mark_nested_escape`，快照命中则保留根对象、兄弟槽与非匹配快照释放，未命中回退 `mark_struct_escape`；`update_struct_map_snapshot` 跳过已逃逸旧快照释放并复位新快照；重赋值时旧快照按标志跳过释放、新快照全 false。与参考端 `compiler/src/lower.rs` 逐指令镜像；不新增 MIR 指令/runtime 符号；新增 `m23c_selfcheck_map_field_projection_escape_win64.tess`、`map_field_projection_escape.tess`/`map_field_projection_escape_memory.tess`；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环经 `r.m`/`r.inner.m` 字段投影传参在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。
- **M23C 第六十四切片（0.5.118）泛型调用实参逃逸标记补齐**：自举端 `110_lower.tess` 的 `lower_call` 已在分发前对非 `format`/`assert`/unsafe 内建与 std 内建模块调用统一执行 `mark_object_arg_escape`/`mark_agg_array_escape`/`mark_array_escape` 实参标记；本切片在参考端 `compiler/src/lower.rs` 的泛型自由函数、泛型关联方法与 impl 级泛型关联调用三个早返回分支补齐同一三连标记，消除双端 MIR 分歧与泛型返回别名悬垂读取；自举源码不改动。不新增 MIR 指令/runtime 符号/ABI/`Ty` 变体；新增 `m23c_selfcheck_generic_call_arg_escape_win64.tess`、`generic_call_arg_escape.tess`/`generic_call_arg_escape_memory.tess`；双端 `.mir`/`.s`（SysV 与 Win64）逐字节一致、运行一致，1M 次循环经泛型调用传递 `r.m` 字段投影在 128 MiB 上限内完成。`Call`/方法结果、自引用环与 `std::json` 节点仍按进程生命周期保留。

- **M23C 第七十二切片（0.5.126）表达式语句丢弃的新构造对象临时值回收**：自举端 `110_lower.tess` 的 `lower_stmt` `SExpr` 分支在数组临时回收之后，对 `fresh_object_expr` 且 `is_object_value_ty` 的表达式调用 `release_fresh_object_temp`：经 `value_expr_owned`/`setup_agg_binding` 接管 `Map` 快照、`owned_nested_slots` 收集新构造嵌套对象树，存入隐藏槽后以合成 `MirVar` 调用 `release_agg_var` 释放嵌套子树、直接数组外壳与快照并 `tess_free` 对象块；与参考端 `compiler/src/lower.rs` 逐指令镜像；普通函数/方法返回对象、字段/下标投影与临时 `?` 载荷对象块保持泄漏安全；新增 `m23c_selfcheck_discarded_object_temp_reclaim_win64.tess` 与 `discarded_object_temp_reclaim.tess`/`discarded_object_temp_reclaim_memory.tess`。
- **M23C 第七十一切片（0.5.125）表达式语句丢弃的自有数组临时外壳回收**：自举端 `110_lower.tess` 的 `lower_stmt` `SExpr` 分支在释放丢弃的 owned `Map` 临时值之后，对 `fresh_array_shell_expr` 判定为自有的数组值表达式按 `expr_ty` 数组值类型调用 `release_array_temp` 立即回收 16 字节外壳与缓冲引用（聚合数组走 `emit_agg_array_release`，`[String]` 只回收外壳，`[Map]`/嵌套数组先 `tess_array_release` 再 `tess_free`），与参考端 `compiler/src/lower.rs` 逐指令镜像；本地绑定/字段/下标读取、非临时 `Option`/`Result` 载荷提取与非临时 `?` 保持借用不释放；新增 `m23c_selfcheck_discarded_array_shell_reclaim_win64.tess` 与 `discarded_array_shell_reclaim.tess`/`discarded_array_shell_reclaim_memory.tess`。
- **M23C 第七十切片（0.5.124）Option/Result 载荷提取保守路径克隆外壳回收**：自举端 `110_lower.tess` 新增 `payload_extract_array_expr` 并在 `shell_owned_expr` 的数组值判定后优先返回 true，与参考端 `compiler/src/lower.rs` 逐指令镜像；非临时来源（本地绑定、字段投影、调用结果接收者与非临时 `?`）绑定时仍先克隆载荷外壳、源载荷外壳仍由接收者释放，但绑定的克隆 16 字节外壳在作用域退出与重赋值等路径回收（`[String]` 只回收外壳，`[Map]`/聚合数组沿用既有 buffer/walk 顺序）；临时构造来源继续转移原载荷外壳；新增 `m23c_selfcheck_payload_extract_clone_shell_reclaim_win64.tess` 与 `payload_extract_clone_shell_reclaim.tess`/`payload_extract_clone_shell_reclaim_memory.tess`。
- **M23C 第六十九切片（0.5.123）Option/Result 载荷提取与 `?` 数组外壳所有权精确化**：自举端 `110_lower.tess` 新增 `is_option_result_expr`/`fresh_payload_extract_owned`/`owned_try_array_expr`，更新 `owned_call_array_expr`、`fresh_array_shell_expr`、`shell_owned_expr`（`ETry`）与 `lower_return` 复制判定，并将 `array_expr_owned`/`value_expr_owned`/`element_owned` 改为 `MirLower` 方法，与参考端 `compiler/src/lower.rs` 逐指令镜像；零参 `unwrap`/`unwrap_err` 非 `Option`/`Result` 接收者按普通方法自有外壳，临时 `some`/`ok`/`err` 接收者与 `?` 临时操作数接管载荷外壳，本地绑定/字段/调用结果保持保守克隆/泄漏路径；新增 `m23c_selfcheck_payload_extract_array_shell_reclaim_win64.tess` 与 `payload_extract_array_shell_reclaim.tess`/`payload_extract_array_shell_reclaim_memory.tess`。
- **M23C 第六十八切片（0.5.122）lambda 数组值参数克隆与本地函数指针间接调用结果数组外壳回收**：自举端 `110_lower.tess` 的 `lower_lambda` 以 `clone_array_value` 克隆数组值参数并登记 `owned_shell` 与 `param_end`，隐式 Unit 返回前调用 `release_param_shells(-1)`；`owned_call_array_expr` 对 `Call` 一律返回 true，本地函数指针分支两处 `ICallIndirect` 后调用 `release_fresh_array_args`，与参考端 `compiler/src/lower.rs` 逐指令镜像；`Option`/`Result` 载荷提取与 `?` 保持保守边界。
- **M23C 第六十七切片（0.5.121）调用/方法结果来源数组绑定外壳回收**：自举端 `110_lower.tess` 将 `shell_owned_expr` 改为 `self` 方法，新增 `owned_call_array_expr`（以 `lookup_var` 排除本地函数指针间接调用、零参 `unwrap`/`unwrap_err` 排除）与 `fresh_array_shell_expr`，并在 `lower_let`/赋值/`release_fresh_array_args`/`lower_for`/重复数组嵌套 transfer 与参考端 `compiler/src/lower.rs` 逐指令镜像；调用结果绑定直接接管 16 字节外壳并在作用域退出、重赋值、`break`/`continue`、`return` 转移、循环结束与实参返回后释放（`[String]` 只回收外壳），`Option`/`Result` 载荷提取与间接调用保持保守边界。
- **M23C 第六十六切片（0.5.120）Option/Result 载荷数组提取返回值复制语义补齐**：自举端 `110_lower.tess` 新增 `is_option_result_ty` 与 `array_payload_extract_expr` 方法，并在 `lower_return` 对 `unwrap`/`unwrap_err` 载荷数组返回值在释放源绑定前调用 `clone_array_value`（`tess_array_clone`），与参考端 `compiler/src/lower.rs` 逐指令镜像；返回数组保持有效，源 `Option`/`Result` 对象块与直接数组载荷外壳仍照常释放，直接局部/参数数组返回继续转移外壳，Map 携带提取保持既有克隆路径。
- **M23C 第六十五切片（0.5.119）数组字段/下标投影返回值复制语义补齐**：自举端 `110_lower.tess` 新增 `array_projection_expr` 并在 `lower_return` 对字段/下标数组投影返回值在释放源绑定前调用 `clone_array_value`（`tess_array_clone`），与参考端 `compiler/src/lower.rs` 逐指令镜像；返回数组保持有效，根对象、嵌套对象与兄弟数组外壳仍照常释放，直接局部/参数数组返回继续转移外壳，Map 携带数组投影保持既有克隆路径。

- **M23D 第七切片（0.5.85）Win64 `__chkstk` 式栈探测**：`src/120_target.tess` 新增 `probes_stack`，`src/130_asm.tess` 在 Win64 函数帧 `frame > 4096` 时于 `pushq %rbp; movq %rsp, %rbp` 与单次 `subq $frame, %rsp` 之间发射与参考端逐字符相同的探测循环（`%r11` 负偏移、`testq (%rsp, %r11), %r11` 逐页触页、`cmpq $-<frame>, %r11` + `jg`），只改 `%r11`、不改 `%rsp`，`.pdata` unwind 形状不变。`compiler/src/link/pe.rs` 的 `SizeOfStackCommit` 恢复 Windows 默认 `0x1000`（reserve 保持 8 MiB），撤销第三十切片的 8 MiB 提交规避；SysV 字节不变。Windows 宿主大帧用例断言自举与参考端 `.mir`/`.s` 逐字节一致、双端产物输出一致与 PE 头字段。

- **M24 第八切片（0.5.77）DAP 去 LLVM 环境变量与自举别名/常量**：`src/90_main.tess` 的 `dap_find_lldb` 删除 `TESS_LLVM_PREFIX`/`LLVM_SYS_231_PREFIX` 探测（仅保留 `TESS_LLDB_DAP`、Windows 默认 LLVM 安装目录与 `PATH`）；`src/110_lower.tess` 补齐类型别名展开（`collect_structs` 别名条目 + `find_alias_target`）与模块级常量引用（`collect_consts`/`find_const`，按声明类型在引用点降级），v0.4 `types` 夹具不再 `E4008`；`verify_v04.sh` 自行解析 `TESS_LINK`/`TESS_RUNTIME_ARCHIVE`；`build.ps1` 改用新的 `tessc build --link-object` 合并 `.rsrc`（原始 `--link-arg` 仍 `E4020`）。验收：Windows x86-64 上 `verify_v04.sh` 与 `verify.ps1` 通过，`cargo test` 全绿；Linux 专属固定点/ELF 套件仍需 Linux x86-64 复跑；M24 仍进行中。
- **M24 第四切片（0.5.73）panic 源位置与帧栈镜像**：`src/110_lower.tess` 无条件发射 `ISourceLoc`（函数入口与每条语句），`src/130_asm.tess` 按 `source_file` 在 `.rodata` 发射文件/帧名字符串，并在 panic 点与函数入口/返回内联读写平台垫片导出的 `tess_panic_state_area`/`tess_panic_frame_names`/`tess_panic_frame_lines`（不使用入口函数调用）；`src/90_main.tess` 把根源路径传给 `emit_program_with_source`/`emit_test_program_with_source`。验收：与 Rust 参考端 Win64 `.mir`/`.s`/`.obj` 逐字节一致，自举 panic 输出含 `--> file:line:col` 与 `stack:`。

- **工具链**：`tess build` 把模块图降级为 MIR，经自研汇编器、ELF64/COFF 目标文件与 `tess-link`（Windows 为 `tessrt.lib`）链接为原生可执行文件；旧「`.ll` + clang + `runtime.c`」路径与 `TESS_BOOTSTRAP_LEGACY_LLVM` 已在 v0.5 M24 第一切片删除（`--emit-llvm`/`--llvm-only` 退出 2）；`tess run` 构建并执行、透传退出码与参数，并把 `--debug`/`--json-errors` 传给代码生成；`tess run` 默认在 `TEMP` 构建，运行后清理，显式 `-o` 时保留产物；`tess check/test/fmt/doc` 支持目录递归收集 `.tess`。
- **测试运行器**：`tess test` 把内建 `test` 块编译为独立函数，以子进程 + 序号隔离执行；每个 suite 在 `TEMP` 使用唯一路径（`tess-test-<stem>[-n]`），运行后清理可执行文件；默认 TAP，`--format=json|jsonl` 输出 JSON Lines；全部通过退出 0、否则 1。
- **格式化**：`tess fmt` 为 token 级规范格式化（保留注释与至多一个空行、幂等），`--check` 仅报告将变更文件并以 1 退出；输出与参考实现 golden 一致。
- **文档生成**：`tess doc` 从 `///` 注释生成 Markdown/HTML（`--format=html`），`-o <dir>` 写文件；覆盖 struct/enum/trait/fn/const/type/test/import 与 impl 方法。
- **调试与结构化 panic**：`build --debug` 与 `run --debug` 由自研汇编后端发出版本稳定的 `.file`/`.loc`，自研 `debug.rs` 生成 `.debug_info`/`.debug_line`/`.eh_frame`（不调用 clang）；`build/run --json-errors` 让运行期 panic 输出含位置与 Tess 帧栈的 JSON Lines。
- **DAP**：`tess dap [<file>] [-- args...]` 用 `--debug` 构建产物并代理 `lldb-dap` 的 Content-Length 帧；给出源文件时改写 `launch` 注入 `program`/`args`。`lldb-dap` 缺失时返回 2。
- **诊断**：按 `(line, column, code)` 稳定排序，并对完全相同的语义诊断去重（与参考实现的语义 `dedup` 一致）；支持人类可读与 §7.3 JSON Lines（`code/severity/message/span/notes/fixes`）。
- **模块图（v0.4 M13–M17）**：支持 `import "相对路径.tess" as 别名;` 文件引入、`import std::<name>;` 标准库目录查找（`--stdlib-dir` / `TESS_STDLIB`，多根歧义报 `E3009`）与 `stdlib` 查询子命令；按 `pub` 检查跨模块可见性，产出 `E3002/E3005/E3007/E3008/E3009/E3010/E3011`。加载后把模块图**降级**为单一 `Program`（非根声明改写为 `<模块键>::<名称>`），沿用既有检查器与代码生成，两端诊断码与行列区间一致。
- **自举**：源码由 Tess 编写，用 Rust 参考实现 `tessc` 构建为原生可执行文件 `tess`；源码自身即模块图（`src/90_main.tess` 通过 `import` 关联其它片段，构建脚本不再 `cat` 拼接），`tess` 以完整管线检查自身模块图（零诊断），并能独立编译多文件测试语料。

## 目录

```
compiler-tess/
├── README.md
├── build.sh                 # Linux 构建：生成两个片段后由模块图根 src/90_main.tess 构建（不再文本拼接）
├── build.ps1                # Windows PowerShell 构建：默认嵌入图标 + VERSIONINFO；-NoResources 跳过
├── verify.sh                # Linux：构建 + M5–M17 双端一致性 + v0.3 ABI/插件与 v0.4 模块图校验
├── verify.ps1               # Windows PowerShell 版 verify.sh
├── verify_stage2.sh         # Linux：stage1→stage2→stage3 固定点（逐字节一致）验收
├── verify_v04.sh            # v0.4 引导端与参考实现的诊断/运行/标准库对照（纯 shell）
├── resources/
│   └── tess.rc              # 图标 + VERSIONINFO（tessc res 编译后经 --link-object 合并）
├── build/                   # 生成物（不纳入版本控制）
└── src/
    ├── 00_prelude.tess      # imports + 字符分类
    ├── 10_token.tess        # Token / Diagnostic / 关键字
    ├── 15_ast.tess          # AST 类型（Span/Expr/Stmt/Decl/...）
    ├── 20_diag.tess         # 诊断稳定排序
    ├── 30_lexer.tess        # 词法分析
    ├── 40_parser.tess       # 诊断式语法分析（错误恢复）
    ├── 45_ast_parser.tess   # AST 解析器（仅语法合法输入）
    ├── 46_modules.tess      # v0.4 模块图：加载/路径校验/环检测/降级/标准库根
    ├── 50_json.tess         # JSONL / 人类可读输出
    ├── 55_fmt.tess          # token 级规范格式化（注释/偏移保留）
    ├── 58_doc.tess          # /// 文档注释 → Markdown/HTML
    ├── 60_ty.tess           # 语义类型 Ty + 合一表 Infer
    ├── 70_sema.tess         # 名称解析、类型检查、可变性/借用、穷尽性 + 表达式类型表
    ├── 80_codegen.tess      # 共享 CgOptions/CgExtern/cg_pick_str（M7 LLVM IR 发射已于 v0.5 M24 删除）
    ├── 84_version.tess      # 生成物：CLI 版本号（来自 compiler/Cargo.toml，由 build.sh 生成）
    ├── 100_mir.tess         # v0.5 M23A：MIR 数据模型、确定性打印与结构校验器
    ├── 110_lower.tess       # v0.5 M23A：AST→MIR 降级（标量/控制流核心）
    ├── 120_target.tess      # v0.5 M23B：目标/ABI/布局表（Linux SysV、Win64）
    ├── 130_asm.tess         # v0.5 M23B：指令选择、寄存器分配与汇编打印
    ├── 140_encode.tess      # v0.5 M23B：AT&T 解析、x86-64 编码与重定位
    ├── 150_obj.tess         # v0.5 M23B：ELF64 ET_REL 与 Win64 COFF 目标文件写入
    ├── 89_bridge.tess       # v0.5 M23D：插件桥接 MIR 镜像（dynamic/static）
    └── 90_main.tess         # CLI 入口（check/build/run/test/fmt/doc/dap/abi/stdlib）；模块图根
```

自 v0.4 起，编译器不再用 `cat` 拼接源码：`src/90_main.tess` 是模块图根，通过
`import "相对路径.tess" as 别名;` 引入其它片段，各片段以 `pub` 导出、以
`别名::名称` 跨文件引用。`tessc build src/90_main.tess` 会按 v0.4 规则加载整张
模块图（含环检测、别名冲突与可见性检查）后一次性编译。原先的
`82_codegen_expr.tess` 因扩展 `impl Cg`（v0.4 禁止跨模块 impl，E3011）并入
`80_codegen.tess`；`87_abi_cmd.tess` 与 `88_dap.tess` 因与驱动互相引用并入
`90_main.tess`。

## 构建与运行

前置（Linux）：Rust 参考实现已构建（`compiler/target/debug/tessc`，可用 `TESS__TESSC` 覆盖）。默认构建路径只依赖自研汇编器、`tess-link` 与 runtime 归档，不调用 clang，也不再需要 `compiler/src/runtime.c`（v0.5 M24 第一切片已删除自举端的嵌入 runtime 与旧 LLVM 路径）。`build.sh` 只需要 bash/coreutils/sed/awk，不再依赖 Python，也不处理 Windows 资源。

`build.sh` 在 Linux 上只用 sed/awk 生成一个片段：把 `compiler/Cargo.toml` 的 `package.version`（即参考实现的 `CARGO_PKG_VERSION`）补零为四段写入 `src/84_version.tess`；随后以 `src/90_main.tess` 为模块图根调用 `tessc build -o build/tess`，最后用 `--diag-digest` 自检零诊断。`tess --version` 与 `--help` 头部读取 `84_version.tess`。图标与 VERSIONINFO 只在 Windows 的 `build.ps1` 中通过自研 `tessc res` 编译，`build.sh` 不校验、不链接 `resources/tess.rc`。

Windows PowerShell 下可用 `build.ps1`：它定位 `compiler/target/debug/tessc.exe`（可用 `-Tessc` 或 `TESS__TESSC` 覆盖），缺失时先在 `compiler/` 执行 `cargo build`。Windows 上默认用自研 `tessc res`（v0.5 M22L，等价于独立 `tess-res`）把 `resources/tess.rc` 编译为 COFF `.rsrc` 对象 `build/tess.obj`，再通过 `--link-object` 传给 `tessc build`，产物因此带有 `design/icon/tess.ico` 图标与 VERSIONINFO（`Tess Language` / `delly-net` / 版本随 `compiler/Cargo.toml`）。资源编译失败退出 2，可传 `-NoResources` 跳过资源步骤做最小构建；M22M 已打通 Windows x64 的常规 Tess 程序链接与运行，但本目录的自举前端已交付 MIR 降级（M23A）、汇编/ELF64 目标文件发射（M23B 第一/第二切片）、Win64 汇编发射（M23B 第三切片）与 Win64 COFF 目标文件写入（M23B 第四切片），M23C 第一切片已补齐 std 内建运行时映射，并让自举端 `build`/`run` 接入自研目标文件 + `tess-link` + runtime 归档；`build.sh` 可完整构建 `tess` 并通过 `--diag-digest` 自检。Windows 上 `build.ps1` 通过 `--link-object` 合并资源对象（M24 第八切片新增；原始 `--link-arg` 在自研链接路径仍报 `E4020`）；M23C 第三切片已交付自举端 unsafe 内建与 `build-runtime`（runtime 重建），第四切片已交付 `format`、range 形式 `for` 与字符字面量，第五切片已交付数组字面量与重复、下标读取、`.len()`/`.is_empty()` 与 `for-in` 数组迭代，第六切片已交付结构体字面量与默认字段、字段读取与字段赋值，第七切片已交付非泛型用户枚举、单元与带载荷变体构造及 `match` 变体/字面量/通配模式（简单载荷绑定），第八切片已交付内置 Option/Result 的 `some`/`ok`/`err`/`none` 构造、`some`/`none` 匹配、`?` 传播与 `Error::new`，第九切片已交付 `push`/`set`/`pop`/`sort`/`contains`/`slice` 全部数组方法（含 Int/String/Float64/Bool/UInt8 语料与字符串数组切片的 immortal 引用计数修正），第十切片已交付数组下标赋值 `xs[i] = v`，第十一切片已交付复合下标赋值 `xs[i] += v`/`-=`/`*=`/`/=`/`%=`（参考端与自举端同步按 `ArrayGet → Binary → ArraySet` 降级，定长数组元素复合赋值仍 `E4008`），第十二切片已交付内置 `Option`/`Result` 方法 `is_some`/`is_none`/`is_ok`/`is_err`/`unwrap`/`unwrap_err`（逐指令镜像参考端，`unwrap_or` 等未支持方法 `E4008` 失败闭合），第十三切片已交付 String 方法 `len`/`trim`/`to_upper`/`to_lower`/`to_string`/`contains`/`starts_with`/`ends_with`/`split`/`chars`/`parse_int` 与标量 `to_string`（逐指令镜像参考端，`String.is_empty()` 等未支持方法 `E4008` 失败闭合），第十四切片已交付 `std::cli` 的 `args`/`env`/`exit`、`std::path` 的 `join`/`basename`/`dirname`/`extension` 与 `std::string` 的 `byte_slice`/`byte_find` 调用（逐指令镜像参考端，其余 `std::process`/`std::dynlib` 调用 `E4008` 失败闭合），第十五切片已交付 `std::fs` 的 `read_text`/`write_text`/`write_bytes`/`copy`/`exists`/`is_dir`/`remove`/`list_dir` 调用（`Result<Unit|String, Error>` 经共享 `Result` 助手构造并通过 `?` 传播，逐指令镜像参考端），第十六切片已交付 `std::process` 的 `run`/`spawn`/`poll`/`read`/`write`/`wait`/`close_stdin`/`stdin_read`/`stdout_write` 调用（`Result<Output, Error>` 经共享 `Result` 助手构造，`Output`/`Error` 不透明字段按固定偏移读取，String `+`/比较降级为 `tess_str_concat`/`tess_str_cmp`，逐指令镜像参考端），第十七切片已交付 `std::dynlib` 的 `open`/`close`/`abi_version`/`info`/`has_symbol`/`last_error` 调用（`&`/`&var` 模块参数在降级时解引用为模块指针以匹配运行时单元格约定，逐指令镜像参考端并针对 `libc.so.6` 端到端运行），第十八切片已交付 `std::io` 的 `stdin`/`stdout`/`stderr`/`read_line`/`write`/`flush` 调用（`read_line` 空缓冲区映射 `Err`、`write`/`flush` 非零状态映射失败，逐指令镜像参考端并带标准输入端到端运行），第十九切片已交付泛型枚举语料子集（类型实参标注、无标注构造的类型参数推断、函数参数/返回值标注与泛型枚举作为载荷，声明槽类型保持 `ptr<struct<T>>` 而表达式类型使用单态化实参类型，嵌套泛型载荷 `E4008` 失败闭合），第二十切片已交付 `impl` 方法与静态方法语料子集（方法收集为 `tess_m_<Type>_<method>` 符号、`self: &Self`/`&var Self` 接收者按 `ptr<ptr<struct>>` 槽降级、`self.field`/`self.method()` 与 `Type::new` 静态构造调用，跨模块 `a::S` 名称与参考端符号一致，逐指令镜像参考端并完成 SysV/Win64 汇编对拍），第二十一切片已交付引用接收者方法分派（`&var [T]`/`&String`/`&Option`/`&Result` 自动解引用）、调用实参类型提示（自由函数/静态方法/枚举载荷）与内建调用结果类型推断，并把 MIR/汇编文本渲染改为分片平衡合并以约束自举内存占用（自身源码 `--emit-mir` 零诊断、峰值约 1.2GB、两遍逐字节一致）；`std::vec` 与 `std::map` 模块限定调用已分别由第二十八/第二十九切片（0.5.81/0.5.82）交付；第二十二切片已交付自举端内存治理与 UTF-8 字符串发射（`std::string.byte_at`、汇编字节游标解析、标签/符号哈希索引、符号归并排序、目标文件 UTF-8 字节与字符标量发射），自身源码 `--emit-asm`/`--emit-obj` 与参考端逐字节一致（汇编峰值约 1.6GB、目标文件约 2.8GB，8GB 机器上须单线程运行）。第二十三切片（0.5.63）已交付双端数组 `get`（越界/负下标 `none`、命中 `ArrayGet`+`Some`）与自举端 Int64 最小值字面量补码解析，并修正 runtime `tess_str_parse_int` 的溢出 panic；关闭 `m3/array_value_semantics`、`m3/arrays_for`、`m7/arrays_for`、`ok/cast` 四个 run 语料缺口。M23D 第一切片（0.5.62）已把 stage1→stage2→stage3 固定点固化为 `compiler/tests/m23d.rs` 与 `verify_stage2.sh`：三者逐字节一致、`--version` 一致为 `0.5.65.0`、`--diag-digest` 零诊断，并记录 run 语料基线（0.5.65 起为 43 个中 40 个可构建、3 个已知缺口）。它**不**重新生成 `src/84_version.tess`（`src/85_runtime_src.tess` 已随 v0.5 M24 第一切片删除），也**不**执行版本校验与 `--diag-digest` 自检；需要这些能力时仍使用 `build.sh`。`verify.ps1` 对应 `verify.sh`，会先调用 `build.ps1`（因此默认包含资源）再运行完整的 M5–M17 一致性与 ABI 测试；M23D 第四切片起同一次 cargo 测试还运行 `m23d_windows` 的 Windows x64 插件桥接对拍（不再标注跳过）。

```bash
# 仓库根目录（Linux；构建 + 自检，产物 compiler-tess/build/tess）
compiler-tess/build.sh

# Linux 完整一致性 / 自举验收（先 build.sh，再 cargo test m5–m17 与 verify_v04.sh）
compiler-tess/verify.sh

# Windows PowerShell（默认嵌入图标 + VERSIONINFO；verify.ps1 会先构建再跑完整测试）
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess/build.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess/verify.ps1

# 指定 tessc 与输出路径
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess/build.ps1 `
    -Tessc compiler/target/debug/tessc.exe -Output compiler-tess/build/tess.exe

# 跳过资源步骤的最小构建（产物无图标）
powershell -NoProfile -ExecutionPolicy Bypass -File compiler-tess/build.ps1 -NoResources

# 检查单个文件：默认执行词法+语法+语义检查（退出码 0/1/2）
compiler-tess/build/tess check path/to/file.tess

# 仅做词法+语法（与参考实现的 --syntax-only 等价）
compiler-tess/build/tess check --syntax-only path/to/file.tess

# JSON Lines（§7.3）
compiler-tess/build/tess --diagnostics=json path/to/file.tess

# 内部用途（M5/M6 一致性测试），非面向常规使用：
# 每个诊断输出一行 `code line col end_line end_col`
compiler-tess/build/tess --diag-digest path/to/file.tess

# 版本与帮助（版本号来自 compiler/Cargo.toml）
compiler-tess/build/tess --version
compiler-tess/build/tess --help

# 编译为原生可执行文件并运行
compiler-tess/build/tess build -o out/app path/to/main.tess
compiler-tess/build/tess run path/to/main.tess -- arg1 arg2

# run 透传调试/结构化 panic；默认临时产物运行后清理，-o 保留产物
compiler-tess/build/tess run --debug -o out/app path/to/main.tess
compiler-tess/build/tess run --json-errors path/to/main.tess

# 写出 MIR（out/app.mir）后继续后续阶段（v0.5 M23A）
compiler-tess/build/tess build --emit-mir -o out/app path/to/main.tess

# 仅输出 MIR（out/app.mir），停在 MIR 阶段（v0.5 M23A）
compiler-tess/build/tess build --emit-mir --no-link -o out/app path/to/main.tess

# 仅输出 AT&T 汇编（out/app.s），停在汇编阶段（v0.5 M23B 第一/第三切片，Linux SysV 与 Win64）
compiler-tess/build/tess build --emit-asm --no-link -o out/app path/to/main.tess

# 仅输出目标文件（Linux 为 out/app.o、Windows 宿主为 out/app.obj），停在目标文件阶段（v0.5 M23B 第二/第四切片：ELF64 与 COFF x64）
compiler-tess/build/tess build --emit-obj --no-link -o out/app path/to/main.tess

# 默认 build/run 写出自研目标文件后调用 tess-link + runtime 归档（M23C 第一切片）。
compiler-tess/build/tess build -o out/app path/to/main.tess

# 自举 `tess` 的 `--link-arg` 在自研链接路径上报 E4020；需要额外链接参数时请使用 `--emit-obj --no-link`。
# 参考端 `tessc build` 用 `--link-object` 合并额外目标文件（例如 `tessc res` 产出的 `.rsrc`）。
# `--emit-llvm` / `--llvm-only` 已在 v0.5 M24 移除：出现即退出 2，并提示改用
# `--emit-mir` / `--emit-asm` / `--emit-obj`。

# 调试与结构化 panic
compiler-tess/build/tess build --debug -o out/app path/to/main.tess
compiler-tess/build/tess build --json-errors -o out/app path/to/main.tess

# 测试运行器（默认 TAP；也可 --format=json）
compiler-tess/build/tess test path/to/file-or-dir
compiler-tess/build/tess test --format=json path/to/file.tess

# 格式化与文档
compiler-tess/build/tess fmt --check path/to/file-or-dir
compiler-tess/build/tess fmt path/to/file.tess
compiler-tess/build/tess doc --format=md -o docs path/to/file-or-dir
compiler-tess/build/tess doc --format=html path/to/file.tess

# DAP（缺少 lldb-dap 时退出 2）
compiler-tess/build/tess dap path/to/main.tess -- arg1 arg2
```

`check/test/fmt/doc` 接受文件或目录；目录递归收集 `.tess`（显式给出的非 `.tess` 文件也会被检查）。`check` 结束时打印与 `tessc` 一致的摘要：无错误 `checked N file(s): no errors` 写 stdout，有错误 `checked N file(s): N error(s)` 写 stderr；`--diagnostics=json` 与 `--diag-digest` 为机器消费模式，不打印摘要。退出码：成功 0、编译诊断或测试失败 1、参数/IO/工具链错误 2。

运行时通过 `TESS_RUNTIME_ARCHIVE`（未设置时为相对工作目录的 `runtime/prebuilt/<triple>/libtessrt.a`，Windows 为 `tessrt.lib`）定位，可由 `tessc build-runtime` 重建。自举端不再读取或嵌入 `compiler/src/runtime.c`（v0.5 M24 第一切片删除），`TESS_RUNTIME_C` 与 `TESS_CLANG` 对自举构建不再生效；`TESS_LINK` 可指定 `tess-link`（默认从 `PATH` 查找）。

## v0.3 M10–M11：动态库

`87_abi.tess` 实现与参考端一致的严格 TOML 子集解析、FFI 校验、确定性头文件/`.tessabi.json` 生成与 FNV-1a 哈希；驱动内联的 ABI 命令提供 `check --lib`、`build --lib`、`abi verify|diff`。

```bash
compiler-tess/build/tess check  --lib --manifest path/to/tess.toml
compiler-tess/build/tess build  --lib --manifest path/to/tess.toml -o dist
compiler-tess/build/tess abi verify dist/math/math.tessabi.json
compiler-tess/build/tess abi diff old.json new.json
```

- `build --lib` 走自研路径：把根模块降级为 MIR，`88_cdylib.tess` 按 `tess.toml` 导出表生成 C ABI 包装（标量/`&String`/`&[T]`/`&Struct`/`Result`、`setjmp` panic 边界、`tess_abi_version`/`tess_abi_info`），经自研汇编器与 ELF64/COFF 目标文件、`tess-link --shared` 与 runtime 归档产出 Linux `.so`（Win64 视图/COFF 分支仅代码镜像，未在 Windows 宿主验收），不再生成 `.ll`/C 源码或调用 clang；`--emit-asm` 写 `<name>.s`，`--debug`/`--link-arg` 按参考端口径 `E4020` 失败闭合。
- 同一 `math` 夹具生成的头文件与清单与 Rust 参考端**逐字节一致**；`verify.sh` 对 E9001–E9006 比较两端错误码集合并运行 C 与 Python `ctypes` 消费夹具，另用运行时探针校验 `R1102`（导出符号缺失）映射。
- M12A/M12B 的 L2 插件已镜像：`87_plugin.tess` 生成 `plugin::<别名>` 合成模块，`46_modules.tess` 注入模块键 `plugin_<别名>_api` / `plugin_<别名>`，`70_sema.tess` 跳过 extern 函数体并注册 `std::dynlib`。M23D 第三切片起默认路径由 `89_bridge.tess` 生成 dynamic/static MIR 桥接（`tess_plugin_<alias>_<export>`、`tess_bridge_*` 助手与 `.rodata` 字符串），插件动态库走 `88_cdylib.tess` 自研 cdylib 路径，不再生成 C 桥接、`.ll` 或调用 clang；旧 C 桥接过渡路径（`TESS_BOOTSTRAP_LEGACY_LLVM`）已在 v0.5 M24 第一切片删除；M23D 第四切片起 Windows 宿主插件桥接与 PE32+ 插件动态库可用（`compiler/tests/m23d_windows.rs`）。

```bash
# dynamic：先按契约把 source 构建为 dist/<别名>/<target>/<别名>.so（Windows 为 .dll），再链接宿主
compiler-tess/build/tess build --plugin-mode=dynamic host/src/main.tess
# static：插件源码编入宿主模块图，只产单个可执行文件
compiler-tess/build/tess build --plugin-mode=static host/src/main.tess
# 校验清单并与真实库交叉比对（Linux 动态库后缀为 .so）
compiler-tess/build/tess abi verify dist/math/math.tessabi.json --library dist/math/x86_64-unknown-linux-gnu/math.so
```

- 桥接 C 使用自举端内部 ABI（`&String` 为 `TessString *`）；static 直接调用 `tess_fn_plugin_<别名>__<fn>` 并安装 panic 守卫，dynamic 通过 `tess_plugin_open`/`tess_plugin_symbol` 惰性加载。
- 无静默回退：static 缺 `source` 报 `E9007`，dynamic 缺 `path` 且无 `source` 报 `E9008`；插件 panic 在两种模式下均映射为 `R1104`。

## 一致性验收

- `compiler/tests/m5.rs`：对 `compiler/tests/fixtures/**/*.tess` 全部**语法**语料，比较参考实现 `check_source` 与 `tess --syntax-only` 的 `(code, start.line, start.column, end.line, end.column)`；要求自举源码模块图（根 `src/90_main.tess`）在纯语法管线零诊断。
- `compiler/tests/m6.rs`：对 `compiler/tests/fixtures/semantics/{ok,err}/**` 语义语料，比较参考实现 `check_source_full` 与 `tess` 默认管线的同一摘要；要求自举源码模块图（经 `module::load_graph` 降级）在完整管线零诊断，并校验 `--syntax-only` 不产生 E3xxx–E6xxx。`verify_v04.sh` 进一步对照 v0.4 多文件语料的诊断、运行输出与标准库解析。
- `compiler/tests/m23a.rs`：在空 `PATH` 下用自研汇编/链接路径构建 `compiler-tess/tests/m23a_selfcheck*.tess` 驱动，运行手写 AST 与词法/语法解析两条入口的 MIR 降级，与 Rust `--emit-mir` 文本逐字节对比，验证两遍确定性，并检查 `compiler-tess` 全模块图可降级为 MIR。
- `compiler/tests/m23d.rs`：M23D 固定点与自举 cdylib。用 `tessc` 构建 stage1，再用 stage1 构建 stage2、stage2 构建 stage3，断言三者逐字节一致、`--version` 一致且对自身模块图 `--diag-digest` 零诊断；同时遍历 `compiler/tests/fixtures/run/**`（排除 `err/`），断言 stage2/stage3 构建分类一致且失败集合与 `KNOWN_UNSUPPORTED` 一致（0.5.67 起为空，43 个可构建）。第二切片（0.5.68）另用 stage1 以空 `PATH` 的 `build --lib --emit-asm` 构建 `math`/`point`/`flags` 夹具，断言其 `.s`/`.so` 与 `tessc` 输出逐字节一致、`abi verify` 通过，并校验 `--debug`/`--link-arg` 以 `E4020` 失败闭合。第三切片（0.5.69）新增 `bootstrap_plugin_matches_reference_and_runs`：以绝对 manifest 路径复制 `plugins/dyn` 夹具，分别构建 dynamic/static 宿主，断言双端 `.mir`/`.s`/`.so` 逐字节一致、运行输出一致（含 panic 1104），并校验 `--debug` 以 `E4020` 失败闭合且不落宿主产物。M24 第一切片（0.5.70）新增 `bootstrap_rejects_removed_llvm_options`：断言 `build --emit-llvm`/`--llvm-only` 与 `test --emit-llvm` 退出 2、给出迁移提示且不写 `.ll`/产物。测试内存开销约 2.8GiB/次，须 `--test-threads=1` 或依赖测试内串行锁。
- `compiler/tests/m7.rs`：用 Rust 参考实现构建自举编译器，再用它对 `compiler/tests/fixtures/run/m7/**` 执行 `build` / `run`，断言 stdout、退出码与构建失败诊断（沿用无 clang 时跳过的历史基线）。旧 `--emit-llvm`/`--llvm-only` 与内嵌 runtime 用例已在 v0.5 M24 第一切片删除。
- `compiler/tests/m8.rs`：覆盖工具链：`test` TAP/JSON 与失败隔离、并发 `test` 套件互不覆盖、`fmt` golden/幂等/`--check`、`doc` Markdown/HTML/`-o`、目录递归、`--json-errors` 结构化 panic、`--debug` DWARF（IR `!DILocation` + 二进制 `.debug_info`/`.debug_line`）、`run` 透传 `--debug`/`--json-errors` 与默认 TEMP 隔离清理，以及 `dap` `initialize` 握手（无 clang/lldb-dap 时跳过）。`test --emit-llvm` 用例已在 v0.5 M24 第一切片删除。

比较口径：**错误码 + 行列区间一致**；诊断消息文本允许差异，因此本编译器只保证语义等价，不承诺逐字节复刻参考实现文案。

```bash
compiler-tess/verify.sh
```

## 限制

- 语义检查为**核心子集**：trait bound 覆盖内联/`where` 合并与实参满足性校验，但不做 trait 继承/关联类型推导；借用检查跟踪存储借用的作用域活跃性（存入局部变量报 E5003，活跃期内冲突报 E5001），不做控制流敏感或结构深层逃逸分析；类型别名循环在使用点以 E3004 检测（不做声明期立即检测）。
- `match` 穷尽性按 enum/Option/Result/Bool/default 判定；`int`/`String` 等非枚举匹配必须带 `default`（与参考实现一致）。
- 单文件仍是模块；v0.4 已支持相对路径文件引入与可配置标准库目录导入（M13–M17，双端一致）。动态模块加载（v0.3 M12A/M12B）已双端实现，桥接 C 使用自举端内部 ABI。`fmt`/`doc` 不加载依赖；`--syntax-only` 只解析根文件。跨模块私有字段/方法访问的 E3002 由语义检查器在降级后的程序上按模块键判定。
- MIR 后端为 Map、两层及以上聚合可达的 Map 叶子与 `[聚合体]` 数组元素中的 Map 插入引用计数释放（0.5.93–0.5.94）：String 作用域释放、结构体与用户枚举对象本体在未逃逸时按 `owned_obj` 于作用域退出/重赋值/`break`/`continue` 释放（0.5.95 起），`Option`/`Result` 对象本体自 0.5.96 起在未逃逸时释放（分支内重赋值保持泄漏安全），局部数组 16 字节外壳自 0.5.97 起、按值数组参数 0.5.98、迭代临时 0.5.99、调用实参临时 0.5.100、嵌套数组元素 0.5.101 依次回收，结构体/枚举对象本体的直接数组字段/载荷外壳自 0.5.102 起在对象释放前回收，0.5.103 起一层嵌套结构体字段/枚举载荷的直接数组外壳随根对象释放，0.5.104 起未被读取/赋值/投影/匹配的一层嵌套对象块本身也随未逃逸根对象释放，0.5.105 起任意深度的新构造嵌套对象树按后序递归释放（先子层，再本层直接数组外壳与 `tess_free`；`Call`/方法结果、自引用环与 `std::json` 节点仍不回收），0.5.106 起整值重赋值时释放未逃逸旧绑定的嵌套对象树并重新登记新构造值的嵌套槽（旧树逃逸或控制流体外重赋值保持泄漏安全）；M24 第三切片在按值复制与写入点调用 `tess_array_clone`/`tess_array_ensure_unique` 实现 COW 值语义，`[Map]` 缓冲在最后一个引用归零时释放元素。长循环仍可能保留字符串、复合对象外壳、自引用类型环与 `std::json` 节点中的 Map。
- 数组 `push` 与参考实现一致：调用共享运行时的 `tess_array_buf_reserve`，容量不足时按 `max(需要长度, cap×2)` 分配新缓冲并搬移存活元素（空数组初始容量 4），后续 `push` 复用该缓冲；生成程序与自举编译器自身均为摊还 O(1)、缓冲占用 O(n)，避免每次 `push` 精确扩容并整份拷贝导致的内存膨胀。
- 整数运算按 MIR `checked` 标志发射溢出、除零与收窄/越界检查（`R1001`/`R1002`/`R1003`，经 `tess_panic_overflow`/`tess_panic_bounds`/`tess_panic_div_zero`）；不再存在 LLVM 原生算术路径。
- 浮点/字符字面量已支持代码生成（浮点算术与比较、`Char` 比较、`as` 数值转换、`format`/`to_string` 浮点与字符格式化）；`unsafe` 块与**非捕获 lambda** 已支持代码生成（函数类型值可作为参数、返回值与局部变量并间接调用），引用外层变量的 lambda 仍以 `E4008` 拒绝；`std::map` 模块限定调用与 `Map::new()`/方法语法已实现（键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`）；键/值字符串已随插入、替换与删除 retain/release；Map 对象按引用计数回收（直接局部在复制时 retain、作用域退出/重新赋值/返回/`break`/`continue`/丢弃临时值时 release；直接存入结构体字段、`[Map]` 元素、用户枚举/`Option`/`Result` 载荷的 Map 由承载绑定按快照/tag/缓冲引用计数释放；两层及以上聚合可达的 Map 自 0.5.93 起按叶子快照/tag 回收；结构体与用户枚举对象本体自 0.5.95 起在未逃逸时释放，`Option`/`Result` 对象本体自 0.5.96 起在未逃逸时释放（分支内重赋值保持泄漏安全），局部数组 16 字节外壳自 0.5.97 起释放，嵌套/迭代临时外壳与自引用类型环仍不释放；`slice()` 等数组返回方法产生的 `[Map]` 自 0.5.93 起转移所有权）。`std::json` 已实现 `parse`/`stringify`（不透明 `Json`，紧凑输出、数字保留源词法、对象成员保持源顺序与重复键、最小转义，错误消息 `json: <reason> at byte <n>`，节点不回收）。
- 自研 DWARF 4 覆盖编译单元、函数 `DISubprogram`、参数与源码级局部变量（`DW_OP_fbreg` 帧位置）及嵌套作用域 `.debug_loc` 位置列表；ELF 与 PE 共用，不生成 PDB。
- `tess dap` 依赖外部 `lldb-dap`（`TESS_LLDB_DAP` → `C:\Program Files\LLVM\bin`（Windows）→ `PATH`；不再读取 `TESS_LLVM_PREFIX`/`LLVM_SYS_231_PREFIX`）；Windows 下通过运行时管道原语（`tess_proc_*`/`tess_stdio_poll`）代理，管道不是可等待对象，因此使用 100ms 轮询转发。
- `fmt` 与参考实现 golden 一致但只保证 token 级语义等价；`doc` 的可见性依据声明起始行的 `pub ` 前缀判定（AST 不保留 `pub`），与参考实现输出在常规写法下一致。
- 自举侧的 `std::process` 新增 `spawn/poll/read/write/wait/close_stdin/stdin_read/stdout_write`、`std::string` 新增 `byte_slice/byte_find`、`std::fs` 新增 `is_dir`；这些同时注册到参考实现 `compiler/src/check.rs` 与 `codegen.rs` 以支持自举源码构建。
