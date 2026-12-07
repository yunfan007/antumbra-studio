"""Build Penumbra 语言规范 DOCX from spec_content.md, preserving source styles."""

import re
import sys
from pathlib import Path

from docx import Document
from docx.enum.section import WD_SECTION
from docx.enum.table import WD_TABLE_ALIGNMENT
from docx.enum.text import WD_ALIGN_PARAGRAPH, WD_BREAK
from docx.oxml import OxmlElement
from docx.oxml.ns import qn
from docx.shared import Cm, Pt, RGBColor

WORK = Path(r"F:\个人项目\Penumbra\.work_spec")
SRC = WORK / "SOURCE_DOCX.docx"
OUT = Path(r"F:\个人项目\Penumbra\Penumbra-语言规范-v1.0.docx")
CONTENT = WORK / "spec_content.md"


def clear_body(doc):
    body = doc.element.body
    for child in list(body):
        if child.tag == qn("w:sectPr"):
            continue
        body.remove(child)


def set_run_font(run, name="宋体", size=None, bold=None, color=None, mono=False):
    if mono:
        name = "Consolas"
    run.font.name = name
    rpr = run._element.get_or_add_rPr()
    rfonts = rpr.find(qn("w:rFonts"))
    if rfonts is None:
        rfonts = OxmlElement("w:rFonts")
        rpr.append(rfonts)
    rfonts.set(qn("w:ascii"), "Consolas" if mono else "Times New Roman")
    rfonts.set(qn("w:hAnsi"), "Consolas" if mono else "Times New Roman")
    rfonts.set(qn("w:eastAsia"), name)
    if size is not None:
        run.font.size = Pt(size)
    if bold is not None:
        run.bold = bold
    if color is not None:
        run.font.color.rgb = color


def shade(paragraph, fill="F4F4F4"):
    ppr = paragraph._p.get_or_add_pPr()
    shd = OxmlElement("w:shd")
    shd.set(qn("w:val"), "clear")
    shd.set(qn("w:color"), "auto")
    shd.set(qn("w:fill"), fill)
    ppr.append(shd)


def add_runs(paragraph, text, size=11, bold=False, color=RGBColor(0x33, 0x33, 0x33)):
    """Split on backticks; code segments use monospace."""
    parts = text.split("`")
    for i, part in enumerate(parts):
        if not part:
            continue
        run = paragraph.add_run(part)
        if i % 2 == 1:
            set_run_font(run, name="Consolas", size=size - 1.0, bold=bold, color=color, mono=True)
        else:
            set_run_font(run, name="宋体", size=size, bold=bold, color=color)


def add_body(doc, text, indent=False, space_after=6):
    p = doc.add_paragraph(style="Normal")
    pf = p.paragraph_format
    pf.space_before = Pt(0)
    pf.space_after = Pt(space_after)
    pf.line_spacing = 1.25
    if indent:
        pf.first_line_indent = Pt(22)
    add_runs(p, text)
    return p


def add_bullet(doc, text):
    p = doc.add_paragraph(style="Normal")
    pf = p.paragraph_format
    pf.space_before = Pt(0)
    pf.space_after = Pt(3)
    pf.left_indent = Cm(0.74)
    pf.line_spacing = 1.2
    add_runs(p, "· " + text)
    return p


def add_code(doc, lines):
    for i, line in enumerate(lines):
        p = doc.add_paragraph(style="Normal")
        pf = p.paragraph_format
        pf.space_before = Pt(0)
        pf.space_after = Pt(0)
        pf.line_spacing = 1.0
        pf.left_indent = Cm(0.5)
        pf.right_indent = Cm(0.3)
        if i == len(lines) - 1:
            pf.space_after = Pt(8)
        p.paragraph_format.keep_with_next = i < len(lines) - 1
        run = p.add_run(line if line else " ")
        set_run_font(run, name="Consolas", size=8.5, color=RGBColor(0x1F, 0x1F, 0x1F), mono=True)
        shade(p)
    return


def set_cell_borders(cell):
    tc = cell._tc
    tcpr = tc.get_or_add_tcPr()
    borders = OxmlElement("w:tcBorders")
    for edge in ("top", "left", "bottom", "right"):
        el = OxmlElement(f"w:{edge}")
        el.set(qn("w:val"), "single")
        el.set(qn("w:sz"), "4")
        el.set(qn("w:space"), "0")
        el.set(qn("w:color"), "BFBFBF")
        borders.append(el)
    tcpr.append(borders)


def add_table(doc, rows):
    if not rows:
        return
    cols = max(len(r) for r in rows)
    table = doc.add_table(rows=len(rows), cols=cols)
    table.alignment = WD_TABLE_ALIGNMENT.CENTER
    table.autofit = True
    for ri, row in enumerate(rows):
        for ci in range(cols):
            cell = table.cell(ri, ci)
            cell.text = ""
            p = cell.paragraphs[0]
            p.paragraph_format.space_before = Pt(1)
            p.paragraph_format.space_after = Pt(1)
            p.paragraph_format.line_spacing = 1.0
            text = row[ci] if ci < len(row) else ""
            add_runs(p, text, size=9, bold=(ri == 0))
            set_cell_borders(cell)
            if ri == 0:
                tcpr = cell._tc.get_or_add_tcPr()
                shd = OxmlElement("w:shd")
                shd.set(qn("w:val"), "clear")
                shd.set(qn("w:color"), "auto")
                shd.set(qn("w:fill"), "EDEDED")
                tcpr.append(shd)
    # header repeat
    trpr = table.rows[0]._tr.get_or_add_trPr()
    tblheader = OxmlElement("w:tblHeader")
    tblheader.set(qn("w:val"), "true")
    trpr.append(tblheader)
    doc.add_paragraph().paragraph_format.space_after = Pt(2)


def add_toc(doc):
    p = doc.add_paragraph(style="Normal")
    p.paragraph_format.space_after = Pt(6)
    run = p.add_run()
    fld_begin = OxmlElement("w:fldChar")
    fld_begin.set(qn("w:fldCharType"), "begin")
    instr = OxmlElement("w:instrText")
    instr.set(qn("xml:space"), "preserve")
    instr.text = 'TOC \\o "1-2" \\h \\z \\u'
    fld_sep = OxmlElement("w:fldChar")
    fld_sep.set(qn("w:fldCharType"), "separate")
    holder = OxmlElement("w:t")
    holder.text = "（目录将在打开时更新）"
    fld_end = OxmlElement("w:fldChar")
    fld_end.set(qn("w:fldCharType"), "end")
    run._r.append(fld_begin)
    run._r.append(instr)
    run._r.append(fld_sep)
    run._r.append(holder)
    run._r.append(fld_end)


def main():
    text = CONTENT.read_text(encoding="utf-8")
    lines = text.splitlines()

    doc = Document(str(SRC))
    clear_body(doc)

    # ---------- cover ----------
    cover = [l[len("@COVER "):].strip() for l in lines if l.startswith("@COVER")]
    for i, item in enumerate(cover):
        p = doc.add_paragraph(style="Normal")
        p.alignment = WD_ALIGN_PARAGRAPH.CENTER
        pf = p.paragraph_format
        pf.space_before = Pt(60 if i == 0 else 6)
        pf.space_after = Pt(6 if i == 0 else 4)
        pf.line_spacing = 1.2
        run = p.add_run(item if item else " ")
        size = 26 if i == 0 else (15 if i == 1 else 11)
        bold = i <= 1
        set_run_font(run, name="宋体", size=size, bold=bold, color=RGBColor(0x1A, 0x1A, 0x1A))
    # date block extra spacing before 版本
    doc.add_paragraph()

    # ---------- toc ----------
    p = doc.add_paragraph(style="Normal")
    p.alignment = WD_ALIGN_PARAGRAPH.CENTER
    p.paragraph_format.space_before = Pt(30)
    p.paragraph_format.space_after = Pt(10)
    run = p.add_run("目　录")
    set_run_font(run, name="宋体", size=16, bold=True)
    add_toc(doc)
    doc.add_paragraph().add_run().add_break(WD_BREAK.PAGE)

    # ---------- body ----------
    i = 0
    while i < len(lines):
        line = lines[i]
        stripped = line.strip()
        if not stripped:
            i += 1
            continue
        if stripped.startswith("```"):
            i += 1
            code = []
            while i < len(lines) and not lines[i].strip().startswith("```"):
                code.append(lines[i].rstrip())
                i += 1
            i += 1
            add_code(doc, code)
            continue
        if stripped.startswith("|"):
            rows = []
            while i < len(lines) and lines[i].strip().startswith("|"):
                raw = lines[i].strip()
                cells = [c.strip() for c in raw.strip("|").split("|")]
                if all(re.fullmatch(r"[-: ]*", c) for c in cells):
                    i += 1
                    continue
                rows.append(cells)
                i += 1
            add_table(doc, rows)
            continue
        if stripped.startswith("### "):
            p = doc.add_paragraph(style="Normal")
            p.paragraph_format.space_before = Pt(10)
            p.paragraph_format.space_after = Pt(4)
            run = p.add_run(stripped[4:])
            set_run_font(run, name="宋体", size=11.5, bold=True)
            i += 1
            continue
        if stripped.startswith("## "):
            p = doc.add_paragraph(style="heading 2")
            p.paragraph_format.space_before = Pt(10)
            p.paragraph_format.space_after = Pt(6)
            for run in list(p.runs):
                run.text = ""
            run = p.add_run(stripped[3:])
            set_run_font(run, name="宋体", size=13, bold=True)
            i += 1
            continue
        if stripped.startswith("# "):
            p = doc.add_paragraph(style="heading 1")
            p.paragraph_format.space_before = Pt(16)
            p.paragraph_format.space_after = Pt(8)
            run = p.add_run(stripped[2:])
            set_run_font(run, name="宋体", size=16, bold=True)
            i += 1
            continue
        if stripped.startswith("- "):
            add_bullet(doc, stripped[2:])
            i += 1
            continue
        # ordinary paragraph: join following non-empty, non-special lines
        buf = [stripped]
        i += 1
        while i < len(lines):
            nxt = lines[i].strip()
            if (not nxt) or nxt.startswith(("#", "```", "|", "- ")):
                break
            buf.append(nxt)
            i += 1
        add_body(doc, "".join(buf), indent=False)

    doc.save(str(OUT))
    print(f"saved: {OUT}")


if __name__ == "__main__":
    main()
