from pathlib import Path

n = 2000
text = "namespace t;\nusing System.Console as con;\nusing System.Text.Json as json;\nResult<(), WinError> Main() {\n    let v = json.Json::Valid(w\"" + "[" * n + "0" + "]" * n + "\");\n    con.WriteLineBool(v);\n    return Ok(());\n}\n"
Path("stress/json_deep.pnb").write_text(text, encoding="utf-8")
