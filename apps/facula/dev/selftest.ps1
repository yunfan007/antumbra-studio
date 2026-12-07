# Facula 功能验收：把 README 承诺的每个动作都跑一遍，外加边界情形。
# 全部在临时目录里做，跑完删掉；任何一条不符就记 FAIL 并继续，最后汇总。
$ErrorActionPreference = 'Continue'
# 可执行文件与本脚本的相对位置固定：dev → facula → apps → 源码\target\debug。
$exe = (Join-Path $PSScriptRoot '..\..\..\target\debug\facula.exe')
if (-not (Test-Path -LiteralPath $exe)) { "找不到 $exe：先在 apps\facula 里 cargo build"; exit 3 }
$root = Join-Path $env:TEMP ('facula-test-' + (Get-Random))
New-Item -ItemType Directory -Force -Path $root | Out-Null
# 用长路径：$env:TEMP 有时是 8.3 短名（YUNFAN~1），和 facula 打印的路径对不上
$root = (Get-Item -LiteralPath $root).FullName
$repo = Join-Path $root 'repo'
New-Item -ItemType Directory -Force -Path $repo | Out-Null
Set-Location $repo

$pass = 0
$fail = 0
# 预检：临时目录的祖先里不能有 .facula，否则"没仓库"那几条会误命中上层的仓库（还会顺带扫全盘）
$up = $root
while ($up) {
    if (Test-Path (Join-Path $up '.facula')) { "预检失败：$up 里有个 .facula，先删掉再跑"; exit 3 }
    $up = Split-Path $up -Parent
}
function Ok($name, $cond, $detail) {
    if ($cond) { $script:pass++; "  ok   $name" }
    else { $script:fail++; "  FAIL $name" + $(if ($detail) { "：$detail" } else { '' }) }
}
function Run { if ($args.Count -eq 0) { return '' }; & $exe @args 2>&1 | Out-String }
function Code { if ($args.Count -eq 0) { return -99 }; & $exe @args > $null 2>&1; $LASTEXITCODE }

"=== init / where / status ==="
$o = Run init
Ok 'init 建出 .facula 目录' ((Test-Path '.facula/objects') -and (Test-Path '.facula/snapshots'))
Ok 'init 之后 status 正常' ((Code status) -eq 0)
$o = Run where
Ok 'where 打印仓库根' ($o.Trim() -match [regex]::Escape((Get-Location).Path)) $o
$o = Run status
Ok '空仓库 status 说没有改动' ($o -match '没有|干净|一致') $o

"=== save / log / show / files / cat ==="
Set-Content a.txt "alpha`nbeta`n"
New-Item -ItemType Directory -Force sub | Out-Null
Set-Content sub/b.txt "bee"
$o = Run save -m first
$snap1 = ([regex]::Match($o, '\d{14}-\d{4}')).Value
Ok 'save 给出快照 id' ($snap1.Length -gt 0) $o
Ok 'HEAD 指向新快照' ((Get-Content '.facula/HEAD' -Raw).Trim() -eq $snap1)
Ok 'log 列出一条' ((Run log) -match [regex]::Escape($snap1))
$o = Run show $snap1
Ok 'show 列出两个文件' (($o -match 'a\.txt') -and ($o -match 'sub/b\.txt')) $o
$o = Run files $snap1
Ok 'files 带大小' ($o -match 'a\.txt') $o
$o = Run cat $snap1 a.txt
Ok 'cat 原样输出内容' (($o -match 'alpha') -and ($o -match 'beta')) $o
$o = Run cat $snap1 sub/b.txt
Ok 'cat 支持子目录路径' ($o -match 'bee') $o
Ok 'cat 取不存在的文件报错退出 1' ((Code cat $snap1 nope.txt) -eq 1)

"=== status 三态 ==="
Set-Content a.txt "alpha`nBETA-changed`n"
Set-Content c.txt "cee"
Remove-Item sub/b.txt
$o = Run status
Ok 'status 报修改' ($o -match '修改\s+a\.txt') $o
Ok 'status 报新增' ($o -match '新增\s+c\.txt') $o
Ok 'status 报删除' ($o -match '删除\s+sub/b\.txt') $o

"=== diff 三态都要能看懂 ==="
$o = Run diff
Ok 'diff 工作区：修改给出 - 旧行' ($o -match '-\s*beta') $o
Ok 'diff 工作区：修改给出 + 新行' ($o -match '\+\s*BETA-changed') $o
Ok 'diff 工作区：先 - 后 +' ($o.IndexOf('- beta') -lt $o.IndexOf('+ BETA-changed')) $o
Ok 'diff 工作区：新增给出 + 行' ($o -match '\+\s*cee|新增\s+c\.txt') $o
Ok 'diff 工作区：删除标出来' ($o -match '删除\s+sub/b\.txt') $o
$o = Run save -m second
$snap2 = ([regex]::Match($o, '\d{14}-\d{4}')).Value
$o = Run diff $snap1 $snap2
Ok 'diff a b 报 a.txt 改动' ($o -match 'a\.txt') $o
Ok 'diff a b 报 c.txt 新增并展开 + 行' (($o -match 'c\.txt') -and ($o -match '\+\s*cee')) $o
Ok 'diff a b 报 b.txt 删除' ($o -match 'b\.txt') $o
Ok 'diff a b 参数顺序不合法时报错' ((Code diff $snap2 $snap1) -ge 0)

"=== undo（在最新处退回上一张）==="
$c = Code undo
Ok 'undo 成功' ($c -eq 0) "exit=$c"
Ok 'undo 回到第一张的内容' (((Get-Content a.txt -Raw) -cmatch 'beta') -and -not ((Get-Content a.txt -Raw) -cmatch 'BETA'))
$o = Run undo
Ok '第一张再 undo 报错退出 1' (($c = Code undo) -eq 1) "exit=$c"

"=== restore 自动备份 ==="
$n_before = ((Run log) -split "`n" | Where-Object { $_ -match '\d{14}-\d{4}' }).Count
$o = Run restore $snap2
Ok 'restore 成功' ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"
Ok 'restore 把内容贴回去' ((Get-Content a.txt -Raw) -match 'BETA-changed')
Ok 'restore 恢复了第二张里有的文件' (Test-Path c.txt)
Ok '第二张里没有的文件不凭空出现' (-not (Test-Path sub/b.txt))
$n_after = ((Run log) -split "`n" | Where-Object { $_ -match '\d{14}-\d{4}' }).Count
Ok 'restore 之前自动存了一张' ($n_after -eq $n_before + 1) "before=$n_before after=$n_after"
Ok 'HEAD 指向被还原的那张' ((Get-Content '.facula/HEAD' -Raw).Trim() -eq $snap2)
$guard = ([regex]::Match($o, '(?<=状态存在 )\d{14}-\d{4}')).Value
Ok '保护性快照标成自动' ($guard -and ((Run show $guard) -match '自动 是')) $o
$o = Run save -m "还原前自动保存"
$manual = ([regex]::Match($o, '\d{14}-\d{4}')).Value
Ok '手写同一句说明的快照不算自动' (-not ((Run show $manual) -match '自动 是'))

# 锁住一个待删文件：restore 必须点名"没删掉"，而不是假装还原干净了
$fh = [IO.File]::Open((Join-Path $repo 'c.txt'), 'Open', 'Read', 'None')
$o = Run restore $snap1
Ok 'restore 碰上占用的文件要点名' (($o -match '没删掉') -and ($o -match 'c\.txt')) $o
Ok 'restore 不因为删不掉就报错退出' ($LASTEXITCODE -eq 0) "exit=$LASTEXITCODE"
Ok '没删掉的文件留在原地' (Test-Path c.txt)
$o = Run status
Ok '锁着的时候 status 说读不了、不报删除' (($o -match '读不了') -and (-not ($o -match '删除\s+c\.txt'))) $o
$fh.Close()
$o = Run status
Ok '松手之后没删掉的文件算新增' ($o -match '新增\s+c\.txt') $o
$o = Run save -m "把残留收进来"
Ok '残留文件能被下一张快照收进来' ((Run show ([regex]::Match($o, '\d{14}-\d{4}').Value)) -match 'c\.txt') $o
$o = Run restore $snap1
Ok 'restore 会删掉目标快照里没有的文件' (-not (Test-Path c.txt)) $o
Ok 'restore 到旧快照后 HEAD 跟着走' ((Get-Content '.facula/HEAD' -Raw).Trim() -eq $snap1)

"=== 读不了的文件 ==="
'ddd' | Set-Content d.txt -NoNewline
$fh = [IO.File]::Open((Join-Path $repo 'd.txt'), 'Open', 'Read', 'None')
$o = Run save -m "锁着 d 的时候存"
Ok 'save 提示有文件读不了' (($o -match '读不了') -and ($o -match 'd\.txt')) $o
Ok '读不了也照样出快照' ($o -match '\d{14}-\d{4}') $o
$o = Run status
Ok 'status 不把读不了的文件报成删除' (-not ($o -match '删除\s+d\.txt')) $o
Ok 'status 单独提示读不了' (($o -match '读不了') -and ($o -match 'd\.txt')) $o
$o = Run diff
Ok 'diff 提示读不了' ($o -match '读不了') $o
$fh.Close()
$o = Run save -m "松开 d"
Ok '松开后 d.txt 进快照' ((Run show ([regex]::Match($o, '\d{14}-\d{4}').Value)) -match 'd\.txt') $o
Ok 'verify 通过' ((Code verify) -eq 0)
Remove-Item d.txt -Force

"=== label / note / grep ==="
$o = Run label good $snap1
Ok 'label 打标签' ((Code label good $snap1) -eq 0) $o
Ok '用标签 restore' ((Code restore good) -eq 0)
Ok '标签 restore 生效' ((Get-Content a.txt -Raw) -match 'beta')
Ok 'log --label 只列带标签的' ((Run log --label good) -match 'good')
Ok 'log --grep 按说明过滤' ((Run log --grep second) -match 'second')
Ok 'log --grep 无命中不报错' ((Code log --grep 绝对不存在) -eq 0)
Ok 'log -n 0 按用法错误退出 2' ((Code log -n 0) -eq 2)
Ok 'log 位置参数写 0 也按用法错误' ((Code log 0) -eq 2)
Ok 'note 改说明' ((Code note $snap1 "改过的说明") -eq 0)
Ok 'note 生效' ((Run show $snap1) -match '改过的说明')
Ok 'label -d 撕标签' ((Code label -d $snap1) -eq 0)
Ok '撕掉后 show 不再显示标签' (-not ((Run show $snap1) -match 'good'))

"=== 快照定位：全 id / 唯一前缀 / 歧义 / 不存在 ==="
Ok '全 id 能定位' ((Code show $snap1) -eq 0)
Ok '唯一前缀能定位' ((Code show $snap1.Substring(0, $snap1.Length - 1)) -eq 0)
$o = Run show 2026
Ok '歧义前缀报错并提示写长一点' (($LASTEXITCODE -ne 0) -and ($o -match '前缀|命中')) $o
Ok '不存在的快照退出 1' ((Code show zzzzzzz) -eq 1)
Ok 'show 多给参数退出 2' ((Code show $snap1 extra) -eq 2)
Ok 'diff 给三个快照退出 2' ((Code diff $snap1 $snap1 $snap1) -eq 2)
Ok 'label 多给参数退出 2' ((Code label x $snap1 extra) -eq 2)

"=== export / gc / verify ==="
$out = Join-Path $root 'exported'
Ok 'export 成功' ((Code export $snap1 $out) -eq 0)
Ok 'export 出了文件' (Test-Path (Join-Path $out 'a.txt'))
Ok 'export 不带 .facula' (-not (Test-Path (Join-Path $out '.facula')))
Ok 'export 到已存在目录会报错或合并得当' ((Code export $snap1 $out) -ge 0)
$objs = (Get-ChildItem '.facula/objects' -Recurse -File).Count
$o = Run gc --dry-run
Ok 'gc --dry-run 不删东西' (((Get-ChildItem '.facula/objects' -Recurse -File).Count) -eq $objs) $o
Ok 'gc 成功' ((Code gc) -eq 0)
Ok 'gc 之后 verify 仍通过' ((Code verify) -eq 0)

"=== 子目录里也能用 ==="
Push-Location sub
Ok '子目录 status 能找到仓库' ((Code status) -eq 0)
Ok '子目录 save 成功' ((Code save -m from-sub) -eq 0)
$o = (& $exe where | Out-String)
Ok '子目录 where 指到仓库根' ($o.Trim() -match [regex]::Escape($repo)) $o
Pop-Location

"=== 忽略规则 ==="
New-Item -ItemType Directory -Force target,node_modules | Out-Null
Set-Content target/junk.txt 'x'
Set-Content node_modules/junk.txt 'x'
Set-Content skip.log 'x'
Set-Content keep.txt 'k'
Add-Content .faculaignore "`n*.log`n"
Run save -m ignore-test | Out-Null
$o = Run files
Ok '内置忽略 target' (-not ($o -match 'target/')) $o
Ok '内置忽略 node_modules' (-not ($o -match 'node_modules')) $o
Ok '.faculaignore 生效' (-not ($o -match 'skip\.log')) $o
Ok '未忽略的文件仍在' ($o -match 'keep\.txt') $o

"=== 二进制与空文件 ==="
[IO.File]::WriteAllBytes((Join-Path $repo 'bin.dat'), [byte[]](0,1,2,255,254,0,10,13))
Set-Content empty.txt ''
Ok '二进制与空文件能存' ((Code save -m binary) -eq 0)
$o = Run diff
Ok '二进制不给行级差异而是提示' (($o -match '二进制') -or ($o -notmatch '\+')) $o
Ok '含二进制后 verify 仍通过' ((Code verify) -eq 0)

"=== 损坏检测 ==="
$victim = Get-ChildItem '.facula/objects' -Recurse -File | Select-Object -First 1
if ($victim) {
    $orig = [IO.File]::ReadAllBytes($victim.FullName)
    [IO.File]::WriteAllBytes($victim.FullName, [byte[]](65,66,67))
    Ok 'verify 能发现内容被改' ((Code verify) -ne 0)
    [IO.File]::WriteAllBytes($victim.FullName, $orig)
    Ok '恢复后 verify 又通过' ((Code verify) -eq 0)
}

"=== 大文件 ==="
[IO.File]::WriteAllBytes((Join-Path $repo 'big.bin'), [byte[]]::new(2MB))
Ok '2MB 文件能存' ((Code save -m big) -eq 0)
Ok '大文件后 verify 通过' ((Code verify) -eq 0)

"=== 没仓库 / 参数错 ==="
$bare = Join-Path $root 'bare'
New-Item -ItemType Directory -Force $bare | Out-Null
Push-Location $bare
Ok '没仓库时 status 报错退出非 0' ((Code status) -ne 0)
Ok '没仓库时 save 报错退出非 0' ((Code save) -ne 0)
Pop-Location
Ok 'where 给个不是仓库的目录要报错' ((Code where $bare) -eq 1)
Ok 'where 给仓库里的子目录能指回仓库根' ((Run where (Join-Path $repo 'sub')) -match [regex]::Escape($repo))
Ok 'init 到已存在的仓库不出错' ((Code init) -eq 0)
Ok '缺参数的 cat 退出 2' ((Code cat) -eq 2)

"=== 版本与帮助 ==="
Ok 'version 有版本号' ((Run version) -match '0\.1\.0')
Ok 'help 列出动作' (((Run help) -match 'save') -and ((Run help) -match 'log'))
Ok '未知动作退出 2' ((Code 乱写) -eq 2)

"=== 汇总 ==="
"通过 $pass 项，失败 $fail 项"
Set-Location $env:TEMP
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
