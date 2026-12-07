import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PNB = ROOT.parent.parent / "target" / "debug" / "pnb.exe"
OUT = ROOT / "large"
OUT.mkdir(exist_ok=True)


def write(name: str, text: str) -> Path:
    p = OUT / name
    p.write_text(text, encoding="utf-8")
    return p


def run(label: str, args, timeout=40):
    t = time.time()
    try:
        r = subprocess.run(
            [str(PNB)] + args,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            cwd=str(ROOT),
        )
        out = (r.stdout or "") + (r.stderr or "")
        status = "panic" if "panicked" in out or r.returncode == 101 else str(r.returncode)
        print(f"{label:24} exit={status:5} {time.time()-t:6.2f}s {out.strip().splitlines()[-1][:90] if out.strip() else ''}")
        if "panicked" in out:
            print(out[-500:])
        return r
    except subprocess.TimeoutExpired:
        print(f"{label:24} TIMEOUT {time.time()-t:6.2f}s")
        return None


def main():
    depth = 2000
    p = write("deep_parens.pnb", "namespace large.deep;\nResult<(), WinError> Main() {\n    let x = " + "(" * depth + "1" + ")" * depth + ";\n    return Ok(());\n}\n")
    run("deep_parens", ["check", str(p)])

    depth = 800
    body = "".join("if (x == 0) {\n" for _ in range(depth)) + "x = x + 1;\n" + "}\n" * depth
    p = write("deep_if.pnb", "namespace large.deepif;\nResult<(), WinError> Main() {\n    let x = 0;\n" + body + "    return Ok(());\n}\n")
    run("deep_if", ["check", str(p)])

    n = 50000
    p = write("many_stmts.pnb", "namespace large.stmts;\nResult<(), WinError> Main() {\n    let x = 0;\n" + "".join("    x = x + 1;\n" for _ in range(n)) + "    return Ok(());\n}\n")
    run("many_stmts_check", ["check", str(p)])
    run("many_stmts_run", ["run", str(p)], timeout=60)

    n = 4000
    fs = "".join(f"int F{i}(int x) {{ return x + {i}; }}\n" for i in range(n))
    p = write("many_funcs.pnb", "namespace large.funcs;\n" + fs + "Result<(), WinError> Main() { return Ok(()); }\n")
    run("many_funcs_check", ["check", str(p)], timeout=60)

    n = 500000
    p = write("long_string.pnb", 'namespace large.str;\nusing System.Console as con;\nResult<(), WinError> Main() {\n    con.WriteLine(w"' + "a" * n + '");\n    return Ok(());\n}\n')
    run("long_string_check", ["check", str(p)])
    run("long_string_run", ["run", str(p)], timeout=60)

    name = "x" * 2000
    p = write("long_ident.pnb", f"namespace large.ident;\nResult<(), WinError> Main() {{\n    let {name} = 1;\n    return Ok(());\n}}\n")
    run("long_ident", ["check", str(p)])

    p = write("unicode_source.pnb", "namespace 大.深;\nusing System.Console as con;\nResult<(), WinError> Main() {\n    let 变量 = w\"值\";\n    con.WriteLine(变量);\n    return Ok(());\n}\n")
    run("unicode_source", ["check", str(p)])
    run("unicode_source_run", ["run", str(p)])


if __name__ == "__main__":
    main()
