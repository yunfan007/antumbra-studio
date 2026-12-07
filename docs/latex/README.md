# 规范书的 LaTeX 排版源

`docs/Penumbra-语言规范-v1.0.pdf` 由本目录的脚本生成：

```powershell
pwsh -NoProfile -File build-spec.ps1
```

流水线：`Penumbra-语言规范-v1.0.docx` → markdown → 清洗（去自带目录、区分代码块与引用、标题去手写编号、表格改 tabularx）→ LaTeX → `xelatex` ×3 → PDF。

依赖：Pandoc、MiKTeX（xelatex + ctex + listings + tabularx）。脚本默认在当前目录的上一级找 `Penumbra-语言规范-v1.0.docx`，不在仓库内分发。

- `main.tex`：版式（ctexbook、封面、前言、页眉页脚、代码块样式）
- `build-spec.ps1`：转换与清洗流水线