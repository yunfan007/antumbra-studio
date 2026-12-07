//! BCL 的网络部分里不依赖运行时的那些：URL 解析与最简 HTTP/1.1 客户端。
//!
//! 只支持 `http://`（明文）；`https://` 要 TLS，规范把 TLS 放在单独的 `Tls` 模块，
//! 这里遇到 https 直接报错，不做静默降级。

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: String,
}

impl Url {
    pub fn full_path(&self) -> String {
        if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        }
    }

}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let q = if self.query.is_empty() {
            String::new()
        } else {
            format!("?{}", self.query)
        };
        write!(f, "{}://{}:{}{}{}", self.scheme, self.host, self.port, self.path, q)
    }
}

pub fn parse_url(s: &str) -> Result<Url, String> {
    let (scheme, rest) = match s.find("://") {
        Some(i) => (&s[..i], &s[i + 3..]),
        None => return Err(format!("URL 缺协议头: {s}")),
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" && scheme != "tcp" {
        return Err(format!("不支持的协议: {scheme}"));
    }
    let (authority, pathq) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port_s) = match authority.rfind(':') {
        Some(i) => (&authority[..i], Some(&authority[i + 1..])),
        None => (authority, None),
    };
    if host.is_empty() {
        return Err("URL 缺主机名".into());
    }
    let port = match port_s {
        Some(p) => p.parse::<u16>().map_err(|_| format!("端口不是数字: {p}"))?,
        None => {
            if scheme == "https" {
                443
            } else {
                80
            }
        }
    };
    let (path, query) = match pathq.find('?') {
        Some(i) => (&pathq[..i], &pathq[i + 1..]),
        None => (pathq, ""),
    };
    Ok(Url {
        scheme,
        host: host.to_string(),
        port,
        path: if path.is_empty() { "/".to_string() } else { path.to_string() },
        query: query.to_string(),
    })
}

pub struct Response {
    pub status: i64,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// 发一个 HTTP/1.1 请求。`body` 为 None 时是 GET 语义（Content-Length: 0 不发）。
pub fn http_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    extra: &[(String, String)],
) -> Result<Response, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let u = parse_url(url)?;
    if u.scheme != "http" {
        return Err(format!(
            "{} 需要 TLS，`Http` 只做明文 http；请用 Tls 模块或换 http://",
            u.scheme
        ));
    }
    let addr = format!("{}:{}", u.host, u.port);
    let mut s = TcpStream::connect(&addr).map_err(|e| format!("连不上 {addr}: {e}"))?;
    let body_len = body.map(|b| b.len()).unwrap_or(0);
    let mut req = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: krait/0.1\r\nAccept: */*\r\nConnection: close\r\n",
        u.full_path(),
        u.host
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!("Content-Length: {body_len}\r\n"));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    s.write_all(req.as_bytes()).map_err(|e| format!("写请求失败: {e}"))?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| format!("读响应失败: {e}"))?;

    // 分离头与体
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "响应里没有空行，不是合法 HTTP".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut body_bytes = raw[split + 4..].to_vec();
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|x| x.parse::<i64>().ok())
        .ok_or_else(|| format!("状态行不合法: {status_line}"))?;
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    // 分块传输：按 chunk 拼起来；有 Content-Length 就按长度截
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < body_bytes.len() {
            let Some(nl) = body_bytes[i..].windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let size_txt = String::from_utf8_lossy(&body_bytes[i..i + nl]).to_string();
            let size = usize::from_str_radix(size_txt.trim().split(';').next().unwrap_or("0"), 16)
                .unwrap_or(0);
            i += nl + 2;
            if size == 0 {
                break;
            }
            let end = (i + size).min(body_bytes.len());
            out.extend_from_slice(&body_bytes[i..end]);
            i = end + 2;
        }
        body_bytes = out;
    } else if let Some((_, v)) = headers.iter().find(|(k, _)| k == "content-length") {
        if let Ok(n) = v.parse::<usize>() {
            body_bytes.truncate(n.min(body_bytes.len()));
        }
    }
    Ok(Response {
        status,
        headers,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parts() {
        let u = parse_url("http://example.com:8080/a/b?x=1").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/a/b");
        assert_eq!(u.query, "x=1");
        assert_eq!(u.full_path(), "/a/b?x=1");
        let u = parse_url("https://h").unwrap();
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/");
        assert!(parse_url("ftp://x").is_err());
        assert!(parse_url("http:///x").is_err());
    }
}
