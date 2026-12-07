import random
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PNB = ROOT.parent.parent / "target" / "debug" / "pnb.exe"
OUT = ROOT / "fuzz"
OUT.mkdir(exist_ok=True)

TOKENS = [
    "namespace", "using", "fn", "let", "struct", "impl", "Result", "WinError",
    "Main", "return", "Ok", "Err", "if", "else", "while", "for", "switch",
    "case", "default", "break", "continue", "try", "catch", "finally",
    "List", "Dictionary", "WStr", "int", "bool", "uint64", "handle",
    "{", "}", "(", ")", "[", "]", ";", ":", ",", ".", "::", "=", "==",
    "+", "-", "*", "/", "%", "&&", "||", "?", "!", "<", ">", "<=", ">=",
    "\"x\"", "w\"文本\"", "0", "1", "-1", "0x10", "true", "false", "null",
    "// comment", "/* block */", "\n", "\n", "\n",
]


def mutate(text: str) -> str:
    chars = list(text)
    for _ in range(random.randint(1, 8)):
        if not chars:
            break
        op = random.random()
        if op < 0.4:
            i = random.randrange(len(chars))
            del chars[i]
        elif op < 0.7:
            i = random.randrange(len(chars))
            chars.insert(i, random.choice(TOKENS))
        else:
            i = random.randrange(len(chars))
            chars[i] = random.choice("{}()[];:=&|?<>/\\\"' \n")
    return "".join(chars)


def corpus():
    seeds = []
    for p in sorted((ROOT.parent / "examples").glob("*.pnb")):
        try:
            seeds.append(p.read_text(encoding="utf-8"))
        except UnicodeDecodeError:
            pass
    seeds += [
        "",
        "namespace x;",
        "namespace x;\nResult<(), WinError> Main() { return Ok(()); }",
        "namespace x;\nfn F() {}",
    ]
    yield from seeds


def make_random() -> str:
    head = "namespace fuzz.%d;\n" % random.randrange(10_000)
    body = ["Result<(), WinError> Main() {\n"]
    depth = 0
    for _ in range(random.randint(5, 40)):
        t = random.choice(TOKENS)
        body.append(t + random.choice([" ", "\n"]))
        if t == "{":
            depth += 1
        elif t == "}" and depth:
            depth -= 1
    body.append("\nreturn Ok(());\n}\n")
    return head + "".join(body)


def main():
    random.seed(20261129)
    count = int(sys.argv[1]) if len(sys.argv) > 1 else 260
    cases = []
    seeds = list(corpus())
    for i in range(count):
        if i < count * 46 // 100:
            text = mutate(random.choice(seeds))
        elif i < count * 77 // 100:
            text = make_random()
        else:
            text = "namespace fuzz.%d;\n" % i + "".join(
                random.choice(TOKENS) for _ in range(random.randint(10, 400))
            )
        cases.append((f"fuzz_{i:03d}.pnb", text))
    bad = []
    for name, text in cases:
        path = OUT / name
        path.write_text(text, encoding="utf-8", errors="replace")
        try:
            r = subprocess.run(
                [str(PNB), "check", str(path)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=8,
                cwd=str(ROOT),
            )
            out = (r.stdout or "") + (r.stderr or "")
            if "panicked" in out or r.returncode == 101:
                bad.append((name, "panic", r.returncode, out[-400:]))
            elif r.returncode not in (0, 1):
                bad.append((name, "exit", r.returncode, out[-400:]))
        except subprocess.TimeoutExpired:
            bad.append((name, "timeout", -1, ""))
    print(f"cases={len(cases)} bad={len(bad)}")
    for b in bad:
        print("BAD", b[0], b[1], b[2])
        print(b[3].replace("\n", " ")[:300])
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

