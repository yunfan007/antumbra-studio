//! 诊断码目录：`pnb explain PN-E002` 的来源。
//!
//! 编译器把码写在诊断里，读者拿码来这里查"它是什么意思、我该改哪"。每条固定三段：
//! 含义、改法一、改法二。**只写能落地的改法**，不写"请检查代码"这种空话。
//!
//! 与实现的一致性由 `dev/tests/check_diag_catalog.ps1` 守：源码里出现的每个码
//! 都必须在本表里有条目，反过来本表里的码也必须在源码里真实产生。

pub struct Entry {
    pub code: &'static str,
    /// 一句话：这个码在说什么。
    pub title: &'static str,
    /// 触发条件，写清"什么样的代码会撞上它"。
    pub detail: &'static str,
    pub fixes: [&'static str; 2],
}

pub static ENTRIES: &[Entry] = &[
    Entry {
        code: "PN-L001",
        title: "词法错误",
        detail: "字符不属于任何合法 token：字符串没闭合、非法转义、孤立的反引号等。",
        fixes: [
            "看诊断给的列号，把那一行的引号/反引号配平",
            "模板串用反引号 `$` 分隔，普通串用双引号，两者不能混用",
        ],
    },
    Entry {
        code: "PN-S001",
        title: "语法错误",
        detail: "token 序列拼不成产生式：缺分号、缺右括号、字段写成 C# 的 `int x;` 顺序等，都属于这一类。",
        fixes: [
            "按诊断指到的 token 往前看一个 token，九成是它前面少了 `;`、`)` 或 `}`",
            "字段声明写 `名字: 类型`，不写 `类型 名字;`（17.8 零兼容清单）",
        ],
    },
    Entry {
        code: "PN-T101",
        title: "废止的类型名",
        detail: "用了 int64/long/uint64 之类已废止的别名。Penumbra 只有一套类型名。",
        fixes: [
            "把 `long` 改成 `int`，`ulong` 改成 `uint`，`byte` 改成 `uint8`",
            "诊断里会给出建议名，直接照抄即可",
        ],
    },
    Entry {
        code: "PN-H001",
        title: "手写生命周期角色已废止",
        detail: "源码里写了 `[Root]`/`[Pinned]`/`[Retained]` 这类角色标注或旧的 handle 写法。",
        fixes: [
            "删掉角色标注，统一写 `handle<T>`：角色由编译器按值的来源与去向推断",
            "确实需要固定地址时用 `Pinned<T>` 并说明理由（内核持有地址）",
        ],
    },
    Entry {
        code: "PN-E001",
        title: "名字解析失败",
        detail: "局部变量、常量、类型、函数四类名字里都找不到这个名字。",
        fixes: [
            "先查拼写与大小写；Penumbra 标识符区分大小写",
            "跨模块使用要先 `using 模块 as 别名;`，再写 `别名.名字`",
        ],
    },
    Entry {
        code: "PN-E002",
        title: "类型不匹配",
        detail: "赋值、实参、返回值、条件表达式的类型和声明的不一致；字符串用 `+` 拼接也落在这里。",
        fixes: [
            "按诊断给出的\"期望/实际\"改一边；不要靠隐式转换猜",
            "字符串拼接用 `+=`，`+` 只用于数值；要拼新串就 `let s: WStr = a; s += b;`",
        ],
    },
    Entry {
        code: "PN-E003",
        title: "声明形状非法",
        detail: "泛型 struct 声明 deinit、静态成员写在实例上、枚举变体形状不对等声明级错误。",
        fixes: [
            "泛型 struct 不写 deinit；需要清理就包一层非泛型 struct",
            "对照规范第 4 章改声明头，诊断会指出是哪个修饰符不被接受",
        ],
    },
    Entry {
        code: "PN-E010",
        title: "容器构造缺少目标类型",
        detail: "`List::New()`/`Dictionary::New()` 没有上下文类型可推导。",
        fixes: [
            "写全声明：`List<int> xs = List::New();`",
            "作为实参时先落到局部变量，再传参",
        ],
    },
    Entry {
        code: "PN-E012",
        title: "投影参数缺少封送要求",
        detail: "调用投影函数时实参没有说明怎么封送（按值、按引用、按句柄），ABI 无法生成。",
        fixes: [
            "按投影签名传入对应类型的值，不要传裸整数",
            "需要裸指针时显式写 `ptr<T>` 并在 `unsafe` 块里传",
        ],
    },
    Entry {
        code: "PN-E013",
        title: "未知的 ABI 类型",
        detail: "投影签名里用了本语言不认识的 ABI 类型名。",
        fixes: [
            "改成投影清单里登记过的类型（见 `proj/*.pnbi` 的类型表）",
            "自定义结构体要在投影文件里先声明其 ABI 形状",
        ],
    },
    Entry {
        code: "PN-E014",
        title: "ABI 类型与语言类型不兼容",
        detail: "投影声明的 ABI 形状和语言侧的字段布局对不上（大小、对齐、字段顺序）。",
        fixes: [
            "按诊断指出的字段改语言侧声明，顺序与类型都要一致",
            "无法对齐时改用不透明句柄 `handle<void>` 传递",
        ],
    },
    Entry {
        code: "PN-E015",
        title: "返回 ABI 字符串的签名不对",
        detail: "投影返回字符串时，语言侧签名必须声明 `String` 或 `WStr`，否则所有权无处安放。",
        fixes: [
            "把返回类型改成 `WStr`（宽字符）或 `String`（窄字符）",
            "需要自己释放时改投影为\"调用方给缓冲区\"的形状",
        ],
    },
    Entry {
        code: "PN-E021",
        title: "导入的模块不存在",
        detail: "`using` 指向的模块不在这张整图里：既不是源文件模块，也不是已加载的类库。",
        fixes: [
            "把该模块的 .pnb 一起传给 `pnb build`，或先 `pnb build` 出 .pnbdll 再引用",
            "检查模块名拼写与命名空间前缀",
        ],
    },
    Entry {
        code: "PN-E022",
        title: "模块名重复",
        detail: "两个文件声明了同一个 `namespace`，链接期无法区分。",
        fixes: [
            "给其中一个文件换模块名，保持\"一文件一模块\"",
            "确实要拆分同一模块时，用 `link` 的多文件输入而不是各自声明同名 namespace",
        ],
    },
    Entry {
        code: "PN-E024",
        title: "类库模块与本项目模块同名",
        detail: "引用的 BCL 模块名和项目自己的模块撞名，名字解析会歧义。",
        fixes: [
            "给项目模块改名，避开 `System.*` 前缀",
            "或用 `using 模块 as 别名` 显式消歧",
        ],
    },
    Entry {
        code: "PN-E025",
        title: "类库类型与项目类型重名",
        detail: "项目里定义了和 BCL 同名的类型，`System.IO.File` 之类会解析到两个候选。",
        fixes: [
            "给项目类型改名，不要占用 BCL 的短名",
            "必须同名时全限定书写：`System.IO.File`",
        ],
    },
    Entry {
        code: "PN-E030",
        title: "违反 [NotNull] 契约",
        detail: "投影参数标了 `[NotNull]`，实参却可能是 null。",
        fixes: [
            "调用前判空，null 时走错误分支",
            "确实允许 null 时改投影签名去掉 `[NotNull]`（要同步改清单）",
        ],
    },
    Entry {
        code: "PN-U001",
        title: "未定义的引用",
        detail: "函数/类型/字段被引用但整图里没有定义，通常发生在链接期。",
        fixes: [
            "把定义所在的源文件加进 `pnb build` 的输入",
            "检查是不是拼错了成员名（诊断会给出最接近的候选）",
        ],
    },
    Entry {
        code: "PN-W031",
        title: "调用了 [Obsolete] 成员",
        detail: "该投影成员已标记过时，仍能编译，但下个大版本会删。",
        fixes: [
            "按诊断里的替代建议改用新 API",
            "暂时不能迁移就把它集中到一处适配层，方便一次替换",
        ],
    },
    Entry {
        code: "PN-W032",
        title: "调用了 [Deprecated] 成员",
        detail: "该成员即将移除，比 Obsolete 更紧迫。",
        fixes: [
            "本期就改到新 API，别留到发布前",
            "改不动就在代码里留 TODO 并记进偏差清单",
        ],
    },
    Entry {
        code: "ST-W010",
        title: "`var` 推导让读者猜类型",
        detail: "`var` 省掉类型后，读代码的人只能靠右值反推。这是风格警告，不阻止编译。",
        fixes: [
            "把类型写出来：`let n: int = 0;`",
            "确实一眼能看出类型（`var xs: List<int> = ...`）时保留，并在评审里说明",
        ],
    },
    Entry {
        code: "XL-E001",
        title: "线性值被复制",
        detail: "线性值（句柄、独占资源）被非移交地复制给了第二个名字，两个名字都会去释放它。",
        fixes: [
            "转移所有权用 `move`：`let b: handle<T> = move a;`",
            "只是借用就传引用参数 `ref handle<T>`，不要复制",
        ],
    },
    Entry {
        code: "XL-E002",
        title: "伪句柄被当成可关闭句柄",
        detail: "`GetCurrentProcess()` 这类伪句柄不是真句柄，传给 `CloseHandle` 会破坏进程状态。",
        fixes: [
            "伪句柄直接当值用，不交给任何\"关闭\"路径",
            "需要用真句柄时调用 `OpenProcess` 拿一个属于自己的",
        ],
    },
    Entry {
        code: "XL-E004",
        title: "对称强持有",
        detail: "两个对象互相强持有，引用计数永远不归零；`local` 类型里这是错误。",
        fixes: [
            "把其中一条边降级为弱边（`weak<T>`），由持有者单向决定生命周期",
            "或者把双向关系上提为一个显式的索引表，两边都只存 id",
        ],
    },
    Entry {
        code: "XL-E005",
        title: "Pinned 字段闭包含强引用",
        detail: "`Pinned<T>` 固定地址期间，内核可能持有该地址；字段里的强引用会让 GC 无法安全移动/回收。",
        fixes: [
            "Pinned 结构体里只放值类型与句柄，不放强引用",
            "必须引用别的对象时用 `weak<T>` 并在使用点判活",
        ],
    },
    Entry {
        code: "XL-E006",
        title: "引用型实参缺少 move",
        detail: "引用型参数接收的是所有权转移，实参却是一个还在用的名字。",
        fixes: [
            "实参加 `move`：`f(move v)`",
            "不想转移就改签名成 `ref T` 借用",
        ],
    },
    Entry {
        code: "XL-E007",
        title: "引用型值逃逸到内层作用域",
        detail: "引用型值被存进生命周期更长的位置却没写 `move`，引用会悬空。",
        fixes: [
            "存储时写 `move`，明确交出所有权",
            "缩短目标生命周期：把值留在当前作用域用完即释放",
        ],
    },
    Entry {
        code: "UM-E001",
        title: "exclusive 类型参与强引用环",
        detail: "`exclusive` 承诺\"至多一个所有者\"，成环就违背了它的语义。",
        fixes: [
            "打断环：把一条边改成 `weak<T>`",
            "改类型归属：这个类型本来就该共享就标 `safe`",
        ],
    },
    Entry {
        code: "UM-E002",
        title: "exclusive 类型有多个强所有者",
        detail: "同一个 `exclusive` 对象被两处强持有，独占承诺被破坏。",
        fixes: [
            "用 `move` 转移而不是复制引用",
            "需要共享就改标 `safe` 或 `local`，别硬撑 exclusive",
        ],
    },
    Entry {
        code: "UM-E003",
        title: "safe 类型的强引用闭包成环",
        detail: "`safe` 类型要求强引用闭包无环，成环会让回收依赖环核扫描。",
        fixes: [
            "把环上一条边改成 `weak<T>`",
            "环是业务本质（父子互指）时改标 `local`，交给 CORONA 处理",
        ],
    },
    Entry {
        code: "UM-W001",
        title: "类型未标注归属语义",
        detail: "没有写 `exclusive`/`safe`/`local`，编译器只能按最保守的 `local` 处理。",
        fixes: [
            "按所有权事实补标注：独占写 `exclusive`，共享无环写 `safe`，可能成环写 `local`",
            "不确定时保持 `local` 并接受更重的回收路径",
        ],
    },
    Entry {
        code: "GF-E002",
        title: "guard 嵌套超过两层",
        detail: "每层 guard 都是一条展开路径，超过两层后清理清单难以枚举。",
        fixes: [
            "把内层 guard 提成一个独立函数，由外层调用",
            "改用显式的 Err 返回值 + 调用点 `?` 传播",
        ],
    },
    Entry {
        code: "GF-E003",
        title: "guard 作用域内声明了带 deinit 的值",
        detail: "故障展开时要按清单清理，带 deinit 的值让清单无法静态枚举。",
        fixes: [
            "把该值声明到 guard 之外，让正常路径负责释放",
            "确实需要在 guard 内创建，就改成不含 deinit 的纯值",
        ],
    },
    Entry {
        code: "GF-W001",
        title: "guard 体内语句过多",
        detail: "guard 体内语句越多，展开路径上需要清理的值越多，故障处理的确定性越低。",
        fixes: [
            "把主体逻辑挪进独立函数，guard 里只留调用",
            "把可失败的步骤合并成一次调用，减少需要在 guard 内清理的临时值",
        ],
    },
    Entry {
        code: "GF-W002",
        title: "guard 体内 return",
        detail: "guard 块的值必须从块内产出，return 会绕过清理清单。",
        fixes: [
            "把 `return x;` 改成块尾表达式 `x`",
            "需要提前结束时改写成 `if` 分支 + Err 返回",
        ],
    },
    Entry {
        code: "PB-E001",
        title: "投影声明重复",
        detail: "同一个类/函数/常量在投影文件里声明了两次。",
        fixes: [
            "删掉后一条，或把两条合并成一个声明",
            "跨文件重复时只保留主清单里的一条，其余文件 `include` 它",
        ],
    },
    Entry {
        code: "PB-E002",
        title: "extern 声明缺少调用约定",
        detail: "`extern` 导入必须写 `cc(...)`（stdcall/cdecl/fastcall），否则 ABI 不确定。",
        fixes: [
            "补 `cc(stdcall)`（Win32 绝大多数 API 用 stdcall）",
            "C 运行时函数用 `cc(cdecl)`",
        ],
    },
    Entry {
        code: "PB-E005",
        title: "位域字段类型非法",
        detail: "位域只能用整型承载，浮点/结构体/句柄都不行。",
        fixes: [
            "把位域字段改成 `uint8/uint16/uint32/uint64` 之一",
            "需要表达非整型语义时改用普通字段 + 掩码常量",
        ],
    },
    Entry {
        code: "PB-W001",
        title: "投影缺少人工契约条目",
        detail: "该投影没有写\"谁负责释放、失败怎么表示\"的契约，只能按默认规则猜。",
        fixes: [
            "在投影文件里补契约：所有权、失败值、线程约束三项",
            "拿不准就先标 `[Unknown]`，并在偏差清单里挂账",
        ],
    },
    Entry {
        code: "PB-W002",
        title: "用整数与句柄比较",
        detail: "`(HANDLE)-1` 同时是 INVALID_HANDLE_VALUE 与当前进程伪句柄，整数比较会把两者混为一谈。",
        fixes: [
            "和 `INVALID_HANDLE_VALUE` 常量比较，不要写 `-1`",
            "需要判空就单独判 `null`，两件事分开写",
        ],
    },
    Entry {
        code: "WB-E001",
        title: "有界层未登记",
        detail: "`layer` 声明的有界层必须在 `pnb-layer.toml` 里登记（标识/类/理由/规模/退场条件）。",
        fixes: [
            "补登记条目，七项写全",
            "不打算长期保留就不要用 layer，直接写成普通模块",
        ],
    },
    Entry {
        code: "WB-E002",
        title: "有界层超出登记规模",
        detail: "层的实际行数超过了登记上界：它在悄悄长大。",
        fixes: [
            "拆层，或把新增代码挪回正常模块",
            "确实需要长大就上调登记上界，并在评审里说明理由",
        ],
    },
    Entry {
        code: "K-T030",
        title: "Krait 类型错误（投影形状）",
        detail: "Krait 侧类型形状不匹配：实参/返回值与声明的种类对不上。",
        fixes: [
            "按诊断给出的\"期望/实际\"改声明或实参",
            "泛型场景先确认实参能被单态化（不能是未约束的类型参数）",
        ],
    },
];

/// 大小写不敏感查找，允许用户写 `pn-e002`。
pub fn lookup(code: &str) -> Option<&'static Entry> {
    let want = code.trim().to_ascii_uppercase();
    ENTRIES.iter().find(|e| e.code == want)
}

/// 全部码，按域再按编号排序（表里已按此顺序书写）。
pub fn all() -> &'static [Entry] {
    ENTRIES
}
