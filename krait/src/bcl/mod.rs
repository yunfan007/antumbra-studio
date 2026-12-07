//! BCL（规范第 12 章）。
//!
//! 子模块是纯函数实现（散列/加密、正则、JSON、时间、网络），
//! 条目清单分三张：`TABLE` 是 12.4 那 40 个"能写程序的下限"，
//! `EXTRA` 是 16 条扩展，`EXTRA2` 是 152 条第二批（Str/Math/List/Map/Set/Fs/Path/
//! Io/Json/Time/Codec/Hash/Crypto/Bytes/Env/Os/Process/Cli/Regex/Num/Assert）。
//! 三张表全部 impl、全部带测试；`bcl.yaml` 由 `kc bcl --yaml` 从它们生成，
//! 避免两处写两份会漂。

pub mod hash;
pub mod json;
pub mod net;
pub mod regex;
pub mod timefmt;

/// 一个 BCL 条目的实现状态（12.3 的三态）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Impl,
    Stub,
    Planned,
}

impl State {
    pub fn text(self) -> &'static str {
        match self {
            State::Impl => "impl",
            State::Stub => "stub",
            State::Planned => "planned",
        }
    }
}

pub struct Entry {
    /// `模块.函数`
    pub name: &'static str,
    pub state: State,
    /// 12.4 要求每一条都有正常/边界/异常三类断言
    pub tests: &'static [&'static str],
}

/// 12.4 首批 40 个。顺序与规范一致，方便逐条对。
pub const TABLE: &[Entry] = &[
    Entry { name: "Io.read_all", state: State::Impl, tests: &["bcl_io_normal", "bcl_io_boundary", "bcl_io_error"] },
    Entry { name: "Io.write_all", state: State::Impl, tests: &["bcl_io_normal", "bcl_io_boundary", "bcl_io_error"] },
    Entry { name: "Io.copy", state: State::Impl, tests: &["bcl_io_normal", "bcl_io_error"] },
    Entry { name: "Fs.list", state: State::Impl, tests: &["bcl_fs_normal", "bcl_fs_boundary"] },
    Entry { name: "Fs.walk", state: State::Impl, tests: &["bcl_fs_normal", "bcl_fs_boundary"] },
    Entry { name: "Path.join", state: State::Impl, tests: &["bcl_path_normal", "bcl_path_boundary"] },
    Entry { name: "Path.normalize", state: State::Impl, tests: &["bcl_path_normal", "bcl_path_boundary"] },
    Entry { name: "Str.split", state: State::Impl, tests: &["bcl_str_normal", "bcl_str_boundary"] },
    Entry { name: "Str.replace", state: State::Impl, tests: &["bcl_str_normal", "bcl_str_boundary"] },
    Entry { name: "Str.find", state: State::Impl, tests: &["bcl_str_normal", "bcl_str_boundary"] },
    Entry { name: "Str.trim", state: State::Impl, tests: &["bcl_str_normal", "bcl_str_boundary"] },
    Entry { name: "Str.format", state: State::Impl, tests: &["bcl_str_normal", "bcl_str_boundary"] },
    Entry { name: "List.sort", state: State::Impl, tests: &["bcl_list_normal", "bcl_list_boundary"] },
    Entry { name: "List.map", state: State::Impl, tests: &["bcl_list_normal", "bcl_list_boundary"] },
    Entry { name: "List.filter", state: State::Impl, tests: &["bcl_list_normal", "bcl_list_boundary"] },
    Entry { name: "List.fold", state: State::Impl, tests: &["bcl_list_normal", "bcl_list_boundary"] },
    Entry { name: "Map.get", state: State::Impl, tests: &["bcl_map_normal", "bcl_map_boundary"] },
    Entry { name: "Map.put", state: State::Impl, tests: &["bcl_map_normal", "bcl_map_boundary"] },
    Entry { name: "Map.remove", state: State::Impl, tests: &["bcl_map_normal", "bcl_map_boundary"] },
    Entry { name: "Map.keys", state: State::Impl, tests: &["bcl_map_normal", "bcl_map_boundary"] },
    Entry { name: "Set.union", state: State::Impl, tests: &["bcl_set_normal", "bcl_set_boundary"] },
    Entry { name: "Json.parse", state: State::Impl, tests: &["bcl_json_normal", "bcl_json_error"] },
    Entry { name: "Json.stringify", state: State::Impl, tests: &["bcl_json_normal", "bcl_json_error"] },
    Entry { name: "Regex.match", state: State::Impl, tests: &["bcl_regex_normal", "bcl_regex_boundary"] },
    Entry { name: "Regex.replace", state: State::Impl, tests: &["bcl_regex_normal", "bcl_regex_boundary"] },
    Entry { name: "Time.now", state: State::Impl, tests: &["bcl_time_normal"] },
    Entry { name: "Time.parse", state: State::Impl, tests: &["bcl_time_normal", "bcl_time_error"] },
    Entry { name: "Time.format", state: State::Impl, tests: &["bcl_time_normal", "bcl_time_error"] },
    Entry { name: "Hash.sha256", state: State::Impl, tests: &["bcl_hash_normal", "bcl_hash_boundary"] },
    Entry { name: "Crypto.aes_cbc", state: State::Impl, tests: &["bcl_crypto_normal", "bcl_crypto_error"] },
    Entry { name: "Http.get", state: State::Impl, tests: &["bcl_http_boundary"] },
    Entry { name: "Http.post", state: State::Impl, tests: &["bcl_http_boundary"] },
    Entry { name: "Url.parse", state: State::Impl, tests: &["bcl_url_normal", "bcl_url_error"] },
    Entry { name: "Tcp.connect", state: State::Impl, tests: &["bcl_tcp_normal"] },
    Entry { name: "Tcp.listen", state: State::Impl, tests: &["bcl_tcp_normal"] },
    Entry { name: "Channel.send", state: State::Impl, tests: &["bcl_channel_normal"] },
    Entry { name: "Channel.recv", state: State::Impl, tests: &["bcl_channel_normal", "bcl_channel_boundary"] },
    Entry { name: "Mutex.lock", state: State::Impl, tests: &["bcl_mutex_normal"] },
    Entry { name: "Atomic.add", state: State::Impl, tests: &["bcl_atomic_normal"] },
    Entry { name: "Task.sleep", state: State::Impl, tests: &["bcl_task_normal"] },
];

/// 按名字查一张总表：三张表拼起来查，顺序是 TABLE → EXTRA → EXTRA2。
pub fn entry(name: &str) -> Option<&'static Entry> {
    TABLE
        .iter()
        .chain(EXTRA.iter())
        .chain(EXTRA2.iter())
        .find(|e| e.name == name)
}

/// 40 条之外、为了"真的能写程序"补进去的条目。
/// 规范 12.4 那张表是契约，不能随便加；但缺了这些就复刻不了任何
/// 带密码/带二进制/带交互的老程序，所以单列一张，同样要求有测试。
pub const EXTRA: &[Entry] = &[
    Entry { name: "Hash.md5", state: State::Impl, tests: &["bcl_crypto_md5"] },
    Entry { name: "Crypto.aes_cbc_b64", state: State::Impl, tests: &["bcl_crypto_aes256", "bcl_crypto_aes128"] },
    Entry { name: "Crypto.aes_cbc_raw", state: State::Impl, tests: &["bcl_crypto_binary_raw"] },
    Entry { name: "Codec.base64_enc", state: State::Impl, tests: &["bcl_crypto_base64"] },
    Entry { name: "Codec.base64_dec", state: State::Impl, tests: &["bcl_crypto_base64"] },
    Entry { name: "Codec.base64_dec_bytes", state: State::Impl, tests: &["bcl_crypto_binary_raw"] },
    Entry { name: "Io.append", state: State::Impl, tests: &["bcl_io_append"] },
    Entry { name: "Io.exists", state: State::Impl, tests: &["bcl_io_append"] },
    Entry { name: "Io.read_bytes", state: State::Impl, tests: &["bcl_crypto_binary_raw"] },
    Entry { name: "Console.read", state: State::Impl, tests: &["bcl_console_basic"] },
    Entry { name: "Console.read_password", state: State::Impl, tests: &["bcl_console_basic"] },
    Entry { name: "Console.println", state: State::Impl, tests: &["bcl_console_basic"] },
    Entry { name: "Console.clear", state: State::Impl, tests: &["bcl_console_basic"] },
    // 时间：规范里的 Time.format 只说了"格式化"，没规定时区。默认按本地时区渲染
    // （记账/单据上的时间戳按 UTC 显示就是错的，差 8 小时），要 UTC 走 *_utc 这组。
    Entry { name: "Time.format_utc", state: State::Impl, tests: &["bcl_time_normal"] },
    Entry { name: "Time.parse_utc", state: State::Impl, tests: &["bcl_time_normal"] },
    Entry { name: "Time.offset", state: State::Impl, tests: &["bcl_time_normal"] },
];

/// 第二批：把 BCL 从"能写程序"补到"和 Penumbra 一个量级"。
/// Krait 只是类 Python、不做 GUI，标准库不该比 Penumbra 薄一层；
/// 这里每一条也都是真实现 + 有测试，没有 stub、没有 planned。
pub const EXTRA2: &[Entry] = &[
    Entry { name: "Assert.equal", state: State::Impl, tests: &["bcl2_assert"] },
    Entry { name: "Bytes.concat", state: State::Impl, tests: &["bcl2_bytes_ops"] },
    Entry { name: "Bytes.from_list", state: State::Impl, tests: &["bcl2_bytes_list"] },
    Entry { name: "Bytes.get", state: State::Impl, tests: &["bcl2_bytes_ops"] },
    Entry { name: "Bytes.hex", state: State::Impl, tests: &["bcl2_bytes_hex"] },
    Entry { name: "Bytes.len", state: State::Impl, tests: &["bcl2_bytes_build"] },
    Entry { name: "Bytes.of", state: State::Impl, tests: &["bcl2_bytes_build"] },
    Entry { name: "Bytes.slice", state: State::Impl, tests: &["bcl2_bytes_ops"] },
    Entry { name: "Bytes.to_list", state: State::Impl, tests: &["bcl2_bytes_list"] },
    Entry { name: "Bytes.to_str", state: State::Impl, tests: &["bcl2_bytes_build"] },
    Entry { name: "Cli.args", state: State::Impl, tests: &["bcl2_cli_flags"] },
    Entry { name: "Cli.has_flag", state: State::Impl, tests: &["bcl2_cli_flags"] },
    Entry { name: "Cli.option", state: State::Impl, tests: &["bcl2_cli_flags"] },
    Entry { name: "Codec.hex_dec", state: State::Impl, tests: &["bcl2_codec_hex"] },
    Entry { name: "Codec.hex_enc", state: State::Impl, tests: &["bcl2_codec_hex"] },
    Entry { name: "Codec.url_dec", state: State::Impl, tests: &["bcl2_codec_url"] },
    Entry { name: "Codec.url_enc", state: State::Impl, tests: &["bcl2_codec_url"] },
    Entry { name: "Crypto.random_bytes", state: State::Impl, tests: &["bcl2_crypto_rand"] },
    Entry { name: "Env.args", state: State::Impl, tests: &["bcl2_cli_flags"] },
    Entry { name: "Env.cwd", state: State::Impl, tests: &["bcl2_env_set"] },
    Entry { name: "Env.home", state: State::Impl, tests: &["bcl2_env_set"] },
    Entry { name: "Env.set", state: State::Impl, tests: &["bcl2_env_set"] },
    Entry { name: "Fs.copy", state: State::Impl, tests: &["bcl2_fs_copy_rename"] },
    Entry { name: "Fs.cwd", state: State::Impl, tests: &["bcl2_fs_meta"] },
    Entry { name: "Fs.exists", state: State::Impl, tests: &["bcl2_fs_query"] },
    Entry { name: "Fs.is_dir", state: State::Impl, tests: &["bcl2_fs_query"] },
    Entry { name: "Fs.is_file", state: State::Impl, tests: &["bcl2_fs_query"] },
    Entry { name: "Fs.mkdir", state: State::Impl, tests: &["bcl2_fs_mkdir_remove"] },
    Entry { name: "Fs.mkdir_all", state: State::Impl, tests: &["bcl2_fs_mkdir_remove"] },
    Entry { name: "Fs.modified", state: State::Impl, tests: &["bcl2_fs_meta"] },
    Entry { name: "Fs.remove", state: State::Impl, tests: &["bcl2_fs_mkdir_remove"] },
    Entry { name: "Fs.remove_dir_all", state: State::Impl, tests: &["bcl2_fs_mkdir_remove"] },
    Entry { name: "Fs.rename", state: State::Impl, tests: &["bcl2_fs_copy_rename"] },
    Entry { name: "Fs.size", state: State::Impl, tests: &["bcl2_fs_meta"] },
    Entry { name: "Fs.temp_dir", state: State::Impl, tests: &["bcl2_fs_meta"] },
    Entry { name: "Hash.crc32", state: State::Impl, tests: &["bcl2_hash_new"] },
    Entry { name: "Hash.sha1", state: State::Impl, tests: &["bcl2_hash_new"] },
    Entry { name: "Io.delete", state: State::Impl, tests: &["bcl2_io_lines"] },
    Entry { name: "Io.read_lines", state: State::Impl, tests: &["bcl2_io_lines"] },
    Entry { name: "Io.size", state: State::Impl, tests: &["bcl2_io_empty"] },
    Entry { name: "Io.write_lines", state: State::Impl, tests: &["bcl2_io_lines"] },
    Entry { name: "Json.get", state: State::Impl, tests: &["bcl2_json_get"] },
    Entry { name: "Json.is_valid", state: State::Impl, tests: &["bcl2_json_valid"] },
    Entry { name: "Json.pretty", state: State::Impl, tests: &["bcl2_json_pretty"] },
    Entry { name: "List.append", state: State::Impl, tests: &["bcl2_list_grow"] },
    Entry { name: "List.concat", state: State::Impl, tests: &["bcl2_list_join"] },
    Entry { name: "List.contains", state: State::Impl, tests: &["bcl2_list_query"] },
    Entry { name: "List.index_of", state: State::Impl, tests: &["bcl2_list_query"] },
    Entry { name: "List.insert", state: State::Impl, tests: &["bcl2_list_grow"] },
    Entry { name: "List.join", state: State::Impl, tests: &["bcl2_list_join"] },
    Entry { name: "List.len", state: State::Impl, tests: &["bcl2_list_query"] },
    Entry { name: "List.max", state: State::Impl, tests: &["bcl2_list_agg"] },
    Entry { name: "List.min", state: State::Impl, tests: &["bcl2_list_agg"] },
    Entry { name: "List.push", state: State::Impl, tests: &["bcl2_list_grow"] },
    Entry { name: "List.range", state: State::Impl, tests: &["bcl2_list_range"] },
    Entry { name: "List.remove_at", state: State::Impl, tests: &["bcl2_list_edit"] },
    Entry { name: "List.reverse", state: State::Impl, tests: &["bcl2_list_slice"] },
    Entry { name: "List.slice", state: State::Impl, tests: &["bcl2_list_slice"] },
    Entry { name: "List.sum", state: State::Impl, tests: &["bcl2_list_agg"] },
    Entry { name: "List.unique", state: State::Impl, tests: &["bcl2_list_agg"] },
    Entry { name: "Map.clear", state: State::Impl, tests: &["bcl2_map_clear"] },
    Entry { name: "Map.contains", state: State::Impl, tests: &["bcl2_map_query"] },
    Entry { name: "Map.entries", state: State::Impl, tests: &["bcl2_map_views"] },
    Entry { name: "Map.get_or", state: State::Impl, tests: &["bcl2_map_query"] },
    Entry { name: "Map.len", state: State::Impl, tests: &["bcl2_map_query"] },
    Entry { name: "Map.new", state: State::Impl, tests: &["bcl2_map_new"] },
    Entry { name: "Map.values", state: State::Impl, tests: &["bcl2_map_views"] },
    Entry { name: "Math.abs", state: State::Impl, tests: &["bcl2_math_abs"] },
    Entry { name: "Math.ceil", state: State::Impl, tests: &["bcl2_math_round"] },
    Entry { name: "Math.clamp", state: State::Impl, tests: &["bcl2_math_clamp"] },
    Entry { name: "Math.cos", state: State::Impl, tests: &["bcl2_math_trig"] },
    Entry { name: "Math.e", state: State::Impl, tests: &["bcl2_math_const"] },
    Entry { name: "Math.exp", state: State::Impl, tests: &["bcl2_math_pow"] },
    Entry { name: "Math.floor", state: State::Impl, tests: &["bcl2_math_round"] },
    Entry { name: "Math.gcd", state: State::Impl, tests: &["bcl2_math_gcd"] },
    Entry { name: "Math.log", state: State::Impl, tests: &["bcl2_math_log"] },
    Entry { name: "Math.log10", state: State::Impl, tests: &["bcl2_math_log"] },
    Entry { name: "Math.max", state: State::Impl, tests: &["bcl2_math_minmax"] },
    Entry { name: "Math.min", state: State::Impl, tests: &["bcl2_math_minmax"] },
    Entry { name: "Math.pi", state: State::Impl, tests: &["bcl2_math_const"] },
    Entry { name: "Math.pow", state: State::Impl, tests: &["bcl2_math_pow"] },
    Entry { name: "Math.round", state: State::Impl, tests: &["bcl2_math_round"] },
    Entry { name: "Math.sign", state: State::Impl, tests: &["bcl2_math_abs"] },
    Entry { name: "Math.sin", state: State::Impl, tests: &["bcl2_math_trig"] },
    Entry { name: "Math.sqrt", state: State::Impl, tests: &["bcl2_math_pow"] },
    Entry { name: "Math.tan", state: State::Impl, tests: &["bcl2_math_trig"] },
    Entry { name: "Math.trunc", state: State::Impl, tests: &["bcl2_math_round"] },
    Entry { name: "Num.parse", state: State::Impl, tests: &["bcl2_num"] },
    Entry { name: "Num.parse_float", state: State::Impl, tests: &["bcl2_num"] },
    Entry { name: "Os.arch", state: State::Impl, tests: &["bcl2_os_info"] },
    Entry { name: "Os.exit", state: State::Impl, tests: &["bcl2_os_exit"] },
    Entry { name: "Os.pid", state: State::Impl, tests: &["bcl2_os_info"] },
    Entry { name: "Os.platform", state: State::Impl, tests: &["bcl2_os_info"] },
    Entry { name: "Path.absolute", state: State::Impl, tests: &["bcl2_path_abs"] },
    Entry { name: "Path.basename", state: State::Impl, tests: &["bcl2_path_parts"] },
    Entry { name: "Path.dirname", state: State::Impl, tests: &["bcl2_path_parts"] },
    Entry { name: "Path.ext", state: State::Impl, tests: &["bcl2_path_parts"] },
    Entry { name: "Path.is_abs", state: State::Impl, tests: &["bcl2_path_abs"] },
    Entry { name: "Path.sep", state: State::Impl, tests: &["bcl2_path_parts"] },
    Entry { name: "Path.stem", state: State::Impl, tests: &["bcl2_path_parts"] },
    Entry { name: "Path.with_ext", state: State::Impl, tests: &["bcl2_path_with_ext"] },
    Entry { name: "Process.args", state: State::Impl, tests: &["bcl2_process"] },
    Entry { name: "Process.output", state: State::Impl, tests: &["bcl2_process"] },
    Entry { name: "Process.run", state: State::Impl, tests: &["bcl2_process"] },
    Entry { name: "Regex.find_all", state: State::Impl, tests: &["bcl2_regex_new"] },
    Entry { name: "Regex.is_match", state: State::Impl, tests: &["bcl2_regex_new"] },
    Entry { name: "Regex.is_valid", state: State::Impl, tests: &["bcl2_regex_new"] },
    Entry { name: "Set.add", state: State::Impl, tests: &["bcl2_set_build"] },
    Entry { name: "Set.contains", state: State::Impl, tests: &["bcl2_set_query"] },
    Entry { name: "Set.difference", state: State::Impl, tests: &["bcl2_set_ops"] },
    Entry { name: "Set.intersect", state: State::Impl, tests: &["bcl2_set_ops"] },
    Entry { name: "Set.is_subset", state: State::Impl, tests: &["bcl2_set_query"] },
    Entry { name: "Set.len", state: State::Impl, tests: &["bcl2_set_query"] },
    Entry { name: "Set.of", state: State::Impl, tests: &["bcl2_set_build"] },
    Entry { name: "Set.remove", state: State::Impl, tests: &["bcl2_set_build"] },
    Entry { name: "Set.to_list", state: State::Impl, tests: &["bcl2_set_ops"] },
    Entry { name: "Str.byte_len", state: State::Impl, tests: &["bcl2_str_len"] },
    Entry { name: "Str.char_at", state: State::Impl, tests: &["bcl2_str_sub"] },
    Entry { name: "Str.char_code", state: State::Impl, tests: &["bcl2_str_convert"] },
    Entry { name: "Str.contains", state: State::Impl, tests: &["bcl2_str_search"] },
    Entry { name: "Str.count", state: State::Impl, tests: &["bcl2_str_len"] },
    Entry { name: "Str.ends_with", state: State::Impl, tests: &["bcl2_str_search"] },
    Entry { name: "Str.from_bool", state: State::Impl, tests: &["bcl2_str_convert"] },
    Entry { name: "Str.from_char_code", state: State::Impl, tests: &["bcl2_str_build"] },
    Entry { name: "Str.from_float", state: State::Impl, tests: &["bcl2_str_convert"] },
    Entry { name: "Str.from_int", state: State::Impl, tests: &["bcl2_str_convert"] },
    Entry { name: "Str.index_of", state: State::Impl, tests: &["bcl2_str_search"] },
    Entry { name: "Str.is_alpha", state: State::Impl, tests: &["bcl2_str_class"] },
    Entry { name: "Str.is_digit", state: State::Impl, tests: &["bcl2_str_class"] },
    Entry { name: "Str.join", state: State::Impl, tests: &["bcl2_str_build"] },
    Entry { name: "Str.last_index_of", state: State::Impl, tests: &["bcl2_str_search"] },
    Entry { name: "Str.len", state: State::Impl, tests: &["bcl2_str_len"] },
    Entry { name: "Str.lower", state: State::Impl, tests: &["bcl2_str_case"] },
    Entry { name: "Str.pad_end", state: State::Impl, tests: &["bcl2_str_pad"] },
    Entry { name: "Str.pad_start", state: State::Impl, tests: &["bcl2_str_pad"] },
    Entry { name: "Str.parse_float", state: State::Impl, tests: &["bcl2_str_parse"] },
    Entry { name: "Str.parse_int", state: State::Impl, tests: &["bcl2_str_parse"] },
    Entry { name: "Str.repeat", state: State::Impl, tests: &["bcl2_str_build"] },
    Entry { name: "Str.replace_first", state: State::Impl, tests: &["bcl2_str_build"] },
    Entry { name: "Str.reverse", state: State::Impl, tests: &["bcl2_str_build"] },
    Entry { name: "Str.split_lines", state: State::Impl, tests: &["bcl2_str_lines"] },
    Entry { name: "Str.starts_with", state: State::Impl, tests: &["bcl2_str_search"] },
    Entry { name: "Str.substring", state: State::Impl, tests: &["bcl2_str_sub"] },
    Entry { name: "Str.to_int", state: State::Impl, tests: &["bcl2_str_parse"] },
    Entry { name: "Str.trim_end", state: State::Impl, tests: &["bcl2_str_trim"] },
    Entry { name: "Str.trim_start", state: State::Impl, tests: &["bcl2_str_trim"] },
    Entry { name: "Str.upper", state: State::Impl, tests: &["bcl2_str_case"] },
    Entry { name: "Time.add_seconds", state: State::Impl, tests: &["bcl2_time_math"] },
    Entry { name: "Time.diff_seconds", state: State::Impl, tests: &["bcl2_time_math"] },
    Entry { name: "Time.epoch", state: State::Impl, tests: &["bcl2_time_epoch"] },
    Entry { name: "Time.from_epoch", state: State::Impl, tests: &["bcl2_time_epoch"] },
    Entry { name: "Time.parts", state: State::Impl, tests: &["bcl2_time_parts"] },
];

/// 生成 `bcl.yaml`（12.3 的条目格式：`模块.函数: 状态 @测试名`）。
pub fn to_yaml() -> String {
    let mut s = String::new();
    s.push_str("# Krait BCL 清单（由 `kc bcl --yaml` 从 src/bcl/mod.rs 生成，改表别改这份）\n");
    s.push_str("# 三态：impl 有实现有测试 / stub 有签名调用打警告 / planned 只在清单里\n");
    for e in TABLE.iter().chain(EXTRA.iter()).chain(EXTRA2.iter()) {
        s.push_str(&format!("{}: {}", e.name, e.state.text()));
        for t in e.tests {
            s.push_str(&format!(" @{t}"));
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forty_entries_all_impl_with_tests() {
        assert_eq!(TABLE.len(), 40, "12.4 要正好 40 条");
        for e in TABLE {
            assert_eq!(e.state, State::Impl, "{} 还不是 impl", e.name);
            assert!(!e.tests.is_empty(), "{} 没有测试", e.name);
        }
    }

    #[test]
    fn yaml_has_all_entries() {
        let y = to_yaml();
        for e in TABLE.iter().chain(EXTRA.iter()).chain(EXTRA2.iter()) {
            assert!(y.contains(&format!("{}: impl @", e.name)), "{} 没进 yaml", e.name);
        }
        assert!(!EXTRA.is_empty());
        for e in EXTRA.iter().chain(EXTRA2.iter()) {
            assert_eq!(e.state, State::Impl, "{} 还不是 impl", e.name);
            assert!(!e.tests.is_empty(), "{} 没有测试", e.name);
        }
    }

    /// 第二批的规模与去重：别让同一条在两个表里各写一份（yaml 会重复、门禁会看花眼）。
    #[test]
    fn extra2_covers_second_batch_without_dupes() {
        assert_eq!(EXTRA2.len(), 152, "第二批是 152 条，改表时同步这条断言");
        let mut seen = std::collections::HashSet::new();
        for e in TABLE.iter().chain(EXTRA.iter()).chain(EXTRA2.iter()) {
            assert!(seen.insert(e.name), "{} 在表里出现了两次", e.name);
        }
        // 第二批必须真的补上 Penumbra 有、Krait 之前没有的几块
        for need in ["Math.abs", "List.range", "Path.ext", "Fs.mkdir", "Json.pretty", "Bytes.of", "Cli.args"] {
            assert!(EXTRA2.iter().any(|e| e.name == need), "第二批缺 {need}");
        }
    }
}
