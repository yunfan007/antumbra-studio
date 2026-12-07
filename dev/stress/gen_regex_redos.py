from pathlib import Path

p = "a" * 25 + "b"
text = (
    "namespace t;\n"
    "using System.Console as con;\n"
    "using System.Text.RegularExpressions as re;\n"
    "Result<(), WinError> Main() {\n"
    '    let p = w"(a+)+$";\n'
    f'    con.WriteLineBool(re.IsMatch(p, w"{p}"));\n'
    "    return Ok(());\n"
    "}\n"
)
Path("stress/regex_redos.pnb").write_text(text, encoding="utf-8")
