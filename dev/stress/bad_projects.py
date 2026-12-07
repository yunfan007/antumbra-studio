import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PNB = ROOT.parent.parent / "target" / "debug" / "pnb.exe"
D = ROOT / "bad_projects"
D.mkdir(exist_ok=True)
(D / "src").mkdir(exist_ok=True)
(D / "src" / "a.pnb").write_text(
    "namespace x;\nResult<(), WinError> Main() { return Ok(()); }\n", encoding="utf-8"
)

cases = {
    "empty.pnbproj": "",
    "bad_syntax.pnbproj": "[project\nname = \"x\"",
    "no_entry.pnbproj": "[project]\nname = \"x\"\n[paths]\nsources = [\"src\"]",
    "entry_missing.pnbproj": "[project]\nname = \"x\"\nentry = \"nope.pnb\"\n[paths]\nsources = [\"src\"]",
    "unknown.pnbproj": "[project]\nname = \"x\"\nentry = \"src/a.pnb\"\nweird = 1\n[paths]\nsources = [\"src\"]",
    "dup.pnbproj": "[project]\nname = \"x\"\nname = \"y\"\nentry = \"src/a.pnb\"\n[paths]\nsources = [\"src\"]",
    "bad_source.pnbproj": "[project]\nname = \"x\"\nentry = \"src/a.pnb\"\n[paths]\nsources = [\"missing\"]",
    "bad_config.pnbproj": "[project]\nname = \"x\"\nentry = \"src/a.pnb\"\ndefault_config = \"Nope\"\n[paths]\nsources = [\"src\"]",
    "bad_array.pnbproj": "[project]\nname = \"x\"\nentry = \"src/a.pnb\"\n[paths]\nsources = [1, 2]\n",
    "bad_output.pnbproj": "[project]\nname = \"x\"\nentry = \"src/a.pnb\"\n[paths]\nsources = [\"src\"]\noutput = \"\"\n",
}
for name, text in cases.items():
    (D / name).write_text(text, encoding="utf-8")

for p in sorted(D.glob("*.pnbproj")):
    r = subprocess.run([str(PNB), "check", "--project", str(p)], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=10)
    out = (r.stdout or "") + (r.stderr or "")
    print(f"=== {p.name} exit={r.returncode} panic={'panicked' in out}")
    print("\n".join(out.strip().splitlines()[-3:]))
