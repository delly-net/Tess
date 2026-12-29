# Tess 开发手册 CHM 构建说明

本目录保存从 `../Tess开发手册-v0.6.23.md` 生成 CHM 帮助文件的脚本与中间源文件，供后续版本复用。

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `build_chm.py` | Markdown → HTML（分章）→ `.hhp/.hhc/.hhk` → CHM 的一键构建脚本（仅依赖 Python 3 标准库） |
| `_build/` | 脚本生成的中间源文件：`index.html`、`ch01.html`–`ch15.html`、`style.css`、`index.hhc`、`index.hhk`、`tess_dev_manual.hhp` |

最终产物输出到 `../Tess开发手册-v0.6.23.chm`。

## 构建方法

1. 准备 CHM 编译器 `chmcmd`（Free Pascal 自带，GPL-2）：
   - 官方下载：<https://www.freepascal.org/download.html>（Windows 安装包 `fpc-3.2.2.i386-win32.exe`，含 `bin/i386-win32/chmcmd.exe`）。
   - 可放在 `%TEMP%\tess_chm_tools\fpc\bin\i386-win32\chmcmd.exe`，或通过 `--chmcmd <路径>` / 环境变量 `CHMCMD` 指定。
2. 运行：

```bash
python build_chm.py                  # 生成中间文件并编译 CHM
python build_chm.py --generate-only  # 仅生成中间文件（不调用编译器）
```

3. 后续版本复用：把新版本手册放到 `doc/开发手册/` 后，使用参数覆盖输入/输出：

```bash
python build_chm.py --src ../Tess开发手册-v0.7.0.md --output ../Tess开发手册-v0.7.0.chm
```

## 实现要点

- 按 `## ` 二级标题拆分为每章一个页面，首页 `index.html` 为封面、使用说明与 15 章目录链接。
- 生成 `.hhc` 目录树（文档首页 + 15 章 + 各章三级小节）与 `.hhk` 索引（章节标题 + 三级小节标题 + 出现 ≥3 次的行内代码术语）。
- 统一使用 GBK（CP936）编码与 `Language=0x804`，兼容 `hh.exe` 的目录/索引显示；GBK 无法编码的字符（如 `▶`）以 HTML 实体输出。
- 页面文件放在工程根目录（不放子目录），规避 `chmcmd` 对子目录锚点的解析缺陷。
- 编译在 ASCII 临时目录进行（`chmcmd` 对中文路径支持差），成功后把 `.chm` 复制回 `doc/开发手册/`。
- 中间文件生成结果确定性（两次生成逐字节一致）；`.chm` 二进制因 `chmcmd` 写入文件头时间戳，每次编译字节可能不同，内容一致。
- 校验方法：`hh.exe -decompile <目录> <chm>` 解包后与 `_build/` 逐文件比对。
