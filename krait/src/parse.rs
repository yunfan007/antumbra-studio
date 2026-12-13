//! 语法层（规范 3、5、6、7、8、9 章）。
//!
//! 一次至少报三个互不相关的错误（13.5），所以这里所有 `parse_*` 都不返回 Result，
//! 出错就记诊断、就地恢复，然后继续。

use crate::ast::*;
use crate::diag::Diag;
use crate::lex::{Tok, Token};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct Scope {
    names: HashSet<String>,
}

/// 6.1：嵌套 space 的全名拼接，`space A { space B {` 得到 `A.B`。
fn join_space(outer: &str, name: &str) -> String {
    if outer.is_empty() {
        name.to_string()
    } else {
        format!("{outer}.{name}")
    }
}

/// 递归下降解析器的状态：词表、当前位置、诊断。
///
/// 诊断攒在 `diags` 里而不是抛异常：一条语法错之后继续按“同步点”往下走，
/// 一次报出多个互不相关的错。
pub struct Parser<'a> {
    file: String,
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    pub diags: Vec<Diag>,
    scopes: Vec<Scope>,
    /// 重载表：键是「space 全名 / 类型名 / 函数名」，值是已见签名（参数类型串）→
    /// (返回类型串, 是否有函数体)。键带上 owner，不然两个 kind 各写一个 `def get()`
    /// 会被当成同一条重载链，互相比返回类型。
    overloads: HashMap<String, Vec<(Vec<String>, String, bool)>>,
    label_depth: u32,
    kind_name: Option<String>,
    /// 6.1：当前所在的 space 全名（只为重载表分域用）
    cur_space: String,
    /// 递归深度：嵌套过深的表达式会打爆原生栈（实测 300 层括号就段错误）
    depth: u32,
    depth_reported: bool,
    /// 48：`type X = dll "…"` 声明的别名 → 库路径。解析期就要能查到，
    /// 因为 `import f from X` 会被就地展开成 extern 条目，之后运行期不再需要别名。
    dll_aliases: HashMap<String, String>,
}

impl<'a> Parser<'a> {
    /// 建解析器。词表由调用方先跑完词法给出，解析器自己不再碰源码字符。
    pub fn new(file: &str, src: &'a str, toks: Vec<Token>) -> Parser<'a> {
        Parser {
            file: file.to_string(),
            src,
            toks,
            pos: 0,
            diags: Vec::new(),
            scopes: vec![Scope::default()],
            overloads: HashMap::new(),
            label_depth: 0,
            kind_name: None,
            cur_space: String::new(),
            depth: 0,
            depth_reported: false,
            dll_aliases: HashMap::new(),
        }
    }

    fn cur(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }
    fn kind(&self) -> &Tok {
        &self.cur().kind
    }
    fn line(&self) -> u32 {
        self.cur().line
    }
    fn col(&self) -> u32 {
        self.cur().col
    }
    fn bump(&mut self) {
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
    }
    fn at_eof(&self) -> bool {
        matches!(self.kind(), Tok::Eof)
    }
    fn at_op(&self, s: &str) -> bool {
        self.kind().is_op(s)
    }
    fn at_kw(&self, s: &str) -> bool {
        self.kind().is_kw(s)
    }
    /// 有些词在规范里当关键字用，但没进 2.5 的 48 个表（module、returns、gc 等）。
    /// 这些位置不会歧义，按词形匹配。
    fn at_word(&self, s: &str) -> bool {
        match self.kind() {
            Tok::Kw(k) => *k == s,
            Tok::Ident(n) => n == s,
            _ => false,
        }
    }
    fn eat_op(&mut self, s: &str) -> bool {
        if self.at_op(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, s: &str) -> bool {
        if self.at_kw(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    /// 按词形吃掉一个标识符（`import`、`from`、`dll` 这些没进关键字表的词）。
    fn eat_word(&mut self, s: &str) -> bool {
        if self.at_word(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn err(&mut self, code: &'static str, msg: impl Into<String>) {
        let (l, c) = (self.line(), self.col());
        self.diags.push(Diag::new(&self.file, l, c, code, msg));
    }
    fn expect_op(&mut self, s: &str) -> bool {
        if self.eat_op(s) {
            return true;
        }
        self.err("K-S101", format!("这里应该是 `{s}`"));
        false
    }
    fn skip_newlines(&mut self) {
        while matches!(self.kind(), Tok::Newline) {
            self.bump();
        }
    }
    /// 恢复：跳到语句边界。
    fn sync_stmt(&mut self) {
        let mut guard = 0;
        while !self.at_eof() {
            if matches!(self.kind(), Tok::Newline) {
                self.bump();
                return;
            }
            if self.at_op("}") || self.at_op(";") {
                if self.at_op(";") {
                    self.bump();
                }
                return;
            }
            self.bump();
            guard += 1;
            if guard > 400 {
                return;
            }
        }
    }
    /// 恢复：跳到下一行（用于块内语句级别）。
    fn recover_line(&mut self) {
        while !self.at_eof() && !matches!(self.kind(), Tok::Newline) && !self.at_op("}") {
            self.bump();
        }
        self.skip_newlines();
    }

    fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }
    fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }
    fn declared_here(&self, n: &str) -> bool {
        self.scopes
            .last()
            .map(|s| s.names.contains(n))
            .unwrap_or(false)
    }
    fn declared_outer(&self, n: &str) -> bool {
        self.scopes[..self.scopes.len().saturating_sub(1)]
            .iter()
            .any(|s| s.names.contains(n))
    }
    fn declare(&mut self, n: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.names.insert(n.to_string());
        }
    }

    // ---------------------------------------------------------------- 顶层

    /// 解析整个文件：可选的 `module` 头（名字 + gc 策略）→ 顶层项表。
    ///
    /// 没有模块头时用 `<anon>` 占位，方便单文件脚本直接跑。
    pub fn parse_module(&mut self) -> Module {
        let mut name = String::from("<anon>");
        let gc = Gc::Verdict;
        // 文件开头的注释会留下一个换行 token，先跳掉再找模块头
        self.skip_newlines();
        if self.at_word("module") {
            self.bump();
            name = self.parse_dotted_name();
            // 回收策略不由代码选择：`module X gc = verdict;` / `gc = arc-gc` 一律报 K-S110，
            // 但把旧写法吃掉继续解析，保证同一个文件能一次报全其它错。
            if self.at_word("gc") {
                self.reject_gc("模块");
            }
            self.expect_op(";");
            self.skip_newlines();
        }
        let mut items = Vec::new();
        while !self.at_eof() {
            self.skip_newlines();
            if self.at_eof() {
                break;
            }
            let before = self.pos;
            if let Some(it) = self.parse_item() {
                items.push(it);
            }
            if self.pos == before {
                // 保证前进
                self.bump();
                self.sync_stmt();
            }
        }
        Module { name, gc, items }
    }


    /// 旧写法 `gc = verdict|arc-gc` 的消化处：报 K-S110，然后把 `gc`、`=`、策略名吃掉。
    /// 只报不抛，让同一个文件后面的错也能一次报全（19.2 的"一次报全"）。
    fn reject_gc(&mut self, where_: &str) {
        self.err(
            "K-S110",
            format!("{where_} 处不能指定回收策略：策略由编译器按语言选定（Penumbra/Krait 用 VERDICT，Python 兼容层用 ARC）"),
        );
        self.bump(); // gc
        self.eat_op("=");
        // 策略名（verdict / arc-gc / 其它拼写）都当标识符吃掉，避免连锁报错。
        while self.at_word("verdict") || self.at_word("arc") || self.at_word("gc") {
            self.bump();
            if self.at_op("-") {
                self.bump();
            } else {
                break;
            }
        }
        // 吃掉无法识别的残留标识符（最多两个 token），不吞换行与 `{`/`;`。
        let mut guard = 0;
        while !self.at_op("{") && !self.at_op(";") && !self.at_eof() && guard < 2 {
            self.bump();
            guard += 1;
        }
    }

    fn parse_dotted_name(&mut self) -> String {
        let mut s = match self.kind().clone() {
            Tok::Ident(n) => {
                self.bump();
                n
            }
            Tok::Kw(k) => {
                self.bump();
                k.to_string()
            }
            _ => {
                self.err("K-S101", "这里需要一个名字");
                return String::from("<err>");
            }
        };
        while self.at_op(".") {
            self.bump();
            match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    s.push('.');
                    s.push_str(&n);
                }
                _ => break,
            }
        }
        s
    }

    fn parse_item(&mut self) -> Option<Item> {
        let line = self.line();
        let mut is_pub = false;
        while self.at_kw("pub") {
            self.bump();
            is_pub = true;
        }
        // 16.3：测试用 `@test` 标注函数
        let mut attrs = Vec::new();
        while self.at_op("@") {
            self.bump();
            if let Tok::Ident(a) = self.kind().clone() {
                self.bump();
                attrs.push(a);
            } else {
                self.err("K-S101", "`@` 后面要一个属性名");
                break;
            }
            self.skip_newlines();
        }
        if !attrs.is_empty() {
            if self.at_kw("def") || self.at_kw("async") {
                let mut f = self.parse_func(true, attrs)?;
                f.is_pub = is_pub;
                return Some(Item::Func(Box::new(f)));
            }
            self.err("K-S101", "属性只能标在函数上");
        }
        if self.at_kw("assert") || self.at_word("assert") {
            // 11.2：`assert sizeof(Header) == 68;`，只允许出现在模块级
            self.bump();
            if !self.at_kw("sizeof") && !self.at_word("sizeof") {
                self.err(
                    "K-S101",
                    "模块级 assert 只支持 sizeof：`assert sizeof(X) == N;`",
                );
                self.recover_line();
                return None;
            }
            self.bump();
            self.expect_op("(");
            let name = self.parse_dotted_name();
            self.expect_op(")");
            self.expect_op("==");
            let mut size = 0u32;
            if let Tok::Int(text) = self.kind().clone() {
                size = text.parse().unwrap_or(0);
                self.bump();
            } else {
                self.err("K-S101", "sizeof 断言的右边要一个整数");
            }
            self.eat_op(";");
            return Some(Item::SizeAssert { name, size, line });
        }
        if self.at_kw("space") {
            self.bump();
            let name = self.parse_dotted_name();
            let gc = None;
            if self.at_word("gc") {
                self.reject_gc("space");
            }
            self.expect_op("{");
            self.skip_newlines();
            let outer_space = self.cur_space.clone();
            self.cur_space = join_space(&outer_space, &name);
            let mut items = Vec::new();
            while !self.at_eof() && !self.at_op("}") {
                let before = self.pos;
                if let Some(i) = self.parse_item() {
                    items.push(i);
                }
                if self.pos == before {
                    self.bump();
                }
                self.skip_newlines();
            }
            if !self.eat_op("}") {
                self.err("K-S101", format!("space `{name}` 的块没有闭合：文末还缺一个 `}}`"));
            }
            self.cur_space = outer_space;
            return Some(Item::Space {
                name,
                items,
                gc,
                line,
            });
        }
        if self.at_kw("extern") {
            self.bump();
            let abi = match self.kind().clone() {
                Tok::Str { text, .. } => {
                    self.bump();
                    text
                }
                _ => {
                    self.err("K-S101", "extern 后面要跟 ABI 字符串，例如 \"c\"");
                    String::from("c")
                }
            };
            if !self.eat_kw("space") {
                self.err("K-S101", "extern 后面要跟 `space 名字`");
            }
            let space = self.parse_dotted_name();
            self.expect_op("{");
            self.skip_newlines();
            let mut funcs = Vec::new();
            while !self.at_eof() && !self.at_op("}") {
                let mut attrs = Vec::new();
                while self.at_op("[") {
                    self.bump();
                    if let Tok::Ident(a) = self.kind().clone() {
                        self.bump();
                        attrs.push(a);
                    }
                    self.expect_op("]");
                }
                if self.at_kw("def") {
                    if let Some(mut f) = self.parse_func(false, attrs) {
                        f.body = None;
                        funcs.push(f);
                    }
                } else {
                    self.err("K-S101", "extern 块里只能写函数声明");
                    self.recover_line();
                }
                self.skip_newlines();
            }
            self.eat_op("}");
            return Some(Item::Extern {
                abi,
                space,
                funcs,
                line,
            });
        }
        if self.at_kw("enum") {
            self.bump();
            let name = self.parse_dotted_name();
            self.expect_op("{");
            self.skip_newlines();
            let mut variants = Vec::new();
            while !self.at_op("}") {
                self.skip_newlines();
                if self.at_op("}") {
                    break;
                }
                match self.kind().clone() {
                    Tok::Ident(v) => {
                        self.bump();
                        variants.push(v);
                    }
                    _ => {
                        self.err("K-S101", "枚举里只写变体名");
                        self.bump();
                    }
                }
                if !self.eat_op(",") {
                    self.skip_newlines();
                    if !self.at_op("}") {
                        self.err("K-S101", "枚举变体之间要有逗号");
                        break;
                    }
                }
                self.skip_newlines();
            }
            self.expect_op("}");
            return Some(Item::Enum {
                name,
                variants,
                line,
            });
        }
        if self.at_kw("interface") {
            self.bump();
            let name = self.parse_dotted_name();
            let mut bases = Vec::new();
            if self.eat_op(":") {
                bases.push(self.parse_type());
                while self.eat_op(",") {
                    bases.push(self.parse_type());
                }
            }
            self.expect_op("{");
            self.skip_newlines();
            // 接口方法也按 owner 分域：不然接口里的 `def get() returns int;`
            // 会和同 space 的同名函数挤进同一条重载链
            let outer_kind = self.kind_name.replace(name.clone());
            let members = self.parse_members(true, true);
            self.kind_name = outer_kind;
            return Some(Item::Interface {
                name,
                bases,
                members,
                line,
            });
        }
        let mut is_static = false;
        let mut is_abstract = false;
        while self.at_kw("static") || self.at_kw("abstract") {
            if self.at_kw("static") {
                is_static = true;
            } else {
                is_abstract = true;
            }
            self.bump();
        }
        if self.at_kw("kind") {
            self.bump();
            let name = self.parse_dotted_name();
            self.kind_name = Some(name.clone());
            // 4.4 用户泛型：`kind Box<T>` / `kind Pair<K, V>`。
            // 形参只做静态检查与替换，运行时一律擦除。
            let mut type_params: Vec<String> = Vec::new();
            if self.eat_op("<") {
                loop {
                    match self.kind().clone() {
                        Tok::Ident(p) => {
                            self.bump();
                            type_params.push(p);
                        }
                        _ => {
                            self.err("K-S101", "泛型形参需要一个类型名");
                            break;
                        }
                    }
                    if self.eat_op(",") {
                        continue;
                    }
                    break;
                }
                self.expect_op(">");
            }
            let mut bases = Vec::new();
            if self.eat_op(":") {
                bases.push(self.parse_type());
                while self.eat_op(",") {
                    bases.push(self.parse_type());
                }
            }
            let gc = None;
            // 10.1 的"策略下放到类型"已取消：类型不再自选回收策略。
            if self.at_word("gc") {
                self.reject_gc("kind");
            }
            self.expect_op("{");
            self.skip_newlines();
            self.push_scope();
            let members = self.parse_members(false, is_abstract);
            self.pop_scope();
            self.kind_name = None;
            return Some(Item::Kind {
                name,
                type_params,
                is_static,
                is_abstract,
                bases,
                members,
                gc,
                line,
            });
        }
        if self.at_kw("def") || self.at_kw("async") {
            let mut f = self.parse_func(true, Vec::new())?;
            // 模块级 `pub def` 以前把这个标记丢掉了：语言面上等于「写了也没用」。
            f.is_pub = is_pub;
            return Some(Item::Func(Box::new(f)));
        }
        if self.at_kw("const") {
            self.bump();
            let ty = self.parse_type();
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => {
                    self.err("K-S101", "常量名缺失");
                    String::from("<err>")
                }
            };
            self.expect_op("=");
            let value = self.parse_expr();
            self.expect_op(";");
            return Some(Item::Const {
                ty,
                name,
                value,
                line,
            });
        }
        // 5.4：`Var counter: int = 0;` —— 模块级可变全局，编译到运行期的全局槽。
        if self.at_word("Var") || self.at_word("var") {
            self.bump();
            // 名字在前、类型在后，跟 Python 的注解顺序一致：`Var counter: int = 0;`
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => {
                    self.err("K-S101", "全局变量名缺失");
                    String::from("<err>")
                }
            };
            self.expect_op(":");
            let ty = self.parse_type();
            self.expect_op("=");
            let value = self.parse_expr();
            self.expect_op(";");
            return Some(Item::Global {
                ty,
                name,
                value,
                line,
            });
        }
        if self.at_kw("type") {
            self.bump();
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => String::from("<err>"),
            };
            self.expect_op("=");
            // 48：`type User32 = dll "user32.dll"` —— 只记地址的别名。
            if self.at_word("dll") {
                self.bump();
                let path = match self.kind().clone() {
                    Tok::Str { text, .. } => {
                        self.bump();
                        text
                    }
                    _ => {
                        self.err(
                            "K-S101",
                            "dll 后面要跟库名字符串，例如 \"user32.dll\"",
                        );
                        String::new()
                    }
                };
                self.expect_op(";");
                if let Err((code, msg)) = check_dll_path(&path) {
                    self.err(code, &msg);
                }
                self.dll_aliases.insert(name.clone(), path.clone());
                return Some(Item::DllAlias { name, path, line });
            }
            let ty = self.parse_type();
            self.expect_op(";");
            return Some(Item::TypeAlias { name, ty, line });
        }
        // 48：`import MessageBoxW from User32 (int32 hwnd, str text) returns int32;`
        //
        // 形状上是“函数级 import”：带 `from` 就一定是外部函数，不带 `from` 且命中
        // 本地 .py 的是模块级（见 50）。两者语法不重叠，不需要回溯。
        // 参数表沿用 Krait 自己的 `类型 名字` 风格（和 `def` 一致），
        // 不是 Penumbra 的 `名字: 类型`——两门语言的区别只在表面语法。
        if self.at_word("import") {
            self.bump();
            let fname = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                Tok::Kw(k) if is_type_kw(k) => {
                    self.bump();
                    k.to_string()
                }
                _ => {
                    self.err("K-S101", "import 后面要跟函数名");
                    self.recover_line();
                    return None;
                }
            };
            if !self.eat_word("from") {
                self.err(
                    "K-S101",
                    "import 函数要写 `import 名字 from 别名`；引入本语言模块用 using",
                );
            }
            let alias = self.parse_dotted_name();
            let space = match self.dll_aliases.get(&alias) {
                Some(p) => p.clone(),
                None => {
                    self.err(
                        "K-R105",
                        &format!(
                            "别名 `{alias}` 没有声明过：先写 `type {alias} = dll \"…\"` 再 import"
                        ),
                    );
                    alias.clone()
                }
            };
            let params = if self.at_op("(") {
                self.bump();
                let ps = self.parse_params();
                self.expect_op(")");
                ps
            } else {
                Vec::new()
            };
            let ret = if self.eat_word("returns") || self.eat_op("->") {
                Some(self.parse_type())
            } else {
                None
            };
            self.expect_op(";");
            let f = Func {
                name: fname,
                is_async: false,
                is_pub: true,
                params,
                ret,
                body: None,
                attrs: Vec::new(),
                type_params: Vec::new(),
                line,
            };
            return Some(Item::Extern {
                abi: String::from("stdcall"),
                space,
                funcs: vec![f],
                line,
            });
        }
        // 顶层不认识的东西
        self.err(
            "K-S101",
            "这里应该是声明：space、kind、interface、def、const、type 或 extern",
        );
        self.sync_stmt();
        None
    }

    fn parse_members(&mut self, is_interface: bool, allow_bodyless: bool) -> Vec<Member> {
        let mut out = Vec::new();
        while !self.at_eof() && !self.at_op("}") {
            self.skip_newlines();
            if self.at_op("}") {
                break;
            }
            let line = self.line();
            let mut is_pub = false;
            while self.at_kw("pub") || self.at_word("private") {
                if self.at_kw("pub") {
                    is_pub = true;
                }
                self.bump();
            }
            if self.at_kw("deinit") {
                self.bump();
                let mut f = Func {
                    name: String::from("deinit"),
                    is_async: false,
                    is_pub,
                    params: Vec::new(),
                    ret: None,
                    body: None,
                    attrs: Vec::new(),
                    type_params: Vec::new(),
                    line,
                };
                if self.at_op("(") {
                    self.bump();
                    // 6.5 写法是 `deinit(self)`：self 不是参数，是接收者
                    if self.at_word("self") {
                        self.bump();
                    }
                    if !self.at_op(")") {
                        self.parse_params();
                    }
                    self.expect_op(")");
                }
                f.body = Some(self.parse_block());
                out.push(Member::Deinit(Box::new(f)));
                continue;
            }
            if self.at_kw("def") || self.at_kw("async") {
                let mut f = match self.parse_func_opt(!allow_bodyless, Vec::new()) {
                    Some(f) => f,
                    None => continue,
                };
                // 6.7：`pub` / `private` 写在成员前面，必须落到这个成员身上
                f.is_pub = is_pub;
                // 构造：与类型同名且没有 returns
                let is_ctor = self
                    .kind_name
                    .as_ref()
                    .map(|k| *k == f.name)
                    .unwrap_or(false);
                if is_ctor {
                    if f.ret.is_some() {
                        self.diags.push(Diag::new(
                            &self.file,
                            f.line,
                            1,
                            "K-S060",
                            "构造不写 returns，它不返回任何值",
                        ));
                    }
                    out.push(Member::Ctor(Box::new(f)));
                } else if is_interface {
                    if f.body.is_some() {
                        self.diags.push(Diag::new(
                            &self.file,
                            f.line,
                            1,
                            "K-S061",
                            format!("接口方法 `{}` 不能有方法体", f.name),
                        ));
                    }
                    let mut f = f;
                    f.body = None;
                    out.push(Member::Method(Box::new(f)));
                } else {
                    out.push(Member::Method(Box::new(f)));
                }
                continue;
            }
            // 字段：类型 名字 (= 初值)?
            if self.starts_type() {
                let ty = self.parse_type();
                let name = match self.kind().clone() {
                    Tok::Ident(n) => {
                        self.bump();
                        n
                    }
                    _ => {
                        self.err("K-S101", "字段名缺失");
                        self.recover_line();
                        continue;
                    }
                };
                let init = if self.eat_op("=") {
                    Some(self.parse_expr())
                } else {
                    None
                };
                self.eat_op(";");
                self.skip_newlines();
                out.push(Member::Field {
                    ty,
                    name,
                    init: init.map(Box::new),
                    is_pub,
                    line,
                });
                continue;
            }
            self.err("K-S101", "这一行不是合法成员：字段、方法、构造或 deinit");
            self.recover_line();
        }
        self.eat_op("}");
        out
    }

    fn parse_func(&mut self, _with_body: bool, attrs: Vec<String>) -> Option<Func> {
        self.parse_func_opt(true, attrs)
    }

    fn parse_func_opt(&mut self, require_body: bool, attrs: Vec<String>) -> Option<Func> {
        let line = self.line();
        let mut is_async = false;
        if self.at_kw("async") {
            self.bump();
            is_async = true;
        }
        if !self.eat_kw("def") {
            self.err("K-S101", "这里应该是 def");
            return None;
        }
        let first = match self.kind().clone() {
            Tok::Ident(n) => {
                self.bump();
                n
            }
            Tok::Kw(k) if is_type_kw(k) => {
                self.bump();
                k.to_string()
            }
            _ => {
                self.err("K-S101", "函数名缺失");
                self.recover_line();
                return None;
            }
        };
        // 6.6 属性访问器：`def get celsius(...)` / `def set celsius(...)`。
        // 成员名里带空格，调用处写 `t.celsius` 与 `t.celsius = v`。
        let name = if (first == "get" || first == "set") && !self.at_op("(") {
            match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    format!("{first} {n}")
                }
                _ => {
                    self.err("K-S101", "访问器名字缺失，写 def get 名字(...)");
                    first
                }
            }
        } else {
            first
        };
        let mut type_params: Vec<String> = Vec::new();
        if self.at_op("<") {
            self.bump();
            loop {
                if let Tok::Ident(n) = self.kind().clone() {
                    self.bump();
                    type_params.push(n);
                } else {
                    self.err("K-S101", "泛型参数名缺失");
                    break;
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            if !self.eat_gt() {
                self.err("K-S101", "泛型参数表没有闭合的 `>`");
            }
        }
        self.expect_op("(");
        let params = self.parse_params();
        self.expect_op(")");
        let mut ret = None;
        if self.at_word("returns") {
            self.bump();
            ret = Some(self.parse_type());
        } else if self.at_op("->") {
            self.bump();
            self.err("K-T060", "返回值用 returns 引出，不用箭头");
            ret = Some(self.parse_type());
        } else if name.starts_with("set ") {
            // 6.6 的 setter 按规范示例不写 returns，固定返回 void
            ret = Some(Type {
                name: String::from("void"),
                args: Vec::new(),
                nullable: false,
                union: Vec::new(),
                line: self.line(),
            });
        } else if !self.is_ctor_name(&name) && !name.starts_with("set ") {
            self.err("K-T060", format!("函数 `{name}` 没有写返回类型"));
        }
        // 抽象方法与接口方法允许只声明不实现（规范 6.4）：`def f() returns T;`
        let body = if self.at_op("{") {
            Some(self.parse_block())
        } else {
            if require_body && !self.at_op(";") {
                self.err("K-S101", "函数体要用花括号块");
            }
            self.eat_op(";");
            None
        };
        // 重载检查：同一 owner（space + 类型）下同名同签名只允许一份实现
        let sig: Vec<String> = params.iter().map(|p| ty_key(&p.ty)).collect();
        let retk = ret.as_ref().map(ty_key).unwrap_or_default();
        let has_body = body.is_some();
        let owner = format!(
            "{}/{}",
            self.cur_space,
            self.kind_name.as_deref().unwrap_or("")
        );
        let key = format!("{owner}/{name}");
        let seen = self.overloads.entry(key).or_default();
        if let Some((_, prev_ret, prev_body)) = seen.iter().find(|(s, _, _)| *s == sig) {
            if *prev_ret != retk {
                // 只按返回类型区分：编译器没法选，直接判缺陷
                self.diags.push(Diag::new(
                    &self.file,
                    line,
                    1,
                    "K-S050",
                    format!("`{name}` 与已有重载参数相同、只有返回类型不同"),
                ));
            } else if *prev_body && has_body {
                // 13.3 的 K-M001：同名同签名的两份实现，保留哪份都是错的
                self.diags.push(Diag::new(
                    &self.file,
                    line,
                    1,
                    "K-M001",
                    format!("`{name}` 在同一个 space 里有两份同签名的实现：合并成一份，或者改名"),
                ));
            }
            // 一份声明 + 一份实现是正常的（6.4 接口 / abstract），不报
        } else {
            seen.push((sig, retk, has_body));
        }
        Some(Func {
            name,
            is_async,
            is_pub: false,
            params,
            ret,
            body,
            attrs,
            type_params,
            line,
        })
    }

    fn parse_params(&mut self) -> Vec<Param> {
        let mut out = Vec::new();
        self.skip_newlines();
        if self.at_op(")") {
            return out;
        }
        loop {
            self.skip_newlines();
            let line = self.line();
            if self.at_kw("own") || self.at_kw("borrow") {
                self.bump();
            }
            let mut ty = self.parse_type();
            let variadic = self.eat_op("...");
            // 5.2：可变参数写 `int... xs`，类型按 `list<int>` 处理
            if variadic && !(ty.name == "list" && ty.args.len() == 1) {
                ty = Type {
                    name: String::from("list"),
                    args: vec![ty],
                    nullable: false,
                    union: Vec::new(),
                    line,
                };
            }
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => {
                    self.err("K-S101", "参数名缺失");
                    String::from("<err>")
                }
            };
            let default = if self.eat_op("=") {
                let e = self.parse_expr();
                // 5.2：默认值必须是编译期常量——读到签名就知道调用代价
                if !expr_is_compile_const(&e) {
                    self.err(
                        "K-S013",
                        "默认值必须是编译期常量（字面量、常量运算或另一个 const），不能是函数调用",
                    );
                }
                Some(e)
            } else {
                None
            };
            out.push(Param {
                ty,
                name,
                default,
                variadic,
                line,
            });
            if !self.eat_op(",") {
                break;
            }
            // 5.2：可变参数必须是最后一个
            if variadic && !self.at_op(")") {
                self.err("K-S044", "可变参数必须是参数表里的最后一个");
            }
        }
        out
    }

    fn starts_type(&self) -> bool {
        match self.kind() {
            Tok::Kw(k) => is_type_kw(k) || *k == "own" || *k == "borrow" || *k == "Handle",
            Tok::Ident(_) => true,
            _ => false,
        }
    }

    fn parse_type(&mut self) -> Type {
        let line = self.line();
        let mut first = self.parse_type_atom();
        first.line = line;
        if self.at_op("|") {
            while self.eat_op("|") {
                let t = self.parse_type_atom();
                first.union.push(t);
            }
        }
        first
    }

    /// 泛型右括号。嵌套泛型会连写成 `>>`，词法是移位运算符，这里拆开。
    fn eat_gt(&mut self) -> bool {
        if self.at_op(">") {
            self.bump();
            return true;
        }
        if self.at_op(">>") {
            if let Some(t) = self.toks.get_mut(self.pos) {
                t.kind = Tok::Op(">");
            }
            return true;
        }
        false
    }

    fn parse_type_atom(&mut self) -> Type {
        let line = self.line();
        let mut base = match self.kind().clone() {
            Tok::Ident(n) => {
                self.bump();
                n
            }
            Tok::Kw(k) if is_type_kw(k) => {
                self.bump();
                k.to_string()
            }
            Tok::Kw("delegate") => {
                self.bump();
                String::from("delegate")
            }
            _ => {
                self.err("K-S101", "这里需要一个类型");
                String::from("<err>")
            }
        };
        // 6.1：跨 space 引用类型写全限定名（`P.A.Box`）。点分只吃 Ident，
        // 遇到 `<` 就停——`P.List<int>` 这类留给 space 里再限定。
        while self.at_op(".") {
            if !matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::Ident(_))) {
                break;
            }
            self.bump();
            if let Tok::Ident(n) = self.kind().clone() {
                self.bump();
                base.push('.');
                base.push_str(&n);
            }
        }
        let mut args = Vec::new();
        if base == "delegate" && self.at_op("<") {
            // 11.4：回调类型 `delegate<def(int32, Handle) returns int32>`
            self.bump();
            self.skip_newlines();
            if self.at_kw("def") {
                self.bump();
            } else {
                self.err("K-S101", "delegate< 里面要写 def(参数) returns 返回类型");
            }
            self.expect_op("(");
            let mut ps = Vec::new();
            if !self.at_op(")") {
                loop {
                    self.skip_newlines();
                    ps.push(self.parse_type());
                    if !self.eat_op(",") {
                        break;
                    }
                }
            }
            self.expect_op(")");
            if self.at_kw("returns") || self.at_word("returns") {
                self.bump();
            } else {
                self.err("K-S101", "delegate 的 def(...) 后面要 `returns 类型`");
            }
            let ret = self.parse_type();
            if !self.eat_gt() {
                self.err("K-S101", "delegate<...> 没有闭合的 `>`");
            }
            ps.push(ret);
            return Type {
                name: "delegate".into(),
                args: ps,
                nullable: false,
                union: Vec::new(),
                line,
            };
        }
        if self.at_op("<") {
            self.bump();
            loop {
                self.skip_newlines();
                args.push(self.parse_type());
                if !self.eat_op(",") {
                    break;
                }
            }
            if !self.eat_gt() {
                self.err("K-S101", "泛型实参列表没有闭合的 `>`");
            }
        }
        let nullable = self.eat_op("?");
        Type {
            name: base,
            args,
            nullable,
            union: Vec::new(),
            line,
        }
    }

    // ---------------------------------------------------------------- 语句

    fn parse_block(&mut self) -> Block {
        let line = self.line();
        let start_line = line;
        if !self.eat_op("{") {
            self.err("K-S101", "这里应该开一个花括号块");
        }
        self.push_scope();
        let mut stmts = Vec::new();
        self.skip_newlines();
        while !self.at_eof() && !self.at_op("}") {
            let before = self.pos;
            if let Some(s) = self.parse_stmt() {
                stmts.push(s);
            }
            if self.pos == before {
                self.bump();
            }
            self.skip_newlines();
        }
        let end_line = self.line();
        if !self.eat_op("}") {
            // 文末少一个 `}` 以前是静默放行，等于把半截程序当编译通过
            self.err("K-S101", "块没有闭合：这里应该有一个 `}`");
        }
        self.pop_scope();
        let had_comment = block_has_comment(self.src, start_line, end_line);
        if stmts.is_empty() && !had_comment {
            self.diags.push(Diag::new(
                &self.file,
                start_line,
                1,
                "K-S041",
                "空块里没有注释：写一句说明为什么空，或者删掉这个块",
            ));
        }
        Block {
            stmts,
            line,
            had_comment,
        }
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        self.skip_newlines();
        let line = self.line();
        // 标签：ident : for/while
        if let Tok::Ident(name) = self.kind().clone() {
            if self
                .toks
                .get(self.pos + 1)
                .map(|t| t.kind.is_op(":"))
                .unwrap_or(false)
            {
                let next_is_loop = self
                    .toks
                    .get(self.pos + 2)
                    .map(|t| matches!(&t.kind, Tok::Kw(k) if *k == "for" || *k == "while" || *k == "group"))
                    .unwrap_or(false);
                if next_is_loop {
                    if self.label_depth > 0 {
                        self.err("K-S070", "循环标签只能有一层");
                    }
                    self.bump();
                    self.bump();
                    self.label_depth += 1;
                    let s = self.parse_stmt();
                    self.label_depth = self.label_depth.saturating_sub(1);
                    // 7.2：标签必须落到循环上，三条循环形态各自带 label 字段
                    return match s {
                        Some(Stmt::ForIn {
                            pat,
                            iter,
                            body,
                            line,
                            ..
                        }) => Some(Stmt::ForIn {
                            pat,
                            iter,
                            body,
                            label: Some(name),
                            line,
                        }),
                        Some(Stmt::While {
                            cond, body, line, ..
                        }) => Some(Stmt::While {
                            cond,
                            body,
                            label: Some(name),
                            line,
                        }),
                        Some(Stmt::ForClassic {
                            init,
                            cond,
                            step,
                            body,
                            line,
                            ..
                        }) => Some(Stmt::ForClassic {
                            init,
                            cond,
                            step,
                            body,
                            label: Some(name),
                            line,
                        }),
                        Some(Stmt::Group(b, line)) => {
                            // group 不是循环，break 到它没有语义；不许写成看上去能用的样子
                            self.err("K-S072", "标签只能标在 for / while 上");
                            Some(Stmt::Group(b, line))
                        }
                        other => other,
                    };
                }
            }
        }
        if self.at_op("}") {
            return None;
        }
        // 3.5：语句位置的 `{ ... }` 是裸块，自带一层作用域；`{}` 就是空块，
        // 一并走这条分支才能受"空块要写注释"（K-S041）的约束。
        // `{"k": v}` 这种字典字面量语句仍按表达式走。
        if self.at_op("{") && !self.brace_starts_dict() {
            let b = self.parse_block();
            self.eat_op(";");
            return Some(Stmt::Block(b, line));
        }
        if self.at_op(";") {
            self.bump();
            return None;
        }
        if self.at_kw("const") {
            self.bump();
            let ty = self.parse_type();
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => String::from("<err>"),
            };
            self.expect_op("=");
            let value = self.parse_expr();
            self.eat_op(";");
            self.declare(&name);
            return Some(Stmt::Decl {
                ty,
                name,
                value,
                line,
            });
        }
        if self.at_kw("if") {
            return Some(self.parse_if());
        }
        if self.at_kw("while") {
            self.bump();
            let cond = self.parse_condition();
            let body = self.parse_body_or_diag();
            return Some(Stmt::While {
                cond,
                body,
                label: None,
                line,
            });
        }
        if self.at_kw("for") {
            return Some(self.parse_for(None));
        }
        if self.at_word("match") {
            return Some(self.parse_match());
        }
        if self.at_kw("try") {
            return Some(self.parse_try());
        }
        if self.at_kw("throw") {
            self.bump();
            if self.at_op(";") || matches!(self.kind(), Tok::Newline) {
                self.eat_op(";");
                return Some(Stmt::Throw(None, line));
            }
            let e = self.parse_expr();
            self.eat_op(";");
            return Some(Stmt::Throw(Some(e), line));
        }
        if self.at_kw("return") {
            self.bump();
            if self.at_op(";") || matches!(self.kind(), Tok::Newline) || self.at_op("}") {
                self.eat_op(";");
                return Some(Stmt::Return(None, line));
            }
            let e = self.parse_expr();
            self.eat_op(";");
            return Some(Stmt::Return(Some(e), line));
        }
        if self.at_kw("break") || self.at_kw("continue") {
            let is_break = self.at_kw("break");
            self.bump();
            let label = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    Some(n)
                }
                _ => None,
            };
            self.eat_op(";");
            return Some(if is_break {
                Stmt::Break(label, line)
            } else {
                Stmt::Continue(label, line)
            });
        }
        if self.at_kw("group") {
            self.bump();
            let b = self.parse_block();
            self.eat_op(";");
            return Some(Stmt::Group(b, line));
        }
        if self.at_word("with") {
            self.bump();
            let kind = match self.kind().clone() {
                Tok::Kw(k) => {
                    self.bump();
                    k.to_string()
                }
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => String::from("<err>"),
            };
            let expr = if self.at_op("(") {
                self.bump();
                let e = self.parse_expr();
                self.expect_op(")");
                e
            } else {
                self.parse_expr()
            };
            let body = self.parse_body_or_diag();
            return Some(Stmt::With {
                kind,
                expr,
                body,
                line,
            });
        }
        if matches!(self.kind(), Tok::Ident(s) if s == "assert") {
            self.bump();
            let cond = self.parse_expr();
            let msg = if self.eat_op(",") {
                Some(self.parse_expr())
            } else {
                None
            };
            self.eat_op(";");
            return Some(Stmt::Assert { cond, msg, line });
        }
        // Var 声明
        if self.at_kw("Var") {
            self.bump();
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => String::from("<err>"),
            };
            self.expect_op("=");
            let value = self.parse_expr();
            self.eat_op(";");
            self.declare(&name);
            return Some(Stmt::VarDecl { name, value, line });
        }
        // 前缀式声明：Type name = expr
        if self.starts_type() && self.looks_like_decl() {
            let ty = self.parse_type();
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                Tok::Kw(k) if is_type_kw(k) => {
                    // 关键字当变量名（允许作字段/参数名）
                    self.bump();
                    k.to_string()
                }
                _ => {
                    self.err("K-S101", "变量名缺失");
                    String::from("<err>")
                }
            };
            self.expect_op("=");
            let value = self.parse_expr();
            self.eat_op(";");
            self.note_decl(&name);
            return Some(Stmt::Decl {
                ty,
                name,
                value,
                line,
            });
        }
        // 冒号注解：x: int = 0  → K-S010
        if let Tok::Ident(name) = self.kind().clone() {
            if self
                .toks
                .get(self.pos + 1)
                .map(|t| t.kind.is_op(":"))
                .unwrap_or(false)
                && !self
                    .toks
                    .get(self.pos + 2)
                    .map(|t| t.kind.is_op("="))
                    .unwrap_or(false)
            {
                self.err(
                    "K-S010",
                    format!("`{name}:` 这种冒号注解不是本语言写法，类型写在名字前"),
                );
                // 尽量继续：跳过后继续本行
                self.bump();
                self.bump();
                let _ = self.parse_type();
                if self.eat_op("=") {
                    let _ = self.parse_expr();
                }
                self.eat_op(";");
                return None;
            }
        }
        // 推导声明：name := expr
        if let Tok::Ident(name) = self.kind().clone() {
            if self
                .toks
                .get(self.pos + 1)
                .map(|t| t.kind.is_op(":="))
                .unwrap_or(false)
            {
                if self.declared_here(&name) || self.declared_outer(&name) {
                    self.diags.push(Diag::new(
                        &self.file,
                        line,
                        1,
                        "K-S012",
                        format!("`{name}` 已经声明过，`:=` 只能用于新变量"),
                    ));
                }
                self.bump();
                self.bump();
                let value = self.parse_expr();
                self.eat_op(";");
                if self.declared_outer(&name) && !self.declared_here(&name) {
                    self.diags.push(Diag::new(
                        &self.file,
                        line,
                        1,
                        "K-S081",
                        format!("内层 `{name}` 遮蔽了外层的同名变量"),
                    ));
                }
                self.declare(&name);
                return Some(Stmt::Infer { name, value, line });
            }
        }
        // 5.5 局部函数（可捕获外层变量）
        if self.at_kw("def")
            || (self.at_kw("async")
                && self
                    .toks
                    .get(self.pos + 1)
                    .map(|t| matches!(&t.kind, Tok::Kw("def")))
                    .unwrap_or(false))
        {
            if let Some(f) = self.parse_func_opt(true, Vec::new()) {
                return Some(Stmt::LocalFunc(Box::new(f)));
            }
            return None;
        }
        // 表达式语句或赋值
        let e = self.parse_expr();
        // 后置自增/自减：`i++;` 等价于 `i += 1;`
        if self.at_op("++") || self.at_op("--") {
            let op = if self.at_op("++") { "+=" } else { "-=" };
            self.bump();
            self.eat_op(";");
            return Some(Stmt::Assign {
                target: e,
                op: String::from(op),
                value: Expr {
                    kind: ExprKind::Int(String::from("1")),
                    line,
                    col: 1,
                },
                line,
            });
        }
        if let Some(op) = assign_op(self.kind()) {
            let op = op.to_string();
            self.bump();
            let value = self.parse_expr();
            self.eat_op(";");
            return Some(Stmt::Assign {
                target: e,
                op,
                value,
                line,
            });
        }
        self.eat_op(";");
        Some(Stmt::Expr(e))
    }

    /// `{` 起头的语句是不是字典字面量：`{"k": v}`、`{k: v}` 都算，裸块不算。
    fn brace_starts_dict(&self) -> bool {
        let key_ok = matches!(
            self.toks.get(self.pos + 1).map(|t| &t.kind),
            Some(Tok::Str { .. }) | Some(Tok::Ident(_))
        );
        key_ok
            && self
                .toks
                .get(self.pos + 2)
                .map(|t| t.kind.is_op(":"))
                .unwrap_or(false)
    }

    fn note_decl(&mut self, name: &str) {        if self.declared_outer(name) {
            let (l, c) = (self.line(), self.col());
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S081",
                format!("内层 `{name}` 遮蔽了外层的同名变量"),
            ));
        }
        self.declare(name);
    }

    /// `类型 名字 (= 初值 | ;)` 才算声明；`xs [0]`、`f(x)` 这类不是。
    fn looks_like_decl(&self) -> bool {
        let mut i = self.pos;
        match self.toks.get(i).map(|t| &t.kind) {
            Some(Tok::Ident(_)) | Some(Tok::Kw(_)) => i += 1,
            _ => return false,
        }
        let mut depth = 0i32;
        loop {
            match self.toks.get(i).map(|t| &t.kind) {
                Some(Tok::Ident(_)) | Some(Tok::Kw(_)) if depth > 0 => i += 1,
                Some(Tok::Op("<")) => {
                    depth += 1;
                    i += 1;
                }
                Some(Tok::Op(">")) if depth > 0 => {
                    depth -= 1;
                    i += 1;
                }
                // 嵌套泛型连写时词法给出的是移位符：`dict<str, list<int>>`
                // 的 `>>` 在类型里一次关两层，漏了这一支会被当成表达式语句
                Some(Tok::Op(">>")) if depth > 0 => {
                    depth = if depth >= 2 { depth - 2 } else { 0 };
                    i += 1;
                }
                Some(Tok::Op(",")) if depth > 0 => i += 1,
                // 4.3 / 4.5：泛型实参里也能写可空与联合（`dict<str, int?>`、`list<int | str>`），
                // 少了这两个分支，类型声明会被当成表达式语句，报「这里需要一个表达式」
                Some(Tok::Op("?")) if depth > 0 => i += 1,
                Some(Tok::Op("|")) if depth > 0 => i += 1,
                Some(Tok::Op(".")) => i += 2,
                _ => break,
            }
        }
        if depth != 0 {
            return false;
        }
        loop {
            match self.toks.get(i).map(|t| &t.kind) {
                Some(Tok::Op("?")) => i += 1,
                Some(Tok::Op("|")) => {
                    i += 1;
                    if matches!(
                        self.toks.get(i).map(|t| &t.kind),
                        Some(Tok::Ident(_)) | Some(Tok::Kw(_))
                    ) {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        matches!(self.toks.get(i).map(|t| &t.kind), Some(Tok::Ident(_)))
            && matches!(
                self.toks.get(i + 1).map(|t| &t.kind),
                Some(Tok::Op("=")) | Some(Tok::Op(";"))
            )
    }

    /// 实参或括号里出现 `=`：赋值是语句，不是表达式（K-S080）。
    fn note_assign_in_expr(&mut self) {
        while self.at_op("=") {
            let (l, c) = (self.line(), self.col());
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S080",
                "赋值是语句，不是表达式；这里要拆成两条语句",
            ));
            self.bump();
            let _ = self.parse_expr();
        }
    }

    fn is_ctor_name(&self, n: &str) -> bool {
        self.kind_name.as_ref().map(|k| k == n).unwrap_or(false)
    }

    fn parse_condition(&mut self) -> Expr {
        let e = self.parse_expr();
        match e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(..) | ExprKind::Dec(_) => {
                self.diags.push(Diag::new(
                    &self.file,
                    e.line,
                    e.col,
                    "K-T090",
                    "条件必须是 bool，这里是一个非布尔的字面量",
                ));
            }
            _ => {}
        }
        e
    }

    fn parse_body_or_diag(&mut self) -> Block {
        if !self.at_op("{") {
            let (l, c) = (self.line(), self.col());
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S043",
                "单语句也要花括号，这里少了一对 {}",
            ));
            // 把这一条语句当成块，保证继续
            let mut stmts = Vec::new();
            if let Some(s) = self.parse_stmt() {
                stmts.push(s);
            }
            return Block {
                stmts,
                line: l,
                had_comment: false,
            };
        }
        self.parse_block()
    }

    fn parse_if(&mut self) -> Stmt {
        let line = self.line();
        self.bump(); // if
        let cond = self.parse_condition();
        let then = self.parse_body_or_diag();
        let mut els = None;
        // 允许 else 在下一行
        let save = self.pos;
        self.skip_newlines();
        if self.at_kw("else") {
            self.bump();
            if self.at_kw("if") {
                els = Some(Box::new(self.parse_if()));
            } else if self.at_op(":") {
                // Python 风格 else:（缩进模式已被改写，这里只可能是手写残留）
                self.bump();
                let b = self.parse_body_or_diag();
                els = Some(Box::new(Stmt::If {
                    cond: Expr {
                        kind: ExprKind::Bool(true),
                        line,
                        col: 1,
                    },
                    then: b,
                    els: None,
                    line,
                }));
            } else {
                let b = self.parse_body_or_diag();
                els = Some(Box::new(Stmt::If {
                    cond: Expr {
                        kind: ExprKind::Bool(true),
                        line,
                        col: 1,
                    },
                    then: b,
                    els: None,
                    line,
                }));
            }
        } else {
            self.pos = save;
        }
        Stmt::If {
            cond,
            then,
            els,
            line,
        }
    }

    fn parse_for(&mut self, label: Option<String>) -> Stmt {
        let line = self.line();
        self.bump(); // for
                     // 迭代式： pattern in expr
        let save = self.pos;
        // 7.2：先试 (k, v) in ...——元组解构拿 dict 的键值对
        if self.at_op("(") {
            if let Some(pat) = self.try_tuple_pattern() {
                if self.at_kw("in") {
                    self.bump();
                    let iter = self.parse_expr();
                    let body = self.parse_body_or_diag();
                    return Stmt::ForIn {
                        pat,
                        iter,
                        body,
                        label,
                        line,
                    };
                }
            }
            self.pos = save;
        }
        // 再试单名字 / 区间等普通模式
        if self.at_op("(") {
            let pat = self.parse_pattern();
            if self.at_kw("in") {
                self.bump();
                let iter = self.parse_expr();
                let body = self.parse_body_or_diag();
                return Stmt::ForIn {
                    pat,
                    iter,
                    body,
                    label,
                    line,
                };
            }
            self.pos = save;
        }
        if self.starts_type() || matches!(self.kind(), Tok::Ident(_)) {
            // 可能是 for int i = 0; ... 也可能是 for x in xs
            let save2 = self.pos;
            if self.starts_type() && self.looks_like_decl() {
                let ty = self.parse_type();
                let name = match self.kind().clone() {
                    Tok::Ident(n) => {
                        self.bump();
                        n
                    }
                    _ => String::from("<err>"),
                };
                self.expect_op("=");
                let value = self.parse_expr();
                self.expect_op(";");
                let init = Stmt::Decl {
                    ty,
                    name: name.clone(),
                    value,
                    line,
                };
                let cond = self.parse_expr();
                self.expect_op(";");
                let step = self.parse_simple_stmt();
                let body = self.parse_body_or_diag();
                return Stmt::ForClassic {
                    init: Box::new(init),
                    cond,
                    step: Box::new(step),
                    body,
                    label,
                    line,
                };
            }
            self.pos = save2;
            let name = match self.kind().clone() {
                Tok::Ident(n) => {
                    self.bump();
                    n
                }
                _ => String::from("<err>"),
            };
            if self.at_kw("in") {
                self.bump();
                let iter = self.parse_expr();
                let body = self.parse_body_or_diag();
                return Stmt::ForIn {
                    pat: Pattern::Name(name),
                    iter,
                    body,
                    label,
                    line,
                };
            }
            // 退化成表达式语句的循环，报错但不崩
            self.err(
                "K-S101",
                "for 后面要么是 `名字 in 表达式`，要么是 `类型 名字 = 值; 条件; 步进`",
            );
            let _ = self.parse_expr();
            let body = self.parse_body_or_diag();
            return Stmt::ForIn {
                pat: Pattern::Wildcard,
                iter: Expr {
                    kind: ExprKind::Null,
                    line,
                    col: 1,
                },
                body,
                label,
                line,
            };
        }
        self.err("K-S101", "for 缺少循环变量");
        let body = self.parse_body_or_diag();
        Stmt::ForIn {
            pat: Pattern::Wildcard,
            iter: Expr {
                kind: ExprKind::Null,
                line,
                col: 1,
            },
            body,
            label,
            line,
        }
    }

    fn parse_simple_stmt(&mut self) -> Stmt {
        let line = self.line();
        let e = self.parse_expr();
        if let Some(op) = assign_op(self.kind()) {
            let op = op.to_string();
            self.bump();
            let value = self.parse_expr();
            return Stmt::Assign {
                target: e,
                op,
                value,
                line,
            };
        }
        // 后置自增/自减当语句：`i++;` 等价于 `i += 1;`
        if self.at_op("++") || self.at_op("--") {
            let op = if self.at_op("++") { "+=" } else { "-=" };
            self.bump();
            return Stmt::Assign {
                target: e,
                op: String::from(op),
                value: Expr {
                    kind: ExprKind::Int(String::from("1")),
                    line,
                    col: 1,
                },
                line,
            };
        }
        Stmt::Expr(e)
    }

    fn parse_match(&mut self) -> Stmt {
        let line = self.line();
        self.bump(); // match
        let subject = self.parse_expr();
        self.expect_op("{");
        self.skip_newlines();
        let mut arms = Vec::new();
        let mut has_else = false;
        while !self.at_eof() && !self.at_op("}") {
            if self.at_kw("else") {
                self.bump();
                let b = self.parse_block();
                has_else = true;
                arms.push((vec![Pattern::Wildcard], b));
                self.skip_newlines();
                continue;
            }
            // 一个分支可以列多个模式：301, 302 { ... }
            let mut pats = vec![self.parse_pattern()];
            while self.eat_op(",") {
                self.skip_newlines();
                pats.push(self.parse_pattern());
            }
            if self.at_op(":") {
                self.bump();
            }
            if !self.at_op("{") {
                self.err("K-S043", "match 的每个分支都要花括号块");
            }
            let b = self.parse_block();
            arms.push((pats, b));
            self.skip_newlines();
        }
        self.eat_op("}");
        // 7.3 的穷尽判定挪到语义层（sema）：只有它知道 `Color.Red` 是不是枚举成员。
        // 这里只留语法结构，不再无条件报 K-T091。
        Stmt::Match {
            subject,
            arms,
            has_else,
            line,
        }
    }

    /// 7.2：`(k, v)` 这种元组模式。只在「括号里全是名字、逗号分隔」时才成立，
    /// 不然退回普通表达式的解析路径（`(a + b)` 还是表达式）。
    fn try_tuple_pattern(&mut self) -> Option<Pattern> {
        let save = self.pos;
        if !self.eat_op("(") {
            return None;
        }
        let mut names = Vec::new();
        loop {
            let n = match self.kind().clone() {
                Tok::Ident(n) => n,
                _ => {
                    self.pos = save;
                    return None;
                }
            };
            self.bump();
            names.push(Pattern::Name(n));
            if self.eat_op(",") {
                continue;
            }
            if self.eat_op(")") {
                break;
            }
            self.pos = save;
            return None;
        }
        if names.len() < 2 {
            self.pos = save;
            return None;
        }
        Some(Pattern::Tuple(names))
    }

    fn parse_pattern(&mut self) -> Pattern {
        let lo = self.parse_expr_no_range();
        if self.eat_op("..") {
            let hi = self.parse_expr_no_range();
            return Pattern::Range(lo, hi);
        }
        let e = lo;
        match e.kind {
            ExprKind::Ident(n) => Pattern::Name(n),
            _ => Pattern::Lit(e),
        }
    }

    /// 解析到 `..` 之前为止：区间模式 `400..499` 不能把 `..` 吃进表达式。
    fn parse_expr_no_range(&mut self) -> Expr {
        self.parse_expr()
    }

    fn parse_try(&mut self) -> Stmt {
        let line = self.line();
        self.bump(); // try
        let body = self.parse_body_or_diag();
        let mut catches = Vec::new();
        let mut finally = None;
        loop {
            let save = self.pos;
            self.skip_newlines();
            if self.at_kw("catch") {
                self.bump();
                let ty = self.parse_type();
                let name = match self.kind().clone() {
                    Tok::Ident(n) => {
                        self.bump();
                        n
                    }
                    _ => String::from("<err>"),
                };
                let b = self.parse_body_or_diag();
                if b.stmts.is_empty() && !b.had_comment {
                    let (l, c) = (b.line, 1);
                    self.diags.push(Diag::new(
                        &self.file,
                        l,
                        c,
                        "K-T100",
                        "catch 块是空的：要么记一条日志，要么写 ignore(e)",
                    ));
                }
                catches.push((ty, name, b));
                continue;
            }
            if self.at_kw("finally") {
                self.bump();
                finally = Some(self.parse_body_or_diag());
                continue;
            }
            self.pos = save;
            break;
        }
        if catches.is_empty() && finally.is_none() {
            self.diags.push(Diag::new(
                &self.file,
                line,
                1,
                "K-S101",
                "try 后面必须有 catch 或 finally",
            ));
        }
        Stmt::Try {
            body,
            catches,
            finally,
            line,
        }
    }

    // ---------------------------------------------------------------- 表达式

    /// 表达式解析入口（优先级爬升）。最外层不管结合性，交给各层的循环处理。
    pub fn parse_expr(&mut self) -> Expr {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Expr {
        let cond = self.parse_binary(0);
        if self.at_op("?") {
            let line = self.line();
            self.bump();
            let a = self.parse_ternary();
            self.expect_op(":");
            let b = self.parse_ternary();
            return Expr {
                kind: ExprKind::Ternary(Box::new(cond), Box::new(a), Box::new(b)),
                line,
                col: 1,
            };
        }
        cond
    }

    fn parse_binary(&mut self, min_prec: u8) -> Expr {
        let mut lhs = self.parse_unary();
        let mut steps = 0u32;
        loop {
            // 左结合链每多一个运算符就多一层树：一条 2 万项的和式能把
            // 后面所有递归遍历（语义、代码生成、Drop）一起打穿。
            steps += 1;
            if steps > 512 {
                if !self.depth_reported {
                    self.depth_reported = true;
                    self.err("K-S101", "同一条表达式里的运算符超过 512 个：拆成几条语句");
                }
                break;
            }
            // is / as：2.6 的运算符，却不在 2.5 的 48 关键字表里，按词形匹配
            if self.at_word("is") {
                self.bump();
                let t = self.parse_type();
                lhs = Expr {
                    line: lhs.line,
                    col: lhs.col,
                    kind: ExprKind::Is(Box::new(lhs), t),
                };
                continue;
            }
            if self.at_word("in") {
                let (line, col) = (lhs.line, lhs.col);
                self.bump();
                let rhs = self.parse_binary(7);
                lhs = Expr {
                    kind: ExprKind::Binary("in", Box::new(lhs), Box::new(rhs)),
                    line,
                    col,
                };
                continue;
            }
            if self.at_word("as") {
                let (line, col) = (lhs.line, lhs.col);
                self.bump();
                let soft = self.eat_op("?");
                let t = self.parse_type();
                lhs = Expr {
                    kind: ExprKind::Cast(Box::new(lhs), t, soft),
                    line,
                    col,
                };
                continue;
            }
            let Some((op, prec)) = bin_op(self.kind()) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            let (line, col) = (lhs.line, lhs.col);
            self.bump();
            // 2.6：幂是右结合（2 ** 3 ** 2 == 512），与数学写法一致；其余同级一律左结合。
            // 用同一优先级递归，等价于把右边整体当作一个操作数。
            let rhs = self.parse_binary(if op == "**" { prec } else { prec + 1 });
            lhs = Expr {
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
                line,
                col,
            };
        }
        lhs
    }

    fn parse_unary(&mut self) -> Expr {
        let line = self.line();
        let col = self.col();
        if let Tok::Op(op) = self.kind().clone() {
            if matches!(op, "-" | "!" | "~" | "++" | "--") {
                let s: &'static str = match op {
                    "-" => "-",
                    "!" => "!",
                    "~" => "~",
                    "++" => "++",
                    _ => "--",
                };
                self.bump();
                let e = self.parse_unary();
                return Expr {
                    kind: ExprKind::Unary(s, Box::new(e)),
                    line,
                    col,
                };
            }
        }
        if self.at_kw("await") {
            self.bump();
            let e = self.parse_unary();
            return Expr {
                kind: ExprKind::Await(Box::new(e)),
                line,
                col,
            };
        }
        // `move x`：语义在 sema（移交后旧名字作废），语法上只是前缀。
        if self.at_kw("move") {
            self.bump();
            let e = self.parse_unary();
            return Expr {
                kind: ExprKind::Move(Box::new(e)),
                line,
                col,
            };
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Expr {
        let mut e = self.parse_primary();
        loop {
            if self.at_op(".") {
                self.bump();
                let name = match self.kind().clone() {
                    Tok::Ident(n) => {
                        self.bump();
                        n
                    }
                    Tok::Kw(k) => {
                        self.bump();
                        k.to_string()
                    }
                    _ => {
                        self.err("K-S101", "`.` 后面要有成员名");
                        break;
                    }
                };
                let (line, col) = (e.line, e.col);
                e = Expr {
                    kind: ExprKind::Field(Box::new(e), name),
                    line,
                    col,
                };
                continue;
            }
            if self.at_op("?.") {
                self.bump();
                let name = match self.kind().clone() {
                    Tok::Ident(n) => {
                        self.bump();
                        n
                    }
                    _ => String::from("<err>"),
                };
                let (line, col) = (e.line, e.col);
                e = Expr {
                    kind: ExprKind::Field(Box::new(e), format!("?.{name}")),
                    line,
                    col,
                };
                continue;
            }
            if self.at_op("(") {
                self.bump();
                let mut args = Vec::new();
                self.skip_newlines();
                if !self.at_op(")") {
                    loop {
                        self.skip_newlines();
                        // 命名参数 name: value
                        if let Tok::Ident(n) = self.kind().clone() {
                            if self
                                .toks
                                .get(self.pos + 1)
                                .map(|t| t.kind.is_op(":"))
                                .unwrap_or(false)
                            {
                                self.bump();
                                self.bump();
                                let v = self.parse_expr();
                                let (line, col) = (v.line, v.col);
                                args.push(Expr {
                                    kind: ExprKind::Field(Box::new(v), format!("@named:{n}")),
                                    line,
                                    col,
                                });
                                if !self.eat_op(",") {
                                    break;
                                }
                                continue;
                            }
                        }
                        args.push(self.parse_expr());
                        self.note_assign_in_expr();
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op(")");
                let (line, col) = (e.line, e.col);
                e = Expr {
                    kind: ExprKind::Call(Box::new(e), args),
                    line,
                    col,
                };
                continue;
            }
            if self.at_op("[") {
                self.bump();
                let idx = self.parse_expr();
                self.expect_op("]");
                let (line, col) = (e.line, e.col);
                e = Expr {
                    kind: ExprKind::Index(Box::new(e), Box::new(idx)),
                    line,
                    col,
                };
                continue;
            }
            if self.at_op("!") {
                self.bump();
                let (line, col) = (e.line, e.col);
                e = Expr {
                    kind: ExprKind::NotNull(Box::new(e)),
                    line,
                    col,
                };
                continue;
            }
            break;
        }
        e
    }

    /// 插值串降级成 `Str.format("模板", 值1, 值2, ...)`。
    /// 模板里的 `{expr}` 换成 `{}`，`{{`/`}}` 还原成单个花括号。
    fn interp_expr(&mut self, text: &str, line: u32, col: u32) -> ExprKind {
        let mut tpl = String::new();
        let mut vals: Vec<Expr> = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '{' && i + 1 < chars.len() && chars[i + 1] == '{' {
                tpl.push('{');
                i += 2;
                continue;
            }
            if chars[i] == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
                tpl.push('}');
                i += 2;
                continue;
            }
            if chars[i] == '{' {
                let mut depth = 0;
                let mut j = i;
                while j < chars.len() {
                    if chars[j] == '{' {
                        depth += 1;
                    } else if chars[j] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                if j >= chars.len() {
                    self.diags.push(Diag::new(
                        &self.file,
                        line,
                        col,
                        "K-S101",
                        "插值里的花括号没有闭合",
                    ));
                    break;
                }
                let src: String = chars[i + 1..j].iter().collect();
                let sub = crate::lex::lex(&self.file, &src);
                let mut p = Parser::new(&self.file, &src, sub.toks);
                let e = p.parse_expr();
                for mut d in p.diags {
                    d.line += line.saturating_sub(1);
                    self.diags.push(d);
                }
                vals.push(e);
                tpl.push_str("{}");
                i = j + 1;
                continue;
            }
            tpl.push(chars[i]);
            i += 1;
        }
        let mut args = vec![Expr {
            kind: ExprKind::Str(tpl, false),
            line,
            col,
        }];
        args.extend(vals);
        let callee = Expr {
            kind: ExprKind::Field(
                Box::new(Expr {
                    kind: ExprKind::Ident(String::from("Str")),
                    line,
                    col,
                }),
                String::from("format"),
            ),
            line,
            col,
        };
        ExprKind::Call(Box::new(callee), args)
    }

    fn parse_primary(&mut self) -> Expr {
        // 递归下降没有天然上限，300 层括号就能把原生栈打穿（0xC00000FD 段错误）。
        // 超限后一次报错、把剩下的 token 吞掉，让外层按「已出错」的路径解开。
        if self.depth >= 96 {
            if !self.depth_reported {
                self.depth_reported = true;
                self.err("K-S101", "表达式嵌套超过 96 层：拆成几个中间变量再算");
            }
            while !self.at_eof() {
                self.bump();
            }
            return Expr {
                kind: ExprKind::Int("0".to_string()),
                line: self.line(),
                col: self.col(),
            };
        }
        self.depth += 1;
        let e = self.parse_primary_inner();
        self.depth -= 1;
        e
    }

    fn parse_primary_inner(&mut self) -> Expr {
        let line = self.line();
        let col = self.col();
        let kind = match self.kind().clone() {
            Tok::Int(s) => {
                self.bump();
                // 9.4：时间单位字面量 200ms / 3s / 2m；不带单位就是普通整数
                let unit = match self.kind().clone() {
                    Tok::Ident(u) if u == "ms" || u == "s" || u == "m" => {
                        self.bump();
                        Some(u)
                    }
                    _ => None,
                };
                match unit {
                    None => ExprKind::Int(s),
                    Some(u) => {
                        let n: i64 = s.parse().unwrap_or(0);
                        let ms = match u.as_str() {
                            "ms" => n,
                            "s" => n.saturating_mul(1000),
                            _ => n.saturating_mul(60_000),
                        };
                        ExprKind::Duration(ms.to_string())
                    }
                }
            }
            Tok::Float(s) => {
                self.bump();
                ExprKind::Float(s)
            }
            Tok::Dec(s) => {
                self.bump();
                ExprKind::Dec(s)
            }
            Tok::Char(c) => {
                self.bump();
                ExprKind::Char(c)
            }
            Tok::Str { text, interp } => {
                self.bump();
                if interp {
                    self.interp_expr(&text, line, col)
                } else {
                    ExprKind::Str(text, false)
                }
            }
            Tok::Bytes(b) => {
                self.bump();
                ExprKind::Bytes(b)
            }
            Tok::Kw("true") => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::Kw("false") => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Kw("null") => {
                self.bump();
                ExprKind::Null
            }
            Tok::Kw("self") => {
                self.bump();
                ExprKind::SelfRef
            }
            Tok::Kw("super") => {
                self.bump();
                ExprKind::SuperRef
            }
            Tok::Kw("new") => {
                self.bump();
                let name = self.parse_dotted_name();
                let mut args = Vec::new();
                if self.at_op("(") {
                    self.bump();
                    self.skip_newlines();
                    if !self.at_op(")") {
                        loop {
                            self.skip_newlines();
                            args.push(self.parse_expr());
                            if !self.eat_op(",") {
                                break;
                            }
                        }
                    }
                    self.expect_op(")");
                }
                ExprKind::New(name, args)
            }
            Tok::Kw("def") => {
                // 5.5：lambda 字面量 `def(int x) returns int { ... }` —— 无名的局部函数，
                // 在表达式位置出现就是一个函数值（可当 delegate、可当 BCL 回调）。
                self.bump();
                self.expect_op("(");
                let params = self.parse_params();
                self.expect_op(")");
                let ret = if self.at_kw("returns") || self.at_word("returns") {
                    self.bump();
                    Some(self.parse_type())
                } else {
                    None
                };
                self.skip_newlines();
                let body = self.parse_block();
                ExprKind::Lambda(params, ret, body)
            }
            Tok::Kw("spawn") => {
                self.bump();
                let e = self.parse_expr();
                ExprKind::Unary("spawn", Box::new(e))
            }
            // 5.5：`&name` —— 按引用捕获外层变量（只对闭包有意义，语义层核对外层可见性）
            Tok::Op("&") => {
                self.bump();
                if let Tok::Ident(n) = self.cur().kind.clone() {
                    self.bump();
                    ExprKind::Ident(format!("&{n}"))
                } else {
                    self.err("K-S101", "`&` 后面要跟一个变量名（按引用捕获）");
                    ExprKind::Null
                }
            }
            Tok::Ident(n) => {
                self.bump();
                // 11.2：`sizeof(T)` 是编译期常量，用来给跨边界的结构体写尺寸断言
                if n == "sizeof" && self.at_op("(") {
                    self.bump();
                    self.skip_newlines();
                    let ty = self.parse_type();
                    self.skip_newlines();
                    self.expect_op(")");
                    ExprKind::SizeOf(ty)
                } else {
                    ExprKind::Ident(n)
                }
            }
            Tok::Op("(") => {
                self.bump();
                let mut items = Vec::new();
                self.skip_newlines();
                if !self.at_op(")") {
                    loop {
                        self.skip_newlines();
                        items.push(self.parse_expr());
                        self.note_assign_in_expr();
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op(")");
                if items.len() == 1 {
                    return items.pop().unwrap();
                }
                ExprKind::Tuple(items)
            }
            Tok::Op("[") => {
                self.bump();
                let mut items = Vec::new();
                self.skip_newlines();
                if !self.at_op("]") {
                    loop {
                        self.skip_newlines();
                        items.push(self.parse_expr());
                        self.note_assign_in_expr();
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op("]");
                ExprKind::List(items)
            }
            Tok::Op("{") => {
                self.bump();
                let mut pairs = Vec::new();
                self.skip_newlines();
                if !self.at_op("}") {
                    loop {
                        self.skip_newlines();
                        let k = self.parse_expr();
                        self.expect_op(":");
                        let v = self.parse_expr();
                        pairs.push((k, v));
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op("}");
                ExprKind::Dict(pairs)
            }
            Tok::Kw(k) if is_type_kw(k) => {
                // 类型转换写法 int(x)、float(x)
                self.bump();
                let name = k.to_string();
                if self.at_op("(") {
                    self.bump();
                    let mut args = Vec::new();
                    if !self.at_op(")") {
                        loop {
                            args.push(self.parse_expr());
                            if !self.eat_op(",") {
                                break;
                            }
                        }
                    }
                    self.expect_op(")");
                    ExprKind::Call(
                        Box::new(Expr {
                            kind: ExprKind::Ident(name),
                            line,
                            col,
                        }),
                        args,
                    )
                } else {
                    ExprKind::Ident(name)
                }
            }
            _ => {
                self.err("K-S101", "这里需要一个表达式");
                self.bump();
                ExprKind::Null
            }
        };
        Expr { kind, line, col }
    }
}

fn is_type_kw(k: &str) -> bool {
    matches!(
        k,
        "int"
            | "int8"
            | "int16"
            | "int32"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "float"
            | "float32"
            | "decimal"
            | "bool"
            | "char"
            | "str"
            | "bytes"
            | "void"
            | "Var"
            | "Handle"
    )
}

/// 48：DLL 路径规则，与 Penumbra 侧 `type X = lib "…"` 的路径规则同源。
///
/// 裸名（`user32.dll`）留给系统搜索（System32、PATH）；`./` `../` 相对项目，
/// 最多一层 `..`；绝对路径与 UNC 一律拒绝——写死绝对路径的程序只能在你这台机器上编译。
fn check_dll_path(path: &str) -> Result<(), (&'static str, String)> {
    let p = path.trim();
    if p.is_empty() {
        return Err((
            "K-R104",
            "dll 路径不能为空：写库名（\"user32.dll\"）或相对路径（\"./native/x.dll\"）".into(),
        ));
    }
    let bytes = p.as_bytes();
    let absolute = p.starts_with("\\\\")
        || p.starts_with("//")
        || p.starts_with('/')
        || (bytes.len() >= 2 && bytes[1] == b':')
        || p.starts_with("\\\\?\\");
    if absolute {
        return Err((
            "K-R104",
            format!("`{p}` 是绝对路径：改写成 ./ 或 ../ 相对项目的路径，绝对路径换台机器就编不过"),
        ));
    }
    let ups = p.split(['/', '\\']).filter(|seg| *seg == "..").count();
    if ups > 1 {
        return Err((
            "K-R103",
            format!("`{p}` 向上超过了项目目录（只允许最多一层 ..）：把库放进项目里再引用"),
        ));
    }
    Ok(())
}

fn ty_key(t: &Type) -> String {    let mut s = t.name.clone();
    if !t.args.is_empty() {
        s.push('<');
        for (i, a) in t.args.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&ty_key(a));
        }
        s.push('>');
    }
    if t.nullable {
        s.push('?');
    }
    s
}

fn assign_op(t: &Tok) -> Option<&'static str> {
    match t {
        Tok::Op(o) => match *o {
            "=" => Some("="),
            "+=" => Some("+="),
            "-=" => Some("-="),
            "*=" => Some("*="),
            "/=" => Some("/="),
            "%=" => Some("%="),
            "??=" => Some("??="),
            _ => None,
        },
        _ => None,
    }
}

fn bin_op(t: &Tok) -> Option<(&'static str, u8)> {
    // `and` / `or` / `in` 是关键字而不是符号，但优先级位置与 `&&` / `||` / `<` 相同
    if let Tok::Kw(k) = t {
        return match *k {
            "and" => Some(("and", 3)),
            "or" => Some(("or", 2)),
            "in" => Some(("in", 8)),
            _ => None,
        };
    }
    match t {
        Tok::Op(o) => {
            let p = match *o {
                "??" => 1,
                "||" => 2,
                "&&" => 3,
                "|" => 4,
                "^" => 5,
                "&" => 6,
                "==" | "!=" => 7,
                "<" | "<=" | ">" | ">=" => 8,
                "<<" | ">>" => 9,
                "+" | "-" => 10,
                "*" | "/" | "%" => 11,
                "**" => 12,
                _ => return None,
            };
            let s: &'static str = match *o {
                "??" => "??",
                "||" => "||",
                "&&" => "&&",
                "|" => "|",
                "^" => "^",
                "&" => "&",
                "==" => "==",
                "!=" => "!=",
                "<" => "<",
                "<=" => "<=",
                ">" => ">",
                ">=" => ">=",
                "<<" => "<<",
                ">>" => ">>",
                "+" => "+",
                "-" => "-",
                "*" => "*",
                "/" => "/",
                "%" => "%",
                _ => "**",
            };
            Some((s, p))
        }
        _ => None,
    }
}

/// 空块判定需要知道原始源码里那一对花括号之间有没有注释（K-S041）。
fn block_has_comment(src: &str, start: u32, end: u32) -> bool {
    let lines: Vec<&str> = src.lines().collect();
    let a = start.saturating_sub(1) as usize;
    let b = (end as usize).min(lines.len());
    lines
        .get(a..b)
        .map(|sl| sl.iter().any(|l| l.contains("//") || l.contains("/*")))
        .unwrap_or(false)
}

/// 5.2：默认值只收编译期常量——字面量、常量名、以及它们的一元/二元运算。
/// 函数调用、new、成员访问一律不算：读到签名就该知道调用代价。
fn expr_is_compile_const(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Dec(_)
        | ExprKind::Str(_, _)
        | ExprKind::Bytes(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::Ident(_) => true,
        ExprKind::Unary(_, a) => expr_is_compile_const(a),
        ExprKind::Binary(_, a, b) => expr_is_compile_const(a) && expr_is_compile_const(b),
        _ => false,
    }
}
