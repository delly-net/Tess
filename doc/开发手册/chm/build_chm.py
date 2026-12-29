#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""把 Tess 开发手册 Markdown 转换为带目录/索引的 CHM 工程并调用 chmcmd 编译。

用法：
    python build_chm.py                  # 生成中间文件并编译 CHM
    python build_chm.py --generate-only  # 仅生成中间文件，不编译
    python build_chm.py --src <md> --output <chm> --chmcmd <chmcmd.exe>

说明：
- 只依赖 Python 3 标准库。
- 按二级标题（## ）拆分为每章一个 HTML 页面；首页 index.html 为封面与目录。
- 输出统一使用 GBK（CP936）编码，兼容 hh.exe 的目录/索引显示。
- 编译在 ASCII 临时目录执行（chmcmd 对中文路径支持差），成功后把 .chm 复制回输出位置。
- 生成结果确定性：无时间戳、无绝对路径。
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections import OrderedDict

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
DEFAULT_SRC = os.path.normpath(os.path.join(SCRIPT_DIR, "..", "Tess开发手册-v0.6.23.md"))
DEFAULT_BUILD_DIR = os.path.join(SCRIPT_DIR, "_build")
DEFAULT_OUT_CHM = os.path.normpath(os.path.join(SCRIPT_DIR, "..", "Tess开发手册-v0.6.23.chm"))
PROJECT_NAME = "tess_dev_manual"

CSS = """\
body { font-family: "Microsoft YaHei", "Segoe UI", Arial, sans-serif; font-size: 14px; line-height: 1.7; color: #1f2328; margin: 0 auto; padding: 18px 28px 40px; max-width: 980px; background: #fff; }
h1 { font-size: 24px; border-bottom: 2px solid #d0d7de; padding-bottom: 8px; margin-top: 0; }
h2 { font-size: 19px; border-bottom: 1px solid #d8dee4; padding-bottom: 4px; margin-top: 28px; }
h3 { font-size: 16px; margin-top: 22px; }
a { color: #0969da; text-decoration: none; }
a:hover { text-decoration: underline; }
code { font-family: Consolas, "Courier New", monospace; font-size: 13px; background: #f3f4f6; padding: 1px 4px; border-radius: 3px; }
pre { font-family: Consolas, "Courier New", monospace; font-size: 13px; line-height: 1.5; background: #f6f8fa; border: 1px solid #d8dee4; border-radius: 4px; padding: 10px 12px; overflow-x: auto; white-space: pre-wrap; word-break: break-all; }
pre code { background: transparent; padding: 0; font-size: 13px; }
table { border-collapse: collapse; margin: 12px 0; width: 100%; }
th, td { border: 1px solid #c8d1da; padding: 5px 9px; text-align: left; vertical-align: top; }
th { background: #f0f3f6; white-space: nowrap; }
blockquote { margin: 12px 0; padding: 6px 14px; border-left: 4px solid #b6c2cf; background: #f8fafc; color: #333; }
blockquote p { margin: 4px 0; }
hr { border: 0; border-top: 1px solid #d8dee4; margin: 22px 0; }
ul, ol { margin: 8px 0; padding-left: 24px; }
li { margin: 3px 0; }
.doc-header { border-bottom: 2px solid #d0d7de; padding-bottom: 10px; margin-bottom: 18px; }
.doc-title { font-size: 28px; font-weight: bold; margin: 0 0 6px; }
.doc-sub { color: #57606a; font-size: 13px; }
.doc-sub a { color: #0969da; }
.nav { margin: 14px 0 6px; padding: 6px 10px; background: #f6f8fa; border: 1px solid #d8dee4; border-radius: 4px; font-size: 13px; }
.nav-bottom { margin-top: 34px; }
.toc-list { list-style: none; padding-left: 0; }
.toc-list li { margin: 6px 0; font-size: 15px; }
"""


def esc_html(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def esc_attr(s):
    return esc_html(s).replace('"', "&quot;")


def slugify(text):
    """生成与 GitHub 标题锚点一致的 slug（保留中英文/数字/连字符，空格转 '-'）。"""
    s = text.strip().lower()
    s = re.sub(r"[^\w\u4e00-\u9fff\- ]+", "", s)
    s = s.replace(" ", "-")
    return s or "section"


class Renderer:
    def __init__(self, text):
        self.text = text
        self.lines = text.splitlines()
        self.doc_title = "Tess 开发手册"
        self.chapters = []       # [{"title","slug","file","sections":[(title, slug)],"raw":lines}]
        self.preamble = []       # 首页正文行（已去掉 `# 标题` 行）
        self.anchor_map = {}     # slug -> (page_file, anchor)
        self.term_links = OrderedDict()  # inline code term -> (page_file, anchor)
        self.all_inline_codes = []
        self.pages = OrderedDict()       # filename -> html
        self._slug_iter = {}     # title -> list of slugs (按 parse 预分配)
        self._current_page = None
        self._current_anchor = None

    # ---------- inline ----------
    def inline(self, text):
        placeholders = []

        def stash(html):
            placeholders.append(html)
            return "\x00%d\x00" % (len(placeholders) - 1)

        out = []
        i = 0
        n = len(text)
        while i < n:
            if text[i] == "`":
                j = text.find("`", i + 1)
                if j != -1:
                    code_txt = text[i + 1:j]
                    if self._current_page and code_txt and code_txt not in self.term_links:
                        self.term_links[code_txt] = (self._current_page, self._current_anchor or "")
                    out.append(stash("<code>%s</code>" % esc_html(code_txt)))
                    i = j + 1
                    continue
            out.append(text[i])
            i += 1
        s = esc_html("".join(out))

        def repl_link(m):
            label = m.group(1)
            url = m.group(2)
            if url.startswith("#"):
                url = self.resolve_anchor(self.normalize_slug(url[1:]))
            return '<a href="%s">%s</a>' % (esc_attr(url), label)

        s = re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", repl_link, s)
        s = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", s)

        def unstash(m):
            return placeholders[int(m.group(1))]

        return re.sub(r"\x00(\d+)\x00", unstash, s)

    @staticmethod
    def normalize_slug(raw):
        try:
            from urllib.parse import unquote

            return unquote(raw)
        except Exception:
            return raw

    def resolve_anchor(self, slug):
        if slug in self.anchor_map:
            page, anchor = self.anchor_map[slug]
            if page == self._current_page:
                return "#" + anchor
            return "%s#%s" % (page, anchor)
        return "#" + slug

    # ---------- blocks ----------
    def render_blocks(self, lines):
        html = []
        i = 0
        n = len(lines)
        while i < n:
            line = lines[i]
            stripped = line.strip()
            if not stripped:
                i += 1
                continue
            # 围栏代码块
            if stripped.startswith("```"):
                lang = stripped[3:].strip()
                i += 1
                code_lines = []
                while i < n and not lines[i].strip().startswith("```"):
                    code_lines.append(lines[i])
                    i += 1
                if i < n:
                    i += 1
                cls = ' class="language-%s"' % esc_attr(lang) if lang else ""
                html.append("<pre><code%s>%s</code></pre>" % (cls, esc_html("\n".join(code_lines))))
                continue
            # 二级/三级标题（## 已在拆分时处理，这里主要是 ###）
            m = re.match(r"^(#{1,6})\s+(.*)$", stripped)
            if m:
                level = len(m.group(1))
                text = m.group(2).strip()
                slug = self.next_heading_slug(text)
                if self._current_anchor is None:
                    self._current_anchor = slug
                tag = 2 if level >= 3 else 1
                html.append('<h%d><a name="%s"></a>%s</h%d>' % (
                    tag, esc_attr(slug), self.inline(text), tag))
                i += 1
                continue
            # 水平线
            if re.match(r"^(-{3,}|\*{3,})\s*$", stripped):
                html.append("<hr>")
                i += 1
                continue
            # 表格
            if stripped.startswith("|") and i + 1 < n and re.match(r"^\s*\|[\s:|-]+\|\s*$", lines[i + 1]):
                header_cells = self.split_table_row(line)
                sep_cells = self.split_table_row(lines[i + 1])
                aligns = []
                for c in sep_cells:
                    c = c.strip()
                    if c.startswith(":") and c.endswith(":"):
                        aligns.append("center")
                    elif c.endswith(":"):
                        aligns.append("right")
                    else:
                        aligns.append("")
                i += 2
                rows = []
                while i < n and lines[i].strip().startswith("|"):
                    rows.append(self.split_table_row(lines[i]))
                    i += 1
                t = ["<table>", "<thead><tr>"]
                for idx, cell in enumerate(header_cells):
                    al = ' style="text-align:%s"' % aligns[idx] if idx < len(aligns) and aligns[idx] else ""
                    t.append("<th%s>%s</th>" % (al, self.inline(cell.strip())))
                t.append("</tr></thead><tbody>")
                for r in rows:
                    t.append("<tr>")
                    for idx in range(len(header_cells)):
                        cell = r[idx] if idx < len(r) else ""
                        al = ' style="text-align:%s"' % aligns[idx] if idx < len(aligns) and aligns[idx] else ""
                        t.append("<td%s>%s</td>" % (al, self.inline(cell.strip())))
                    t.append("</tr>")
                t.append("</tbody></table>")
                html.append("".join(t))
                continue
            # 引用块
            if stripped.startswith(">"):
                quote_lines = []
                while i < n and lines[i].strip().startswith(">"):
                    quote_lines.append(lines[i].strip()[1:].lstrip())
                    i += 1
                html.append("<blockquote>%s</blockquote>" % self.render_blocks(quote_lines))
                continue
            # 列表
            if re.match(r"^(\s*)([-*+]|\d+\.)\s+", line):
                list_html, i = self.render_list(lines, i)
                html.append(list_html)
                continue
            # 段落
            para = [stripped]
            i += 1
            while i < n:
                s2 = lines[i].strip()
                if (not s2 or s2.startswith("```") or s2.startswith("|") or s2.startswith(">")
                        or re.match(r"^#{1,6}\s+", s2) or re.match(r"^(\s*)([-*+]|\d+\.)\s+", lines[i])
                        or re.match(r"^(-{3,}|\*{3,})\s*$", s2)):
                    break
                para.append(s2)
                i += 1
            html.append("<p>%s</p>" % self.inline(" ".join(para)))
        return "\n".join(html)

    @staticmethod
    def split_table_row(line):
        s = line.strip()
        if s.startswith("|"):
            s = s[1:]
        if s.endswith("|"):
            s = s[:-1]
        cells, cur, in_code = [], [], False
        for ch in s:
            if ch == "`":
                in_code = not in_code
                cur.append(ch)
            elif ch == "|" and not in_code:
                cells.append("".join(cur))
                cur = []
            else:
                cur.append(ch)
        cells.append("".join(cur))
        return cells

    def render_list(self, lines, i):
        m0 = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", lines[i])
        base_indent = len(m0.group(1))
        ordered = bool(re.match(r"^\d+\.", m0.group(2)))
        tag = "ol" if ordered else "ul"
        if ordered:
            start_num = int(m0.group(2)[:-1])
            out = ['<ol start="%d">' % start_num] if start_num != 1 else ["<ol>"]
        else:
            out = ["<ul>"]
        n = len(lines)
        while i < n:
            m = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", lines[i])
            if not m:
                if lines[i].strip() and lines[i].startswith(" ") and out[-1].endswith("</li>"):
                    # 缩进续行合并到上一项
                    out[-1] = out[-1][:-5] + " " + self.inline(lines[i].strip()) + "</li>"
                    i += 1
                    continue
                break
            indent = len(m.group(1))
            if indent < base_indent:
                break
            if indent > base_indent:
                sub_ordered = bool(re.match(r"^\d+\.", m.group(2)))
                sub_tag = "ol" if sub_ordered else "ul"
                sub_items = []
                while i < n:
                    m2 = re.match(r"^(\s*)([-*+]|\d+\.)\s+(.*)$", lines[i])
                    if not m2 or len(m2.group(1)) < indent:
                        break
                    if bool(re.match(r"^\d+\.", m2.group(2))) != sub_ordered:
                        break
                    sub_items.append(m2.group(3))
                    i += 1
                items = "".join("<li>%s</li>" % self.inline(t) for t in sub_items)
                nested = "<%s>%s</%s>" % (sub_tag, items, sub_tag)
                if out[-1].endswith("</li>"):
                    out[-1] = out[-1][:-5] + nested + "</li>"
                else:
                    out.append(nested)
                continue
            item_text = m.group(3)
            i += 1
            while i < n and lines[i].strip() and not re.match(r"^(\s*)([-*+]|\d+\.)\s+", lines[i]) and lines[i].startswith(" "):
                item_text += " " + lines[i].strip()
                i += 1
            out.append("<li>%s</li>" % self.inline(item_text))
        out.append("</%s>" % tag)
        return "\n".join(out), i

    # ---------- parse ----------
    def parse(self):
        chapters_raw = []
        cur = None
        preamble = []
        in_fence = False
        for line in self.lines:
            if line.strip().startswith("```"):
                in_fence = not in_fence
            if not in_fence and line.startswith("## "):
                cur = {"title": line[3:].strip(), "lines": []}
                chapters_raw.append(cur)
            elif cur is None:
                if not in_fence and line.startswith("# "):
                    self.doc_title = line[2:].strip()
                else:
                    preamble.append(line)
            else:
                cur["lines"].append(line)
        self.preamble = preamble

        real_chapters = [c for c in chapters_raw if c["title"] != "目录"]

        # 预分配锚点（全局去重）
        used = {}

        def alloc_slug(text):
            base = slugify(text)
            k = used.get(base, 0)
            used[base] = k + 1
            return base if k == 0 else "%s-%d" % (base, k)

        # 先给所有 H2 章标题分配，再给各章 H3 分配；渲染时按章内顺序
        for c in real_chapters:
            c["slug"] = alloc_slug(c["title"])
        for idx, c in enumerate(real_chapters, 1):
            fname = "ch%02d.html" % idx
            c["file"] = fname
            self.anchor_map[c["slug"]] = (fname, c["slug"])
            sections = []
            in_fence = False
            for line in c["lines"]:
                if line.strip().startswith("```"):
                    in_fence = not in_fence
                    continue
                if in_fence:
                    continue
                m = re.match(r"^#{2,6}\s+(.*)$", line)
                if m:
                    stitle = m.group(1).strip()
                    sslug = alloc_slug(stitle)
                    sections.append((stitle, sslug))
                    self.anchor_map.setdefault(sslug, (fname, sslug))
            c["sections"] = sections
            self.chapters.append(c)

        # 供渲染时按标题顺序取 slug
        self._slug_queues = {}
        for c in self.chapters:
            for stitle, sslug in c["sections"]:
                self._slug_queues.setdefault(stitle, []).append(sslug)

        # 收集全部行内代码（用于索引）
        in_fence = False
        for line in self.lines:
            if line.strip().startswith("```"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            for m in re.finditer(r"`([^`]+)`", line):
                self.all_inline_codes.append(m.group(1))

    def next_heading_slug(self, text):
        q = self._slug_queues.get(text)
        if q:
            return q.pop(0)
        return slugify(text)

    # ---------- render pages ----------
    def page_shell(self, title, body, nav_top="", nav_bottom="", subdir=False):
        return (
            "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n"
            "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=gbk\">\n"
            "<title>%s</title>\n"
            "<link rel=\"stylesheet\" href=\"style.css\">\n"
            "</head>\n<body>\n%s\n%s\n%s\n</body>\n</html>\n"
        ) % (esc_html(title), nav_top, body, nav_bottom)

    def render_pages(self):
        # index.html
        self._current_page = "index.html"
        self._current_anchor = None
        preamble_html = self.render_blocks(self.preamble)
        toc_items = []
        for ch in self.chapters:
            toc_items.append('<li><a href="%s#%s">%s</a></li>' % (
                ch["file"], esc_attr(ch["slug"]), self.inline(ch["title"])))
        toc_html = '<h2>目录</h2>\n<ul class="toc-list">\n%s\n</ul>' % "\n".join(toc_items)
        first = self.chapters[0]["file"] if self.chapters else "index.html"
        first_title = self.inline(self.chapters[0]["title"]) if self.chapters else ""
        nav_top = '<div class="nav"><a href="%s#%s">开始阅读：%s</a></div>' % (
            first, esc_attr(self.chapters[0]["slug"]), first_title) if self.chapters else ""
        self.pages["index.html"] = self.page_shell(self.doc_title, preamble_html + "\n" + toc_html, nav_top=nav_top)

        total = len(self.chapters)
        for ci, ch in enumerate(self.chapters, 1):
            self._current_page = ch["file"]
            self._current_anchor = ch["slug"]
            body = '<h1><a name="%s"></a>%s</h1>\n%s' % (
                esc_attr(ch["slug"]), self.inline(ch["title"]), self.render_blocks(ch["lines"]))
            header = (
                '<div class="doc-header"><div class="doc-title">%s</div>'
                '<div class="doc-sub"><a href="index.html">返回目录</a>　|　第 %d / %d 章</div></div>'
            ) % (esc_html(self.doc_title), ci, total)
            prev_link = ""
            if ci > 1:
                p = self.chapters[ci - 2]
                prev_link = '<a href="%s">&larr; %s</a>' % (p["file"], self.inline(p["title"]))
            next_link = ""
            if ci < total:
                nx = self.chapters[ci]
                next_link = '<a href="%s">%s &rarr;</a>' % (nx["file"], self.inline(nx["title"]))
            nav_parts = [x for x in [prev_link, '<a href="index.html">目录</a>', next_link] if x]
            nav_top = '<div class="nav">%s</div>' % "　|　".join(nav_parts)
            nav_bottom = '<div class="nav nav-bottom">%s</div>' % "　|　".join(nav_parts)
            self.pages[ch["file"]] = self.page_shell(
                "%s - %s" % (ch["title"], self.doc_title),
                header + "\n" + body,
                nav_top=nav_top, nav_bottom=nav_bottom,
            )

    # ---------- project files ----------
    def build_hhc(self):
        parts = [
            '<!DOCTYPE HTML PUBLIC "-//IETF//DTD HTML//EN">',
            "<HTML><HEAD>",
            '<META http-equiv="Content-Type" content="text/html; charset=gbk">',
            "</HEAD><BODY>",
            "<UL>",
            '<LI> <OBJECT type="text/sitemap">',
            '  <param name="Name" value="%s">' % esc_attr(self.doc_title),
            '  <param name="Local" value="index.html">',
            "  </OBJECT>",
        ]
        for ch in self.chapters:
            parts.append('<LI> <OBJECT type="text/sitemap">')
            parts.append('  <param name="Name" value="%s">' % esc_attr(ch["title"]))
            parts.append('  <param name="Local" value="%s">' % ch["file"])
            parts.append("  </OBJECT>")
            if ch["sections"]:
                parts.append("<UL>")
                for stitle, sslug in ch["sections"]:
                    parts.append('<LI> <OBJECT type="text/sitemap">')
                    parts.append('  <param name="Name" value="%s">' % esc_attr(stitle))
                    parts.append('  <param name="Local" value="%s#%s">' % (ch["file"], sslug))
                    parts.append("  </OBJECT>")
                parts.append("</UL>")
        parts.extend(["</UL>", "</BODY></HTML>", ""])
        return "\n".join(parts)

    def build_hhk(self):
        entries = []
        existing = set()
        for ch in self.chapters:
            entries.append((ch["title"], ch["file"]))
            existing.add(ch["title"])
            for stitle, sslug in ch["sections"]:
                entries.append((stitle, "%s#%s" % (ch["file"], sslug)))
                existing.add(stitle)
        term_freq = {}
        for term in self.all_inline_codes:
            if re.match(r"^[A-Za-z_][A-Za-z0-9_:]*$", term) and len(term) >= 2:
                term_freq[term] = term_freq.get(term, 0) + 1
        for term, freq in term_freq.items():
            if freq >= 3 and term not in existing and term in self.term_links:
                page, anchor = self.term_links[term]
                local = page if not anchor else "%s#%s" % (page, anchor)
                entries.append((term, local))
        entries.sort(key=lambda x: (x[0].lower(), x[0], x[1]))
        parts = [
            '<!DOCTYPE HTML PUBLIC "-//IETF//DTD HTML//EN">',
            "<HTML><HEAD>",
            '<META http-equiv="Content-Type" content="text/html; charset=gbk">',
            "</HEAD><BODY>",
            "<UL>",
        ]
        for name, local in entries:
            parts.append('<LI> <OBJECT type="text/sitemap">')
            parts.append('  <param name="Name" value="%s">' % esc_attr(name))
            parts.append('  <param name="Local" value="%s">' % esc_attr(local))
            parts.append("  </OBJECT>")
        parts.extend(["</UL>", "</BODY></HTML>", ""])
        return "\n".join(parts)

    def build_hhp(self, chm_file):
        files = ["index.html", "style.css", "index.hhc", "index.hhk"] + [ch["file"] for ch in self.chapters]
        parts = [
            "[OPTIONS]",
            "Compatibility=1.1 or later",
            "Compiled file=%s" % chm_file,
            "Contents file=index.hhc",
            "Index file=index.hhk",
            "Default topic=index.html",
            "Default Window=tesshelp",
            "Display compile progress=No",
            "Full-text search=Yes",
            "Binary Index=Yes",
            "Language=0x804 Chinese (Simplified)",
            "Title=%s" % self.doc_title,
            "",
            "[WINDOWS]",
            'tesshelp="%s","index.hhc","index.hhk","index.html","index.html",,,,,0x23520,,0x1046,[20,20,1320,860],0x0,0x0,0,0' % self.doc_title,
            "",
            "[FILES]",
        ] + files + [""]
        return "\r\n".join(parts)


def write_gbk(path, content, report):
    """写 GBK 文件；不可编码字符转 HTML 实体（HTML/hhc/hhk 场景）。"""
    try:
        data = content.encode("gbk")
    except UnicodeEncodeError:
        out = []
        for ch in content:
            try:
                ch.encode("gbk")
                out.append(ch)
            except UnicodeEncodeError:
                report["unencodable"][hex(ord(ch))] = report["unencodable"].get(hex(ord(ch)), 0) + 1
                out.append("&#%d;" % ord(ch))
        data = "".join(out).encode("gbk", errors="replace")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def find_chmcmd(explicit):
    cands = []
    if explicit:
        cands.append(explicit)
    env = os.environ.get("CHMCMD")
    if env:
        cands.append(env)
    tmp = tempfile.gettempdir()
    cands += [
        os.path.join(tmp, "tess_chm_tools", "fpc", "bin", "i386-win32", "chmcmd.exe"),
        os.path.join(tmp, "tess_chm_tools", "fpc", "bin", "x86_64-win64", "chmcmd.exe"),
        os.path.join("C:\\", "FPC", "3.2.2", "bin", "i386-win32", "chmcmd.exe"),
    ]
    for c in cands:
        if c and os.path.isfile(c):
            return c
    for d in os.environ.get("PATH", "").split(os.pathsep):
        p = os.path.join(d, "chmcmd.exe")
        if os.path.isfile(p):
            return p
    return None


def main():
    ap = argparse.ArgumentParser(description="生成 Tess 开发手册 CHM")
    ap.add_argument("--src", default=DEFAULT_SRC, help="源 Markdown 文件")
    ap.add_argument("--build-dir", default=DEFAULT_BUILD_DIR, help="中间文件输出目录")
    ap.add_argument("--output", default=DEFAULT_OUT_CHM, help="最终 .chm 输出路径")
    ap.add_argument("--chmcmd", default=None, help="chmcmd 可执行文件路径")
    ap.add_argument("--generate-only", action="store_true", help="仅生成中间文件，不编译")
    args = ap.parse_args()

    src_path = os.path.abspath(args.src)
    with open(src_path, "r", encoding="utf-8") as f:
        text = f.read()

    r = Renderer(text)
    r.parse()
    r.render_pages()

    build_dir = os.path.abspath(args.build_dir)
    if os.path.isdir(build_dir):
        shutil.rmtree(build_dir)
    os.makedirs(build_dir, exist_ok=True)

    report = {"unencodable": {}}
    for fname, html in r.pages.items():
        write_gbk(os.path.join(build_dir, fname.replace("/", os.sep)), html, report)
    with open(os.path.join(build_dir, "style.css"), "w", encoding="utf-8", newline="\n") as f:
        f.write(CSS)

    chm_file = PROJECT_NAME + ".chm"
    write_gbk(os.path.join(build_dir, "index.hhc"), r.build_hhc(), report)
    write_gbk(os.path.join(build_dir, "index.hhk"), r.build_hhk(), report)
    write_gbk(os.path.join(build_dir, PROJECT_NAME + ".hhp"), r.build_hhp(chm_file), report)

    print("Generated %d HTML pages into %s" % (len(r.pages), build_dir))
    if report["unencodable"]:
        print("WARNING: unencodable chars replaced with HTML entities: %s" % report["unencodable"])

    if args.generate_only:
        return 0

    chmcmd = find_chmcmd(args.chmcmd)
    if not chmcmd:
        print("ERROR: chmcmd not found; use --chmcmd or set CHMCMD", file=sys.stderr)
        return 2

    tmpdir = tempfile.mkdtemp(prefix="tess_chm_build_")
    try:
        for name in os.listdir(build_dir):
            s = os.path.join(build_dir, name)
            d = os.path.join(tmpdir, name)
            if os.path.isdir(s):
                shutil.copytree(s, d)
            else:
                shutil.copyfile(s, d)
        cmd = [chmcmd, PROJECT_NAME + ".hhp"]
        print("Compiling:", " ".join(cmd))
        proc = subprocess.run(cmd, cwd=tmpdir, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        out = proc.stdout.decode("utf-8", errors="replace")
        if out.strip():
            try:
                print(out.strip())
            except UnicodeEncodeError:
                print(out.strip().encode("ascii", "backslashreplace").decode("ascii"))
        built = os.path.join(tmpdir, chm_file)
        if proc.returncode != 0 or not os.path.isfile(built):
            print("ERROR: chmcmd failed (rc=%d)" % proc.returncode, file=sys.stderr)
            return 1
        out_path = os.path.abspath(args.output)
        os.makedirs(os.path.dirname(out_path), exist_ok=True)
        shutil.copyfile(built, out_path)
        print("CHM written: %s (%d bytes)" % (
            out_path.encode("ascii", "backslashreplace").decode(), os.path.getsize(out_path)))
        return 0
    finally:
        shutil.rmtree(tmpdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
