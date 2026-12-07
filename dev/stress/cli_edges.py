import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PNB = ROOT.parent.parent / "target" / "debug" / "pnb.exe"
CASES = [
    [],
    ["--help"],
    ["check"],
    ["check", "--project"],
    ["check", "no-such-file.pnb"],
    ["run", "no-such-file.pnb"],
    ["build", "no-such-file.pnb"],
    ["new"],
    ["new", "unknown-kind", "X"],
    ["check", "--backend", "nope", "stress/deep_20.pnb"],
    ["check", "--config", "Nope", "--project", "stress/bad_projects/entry_missing.pnbproj"],
    ["--no-such-flag"],
    ["check", "src"],
]
for args in CASES:
    try:
        r = subprocess.run([str(PNB)] + args, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=15, cwd=str(ROOT.parent))
        out = (r.stdout or "") + (r.stderr or "")
        print(f"=== {args} exit={r.returncode} panic={'panicked' in out} len={len(out)}")
        print("\n".join(out.strip().splitlines()[:4]))
    except subprocess.TimeoutExpired:
        print(f"=== {args} TIMEOUT")
