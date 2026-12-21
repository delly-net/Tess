# clib — Tess 加法标准动态库与多语言调用示例

用 **Tess 语言**编写一个导出标准 C ABI 的加法动态库，由仓库自举编译器
`compiler-tess` 的 `build --lib` 构建，并在 **Rust / Python / C#** 中运行时加载调用。

## 目录结构

```text
demo/clib/
├── tess.toml              # cdylib 清单（包名、根源码、导出符号）
├── src/add.tess           # Tess 加法实现
├── build.ps1              # Windows 构建脚本（调用 compiler-tess）
├── build.sh               # Linux/macOS 构建脚本
├── python/add_demo.py     # Python ctypes 调用实例
├── rust/                  # Rust std-only 动态加载调用实例
├── csharp/                # C# DllImport + NativeLibrary 调用实例
└── build/                 # 构建与生成的 ABI 产物（不提交）
```

## 导出接口

Tess 源码（`src/add.tess`）：

```tess
pub fn add(a: Int, b: Int) -> Int {
    return a + b;
}
```

由 `tess.toml` 映射为导出符号 `tess_clib_add`。生成的 C ABI 为：

```c
TessStatus tess_clib_add(int64_t a, int64_t b, int64_t *out_ret);
```

- `Int` 映射为 `int64_t`；函数返回 `TessStatus`（0 成功、1 panic、2 invalid、
  3 Tess error、4 internal），结果经 `out_ret` 写出。
- Tess 对整数加法做溢出检查：`INT64_MAX + 1` 触发 panic，跨 FFI 边界表现为
  状态码 1（不是补码回绕）。

## 前置

先构建自举编译器（仓库根目录）：

```powershell
compiler-tess/build.ps1
```

或 Unix：

```sh
compiler-tess/build.sh
```

默认产物为 `compiler-tess/build/tessc.exe`（Unix 为 `compiler-tess/build/tessc`）。
`tessc build --lib` 内部会定位 clang 并链接运行时，无需额外 C 编译步骤或 CMake。

## 构建动态库

Windows（PowerShell）：

```powershell
cd demo/clib
.\build.ps1
```

编译器查找顺序：`-Tess` 参数 / `TESS_EXE` / `TESS` → 仓库根
`compiler-tess/build/tessc.exe`。缺失时报错并以退出码 2 结束。

Linux / macOS：

```sh
cd demo/clib
./build.sh
# 或显式指定编译器
TESS_EXE=/path/to/tessc ./build.sh
```

产物与生成的 ABI 文件（均在 `build/` 下，不提交）：

```text
build/
├── tess_abi.h
└── tess_clib/
    ├── tess_clib.dll | tess_clib.so | tess_clib.dylib
    ├── tess_clib.h
    └── tess_clib.tessabi.json
```

注意 Unix 产物为 `tess_clib.so` / `tess_clib.dylib`，没有 `lib` 前缀。

构建脚本会先清理 `build/` 并预创建 `build/tess_clib/`：compiler-tess 0.4.2
内部通过 `cmd /c mkdir` 创建输出目录，父目录不存在时会失败（表现为
`tessc: cannot write .../build/tess_abi.h: No such file or directory`），而
`-o` 目录已存在时还会留下名为 `tess_clib `（尾随空格）的残留目录。预创建目录
后 Tess 直接复用已有目录；旧残留目录也会由脚本自动清理。

## 调用示例

三个示例都在 `demo/clib` 目录下运行；均支持显式传入库路径，也支持
`TESS_CLIB_LIB` 环境变量覆盖，未指定时使用 `build/tess_clib/` 下的默认产物。

Python（3.8+）：

```sh
cd demo/clib
python python/add_demo.py
python python/add_demo.py build/tess_clib/tess_clib.dll
```

Rust（无第三方依赖）：

```sh
cd demo/clib
cargo run --manifest-path rust/Cargo.toml
cargo run --manifest-path rust/Cargo.toml -- --lib build/tess_clib/tess_clib.dll
```

C#（.NET 8+）：

```sh
cd demo/clib
dotnet run --project csharp
dotnet run --project csharp -- build/tess_clib/tess_clib.dll
```

预期输出：

```text
tess_clib_add(2, 3) = 5  OK
tess_clib_add(-4, 4) = 0  OK
tess_clib_add(0, 0) = 0  OK
tess_clib_add(9223372036854775807, 1) -> status 1 (panic: overflow)  OK
```

任一断言失败时退出码为 1；库缺失或加载失败同样以非零退出。

## 加载方式与平台差异

| 语言 | 加载方式 | 说明 |
| --- | --- | --- |
| Python | `ctypes.WinDLL` / `ctypes.CDLL` | 显式 `argtypes = [c_int64, c_int64, POINTER(c_int64)]`、`restype = c_int32` |
| Rust | `LoadLibraryW`+`GetProcAddress` / `dlopen`+`dlsym` | 仅用 `std`，无需导入库或 `libloading`；Linux 链接 `-ldl`，macOS 走 libSystem |
| C# | `NativeLibrary.SetDllImportResolver` + `DllImport` | `CallingConvention.Cdecl`；按显式路径解析，不依赖系统搜索顺序 |

三个示例都必须先检查返回的 `TessStatus`，成功后再读取结果。

## 已知限制

- 本示例仅在 Windows（compiler-tess 0.4.2.0 + LLVM clang 23.1 + Rust + .NET 8 +
  Python 3.11）实际构建与运行过；Linux/macOS 脚本按平台分支编写，未在本仓库验证。
- 只提供运行时加载示例，不演示构建期链接；Windows 导入库（`.lib`）由 Tess
  构建过程生成，但示例不使用。
- 导出的 `Int` 为固定 64 位有符号整数；溢出触发 panic（状态码 1），不支持浮点
  或任意精度。
- `build/`、`rust/target/`、`csharp/bin/`、`csharp/obj/` 均为构建产物，已被
  `.gitignore` 排除。
