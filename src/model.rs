//! HTTP リクエスト / レスポンスのデータモデル。

use serde::{Deserialize, Serialize};

/// サポートする HTTP メソッド。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
}

impl HttpMethod {
    pub const ALL: [HttpMethod; 7] = [
        HttpMethod::Get,
        HttpMethod::Post,
        HttpMethod::Put,
        HttpMethod::Patch,
        HttpMethod::Delete,
        HttpMethod::Head,
        HttpMethod::Options,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Patch => "PATCH",
            HttpMethod::Delete => "DELETE",
            HttpMethod::Head => "HEAD",
            HttpMethod::Options => "OPTIONS",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    /// 次のメソッド (末尾の次は先頭)。
    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// 前のメソッド (先頭の前は末尾)。
    pub fn prev(self) -> Self {
        let len = Self::ALL.len();
        Self::ALL[(self.index() + len - 1) % len]
    }
}

impl std::fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// ヘッダやクエリパラメータの 1 行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            enabled: true,
        }
    }

    pub fn disabled(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            enabled: false,
            ..Self::new(key, value)
        }
    }
}

/// 保存・送信の単位となるリクエスト。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub name: String,
    #[serde(default)]
    pub method: HttpMethod,
    pub url: String,
    #[serde(default)]
    pub params: Vec<KeyValue>,
    #[serde(default)]
    pub headers: Vec<KeyValue>,
    #[serde(default)]
    pub body: String,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            name: "New Request".to_string(),
            method: HttpMethod::Get,
            url: "https://httpbin.org/get".to_string(),
            params: Vec::new(),
            headers: Vec::new(),
            body: String::new(),
        }
    }
}

impl Request {
    /// スキームを補完し、有効なクエリパラメータを付与した URL を返す。
    pub fn full_url(&self) -> anyhow::Result<reqwest::Url> {
        let raw = self.url.trim();
        if raw.is_empty() {
            anyhow::bail!(crate::t!("The URL is empty", "URL が空です"));
        }
        let with_scheme = if raw.contains("://") {
            raw.to_string()
        } else {
            format!("http://{raw}")
        };
        let mut url = reqwest::Url::parse(&with_scheme).map_err(|e| {
            anyhow::anyhow!(crate::tf!(
                "Invalid URL ({e}): {raw}",
                "URL が不正です ({e}): {raw}"
            ))
        })?;
        let enabled: Vec<_> = self
            .params
            .iter()
            .filter(|p| p.enabled && !p.key.is_empty())
            .collect();
        if !enabled.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for p in enabled {
                pairs.append_pair(&p.key, &p.value);
            }
        }
        Ok(url)
    }
}

/// URL 文字列を `(クエリより前, クエリ文字列, フラグメント)` に分ける。
/// `?` が無ければクエリは `None`、`#` が無ければフラグメントは `""`。
pub fn split_url_query(url: &str) -> (&str, Option<&str>, &str) {
    let (before_frag, fragment) = match url.find('#') {
        Some(i) => (&url[..i], &url[i..]),
        None => (url, ""),
    };
    match before_frag.find('?') {
        Some(q) => (&before_frag[..q], Some(&before_frag[q + 1..]), fragment),
        None => (before_frag, None, fragment),
    }
}

/// URL 文字列からクエリ部分 (`?...`) だけを取り除く (フラグメント `#...` は残す)。
pub fn strip_url_query(url: &str) -> String {
    let (base, _, fragment) = split_url_query(url);
    format!("{base}{fragment}")
}

/// 有効なパラメータを `application/x-www-form-urlencoded` 形式のクエリ文字列にする。
pub fn encode_query(params: &[KeyValue]) -> String {
    let enabled: Vec<_> = params
        .iter()
        .filter(|p| p.enabled && !p.key.is_empty())
        .collect();
    if enabled.is_empty() {
        return String::new();
    }
    let mut dummy = reqwest::Url::parse("http://x/").expect("valid dummy url");
    {
        let mut pairs = dummy.query_pairs_mut();
        for p in enabled {
            pairs.append_pair(&p.key, &p.value);
        }
    }
    dummy.query().unwrap_or("").to_string()
}

/// クエリ文字列 (`?` は含めない) をデコードしてパラメータ一覧にする。空キーは無視する。
pub fn parse_query(query: &str) -> Vec<KeyValue> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut dummy = reqwest::Url::parse("http://x/").expect("valid dummy url");
    dummy.set_query(Some(query));
    dummy
        .query_pairs()
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| KeyValue::new(k.into_owned(), v.into_owned()))
        .collect()
}

/// URL のベースとフラグメントを保ったまま、クエリ部分を `params` の有効行で置き換える。
pub fn compose_url(current_url: &str, params: &[KeyValue]) -> String {
    let (base, _, fragment) = split_url_query(current_url);
    let query = encode_query(params);
    if query.is_empty() {
        format!("{base}{fragment}")
    } else {
        format!("{base}?{query}{fragment}")
    }
}

/// URL 側のクエリ変更を既存の Params テキストに反映する。
/// `#` で始まる無効行は元の位置と文面を保ち、有効パラメータに変化が無ければ `None` を返す。
pub fn merge_query_into_params_text(existing_text: &str, query: Option<&str>) -> Option<String> {
    let incoming = query.map(parse_query).unwrap_or_default();
    let current_enabled: Vec<KeyValue> = parse_params(existing_text)
        .into_iter()
        .filter(|p| p.enabled)
        .collect();
    if incoming == current_enabled {
        return None;
    }
    let mut incoming_iter = incoming.into_iter();
    let mut out: Vec<String> = Vec::new();
    for raw in existing_text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            out.push(raw.to_string());
            continue;
        }
        let has_key = match trimmed.split_once('=') {
            Some((k, _)) => !k.trim().is_empty(),
            None => true,
        };
        if has_key && let Some(kv) = incoming_iter.next() {
            out.push(format!("{}={}", kv.key, kv.value));
        }
    }
    for kv in incoming_iter {
        out.push(format!("{}={}", kv.key, kv.value));
    }
    Some(out.join("\n"))
}

/// `Key: Value` 形式のテキストをヘッダ一覧に変換する。`#` 始まりの行は無効扱い。
pub fn parse_headers(text: &str) -> Vec<KeyValue> {
    parse_lines(text, ':')
}

/// `key=value` 形式のテキストをパラメータ一覧に変換する。`#` 始まりの行は無効扱い。
pub fn parse_params(text: &str) -> Vec<KeyValue> {
    parse_lines(text, '=')
}

fn parse_lines(text: &str, sep: char) -> Vec<KeyValue> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (enabled, line) = match line.strip_prefix('#') {
                Some(rest) => (false, rest.trim_start()),
                None => (true, line),
            };
            let (key, value) = match line.split_once(sep) {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (line, ""),
            };
            if key.is_empty() {
                return None;
            }
            Some(KeyValue {
                key: key.to_string(),
                value: value.to_string(),
                enabled,
            })
        })
        .collect()
}

pub fn headers_to_text(headers: &[KeyValue]) -> String {
    to_lines(headers, ": ")
}

pub fn params_to_text(params: &[KeyValue]) -> String {
    to_lines(params, "=")
}

fn to_lines(items: &[KeyValue], sep: &str) -> String {
    items
        .iter()
        .map(|kv| {
            let prefix = if kv.enabled { "" } else { "# " };
            format!("{prefix}{}{sep}{}", kv.key, kv.value)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 受信したレスポンス。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    /// リダイレクト後の最終的な URL
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub elapsed_ms: u128,
    pub headers: Vec<(String, String)>,
    /// 表示用に整形済みのボディ (JSON なら pretty print 済み)。
    pub body: String,
    /// 受信したボディのバイト数。
    pub size: usize,
}

impl Response {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
    }

    /// HTML のレスポンスか (Preview タブを出すかの判定)。
    ///
    /// Content-Type が text/html または application/xhtml+xml のときだけ真。
    /// Content-Type が無い場合に限り、本文が `<!doctype html` / `<html` で始まるかで判定する。
    pub fn is_html(&self) -> bool {
        match self.content_type() {
            Some(ct) => {
                let mime = ct
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                mime == "text/html" || mime == "application/xhtml+xml"
            }
            None => {
                let head: String = self.body.trim_start().chars().take(15).collect();
                let head = head.to_ascii_lowercase();
                head.starts_with("<!doctype html") || head.starts_with("<html")
            }
        }
    }
}

/// バイト数を人間に読みやすい表記にする。
pub fn format_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{:.1} MB", b / KB / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_cycles_forward_and_backward() {
        assert_eq!(HttpMethod::Get.next(), HttpMethod::Post);
        assert_eq!(HttpMethod::Options.next(), HttpMethod::Get);
        assert_eq!(HttpMethod::Get.prev(), HttpMethod::Options);
        let mut m = HttpMethod::Get;
        for _ in 0..HttpMethod::ALL.len() {
            m = m.next();
        }
        assert_eq!(m, HttpMethod::Get);
    }

    #[test]
    fn method_serializes_uppercase() {
        assert_eq!(
            serde_json::to_string(&HttpMethod::Patch).unwrap(),
            "\"PATCH\""
        );
        let m: HttpMethod = serde_json::from_str("\"DELETE\"").unwrap();
        assert_eq!(m, HttpMethod::Delete);
    }

    #[test]
    fn parse_headers_handles_disabled_blank_and_colons() {
        let text = "Content-Type: application/json\n\n# X-Debug: 1\nX-Time: 12:30:00\nNoValue";
        let h = parse_headers(text);
        assert_eq!(
            h,
            vec![
                KeyValue::new("Content-Type", "application/json"),
                KeyValue::disabled("X-Debug", "1"),
                KeyValue::new("X-Time", "12:30:00"),
                KeyValue::new("NoValue", ""),
            ]
        );
    }

    #[test]
    fn parse_params_ignores_empty_keys() {
        let p = parse_params("a=1\n=oops\n  b = two words \n#c=3");
        assert_eq!(
            p,
            vec![
                KeyValue::new("a", "1"),
                KeyValue::new("b", "two words"),
                KeyValue::disabled("c", "3"),
            ]
        );
    }

    #[test]
    fn headers_text_round_trip() {
        let h = vec![KeyValue::new("A", "1"), KeyValue::disabled("B", "2")];
        let text = headers_to_text(&h);
        assert_eq!(text, "A: 1\n# B: 2");
        assert_eq!(parse_headers(&text), h);
    }

    #[test]
    fn params_text_round_trip() {
        let p = vec![KeyValue::new("q", "rust"), KeyValue::disabled("page", "2")];
        let text = params_to_text(&p);
        assert_eq!(text, "q=rust\n# page=2");
        assert_eq!(parse_params(&text), p);
    }

    #[test]
    fn full_url_adds_scheme_and_encoded_params() {
        let req = Request {
            url: "example.com/search?x=1".into(),
            params: vec![
                KeyValue::new("q", "hello world"),
                KeyValue::new("lang", "日本"),
                KeyValue::disabled("skip", "me"),
            ],
            ..Default::default()
        };
        let url = req.full_url().unwrap();
        assert_eq!(
            url.as_str(),
            "http://example.com/search?x=1&q=hello+world&lang=%E6%97%A5%E6%9C%AC"
        );
    }

    #[test]
    fn full_url_rejects_empty_and_invalid() {
        let empty = Request {
            url: "   ".into(),
            ..Default::default()
        };
        assert!(empty.full_url().is_err());
        let bad = Request {
            url: "http://exa mple.com".into(),
            ..Default::default()
        };
        assert!(bad.full_url().is_err());
    }

    #[test]
    fn request_deserializes_with_defaults() {
        let req: Request = serde_json::from_str(r#"{"name":"n","url":"http://a"}"#).unwrap();
        assert_eq!(req.method, HttpMethod::Get);
        assert!(req.headers.is_empty());
        assert!(req.body.is_empty());
    }

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn response_success_range() {
        let mut r = Response {
            status: 204,
            ..Default::default()
        };
        assert!(r.is_success());
        r.status = 404;
        assert!(!r.is_success());
    }

    #[test]
    fn html_detection_uses_content_type() {
        let with = |ct: Option<&str>, body: &str| Response {
            headers: ct
                .map(|c| vec![("Content-Type".to_string(), c.to_string())])
                .unwrap_or_default(),
            body: body.into(),
            ..Default::default()
        };
        assert!(with(Some("text/html; charset=utf-8"), "").is_html());
        assert!(with(Some("application/xhtml+xml"), "").is_html());
        assert!(!with(Some("application/json"), "<html></html>").is_html());
        assert!(!with(Some("text/plain"), "<!DOCTYPE html>").is_html());
        assert!(with(None, "  <!DOCTYPE html><html>").is_html());
        assert!(!with(None, "{\"a\":1}").is_html());
    }

    #[test]
    fn split_and_strip_url_query_preserve_fragment() {
        assert_eq!(
            split_url_query("https://example.com/s?a=1&b=2#top"),
            ("https://example.com/s", Some("a=1&b=2"), "#top")
        );
        assert_eq!(
            split_url_query("https://example.com/s#frag?not_query"),
            ("https://example.com/s", None, "#frag?not_query")
        );
        assert_eq!(
            split_url_query("localhost:8080/items?"),
            ("localhost:8080/items", Some(""), "")
        );
        assert_eq!(
            strip_url_query("https://example.com/s?a=1#top"),
            "https://example.com/s#top"
        );
        assert_eq!(
            strip_url_query("localhost:8080/items"),
            "localhost:8080/items"
        );
    }

    #[test]
    fn query_encode_parse_and_compose_round_trip() {
        let params = vec![
            KeyValue::new("q", "hello world"),
            KeyValue::new("lang", "日本"),
            KeyValue::new("sym", "a&b=c#d"),
            KeyValue::disabled("skip", "me"),
            KeyValue::new("tag", "1"),
            KeyValue::new("tag", "2"),
        ];
        let url = compose_url("https://example.com/search?old=0#sec", &params);
        assert_eq!(
            url,
            "https://example.com/search?q=hello+world&lang=%E6%97%A5%E6%9C%AC&sym=a%26b%3Dc%23d&tag=1&tag=2#sec"
        );
        let (_, query, fragment) = split_url_query(&url);
        assert_eq!(fragment, "#sec");
        assert_eq!(
            parse_query(query.unwrap()),
            vec![
                KeyValue::new("q", "hello world"),
                KeyValue::new("lang", "日本"),
                KeyValue::new("sym", "a&b=c#d"),
                KeyValue::new("tag", "1"),
                KeyValue::new("tag", "2"),
            ]
        );
        // 有効行が空なら `?` ごと取り除く
        assert_eq!(
            compose_url(&url, &[KeyValue::disabled("skip", "me")]),
            "https://example.com/search#sec"
        );
    }

    #[test]
    fn merge_query_preserves_disabled_lines_and_skips_noop() {
        let existing = "q=rust\n# page=2\nlimit=10\n# just a comment";
        // 有効パラメータが変わらなければ None
        assert_eq!(
            merge_query_into_params_text(existing, Some("q=rust&limit=10")),
            None
        );
        // 値の変更・追加でもコメント行の位置と文面を保つ
        assert_eq!(
            merge_query_into_params_text(existing, Some("q=rust&limit=20&sort=asc")),
            Some("q=rust\n# page=2\nlimit=20\n# just a comment\nsort=asc".into())
        );
        // 全削除しても無効行だけは残る
        assert_eq!(
            merge_query_into_params_text(existing, None),
            Some("# page=2\n# just a comment".into())
        );
    }
}
