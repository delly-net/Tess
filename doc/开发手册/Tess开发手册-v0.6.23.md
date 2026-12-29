# Tess 开发手册（v0.6.23）

| 项目 | 内容 |
| --- | --- |
| 文档名称 | Tess 开发手册 |
| 适用版本 | v0.6.23（Windows 资源版本 0.6.23.0） |
| 编写日期 | 2026-12-29 |
| 读者对象 | 使用 Tess 语言开发程序的人类开发者与 AI Agent |
| 文档定位 | Tess 语言使用指南：语言语法、类型系统、标准库、编写→检查→编译→运行→测试→调试的完整开发流程，编译命令以 `tessc` 为主 |

> 使用说明：本手册只讲**怎么用 Tess 编写、编译和运行程序**。语言语义的最终依据是《Tess 基础语法规范》（`design/grammar/Tess基础语法规范.md`）；所有编译、运行、测试、格式化与文档命令统一使用 `tessc`。本手册不介绍编译器项目自身源码。

---

## 目录

1. [快速开始](#1-快速开始)
2. [Tess 语言定位与设计原则](#2-tess-语言定位与设计原则)
3. [词法与基础语法](#3-词法与基础语法)
4. [类型系统](#4-类型系统)
5. [声明：常量、结构体、枚举、trait、函数](#5-声明常量结构体枚举trait函数)
6. [语句、控制流与表达式](#6-语句控制流与表达式)
7. [标准库与内建能力](#7-标准库与内建能力)
8. [内存与执行模型](#8-内存与执行模型)
9. [使用 tessc 编译与工具链](#9-使用-tessc-编译与工具链)
10. [多文件项目与模块](#10-多文件项目与模块)
11. [测试与调试](#11-测试与调试)
12. [高级能力：C ABI 动态库、插件与 unsafe](#12-高级能力c-abi-动态库插件与-unsafe)
13. [诊断与排障](#13-诊断与排障)
14. [完整示例程序集](#14-完整示例程序集)
15. [附录：AI 与人类速查](#15-附录ai-与人类速查)

---

## 1. 快速开始

### 1.1 获取 tessc

Tess 工具链随发行包安装（Windows MSI 安装包或 Linux `.deb` 包）。安装后确认 `tessc` 可执行：

```bash
tessc --version
# tessc 0.6.23 (M0-M17 toolchain)
```

运行时会用到 `tess-link` 链接器与 Tess runtime 归档（`libtessrt.a` / `tessrt.lib`），发行包安装脚本已配置好对应环境变量；如果自行放置这些文件，可用下表环境变量显式指定：

| 环境变量 | 作用 |
| --- | --- |
| `TESS_LINK` | 指定 `tess-link` 可执行文件路径 |
| `TESS_RUNTIME_ARCHIVE` | 指定 runtime 归档（`libtessrt.a` 或 `tessrt.lib`）路径 |
| `TESS_RUNTIME_DIR` | 指定 runtime 目录 |
| `TESS_STDLIB` | 指定标准库根目录 |
| `TESS_LLDB_DAP` | 指定 `tessc dap` 使用的 `lldb-dap` 路径 |

### 1.2 第一个程序

新建 `hello.tess`：

```tess
fn main() -> Unit {
    print("Hello, Tess!");
    return;
}
```

检查、运行、编译一步到位：

```bash
tessc check hello.tess      # 词法 + 语法 + 语义检查
tessc run hello.tess        # 编译并立即运行，输出：Hello, Tess!
tessc build hello.tess      # 编译为原生可执行文件 hello（Windows 为 hello.exe）
```

### 1.3 开发闭环

无论是人类还是 AI，推荐的 Tess 开发循环都是：

```text
编写 .tess 源码
  → tessc check --diagnostics=json <file>   （结构化诊断，定位错误）
  → tessc fmt <file>                        （规范格式化）
  → tessc test <file>                       （运行 test 块）
  → tessc run <file> [-- args...]           （端到端运行验证）
  → tessc build -o <out> <file>             （产出可执行文件）
```

- 退出码统一约定：`0` 成功，`1` 编译错误或测试失败，`2` 参数 / IO / 工具链错误；`run` 透传被运行程序自身的退出码。
- AI 可全程读取 JSON Lines 诊断（`--diagnostics=json`、`--json-errors`、`tessc test --format=json`）完成自我修正。

---

## 2. Tess 语言定位与设计原则

### 2.1 Tess 是什么

Tess 是一门静态类型、提前编译（AOT）的系统级编程语言，主要面向 AI 编写、阅读与修复代码，主要用于构建 CLI 程序。它的设计目标是：**在不依赖项目私有约定的前提下，以最少的歧义让人类与 AI 正确编写和阅读代码。**

- **零歧义语法**：`{}` 显式块、强制 `;`、条件必须加括号；没有自动分号插入（ASI）、缩进语义、宏、重载、隐式转换、继承、truthiness、`null`、异常、隐式返回。
- **全量静态类型**：函数签名与字段显式声明，函数体局部变量与表达式全量推导；泛型在编译期单态化。
- **AOT 原生执行**：编译为原生可执行文件（Linux x86-64 ELF64、Windows x86-64 PE32+），没有解释器与 JIT。
- **可预期内存管理**：值语义 + ARC 引用计数 + 写时复制（COW）；无 GC。
- **结构化诊断**：稳定错误码、1-based 行列区间、确定性排序，支持人类可读与 JSON Lines 两种输出。

### 2.2 十条硬规则

| 编号 | 规则 |
| --- | --- |
| R1 | 所有代码块用 `{}` 界定，缩进不参与语义 |
| R2 | 所有声明、控制结构以关键字开头 |
| R3 | 语句强制以 `;` 结束，禁止自动分号插入 |
| R4 | 所有条件强制加括号：`if (c)`、`while (c)`、`match (v)`、`for (x in xs)` |
| R5 | 只有一种规范写法：格式化器输出即唯一规范格式 |
| R6 | 禁止隐式转换、重载、宏、隐式返回、truthiness、空值、异常 |
| R7 | 函数签名全量显式类型；函数体内局部变量全量推导 |
| R8 | 编译器输出结构化诊断（错误码 + span + 修复建议，可 JSON） |
| R9 | 语法规则与关键字数量受控，语言本体可放进一个上下文窗口 |
| R10 | 单文件即模块；跨文件只通过显式 `import` 与 `pub` |

### 2.3 与主流语言差异（避免惯性写法）

| 惯性写法 | Tess 写法 |
| --- | --- |
| `if x > 0 {` | `if (x > 0) {` |
| 省略分号 | 每条语句以 `;` 结束（块状语句以 `}` 结束） |
| `x = a ? b : c` | 用 `var` + `if` 或 `match` |
| `try/catch` | `Result` + `?` |
| `null` | `T?`（`Option<T>`）+ `match` |
| `print("a" + x)` 隐式转字符串 | `format("a{}", x)` |
| 省略返回类型 | 显式 `-> Unit` / `-> Int` |
| 函数重载 | 唯一函数名 |
| 可变全局变量 | 顶层 `const`；状态通过参数传递 |
| 尾表达式隐式返回 | 必须显式写 `return` |
| `a < b < c` 链式比较 | `(a < b) && (b < c)` |
| `i++` / 三元运算符 | 不支持，写 `i += 1;` / `if` |

---

## 3. 词法与基础语法

### 3.1 源文件与注释

- 编码 UTF-8（无 BOM），扩展名 `.tess`，换行为 `\n` 或 `\r\n`。
- 一个 `.tess` 文件就是一个模块，没有模块声明语句。

```tess
// 行注释

/*
   块注释，可嵌套
   /* 嵌套示例 */
*/

/// 文档注释：紧贴其后的顶层声明，供 `tessc doc` 生成 API 文档
```

### 3.2 标识符与关键字

- 标识符仅允许 ASCII 字母、数字、下划线，不能以数字开头；大小写敏感；**禁止 Unicode 标识符**。
- 命名约定：类型/trait/枚举变体用 `PascalCase`；函数/变量/字段/模块用 `snake_case`；常量用 `UPPER_SNAKE_CASE`。
- 关键字共 33 个，不可用作标识符：

```text
import pub const type struct enum trait impl fn let var return
if else while for in match case default break continue true false
none some ok err self where test unsafe as
```

- `extern` 是**上下文标识符**而非关键字：它只用于顶层的外部函数声明 `extern fn ...;` 与 `extern "库名" fn ...;`（见 12.5 节），关键字表仍为 33 个。

- 内置类型名（`Unit`、`Bool`、`Int`、`Int64`、`UInt8`、`Float64`、`Char`、`String`、`Option`、`Result`、`Self` 等）是保留类型名，不能用于声明用户类型。

### 3.3 字面量

```tess
// 整数（默认 Int = Int64）
42
0xFF
0b1010
0o755
1_000_000
42u8
0xFFu64

// 浮点（默认 Float64；必须有小数点或指数）
3.14
1.0e9
2.5f32

// 布尔与字符
true
false
'a'
'\n'

// 字符串（UTF-8）
"hello"
"line\nbreak"
"路径 / path"
r"C:\temp\no_escape"   // 原始字符串：反斜杠不转义，不能包含 "

// 数组与 Unit
[1, 2, 3]
[]
[0; 5]        // 长度为 5、元素均为 0 的数组
()
```

- 字符串支持转义：`\n`、`\r`、`\t`、`\\`、`\"`、`\'`、`\0`、`\u{1F600}`。
- **没有字符串插值**；拼接用 `+`，格式化用 `format("模板 {}", 值)`。
- Map 没有字面量语法，用 `Map::new()` / `map::new()` 构造。

### 3.4 运算符与优先级

| 类别 | 运算符 |
| --- | --- |
| 算术 | `+` `-` `*` `/` `%` |
| 比较 | `==` `!=` `<` `<=` `>` `>=`（不可链式） |
| 逻辑 | `&&` `\|\|` `!`（短路） |
| 位运算 | `&` `\|` `^` `~` `<<` `>>`（仅整数） |
| 赋值 | `=` `+=` `-=` `*=` `/=` `%=` |
| 其他 | `->` `=>` `::` `.` `?` `..` `as` `as!` |

优先级从低到高：`||` → `&&` → `== !=` → 比较 → `|` → `^` → `&` → 移位 → `+ -` → `* / %` → `as` → 前缀 `- + ! ~ & &var` → 后缀 `()` `[]` `.` `?`。

- `&&`、`||` 短路求值；按位运算只作用于整数。
- 无运算符重载、无自增自减、无三元运算符、无逗号表达式。
- `as` 是唯一显式数值转换（数值类型之间、整数与 `Char` 之间）；窄化越界会 panic。`as!` 仅在 `unsafe` 块内可用。

### 3.5 语句终止与块

- 块一律用 `{}`，缩进无语义。
- 除块状语句（`if` / `while` / `for` / `match` / `test` / `impl` / `struct` / `enum` / `trait` 等以 `}` 结尾的结构）外，每条语句必须以 `;` 结束。
- 一行只写一条语句；格式化器负责统一空格与换行。

---

## 4. 类型系统

### 4.1 内置类型

| 类型 | 说明 |
| --- | --- |
| `Unit` | 空类型，唯一值 `()` |
| `Bool` | `true` / `false` |
| `Int` | 默认整数，等价 `Int64` |
| `Int8` `Int16` `Int32` `Int64` | 有符号整数 |
| `UInt8` `UInt16` `UInt32` `UInt64` | 无符号整数 |
| `Float32` `Float64` | IEEE-754 浮点 |
| `Char` | Unicode 标量值 |
| `String` | UTF-8 不可变字符串（值语义，底层 ARC） |
| `[T]` | 动态数组（值语义，底层引用计数缓冲 + COW） |
| `[T; N]` | 定长数组（内联值） |
| `T?` | `Option<T>` 语法糖（`some(v)` / `none`） |
| `Result<T, E>` | 成功或错误（`ok(v)` / `err(e)`） |
| `fn(A, B) -> C` | 函数值 / lambda |
| `&T` / `&var T` | 只读 / 可变借用（仅限函数参数） |
| `Map<K, V>` | 内置键值映射（键限 `Int`/`String`，值限标量与 `String`） |

### 4.2 类型语法

```text
type      = 类型路径 [ "<" 类型 { "," 类型 } ">" ]
          | "[" 类型 [ ";" 整数 ] "]"
          | "&" [ "var" ] 类型
          | "fn" "(" [ 类型 { "," 类型 } ] ")" "->" 类型
          | "(" ")" ;
类型路径  = IDENT { "::" IDENT } | "Self" ;
```

- 引用 `&T` / `&var T` 只能作为函数参数类型，不能作为字段、局部变量或返回值类型。
- `T?` 是 `Option<T>` 的语法糖；`Option`、`Result` 由预置库提供。

### 4.3 类型推导与显式声明

- 函数签名、结构体字段、常量**必须显式写类型**；函数体内局部变量与表达式**全量推导**。
- 字面量默认：整数 → `Int`，浮点 → `Float64`，字符串 → `String`，字符 → `Char`。
- 空数组 `[]`、`none`、`Map::new()` 等无信息表达式必须由上下文（标注、参数、返回值）给出唯一类型，否则报 `E4003`。
- 推导不唯一时报错，绝不猜测；此时请添加类型标注：
  
```tess
let xs: [Int] = [];
let m: Map<String, Int> = Map::new();
let v: Int? = none;
```

### 4.4 可变性

| 位置 | 默认 | 可变写法 |
| --- | --- | --- |
| 局部绑定 | 不可变（`let`） | `var` |
| 结构体字段 | 不可变 | `var` 字段，且绑定必须为 `var` |
| 函数参数 | 不可变 | 通过 `&var T` 借用修改 |
| 全局常量 | 不可变 | 无（`const`） |

- 赋值只能作用于 `var` 绑定或 `var` 字段 / 数组元素。
- 同一作用域禁止重复声明；内层作用域允许遮蔽（shadowing）。

### 4.5 显式转换

- 数值类型之间用 `as` 转换：`let b = 300 as UInt8;`（窄化越界运行期 panic）。
- 整数与 `Char` 之间用 `as` 转换。
- 字符串与整数：`"42".parse_int()` 返回 `Int?`；整数转字符串用 `.to_string()` 或 `format("{}", n)`。
- 没有隐式数值提升：`1 + 2.0` 是编译错误，需显式写 `1 as Float64 + 2.0`。

---

## 5. 声明：常量、结构体、枚举、trait、函数

顶层只允许声明，不允许 `let`/`var` 或任意语句。可见性用 `pub` 控制（跨模块导入要求被引符号为 `pub`）。

### 5.1 常量与类型别名

```tess
pub const MAX_RETRY: Int = 3;
type Paths = [String];
```

常量必须有显式类型与可在编译期求值的初始化表达式。

### 5.2 结构体

```tess
pub struct Point {
    pub x: Int,
    pub y: Int,
}

pub struct Config {
    pub var verbose: Bool = false,   // 可变字段必须显式 var，可带默认值
    pub name: String,
}
```

- 字段默认私有、不可变；对外可见写 `pub`，可写用 `var`。
- 字段之间用逗号分隔，允许尾逗号。
- 构造用结构体字面量：`let p = Point { x: 1, y: 2 };`（带默认值的字段可省略）。
- 字段访问 `p.x`；修改 `p.x = 3;`（要求 `p` 是 `var` 绑定且字段是 `var`）。

### 5.3 枚举与模式匹配

```tess
pub enum Token {
    Ident(String),
    Number(Int),
    Plus,
    Minus,
}
```

- 枚举是带标签的联合；变体可有 0..n 个载荷。
- 构造：`Token::Ident("a")`、`Token::Plus`。
- `match` 对枚举、`Option`、`Result` 必须穷尽，或提供 `default` 臂，否则报 `E6001`。

### 5.4 trait 与 impl

```tess
pub trait Show {
    fn show(self: &Self) -> String;

    // 默认方法：impl 未提供同名方法时按实现类型实例化
    fn shout(self: &Self) -> String {
        return self.show() + "!";
    }
}

impl Show for Point {
    fn show(self: &Self) -> String {
        return format("({}, {})", self.x, self.y);
    }
}

impl Point {
    pub fn move_by(self: &var Self, dx: Int, dy: Int) -> Unit {
        self.x += dx;
        self.y += dy;
        return;
    }
}
```

- `impl Type { ... }` 添加固有方法；`impl Trait for Type { ... }` 实现 trait。
- 接收者显式写为 `self: Self`（按值）、`self: &Self`（只读借用）或 `self: &var Self`（可变借用）；方法调用点自动借用。
- 支持方法级泛型（`fn echo<T>(self: &Self, item: T) -> T`）、`impl<T> Type<T>` 级泛型和泛型 trait impl（`impl<T, A> Trait<A> for Type<T>`）。
- 无继承、无动态分派；trait 在编译期静态约束与单态化。

### 5.5 函数

```tess
fn add(a: Int, b: Int) -> Int {
    return a + b;
}

pub fn max<T: Ord>(a: T, b: T) -> T {
    if (a > b) {
        return a;
    } else {
        return b;
    }
}

pub fn sum_all<T: Add + Zero>(items: [T]) -> T where T: Zero {
    var total = T::zero();
    for (item in items) {
        total = total + item;
    }
    return total;
}
```

- **参数类型与返回类型必须显式写出**；无返回值写 `-> Unit`，并显式 `return;`。
- 无函数重载、无默认参数、无可变参数、无隐式返回。
- 泛型约束两种写法等价：内联 `fn f<T: Show>(...)` 或 `where T: Show`，两者都写会报错。
- 泛型在编译期单态化，运行期无类型擦除。
- 程序入口 `main` 两种签名：
  - `fn main() -> Unit`：正常返回退出码 `0`；
  - `fn main() -> Result<Unit, Error>`：返回 `ok(())` 退出码 `0`，返回 `err(e)` 时打印结构化错误并退出码 `1`。

### 5.6 错误处理

- 无异常、无 `throw`、无 `try/catch`。
- 可恢复错误用 `Result<T, E>`；可空值用 `Option<T>`（`T?`）。
- 构造：`ok(v)`、`err(Error::new("消息"))`、`some(v)`、`none`。
- 预置 `Error` 结构体：`Error { code: Int, message: String }`，构造 `Error::new(message: String) -> Error`。

```tess
fn read_config(path: String) -> Result<String, Error> {
    let text = fs::read_text(path)?;   // 失败时提前 return err(e)
    return ok(text);
}
```

- `?` 仅用于 `Result<T, E>`（所在函数返回 `Result<_, E>`）与 `Option<T>`（所在函数返回 `Option<_>`）。
- `?` 之后不允许直接链式调用，需要时先绑定变量或加括号。

---

## 6. 语句、控制流与表达式

### 6.1 绑定与赋值

```tess
let x = 10;              // 不可变，类型推导为 Int
var count = 0;           // 可变
count += 1;
let label: String = "ok"; // 允许显式标注

let mut_arr = [1, 2, 3];
mut_arr[0] = 9;          // 元素赋值
```

- `let` 不可变；`var` 可变。
- 复合赋值：`+=` `-=` `*=` `/=` `%=`（对数组元素同样可用）。
- 没有自增/自减运算符。

### 6.2 if

```tess
if (retries > MAX_RETRY) {
    print("give up");
} else if (retries == 0) {
    print("first try");
} else {
    retries += 1;
}
```

- 条件必须是 `Bool`，无 truthiness（`if (1)` 是编译错误）。
- `if` 是语句，不是表达式；需要值时先声明 `var` 再在分支内赋值，或用 `match`。

### 6.3 while

```tess
var i = 0;
while (i < 10) {
    i += 1;
    if (i == 5) {
        continue;
    }
    if (i == 8) {
        break;
    }
}
```

### 6.4 for

```tess
for (name in names) {
    print(name);
}

for (i in 0..10) {            // 左闭右开区间 [0, 10)
    print(format("{}", i));
}
```

- 可迭代对象：数组 `[T]`、整数区间 `Int..Int`、以及实现 `Iterable<T>` 的类型。
- 循环变量不可变；需要修改请在循环体内新建 `var`。

### 6.5 match

```tess
match (token) {
    case Ident(name) => {
        print(name);
    }
    case Number(n) => {
        print(format("{}", n));
    }
    case Plus => {
        print("+");
    }
    case Minus => {
        print("-");
    }
}
```

- `case` 后裸标识符是**绑定模式**（绑定新变量），不是常量比较；比较字面量请直接写 `case 0 => { ... }`。
- 支持嵌套模式。

```tess
match (opt) {
    case some(v) => {
        print(format("value={}", v));
    }
    case none => {
        print("empty");
    }
}
```

- 分支之间不需要逗号或分号；块自身即终止。
- 通配模式 `_` 与 `default => { ... }` 可兜底。

### 6.6 lambda 与函数值

```tess
let double = fn (x: Int) -> Int {
    return x * 2;
};
let y = double(21);
```

- lambda 语法：`fn (参数: 类型, ...) -> 返回类型 { ... }`。
- 参数与返回类型必须显式书写。
- lambda **只按值捕获**外部变量，不允许引用捕获。

### 6.7 函数指针类型

```tess
fn apply(f: fn(Int) -> Int, x: Int) -> Int {
    return f(x);
}
```

---

## 7. 标准库与内建能力

### 7.1 预置（prelude，自动可用）

| 名称 | 签名 / 用法 | 说明 |
| --- | --- | --- |
| `print` | `print(text: String) -> Unit` | 输出到标准输出 |
| `eprint` | `eprint(text: String) -> Unit` | 输出到标准错误 |
| `eprintln` | `eprintln(text: String) -> Unit` | 输出到标准错误并换行 |
| `format` | `format(template: String, args...) -> String` | 模板占位 `{}`，字面花括号写 `{{` / `}}` |
| `assert` | `assert(cond: Bool, message: String) -> Unit` | 条件为假时 panic（R1003） |
| `panic` | `panic(message: String) -> Unit` | 主动终止（R1003） |
| `dbg` | `dbg(value) -> 同类型` | 打印「文件:行 表达式 = 值」并返回原值 |
| `some` / `none` | `some(v)` / `none` | 构造 `Option<T>` |
| `ok` / `err` | `ok(v)` / `err(e)` | 构造 `Result<T, E>` |

### 7.2 内建类型方法（无需 import）

**String**

| 方法 | 返回类型 | 说明 |
| --- | --- | --- |
| `len()` / `is_empty()` | `Int` / `Bool` | 字节长度 / 是否为空 |
| `contains(s)` / `starts_with(s)` / `ends_with(s)` | `Bool` | 内容判断 |
| `split(sep)` | `[String]` | 按分隔符拆分 |
| `chars()` | `[String]` | 逐字符拆分 |
| `trim()` | `String` | 去除首尾空白 |
| `to_upper()` / `to_lower()` | `String` | 大小写转换 |
| `to_string()` | `String` | 返回自身（统一 `.to_string()` 写法） |
| `parse_int()` | `Int?` | 解析整数，失败返回 `none` |

**数组 `[T]`**

| 方法 | 返回类型 | 说明 |
| --- | --- | --- |
| `len()` / `is_empty()` | `Int` / `Bool` | 长度 / 是否为空 |
| `push(v)` | `Unit` | 末尾追加 |
| `pop()` | `T?` | 弹出末尾元素 |
| `get(i)` | `T?` | 安全下标访问，越界或负下标返回 `none` |
| `set(i, v)` | `Unit` | 设置元素（越界 panic） |
| `contains(v)` | `Bool` | 是否包含 |
| `slice(start, end)` | `[T]` | 左闭右开切片 |
| `sort()` | `Unit` | 原地排序 |

**Option `T?`**：`is_some()`、`is_none()`、`unwrap()`、`unwrap_or(default)`、`ok_or(error)`。

**Result `T, E`**：`is_ok()`、`is_err()`、`unwrap()`、`unwrap_err()`。

**数值与基础类型**：`to_string()`、`abs()`、`sqrt()`（浮点）。

**Map `<K, V>`**

```tess
import std::map;

let scores: Map<String, Int> = Map::new();
scores.insert("alice", 90);
let value = scores.get("alice");   // Int?
if (scores.len() > 0) {
    print(format("count={}", scores.len()));
}
```

方法：`insert(k, v)`、`get(k) -> V?`、`remove(k)`、`len()`、`keys() -> [K]`；`Map::new()` 或 `map::new()` 构造。

限制（当前版本）：键类型限 `Int` / `String`；值类型限 `Int` / `UInt8` / `Bool` / `Float64` / `Char` / `String`；其他组合在编译期报 `E4008`。

### 7.3 需显式 `import` 的模块

| 模块 | 主要接口 |
| --- | --- |
| `std::cli` | `args() -> [String]`、`env(name: String) -> String?`、`exit(code: Int) -> Unit` |
| `std::fs` | `read_text(path) -> Result<String, Error>`、`write_text(path, text)`、`write_bytes(path, [UInt8])`、`copy(from, to)`、`exists(path) -> Bool`、`is_dir(path) -> Bool`、`mkdir(path) -> Result<Unit, Error>`（v0.6.8 起为运行时代管内建，不派生外部进程；仅创建单级目录，目录已存在或父目录缺失返回 `err`）、`remove(path)`、`list_dir(path) -> Result<[String], Error>` |
| `std::io` | `read_line() -> Result<String, Error>`、`stdin()` / `stdout()` / `stderr() -> Result<Int, Error>`、`write(handle, text)`、`flush(handle)` |
| `std::process` | `run(program, args) -> Result<Output, Error>`（`Output { code: Int, stdout: String, stderr: String }`）、`spawn`、`poll`、`read`、`write`、`wait`、`close_stdin`、`stdin_read`、`stdout_write` |
| `std::path` | `join(a, b)`、`basename(path)`、`dirname(path)`、`extension(path) -> String?` |
| `std::string` | 模块限定字节函数：`byte_slice(text, start, end)`、`byte_find(text, needle)`、`byte_at(text, index)` |
| `std::vec` | 数组方法（`len`/`push`/`set`/`pop`/`get`/`contains`/`slice`/`sort`）的模块限定形式：`vec::push(xs, v)` 等 |
| `std::map` | `Map<K, V>`：`new()`、`insert()`、`get()`、`remove()`、`len()`、`keys()` |
| `std::json` | `parse(text) -> Result<Json, Error>`、`stringify(value) -> String`（`Json` 为不透明节点） |
| `std::dynlib` | 动态库加载与符号查询：`open(path)`、`close(module)`、`abi_version(module)`、`info(module)`、`has_symbol(module, name)`、`last_error(module)` |

导入与调用：

```tess
import std::cli;
import std::fs;
import std::path;

fn main() -> Result<Unit, Error> {
    let args = cli::args();
    if (args.len() < 2) {
        eprintln("usage: show <file>");
        return err(Error::new("missing argument"));
    }
    let full = path::join("data", args[1]);
    let text = fs::read_text(full)?;
    print(text);
    return ok(());
}
```

> 注意：`std::json::parse` 解析出的 `Json` 节点和部分逃逸/别名场景下的堆对象按「泄漏安全」边界保留，长时间循环中反复构造这类对象可能保留内存（见第 8 章）。

---

## 8. 内存与执行模型

### 8.1 值语义与 ARC / COW

- 语言层面所有类型都是**值语义**：赋值、传参、返回都产生逻辑副本，不产生可观察别名。
- `struct`、`enum`、定长数组内联存储。
- `String` 与 `[T]` 使用引用计数 + 写时复制（COW）：只读共享不复制，写入且引用计数大于 1 时先复制。
- 无 tracing GC，无 GC 停顿。

```tess
var a = [1, 2, 3];
let b = a;          // 逻辑副本
a.push(4);          // 写入时触发复制，b 仍是 [1, 2, 3]
```

### 8.2 借用（仅限函数参数）

```tess
pub fn length(text: &String) -> Int {
    return text.len();
}

pub fn append_all(target: &var [String], items: [String]) -> Unit {
    for (item in items) {
        target.push(item);
    }
    return;
}

fn main() -> Unit {
    var names = ["a"];
    append_all(&var names, ["b", "c"]);
    let label = "tess";
    print(format("{} {}", length(&label), names.len()));
    return;
}
```

规则：

1. `&T` 只读借用，`&var T` 可变借用。
2. 借用只能出现在函数参数中：不能绑定到局部变量、不能存入结构体/数组、不能作为返回值。
3. 同一实参在一次调用中不能同时被 `&` 与 `&var` 借用；同一调用内及跨语句的活跃借用冲突报 `E5001`。
4. 借用生命周期等于该次函数调用，函数返回后失效；不需要生命周期标注。
5. `&T` / `&var T` 自动解引用访问字段与方法。
6. `&[T]` 使用 `for` 迭代时元素按值产出（字符串/数组底层缓冲 COW 共享）。

### 8.3 安全边界

- 默认不产生未定义行为：
  - 整数溢出：运行期 panic（R1001）；
  - 数组越界：运行期 panic（R1002）；
  - 除零：运行期 panic；
  - `as` 窄化越界：运行期 panic；
  - 无空值：`Option` 必须显式解包。
- 内存回收边界：编译器对局部构造且未逃逸的对象（字符串、数组缓冲/外壳、`Map`、结构体/枚举对象本体等）在作用域、重赋值、返回与早退点插入回收；逃逸/别名值、未能证明 new 的返回值、自引用类型环与 `std::json` 节点按「宁泄漏不悬垂」保留。v0.6.16 起 MIR 后端回收新分配的 `String` 临时值（`+` 拼接、`format` 中间片段与参数转换、`trim`/`to_upper`/`to_lower`/`to_string`、`std::string::byte_slice`、`std::json::stringify` 等）并在使用、丢弃、重赋值时释放；自有 `String` 局部变量在作用域退出、`return`、`break`、`continue` 与重赋值时释放。v0.6.18 起返回 `String` 的函数/方法与 `Option`/`Result<String, _>` 载荷统一所有权：新鲜表达式或未逃逸局部直接转移，借用返回补 retain；跨插件 ABI 导出返回 `String` 视为调用方自有（旧 `.tlb` 须用 0.6.18 及以上的 `tessc` 重建）。函数级别名预扫描对可能被别名的变量保持泄漏安全（不悬垂）；`[String]` 缓冲、`std::json` 节点、自引用/递归环仍按泄漏保留。编写长循环程序时，避免把大对象到处传引用或存入容器即可避免这类保留。

### 8.4 入口与退出

- 入口为 `main`（签名见 5.5）。
- `std::cli::exit(code)` 可显式退出并返回退出码。
- 当前为单线程模型；无并发/async 语法。
- 运行期错误以 `panic[Rxxxx]: ...` 结构化报告输出（含源位置与调用栈），退出码 `1`。

---

## 9. 使用 tessc 编译与工具链

### 9.1 命令总览

```text
tessc <check|build|run|test|fmt|doc|dap|abi|stdlib|build-runtime|targets> [选项] <文件...>
tessc -h | --help
tessc -V | --version
```

| 子命令 | 作用 | 典型用法 |
| --- | --- | --- |
| `check` | 词法、语法、语义检查，不产出代码 | `tessc check src/main.tess` |
| `build` | 编译为原生可执行文件（或共享库）；接受 `.tess` / `.mir` / `.mb` 输入 | `tessc build -o hello hello.tess` |
| `run` | 编译并立即运行，透传程序参数与退出码 | `tessc run hello.tess -- arg1 arg2` |
| `test` | 编译并运行 `test` 块（默认 TAP） | `tessc test --format=json tests/` |
| `fmt` | 按唯一规范格式格式化源码 | `tessc fmt src/`、`tessc fmt --check src/` |
| `doc` | 从 `///` 注释生成 Markdown/HTML API 文档 | `tessc doc --format=md -o docs/ src/` |
| `dap` | 以 DAP 在 stdio 上提供调试服务 | `tessc dap hello.tess -- arg1` |
| `abi` | ABI 清单校验与差异比较 | `tessc abi verify out/tess_clib.tessabi.json` |
| `stdlib` | 查看标准库根目录或解析某模块 | `tessc stdlib`、`tessc stdlib std::fs` |
| `build-runtime` | 从 runtime 源码构建 `libtessrt.a`（Linux）或 `tessrt.lib`（Windows）；可用 `--target` 指定目标 | `tessc build-runtime -o libtessrt.a` |
| `targets` | 列出受支持的目标三元组及其产物格式，并标注宿主 `[host]` | `tessc targets` |

`check` / `test` / `fmt` / `doc` 接受文件或目录（目录会递归检查 `.tess` 文件）；`build` / `run` 只接受单个文件。`build` 的输入可为 `.tess` 源码、`.mir`（`mir-v1` 文本 MIR）或 `.mb`（MIR 二进制压缩容器），详见 9.9 节；跨 OS 目标通过 `--target` 指定，详见 9.10 节。v0.6.7 起 `build --plugin-mode=dynamic <插件源码.tess>` 可独立构建 `<stem>.tlb` 插件专用库（见 12.2 节）；v0.6.22 起独立插件库同样接受 `--plugin-mode=static`，产出与 `dynamic` 同构的 `.tlb`。

### 9.2 check：检查

```bash
tessc check hello.tess
tessc check --diagnostics=json src/        # JSON Lines 诊断，供 AI/工具消费
tessc check --syntax-only hello.tess       # 只做词法 + 语法，跳过语义检查
```

- 成功时输出 `checked N file(s): no errors`，退出码 `0`；有错误时退出码 `1`。
- `--diagnostics=json` 输出 JSON Lines（字段 `code`、`severity`、`message`、`span`、`notes`、`fixes`），不输出汇总行。

### 9.3 build：编译

```bash
tessc build hello.tess                 # 输出 hello（Windows 为 hello.exe）
tessc build -o build/app src/app.tess  # 指定输出路径
tessc build --debug hello.tess         # 生成 DWARF 调试信息（-O0）
tessc build --json-errors hello.tess   # 运行期 panic 也输出 JSON Lines
tessc build hello.mir                  # 编译 MIR 文本文件（v0.6.3）
tessc build hello.mb                   # 编译 MIR 二进制压缩容器（v0.6.5）
tessc build --plugin-mode=dynamic plugins/math/src/math.tess  # 独立插件库 -> math.tlb（v0.6.7，无需 main）
tessc build --plugin-mode=static plugins/math/src/math.tess   # 独立插件库 -> math.tlb（v0.6.22，与 dynamic 同构）
```

常用选项：

| 选项 | 说明 |
| --- | --- |
| `-o, --output <path>` | 输出可执行文件路径 |
| `--target <triple>` | 目标三元组：`x86_64-unknown-linux-gnu` 或 `x86_64-pc-windows-msvc`；默认宿主，支持跨 OS 编译（v0.6.4，见 9.10 节） |
| `--debug` | 生成 DWARF 行表与变量信息（`-O0`），供调试器使用 |
| `--json-errors` | 运行期 panic 以 JSON Lines 输出 |
| `--emit-mir` | 写出 `<stem>.mir`（目标无关 MIR 文本） |
| `--emit-mb` | 写出 `<stem>.mb`（MIR 二进制压缩容器，v0.6.5，见 9.9 节） |
| `--emit-asm` | 写出 `<stem>.s`（x86-64 AT&T 汇编） |
| `--emit-obj` | 写出 `<stem>.o`（Linux ELF64）或 `<stem>.obj`（Windows COFF） |
| `--no-link` | 停在 MIR/汇编/目标文件阶段（需与 `--emit-*` 同用；`.mir`/`.mb` 输入需配 `--emit-asm` 或 `--emit-obj`） |
| `--lib` | 以 `tess.toml` 构建 C ABI 共享库（见第 12 章） |
| `--manifest <path>` | 指定 `tess.toml` 路径（默认当前目录 `tess.toml`） |
| `--plugin-mode=dynamic\|static` | 插件构建模式（仅 `build` / `run` 接受；取值预校验，非法值直接报错）；输入为清单 `[plugins.<别名>].source` 或 `[lib] root` 时独立产出 `<stem>.tlb`（v0.6.7；v0.6.22 起 `static` 与 `dynamic` 均可，见第 12 章） |
| `--stdlib-dir <dir>` | 追加标准库根目录（可重复，绝对路径） |

中间产物示例：

```bash
tessc build --emit-mir --no-link hello.tess   # 产出 hello.mir
tessc build --emit-mb --no-link hello.tess    # 产出 hello.mb
tessc build --emit-asm --no-link hello.tess   # 产出 hello.s
tessc build --emit-obj --no-link hello.tess   # 产出 hello.o / hello.obj
```

注意：

- v0.6.4 起 `build` 支持跨 OS 目标（两个 x86-64 三元组互编，见 9.10 节）；`run` / `test` / `build --lib` 与插件桥接仍仅接受宿主目标，非宿主或未知目标报 `E4020`（退出码 2）。
- `.mir` / `.mb` 输入（v0.6.3 / v0.6.5）拒绝 `--emit-mir`、`--emit-mb`、`--debug`、`--lib` 清单与插件选项（报 `E4020`）；解析、校验或容器损坏时退出码 2，且不落半成品产物（详见 9.9 节）。
- `--emit-llvm` / `--llvm-only` 已在 v0.5 移除，使用 `--emit-mir` / `--emit-asm` / `--emit-obj` 替代。
- 自举构建路径不接受 `--link-arg`（报 `E4020`）。
- `--plugin-mode` 仅被 `build` / `run` 接受，取值只能为 `dynamic` 或 `static`；显式传入但无 `tess.toml`、清单无 `[plugins.*]`、输入未匹配声明的插件 `source`/`[lib] root` 且无 `main` 时，均报 `E4020`。独立插件库构建（v0.6.22 起）同时接受 `static` 与 `dynamic`，但 `static` 下清单存在 `export = "dynamic"` 依赖（非当前别名）仍报 `E4020` 并提示改用 `--plugin-mode=dynamic`。
- 产物路径以 `-o` 的文件名主干为准；独立插件库构建的 `-o` 以 `.tlb` 结尾时为文件路径，为目录或以 `/`、`\` 结尾时在该目录产出 `<stem>.tlb`，否则自动追加 `.tlb`。

### 9.4 run：编译并运行

```bash
tessc run hello.tess
tessc run --json-errors app.tess -- --verbose input.txt   # -- 之后是程序参数
tessc run -o keep app.tess                                # 保留可执行文件到 keep
```

- `tessc run` 默认在临时目录构建运行并在退出后删除可执行文件；`-o` 则保留到指定路径。
- 程序退出码透传给调用者；编译失败返回 `1`，工具链/参数错误返回 `2`。

### 9.5 fmt：格式化

```bash
tessc fmt src/main.tess      # 原地格式化
tessc fmt src/               # 格式化目录下所有 .tess 文件
tessc fmt --check src/       # 只报告会被修改的文件，不改写；有差异退出码 1
```

- `tessc fmt` 输出即唯一规范格式；提交前或 AI 生成后建议先 `tessc fmt` 再 `check`。

### 9.6 doc：生成 API 文档

```bash
tessc doc -o docs/ src/                 # 默认生成 Markdown
tessc doc --format=html -o docs/ src/   # 生成 HTML
```

从顶层声明前的 `///` 文档注释生成文档。示例：

```tess
/// 两数相加。
pub fn add(a: Int, b: Int) -> Int {
    return a + b;
}
```

### 9.7 退出码速查

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功 |
| `1` | 编译错误、测试失败、或程序自身返回 `1` |
| `2` | 参数错误、IO 错误、工具链错误（含 `E4020` 能力边界） |

### 9.8 产物与常见布局

```text
hello.tess  ──tessc build──▶  hello(.exe)
            ──tessc build --emit-mir --no-link──▶  hello.mir
            ──tessc build --emit-mb --no-link──▶  hello.mb
            ──tessc build --emit-asm --no-link──▶  hello.s
            ──tessc build --emit-obj --no-link──▶  hello.o（Windows：hello.obj）
```

- 目标为 Linux x86-64 时可执行文件为 ELF64，目标为 Windows x86-64 时为 PE32+（`COFF` 目标文件 `.obj`）；跨目标构建时 `.s`/`.o`/`.obj`/可执行文件均按 `--target` 指定的目标格式生成。
- `--target` 只影响 `build` / `build-runtime` / `link`；`build-runtime --target` 产出对应目标的 runtime 归档（`libtessrt.a` 或 `tessrt.lib`）。

### 9.9 中间表示输入与 `.mb` 压缩容器

#### `.mir` 文本 MIR（v0.6.3）

`tessc build --emit-mir` 生成的 `.mir` 是目标无关的文本 MIR（首行 `.mir mir-v1`，随后 `.target <三元组>`）。v0.6.3 起 `build` 可直接以 `.mir` 为输入，跳过前端直接经验证与后端生成目标代码：

```bash
tessc build --emit-mir --no-link hello.tess     # 产出 hello.mir
tessc build hello.mir                            # 由 MIR 文本生成可执行文件
tessc build hello.mir --emit-asm --no-link       # 由 MIR 产出汇编
tessc build hello.mir --emit-obj --no-link       # 由 MIR 产出目标文件
```

- 解析器对 `mir-v1` 做严格解析与结构校验；`.mir` 头部 `.target` 必须与所选目标（`--target`，默认宿主）一致，否则报 `E4020`。
- 解析或验证失败时以退出码 `2` 结束，且不落半成品产物。
- `.mir` 输入支持 `--emit-asm`、`--emit-obj`、`--no-link`（需与 `--emit-asm` 或 `--emit-obj` 同用）与 `--target`；拒绝 `--emit-mir`、`--emit-mb`、`--debug`、`--lib` 清单与插件选项（`E4020`）。

#### `.mb` 二进制压缩容器（v0.6.5）

`.mb` 是 `.mir` 文本的二进制压缩容器，仅用于减小文件体积：

```bash
tessc build --emit-mb --no-link hello.tess    # 产出 hello.mb
tessc build hello.mb                           # 由 .mb 生成可执行文件
tessc build hello.mb --emit-asm --no-link      # 由 .mb 产出汇编
```

- 容器结构：`TMB1` 魔数、容器版本、原始 `.mir` 长度、FNV-1a 32 位校验、负载长度与确定性 LZSS 压缩负载。
- 解码逐字节还原原始 `.mir` 文本（与 `.mir` 严格 1:1 对映），`build <file.mb>` 复用 `.mir` 输入链路；选项限制、目标校验与失败闭合行为同 `.mir` 输入。
- 损坏的 `.mb`（魔数、校验、长度不符等）以退出码 `2` 失败，不落半成品产物。

### 9.10 交叉编译与目标（`--target`）

v0.6.4 起 `tessc` 支持在两个 x86-64 目标之间跨 OS 编译：

```bash
tessc targets                                  # 列出受支持目标三元组，宿主标注 [host]
tessc build --target x86_64-pc-windows-msvc -o hello.exe hello.tess    # 在 Linux 上编出 Windows 可执行文件
tessc build --target x86_64-unknown-linux-gnu -o hello hello.tess      # 在 Windows 上编出 Linux 可执行文件
tessc build --target x86_64-pc-windows-msvc --emit-obj --no-link hello.tess
tessc build-runtime --target x86_64-pc-windows-msvc -o tessrt.lib
```

| 目标三元组 | 产物格式 | 说明 |
| --- | --- | --- |
| `x86_64-unknown-linux-gnu` | ELF64（可执行文件 / `.o` / `libtessrt.a`） | 宿主之一（Linux x86-64） |
| `x86_64-pc-windows-msvc` | PE32+ / COFF（`.exe` / `.obj` / `tessrt.lib`） | 宿主之一（Windows x86-64） |

`tessc targets` 输出示例（每行一个三元组与对象格式，宿主行带 `[host]` 标记）：

```text
x86_64-unknown-linux-gnu  elf64-x86-64
x86_64-pc-windows-msvc  coff-x86-64  [host]
```

能力边界：

- 支持交叉目标的子命令与选项：`build`（含 `--emit-mir`/`--emit-asm`/`--emit-obj`、`--no-link` 与 `.mir`/`.mb` 输入）、`build-runtime`、`link`。
- **仅宿主目标**：`run`、`test`、`build --lib` 与插件桥接构建；在非宿主目标下报 `E4020` 并以退出码 `2` 结束。
- 未知目标（如 macOS、aarch64）报 `E4020`。
- 交叉编译产物只保证结构与字节级确定性（双端实现产出一致），**未在目标系统实机运行**；需要在目标系统上验证时把产物复制过去运行。

---

## 10. 多文件项目与模块

### 10.1 模块规则

- **一个 `.tess` 文件就是一个模块**，没有模块声明语句。
- 模块路径：`src/app/util.tess` → 逻辑模块名 `app::util`；`src/main.tess` 为根模块。
- 跨模块引用必须 `import`，且被引符号必须声明为 `pub`。
- 不支持重导出（`pub import` 报 `E3005`）；导入别名在文件内唯一（`E3008`）。
- 同一模块内符号可直接引用；非根模块顶层名带模块限定（如 `math::Point`），根模块保留裸名。
- 被导入模块的 `test` 块不会导出、不会被运行。

### 10.2 文件引入语法

```tess
import "math.tess" as math;
```

- 路径**相对于引用文件所在目录**；只接受 `/` 分隔，必须以 `.tess` 结尾；禁止绝对路径与反斜杠。
- 规范化后相同路径只加载一次；循环导入报 `E3007`。
- 使用别名调用：`math::add(1, 2)`。

示例：

```tess
// math.tess
pub fn add(a: Int, b: Int) -> Int {
    return a + b;
}
```

```tess
// main.tess
import "math.tess" as math;

fn main() -> Unit {
    print(format("{}", math::add(1, 2)));
    return;
}
```

```bash
tessc check main.tess
tessc run main.tess      # 输出 3
```

### 10.3 标准库导入

```tess
import std::cli;
import std::fs;
```

- 导入后以模块最后一段为前缀调用：`cli::args()`、`fs::read_text(...)`。
- 标准库目录查找：内置路径优先；可用 `--stdlib-dir` 或 `TESS_STDLIB` 追加；多根歧义报 `E3009`；`tessc stdlib` 查看当前根。

### 10.4 `tess.toml`（共享库 / 插件项目）

普通可执行程序不需要 `tess.toml`；构建 C ABI 动态库或插件宿主时使用：

```toml
[package]
name = "tess_clib"
version = "0.1.0"

[lib]
kind = "cdylib"
root = "src/add.tess"
abi = "c"
abi-version = 1

[lib.exports]
add = { symbol = "tess_clib_add" }
```

- `tessc check --lib [--manifest tess.toml]`：校验清单与导出签名，不产出代码。
- `tessc build --lib [--manifest tess.toml] [-o <dir>]`：构建共享库并生成 `<name>.h` 与 `<name>.tessabi.json`。

插件项目同样在 `tess.toml` 中声明（详见 12.2 节）：

```toml
[package]
name = "tess_math"
version = "0.1.0"
plugins_dir = "~/.tailor/plugins/"  # v0.6.22：可选，全局插件目录（tailor 安装约定，前导 ~ 展开）

[build]
plugin-mode = "dynamic"          # dynamic | static，命令行 --plugin-mode 优先
plugin-output = "out/plugins"    # v0.6.10：可选，动态插件库全局输出目录（相对 tess.toml，禁绝对路径与 ..）
plugin-dirs = ["../shared/plugins"]  # v0.6.21：可选，外部插件目录清单，按序优先查找
copy = [{ from = "assets/data.txt", to = "data/data.txt" }]  # v0.6.23：可选，构建成功后按清单复制文件到输出目录

[plugins.math]
abi = "dist/math/math.tessabi.json"       # 契约；引用 tlb 时可省略
source = "plugins/math/src/math.tess"     # static 模式（或自动构建）使用
# tlb = "dist/math/math.tlb"              # v0.6.6：引用预构建 .tlb 专用库（dynamic 只接受 source 或 tlb）
output = "out/math"                       # v0.6.10：可选，按插件覆盖输出目录
# export = "static"                       # v0.6.11：作为依赖插件时必填（static | dynamic）
```

- 插件构建在清单所在目录的 `dist/<别名>/` 下保存包元数据：`dist/<别名>/<别名>.tessabi.json`、`dist/<别名>/<别名>.h`、`dist/<别名>/<别名>.tlb`（`tess_abi.h` 同在此目录）。动态插件库（`.dll`/`.so`）命名为 `<别名>.<版本>.<扩展名>`，`<版本>` 取 `[package] version`，缺省 `0.0.0`；输出目录优先级为 `[plugins.<别名>] output` > `[build] plugin-output` > `build` 时主程序所在目录 / `run` 时 `dist/<别名>/<target>/`；可用 `-o <dir>` 改输出根目录。
- `[plugins.<别名>]` 允许键为 `abi`、`source`、`tlb`、`mode`、`sha256`、`output`、`export`；`[build]` 允许键为 `plugin-mode`、`plugin-output`、`plugin-dirs`、`copy`；其余键报 `E9004`；v0.6.7 起移除 `path` 字段，出现即报 `E9004 unknown key`。
- `output` / `plugin-output` 为空、以 `/` 或 `\` 开头、或含 `..` 时报 `E9007`。
- `plugin-dirs` 必须是字符串数组且元素非空，否则报 `E9007`；相对条目按 `tess.toml` 所在目录解析，绝对路径按原样使用。
- `[package] plugins_dir`（v0.6.22）为可选字符串键（tailor 安装约定，如 `"~/.tailor/plugins/"`），非字符串或空串报 `E9007`；`plugin-dirs` 条目与 `plugins_dir` 的前导 `~`（单独 `~`、`~/`、`~\`）展开为家目录（Windows 优先 `USERPROFILE`，其它平台优先 `HOME`，另一变量兜底，均未设置时按原样保留）。
- `[plugins.<别名>]` 的 `source`/`abi`/`tlb` 逐文件独立解析：查找顺序为 `[build] plugin-dirs` 各外部目录（按声明顺序）→ `[package] plugins_dir` → 回退项目清单目录，命中即用。错误文案沿用清单声明的相对路径；`[lib] root` 不属于插件声明，不适用 `plugin-dirs`/`plugins_dir`。
- `static` 与 `dynamic` 模式均要求 `source` 或 `tlb` 至少一项，缺项分别报 `E9007`/`E9008` 失败，不静默回退。
- `export`（v0.6.11）声明该插件作为其它插件依赖时的导出方式（`static` | `dynamic`）；构建插件库时依赖项必填，缺失或非法报 `E9008`，宿主可省略。详见 12.2 节。
- v0.6.7 起可独立构建插件库：`tessc build --plugin-mode=dynamic|static <source 指向的 .tess>` 仅在源文件旁（或 `-o`）产出 `<stem>.tlb`，不要求 `main`、不写 `dist/` 与动态库；v0.6.22 起 `static` 与 `dynamic` 产出的 `.tlb` 同构（`static` 下遇 `export = "dynamic"` 依赖仍报 `E4020`）。
- `[build] copy`（v0.6.23）为复制文件清单，仅接受内联表数组 `[{ from = "...", to = "..." }]`：`from` 相对 `tess.toml` 目录、`to` 相对输出目录的完整目标文件路径（父目录自动创建）；两者须为非空相对路径且不含 `..`、盘符 `:`，否则报 `E9007`；条目内未知键报 `E9004`；仅支持单文件条目（目录/通配符不支持）。`build`、`run`、`build --lib`、独立/动态插件库构建成功后执行复制，产物生成前先校验源文件存在且为普通文件；源缺失或复制失败报 `E9007`（退出码 2）且不产出构建产物。详见 12.2 节。

---

## 11. 测试与调试

### 11.1 内建测试块

```tess
fn add(a: Int, b: Int) -> Int {
    return a + b;
}

test "add works" {
    assert(add(1, 2) == 3, "1 + 2");
}

test "option unwrap" {
    let value: Int? = some(7);
    match (value) {
        case some(v) => {
            assert(v == 7, "value");
        }
        case none => {
            panic("expected some");
        }
    }
}
```

运行测试：

```bash
tessc test hello.tess                 # 默认 TAP 输出
tessc test --format=json hello.tess   # JSON Lines 输出，便于 AI/CI 解析
tessc test tests/                     # 递归运行目录下 .tess 文件中的 test 块
```

- 每个 `test` 块在独立编译的测试程序中按源码顺序运行；失败不中断后续用例；退出码 `1` 表示有失败。
- `test` 声明只能出现在顶层；导入的其他模块的 `test` 不运行。
- 测试左值、负数场景时可使用 `assert(cond, "说明")`；`assert` 失败以 `panic[R1003]` 报告。

### 11.2 调试输出

- `dbg(expr)`：打印 `文件:行 表达式 = 值` 并返回原值，可嵌套在表达式中临时使用。
- `print` / `eprintln` 输出到标准输出 / 标准错误。

### 11.3 运行期错误与 JSON 错误

默认 panic 输出人类可读报告：

```text
panic[R1002]: index out of bounds: index 5, length 3
  --> src/main.tess:8:12
   |
   | let item = items[5];
```

使用 `--json-errors` 时以 JSON Lines 输出：

```bash
tessc run --json-errors app.tess
tessc build --json-errors -o app app.tess
```

常用运行期错误码：`R1001` 整数溢出、`R1002` 数组越界、`R1003` panic / 断言失败；动态库相关 `R1101`–`R1105`。

### 11.4 使用 DAP 调试

```bash
tessc build --debug -o app app.tess
tessc dap app.tess -- arg1 arg2
```

- `tessc dap <file>` 构建带调试信息（DWARF 4 行表与局部变量）的产物，在 stdio 上提供 DAP 服务。
- 需要本机有 `lldb-dap`；可用环境变量 `TESS_LLDB_DAP` 指定其路径。
- 可在任何可执行行设置断点、单步、查看栈帧与局部变量。
- 注意：`--debug` 暂不支持共享库（`--lib`）与插件桥接构建，会报 `E4020`。

---

## 12. 高级能力：C ABI 动态库、插件与 unsafe

### 12.1 构建 C ABI 动态库

1. 编写导出函数（根模块，`pub fn`，非泛型、非 `impl` 方法）：

```tess
pub fn add(a: Int, b: Int) -> Int {
    return a + b;
}
```

2. 在 `tess.toml` 中登记导出：

```toml
[package]
name = "tess_clib"
version = "0.1.0"

[lib]
kind = "cdylib"
root = "src/add.tess"
abi = "c"
abi-version = 1

[lib.exports]
add = { symbol = "tess_clib_add" }
```

3. 校验并构建：

```bash
tessc check --lib
tessc build --lib -o build/
```

产物（位于输出目录）：共享库（`.so` / `.dll`）、`<name>.h` 头文件、`<name>.tessabi.json` ABI 清单。

4. 校验 ABI 清单：

```bash
tessc abi verify build/tess_clib.tessabi.json
tessc abi verify build/tess_clib.tessabi.json --library build/libtess_clib.so
tessc abi diff old.tessabi.json new.tessabi.json
```

C ABI 约定要点：

- 标量映射为同宽 C 整数/浮点；`&String` → `TessStrView`、`&[T]` → `TessSliceView`、`&Struct` → `const Struct*`；返回 `String` / `[T]` 为不透明句柄（由 `tess_abi_*_release` 释放）。
- 导出函数统一返回 `TessStatus`：`0` 成功、`1` panic、`2` 边界参数非法、`3` 返回 `err(e)`、`4` 内部错误；`Result<T, Error>` 的成功值经 `out_*` 出参返回；`tess_abi_last_error()` 返回错误 JSON（每次调用开始清空）。
- 导出目标必须属于受支持的 FFI 签名子集；否则报 `E9001` / `E9002` 等。

### 12.2 L2 插件

- 宿主在 `tess.toml` 的 `[plugins.<别名>]` 中声明：`abi`（指向 `<name>.tessabi.json`；引用 `tlb` 时可省略）、`source`（`static` 模式使用，或供 `dynamic` 自动构建）、`tlb`（v0.6.6，引用预构建 `.tlb` 专用库，可替代 `source`/`abi`）。v0.6.7 起移除 `path` 字段，出现报 `E9004 unknown key`；`dynamic` 模式只接受 `source` 或 `tlb`；v0.6.10 起另允许 `output`（输出目录），v0.6.11 起另允许 `export`（依赖导出方式）；v0.6.21 起 `[build]` 允许 `plugin-dirs`（外部插件目录清单），v0.6.22 起 `[package]` 允许 `plugins_dir`（全局插件目录），v0.6.23 起 `[build]` 允许 `copy`（复制文件清单）。
- 宿主源码写 `import plugin::<别名>;` 后按普通模块调用插件函数；失败经 `Result` 的 `R11xx` 传播。
- 两种构建模式（同一构建不得混用）：

```bash
tessc build --plugin-mode=dynamic host.tess   # 产出宿主 exe + 插件库，运行期惰性加载
tessc build --plugin-mode=static host.tess    # 把插件源码直接编入单个可执行文件
tessc run --plugin-mode=dynamic host.tess
```

- 也可在 `tess.toml` 的 `[build]` 中设置默认 `plugin-mode`，命令行参数优先。
- `dynamic` 模式运行期错误：`R1101` 库加载失败、`R1102` 符号缺失、`R1103` ABI 不符、`R1104` 插件 panic、`R1105` 安全策略拒绝。

#### `.tlb` 专用库打包（v0.6.6）

v0.6.6 起插件编译先产出 `.mb`（MIR 二进制压缩容器，见 9.9 节），再把所有相关文件打包为 `.tlb`（Tess Library）专用库归档，输出到 `dist/<别名>/<别名>.tlb`：

| 归档内条目 | 说明 |
| --- | --- |
| `tlb.json` | 元数据：`schema`（`tess-tlb/1`）、`alias`、`target`、`entry`、内容哈希、文件清单 `files`、`.tlb` 引用记录 `references` 与依赖插件记录 `deps`（v0.6.11，`alias`/`export`/`hash`/`entry`） |
| `<别名>.tessabi.json` | 插件 ABI 契约（宿主据此重建 `plugin::<别名>` 调用面） |
| `<别名>.h` | 生成的 C 头文件 |
| `plugin.mb` | 编译后的插件 MIR（含 cdylib 导出包装） |
| `src/<相对路径>.tess` | 入口 `.tess` 及其模块图中的全部源码文件 |
| `src/deps/<别名>/...` | （v0.6.11）`export = "static"` 依赖插件的源码，合并进模块图 |
| `deps/<别名>/plugin.mb`、`deps/<别名>/<别名>.tessabi.json` 等 | （v0.6.11）`export = "dynamic"` 依赖插件的 MIR 与合约 |
| `bridge.s` | （v0.6.11）动态依赖桥接辅助汇编，非空才写入 |

- `.tlb` 是确定性 zip：条目按名称排序、以 STORE（不压缩）方式存储、固定 DOS 时间戳 1980-01-01 00:00；相同输入两次构建逐字节一致。
- 对其它 `.tlb` 的依赖只以引用形式记录在 `tlb.json` 的 `references` 中，不把被引用库的内容嵌入本归档；被依赖的插件（`[plugins.<别名>]` 声明 `export`）则按 `export` 方式写入 `src/deps/` 或 `deps/` 并在 `tlb.json` 的 `deps` 中记录（见下文「插件间依赖」）。
- 宿主清单可改用 `tlb` 引用预构建库，不再需要 `source`/`abi`：

```toml
[plugins.math]
tlb = "dist/math/math.tlb"
```

- `static`（单文件）构建：解包 `.tlb` 中全部 `.tess` 源码，与宿主一起组合编译为单个可执行文件。
- `dynamic`（非单文件）构建：直接读取 `.tlb` 的 `plugin.mb`，生成 `.dll`/`.so` 后供宿主惰性加载。
- 只有 `tlb` 的清单项在 `dynamic` 模式下跳过源码编译，直接由 `plugin.mb` 重建动态库。
- 损坏的 `.tlb`（非法 zip、条目缺失、哈希不符）、目标不匹配（`plugin.mb` 的 `.target` 与所选目标不同）或缺少 `plugin.mb`/契约文件时以 `E9007` 失败闭合，不落半成品产物；清单缺 `source`/`tlb` 等必需项报 `E9008`。
- `tlb` 分支以归档内契约重建动态库，不再覆盖清单显式声明的 `abi` 契约（v0.6.7），ABI 不符仍可由运行期 `R1103` 观测。

#### 独立插件库构建（v0.6.7 / v0.6.22）

v0.6.7 起插件库不再要求 `main`：当 `build --plugin-mode=dynamic` 的输入 `.tess` 对应清单 `[plugins.<别名>].source` 或 `[lib] root` 时，编译器只产出 `<stem>.tlb`；v0.6.22 起同样接受 `--plugin-mode=static`，产出与 `dynamic` 同构的 `.tlb`：

```bash
tessc build --plugin-mode=dynamic plugins/math/src/math.tess   # 产出 plugins/math/src/math.tlb
tessc build --plugin-mode=static plugins/math/src/math.tess    # v0.6.22：同样产出 plugins/math/src/math.tlb
tessc build --plugin-mode=dynamic -o dist/math/math.tlb plugins/math/src/math.tess
```

- 默认输出到源文件同目录的 `<stem>.tlb`；`-o` 以 `.tlb` 结尾时作为文件路径，为目录时产出 `<目录>/<stem>.tlb`，否则自动追加 `.tlb`。
- 独立构建只走 `.tlb` 打包管线（生成 `plugin.mb` 并打包 `tlb.json`、契约、头文件与源码），不写 `dist/`、`.h`、`.tessabi.json` 与 `.dll`/`.so`。
- 归档 `references` 记录清单中其它 `[plugins.*]` 引用的 `.tlb`（别名、相对路径与哈希），不内嵌被引用库内容。
- 失败闭合：显式 `--plugin-mode` 预校验仅 `build`/`run` 接受且取值仅 `dynamic`/`static`；无 `tess.toml`、清单无 `[plugins.*]`、输入未匹配声明源码/`[lib] root` 且无 `main`，均报 `E4020`（退出码 2）。
- v0.6.22 起 `static` 模式下的独立构建约束：清单存在非当前别名的 `export = "dynamic"` 依赖时报 `E4020` 并提示改用 `--plugin-mode=dynamic`；`static` 与 `dynamic` 的 `.tlb` 产物逐字节一致。
- 显式 `[lib] root` 输入同样按独立 `.tlb` 库构建处理。

#### 动态插件库输出路径与命名（v0.6.10）

- 动态插件库文件名为 `<别名>.<版本>.<扩展名>`（扩展名 `.dll`/`.so`，`<版本>` 取 `[package] version`，缺省 `0.0.0`）。
- 输出目录优先级：`[plugins.<别名>] output`（按插件）> `[build] plugin-output`（全局）> 未配置时 `build` 写到主程序同目录（`-o` 或默认 `<源码名>.exe` 所在目录）、`run` 保持 `dist/<别名>/<target>/`（配置了目录时 `run` 同样遵循）。
- `output` 与 `plugin-output` 均为相对 `tess.toml` 所在目录的目录路径，空值、绝对路径或含 `..` 报 `E9007`。
- 包元数据（`<别名>.h`、`<别名>.tessabi.json`、`<别名>.tlb`、`tess_abi.h`）始终保存在 `dist/` 下，不随动态库输出目录移动。

#### 插件间依赖（v0.6.11 / v0.6.12）

- 插件源码可用 `import plugin::<依赖别名>;` 调用另一个插件。被依赖的 `[plugins.<别名>]` 必须声明 `export = "static" | "dynamic"`；构建插件库时依赖项缺失或取值非法报 `E9008`，宿主清单中的普通插件可省略 `export`。
- `export = "static"`：依赖插件源码合并进当前插件模块图，并打包到当前 `.tlb` 的 `src/deps/<别名>/`。
- `export = "dynamic"`：依赖插件的 `plugin.mb` 与合约复制到当前 `.tlb` 的 `deps/<别名>/`，当前插件共享库通过动态桥接（`bridge.s`）加载由该 `.mb` 生成的依赖库（`<别名>.<版本>.<扩展名>`，默认位于 `dist/<别名>/<target>/`，或按 `output`/`plugin-output` 配置目录）。
- `tlb.json` 的 `deps` 数组记录依赖别名、导出方式、哈希与入口；嵌套依赖递归继承；依赖环报 `E9008`，缺失或损坏失败闭合。
- v0.6.12 起，依赖插件为 `export = "dynamic"` 时，引用它的主体插件也必须以 `--plugin-mode=dynamic` 编译；`static` 构建命中 `dynamic` 依赖（无论来自 `tess.toml` 声明还是 `.tlb` 内嵌）报 `E4020` 并提示 `--plugin-mode=dynamic`，不自动切换；v0.6.22 起该规则同样适用于 `--plugin-mode=static` 的独立插件库构建。
- 自举端 `tessc` 在独立 `.tlb` 构建（`[plugins.<别名>].source` 与 `[lib] root`）与宿主 `static` 消费 `.tlb` 时同样解析并注册内嵌依赖（v0.6.13–v0.6.15）；宿主动态依赖物化仍以参考端为准。

#### 外部插件目录清单：`[build] plugin-dirs`（v0.6.21）与 `[package] plugins_dir`（v0.6.22）

```toml
[package]
name = "tess_http"
version = "0.2.1"
plugins_dir = "~/.tailor/plugins/"   # v0.6.22：tailor 安装约定，前导 ~ 展开为家目录

[build]
plugin-dirs = ["../shared/plugins", "/opt/tess/plugins"]
```

- `plugin-dirs` 值为字符串数组，仅接受非空字符串元素；空项、非字符串元素或非数组报 `E9007`；未配置时行为与旧版一致。
- `[package] plugins_dir` 为可选字符串键；非字符串或空串报 `E9007`。
- 前导 `~`（单独 `~`、`~/` 或 `~\`）展开为家目录：Windows 优先 `USERPROFILE`、其它平台优先 `HOME`，另一变量兜底，两者均未设置时按原样保留；`~user/...` 不展开。`plugin-dirs` 条目与 `plugins_dir` 均适用该规则。
- `[plugins.<别名>]` 的 `source`、`abi`、`tlb` 逐文件独立解析：查找顺序为 `[build] plugin-dirs` 各外部目录（按声明顺序）→ `[package] plugins_dir` → 回退 `tess.toml` 所在目录，命中即用。
- 外部目录是清单目录的替代根：相对条目按 `tess.toml` 所在目录解析，允许 `..` 与绝对路径（与 `output`/`plugin-output` 不同）。
- `[lib] root` 不属于插件声明，不套用 `plugin-dirs`/`plugins_dir`。错误文案沿用清单中声明的相对路径，不输出解析后的拼接或绝对路径。

#### `[build] copy` 复制文件清单（v0.6.23）

```toml
[build]
copy = [
  { from = "assets/data.txt", to = "data/data.txt" },
]
```

- 值为内联表数组，每个条目 `{ from = "...", to = "..." }`（解析器不支持 `[[...]]` 数组表）；条目仅允许 `from`/`to` 键，未知键报 `E9004`；`copy` 非数组、元素非内联表、缺少 `from`/`to` 或键值非字符串报 `E9007`。
- `from` 相对 `tess.toml` 所在目录解析，`to` 相对输出目录的完整目标文件路径（含文件名）；两者须为非空相对路径，不得以 `/`/`\` 开头、含 `..` 或盘符 `:`，否则报 `E9007`。
- 仅支持单文件条目，不支持目录或通配符；源文件缺失或不是普通文件报 `E9007`。校验发生在构建产物生成之前，失败时退出码 2 且不产出构建产物。
- 在 `build`、`run`、`build --lib`、独立插件库 `.tlb` 构建与动态插件库构建成功后执行复制；目标父目录自动创建，成功时打印 `copied <from> -> <to>`，源与目标为同一文件时跳过。
- 输出目录口径：`build` 为可执行文件所在目录；`run` 在指定 `-o` 时为其所在目录，否则为清单目录；`build --lib` 为 `dist/<package>`；独立插件库为 `.tlb` 输出所在目录；动态插件库为各插件库输出目录。

#### 导入白名单透传（v0.6.9）

- 动态插件与共享库（`--lib`）构建会把声明的 `extern [ "库名" ] fn` 导入透传给 `tess-link`（`--allow-import` / `--allow-import-from`）：源码构建从模块图收集，仅引用 `.tlb` 的动态重建从归档打包的 `.tess` 源码收集。
- 插件内调用平台或第三方 DLL/SO 符号（如 `kernel32.dll` 的 `GetProcessHeap`、`ws2_32.dll` 符号）不再报 `undefined symbol`；白名单为空时与旧版等价。

### 12.3 动态库加载：`std::dynlib`

```tess
import std::dynlib;

fn main() -> Result<Unit, Error> {
    var module = dynlib::open("./plugin.so")?;
    let has = dynlib::has_symbol(&module, "my_symbol")?;
    print(format("{}", has));
    dynlib::close(&var module);
    return ok(());
}
```

常用函数：`open(path) -> Result<Module, Error>`、`close(&var Module)`、`abi_version(&Module) -> Result<Int, Error>`、`info(&Module) -> Result<String, Error>`、`has_symbol(&Module, name) -> Result<Bool, Error>`、`last_error(&Module) -> String`。

### 12.4 `unsafe` 与内存内建

`unsafe { ... }` 块内可使用底层内存内建（普通代码中调用会报 `E4008`）：

| 内建 | 签名 | 作用 |
| --- | --- | --- |
| `ptr_from_int` | `(Int) -> Int` | 整数转指针 |
| `ptr_to_int` | `(Int) -> Int` | 指针转整数 |
| `ptr_add` | `(Int, Int) -> Int` | 指针偏移 |
| `load_u8` / `store_u8` | `(Int) -> Int` / `(Int, Int) -> Unit` | 单字节读写 |
| `load_i64` / `store_i64` | `(Int) -> Int` / `(Int, Int) -> Unit` | 8 字节读写 |
| `memcpy` / `memmove` / `memset` | `(Int, Int, Int) -> Unit` | 内存复制 / 移动 / 填充 |

`unsafe` 块还可以使用 `as!` 跳过数值转换范围检查。使用原则：仅在确有必要的底层代码中使用，块尽量小，并注明原因；所有越界、对齐、生命周期正确性由调用者负责。

### 12.5 外部库调用：`extern fn` 与 `extern "库名" fn`

v0.6.1 起可在顶层声明系统库（C 符号）函数，并在 `unsafe` 块内调用；v0.6.2 起可在 `extern` 与 `fn` 之间写可选的字符串字面量，把外部符号绑定到指定的第三方 `.dll`（Windows）或 `.so`（Linux）；省略库名时沿用默认平台映射（Linux `libc.so.6`、Windows `kernel32.dll`）。

Linux x86-64 系统库示例：

```tess
extern fn getpid() -> Int;
extern fn getppid() -> Int;

fn main() -> Unit {
    var pid: Int = 0;
    var parent: Int = 0;
    unsafe {
        pid = getpid();
        parent = getppid();
    };
    print(format("{} {}", pid > 0, parent > 0));
    return;
}
```

Windows x86-64 系统库示例：

```tess
extern fn GetCurrentProcessId() -> Int;
extern fn GetTickCount64() -> Int;

fn main() -> Unit {
    var pid: Int = 0;
    var first: Int = 0;
    var second: Int = 0;
    unsafe {
        pid = GetCurrentProcessId();
        first = GetTickCount64();
        second = GetTickCount64();
    };
    print(format("{} {}", pid > 0, second >= first));
    return;
}
```

第三方库示例（Windows x86-64，绑定 `user32.dll`）：

```tess
extern fn GetCurrentProcessId() -> Int;
extern "user32.dll" fn GetDoubleClickTime() -> Int;

fn main() -> Unit {
    var pid: Int = 0;
    var ticks: Int = 0;
    unsafe {
        pid = GetCurrentProcessId();
        ticks = GetDoubleClickTime();
    };
    print(format("{} {}", pid > 0, ticks > 0));
    return;
}
```

第三方库示例（Linux x86-64，绑定 `libm.so.6`）：

```tess
extern fn getpid() -> Int;
extern "libm.so.6" fn cos(x: Float64) -> Float64;

fn main() -> Unit {
    var pid: Int = 0;
    var value: Float64 = 0.0;
    unsafe {
        pid = getpid();
        value = cos(0.0);
    };
    print(format("{} {}", pid > 0, value > 0.9));
    return;
}
```

规则与边界：

| 项目 | 规则 |
| --- | --- |
| 声明语法 | 顶层 `extern [ "库名" ] fn name(params) -> Ret;`，以 `;` 结尾、**没有函数体**；写成 `{ ... }` 或 `extern` 后缺 `fn` 报 `E2007` |
| 标识符 | `extern` 是上下文标识符，不是关键字，关键字仍 33 个 |
| 库名绑定（v0.6.2） | `extern` 与 `fn` 之间的字符串字面量指定第三方库，如 `extern "user32.dll" fn ...;`；库名须非空、非 `.`/`..`、不含 `/`、`\`、`:` 或空白，否则报 `E9009`；省略时保持默认平台映射（Linux `libc.so.6`、Windows `kernel32.dll`） |
| 签名类型 | 参数仅支持 `Int`、`Float64`；返回仅支持 `Int`、`Float64` 或 `Unit`；`String`、指针、结构体、变参、回调等报 `E9002` |
| 泛型 | `extern fn` 不允许泛型参数与 `where` 约束，否则报 `E9002` |
| 调用位置 | 只能在 `unsafe { ... }` 块内调用，块外调用报 `E4008` |
| 降级与链接 | 调用降级为对裸 C 符号名的直接调用；链接器按声明的库名生成多库导入（ELF 多个 `DT_NEEDED` 条目，Windows PE 每个 DLL 一个导入描述符），仅放行程序显式声明的符号，不扩大系统库白名单；同一符号绑定到多个不同库时链接报错（`tessc` 自动把库名与符号传给 `tess-link`，无需手工加链接参数） |
| 运行期库查找 | Linux 产物不写 RPATH 与绝对路径，`.so` 由系统加载器按默认搜索路径或 `LD_LIBRARY_PATH` 定位；Windows `.dll` 按系统加载器默认顺序（可执行文件目录、PATH 等）定位；其余合法性交给链接/加载阶段 |
| 平台与库边界 | 仅支持 Linux x86-64 与 Windows x86-64；不宣称支持其他平台 |

注意：不要声明 `printf` 这类变参函数，也不要用 `extern fn` 传递或返回 `String`、结构体、指针或回调；这些不在受支持的 FFI 子集内。第三方库若不位于默认搜索路径，需要放入系统加载器可检索的位置（或配置 `LD_LIBRARY_PATH` / `PATH` 等）。

动态插件与 C ABI 共享库（v0.6.9）同样会把源码中声明的 `extern` 导入透传给链接器（见 12.2 节「导入白名单透传」），因此插件内可直接调用系统库或第三方库符号。

---

## 13. 诊断与排障

### 13.1 错误码分段

| 区间 | 类别 | 示例 |
| --- | --- | --- |
| E1xxx | 词法错误 | E1001 非法字符、E1002 未闭合字符串 |
| E2xxx | 语法错误 | E2001 缺少 `;`、E2002 缺少 `{` |
| E3xxx | 名称解析 / 模块 | E3001 未定义标识符、E3002 私有符号不可见、E3007 循环导入、E3008 别名冲突、E3009 标准库多根歧义 |
| E4xxx | 类型 / 推导 / 后端边界 | E4001 类型不匹配、E4002 参数数量、E4003 推导不唯一、E4006 无此方法、E4008 未支持构造（含在 `unsafe` 块外调用 `extern fn`）、E4009 不可调用、E4020 目标/链接/插件能力边界（含 `--plugin-mode` 预校验与 static 构建命中 dynamic 依赖） |
| E5xxx | 借用 / 可变性 | E5001 借用冲突、E5002 对不可变值赋值、E5003 借用存储/约束不满足 |
| E6xxx | 穷尽性 | E6001 match 未穷尽 |
| E7xxx | 常量求值 | E7001 常量表达式不可求值 |
| E8xxx | lint / 风格 | E8001 命名风格、E8002 未使用变量 |
| E9xxx | FFI / 动态库 | E9001 导出目标非法、E9002 FFI 不安全类型（含 `extern fn` 签名类型非法或带泛型/`where`）、E9009 非法 extern 库名（空、`.`/`..`、含 `/` `\` `:` 或空白）、E9007 插件/`.tlb` 库加载或校验失败（损坏、目标不匹配、缺契约/文件；`plugin-output`/`output` 路径非法、`plugin-dirs` 非字符串数组或空项、`[package] plugins_dir` 非字符串或空串、`[build] copy` 配置/源文件非法或复制失败）、E9008 插件清单缺项或模式不符（含依赖插件 `export` 缺失/非法、依赖环）、E9004 清单语法/未知键（含 `[build]`/`[plugins.*]`/`[build] copy` 未知键与已移除的 `[plugins.*] path`） |
| R1xxx | 运行期错误 | R1001 整数溢出、R1002 越界、R1003 panic |
| R11xx | 动态库运行期 | R1101 加载失败、R1102 符号缺失、R1103 ABI 不符、R1104 插件 panic、R1105 安全策略拒绝 |

### 13.2 人类可读诊断

```text
error[E4001]: type mismatch in function argument
  --> src/main.tess:12:18
   |
12 |     let count = add("3", 4);
   |                      ^^^ expected `Int`, found `String`
   |
help: convert explicitly with `as` or use a numeric literal
```

诊断包含：错误码、稳定消息、1-based 行列区间、期望/实际说明与修复建议（`fixes`）。错误输出按源位置确定性排序。

### 13.3 JSON Lines 诊断

`tessc check --diagnostics=json` 每行一个 JSON 对象：

```json
{"code":"E4001","severity":"error","message":"type mismatch in function argument","span":{"file":"src/main.tess","start":{"line":12,"column":18},"end":{"line":12,"column":23}},"notes":[{"kind":"expected","text":"Int"},{"kind":"found","text":"String"}],"fixes":[{"kind":"replace","span":{"line":12,"column":18,"end":23},"text":"3"}]}
```

固定字段：`code`、`severity`、`message`、`span`、`notes`、`fixes`。`fixes` 为空表示需人工判断修复方式。

AI 工作流建议：

```bash
tessc check --diagnostics=json src/main.tess   # 读取 JSON 诊断并逐条修复
tessc fmt src/main.tess                        # 规范化
tessc test --format=json src/main.tess         # 机读测试结果
```

### 13.4 常见错误与修复

| 现象 | 原因 | 修复 |
| --- | --- | --- |
| `E2001` 缺少 `;` | 语句末尾漏分号（块状语句除外） | 补 `;` |
| `E2002` / 条件相关 | 条件没加括号、缺 `{}` | 写 `if (cond) { ... }` |
| `E4001` 类型不匹配 | `Int` 与 `Float64` 混算、字符串与数值混用 | 显式 `as` 或 `format("{}", x)` |
| `E4003` 推导不唯一 | `[]`、`none`、`Map::new()` 缺少上下文类型 | 加变量类型标注或参数类型标注 |
| `E4006` 无此方法 | 方法名拼错或该类型不支持 | 对照第 7 章方法表 |
| `E4008` 未支持构造 | 使用了当前降级/运行时未支持的语言构造（如 `Map` 键值类型不受支持、unsafe 内建或 `extern fn` 外部函数在 `unsafe` 块外调用） | 调整类型或放进 `unsafe` 块 |
| `E9002` `extern fn` 签名非法 | 参数/返回类型不是 `Int`、`Float64`（返回可为 `Unit`），或声明带泛型、`where` 约束 | 只用受支持的标量签名，去掉泛型与 `where` |
| `E9009` `extern` 库名非法 | `extern "库名"` 中库名为空、为 `.`/`..`，或含 `/`、`\`、`:`、空白 | 写纯库名（如 `user32.dll`、`libm.so.6`），不要带路径或盘符 |
| `E2007` `extern` 声明语法错 | `extern` 后缺 `fn`（`extern "库名"` 后缺 `fn` 同），或 `extern fn` 写了函数体 `{ ... }` | 写成 `extern [ "库名" ] fn name(params) -> Ret;` |
| `E5002` 对不可变值赋值 | 对 `let` 绑定或不可变字段赋值 | 改为 `var` / `var` 字段 |
| `E5001` 借用冲突 | 同一调用同时 `&` 与 `&var` 借用同一值，或活跃借用冲突 | 拆分调用或先复制 |
| `E6001` match 未穷尽 | 未覆盖所有变体且无 `default` | 补齐分支或加 `default` |
| `E3002` 私有符号 | 模块外引用未标 `pub` 的符号 | 给声明加 `pub` |
| `E3007` 循环导入 | 文件相互 `import` | 提取公共模块打破环 |
| `E4020` 能力边界 | 对非宿主目标执行 `run`/`test`/`--lib`/插件桥接、未知目标、`.mir`/`.mb` 输入使用 `--emit-mir`/`--emit-mb`/`--debug`/清单或插件选项、`.mir`/`.mb` 目标与 `--target` 不一致、给 `build` 传 `--link-arg`、`--plugin-mode` 用于 `build`/`run` 之外的子命令、无 `tess.toml` 或清单无 `[plugins.*]`、输入未匹配声明源码/`[lib] root` 且无 `main`、`static` 构建（含 v0.6.22 独立插件库 `--plugin-mode=static`）命中 `export = "dynamic"` 依赖等 | 检查 `--target` 与输入文件 `.target`；`run`/`test` 仅用宿主目标；去掉不支持的选项；独立插件库构建确认输入与清单 `source`/`[lib] root` 匹配（`--plugin-mode` 为 `dynamic` 或 `static`）；依赖插件为动态导出时改用 `--plugin-mode=dynamic` |
| `E9004` 清单未知键 / 语法错 | `[build]`、`[build] copy` 条目或 `[plugins.<别名>]` 使用了未知键（含已移除的 `path` 字段）或拼错键名，或 `tess.toml` 语法/必填项错误 | 删除 `path`，改用 `source` 或 `tlb`；对照 10.4 节：`[build]` 允许 `plugin-mode`/`plugin-output`/`plugin-dirs`/`copy`，`[build] copy` 条目仅允许 `from`/`to`，`[plugins.<别名>]` 允许 `abi`/`source`/`tlb`/`mode`/`sha256`/`output`/`export` |
| `E9007` 插件 / `.tlb` 失败 | `.tlb` 损坏（非法 zip、条目/文件缺失、哈希不符）、`plugin.mb` 目标与所选目标不一致、缺少 `plugin.mb` 或契约文件、插件契约校验失败；`plugin-output`/`output` 为空或绝对路径/含 `..`；`plugin-dirs` 非字符串数组或含空项；`[package] plugins_dir` 非字符串或空串；`[build] copy` 非数组/元素非内联表/缺 `from`/`to`/空串/绝对路径/含 `..` 或盘符/源文件缺失或复制失败；依赖缺失/损坏 | 由源码重新构建 `.tlb`；确认 `--target` 与 `.tlb` 的目标一致；不要把其它目标的 `.tlb` 跨目标引用；把输出目录改为相对清单目录且不含 `..`；`plugin-dirs` 填非空字符串数组；`plugins_dir` 填非空字符串；`[build] copy` 的 `from`/`to` 填非空相对路径（不含 `..` 与盘符）且源文件存在 |
| `E9008` 插件清单缺项 | `[plugins.<别名>]` 缺少当前模式必需项（如 `abi`、`static`/`dynamic` 缺 `source`/`tlb`）、模式不符、依赖插件缺 `export` 或取值非法（仅 `static`/`dynamic`）、插件依赖环 | 按第 12.2 节补齐 `source`/`tlb`/`export` 字段，打破依赖环 |
| 运行期 `R1001` 溢出 | 整数运算溢出 | 检查边界或用更宽类型（如 `Int64` / `UInt64`） |
| 运行期 `R1002` 越界 | 下标越界或负下标 | 先用 `.get(i)` 安全访问，或检查长度 |

### 13.5 常见问题

- **`tessc` 找不到链接器或 runtime**：确认发行包安装完整，或设置 `TESS_LINK`、`TESS_RUNTIME_ARCHIVE`。
- **第三方库加载失败**：确认 `.dll`/`.so` 位于系统加载器默认搜索路径（Windows 可执行文件目录/PATH，Linux 默认库目录/`LD_LIBRARY_PATH`）；Linux 产物不写 RPATH 与绝对路径。
- **`parse_int()` 返回 `none`**：输入含空白或非数字；先 `.trim()` 再解析。
- **`Map::new()` 报推导失败**：为空映射加类型标注 `let m: Map<String, Int> = Map::new();`。
- **`tessc test` 没有运行导入模块的测试**：只有根文件的 `test` 块会被运行，把用例放到被 `tessc test` 选中的文件里。
- **长循环内存上涨**：避免在循环中反复构造并转移逃逸的对象（如把 `std::json` 节点存入长生命周期容器）；详见第 8 章回收边界。
- **`build foo.mir` / `build foo.mb` 报 `E4020`**：可能是选了不支持的选项（`--emit-mir`、`--emit-mb`、`--debug`、清单/插件），或文件头 `.target` 与 `--target`（默认宿主）不一致；按 9.9 节调整选项或用对应目标 `--target`。
- **交叉编译产物无法在本机运行**：交叉产物只能在目标系统运行；`run`/`test` 仅支持宿主目标，需到目标系统执行。
- **插件引用 `.tlb` 报 `E9007`**：确认 `.tlb` 完整、由同一目标构建且与宿主当前 `--target` 一致；不要手工改动归档内条目。
- **插件清单写 `path` 报 `E9004`**：v0.6.7 起已移除 `path` 字段；`dynamic` 模式改在 `[plugins.<别名>]` 中声明 `source` 或 `tlb`，由编译器据此生成或复用 `.tlb` 并重建动态库。
- **`build --plugin-mode=dynamic|static <插件源码>` 报 `E4020`**：确认输入 `.tess` 与清单 `[plugins.<别名>].source` 或 `[lib] root` 匹配、清单声明了 `[plugins.*]`；独立插件库构建不需要 `main`，但未匹配声明的输入仍按普通程序检查 `main`；使用 `static` 且清单存在 `export = "dynamic"` 依赖时改用 `--plugin-mode=dynamic`。
- **找不到 `tessc targets` 子命令**：确认使用 v0.6.4 及以上版本的自举 `tessc`。
- **静态构建命中动态依赖报 `E4020`**：依赖插件声明 `export = "dynamic"`（或 `.tlb` 内嵌此类依赖）时，主体插件须用 `--plugin-mode=dynamic` 编译；static 不会自动切换。
- **动态插件运行期找不到 `.dll`/`.so`**：v0.6.10 起动态库按 `<别名>.<版本>.<扩展名>` 命名（版本取 `[package] version`，缺省 `0.0.0`）；未配置目录时 `build` 写到主程序同目录，配置了 `plugin-output`/`output` 时写到对应目录；依赖插件的动态库默认在 `dist/<别名>/<target>/`。
- **插件报 `undefined symbol`（如 `GetProcessHeap`、`ws2_32.dll` 符号）**：v0.6.9 起插件/共享库构建会透传 `extern` 导入白名单；引用 `.tlb` 时从归档内源码收集，若仍报错请用包含该 `extern` 声明的源码重新打包 `.tlb`。
- **`[build] plugin-dirs` 未搜到外部插件**：确认条目为 `tess.toml` 下相对路径或绝对路径且数组元素非空（否则报 `E9007`）；外部目录按序优先查找同名文件，全部未命中才回退 `[package] plugins_dir` 与项目目录；仅作用于 `[plugins.<别名>]` 的 `source`/`abi`/`tlb`，不影响 `[lib] root`。
- **`[package] plugins_dir` 不生效或报 `E9007`**：确认其为非空字符串（如 `"~/.tailor/plugins/"`），前导 `~` 展开为家目录（Windows 优先 `USERPROFILE`、其它平台优先 `HOME`）；查找顺序为 `[build] plugin-dirs` → `plugins_dir` → 清单目录；仅作用于 `[plugins.<别名>]` 的 `source`/`abi`/`tlb`。
- **`[build] copy` 报 `E9007` 或未复制文件**：确认 `copy` 为内联表数组 `[{ from = "...", to = "..." }]`（不支持 `[[...]]` 或目录/通配符），`from` 相对 `tess.toml` 目录且为存在的普通文件，`to` 为相对输出目录的完整文件路径；两者不得为空、绝对路径、含 `..` 或盘符，否则在产物生成前报 `E9007`（退出码 2）且不产出构建产物；条目内未知键报 `E9004`。
- **旧 `.tlb` 返回 `String` 出现内存异常**：v0.6.18 起跨插件 ABI 导出返回 `String` 统一视为调用方自有，旧 `.tlb` 请用 0.6.18 及以上的 `tessc` 重新构建。

---

## 14. 完整示例程序集

### 14.1 Hello CLI

```tess
fn main() -> Unit {
    print("Hello, Tess!");
    return;
}
```

```bash
tessc run hello.tess
```

### 14.2 参数解析与退出码

```tess
import std::cli;

fn main() -> Result<Unit, Error> {
    let args = cli::args();
    if (args.len() < 2) {
        eprintln("usage: greet <name>");
        return err(Error::new("missing argument"));
    }
    let name = args[1];
    print(format("Hello, {}!", name));
    return ok(());
}
```

```bash
tessc run greet.tess -- Tess    # 输出 Hello, Tess!
```

### 14.3 文件复制（错误传播）

```tess
import std::cli;
import std::fs;

fn main() -> Result<Unit, Error> {
    let args = cli::args();
    if (args.len() != 3) {
        eprintln("usage: copy <src> <dst>");
        return err(Error::new("invalid arguments"));
    }
    let src = args[1];
    let dst = args[2];
    fs::copy(src, dst)?;
    print(format("copied {} -> {}", src, dst));
    return ok(());
}
```

### 14.4 子命令 + 枚举 + match

```tess
import std::cli;
import std::fs;

enum Command {
    Read(String),
    Write(String, String),
    Help,
}

fn parse(args: [String]) -> Result<Command, Error> {
    if (args.len() < 2) {
        return ok(Command::Help);
    }
    let verb = args[1];
    if (verb == "read") {
        if (args.len() != 3) {
            return err(Error::new("read needs a path"));
        }
        return ok(Command::Read(args[2]));
    }
    if (verb == "write") {
        if (args.len() != 4) {
            return err(Error::new("write needs path and content"));
        }
        return ok(Command::Write(args[2], args[3]));
    }
    return ok(Command::Help);
}

fn run(command: Command) -> Result<Unit, Error> {
    match (command) {
        case Read(path) => {
            let text = fs::read_text(path)?;
            print(text);
        }
        case Write(path, content) => {
            fs::write_text(path, content)?;
            print("written");
        }
        case Help => {
            eprintln("usage: tool read <path> | tool write <path> <content>");
        }
    }
    return ok(());
}

fn main() -> Result<Unit, Error> {
    let command = parse(cli::args())?;
    return run(command);
}
```

### 14.5 泛型 + trait + 测试

```tess
trait Summary {
    fn summary(self: &Self) -> String;

    // 默认方法：impl 省略时按具体 Self 实例化
    fn banner(self: &Self) -> String {
        return format("== {} ==", self.summary());
    }
}

struct Report {
    pub title: String,
    pub lines: Int,
}

impl Summary for Report {
    fn summary(self: &Self) -> String {
        return format("{}: {} lines", self.title, self.lines);
    }
}

fn print_all<T: Summary>(items: [T]) -> Unit {
    for (item in items) {
        print(item.summary());
    }
    return;
}

test "summary format" {
    let report = Report { title: "daily", lines: 12 };
    assert(report.summary() == "daily: 12 lines", "summary");
    assert(report.banner() == "== daily: 12 lines ==", "banner");
}
```

```bash
tessc test report.tess
```

### 14.6 借用与 COW

```tess
fn total_length(texts: &[String]) -> Int {
    var total = 0;
    for (text in texts) {
        total += text.len();
    }
    return total;
}

fn main() -> Unit {
    let texts = ["ab", "cde"];
    print(format("{}", total_length(&texts)));
    return;
}
```

### 14.7 数组与方法

```tess
fn main() -> Unit {
    var xs = [3, 1, 2];
    xs.push(4);
    xs.sort();
    let second = xs.get(1);      // Int?
    match (second) {
        case some(v) => {
            print(format("second={}", v));
        }
        case none => {
            print("missing");
        }
    }
    for (x in xs) {
        print(format("{}", x));
    }
    return;
}
```

### 14.8 模块化项目

```text
project/
├── main.tess
└── util/
    └── math.tess
```

```tess
// util/math.tess
pub fn square(x: Int) -> Int {
    return x * x;
}
```

```tess
// main.tess
import "util/math.tess" as math;

fn main() -> Unit {
    print(format("{}", math::square(5)));
    return;
}
```

```bash
tessc check main.tess
tessc fmt main.tess util/math.tess
tessc run main.tess        # 输出 25
```

### 14.9 系统库调用（Linux x86-64）

```tess
extern fn getpid() -> Int;

fn main() -> Unit {
    var pid: Int = 0;
    unsafe {
        pid = getpid();
    };
    print(format("{}", pid > 0));
    return;
}
```

```bash
tessc run pid.tess        # 输出 true（Linux x86-64；Windows 见 12.5 节示例）
```

### 14.10 第三方库调用（Windows / Linux）

在 `extern` 与 `fn` 之间写库名，即可绑定第三方 `.dll`/`.so`（v0.6.2）。

Windows x86-64（`user32.dll`）：

```tess
extern fn GetCurrentProcessId() -> Int;
extern "user32.dll" fn GetDoubleClickTime() -> Int;

fn main() -> Unit {
    var pid: Int = 0;
    var ticks: Int = 0;
    unsafe {
        pid = GetCurrentProcessId();
        ticks = GetDoubleClickTime();
    };
    print(format("{} {}", pid > 0, ticks > 0));
    return;
}
```

```bash
tessc run user32.tess     # 输出 true true（Windows x86-64；需可定位 user32.dll）
```

Linux x86-64（`libm.so.6`）：

```tess
extern fn getpid() -> Int;
extern "libm.so.6" fn cos(x: Float64) -> Float64;

fn main() -> Unit {
    var pid: Int = 0;
    var value: Float64 = 0.0;
    unsafe {
        pid = getpid();
        value = cos(0.0);
    };
    print(format("{} {}", pid > 0, value > 0.9));
    return;
}
```

```bash
tessc run libm.tess       # 输出 true true（Linux x86-64；需可定位 libm.so.6）
```

第三方库需位于系统加载器搜索路径（Windows 可执行文件目录/PATH，Linux 默认库目录/`LD_LIBRARY_PATH`）；Linux 产物不写 RPATH，库名不能带路径（否则报 `E9009`）。

### 14.11 中间表示与 `.mb` 复用构建（v0.6.3 / v0.6.5）

```bash
# 1. 从源码导出 MIR 文本与二进制压缩容器
tessc build --emit-mir --no-link hello.tess    # hello.mir
tessc build --emit-mb --no-link hello.tess     # hello.mb

# 2. 直接用 MIR / .mb 编译（不经过前端）
tessc build hello.mir -o hello_from_mir
tessc build hello.mb  -o hello_from_mb

# 3. 也可以只产出汇编或目标文件
tessc build hello.mb --emit-asm --no-link      # 产出 hello.s
tessc build hello.mb --emit-obj --no-link      # 产出 hello.o / hello.obj
```

- `.mir` 与 `.mb` 解码后的文本严格 1:1 对映，两种输入生成的程序行为一致。
- 文件头的 `.target` 必须与 `--target`（默认宿主）一致，否则 `E4020`；`--emit-mir`/`--emit-mb`/`--debug`/清单/插件选项对 MIR 输入不可用（`E4020`）。
- 容器损坏或 MIR 校验失败时退出码为 `2`，不会留下半成品可执行文件。

### 14.12 交叉编译到另一操作系统（v0.6.4）

```bash
tessc targets                                    # 查看目标三元组与宿主标记
tessc build --target x86_64-pc-windows-msvc -o build/hello.exe hello.tess   # 在 Linux 上编出 Windows 可执行文件
tessc build --target x86_64-unknown-linux-gnu -o build/hello hello.tess     # 在 Windows 上编出 Linux 可执行文件

# 为交叉目标准备 runtime 归档
tessc build-runtime --target x86_64-pc-windows-msvc -o tessrt.lib
tessc build-runtime --target x86_64-unknown-linux-gnu -o libtessrt.a
```

- 交叉产物按目标格式输出：Linux 为 ELF64（`.o`），Windows 为 PE32+ / COFF（`.exe`、`.obj`）。
- `run` / `test` / `build --lib` 与插件桥接仅支持宿主目标；在非宿主目标上使用会报 `E4020`（退出码 `2`）。
- 交叉产物需复制到目标系统上运行验证。

### 14.13 `.tlb` 预构建插件库（v0.6.6 / v0.6.7 / v0.6.21 / v0.6.22 / v0.6.23）

项目布局：

```text
project/
├── tess.toml
├── host.tess
└── math/
    └── src/math.tess
```

首次构建（源码 + 契约）：

```toml
[build]
plugin-mode = "dynamic"

[plugins.math]
abi = "math.tessabi.json"
source = "math/src/math.tess"
```

```bash
tessc build --plugin-mode=dynamic host.tess
# 产出 dist/math/math.tlb、dist/math/math.tessabi.json、dist/math/math.h
# 以及 dist/math/<target>/math.dll（或 .so）
```

单独构建插件库（v0.6.7，无 `main` 也可；v0.6.22 起 `static` 亦可）：

```bash
tessc build --plugin-mode=dynamic math/src/math.tess
# 输入匹配 [plugins.math].source，产出 math/src/math.tlb
tessc build --plugin-mode=static math/src/math.tess
# v0.6.22：同样产出 math/src/math.tlb，与 dynamic 逐字节一致
```

改为只引用预构建 `.tlb`（不再需要 `source` 与 `abi`）：

```toml
[plugins.math]
tlb = "dist/math/math.tlb"
```

```bash
tessc build --plugin-mode=dynamic host.tess   # 由 .tlb 的 plugin.mb 生成动态库，宿主惰性加载
tessc build --plugin-mode=static host.tess    # 解包 .tlb 内全部 .tess 源码，与宿主编成单个可执行文件
```

- `.tlb` 内含 `tlb.json`、`math.tessabi.json`、`math.h`、`plugin.mb` 与 `src/` 下全部源码，是确定性 STORE zip。
- `.tlb` 损坏、目标不匹配或缺文件时报 `E9007`，不落半成品产物。
- v0.6.7 起宿主清单不再接受 `path`（出现报 `E9004`），`dynamic` 只接受 `source` 或 `tlb`；独立构建默认在源文件同目录产出 `<stem>.tlb`，可用 `-o` 指定文件或目录。

依赖插件与外部插件目录（v0.6.10 / v0.6.11 / v0.6.21 / v0.6.22 / v0.6.23）：

```toml
[package]
name = "tess_app"
version = "0.1.0"
plugins_dir = "~/.tailor/plugins/"   # v0.6.22：可选，全局插件目录（前导 ~ 展开为家目录）

[build]
plugin-output = "out/plugins"        # 可选：动态库全局输出目录（相对 tess.toml，禁绝对路径与 ..）
plugin-dirs = ["../shared/plugins"]  # 可选：外部插件目录，按序优先查找
copy = [{ from = "assets/data.txt", to = "data/data.txt" }]  # v0.6.23：可选，构建成功后复制到输出目录

[plugins.math]
source = "plugins/math/src/math.tess"
abi = "dist/math/math.tessabi.json"
output = "out/math"                  # 可选：按插件覆盖输出目录

[plugins.helper]
tlb = "dist/helper/helper.tlb"
export = "static"                    # 作为依赖插件时必填：static | dynamic
```

```bash
tessc build --plugin-mode=dynamic host.tess
# 动态库：out/plugins/math.0.1.0.dll（Windows）或 .so（Linux），版本取 [package] version
# 随后按 copy 清单复制 assets/data.txt -> <输出目录>/data/data.txt
```

- 动态库命名 `<别名>.<版本>.<扩展名>`；输出目录 `[plugins.<别名>] output` > `[build] plugin-output` > `build` 主程序同目录 / `run` 的 `dist/<别名>/<target>/`；包元数据恒在 `dist/` 下。
- `output`/`plugin-output` 须为相对清单目录且不含 `..` 的路径，否则 `E9007`；`plugin-dirs` 须为非空字符串数组，否则 `E9007`；`plugins_dir` 须为非空字符串，否则 `E9007`。
- 外部插件目录查找顺序为 `[build] plugin-dirs`（按声明顺序）→ `[package] plugins_dir` → 清单目录回退；两者条目的前导 `~`（`~`、`~/`、`~\`）展开为家目录（Windows 优先 `USERPROFILE`、其它平台优先 `HOME`）。
- `export = "dynamic"` 的依赖要求主体插件以 `--plugin-mode=dynamic` 编译，`static`（含独立插件库 `--plugin-mode=static`）命中报 `E4020`；依赖缺失/非法 `export`/依赖环报 `E9008`。
- `plugin-dirs`/`plugins_dir` 仅作用于 `[plugins.<别名>]` 的 `source`/`abi`/`tlb`（逐文件先外部目录后回退项目目录），不作用于 `[lib] root`。
- `[build] copy` 条目 `{ from, to }` 须为非空相对路径且不含 `..` 与盘符（否则 `E9007`，条目未知键 `E9004`），仅支持单文件；`build`/`run`/`build --lib`/独立与动态插件库构建成功后复制到各自输出目录，源文件缺失或复制失败报 `E9007`（退出码 2）且不产出构建产物。

---

## 15. 附录：AI 与人类速查

### 15.1 语法规则清单

```text
1. 文件 = 模块；顶层只有 import/const/type/struct/enum/trait/impl/fn/test（`extern [ "库名" ] fn` 为无函数体的顶层函数声明）。
2. 声明以关键字开头；可见性用 pub；方法在 impl 块。
3. 函数签名全量类型；体内局部变量推导；返回显式 return。
4. 语句以 ; 结束；块状语句以 } 结束，不加 ;。
5. 条件一律加括号：if (c) / while (c) / match (v) / for (x in xs)。
6. 块一律用 {}；缩进无语义。
7. 变量：let 不可变 / var 可变；赋值仅对 var。
8. 无隐式转换；数值转换用 as；无 truthiness；条件必须 Bool。
9. 错误用 Result + ?；可空用 T? + match；无异常、无 null。
10. enum 的 match 必须穷尽；模式中裸标识符是绑定。
11. 借用仅限函数参数：&T / &var T；生命周期不外溢。
12. 无宏、无重载、无运算符重载、无继承、无链式比较。
13. 格式化器唯一格式：一行一语句，空格固定。
14. 诊断可 JSON：--diagnostics=json；错误码 E*/R* 稳定。
```

### 15.2 关键字与保留字

```text
关键字（33）：
import pub const type struct enum trait impl fn let var return
if else while for in match case default break continue true false
none some ok err self where test unsafe as

保留类型名：
Unit Bool Int Int8 Int16 Int32 Int64 UInt8 UInt16 UInt32 UInt64
Float32 Float64 Char String Option Result Self Map Json Module Output

上下文标识符（非关键字）：
extern（仅用于顶层 extern [ "库名" ] fn 外部函数声明）
```

### 15.3 tessc 常用命令速查

```bash
# 检查
tessc check hello.tess
tessc check --diagnostics=json src/
tessc check --syntax-only hello.tess

# 编译
tessc build hello.tess
tessc build -o build/app src/main.tess
tessc build --debug -o app app.tess
tessc build --json-errors -o app app.tess
tessc build --emit-mir --no-link hello.tess
tessc build --emit-mb --no-link hello.tess
tessc build --emit-asm --no-link hello.tess
tessc build --emit-obj --no-link hello.tess
tessc build hello.mir -o hello_from_mir
tessc build hello.mb -o hello_from_mb
tessc build --target x86_64-pc-windows-msvc -o hello.exe hello.tess
tessc build --target x86_64-unknown-linux-gnu -o hello hello.tess
tessc targets
tessc build-runtime --target x86_64-unknown-linux-gnu -o libtessrt.a

# 运行
tessc run hello.tess
tessc run app.tess -- --verbose input.txt
tessc run --json-errors app.tess

# 测试 / 格式化 / 文档
tessc test hello.tess
tessc test --format=json tests/
tessc fmt src/
tessc fmt --check src/
tessc doc -o docs/ src/
tessc doc --format=html -o docs/ src/

# 调试
tessc dap app.tess -- arg1

# 共享库 / 插件
tessc check --lib
tessc build --lib -o build/
tessc abi verify build/tess_clib.tessabi.json
tessc build --plugin-mode=dynamic host.tess
tessc build --plugin-mode=dynamic plugins/math/src/math.tess
tessc build --plugin-mode=static plugins/math/src/math.tess   # v0.6.22：独立插件库 static 构建
tessc build --plugin-mode=static host.tess

# 其他
tessc stdlib
tessc stdlib std::fs
tessc --version
```

### 15.4 标准库速查

**预置**：`print` `eprint` `eprintln` `format` `assert` `panic` `dbg` `some` `none` `ok` `err` `Option` `Result` `Error`

**`import std::...` 模块与函数**：

```text
std::cli      args() env(name) exit(code)
std::fs       read_text write_text write_bytes copy exists is_dir mkdir remove list_dir
std::io       read_line stdin stdout stderr write flush
std::process  run spawn poll read write wait close_stdin stdin_read stdout_write
std::path     join basename dirname extension
std::string   byte_slice byte_find byte_at
std::vec      len push set pop get contains slice sort（模块限定形式）
std::map      new insert get remove len keys
std::json     parse stringify
std::dynlib   open close abi_version info has_symbol last_error
```

**String 方法**：`len` `is_empty` `contains` `starts_with` `ends_with` `split` `chars` `trim` `to_upper` `to_lower` `to_string` `parse_int`

**数组方法**：`len` `is_empty` `push` `pop` `get` `set` `contains` `slice` `sort`

**Option 方法**：`is_some` `is_none` `unwrap` `unwrap_or` `ok_or`

**Result 方法**：`is_ok` `is_err` `unwrap` `unwrap_err`

**Map 方法**：`insert` `get` `remove` `len` `keys`

### 15.5 错误码速查

```text
E1xxx 词法      E2xxx 语法      E3xxx 名称解析 / 模块
E4xxx 类型/推导/后端边界        E5xxx 借用/可变性
E6xxx 穷尽性    E7xxx 常量求值  E8xxx lint/风格
E9xxx FFI/动态库（E9004 [build]/[build] copy/[plugins.*] 未知键/语法、E9007 插件/.tlb 失败/路径非法/plugins_dir 非法/copy 配置或源文件非法、E9008 清单缺项/模式不符/export 非法、E9009 extern 库名非法）
R1xxx 运行期    R11xx 动态库运行期
```

### 15.6 AI 使用建议

1. **先读签名**：调用任何函数先看签名（显式类型是 Tess 的接口契约），不要凭其他语言经验猜。
2. **写显式风格**：每条语句分号、条件括号、显式 `return`、显式 `-> Unit`、显式类型标注去歧义。
3. **闭环验证**：每次修改后运行 `tessc check --diagnostics=json <file>` → 修复 → `tessc fmt <file>` → `tessc test <file>` → `tessc run <file>`。
4. **信任诊断**：错误码稳定、span 精确、`fixes` 给出可直接套用的替换；优先按诊断修复而不是猜测。
5. **不要用被禁止的惯性写法**：无 `null`（用 `T?`）、无异常（用 `Result` + `?`）、无重载、无宏、无三元、无隐式转换、无链式比较。
6. **格式化是唯一规范**：AI 生成代码后统一 `tessc fmt`，避免格式差异干扰 diff 与审阅。
7. **注意能力边界**：`Map` 键值类型受限、`std::json` 仅 `parse`/`stringify`、`unsafe` 内建仅在 `unsafe` 块内可用；`extern fn` / `extern "库名" fn` 外部函数调用仅支持 `Int`/`Float64`/`Unit` 签名、须在 `unsafe` 块内调用，库名须为不含路径/`:`/空白的纯库名（非法报 `E9009`）；省略库名时默认 Linux x86-64 `libc.so.6`、Windows x86-64 `kernel32.dll`，写库名可绑定第三方 `.dll`/`.so`（多库导入，运行期由系统加载器定位）；仅支持 Linux x86-64 与 Windows x86-64 两个目标，`--target` 可跨 OS 编译但 `run`/`test`/`--lib`/插件桥接仅宿主；`build` 接受 `.tess`/`.mir`/`.mb` 输入，MIR 输入不支持 `--emit-mir`/`--emit-mb`/`--debug`/清单与插件（`E4020`），且 `.target` 须与 `--target` 一致；插件可打包为 `.tlb` 并以 `tlb = "..."` 引用（损坏/目标不匹配报 `E9007`），v0.6.7 起清单移除 `path`（出现报 `E9004`），`dynamic` 只接受 `source` 或 `tlb`，`build --plugin-mode=dynamic|static <插件源码.tess>` 匹配清单 `source`/`[lib] root` 时仅产出 `<stem>.tlb`（无需 `main`，v0.6.22 起 static 与 dynamic 同构，`--plugin-mode` 仅 `build`/`run` 接受且预校验取值）；动态库命名 `<别名>.<版本>.<扩展名>`，输出目录 `[plugins.<别名>] output` > `[build] plugin-output` > `build` 主程序同目录 / `run` 的 `dist/<别名>/<target>/`（绝对路径/`..` 报 `E9007`），外部插件目录查找顺序 `[build] plugin-dirs`（非空字符串数组，否则 `E9007`）→ `[package] plugins_dir`（非空字符串，否则 `E9007`）→ 清单目录，前导 `~`（`~`/`~/`/`~\`）展开为家目录，`[build] copy = [{ from = "...", to = "..." }]` 在构建成功后按清单复制单文件到输出目录（路径非法/源缺失报 `E9007`，条目未知键 `E9004`，仅单文件且不产出半成品）；插件间依赖用 `export = "static" | "dynamic"` 声明（依赖项缺失/非法/环报 `E9008`，`dynamic` 依赖在 `static` 构建报 `E4020`）；遇到 `E4008` / `E4020` 表示当前版本未支持该构造或能力，需改写方案或使用替代路径。
