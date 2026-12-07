"""按编译器 XL-E006 诊断批量补 `move` 前缀（借用实参必须显式 move）。

用法：python dev/tools/add_move.py <目录或文件>... [--pnb target/debug/pnb.exe]
脚本会反复编译、读取诊断、在报告行首补 `move `，直到不再产生 XL-E006。
只处理“整行就是实参”的常见写法（诊断只会对 place 触发）。
"""

import re
import subprocess
import sys
from pathlib import Path

DIAG = re.compile(r"^(.*\.pnb):(\d+):\s*error\[XL-E006\]")


def run_check(pnb: str, file: Path) -> list[tuple[str, int]]:
    r = subprocess.run(
        [pnb, "check", str(file)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    out = (r.stdout or "") + (r.stderr or "")
    hits = []
    for line in out.splitlines():
        m = DIAG.match(line.strip())
        if m:
            hits.append((m.group(1), int(m.group(2))))
    return hits


def patch_line(path: str, lineno: int) -> bool:
    # 编译器把内置 BCL 报成 `<builtin>/bcl/xxx.pnb`，落盘位置在 src/bcl/xxx.pnb。
    if path.startswith("<builtin>/bcl/"):
        path = "src/bcl/" + path[len("<builtin>/bcl/"):]
    p = Path(path)
    if not p.exists():
        return False
    lines = p.read_text(encoding="utf-8").splitlines(keepends=True)
    if lineno - 1 >= len(lines):
        return False
    raw = lines[lineno - 1]
    body = raw.rstrip("\r\n")
    lead = body[: len(body) - len(body.lstrip())]
    core = body[len(lead):]
    if core.startswith("move "):
        return False
    lines[lineno - 1] = lead + "move " + core + raw[len(body):]
    p.write_text("".join(lines), encoding="utf-8")
    return True


def collect(targets: list[str]) -> list[Path]:
    files: list[Path] = []
    for t in targets:
        p = Path(t)
        if p.is_dir():
            files.extend(sorted(p.rglob("*.pnb")))
        elif p.suffix == ".pnb":
            files.append(p)
    return files


def main() -> int:
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    pnb = "target/debug/pnb.exe"
    if "--pnb" in sys.argv:
        pnb = sys.argv[sys.argv.index("--pnb") + 1]
    files = collect(args)
    if not files:
        print("没有找到 .pnb 文件")
        return 1
    for _ in range(6):
        changed = 0
        for f in files:
            for path, lineno in run_check(pnb, f):
                if patch_line(path, lineno):
                    changed += 1
        if not changed:
            break
        print(f"本轮补 move：{changed} 处")
    remain = 0
    for f in files:
        remain += len(run_check(pnb, f))
    print(f"剩余 XL-E006：{remain} 处（扫描 {len(files)} 个文件）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
