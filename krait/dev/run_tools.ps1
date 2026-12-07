# 工具链验收（规范 16.2 / 16.4 / 11.6 / 15 章）
# 一条命令跑完：fmt 幂等、doc 出文档、pkg 锁文件、cbyte 清单校验、molt 转换后能编能跑。
# 任一关不过就非零退出。失败用 throw（不要用 exit，exit 会把整个脚本提前结束）。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot          # krait\
$kc = Join-Path $root 'target\debug\kc.exe'
$molt = Join-Path $root 'target\debug\molt.exe'
$fail = 0

function Step($name, [scriptblock]$body) {
    Write-Host "== $name ==" -ForegroundColor Cyan
    try {
        & $body
        Write-Host "  ok   $name" -ForegroundColor Green
    } catch {
        Write-Host "  FAIL $name：$_" -ForegroundColor Red
        $script:fail++
    }
}

Push-Location $root
try {
    Step 'kc fmt --check（21.5 关四：格式化幂等）' {
        & $kc fmt dev --check | Out-Null
    }

    Step 'kc doc 生成 Markdown 并含 space/def' {
        $out = Join-Path $env:TEMP 'krait_api_check.md'
        & $kc doc dev\examples\ch18_baily.krt -o $out | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'kc doc 失败' }
        $t = Get-Content $out -Raw
        if ($t -notmatch 'space Baily') { throw '文档里没有 space Baily' }
        if ($t -notmatch 'def add') { throw '文档里没有 def add' }
    }

    Step 'kc pkg lock + verify（16.4）' {
        & $kc pkg lock dev\pkg\demo_app | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'pkg lock 失败' }
        & $kc pkg verify dev\pkg\demo_app | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'pkg verify 失败' }
    }

    Step 'kc pkg 拒绝 *（K-P001）' {
        & $kc pkg lock dev\pkg\bad_app 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 1) { throw '应报 K-P001 并退出 1' }
    }

    Step 'kc pkg 报 K-P002（依赖只有版本没有 path）' {
        $o = & $kc pkg lock dev\pkg\unresolved 2>&1 | Out-String
        if ($LASTEXITCODE -ne 1) { throw '应退出 1' }
        if ($o -notmatch 'K-P002') { throw "应报 K-P002，实际：$o" }
    }

    Step 'kc pkg 报 K-P003（清单不是键 = 值）' {
        $o = & $kc pkg verify dev\pkg\broken_toml 2>&1 | Out-String
        if ($LASTEXITCODE -ne 1) { throw '应退出 1' }
        if ($o -notmatch 'K-P003') { throw "应报 K-P003，实际：$o" }
    }

    Step 'kc pkg 报 K-P004（锁文件与清单不一致）' {
        $o = & $kc pkg verify dev\pkg\stale_lock 2>&1 | Out-String
        if ($LASTEXITCODE -ne 1) { throw '应退出 1' }
        if ($o -notmatch 'K-P004') { throw "应报 K-P004，实际：$o" }
    }

    Step 'kc cbyte pack/check（11.6）' {
        & $kc cbyte pack dev\cbyte\demo.cbyt.json dev\cbyte\demo.obj -o dev\cbyte\demo.cbyt | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'pack 失败' }
        & $kc cbyte check dev\cbyte\demo.cbyt | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'check 失败' }
    }

    Step 'kc cbyte 报 K-F040（符号缺失 + 尺寸不符）' {
        & $kc cbyte pack dev\cbyte\bad.cbyt.json dev\cbyte\demo.obj -o dev\cbyte\bad.cbyt | Out-Null
        $o = & $kc cbyte check dev\cbyte\bad.cbyt 2>&1
        $code = $LASTEXITCODE
        if ($code -ne 1) { throw "应退出 1，实际 $code" }
        if (($o -join "`n") -notmatch 'K-F040') { throw '没有 K-F040' }
    }

    Step 'molt convert + 产物能编能跑（15 章）' {
        & $molt convert dev\molt\src dev\molt\out --level auto | Out-Null
        if (-not (Test-Path dev\molt\out\.molt.json)) { throw '没有 .molt.json' }
        & $kc check dev\molt\out\a_clean.krt | Out-Null
        if ($LASTEXITCODE -ne 0) { throw '产物编不过' }
        $o = & $kc run dev\molt\out\a_clean.krt
        if ($LASTEXITCODE -ne 0) { throw '产物跑不起来' }
        if (($o -join ',') -ne 'big,0,1,2') { throw "运行输出不对：$($o -join ',')" }
    }

    Step '16.1 kc index 建索引且 --check 一致' {
        & $kc index dev\examples\runnable | Out-Null
        if ($LASTEXITCODE -ne 0) { throw '建索引失败' }
        $idx = 'dev\examples\runnable\.krait-index.json'
        if (-not (Test-Path $idx)) { throw '没有 .krait-index.json' }
        $json = Get-Content $idx -Raw
        if ($json -notmatch '"kind": "space"' -or $json -notmatch '"kind": "func"') { throw '索引里没有 space/func 条目' }
        & $kc index dev\examples\runnable --check | Out-Null
        if ($LASTEXITCODE -ne 0) { throw '--check 不一致' }
    }

    Step '16.1 kc run --break 停在断点' {
        $o = (& $kc run dev\spec\run\t_closure.krt --break 14) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw '带断点运行失败' }
        if ($o -notmatch '断点命中：第 14 行') { throw "没有命中断点：$o" }
        if ($o -notmatch 'T.Closure.main') { throw "断点没报函数名：$o" }
        if ($o -match 'closure ok') { throw '停在断点后不该继续跑完' }
    }
    Step '16.2 kc build/run 接受 .kproj：整工程一份 UMBX，跨文件同名 space 合并' {
        & $kc build dev\proj\demo.kproj | Out-Null
        if ($LASTEXITCODE -ne 0) { throw '工程构建失败' }
        if (-not (Test-Path dev\proj\demo.umbx)) { throw '工程没有产出一份 demo.umbx' }
        if (Test-Path dev\proj\main\a.umbx) { throw '不该再按源文件逐个产出' }
        $o = (& $kc run dev\proj\demo.kproj) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "工程运行失败：$o" }
        # twice 在 a.krt 里，main 在 b.krt 里：能调通就说明声明是先收齐再查的
        if ($o -notmatch 'twice\(3\)=6 proj ok') { throw "工程运行输出不对：$o" }
        # `--` 之后原样当 argv：断点停在 print 那一行（b.krt 第 7 行）时才看得见参数表
        $o2 = (& $kc run dev\proj\demo.kproj -- --break 7) -join "`n"
        if ($o2 -notmatch 'external_in（2 个）') { throw "-- 之后的参数没原样传进去：$o2" }
        if ($o2 -notmatch '参数\[0\] = --break') { throw "-- 之后的 --break 被当成开关了：$o2" }
        # 合并冲突：两份同签名实现
        $o3 = (& $kc check dev\proj\bad_dup.kproj 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 1) { throw "跨文件重复实现应该退出 1：$o3" }
        if ($o3 -notmatch 'K-M001') { throw "跨文件重复实现没报 K-M001：$o3" }
        # 一个工程只能是一个模块
        $o4 = (& $kc check dev\proj\bad_mod.kproj 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 1) { throw "模块名不一致应该退出 1：$o4" }
        if ($o4 -notmatch 'K-M002') { throw "模块名不一致没报 K-M002：$o4" }
    }
    Step '20.1 krait.toml 依赖链接入 build/check：递归整图、逐包产出、模块头写 deps' {
        $o = (& $kc check dev\deps\root\rootpkg.kproj) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "依赖工程检查失败：$o" }
        if ($o -notmatch '依赖 liba 0\.1\.0：1 个源文件，0 个错误') { throw "没有检查直接依赖：$o" }
        if ($o -notmatch '依赖 libb 0\.2\.0：1 个源文件，0 个错误') { throw "没有递归检查二级依赖：$o" }
        New-Item -ItemType Directory -Force dev\build\depstest | Out-Null
        $o2 = (& $kc build dev\deps\root\rootpkg.kproj -o dev\build\depstest) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "依赖工程构建失败：$o2" }
        foreach ($n in 'rootpkg', 'liba', 'libb') {
            if (-not (Test-Path "dev\build\depstest\$n.umbx")) { throw "没有产出 $n.umbx：$o2" }
        }
        if ($o2 -notmatch '1 个依赖') { throw "根模块头没记直接依赖数：$o2" }
        $d = (& $kc disasm dev\build\depstest\rootpkg.umbx) -join "`n"
        if ($d -notmatch 'dep liba 0\.1\.0') { throw "UMBX 头里没有 dep 行：$d" }
        $d2 = (& $kc disasm dev\build\depstest\liba.umbx) -join "`n"
        if ($d2 -notmatch '"Twice"') { throw "依赖包产物里没有自己的函数：$d2" }
    }
    Step '10.1 回收策略没有开关：test / run 都拒绝 --gc-override' {
        $o = (& $kc test dev\bcl\bcl_list.test.krt --gc-override arc-gc 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 2) { throw "test 应该拒绝 --gc-override 并退出 2：$o" }
        if ($o -notmatch '由编译器按语言选定') { throw "test 拒绝信息不对：$o" }
        $o2 = (& $kc run dev\spec\run\t_dei.krt --gc-override arc-gc 2>&1) -join "`n"
        if ($LASTEXITCODE -ne 2) { throw "run 应该拒绝 --gc-override 并退出 2：$o2" }
        if ($o2 -notmatch '由编译器按语言选定') { throw "run 拒绝信息不对：$o2" }
    }
    Step '16.1 kc run --step 单步 + external_in + 对象 id' {
        $o = (& $kc run dev\spec\run\t_dei.krt --step 12) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw '单步运行失败' }
        if ($o -notmatch '步 1：第 \d+ 行') { throw "没有逐步位置：$o" }
        if ($o -notmatch '单步停止') { throw "没有单步停止行：$o" }
        if ($o -notmatch '局部 \$new\[' -and $o -notmatch '局部 r\[') { throw "局部没有名字：$o" }
        if ($o -notmatch 'external_in：0 个') { throw "没有 external_in 段：$o" }
        if ($o -notmatch '对象 id（共 1 个）：1:Res') { throw "对象 id 不对：$o" }
        $o2 = (& $kc run dev\spec\run\t_closure.krt a b --break 14) -join "`n"
        if ($o2 -notmatch 'external_in（2 个）') { throw "调试参数漏进 argv：$o2" }
        if ($o2 -notmatch '参数\[0\] = a') { throw "参数没打出来：$o2" }
    }
    Step '16.1 Antumbra IDE（一个窗口既能开 Penumbra 也能开 Krait）' {
        # 旧的外壳是 antumbra.ps1 + ant.cmd；现在统一成原生 exe，直接编出来验。
        $repo = Split-Path -Parent $root
        & cargo build --quiet --manifest-path (Join-Path $repo 'Cargo.toml') --bin antumbra
        if ($LASTEXITCODE -ne 0) { throw 'antumbra 构建失败' }
        $exe = Join-Path $repo 'target\debug\antumbra.exe'
        if (-not (Test-Path $exe)) { throw '没有产出 antumbra.exe' }
        # 不允许退回“两个工程字段并存”的旧结构，双语言必须共用一个工作区。
        $src = Get-Content (Join-Path $repo 'src\bin\antumbra.rs') -Raw
        if ($src -match 'krait_project:\s*Option') { throw 'IDE 仍有 krait_project 双字段' }
        if ($src -notmatch 'enum Workspace') { throw 'IDE 没有统一工作区模型' }
        if ($src -notmatch 'fn rename_apply_to') { throw 'IDE 没有工程级改名' }
    }
    Step 'molt check 给出 A/B/C 分级' {
        $o = (& $molt check dev\molt\src) -join "`n"
        if ($o -match 'A 1' -and $o -match 'B 1' -and $o -match 'C 1') { return }
        throw "分级不对：$o"
    }
}
finally {
    Pop-Location
}

if ($fail -eq 0) {
    Write-Host "`n工具链验收通过（16 关）" -ForegroundColor Green
    exit 0
} else {
    Write-Host "`n失败 $fail 关" -ForegroundColor Red
    exit 1
}
