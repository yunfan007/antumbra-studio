# Krait 编译器

Krait 是一门编译到 Umbra 运行时的静态类型语言。编译入口是 `kc`，产物是 UMBX 字节码。

## 能力

```text
kc check   <文件|目录|.kproj>    只做词法、语法与语义检查
kc tokens  <文件>                打印 token 流
kc build   <文件|.kproj> -o out.umbx
kc run     <文件|.kproj> [-- 参数…]
kc disasm  <文件.umbx>           反汇编
kc fmt     <文件|目录> [--check]  按规范排版
kc doc     <文件|目录> -o out.md  导出文档注释与签名
kc index   <目录> [--check]      建 / 校验工程索引
kc test    [目标…] [--filter 名] 跑 @test
kc pkg     lock|verify [目录]    工程清单与锁定
kc cabi    <文件|.kproj> -o 目录  包成 C ABI 的 DLL
kc bcl                            列出内置函数
```

调试：

```text
kc run x.krt --break N          第 N 行停下，打印函数、局部、external_in、对象 id
kc run x.krt --step N           单步 N 条指令
kc run x.krt --debug            交互式（c/n/s/f/b/d/p/watch/q）
kc run x.krt --async-threads N  spawn 的任务交给 N 个 worker 真并发
```

## 内存与并发

- 对象默认走 `VERDICT`（编译期判定独占/借用），需要共享时用 `ARC-GC`（引用计数 + 环检测）。
- 跨线程只允许搬可复制的值；对象、闭包、任务、句柄跨线程报 `K-A010`。
- 有 `Var` 全局时开线程池直接拒绝（`K-A010`），避免隐式共享。
- 用户泛型 `kind` 已落地（`kind Box<T> { T item; }`），运行期擦除；泛型函数仍不开放（`K-S101`）。

## 构建

```powershell
cargo build --release      # kc.exe 与 krait 库
```

CPython 桥是可选的：没有 Python 环境时相关用例跳过，其余功能不受影响。

## 示例

```krait
module demo.hello;

space Demo {
    static def main() returns int {
        Print("Hello from Krait");
        return 0;
    }
}
```

```powershell
kc run hello.krt
```
