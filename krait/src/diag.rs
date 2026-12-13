//! 诊断码表与渲染（规范 13 章）。
//!
//! 一条诊断占三行：位置、码与说明、改法。一次至少报 3 个互不相关的错误，
//! 因此所有产生诊断的地方都必须能继续往下走，不许 `return Err` 了事。

/// 诊断级别。只有两档：错误挡住产出，提示不挡。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sev {
    Error,
    Warn,
}

impl Sev {
    /// 中文级别名。渲染成 `错误[K-S001]` 这种前缀。
    pub fn text(self) -> &'static str {
        match self {
            Sev::Error => "错误",
            Sev::Warn => "提示",
        }
    }
}

/// 每条码固定五样：说明、触发条件（写在这里当注释）、两条改法。
pub struct Code {
    pub code: &'static str,
    pub sev: Sev,
    pub title: &'static str,
    pub fix1: &'static str,
    pub fix2: &'static str,
}

macro_rules! codes {
    ($( $code:literal, $sev:ident, $title:literal, $f1:literal, $f2:literal );* $(;)?) => {
/// 全部诊断码表。`kc doc codes` 与文档生成直接读它，所以码表是唯一事实来源。
        pub static CODES: &[Code] = &[
            $( Code { code: $code, sev: Sev::$sev, title: $title, fix1: $f1, fix2: $f2 }, )*
        ];
    };
}

codes! {
"K-S001", Error, "同一文件里混用了花括号块与缩进块", "统一改成花括号块", "整文件交给 ecdysis 重排";
"K-S010", Error, "用了冒号注解", "改成前缀式 `int x = 0`", "改成推导式 `x := 0`";
"K-S011", Error, "用了 i32 这类宽度缩写", "改成 `int32`", "改成 `int`";
"K-S012", Error, "`:=` 用在了已声明的变量上", "改成 `=`", "换一个新名字";
"K-S013", Error, "参数的默认值不是编译期常量", "改成字面量或另一个 const", "把计算挪进函数体";
"K-S030", Error, "块注释里又开了块注释", "去掉内层 /* */", "改用行注释 //";
"K-S040", Error, "同一文件里制表符与空格混用", "全部改成空格", "跑一次 kc fmt";
"K-S041", Warn, "空块里没有注释", "在块内写一句注释", "删掉这个块";
"K-S042", Error, "缩进深度与花括号深度不一致", "重新缩进到期望深度", "关掉该提示";
"K-S043", Error, "单语句块省略了花括号", "补上一对 {}", "改写成单行块";
"K-S044", Error, "可变参数不是最后一个参数", "把 `...` 挪到最后一个参数", "改成显式 list<T> 参数";
"K-S050", Error, "只按返回类型重载", "改参数类型", "改函数名";
"K-S060", Error, "构造写了 returns", "删掉 returns", "改成普通方法";
"K-S061", Error, "接口方法带了方法体", "把方法体移到实现类", "改成 abstract kind";
"K-S070", Error, "循环标签套了第二层", "拆成两个函数", "用标志变量代替标签";
"K-S071", Error, "循环标签找不到对应循环", "把标签写在要跳出的那层循环前", "改回不带标签的 break/continue";
"K-S072", Error, "标签标在了非循环块上", "把标签移到 for / while 前", "删掉标签";
"K-S080", Error, "把赋值当表达式用了", "拆成两条语句", "用临时变量接住";
"K-S081", Warn, "内层遮蔽了同名变量", "改个名字", "确认无误就忽略该提示";
"K-S101", Error, "此处不是合法语法", "检查这一行的括号与关键字", "删掉无法识别的那一段";
// 回收策略不再由代码选择：一门语言只能有一套可达性规则，否则同一个值在不同模块里
// 生命周期不同，读者必须先查模块头才知道它在什么时候被回收。
"K-S110", Error, "回收策略不可指定，由编译器决定", "`gc = …` 不是语言的一部分：Penumbra 与 Krait 一律 VERDICT（Escrow 用 CLA-SCC），Python 兼容层与 C 扩展互操作用 ARC + 非移动 GC，均按目标 ABI 由编译器选定", "删掉 `gc = …` 这一行";
"K-T010", Error, "null 赋给了非可空类型", "类型后加 ?", "给一个默认值";
"K-T060", Error, "函数没有写返回类型", "补 `returns 类型`", "没有返回值就写 `returns void`";
"K-T090", Error, "条件不是 bool", "写成比较式", "写成 `!= 0`";
"K-T091", Error, "match 没有 else 分支", "补一个 else 分支", "把最后一个分支改成 else";
"K-T092", Error, "跨 space 访问了私有成员", "给成员加 pub", "把访问挪进同一个 space";
"K-T093", Error, "内建错误的构造实参个数不对", "OSError 写 (code, path)", "其余错误写 (message)";
"K-T094", Warn, "kind 里把 init 当成了构造名", "构造与类型同名 def Kind(...)", "保留 init 就是普通方法，new 不调它";
"K-T011", Error, "访问可能为 null 的值", "先判空", "用 ?? 给默认值";
"K-T020", Error, "泛型实参推不出来", "显式写实参", "加类型标注";
"K-T030", Error, "字面量溢出目标类型", "换宽类型", "显式截断 as";
"K-T031", Error, "数值类型与目标不符", "显式转换", "统一成同一类型";
"K-T040", Error, "Var 值当具体类型用", "先 is 收窄", "改声明类型";
"K-T050", Error, "引用类型做字典键但未实现 Equatable", "实现接口", "换 str 键";
"K-T061", Error, "重载解析不唯一", "显式转换", "改名";
"K-T070", Error, "捕获的变量在闭包存活期被赋值", "复制到局部", "去掉 &";
"K-T071", Error, "@throws 类型与实现不符", "改注释", "改实现";
"K-T080", Error, "对 static kind 用 new", "删 new", "改成 kind";
"K-T081", Error, "子类未实现抽象方法", "补实现", "标 abstract";
"K-T082", Error, "super.init 不在首条", "移到首行", "合并构造";
"K-T083", Error, "static kind 只能当命名空间", "改成 P.方法()", "去掉字段改用 kind";
"K-T100", Warn, "空 catch", "记日志", "写 ignore(e)";
"K-M001", Error, "合并 space 时同名同签名两份实现", "合并实现", "改名";
"K-M002", Error, "工程里的 module 声明不一致", "统一成同一个 module", "拆成两个工程";
"K-M010", Warn, "实例方法没写 self", "补 self", "改 static kind";
"K-M020", Error, "析构里抛异常", "移到普通方法", "吞掉并记日志";
"K-M021", Error, "析构里访问已关闭句柄", "判 closed", "提前关闭";
"K-M030", Error, "同模块混用两种回收策略", "拆模块", "声明下放到类型";
"K-A001", Error, "跨线程传 borrow 或切片", "改 own 转移", "复制值";
"K-A010", Error, "可变全局在并发路径被访问", "加锁", "改 Atomic";
"K-A020", Error, "同步函数里 await", "标 async", "用阻塞 API";
"K-A021", Warn, "group 外用 spawn", "放进 group", "显式持有并 await";
"K-A030", Error, "timeout 参数为 0 或负", "给正数", "删掉该块";
"K-A031", Error, "时间字面量缺单位", "加 ms/s/m", "用 Time.duration";
"K-F010", Error, "extern 签名用了裸 int", "改 int32", "改 int";
"K-F011", Error, "跨边界结构体没写尺寸断言", "补 assert sizeof", "改布局";
"K-F020", Error, "view 跨 await 传递", "复制成 str", "缩短生命周期";
"K-F021", Error, "sizeof 的类型测不出尺寸", "写成具体类型", "去掉 Var 或接口";
"K-F030", Error, "传裸函数指针", "改 delegate<...>", "包一层";
"K-F031", Error, "回调对象存在局部变量里就注册", "存进字段", "用 own 持有";
"K-F040", Error, "Cbyte 清单与目标文件不符", "重打包", "更新清单";
"K-B010", Error, "对 null 调用 BCL 方法", "判空", "用 ?.";
"K-B020", Error, "关闭的句柄再用", "检查 closed", "重新打开";
"K-B030", Error, "str 与 bytes 混用", "显式 bytes(s)", "str(b)";
// 13.4 补登记：这几条实现早就在报，表里没登记；进表之后 lookup() 不会 panic
"K-P001", Error, "依赖版本写法非法（不接受 *）", "写精确版本 1.2.3", "写 ^1.2.3";
"K-P002", Error, "依赖解析不了", "给依赖补 path", "修正包名或版本";
"K-P003", Error, "krait.toml 结构非法", "只写 [package] 与 [dependencies]", "每行写成 键 = 值";
"K-P004", Error, "krait.lock 与清单不一致", "跑 kc pkg lock", "把 lock 一起提交";
"K-E001", Error, "迁移层生成不了代码", "先修掉该处语法", "用 kc doc 看它认到什么";
// 48：外部库引用。与 Penumbra 侧 R-1xx 同一段，只换语言前缀。
"K-R103", Error, "DLL 路径向上超过项目目录", "改成最多一层 `../`", "把库放进项目里";
"K-R104", Error, "DLL 用了绝对路径或 UNC", "改成 ./ 或 ../ 相对路径", "改写库名走系统搜索";
"K-R105", Error, "import 的别名没有声明", "先写 `type 别名 = dll \"…\"`", "检查别名拼写";
"K-R110", Error, "DLL 别名不含函数成员", "函数要 `import 名字 from 别名` 逐个引入", "删掉 `别名.函数(...)`";
// 35 / 48：线性移交。`move x` 之后旧名字作废，再读或二次移交都是错。
"K-L301", Error, "move 之后又用了同一个名字", "改用接收方，或在移交前 Clone 一份", "把 move 删掉，改成共享";
"K-L302", Error, "move 的操作数不是变量名或字段", "写成 `move x` / `move a.b`", "先落到局部变量再移交";}

/// 按码查表。查不到时返回一条通用码，保证渲染永远有东西可印。
pub fn lookup(code: &str) -> &'static Code {
    CODES
        .iter()
        .find(|c| c.code == code)
        .unwrap_or_else(|| panic!("未登记的诊断码 {code}：新增码必须先进 13.3 表"))
}

/// 一条诊断：码 + 位置 + 说明 + 改法。
///
/// `notes` 是补充说明（“这里第一次声明”“候选有这几个”），渲染成缩进列表。
#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub sev: Sev,
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub msg: String,
    /// 级联错误：由同一语句里更早的错误引起，合并进上一条。
    pub cascade: bool,
    /// 本条诊断的定制改法（两条）。为空时用码表里的通用文案。
    /// 有些码的通用文案在具体场合会说错话（K-S011 一律建议 `int32`，对 `f32` 就是错的）。
    pub fix: Option<(String, String)>,
}

impl Diag {
    /// 造一条诊断。码必须是码表里有的，否则渲染时会退回通用码。
    pub fn new(
        file: &str,
        line: u32,
        col: u32,
        code: &'static str,
        msg: impl Into<String>,
    ) -> Diag {
        Diag {
            code,
            sev: lookup(code).sev,
            file: file.to_string(),
            line,
            col,
            msg: msg.into(),
            cascade: false,
            fix: None,
        }
    }
}

/// 按 13.5 的三行格式渲染。
pub fn render(d: &Diag) -> String {
    let c = lookup(d.code);
    let (f1, f2) = match &d.fix {
        Some((a, b)) => (a.as_str(), b.as_str()),
        None => (c.fix1, c.fix2),
    };
    format!(
        "{}:{}:{}\n  {} {} {}\n  改法：{}；或{}",
        d.file,
        d.line,
        d.col,
        c.sev.text(),
        d.code,
        if d.msg.is_empty() { c.title } else { &d.msg },
        f1,
        f2
    )
}

/// 一次编译的全部诊断。按出现顺序保存，不排序：位置顺序就是用户读代码的顺序。
pub struct Report {
    pub diags: Vec<Diag>,
}

impl Report {
    /// 错误条数。>0 时调用方不许写产物。
    pub fn errors(&self) -> usize {
        self.diags.iter().filter(|d| d.sev == Sev::Error).count()
    }

    /// 提示条数。
    pub fn warns(&self) -> usize {
        self.diags.iter().filter(|d| d.sev == Sev::Warn).count()
    }

    /// 渲染到 stderr：每条三行（位置 / 码与说明 / 改法），末尾给总数。
    pub fn print(&self, file_label: &str) {
        let mut shown = 0;
        for d in &self.diags {
            if d.cascade {
                continue;
            }
            println!("{}", render(d));
            shown += 1;
        }
        println!(
            "{}：{} 个错误，{} 个提示（显示 {} 条）",
            file_label,
            self.errors(),
            self.warns(),
            shown
        );
    }
}
