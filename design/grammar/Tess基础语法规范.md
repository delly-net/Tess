# Tess 基础语法规范

> 版本：v0.1（设计草案）
> 语言名：**Tess**
> 源文件扩展名：`.tess`
> 定位：为 AI 读写而生的系统级编程语言，用于构建供 AI 使用的 CLI 程序。

---

## 目录

1. [定位与非目标](#1-定位与非目标)
2. [AI-first 设计原则](#2-ai-first-设计原则)
3. [词法](#3-词法)
4. [语法](#4-语法)
5. [类型系统](#5-类型系统)
6. [内存与执行模型](#6-内存与执行模型)
7. [调试与诊断](#7-调试与诊断)
8. [标准库最小集](#8-标准库最小集)
9. [完整示例](#9-完整示例)
10. [设计权衡与被放弃特性](#10-设计权衡与被放弃特性)
11. [实现路线](#11-实现路线)

---

## 1. 定位与非目标

### 1.1 定位

Tess 是一门**面向 AI 作者**的静态类型、编译型编程语言。它的第一评价指标不是「人类写起来是否顺手」，而是：

> AI 在**不依赖项目私有约定**的前提下，以尽可能少的 token **正确阅读**和**正确生成** Tess 代码的成本。

Tess 的主要产品形态是 **CLI 程序**：单文件或小型多文件项目、启动快、可静态链接、错误信息机器可读。典型使用者是 AI Agent：读源码、改逻辑、编译、运行、读结构化错误、再修正。

### 1.2 设计优先级

1. **零歧义**：任何一行代码的语义都能仅凭该行及其所在块的语法确定。
2. **可机械化**：每条规则都能被编译器机械判定，AI 无需「意会」。
3. **运行效率**：AOT 编译为原生机器码，零解释器开销，泛型单态化，无 GC 停顿。
4. **可调试**：编译期诊断与运行期错误都提供结构化数据，而非需要人眼解析的长文本。
5. **可预测**：默认检查溢出、越界、空值缺失，不把错误推迟到运行期。
6. **简短**：在上述约束下尽量少写 token，但「简洁」永远让位于「无歧义」。

### 1.3 非目标

- 不是通用生态语言：不追求庞大标准库、包生态与框架。
- 不服务「人类代码高尔夫」：没有为缩短代码而存在的语法糖。
- 不做动态类型：不存在「先跑起来再补类型」的路径。
- 不追求语法与主流语言相似：相似性会诱导 AI 按旧语言习惯生成错误代码，Tess 只保留**必要且无歧义**的相似部分。

---

## 2. AI-first 设计原则

### 2.1 十条硬规则

| 编号 | 规则 | 对 AI 的价值 |
| --- | --- | --- |
| R1 | 所有代码块用 `{}` 显式界定，**缩进不参与语义** | 换行/缩进错误不会静默改变程序 |
| R2 | 所有声明、控制结构以**关键字**开头 | 每行首 token 即表明行类型 |
| R3 | 语句**强制以 `;` 结束**，禁止自动分号插入（ASI） | 无「换行算不算结束」的歧义 |
| R4 | 所有条件**强制加括号**：`if (cond)`、`while (cond)`、`match (expr)` | 消除条件表达式与块/字面量的边界歧义 |
| R5 | 只有一种写法：**格式化器输出即唯一规范格式** | 同一语义只有一种 token 序列 |
| R6 | 禁止隐式转换、重载、宏、隐式返回、truthiness、空值、异常 | 每个符号只有一种解释 |
| R7 | 函数签名**全量显式类型**；函数体内局部变量**全量推导** | 读接口无需进入函数体，读实现无需重复类型 |
| R8 | 编译器输出**结构化诊断**（错误码 + span + 修复建议，可 JSON） | AI 可直接解析并自我修正 |
| R9 | 标准语法规则总数受控（本规范 ≤ 40 条），关键字 ≤ 40 个 | 语言本体可放进一个上下文窗口 |
| R10 | 单文件即模块；跨文件仅通过显式 `import` 与 `pub` | 无隐式全局状态，阅读范围可控 |

### 2.2 成本模型

AI 的代码成本约等于：

```
成本 ≈ Token 数 × 语法歧义系数 × 上下文依赖度 × 纠错轮数
```

Tess 的取舍：

- **Token 数**：不引入 ASI、不引入缩进敏感、不为省括号牺牲确定性。多出的括号与分号是**一次性固定成本**，而歧义是**每次生成都可能触发的随机成本**。
- **歧义系数**：所有块、条件、声明都有显式边界；同一概念只有一种写法。
- **上下文依赖度**：无宏、无运算符重载、无隐式 trait 解析；类型推导不使用跨模块的隐式返回值。
- **纠错轮数**：诊断信息包含稳定错误码、精确 span、可执行修复建议；运行时 panic 同样输出结构化报告。

### 2.3 面向 AI 的额外约定

- **确定性排序**：格式化器对 import、字段、match 分支不自动重排（保持作者顺序，避免 diff 噪音）；但要求同一作者输出稳定。
- **无注释可读**：语法本身足够显式，注释是补充而非理解前提。
- **命名空间扁平**：模块路径最多两级 `std::fs`、`app::util`；不鼓励深层嵌套。
- **禁止「聪明」代码**：没有一行多语句、没有逗号表达式、没有赋值作为表达式、没有前置/后置自增。

---

## 3. 词法

### 3.1 源文件

- 编码：UTF-8，无 BOM。
- 扩展名：`.tess`。
- 换行：`\n` 或 `\r\n`；编译器内部统一为 `\n`。
- 文件末尾建议保留一个换行，不作强制。

### 3.2 空白与注释

空白字符（空格、制表符、换行）仅用于分隔 token，**不参与语法**（R1）。同一行的 token 之间至少需要一个空白或分隔符。

```tess
// 行注释，到行尾结束

/*
   块注释，可嵌套
   /* 嵌套示例 */
*/

/// 文档注释：紧贴其后的声明，编译进 `tessrc doc`
/// 支持多行连续 `///`
```

- 块注释可嵌套，必须正确闭合。
- 文档注释只允许出现在顶层声明之前。

### 3.3 标识符

```
identifier = (letter | "_") { letter | digit | "_" } ;
letter     = "A".."Z" | "a".."z" ;
digit      = "0".."9" ;
```

- 仅允许 ASCII 字母、数字、下划线；**禁止 Unicode 标识符**（避免同形字与编码歧义）。
- 大小写敏感。
- 约定：类型名、trait 名、枚举变体用 `PascalCase`；函数、变量、字段、模块名用 `snake_case`；常量用 `UPPER_SNAKE_CASE`。命名风格由格式化器检查，属 lint（不阻断编译）。
- 禁止标识符与关键字同名（保留字不可转义复用）。

### 3.4 关键字（完整表，共 33 个）

```text
import   pub      const    type     struct   enum
trait    impl     fn       let      var      return
if       else     while    for      in       match
case     default  break    continue true     false
none     some     ok       err      self     where
test     unsafe   as
```

- 关键字**不可扩展**：没有 `macro`、`operator`、`async` 等保留位；未来新增关键字必须经语言版本升级。
- 内置类型名（`Unit`、`Bool`、`Int`、`Int8`…`Int64`、`UInt8`…`UInt64`、`Float32`、`Float64`、`Char`、`String`）是**保留类型名**，不是关键字；不得用于声明用户类型。
- 内置构造器 `some`、`none`、`ok`、`err` 是关键字级保留字，保证 `Option`/`Result` 只有一种构造写法。
- **导出不是关键字**：动态库导出由 `tess.toml` 的 `[lib.exports]` 与根模块 `pub fn` 声明，不引入 `export` 或任何属性/宏。`extern` 同样**不是关键字**（v0.6.1 起为上下文标识符），仅用于顶层外部函数声明 `extern fn ...;` / `extern "库名" fn ...;`（v0.6.2 起可绑定第三方库），不进入 33 关键字表。

### 3.5 字面量

#### 整数

```text
42           // Int（默认 Int = Int64）
0xFF         // 十六进制
0b1010       // 二进制
0o755        // 八进制
1_000_000    // 下划线可作视觉分隔
```

- 整数字面量的类型由上下文推导；无法唯一确定时默认 `Int`。
- 显式后缀可指定类型：`42u8`、`-7i32`、`0xFFu64`。
- 溢出在编译期报错；运行期溢出默认 panic（见 6.3）。

#### 浮点

```text
3.14         // Float64（默认）
1.0e9
2.5f32       // 显式 Float32
```

- 浮点数必须包含小数点或指数；`1f32` 非法，写 `1.0f32`。

#### 布尔与字符

```text
true
false
'a'          // Char，单引号，恰一个 Unicode 标量值
'\n'         // 转义字符
```

#### 字符串

```text
"hello"
"line\nbreak"
"路径 / path"
r"C:\temp\no_escape"   // 原始字符串，反斜杠不转义，不能包含 "
```

- 字符串是 **UTF-8 不可变字节序列**，类型 `String`。
- 支持转义：`\n` `\r` `\t` `\\` `\"` `\'` `\0` `\u{1F600}`。
- 无字符串插值语法（避免隐式格式化）；拼接用 `+`，格式化用 `format(fmt, args...)`。

#### 集合字面量

```text
[1, 2, 3]            // 数组 [Int]
[]                   // 空数组，类型由上下文推导
[0; 5]               // 长度为 5、元素均为 0 的数组
()                   // Unit 值
```

- Map 无字面量语法，通过 `Map::new()` 与 `map.insert(k, v)` 构造（避免与块语法冲突）。
- 数组元素类型必须一致。

### 3.6 运算符与分隔符

```text
+  -  *  /  %          算术
== != <  <= >  >=      比较（结果 Bool）
&& || !                逻辑（短路）
&  |  ^  ~             位运算（整数）
<< >>                  移位
=  += -= *= /= %=      赋值
->                     返回类型 / match 分支
=>                     match 模式臂
::                     模块/类型路径
.                      字段/方法
?                      错误传播（后缀）
..                     区间（仅 for）
,  ;  :  (  )  [  ]  {  }  _  分隔符
```

- `_` 仅作为 match 通配模式，不可作标识符。
- 无自增/自减、无三元运算符、无逗号表达式。

### 3.7 语句终止

- 除块状语句（`if`/`while`/`for`/`match`/`test`/`impl`/`struct` 等以 `}` 结尾的结构）外，**每条语句必须以 `;` 结束**（R3）。
- 注释与空白不改变终止规则。
- **禁止**把两条语句写在同一行（分号仍是必需，但格式化器强制一行一语句）。

---

## 4. 语法

Tess 文法被设计为 **LL(1) 可解析**（个别构造最多再看一个 token，例如 `Type {` 与 `Type::f(` 的区分）：读到一个 token 即可决定分支，无需回溯。以下为规范 EBNF（`{ x }` 表示 0 次或多次，`[ x ]` 表示可选）。

### 4.1 模块与顶层声明

一个 `.tess` 文件就是一个模块，模块名由文件路径决定（`src/app/util.tess` → `app::util`；`src/main.tess` → 根模块）。**没有模块声明语句。**

```ebnf
program        = { import_decl | top_decl } ;
import_decl    = "import" ( module_path
                          | string_literal "as" ident ) ";" ;
module_path    = ident { "::" ident } ;
top_decl       = [ "pub" ] ( const_decl | type_decl | struct_decl
                           | enum_decl | trait_decl | impl_decl
                           | fn_decl | test_decl | extern_decl ) ;
extern_decl    = "extern" [ string_literal ] "fn" IDENT "(" [ param { "," param } ] ")"
                 "->" type ";" ;
```

- `import std::fs;` 后使用 `fs::copy(...)`（模块名取路径最后一段）。
- 文件引入固定写法：`import "相对路径.tess" as 别名;`。路径相对**引用文件所在目录**，只接受 `/`，必须以 `.tess` 结尾，禁止绝对路径与反斜杠；规范化后相同路径只加载一次，环报 `E3007`。
- 同一模块内符号直接引用；跨模块必须 `import`，且被引符号须 `pub`；别名在文件内唯一（`E3008`），不支持重导出（`E3005`）。
- 非根模块的顶层名使用模块键限定（如 `math::Point`），根模块保留裸名；导入模块的 `test` 不导出、不运行。
- 顶层**不允许** `let`/`var`/任意语句；仅声明。
- `extern fn` 声明外部函数（v0.6.1，`extern` 为上下文标识符）：无函数体、以 `;` 结束；不得泛型或带 `where`；参数与返回仅支持 `Int` / `Float64`（返回可为 `Unit`），否则报 `E9002`。调用必须位于 `unsafe` 块内，否则报 `E4008`；调用降级为对裸 C 符号名的直接调用。v0.6.2 起可在 `extern` 与 `fn` 之间用字符串字面量指定第三方 `.dll`/`.so` 库名（如 `extern "user32.dll" fn ...;`）；库名须非空、非 `.`/`..`、不含 `/`、`\`、`:` 或空白，否则报 `E9009`。省略库名时保持默认平台映射：Linux `libc.so.6`、Windows `kernel32.dll`；链接器按声明的库名生成多库导入（ELF 多个 `DT_NEEDED`、PE 多个导入 DLL 描述符），仅放行显式声明的符号，不扩大运行时白名单。

### 4.2 常量与类型别名

```ebnf
const_decl     = "const" IDENT ":" type "=" expr ";" ;
type_decl      = "type" IDENT "=" type ";" ;
```

```tess
pub const MAX_RETRY: Int = 3;
type Paths = [String];
```

- 常量必须有显式类型与可在编译期求值的初始化表达式。

### 4.3 结构体

```ebnf
struct_decl    = "struct" IDENT [ generics ] "{" { field_decl } "}" ;
field_decl     = [ "pub" ] [ "var" ] IDENT ":" type [ "=" expr ] "," ;
generics       = "<" generic_param { "," generic_param } ">" ;
generic_param  = IDENT [ ":" trait_bound ] ;
```

```tess
pub struct Point {
    pub x: Int,
    pub y: Int,
}

pub struct Config {
    pub var verbose: Bool = false,   // 可变字段必须显式 var
    pub name: String,
}
```

- 字段默认**不可变**；可变字段用 `var` 显式声明，且赋值时绑定的结构体本身必须是 `var`。
- 字段默认**私有**，对外可见需 `pub`。
- 字段之间用逗号分隔，允许尾逗号。
- 无继承、无匿名内嵌结构体。

### 4.4 枚举

```ebnf
enum_decl      = "enum" IDENT [ generics ] "{" { variant } "}" ;
variant        = IDENT [ "(" [ type { "," type } ] ")" ] "," ;
```

```tess
pub enum Token {
    Ident(String),
    Number(Int),
    Plus,
    Minus,
}
```

- 枚举是**带标签的联合**；每个变体可有 0..n 个载荷。
- `match` 对枚举必须**穷尽**（R6 + E6 类错误）。

### 4.5 Trait 与实现

```ebnf
trait_decl     = "trait" IDENT [ generics ] "{" { trait_method } "}" ;
trait_method   = fn_sig | fn_decl ;
test_decl      = "test" STRING block ;
fn_sig         = "fn" IDENT "(" [ self_param { "," param } ] ")" [ "->" type ] ";" ;
impl_decl      = "impl" type_path [ "for" type_path ] "{" { fn_decl } "}" ;
```

```tess
pub trait Show {
    fn show(self: &Self) -> String;

    // 默认方法：impl 可省略，按实现类型静态实例化。
    fn shout(self: &Self) -> String {
        return self.show() + "!";
    }
}

impl Show for Point {
    fn show(self: &Self) -> String {
        return format("({}, {})", self.x, self.y);
    }
}
```

- `impl Type { ... }` 为类型添加固有方法；`impl Trait for Type { ... }` 实现 trait。
- Trait 方法接收者一律显式写为 `self: &Self` 或 `self: Self`。
- 方法调用 `value.method(args)` 依据方法签名自动选择 `self: Self`（按值）、`self: &Self`（只读借用）或 `self: &var Self`（可变借用）；自动借用只发生在方法调用点，生命周期不逃逸（§6.2）。
- `trait` 内带方法体的 `fn` 为默认方法（0.5.89 起）：impl 未提供同名方法时按该 impl 的具体 `Self`（以及 trait 类型实参）实例化默认方法体；impl 显式提供时覆盖默认方法。默认方法体内的局部标注可使用 `Self` 与 trait 类型参数，降级时按实现类型的实参替换。
- 泛型 trait impl（0.5.90 起）：`impl<T> Trait for Type<T>` 与 `impl<T, A> Trait<A> for Type<T>` 均支持。出现在自类型中的 impl 类型参数由接收者绑定，其余（如 `A`）由调用实参/返回类型推断；无法唯一推断时检查期报 `E4003`，降级期报 `E4008` 并失败闭合，不落半成品 MIR。默认方法同样按具体 impl 单态化。
- 无继承、无关联类型、无动态分派（v1 仅静态约束，见 §10）。

### 4.6 函数

```ebnf
fn_decl        = "fn" IDENT [ generics ] "(" [ param { "," param } ] ")"
                 [ "->" type ] [ where_clause ] block ;
param          = IDENT ":" type ;
where_clause   = "where" IDENT ":" trait_bound { "," IDENT ":" trait_bound } ;
trait_bound    = type_path { "+" type_path } ;
block          = "{" { statement } "}" ;
```

```tess
pub fn add(a: Int, b: Int) -> Int {
    return a + b;
}

pub fn max<T: Ord>(a: T, b: T) -> T {
    if (a > b) {
        return a;
    } else {
        return b;
    }
}
```

- **参数类型与返回类型必须显式写出**；`Unit` 返回值必须写 `-> Unit`（不允许省略，保证签名自解释）。
- 无函数重载：同一作用域内函数名唯一。
- 无默认参数、无可变参数、无隐式返回；必须 `return expr;` 或 `return;`。
- `main` 允许两种签名：`fn main() -> Unit` 或 `fn main() -> Result<Unit, Error>`。

### 4.7 语句

```ebnf
statement      = let_stmt | var_stmt | expr_stmt | assign_stmt
               | if_stmt | while_stmt | for_stmt | match_stmt
               | return_stmt | break_stmt | continue_stmt | block ;
let_stmt       = "let" IDENT [ ":" type ] "=" expr ";" ;
var_stmt       = "var" IDENT [ ":" type ] "=" expr ";" ;
expr_stmt      = expr ";" ;
assign_stmt    = assignable assign_op expr ";" ;
assignable     = IDENT { "." IDENT | "[" expr "]" } ;
assign_op      = "=" | "+=" | "-=" | "*=" | "/=" | "%=" ;
return_stmt    = "return" [ expr ] ";" ;
break_stmt     = "break" ";" ;
continue_stmt  = "continue" ";" ;
```

- `let`：不可变绑定；`var`：可变绑定。
- 赋值只能作用于 `var` 绑定或 `var` 字段。
- 同一作用域禁止重复声明；内层作用域允许遮蔽（shadowing）。
- 局部变量**无需类型标注**（全量推导，R7）；标注可读性更高时允许写。

### 4.8 控制流

#### if

```ebnf
if_stmt        = "if" "(" expr ")" block [ "else" ( if_stmt | block ) ] ;
```

```tess
if (retries > MAX_RETRY) {
    print("give up");
} else if (retries == 0) {
    print("first try");
} else {
    retries += 1;
}
```

- 条件必须是 `Bool`，无 truthiness（`if (1)` 为编译错误）。
- `if` 是语句，不是表达式；不接受三元运算符。需要值时先声明 `var` 再在分支内赋值（或使用 `match`）。

#### while

```ebnf
while_stmt     = "while" "(" expr ")" block ;
```

```tess
var i = 0;
while (i < 10) {
    i += 1;
}
```

#### for

```ebnf
for_stmt       = "for" "(" IDENT "in" iterable ")" block ;
iterable       = expr [ ".." expr ] ;
```

```tess
for (name in names) {
    print(name);
}

for (i in 0..10) {        // 左闭右开区间
    print(format("{}", i));
}
```

- 可迭代对象：数组 `[T]`、区间 `Int..Int`、以及实现了 `Iterable<T>` 的类型。
- 循环变量不可变；需要修改请在循环体内新建 `var`。

#### match

```ebnf
match_stmt     = "match" "(" expr ")" "{" { arm } "}" ;
arm            = "case" pattern "=>" block
               | "default" "=>" block ;
pattern        = literal | "_" | "none"
               | ( "some" | "ok" | "err" ) "(" [ pattern { "," pattern } ] ")"
               | IDENT [ "(" [ pattern { "," pattern } ] ")" ] ;
```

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

- 对 `enum`、`Option`、`Result` 必须穷尽，或提供 `default` 臂；编译器做穷尽性检查。
- `case` 后的裸标识符是**绑定模式**（绑定新变量），不是常量比较。比较常量请写字面量或枚举变体。
- 分支之间不需要逗号或分号；块自身即终止。

### 4.9 表达式与优先级

```ebnf
expr           = assignment_expr ;
assignment_expr= logic_or_expr ;
logic_or_expr  = logic_and_expr { "||" logic_and_expr } ;
logic_and_expr = equality_expr { "&&" equality_expr } ;
equality_expr  = compare_expr { ( "==" | "!=" ) compare_expr } ;
compare_expr   = bit_or_expr { ( "<" | "<=" | ">" | ">=" ) bit_or_expr } ;
bit_or_expr    = bit_xor_expr { "|" bit_xor_expr } ;
bit_xor_expr   = bit_and_expr { "^" bit_and_expr } ;
bit_and_expr   = shift_expr { "&" shift_expr } ;
shift_expr     = additive_expr { ( "<<" | ">>" ) additive_expr } ;
additive_expr  = multiplicative_expr { ( "+" | "-" ) multiplicative_expr } ;
multiplicative_expr = cast_expr { ( "*" | "/" | "%" ) cast_expr } ;
cast_expr      = unary_expr { ( "as" | "as!" ) type } ;
unary_expr     = ( "-" | "+" | "!" | "~" | "&" [ "var" ] ) unary_expr
               | postfix_expr ;
postfix_expr   = primary { "." IDENT [ call_args ] | "[" expr "]" | call_args | "?" } ;
call_args      = "(" [ expr { "," expr } ] ")" ;
primary        = literal | "self" | "(" [ expr ] ")" | path_expr
               | "[" [ expr { "," expr } ] "]" | "[" expr ";" expr "]"
               | "none" | ( "some" | "ok" | "err" ) "(" expr ")"
               | struct_literal | lambda ;
literal        = INT_LIT | FLOAT_LIT | STRING | CHAR | "true" | "false" ;
path_expr      = type_path [ "(" [ expr { "," expr } ] ")" ] ;
struct_literal = type_path "{" [ IDENT ":" expr { "," IDENT ":" expr } [ "," ] ] "}" ;
lambda         = "fn" "(" [ param { "," param } ] ")" "->" type block ;
```

优先级从低到高：

| 级别 | 运算符 | 结合性 |
| --- | --- | --- |
| 1 | 后缀：`()` `[]` `.` `?` | 左 |
| 2 | 前缀：`-` `+` `!` `~` `&` `&var` | 右 |
| 3 | `as` | 左 |
| 4 | `*` `/` `%` | 左 |
| 5 | `+` `-` | 左 |
| 6 | `<<` `>>` | 左 |
| 7 | `&` | 左 |
| 8 | `^` | 左 |
| 9 | `\|` | 左 |
| 10 | `<` `<=` `>` `>=` | 左（不可连写） |
| 11 | `==` `!=` | 左（不可连写） |
| 12 | `&&` | 左 |
| 13 | `\|\|` | 左 |

- **比较不可链式**：`a < b < c` 为编译错误，必须写 `(a < b) && (b < c)`。
- `&&`、`||` 短路求值；`&`、`|`、`^` 为按位运算，仅作用于整数。
- 无运算符重载（见 §10）。
- 匿名函数（lambda）**只按值捕获**外部变量（复制或 ARC 增加引用），不允许引用捕获；参数与返回类型必须显式书写。
- `as` 是**唯一**显式数值转换；只允许数值类型之间（含 `Char` 与整数），narrowing 会做范围检查并在越界时 panic；`unsafe` 块内可使用 `as!` 跳过检查（标准库内部使用，普通代码禁用）。

### 4.10 错误传播 `?`

```tess
fn read_config(path: String) -> Result<Config, Error> {
    let text = fs::read_text(path)?;
    return Config::parse(text);
}
```

- `expr?` 仅可用于 `Result<T, E>` 或 `Option<T>`：
  - 对 `Result<T, E>`：成功取 `T`，失败以 `return err(e);` 提前返回；所在函数返回类型必须是 `Result<_, E>`。
  - 对 `Option<T>`：`none` 时提前返回 `none`；所在函数返回类型必须是 `T?`。
- `?` 后不允许再链式调用（必须用括号分组或先绑定变量），保持可读性。

---

## 5. 类型系统

### 5.1 设计目标

- **静态**：所有类型在编译期确定，运行期无类型标签。
- **全量推导**：局部变量、表达式、泛型实参全部自动推导；函数签名与结构体字段显式。
- **无隐式转换**：除整数字面量按上下文定类型外，任何类型转换必须显式 `as` 或构造。
- **代数数据类型**：`struct` + `enum` + `match`，无继承、无 null。

### 5.2 内置类型

| 类型 | 说明 | 大小/语义 |
| --- | --- | --- |
| `Unit` | 空类型，唯一值 `()` | 0 字节 |
| `Bool` | 布尔 | 1 字节，仅 `true`/`false` |
| `Int` | 默认整数，等价 `Int64` | 有符号 64 位 |
| `Int8` `Int16` `Int32` `Int64` | 有符号整数 | 补码 |
| `UInt8` `UInt16` `UInt32` `UInt64` | 无符号整数 | 补码 |
| `Float32` `Float64` | IEEE-754 浮点 | 4/8 字节 |
| `Char` | Unicode 标量值 | 4 字节 |
| `String` | UTF-8 不可变字符串 | 堆缓冲 + ARC，值语义 |
| `[T]` | 动态数组 | 堆缓冲 + ARC，值语义（COW） |
| `[T; N]` | 定长数组 | 内联值 |
| `T?` | `Option<T>` 语法糖 | 等价 `enum Option<T> { Some(T), None }` |
| `Result<T, E>` | 错误结果 | 等价 `enum Result<T, E> { Ok(T), Err(E) }` |
| `fn(A, B) -> C` | 函数值 | 函数指针/闭包 |

### 5.3 类型语法

```ebnf
type           = type_path [ "<" type { "," type } ">" ]
               | "[" type [ ";" INT_LIT ] "]"
               | "&" [ "var" ] type
               | "fn" "(" [ type { "," type } ] ")" "->" type
               | "(" ")" ;
type_path      = IDENT { "::" IDENT } | "Self" ;
```

- `T?` 是 `Option<T>` 的语法糖；`Option`、`Result` 由预置库提供，用户不可重定义。
- 引用 `&T` / `&var T` **只允许作为函数参数类型**，不能作为字段、变量、返回值类型（生命周期不外溢，见 §6.2）。

### 5.4 类型推导

采用 Hindley–Milner 风格的类型推导（算法 W 的工程化变体），叠加以下确定性规则：

1. 字面量：整数默认 `Int`，浮点默认 `Float64`，字符串 `String`，字符 `Char`。
2. 局部 `let`/`var`：由初始化表达式推导；标注类型时以标注为准并检查兼容。
3. 调用：由实参与函数签名推导泛型实参；推导不唯一时报错（E4003），要求显式标注——**绝不猜测**。
4. 运算符：按 §4.9 要求两侧同类型（整数字面量可适配）；不做隐式数值提升。
5. 函数返回值：以声明的返回类型为准；函数体所有 `return` 必须可赋值给该类型。
6. 泛型约束：类型必须满足 `where`/trait 约束；单态化在编译期完成。
7. 空数组、`none` 等无信息表达式：必须由上下文（标注、参数、返回值）给出唯一类型，否则报错。

推导范围：**函数体内全量推导；跨函数只使用显式签名**。因此修改函数体永远不会改变其他模块的类型检查结果。

### 5.5 可变性与赋值

- `let` 绑定不可变；`var` 绑定可变。
- 结构体字段默认不可变，`var` 字段可变。
- 赋值语句只能以 `var` 绑定或 `var` 字段结尾。
- 数组/字符串为值语义：赋值产生逻辑副本（底层 COW，写时复制）。
- 函数参数按值传递（复制或 ARC 增加引用）；需要避免复制时使用 `&T` 借用参数。

### 5.6 泛型

```tess
pub struct Box<T> {
    pub value: T,
}

pub fn identity<T>(value: T) -> T {
    return value;
}

pub fn sum_all<T: Add + Zero>(items: [T]) -> T {
    var total = T::zero();
    for (item in items) {
        total = total + item;
    }
    return total;
}
```

- 泛型参数在函数/类型名后以 `<...>` 声明。
- 约束写在参数列表之后：`fn f<T>(...) -> R where T: Show + Eq { ... }`，或内联 `fn f<T: Show>(...)`；两种写法等价，格式化器统一保留内联写法（若两者都写则报错）。
- 泛型通过**单态化**生成专用代码，运行期无类型擦除、无 vtable（静态分派）。
- `impl` 内的方法可声明方法级类型参数（如 `pub fn echo<T>(self: &Self, item: T) -> T`），编译器按调用实参（必要时结合返回类型上下文）推断实参类型并单态化；`impl<T> Type<T>` 形式的 impl 级泛型自 0.5.88 起支持：impl 类型参数由自类型或实参类型推断，并按具体自类型单态化。
- 泛型 trait impl 自 0.5.90 起支持：`impl<T> Trait for Type<T>` 与 `impl<T, A> Trait<A> for Type<T>`（trait 实参可引用 impl 类型参数）。自类型中的参数由接收者绑定，其余参数由调用实参/返回类型推断；无法唯一推断时报 `E4003`（检查期）或 `E4008`（降级期）。实例方法与 `Type::method` 静态形式共用同一单态化符号规则，默认方法按具体 impl 实例化。

### 5.7 错误处理

- 无异常、无 `throw`、无 `try/catch`。
- 可恢复错误用 `Result<T, E>`；可空值用 `Option<T>`（`T?`）。
- 构造：`ok(value)`、`err(error)`、`some(value)`、`none`。
- 消费：`match` 或 `?`；禁止直接比较 `Result` 与值。
- `Error` 为预置结构体：`Error { code: Int, message: String }`，`Error::new(message: String) -> Error`。
- `main` 返回 `Err` 时，运行期打印结构化错误并以退出码 `1` 结束；返回 `Unit` 时退出码为 `0`。

### 5.8 不可变性小结

| 位置 | 默认 | 可变写法 |
| --- | --- | --- |
| 局部绑定 | 不可变（`let`） | `var` |
| 结构体字段 | 不可变 | `var` 字段 + `var` 绑定 |
| 函数参数 | 不可变 | 通过 `&var T` 借用修改 |
| 全局常量 | 不可变 | 无（`const`） |

---

## 6. 内存与执行模型

### 6.1 值语义与自动引用计数（ARC）

- 所有类型对语言而言都是**值语义**：赋值、传参、返回都产生逻辑副本，不产生可观察的别名。
- 底层优化：
  - `struct`/`enum`/定长数组内联存储（栈或父对象内）。
  - `String`、`[T]` 使用**引用计数 + 写时复制（COW）**；只读共享不复制，写入时若引用计数 > 1 则复制。
  - 编译器通过逃逸分析在栈上分配本可逃逸的对象，减少堆分配与计数操作。
- 无 tracing GC，无 GC 停顿；循环引用通过显式 `Weak<T>`（标准库）打破。

### 6.2 借用（仅限函数参数）

为热路径避免复制，函数可接收借用参数：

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
```

规则：

1. `&T` 只读借用，`&var T` 可变借用。
2. 借用**只能出现在函数参数中**：不能绑定到变量、不能存入结构体/数组、不能作为返回值。
3. 同一实参在一次调用中不能同时被 `&` 与 `&var` 借用。
4. 借用生命周期等于该次函数调用；函数返回后借用失效。
5. 编译器做最小化借用检查（调用点冲突检查），不需要生命周期标注。
6. `&T` / `&var T` 支持**自动解引用**访问字段与方法（如 `self.x`、`self.name()`），该规则仅作用于引用，不产生可存储的别名。
7. 对 `&[T]` 使用 `for` 迭代时，元素按值产出（字符串/数组底层缓冲按 COW 共享）；循环变量因此是可值绑定的普通变量。

该模型把 Rust 借用检查中「最令 AI 困惑」的生命周期标注彻底移除，同时保留了零拷贝传参能力。

### 6.3 安全与未定义行为

- 默认**不产生未定义行为**：
  - 整数溢出：panic（R 类运行期错误），提供 `wrapping_add` 等显式替代。
  - 数组越界：panic。
  - 除零：panic。
  - `as` narrowing 越界：panic。
  - 空值：类型系统层面不存在；`Option` 必须显式解包。
- `unsafe { ... }` 块允许：`as!` 无检查转换、调用外部函数（未来）、访问裸内存（未来）。`unsafe` 必须最小化并有审计标注。
- panic 输出结构化报告（见 §7.4），包含错误码、源位置、调用栈。

### 6.4 编译管线（AOT）

```
源码 .tess
  → 词法分析（Lexer）
  → 语法分析（Parser）→ AST
  → 名称解析（Name Resolution）
  → 类型推导与检查（Type Checker，HM + 单态化）
  → 降级（HIR → MIR）
  → 优化（MIR）
  → 代码生成（自研 x86-64 汇编后端）
  → 目标文件（COFF x64 / ELF64）
  → 链接（自研 `tess-link` + Tess runtime 归档）
```

- 默认输出**单个可执行文件**（Linux x86-64 ELF64、Windows x86-64 PE32+）；`--target` 可选 `x86_64-unknown-linux-gnu` 或 `x86_64-pc-windows-msvc`（缺省宿主），v0.6.4 起两个目标间支持跨 OS 编译（`build`/`build-runtime`/`link`），其他目标报 `E4020`；`run`/`test` 仅接受宿主目标。
- 插件产物（v0.6.6/v0.6.7）：插件编译先产出 `.mb`，再与契约、头文件及入口 `.tess` 模块图中的全部源码打包为 `.tlb`（确定性 STORE zip，含 `tlb.json`；引用其它 `.tlb` 仅记录引用信息）；宿主清单 `[plugins.<别名>]` 使用相对路径字段 `tlb = "...tlb"`（可替代 `source`/`abi`），`path` 字段自 v0.6.7 移除（出现报 `E9004`）；`static` 单文件编译解包 `.tlb` 全部 `.tess` 源码组合编译，`dynamic` 非单文件编译由 `.tlb` 内 `plugin.mb` 生成 `.dll`/`.so`，且 `dynamic` 仅接受 `source` 或 `tlb`；损坏或目标不匹配的 `.tlb` 以 `E9007` 失败闭合。自 v0.6.8 起 static 解包与构建目录创建走运行时原生 `std::fs.mkdir`（`tess_fs_mkdir`），不依赖 `cmd`/`PATH`。v0.6.7 起插件库不要求 `main`：`build --plugin-mode=dynamic <插件源码.tess>` 若输入对应清单 `[plugins.<别名>].source` 或 `[lib] root`，仅在源文件旁（或 `-o`）产出 `<stem>.tlb`；无清单、清单无 `[plugins.*]` 或输入未匹配且无 `main` 时以 `E4020` 失败。
- 共享库与插件链接（v0.6.9）：动态插件与 `build --lib`/共享库链接同可执行文件一样，仅放行源码中显式声明的 `extern [ "库名" ] fn` 符号（经 `--allow-import` 绑定默认平台库或 `--allow-import-from <库名>:<符号>` 绑定命名库）；源码构建从模块图 AST 收集，仅引用 `.tlb` 的动态重建从归档内 `src/*.tess` 打包源码收集；未声明符号仍以 `undefined symbol` 失败闭合。
- 插件产物路径（v0.6.10）：动态插件生成的 `.dll`/`.so` 命名为 `<别名>.<版本>.<扩展名>`（`<版本>` 取 `[package] version`，缺省 `0.0.0`）；`[build] plugin-output`（全局）与 `[plugins.<别名>] output`（按插件覆盖）可在 `tess.toml` 设置输出目录（相对 `tess.toml`，绝对路径或含 `..` 报 `E9007`）；未配置时 `build` 默认与主程序同目录（`-o` 或默认输出路径所在目录），`run` 保持 `dist/<别名>/<target>/`；`.h`/`.tessabi.json`/`.tlb`/`tess_abi.h` 仍写 `dist/`。
- 插件内调用插件（v0.6.11）：`[plugins.<别名>]` 支持 `export = "static" | "dynamic"` 声明依赖插件的编译时导出方式（构建插件库时必填，缺失或非法报 `E9008`）；`static` 将依赖源码合并进当前插件模块图并打包到 `.tlb` 的 `src/deps/<别名>/`，`dynamic` 将依赖 `plugin.mb` 与合约复制到 `deps/<别名>/` 并由动态桥接加载依赖库；`tlb.json` 的 `deps` 数组记录依赖别名、导出方式、哈希与入口，动态桥接辅助汇编存于 `bridge.s`。 自 v0.6.12 起，依赖插件导出方式为 `dynamic` 时，引用它的主体也必须 `dynamic` 编译；static 构建（manifest 声明或 `.tlb` 内嵌的 `dynamic` 依赖）报 `E4020` 拒绝。自 v0.6.13 起，自举端 `tessc` 独立插件库 `.tlb` 构建（`build --plugin-mode=dynamic <插件源码>`）会解析并注册 `[plugins.<别名>]`（`tlb`/`source` + `abi` + `export`）依赖，使插件源码中的 `import plugin::<别名>;` 在构建阶段与 `tessc check` 一致可用（static 依赖源码合并打包、dynamic 依赖嵌入 `plugin.mb`+合约与 `bridge.s`、`deps` 元数据）；自 v0.6.14 起，`[lib] root` 声明的独立插件库 `.tlb` 构建（`build --plugin-mode=dynamic <[lib] root>`）同样解析并注册 `[plugins.<别名>]` 依赖（当前别名取 `[package] name`，跳过自引用条目），`static` 合并/解包依赖源码（含多文件依赖间的相对导入）到 `src/deps/<别名>/`，`dynamic` 嵌入 `deps/<别名>/plugin.mb` + 合约与 `bridge.s`，并生成 `deps` 元数据；自 v0.6.15 起，自举端宿主静态消费 `.tlb`（`plugin-mode = "static"`）同样注册归档内嵌静态依赖（`dist/<别名>/src/deps/<依赖>/` 源码 + `deps/<依赖>/<依赖>.tessabi.json` 合约），`import plugin::<依赖>;` 可解析并计入 `bundled`；自举端宿主动态依赖物化仍未镜像。
- 中间表示输出：`--emit-mir` 写 `<输出stem>.mir`（mir-v1 文本）；v0.6.5 起 `--emit-mb` 写 `<输出stem>.mb`（`TMB1` 头 + LZSS 压缩的二进制容器，与 `.mir` 文本完全 1:1 对映，仅用于减小文件占用）；`build` 同时接受 `.mir` 与 `.mb` 输入（自 v0.6.3/v0.6.5），`.mb` 解码还原精确 `.mir` 文本后复用 `.mir` 构建链路，损坏容器退出码 2 且不落产物。
- 优化级别：`-O0`（调试）、`-O2`（默认发布）。调试信息用 DWARF。
- 目标：中型 CLI 项目前端编译 < 1.5s；二进制启动 < 5ms；运行时性能目标为同功能 Rust 的 1.0–1.2 倍以内。

### 6.5 执行与入口

- 入口为 `main`，两种签名：
  - `fn main() -> Unit`：正常返回退出码 0。
  - `fn main() -> Result<Unit, Error>`：`ok(())` 退出码 0，`err(e)` 打印结构化错误并退出码 1。
- `std::cli::exit(code)` 可显式退出。
- 程序为单线程模型（v1）；并发与线程安全在后续版本以 `std::thread` 引入（见 §10）。

---

### 6.6 动态库与 FFI（v0.3；系统库调用 v0.6.1；第三方库调用 v0.6.2）

- **系统库外部函数（v0.6.1）**：顶层 `extern fn name(params) -> Ret;` 声明调用系统库 C 符号，仅在 `unsafe` 块内可调用；参数/返回限 `Int`（i64）与 `Float64`（返回可 `Unit`）；链接器仅放行程序显式声明的符号导入，不扩大运行时白名单。默认平台映射：Linux `libc.so.6`、Windows `kernel32.dll`；不支持 `String`/指针/结构体/变参/回调签名。
- **第三方库调用（v0.6.2）**：`extern "库名" fn ...;` 把外部符号绑定到指定的第三方 `.dll`（Windows）或 `.so`（Linux），链接器生成对应多库导入（PE 每个库一个导入描述符，ELF 每个库一个 `DT_NEEDED` 条目）；库名非空且不含路径分隔符、`:`、空白，非法报 `E9009`。签名范围同 v0.6.1（仅 `Int` / `Float64`，返回可 `Unit`）。Linux 产物不写 RPATH 与绝对路径，运行时由系统加载器按默认搜索路径（含 `LD_LIBRARY_PATH`）定位 `.so`；Windows 由系统加载器按 exe 同目录/PATH 等默认顺序定位 `.dll`。
- **导出契约**：`tess.toml` 是唯一事实源；`[lib.exports]` 登记根模块 `pub fn`，编译器生成 `tess_abi.h`、`<name>.h` 与 `<name>.tessabi.json`。导出目标必须非泛型、非 `impl` 方法、非 `test`，且签名属于受限 FFI 子集。
- **类型映射**：标量映射为同宽 C 整数/浮点；`&String` → `TessStrView`、`&[T]` → `TessSliceView`、`&Struct` → `const Struct*`；返回 `String`/`[T]` 为不透明句柄；导出统一返回 `TessStatus`，`Result<T, Error>` 的 `ok` 值经 `out_*` 出参。
- **所有权**：输入在包装内复制为 Tess 值；输出句柄由创建它的库持有，并由同库的 `tess_abi_*_release` 释放；ARC 对象不跨库传递。
- **状态码**：`0` 成功、`1` panic、`2` 边界参数非法、`3` 导出函数返回 `err(e)`、`4` 内部错误；`tess_abi_last_error()` 返回错误 JSON，每次调用开始时清空。
- **panic 边界**：每个导出包装安装运行期守卫，panic 转为状态 1；守卫之间的 ARC 清理可能被跳过（泄漏而非悬挂）。
- **运行时隔离**：runtime 由 Tess 实现（`runtime/core/*.tess` + 平台垫片）；dynamic cdylib 各自链接一份 runtime 归档，`runtime.isolation = "per-library"`；static 编入宿主后整程序只链接一份 runtime，插件与宿主共享分配器与 ARC。
- **L2 插件**：宿主在 `tess.toml` 的 `[plugins.<别名>]` 声明 `abi`（有 `tlb` 时可省略）与 `source`（static 必需；dynamic 可自动构建）或 `tlb`（dynamic 引用 `.tlb` 专用库）；`import plugin::<别名>;` 后按普通模块调用，失败经 `Result` 的 `R11xx` 传播。`--plugin-mode=dynamic|static` 选择运行期加载或构建期编入，同一构建不得混用；dynamic 模式不再接受 `path`。

## 7. 调试与诊断

### 7.1 错误码体系

| 区间 | 类别 | 示例 |
| --- | --- | --- |
| E1xxx | 词法错误 | E1001 非法字符、E1002 未闭合字符串 |
| E2xxx | 语法错误 | E2001 缺少 `;`、E2002 缺少 `{` |
| E3xxx | 名称解析 | E3001 未定义标识符、E3002 私有符号不可见 |
| E4xxx | 类型/后端边界 | E4001 类型不匹配、E4003 推导不唯一、E4020 目标/链接器能力不支持 |
| E5xxx | 借用/可变性 | E5001 可变借用冲突、E5002 对不可变值赋值 |
| E6xxx | 穷尽性 | E6001 match 未穷尽 |
| E7xxx | 常量求值 | E7001 常量表达式不可求值 |
| E8xxx | lint/风格 | E8001 命名风格、E8002 未使用变量 |
| E9xxx | FFI / 动态库 | E9001 导出目标非法、E9002 FFI 不安全类型、E9009 非法 extern 库名、E9007 static 源码/契约不符、E9008 构建模式与清单不匹配、E9004 清单语法/未知键（含已移除的 `[plugins.*] path`） |
| R1xxx | 运行期错误 | R1001 整数溢出、R1002 越界、R1003 panic |
| R11xx | 动态库运行期 | R1101 库加载失败、R1102 符号缺失、R1103 ABI 不符、R1104 插件 panic、R1105 安全策略拒绝 |

- 错误码稳定且唯一，文档与诊断信息共用同一编号。
- 链接/工具链错误以退出码 2 结束；`E4020` 表示目标/ABI/链接器能力边界（不支持的目标、缺 runtime 归档、原始 `--link-arg` 等）；`tessrc build --link-object <path>`（可重复）是受支持的额外目标文件入口，例如合并 `tessrc res` 产出的 COFF `.rsrc` 对象。`E4021` 为 ABI 导出签名边界的保留码，当前版本尚未发射。
- R11xx 不自动 panic，经 `Result<_, Error>` 的 `Error.code` 传播；未处理时由 `main` 按既有结构化错误格式输出。
- v0.4 名称解析扩展：`E3002`（私有符号）、`E3005`（文件/标准库导入无法解析、重导出）、`E3007`（循环导入）、`E3008`（别名冲突）、`E3009`（标准库模块多根歧义）、`E3010`（公开声明暴露私有类型）、`E3011`（为其他模块类型实现）。

### 7.2 诊断格式（人类可读）

```text
error[E4001]: type mismatch in function argument
  --> src/main.tess:12:18
   |
12 |     let count = add("3", 4);
   |                      ^^^ expected `Int`, found `String`
   |
help: convert explicitly with `as` or use a numeric literal
   |
12 |     let count = add(3, 4);
   |                      ~
```

### 7.3 诊断格式（机器可读）

`tessrc check --diagnostics=json` 输出 JSON Lines，每行一个诊断：

```json
{"code":"E4001","severity":"error","message":"type mismatch in function argument","span":{"file":"src/main.tess","start":{"line":12,"column":18},"end":{"line":12,"column":23}},"notes":[{"kind":"expected","text":"Int"},{"kind":"found","text":"String"}],"fixes":[{"kind":"replace","span":{"line":12,"column":18,"end":23},"text":"3"}]}
```

- 字段固定：`code`、`severity`、`message`、`span`、`notes`、`fixes`。
- AI 可据此直接定位并应用修复；`fixes` 为空时表示需人工判断。

### 7.4 运行期错误

- panic 输出（默认文本；`--json-errors` 时 JSON）：

```text
panic[R1002]: index out of bounds: index 5, length 3
  --> src/main.tess:8:12
   | let item = items[5];
   |                   ^
stack:
  main at src/main.tess:8
  run  at src/main.tess:3
```

- 发布构建保留符号名（可裁剪）；`-O0` 构建提供完整局部变量 DWARF 信息。

### 7.5 调试能力

| 命令 | 作用 |
| --- | --- |
| `tessrc check` | 仅前端检查（词法/语法/类型/借用），不生成代码 |
| `tessrc build` | AOT 编译为原生可执行文件；`--debug` 生成 DWARF |
| `tessrc run` | 构建并运行；透传程序参数与退出码 |
| `tessrc test` | 编译并运行内建 `test` 块 |
| `tessrc fmt` | 规范格式化；`--check` 仅检查 |
| `tessrc doc` | 从 `///` 生成 HTML/Markdown API 文档 |
| `tessrc dap` | 以 DAP（Debug Adapter Protocol）在 stdio 上提供调试服务 |

- 断点：基于 DWARF 与行表，任何可执行行均可设断点；支持条件断点与单步。
- 内建调试原语：
  - `dbg(expr)`：打印「文件:行 表达式 = 值」并返回原值。
  - `assert(cond, "message")`：失败时 panic[R1003]。
  - `panic("message")`：主动终止。
- 内建测试块：

```tess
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

- `tessrc test` 运行所有 `test` 块；输出 TAP 或 JSON（`--format=json`），便于 AI 解析。

### 7.6 确定性

- 同一源码在同一编译器版本、同一目标平台上产生**确定**的诊断顺序与结果。
- 错误按源码位置排序输出；JSONL 顺序稳定。
- 拒绝产生未定义行为（见 §6.3），使错误可复现、可定位。

---

## 8. 标准库最小集

预置库（prelude）自动导入：`Option`、`Result`、`Error`、`print`、`eprint`、`eprintln`、`format`、`panic`、`dbg`、`assert`。

以下模块需显式 `import`：

| 模块 | 能力 |
| --- | --- |
| `std::cli` | `args() -> [String]`、`env(name: String) -> String?`、`exit(code: Int) -> Unit` |
| `std::io` | `read_line() -> Result<String, Error>`、`stdin()`、`stdout()`、`stderr()`、`write(handle: Int, text: String) -> Result<Unit, Error>`、`flush(handle: Int) -> Result<Unit, Error>` |
| `std::fs` | `read_text(path: String) -> Result<String, Error>`、`write_text(path: String, text: String) -> Result<Unit, Error>`、`write_bytes(path: String, data: [UInt8]) -> Result<Unit, Error>`（按元素低字节写二进制）、`copy(from: String, to: String) -> Result<Unit, Error>`、`exists(path: String) -> Bool`、`is_dir(path: String) -> Bool`、`remove(path: String) -> Result<Unit, Error>`、`list_dir(path: String) -> Result<[String], Error>` |
| `std::process` | `run(program: String, args: [String]) -> Result<Output, Error>`、`Output { code: Int, stdout: String, stderr: String }` |
| `std::string` | `String` 的扩展方法：`len()`、`is_empty()`、`contains()`、`starts_with()`、`ends_with()`、`split()`、`chars()`、`trim()`、`to_upper()`、`to_lower()`、`to_string()`、`parse_int() -> Int?`；模块限定字节函数：`byte_slice(text: String, start: Int, end: Int) -> String`、`byte_find(text: String, needle: String) -> Int`、`byte_at(text: String, index: Int) -> Int` |
| `std::vec` | `[T]` 的扩展方法：`len()`、`push()`、`pop()`、`get()`、`set()`、`slice()`、`contains()`、`sort()` |
| `std::map` | `Map<K, V>`：`new()`、`insert()`、`get() -> V?`、`remove()`、`len()`、`keys()` |
| `std::path` | `join()`、`basename()`、`dirname()`、`extension()` |
| `std::json` | `parse(text: String) -> Result<Json, Error>`、`stringify(value: Json) -> String` |
| `std::dynlib` | `open(path: String) -> Result<Module, Error>`、`close(module: &var Module)`、`abi_version(module: &Module) -> Result<Int, Error>`、`info(module: &Module) -> Result<String, Error>`、`has_symbol(module: &Module, symbol: String) -> Result<Bool, Error>`、`last_error(module: &Module) -> String`；仅检查，不返回裸函数指针 |

设计约束：

- v0.4 标准库文件模块：`import std::<name>;` 在 `<name>` 非内置模块时从显式标准库根加载 `<根>/<name>.tess`。根只来自 `--stdlib-dir <dir>`（可重复、绝对路径，出现即替代 `TESS_STDLIB`）或 `TESS_STDLIB`（`;` 分隔）；0 个命中报 `E3005`，多个根命中报 `E3009`；内置模块（`cli/fs/io/process/path/string/vec/map/json/dynlib`）永远优先。标准库模块的显示路径固定为 `std/<name>.tess`。
- 标准库 API 全部使用显式类型、`Result`/`Option` 错误模型，无隐式转换。
- `std::map` 的 v0.5 实现范围：支持模块限定调用 `map::new`/`insert`/`get`/`remove`/`len`/`keys`、`Map::new()` 与 `m.insert`/`m.get`/`m.remove`/`m.len`/`m.keys` 方法语法，键限 `Int`/`String`、值限 `Int`/`UInt8`/`Bool`/`Float64`/`Char`/`String`；其余组合以 `E4008` 失败闭合。Map 对其字符串键/值持有引用（插入 retain、替换/删除 release），`get` 返回的字符串值拥有引用，`keys()` 返回拥有字符串键的 `[String]`；Map 对象按引用计数回收：直接局部 Map 在复制时 retain，在作用域退出、重新赋值、函数返回、`break`/`continue` 与丢弃 owned 临时值时 release；直接存入结构体字段、`[Map]` 数组元素、用户枚举/`Option`/`Result` 载荷的 Map 由承载它的局部绑定在作用域退出/重赋值/`break`/`continue`/`return` 时释放（结构体字段按绑定快照、枚举载荷按 tag、`[Map]` 缓冲按引用计数）。经两层及以上聚合到达的 Map（struct 套 struct、`struct` 内 `[Map]`、`Option<Option<Map>>`/嵌套 `Result`）自 0.5.93 起同样由承载绑定按叶子快照/tag 释放；`slice()` 返回的 `[Map]` 转移所有权而非借用克隆。结构体与用户枚举对象本体自 0.5.95 起、内置 `Option`/`Result` 对象本体自 0.5.96 起在未逃逸时于作用域退出/重赋值/`break`/`continue` 释放；局部数组 16 字节外壳自 0.5.97 起在未逃逸时释放（先归还缓冲引用再 `tess_free`，新建数组字面量/重复字面量直接接管外壳且不再冗余克隆，传参与容器存储标记逃逸；`Call`/方法结果来源的聚合数组不释放外壳）。按值数组参数的外壳由 callee 在函数落空、`return`（直接返回该参数时转移所有权）与 `?` 早退时释放（自 0.5.98 起）：非 `[String]` 元素先归还缓冲引用再 `tess_free` 外壳，`[String]` 参数只回收外壳；被转发或存入容器的参数标记逃逸，lambda 参数不回收。普通 `[String]` 数组仅回收 16 字节外壳，`elem_kind=1` 的缓冲与元素字符串仍按原口径保留。以直接/重复数组字面量作为 `for` 可迭代对象时，其临时外壳自 0.5.99 起在循环结束、`break`/`continue` 与 `return` 早退时释放（非 `[String]` 先归还缓冲引用再 `tess_free`，`[String]` 只回收外壳；`Call`/方法结果与 `&[T]` 不回收，`?` 早退保持泄漏安全）。调用实参中的直接/重复数组字面量外壳自 0.5.100 起在直接函数/方法调用返回后由调用方释放（非 `[String]` 先归还缓冲引用再 `tess_free`，`[String]` 只回收外壳；聚合体数组按 `emit_agg_array_release` 路径）；绑定变量实参、`&[T]`、`Call`/方法结果与 `CallIndirect` 不释放。数组字面量中的嵌套数组元素外壳自 0.5.101 起由外层缓冲在最后持有者释放时回收（外层缓冲按元素种类 3/4 拥有内层 16 字节外壳，构造/COW 复制/扩容/`slice()` 逐元素克隆内层外壳；内层 `[String]` 只回收外壳，其缓冲与字符串仍按进程生命周期保留）。结构体与用户枚举/内置 `Option`/`Result` 对象本体的直接数组字段/载荷外壳自 0.5.102 起在对象释放前回收（非 `[String]` 先归还缓冲引用再 `tess_free` 外壳，`[String]` 只回收外壳）。由新构造表达式直接写入的一层嵌套结构体字段/枚举载荷的直接数组外壳自 0.5.103 起随根对象释放：结构体根按字段偏移、枚举根按 tag/载荷下标定位嵌套对象，对象值字段读取、字段赋值、`return` 投影与枚举 `match` 将根绑定标记为泄漏安全，借用来源与调用结果不登记，整体重赋值不继承嵌套槽。一层嵌套对象块本身自 0.5.104 起在根对象释放嵌套对象的直接数组外壳后由 `tess_free` 归还：登记范围扩展到所有新构造表达式直接初始化的对象值字段/载荷（不再要求持有直接数组），未读取/赋值/投影/匹配时适用。多层嵌套对象树自 0.5.105 起在任意深度递归登记（扁平槽 + parent 索引），释放时按后序先释放子层，再释放本层直接数组字段/载荷外壳并 `tess_free` 本层对象块；对象值字段读取、字段赋值、`return` 投影与枚举 `match` 仍将根绑定标记为泄漏安全，借用来源与调用结果不登记。整体重赋值自 0.5.106 起在旧绑定未逃逸时释放被替换旧值的嵌套对象树，并为新构造值重新登记嵌套槽（旧绑定 `nested_escaped` 时旧树保守泄漏，控制流体外绑定的分支内重赋值继续路径敏感地保持泄漏安全）。结构体直接字段赋值自 0.5.107 起、嵌套路径字段赋值自 0.5.108 起在旧树未逃逸且右值为新构造表达式时释放被替换字段的嵌套对象子树，并重新登记被替换字段自身槽与新构造值的嵌套槽（借用右值、已逃逸旧树、借用中间父对象、调用结果与控制流体外字段赋值保持泄漏安全）。嵌套对象逃逸标记自 0.5.109 起按槽精确化：对象值字段读取、`&` 字段取址、未替换字段赋值与 `return` 投影仅从归属绑定的槽表移除被别名化的目标槽及其子树（兄弟子树与根对象照常释放），字段读取接收者降级期间暂缓逃逸标记，整棵根路径/下标等无法按字段链表达的逃逸仍将整树标记为泄漏安全，借用右值与调用结果保持泄漏安全。枚举 `match` 载荷绑定自 0.5.110 起按载荷槽精确逃逸：仅从归属绑定槽表移除各分支模式实际绑定的载荷槽及其子树（含嵌套模式链），未绑定兄弟载荷与普通字段槽照常释放，非 place、非枚举 base 或无法解析模式回退整树逃逸。根绑定取址（`&r`/`&var r`）自 0.5.111 起将整棵嵌套对象树标记为泄漏安全（被借出的嵌套对象允许活过根绑定作用域，根对象本体仍释放；字段路径取址保持按槽精确）。Option/Result 载荷提取（`?`/`unwrap`/`unwrap_err`）自 0.5.112 起按载荷槽精确逃逸：仅从归属绑定槽表移除被提取载荷槽及其子树（字段路径接收者降级期间暂缓逃逸标记），枚举根块、外层结构体根与兄弟槽照常释放，无法解析的 place 或非 Option/Result 编码回退保守逃逸。函数/方法/枚举构造调用实参与对象返回值方法接收者中的嵌套对象字段投影自 0.5.113 起按槽精确逃逸：仅移除被传递/别名化字段槽及其子树，根对象、父对象与兄弟槽照常释放；根实参、携带 Map 的字段类型与无法解析类型回退整根泄漏安全。容器/聚合写入来源（数组字面量、重复数组、结构体字面量字段/默认值、数组元素赋值与 `push`/`set`、结构体字段赋值右值）中的嵌套对象字段投影自 0.5.114 起按槽精确逃逸：仅移除被写入字段槽及其子树，根对象、父对象与兄弟槽照常释放；标量字段投影无需逃逸，根路径、携带 Map/数组的字段类型与无法解析类型回退整根泄漏安全。未替换嵌套字段写入（右值为非新构造表达式）在目标字段为不携带 Map 的对象值时自 0.5.115 起仅从归属绑定槽表移除目标字段槽及其子树（旧子树泄漏安全），赋值目标根对象、父对象与兄弟槽照常释放；携带 Map 的目标字段类型与非对象目标保持整根逃逸回退。复制型非标量字段投影（`String` 句柄与函数指针）在调用实参、方法实参与容器/聚合写入中自 0.5.116 起无需逃逸，根对象、父对象与兄弟槽照常释放；携带 `Map` 的字段投影（直接 `Map`/`[Map]`、携带 Map 的嵌套对象与 `Option`/`Result`/用户枚举字段，含嵌套字段路径）自 0.5.117 起仅按字段路径前缀将匹配的 Map 快照槽（及对象值对应的嵌套槽子树）标记泄漏安全，根对象、兄弟槽与非匹配快照照常释放（数组字段投影、根路径与无法解析类型保持整根逃逸回退）。泛型调用（泛型自由函数、泛型关联方法与 impl 级泛型关联调用）的实参自 0.5.118 起执行与普通调用及自举端相同的逃逸标记，泛型被调用方返回或转存的实参别名不再被提前释放，精确字段投影下根对象与兄弟槽仍照常释放。经字段/下标投影读取的数组值在 `return` 时自 0.5.119 起按值克隆 16 字节外壳（`tess_array_clone`），本地根对象/嵌套对象与兄弟数组外壳照常释放（直接局部/参数数组返回继续转移外壳）。经 `Option`/`Result` 的 `unwrap`/`unwrap_err` 提取的数组值在 `return` 时自 0.5.120 起按值克隆 16 字节外壳（`tess_array_clone`），本地 `Option`/`Result` 对象块与直接数组载荷外壳照常释放（直接局部/参数数组返回继续转移外壳，携带 `Map` 的值保持既有克隆路径）。直接函数/方法调用返回的数组自 0.5.121 起由调用方拥有新的 16 字节外壳与缓冲引用，绑定与重赋值直接接管外壳并在作用域退出/重赋值/`break`/`continue`/`return` 转移/`for` 迭代结束/调用实参返回后释放（`[String]` 只回收外壳；`unwrap`/`unwrap_err` 载荷提取与本地函数指针间接调用保持保守克隆/泄漏路径）。lambda 的数组值参数自 0.5.122 起与普通函数一致按值克隆并登记所有权，本地函数指针间接调用（`CallIndirect`）返回的数组自 0.5.122 起由调用方接管 16 字节外壳与缓冲引用，绑定、`for` 迭代与调用实参临时外壳在相应退出/返回路径释放（`[String]` 只回收外壳）。自 0.5.123 起，非 `Option`/`Result` 接收者的零参 `unwrap`/`unwrap_err` 方法调用按普通用户方法返回调用方自有新外壳；临时构造的 `some`/`ok`/`err` 接收者及 `?` 临时操作数提取数组载荷时由绑定接管载荷外壳，本地绑定、字段投影与调用结果接收者的 `Option`/`Result` 载荷提取保持保守克隆路径（源载荷外壳仍由接收者释放）；自 0.5.124 起这些载荷提取以及非临时操作数的 `?` 在绑定时产生的克隆 16 字节外壳由绑定在作用域退出与重赋值时回收。自 0.5.125 起，表达式语句丢弃的自有数组临时值（直接/重复/括号数组字面量、`Call` 与方法结果、临时构造 `Option`/`Result` 载荷提取与临时 `?`）在语句结束时立即回收其 16 字节外壳与缓冲引用（`[String]` 只回收外壳，`[Map]`/聚合数组沿用既有 buffer/walk 顺序，嵌套数组随外层缓冲回收内层外壳）；本地绑定/字段/下标读取与非临时 `Option`/`Result` 载荷提取语句保持借用不释放。自 0.5.126 起，表达式语句丢弃的新构造结构体/枚举对象临时值（结构体字面量、`none`/枚举单元变体、`some`/`ok`/`err` 与 `Type::Variant(...)` 构造）立即释放携带的 `Map` 快照、新构造嵌套对象树与直接数组字段/载荷外壳，并 `tess_free` 对象块本身；普通函数/方法返回对象、字段/下标投影与外层临时 `?` 枚举块保持泄漏安全。自 0.5.127 起，表达式语句丢弃的由临时 `Option`/`Result` 构造（`some`/`ok`/`err` 或枚举变体）经 `unwrap`/`unwrap_err` 或 `?` 提取的对象载荷立即释放其携带的 `Map` 快照、新构造嵌套对象树与直接数组字段/载荷外壳，并 `tess_free` 载荷对象块本身；外层临时枚举块、非临时接收者与普通函数/方法返回对象保持泄漏安全。自 0.5.128 起，同一语句层路径在载荷清理之后同时 `tess_free` 外层临时 `Option`/`Result` 枚举块（`?` 错误路径在早退分支把枚举值转移返回，不释放）；非临时接收者、字段/下标投影与普通函数/方法返回对象保持泄漏安全。自 0.5.129 起，同一语句层路径在载荷为 `Map` 时于 `tess_free` 外层临时枚举块之前按引用计数 release 构造器持有的 Map 引用（借用来源在构造时已 retain，仍可继续使用；非临时接收者与同名用户方法保持泄漏安全）。自 0.5.130 起，从 fresh 临时 `Option`/`Result` 构造经 `unwrap`/`unwrap_err` 或 `?` 提取的 `Map` 载荷在 `let` 绑定、重赋值、`return` 与聚合字段存储中由新所有者接管构造器的单次引用（不再额外 retain），并按单次引用释放；非 fresh 接收者、本地 `Option` 绑定、字段/下标投影、普通函数/方法返回与同名用户方法保持借用/保守 retain。仍按进程生命周期保留：自引用/递归类型环中的 Map、非新构造或已逃逸嵌套对象中的数组外壳、普通函数/方法返回对象与 `std::json` 节点。0.5.131 起调用实参中的自有临时 `Map`（`Map::new()`、函数/方法返回 `Map`、fresh 临时 `Option`/`Result` 载荷提取等）在直接/间接/泛型/方法调用返回后由调用方 `tess_map_release` 释放，借用来源不释放；被调用方按借用参数处理并在返回或存储时 retain/clone。自 0.5.132 起，内置 `Map` 方法（`insert`/`get`/`remove`/`len`/`keys`）调用中的 owned 临时接收者（返回 `Map` 的调用、fresh 临时 `Option`/`Result` 载荷提取等）在方法返回后按引用计数 release，借用本地/路径/字段投影不释放。自 0.5.133 起，链式内置 `Map` 方法接收者若为 fresh 临时 `Option`/`Result` 构造器载荷提取，在 Map 载荷引用 release 后一并 `tess_free` 外层临时枚举块（`?` 错误路径与借用/本地接收者保持泄漏安全）。自 0.5.134 起，用户定义实例方法返回的 `Map` 视为调用方拥有的新引用（返回路径转移或 retain 一次），丢弃表达式语句、内置 `Map` 方法临时接收者、调用实参、绑定、重赋值与返回均按单次引用精确回收；借用本地/字段与同名 `Option`/`Result` 非 fresh 载荷提取保持泄漏安全。自 0.5.135 起，丢弃表达式语句之外的 fresh 临时 `Option`/`Result` 构造器载荷提取（零参 `unwrap`/`unwrap_err` 或 `?` 正常路径）在载荷字提取后一并 `tess_free` 外层临时枚举块；丢弃表达式语句与链式接收者沿用既有捕获路径，`?` 错误路径不释放。自 0.5.136 起，只读且返回标量的内置数组方法（`len`/`is_empty`/`contains`）在方法返回后释放调用方拥有的临时数组接收者（fresh 数组字面量/重复字面量、直接调用/方法返回、fresh 临时 `Option`/`Result` 载荷提取）的 16 字节外壳与缓冲引用（`[String]` 只回收外壳，聚合数组走 `emit_agg_array_release`，嵌套数组由缓冲元素种类回收内层外壳）；借用本地/路径/字段/下标投影与非 fresh 接收者保持由原绑定持有。自 0.5.137 起，可变与返回结果的内置数组方法（`push`/`set`/`pop`/`sort`/`slice`）在方法返回后同样释放调用方拥有的临时数组接收者（范围同 0.5.136）的 16 字节外壳与缓冲引用（`[String]` 只回收外壳，聚合数组走 `emit_agg_array_release`，嵌套数组由缓冲元素种类回收内层外壳；`pop` 载荷已从缓冲移出、`slice` 结果独立复制并 retain 元素、`push`/`set`/`sort` 返回 `Unit`，结果不别名接收者；`std::vec` 模块限定调用同口径）；自 0.5.138 起，内置数组 `get` 在元素为标量、`String` 或函数指针时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）的 16 字节外壳与缓冲引用（`Option` 载荷为值拷贝或字符串句柄，`[String]` 仍只回收外壳）；嵌套数组、`Map` 与携带 `Map` 的聚合元素因载荷可能别名缓冲释放的外层/内层外壳或映射而不纳入，借用本地/路径/字段/下标投影与非 fresh 接收者保持由原绑定持有。自 0.5.139 起，内置数组 `get` 在元素为不携带 `Map` 叶子的普通结构体/枚举对象值时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）的 16 字节外壳与缓冲引用（缓冲 `elem_kind = 0` 只释放缓冲与外壳、不遍历释放元素对象，`Option` 载荷指针保持有效）；携带 `Map` 的聚合元素、嵌套数组与 `Map` 元素保持不释放。自 0.5.140 起，内置数组 `get` 在元素为 `Map<K, V>` 时同样释放调用方拥有的临时数组接收者（范围同 0.5.136），命中路径在创建 `Option` 载荷前先 `tess_map_retain` 提取的 Map，缓冲释放元素引用后载荷保持有效；嵌套数组与携带 `Map` 的聚合元素保持不释放。自 0.5.141 起，内置数组 `get` 在元素为携带 `Map` 叶子的结构体/枚举聚合值时同样释放调用方拥有的临时数组接收者（范围同 0.5.136），命中路径在释放接收者前先保留提取载荷携带的 `Map` 与数组引用，缓冲释放元素叶子后载荷保持有效；嵌套数组保持不释放。自 0.5.142 起，内置数组 `get` 在元素为嵌套数组值时同样释放调用方拥有的临时数组接收者（范围同 0.5.136），命中路径在释放接收者前先克隆提取的内层外壳（`tess_array_clone` 共享内层缓冲），缓冲回收元素外壳后载荷仍保有自己的外壳与内层缓冲引用；`unwrap`/`unwrap_err` 提取 fresh 数组接收者内置 `get` 的数组载荷时由绑定直接接管该克隆外壳，借用本地/路径/字段/下标投影与非 fresh 接收者保持不释放。自 0.5.143 起，内置数组 `get` 在元素为不透明 `Json` 句柄时同样释放调用方拥有的临时数组接收者（范围同 0.5.136）：`Json` 节点与解码字符串按进程生命周期保留，`[Json]` 缓冲 `elem_kind = 0` 释放时只归还缓冲引用并回收 16 字节外壳、不遍历或释放元素句柄，`get` 提取的 `Json` 句柄值拷贝在接收者释放后保持有效；借用本地/路径/字段/下标投影与非 fresh 接收者保持不释放。自 0.5.144 起，嵌套数组字面量/`push`/`set`/结构体字段中拥有新外壳的元素（直接调用/方法结果与 fresh 临时 `Option`/`Result` 载荷提取）把 16 字节内层外壳直接转移进外层缓冲（`elem_kind = 3/4`，外层缓冲最后持有者释放内层外壳并归还内层缓冲引用），不再克隆后泄漏原临时外壳与缓冲引用；借用元素读取与投影仍克隆，重复数组沿用既有转移口径。直接 `Map::new().len()`/`map::new().len()` 自 0.5.145 起将未约束的键/值类型默认推断为 `Int`（`Map<Int, Int>`）并在方法返回后释放临时 Map 接收者；未被 `len` 约束的未标注绑定（如 `let m = Map::new()`）与无约束调用仍报 `E4003`。普通函数/方法返回新构造对象本体自 0.5.146 起按保守同模块证明回收：非泛型函数与具体 `impl` 方法所有显式 `return` 均为新构造对象、已证明新返回的转发调用或 `self` 方法调用且函数体无 `?`/unsafe 阻断时，返回对象由调用方拥有（丢弃调用释放对象块，绑定在作用域退出释放）；可能返回别名或未能证明的调用保持泄漏安全。含 `?` 的函数/方法自 0.5.147 起在 `?` 操作数本身可保守证明为 fresh（`some`/`ok`/`err`/`none`、枚举构造器、已证明 fresh 的函数/方法/`self` 调用或括号形式）时不再被阻断：错误路径返回该 fresh 枚举根块并转移所有权给调用方，调用方回收其枚举根块；`?` 操作数为本地绑定、字段/下标投影或未证明调用时继续阻断证明并保持泄漏安全。 fresh 临时 `Option`/`Result` 构造器经零参 `unwrap`/`unwrap_err` 或 `?` 提取对象本体载荷（提取结果与载荷类型一致且为对象值）自 0.5.148 起在绑定、重赋值、嵌套对象槽与返回等非丢弃上下文由调用方/绑定拥有：作用域退出或重赋值释放载荷对象块及其嵌套对象、数组外壳与 Map 快照；返回此类载荷提取且载荷实参为 fresh 对象的同模块函数/方法纳入新鲜返回证明，借用载荷、非 fresh 接收者与未证明调用保持泄漏安全。省略的 trait 默认方法自 0.5.149 起按具体 `impl`（`Type::method` 键）纳入同一新鲜返回不动点证明：返回新构造对象或已证明 fresh 调用的默认方法将所有权转移给调用方，可能返回别名或未能证明的默认方法保持泄漏安全。泛型自由函数与方法级泛型方法自 0.5.150 起纳入同一新鲜返回证明：返回新构造对象或已证明 fresh 调用的调用将所有权转移给调用方；impl 级泛型块、返回别名或未能证明的泛型调用保持泄漏安全。0.5.151 起，impl 级泛型块方法（`impl<T> Box<T>`）按基础类型名（`Box::method`）纳入同一新鲜返回证明：已证明的静态与实例方法将所有权转移给调用方；返回别名、未能证明的方法与具体 `impl` 覆盖（保持优先级）仍按泄漏安全边界处理。0.5.153 起，由已证明 fresh 表达式初始化的本地 `let` 绑定直接返回（`return b;`）以及接收者类型已知（参数、显式标注局部、结构体字面量或路径拷贝）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；重赋值/遮蔽的本地绑定、未证明方法与未知接收者类型仍按泄漏安全边界处理。0.5.154 起，接收者为字段投影（`self.field`、已知类型本地/参数的 `local.field`、链式字段及经 `let` 字段投影推导的本地接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知字段、泛型类型参数字段、未证明方法与返回别名仍按泄漏安全边界处理。0.5.155 起，接收者为下标投影（`xs[i]`、嵌套下标、字段数组、数组字面量/重复数组及经 `let x = xs[i];` 推导的本地接收者）以及声明返回类型已知的函数/方法调用结果（`make().method()`、`h.inner().method()`、`Type::make().method()`、`GWrap::make().method()` 及经 `let x = call();` 推导的本地接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知返回类型、泛型类型参数、未知字段/下标、未证明方法与返回别名仍按泄漏安全边界处理。0.5.156 起，接收者为载荷提取结果（fresh 临时 `Option`/`Result` 构造器载荷表达式上的零参 `unwrap`/`unwrap_err`、括号与链式字段/下标投影，或来自参数、标注/推导本地（含 `let o = some(payload);`）、字段与调用结果的已知类型 `Option`/`Result` 接收者）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知载荷类型、泛型类型参数、非 `Option`/`Result` 接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.157 起，接收者为 `for` 循环变量（数组迭代由迭代表达式的已知接收者类型绑定元素类型）与 `match` 模式绑定（`Option`/`Result` 的 `some`/`ok`/`err` 载荷与声明非泛型枚举变体载荷）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知或冲突的绑定类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.158 起，接收者为 `Option` 语法糖类型标注（参数、标注局部、字段与嵌套语法糖的 `T?` 规范化为 `Option<T>`）载荷提取结果，以及声明非泛型枚举变体构造调用（`Enum::Variant(...)` 直接作为 `match` scrutinee 或经 `let` 推导本地）模式绑定的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未证明方法与返回别名仍按泄漏安全边界处理。0.5.159 起，接收者为 `?` 载荷提取结果（fresh `some`/`ok` 构造器、已证明 fresh 函数调用与嵌套 `?`，含经 `let` 推导本地）以及一元引用表达式（`&param`、`&local`、`&field`、`&self.field` 与链式字段借用）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非 fresh `?` 操作数、未证明方法与返回别名仍按泄漏安全边界处理。0.5.160 起，接收者为声明非泛型枚举单元变体路径（`Wrap::Empty`，直接、经 `let` 推导/标注本地或数组元素）以及经 `Self` 解析类型的接收者（`-> Self` 方法返回链、`Self` 类型参数、`Self` 标注本地，枚举 impl 的 `Self` 解析为枚举类型）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；泛型枚举、载荷变体路径、未知变体、未证明方法与返回别名仍按泄漏安全边界处理。0.5.161 起，接收者为经泛型实参替换解析类型的类型（泛型结构体字段投影与泛型方法 `-> T` 返回类型，以及泛型枚举 `match` 模式载荷绑定）以及经类型别名展开解析类型的接收者（参数、标注/推导本地、字段、数组元素、泛型实例与 `Result` 载荷）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知类型实参、未证明方法与返回别名仍按泄漏安全边界处理。0.5.162 起，接收者类型来自内置数组方法返回（`get`/`pop` 返回 `Option<T>`、`slice` 返回 `[T]`，含 `std::vec` 模块限定调用）、来自声明泛型枚举变体构造调用（`Opt::Full(x)` 推断为 `Opt<Inner>`，含直接 `match` scrutinee、`let` 推导本地与数组元素）以及来自按调用实参接收者类型推断的方法级泛型实参（`x.boxed(y)` / `Inner::make_box(y)` 返回 `Box<Inner>`）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知元素/实参类型、复合泛型载荷、未证明方法与返回别名仍按泄漏安全边界处理。0.5.163 起，接收者类型来自按实参接收者类型推断的泛型自由函数返回类型（`wrap(x)` 返回 `Box<Inner>`、`pair_of(a, b)` 返回 `Pair<Inner, Inner>`）、来自按字段初始化表达式接收者类型推断的泛型结构体字面量实例化（`Box { value: x }` 推断为 `Box<Inner>`，跳过具体类型字段）以及来自按实参接收者类型推断的 impl 级泛型块静态方法调用返回类型（`Box::wrap(x)` / `Pair::make(a, b)` 返回 `Box<Inner>` / `Pair<Inner, Inner>`，含 `-> Self` 返回）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；复合泛型参数、未知实参类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.164 起，接收者类型来自复合泛型参数位置（`Box<T>`、`Option<T>` 按实参接收者类型推断，如 `wrap_boxed(Box { value: x })` 返回 `Holder<Inner>`）的泛型自由函数与方法级泛型方法、来自复合泛型参数模式的 impl 级泛型块静态方法与泛型结构体字面量字段（`Box::wrap_holder(Box { value: x })` / `Wrapped { inner: Box { value: x } }`）以及来自 impl 级泛型块内声明的方法级泛型方法（`b.boxed(y)` 返回 `Box<Inner>`、`b.paired(y)` / `Box::make_pair(b, y)` 返回 `Holder<Inner, Inner>`）的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知或不匹配实参类型、未证明方法与返回别名仍按泄漏安全边界处理。0.5.165 起，泛型枚举变体构造调用的复合泛型载荷模式（`Box<T>`、`Option<T>`、`[T]`，如 `Wrapped::Full(Box { value: x })` 推断为 `Wrapped<Inner>`、`WrapOpt::SomeOpt(some(x))` 推断为 `WrapOpt<Inner>`）与函数指针（函数指针参数、lambda 局部变量与返回函数指针的调用结果，以 `fn()->Ret` 拼写）调用返回类型可解析，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未知实参类型、冲突/不匹配模式、未证明方法与返回别名仍按泄漏安全边界处理；同时补充 Map 传递/返回/聚合存储逃逸与别名边界夹具核验（函数/方法返回 Map、结构体/`[Map]`/`Option<Map>` 聚合存储、字段别名与替换、借用参数别名返回），可回收路径 1M 循环保持 128 MiB 上限。0.5.166 起，泛型实例化中的复合类型实参（`T?` 语法糖、`[T]` 数组与 `fn(...) -> T` 函数指针拼写）按其接收者拼写规范化（`Box<Inner?>` 规范化为 `Box<Option<Inner>>`、`Box<[Inner]>` 保持为 `Box<[Inner]>`），内置 `String` 方法返回类型（`len`/谓词/`split`/`chars`/变换/`parse_int`）与内置数组/`std::vec` 标量谓词方法（`len`/`is_empty`/`contains`）接入泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非字符串/非数组接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.167 起，内置 `Option`/`Result` 布尔谓词方法（`is_some`/`is_none`/`is_ok`/`is_err` → `Bool`）、原始标量 `to_string()`（整数/浮点/`Bool`/`Char` → `String`）、内置 `Map<K, V>` 方法返回类型（`get` → `Option<V>`、`keys` → `[K]`、`len` → `Int`）与 `std::string` 模块限定调用返回类型（`byte_slice` → `String`、`byte_find`/`byte_at` → `Int`）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.168 起，一元运算符接收者（`!` → `Bool`、`-`/`+`/`~` 保持操作数类型）、二元运算符接收者（比较/逻辑 → `Bool`；算术/位运算/字符串拼接取左操作数类型，未知时回退右操作数）与类型转换/字面量接收者（`x as T` → `T`、字符串/字符/布尔字面量）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；未证明方法与返回别名仍按泄漏安全边界处理。0.5.169 起，模块限定调用返回类型 `std::map`（`get` → `Option<V>`、`keys` → `[K]`、`len` → `Int`，首参 `Map<K, V>`）、`std::path`（`join`/`basename`/`dirname` → `String`、`extension` → `Option<String>`，首参字符串接收者）、`std::cli`（`args` → `[String]`、`env` → `Option<String>`，`env` 首参字符串接收者）、`std::fs`（`exists`/`is_dir` → `Bool`、`read_text` → `Result<String,Error>`、`list_dir` → `Result<[String],Error>`、`write_text`/`write_bytes`/`copy`/`remove` → `Result<Unit,Error>`，首参字符串接收者）与 `std::io`（`read_line` → `Result<String,Error>`、`stdin`/`stdout`/`stderr` → `Result<Int,Error>`、`write`/`flush` → `Result<Unit,Error>`）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.170 起，模块限定调用返回类型 `std::process`（`run` → `Result<Output,Error>`、`spawn`/`stdout_write` → `Int`，首参字符串接收者；`poll`/`write`/`wait` → `Int`、`read`/`stdin_read` → `String`、`close_stdin` → `Unit`，首参 `Int` 句柄）、`std::json`（`parse` → `Result<Json,Error>`，首参字符串接收者；`stringify` → `String`，首参 `Json` 接收者）与 `std::dynlib`（`open` → `Result<Module,Error>`，首参字符串接收者；`close` → `Unit`、`abi_version`/`info`/`has_symbol` → `Result<...,Error>`、`last_error` → `String`，首参 `Module` 接收者）接入同一接收者类型解析与泛型实参推断，其上的已证明 fresh 方法调用纳入同一新鲜返回证明：调用方可回收返回对象本体；非目标/未知接收者、未证明方法与返回别名仍按泄漏安全边界处理。0.5.170 同时补充 Map 传递/返回/泛型转发/聚合存储（含 `[Map]`/`Option<Map>`/嵌套结构体）逃逸与别名边界扩展夹具核验（字段别名与替换、数组元素别名跨数组替换、转发/借用参数别名返回），双端输出一致。
- `std::json` 的 v0.5 实现范围：内置模块，提供 `parse(text: String) -> Result<Json, Error>` 与 `stringify(value: Json) -> String`；`Json` 为不透明类型，不可构造、不可读字段。`parse` 严格校验整份文档，`stringify` 输出紧凑形式：去掉源空白、字符串按最小 JSON 转义重编码（UTF-8 原样、`/` 不转义）、数字保留源 token 文本（`1e2`/`-0`/`1.0` 不变）、对象成员保持源顺序且重复键保留。解析失败为 `Err(Error)`，消息为 `json: <reason> at byte <n>`（0 基字节偏移）；嵌套深度上限 128；Json 节点与解码字符串不回收。
- L2 插件的类型安全调用由编译器生成的 `plugin::<别名>` 合成模块完成；`std::dynlib` 只用于检查/诊断，双端编译器均已实现。
- 所有字符串处理以 UTF-8 字节语义为基础；`len()` 返回字节数，字符数用 `chars().len()`。
- 标准库实现可部分用 Tess 自举（见 §11），初期用 Rust 实现。

---

## 9. 完整示例

### 9.1 Hello CLI

```tess
fn main() -> Unit {
    print("Hello, Tess!");
    return;
}
```

### 9.2 参数解析与退出码

```tess
import std::cli;
import std::string;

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

### 9.3 文件复制（错误传播）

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

### 9.4 子命令 + 枚举 + match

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

### 9.5 泛型 + trait

```tess
trait Summary {
    fn summary(self: &Self) -> String;

    // 默认方法：impl 省略时按具体 Self 实例化（0.5.89 起）。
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
}
```

```tess
trait Label<T> {
    fn label(self: &Self, value: T) -> String;

    // 默认方法随具体 impl 单态化（0.5.90 起支持泛型 trait impl）。
    fn twice(self: &Self, value: T) -> String {
        return self.label(value) + "/" + self.label(value);
    }
}

struct Wrapper<U> {
    pub name: String,
}

impl<U, T> Label<T> for Wrapper<U> {
    fn label(self: &Self, value: T) -> String {
        return self.name;
    }
}

fn example(wrapper: &Wrapper<Int>) -> Unit {
    // U 由接收者绑定为 Int，T 由实参绑定为 String。
    print(wrapper.twice("x"));
    return;
}
```

### 9.6 借用与 COW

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

---

## 10. 设计权衡与被放弃特性

### 10.1 被放弃的特性与理由

| 特性 | 决定 | 理由 |
| --- | --- | --- |
| 宏/元编程 | 不提供 | AI 需要理解项目私有展开规则，成本极高；多语言 macro 是语法歧义重灾区 |
| 运算符重载 | 不提供 | 同一符号可能有多重语义，阅读成本上升 |
| 隐式类型转换 | 不提供 | 编译期不可见，错误难以定位 |
| 继承/子类多态 | 不提供 | 用 `struct` + `enum` + `trait` 组合替代，行为可静态判定 |
| null | 不提供 | 用 `Option<T>` 取代，编译期强制处理 |
| 异常/throw/catch | 不提供 | 控制流隐式跳转；用 `Result` 与 `?` 显式表达 |
| truthiness | 不提供 | 条件必须是 `Bool` |
| 自动分号插入 | 不提供 | 历史上 ASI 是大量错误来源 |
| 缩进敏感 | 不提供 | 缩进错误会静默改变语义 |
| Unicode 标识符 | 不提供 | 同形字与编码问题 |
| 隐式返回（尾表达式） | 不提供 | 返回值必须显式 `return` |
| 函数重载 | 不提供 | 调用解析依赖实参类型，增加推理成本 |
| 默认参数/可变参数 | 不提供 | 调用点语义不唯一 |
| 生命周期标注 | 不提供 | 借用仅限参数，生命周期由调用点决定 |
| 动态分派/dyn trait | v1 不提供 | 静态单态化足以覆盖 CLI 场景；保留为未来扩展 |
| 线程/async | v1 不提供 | CLI 以单线程为主；未来以标准库形式引入 |
| 字符串插值 | 不提供 | 隐式 `Display` 转换；用 `format()` 显式表达 |

### 10.2 为什么是「原生编译 + 显式语法」

- **原生编译**：CLI 程序对启动时间敏感；AOT 消除解释器与 JIT 预热，且便于静态链接分发。
- **显式语法**：AI 的成本不是「字符数」，而是「出错概率 × 返工轮数」。多写一个 `;` 或 `()` 是确定成本，歧义错误是随机且昂贵的成本。
- **静态全量推导**：读取代码时，局部变量类型由右侧表达式唯一确定；跨模块只依赖显式签名，因此**读一个函数不需要读它的所有依赖**。

### 10.3 与主流语言的差异（供 AI 避免惯性）

| 惯性写法 | Tess 写法 |
| --- | --- |
| `if x > 0 {` | `if (x > 0) {` |
| 无分号/AS I | 每语句 `;` |
| `x = a ? b : c` | 用 `var` + `if` 或 `match` |
| `try/catch` | `Result` + `?` |
| `null` | `T?` + `match` |
| `print("a" + x)`（隐式转字符串） | `format("a{}", x)` |
| 省略返回类型 | 显式 `-> Unit` / `-> Int` |
| 函数重载 | 唯一函数名 |
| 可变全局变量 | 顶层 `const`；状态通过参数传递 |

---

## 11. 实现路线

### 11.1 参考实现技术选型

- 编译器：Rust 编写（参考实现）+ Tess 自举实现（`compiler-tess/`）。
- 后端：自研 MIR + x86-64 代码生成、自研汇编器与 `tess-link` 链接器；不依赖 LLVM/Cranelift。
- 产物：`tessrc`（Rust 参考编译器驱动与统一 CLI：check/build/run/test/fmt/doc/dap）、自举编译器 `tessc`，以及 `tess-link`/`tess-objdump`/`tess-res`。
- 目标平台：x86_64（Windows x64 与 Linux x86_64）；v0.5 不承诺 aarch64/macOS。
- 测试：语法一致性测试（golden files）、类型检查单测、端到端 CLI 用例、模糊测试（parser 与 type checker）。

### 11.2 里程碑

| 阶段 | 范围 | 验收标准 |
| --- | --- | --- |
| **M0 前端骨架** | 词法、语法、AST、诊断框架、`tessrc check`（仅词法/语法） | 本规范 §4 全部语法可解析；错误码 E1xxx/E2xxx；golden 测试通过 |
| **M1 类型检查** | 名称解析、HM 推导、泛型、trait 约束、借用检查、E3xxx–E6xxx | §5、§9 示例全部通过 `tessrc check`；歧义场景给出 E4003 |
| **M2 原生代码生成** | LLVM 后端核心子集（Int/Bool/String/控制流/函数）、ARC 运行时、`tessrc build/run` | §9.1–9.3 可编译运行；输出正确退出码 |
| **M3 完整语言** | struct/enum/match/泛型单态化/trait/Option/Result/`?`；测试运行 | §9.4–9.6 可运行；`tessrc test` 输出 TAP/JSON |
| **M4 工具链** | DWARF、panic 结构化报告、DAP、`tessrc fmt`、`tessrc doc`、标准库补全 | 可下断点单步；JSON 诊断 schema 稳定；fmt 幂等 |
| **M5 性能与自举** | 内联、逃逸分析、COW 优化；用 Tess 重写编译器前端并自举 | 基准达标；自举产物与参考实现输出一致 |
| **M10–M11（v0.3）** | C ABI 契约、E9001–E9006，cdylib 代码生成与产物 | 头文件/清单确定性；C/Python 可调用；导出符号受限 |
| **M12A（v0.3）** | `[plugins.*]`、`plugin::<别名>` 合成模块、惰性加载、R1101–R1105、`std::dynlib` | 缺库/缺符号/ABI 不符/panic 均给出 R11xx；检查期不加载 |
| **M12B（v0.3）** | `source`、`--plugin-mode=dynamic\|static`、static 编入、E9007/E9008 | 同一源码双模式运行一致；dynamic 产 exe+库，static 仅单 exe |
| **M16（v0.4）** | 规范、README、版本同步至 0.4.1 / 0.4.1.0 | 文档与实现一致；无生成物入库 |
| **M13–M15（v0.4）** | 文件引入语法、模块图、跨模块名称解析/可见性/类型身份、图感知代码生成与工具链 | 相对路径导入双端可检查/构建/运行；E3002/E3005/E3007/E3008/E3010/E3011 一致 |
| **M17（v0.4）** | 标准库目录查找：`--stdlib-dir`/`TESS_STDLIB`、`E3009`、`tessrc stdlib` | 内置优先；未配置根行为不变；多根歧义报错；逻辑路径确定性 |
| **M18（v0.5）** | 目标无关 MIR、SSA 校验器、AST→MIR 降级与 `--emit-mir`/`--no-link` | MIR 文本确定性；校验器负例失败闭合；Rust 参考端落地 |
| **M19（v0.5）** | 自研 x86-64 指令选择、寄存器分配与 AT&T 汇编后端 | Hello/算术/控制流可运行；未支持指令 `E4008` |
| **M20（v0.5）** | 自研汇编器与 ELF64/COFF x64 目标文件写入、`tess-objdump` | `--emit-obj` 两遍逐字节一致；对象可回读 |
| **M21（v0.5）** | Tess runtime 自举（unsafe 内建、分配器、string/array/panic/io/path/fs/cli/process/ffi/plugin 模块） | `build-runtime` 产出 `libtessrt.a`/`tessrt.lib`；双平台运行 |
| **M22（v0.5）** | 自研 `tess-link`（ELF64/PE32+、动态导入、共享库、资源与 ABI 校验）与默认链路切换 | `build`/`run`/`test` 默认走自研后端 + `tess-link`；两遍逐字节一致 |
| **M23（v0.5）** | 自举端镜像：MIR/汇编/目标文件/链接器/cdylib/插件桥接与 stage2 固定点 | stage1→stage2→stage3 逐字节一致；双端产物对拍一致 |
| **M24（v0.5）** | 删除 LLVM 依赖与 `--emit-llvm`/`--llvm-only`，双平台收口与文档/验收脚本清理（进行中） | 无 LLVM/clang 有效引用；干净环境可构建；`--emit-llvm` 退出 2 |

### 11.3 度量指标

| 指标 | 目标 |
| --- | --- |
| 语法规则数 | ≤ 40 条（本规范已满足） |
| 关键字数 | ≤ 33（本规范已满足） |
| 同一语义写法数 | 1（格式化器保证） |
| AI 生成首编通过率（CLI 语料） | ≥ 90% |
| token 数（等价 CLI 程序） | 比 Go 低 ≥ 20%，比 Rust 低 ≥ 30% |
| 编译速度（10k LOC 前端） | < 1.5s |
| 二进制启动时间 | < 5ms |
| 运行性能（CLI 基准） | 同功能 Rust 的 1.0–1.2 倍内 |
| 诊断 JSON 可解析率 | 100% |

### 11.4 验证方法

1. **规范一致性**：本文件中的每个示例进入 `examples/`，纳入 CI，确保语法与语义自洽。
2. **AI 语料评测**：给定 30 个 CLI 任务描述，由 AI 生成 Tess 代码，统计首编通过率、token 数、修复轮数，与 Go/Rust/Python 对照组比较。
3. **性能基准**：文件扫描、JSON 解析、进程编排、参数解析四类 CLI 基准，对比 Rust 实现。
4. **诊断质量**：注入 100 个典型错误，检查错误码、span 与修复建议的准确率。
5. **模糊测试**：对 parser 与类型检查器做语法变异模糊测试，确保不崩溃、错误可恢复。

---

## 附录 A：语法规则清单（AI 速查）

```text
1. 文件 = 模块；顶层只有 import/const/type/struct/enum/trait/impl/fn/test。
2. 声明以关键字开头；可见性用 pub；方法在 impl 块。
3. 函数签名全量类型；体内局部变量推导；返回必须显式 return。
4. 语句以 ; 结束；块状语句以 } 结束，不加 ;。
5. 条件一律加括号：if (c) / while (c) / match (v) / for (x in xs)。
6. 块一律用 {}；缩进无语义。
7. 变量：let 不可变 / var 可变；赋值仅对 var。
8. 无隐式转换；数值转换用 as；无 truthiness；条件必须 Bool。
9. 错误用 Result + ?；可空用 T? + match；无异常、无 null。
10. enum 的 match 必须穷尽；模式中裸标识符是绑定。
11. 借用于函数参数：&T / &var T；生命周期不外溢。
12. 无宏、无重载、无运算符重载、无继承、无链式比较。
13. 格式化器唯一格式：一行一语句，空格固定。
14. 诊断可 JSON：--diagnostics=json；错误码 E*/R* 稳定。
```

## 附录 B：关键字与保留字速查

```text
import pub const type struct enum trait impl fn let var return
if else while for in match case default break continue true false
none some ok err self where test unsafe as

保留类型名：Unit Bool Int Int8 Int16 Int32 Int64 UInt8 UInt16 UInt32 UInt64
            Float32 Float64 Char String Option Result Self
```

---

*本规范为 v0.1 设计草案，后续迭代在保持「零歧义、可机械化、AOT 原生」三项硬约束的前提下演进。*
