//! `.http` / `.rest` ファイル (VS Code REST Client / JetBrains HTTP Client 形式) の読み込み。
//!
//! 対応している書式:
//!
//! ```text
//! @host = https://example.com      # ファイル変数 ({{host}} で参照)
//!
//! ### ユーザー一覧                   # `###` で区切る (後ろの文字はリクエスト名)
//! # @name listUsers                  # `# @name` / `// @name` でも名前を付けられる
//! GET {{host}}/users?page=1 HTTP/1.1
//!     &limit=10                      # `?` / `&` で始まる行はクエリの続き
//! Accept: application/json
//!
//! ### 作成
//! POST {{host}}/users
//! Content-Type: application/json
//!
//! {"name": "taro"}
//!
//! ### ファイルをボディにする
//! POST {{host}}/upload
//!
//! < ./payload.json                   # `<@ path` なら変数も展開する
//! ```
//!
//! `{{$guid}}` などのシステム変数や未定義の変数はそのまま残す。
//! JetBrains のレスポンスハンドラ (`> {% ... %}`) や出力先指定 (`>> file`) は読み飛ばす。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::model::{HttpMethod, KeyValue, Request};

/// `.http` として取り込むファイルか (拡張子が `.http` / `.rest`)。
pub fn is_http_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("http") || e.eq_ignore_ascii_case("rest"))
}

/// `.http` ファイルを読み込み、含まれるリクエストを返す。
/// ボディのファイル参照 (`< ./file`) はこのファイルのあるディレクトリを基準に解決する。
pub fn load(path: &Path) -> anyhow::Result<Vec<Request>> {
    let text = std::fs::read_to_string(path).with_context(|| {
        crate::tf!(
            "cannot read {p}",
            "{p} を読み込めません",
            p = path.display()
        )
    })?;
    let base_dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let requests = parse(&text, &base_dir).with_context(|| {
        crate::tf!(
            "cannot import {p}",
            "{p} を取り込めません",
            p = path.display()
        )
    })?;
    if requests.is_empty() {
        bail!(crate::tf!(
            "no requests found in {p}",
            "{p} にリクエストがありません",
            p = path.display()
        ));
    }
    Ok(requests)
}

/// 変数を展開する前のリクエスト。
struct RawRequest {
    /// リクエスト行の行番号 (1 始まり、エラー表示用)
    line: usize,
    name: Option<String>,
    method: HttpMethod,
    url: String,
    headers: Vec<KeyValue>,
    body: Body,
}

enum Body {
    Text(String),
    /// `< path` (`expand` が真なら `<@ path`)
    File {
        path: String,
        expand: bool,
    },
}

/// どこまで読んだか。
#[derive(PartialEq)]
enum Phase {
    /// リクエスト行の前 (コメント・変数・名前)
    Preamble,
    /// リクエスト行の直後 (クエリの続き行かヘッダ)
    Headers,
    Body,
}

/// `.http` 形式のテキストをリクエスト一覧にする。`base_dir` はボディのファイル参照の基準。
pub fn parse(text: &str, base_dir: &Path) -> anyhow::Result<Vec<Request>> {
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut raws: Vec<RawRequest> = Vec::new();

    let mut phase = Phase::Preamble;
    let mut name: Option<String> = None;
    let mut current: Option<RawRequest> = None;
    let mut body_lines: Vec<&str> = Vec::new();
    // `{% ... %}` のスクリプトを読み飛ばしている途中か
    let mut in_script = false;

    let lines: Vec<&str> = text.lines().collect();
    for (i, &raw_line) in lines.iter().enumerate() {
        let line_no = i + 1;
        let line = raw_line.trim();

        if in_script {
            if line.contains("%}") {
                in_script = false;
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("###") {
            finish(&mut current, &mut body_lines, &mut raws);
            phase = Phase::Preamble;
            let rest = rest.trim();
            name = (!rest.is_empty()).then(|| rest.to_string());
            continue;
        }

        // JetBrains のスクリプト (`< {% %}` / `> {% %}`) とレスポンスの出力先指定
        if is_script_start(line) {
            in_script = !line.contains("%}");
            continue;
        }
        if phase != Phase::Preamble && is_response_directive(line) {
            continue;
        }

        match phase {
            Phase::Preamble => {
                if line.is_empty() {
                    continue;
                }
                if let Some(comment) = strip_comment(line) {
                    if let Some(n) = comment.strip_prefix("@name") {
                        let n = n.trim_start_matches([' ', '\t', '=']).trim();
                        if !n.is_empty() {
                            name = Some(n.to_string());
                        }
                    }
                    continue;
                }
                if let Some(def) = line.strip_prefix('@') {
                    let Some((key, value)) = def.split_once('=') else {
                        bail!(crate::tf!(
                            "line {line_no}: a variable needs `@name = value`: {line}",
                            "{line_no} 行目: 変数は `@名前 = 値` の形で書いてください: {line}"
                        ));
                    };
                    vars.insert(key.trim().to_string(), value.trim().to_string());
                    continue;
                }
                let (method, url) = parse_request_line(line, line_no)?;
                current = Some(RawRequest {
                    line: line_no,
                    name: name.take(),
                    method,
                    url,
                    headers: Vec::new(),
                    body: Body::Text(String::new()),
                });
                phase = Phase::Headers;
            }
            Phase::Headers => {
                let req = current.as_mut().expect("request line was read");
                if line.is_empty() {
                    phase = Phase::Body;
                } else if (line.starts_with('?') || line.starts_with('&')) && req.headers.is_empty()
                {
                    req.url.push_str(line);
                } else if strip_comment(line).is_some() {
                    continue;
                } else {
                    let Some((key, value)) = line.split_once(':') else {
                        bail!(crate::tf!(
                            "line {line_no}: a header needs `Name: value`: {line}",
                            "{line_no} 行目: ヘッダは `名前: 値` の形で書いてください: {line}"
                        ));
                    };
                    req.headers.push(KeyValue::new(key.trim(), value.trim()));
                }
            }
            Phase::Body => body_lines.push(raw_line),
        }
    }
    finish(&mut current, &mut body_lines, &mut raws);

    let vars = resolve_vars(vars);
    raws.into_iter()
        .map(|raw| {
            let url = expand(&raw.url, &vars);
            let body = match raw.body {
                Body::Text(text) => expand(&text, &vars),
                Body::File { path, expand: ex } => {
                    let file = base_dir.join(expand(&path, &vars));
                    let content = std::fs::read_to_string(&file).with_context(|| {
                        crate::tf!(
                            "line {l}: cannot read the body file {p}",
                            "{l} 行目: ボディのファイル {p} を読み込めません",
                            l = raw.line,
                            p = file.display()
                        )
                    })?;
                    if ex { expand(&content, &vars) } else { content }
                }
            };
            Ok(Request {
                name: raw
                    .name
                    .map(|n| expand(&n, &vars))
                    .unwrap_or_else(|| format!("{} {}", raw.method, url)),
                method: raw.method,
                url,
                params: Vec::new(),
                headers: raw
                    .headers
                    .into_iter()
                    .map(|h| KeyValue::new(expand(&h.key, &vars), expand(&h.value, &vars)))
                    .collect(),
                body,
            })
        })
        .collect()
}

/// 読み終えたリクエストにボディを付けて `raws` に積む。
fn finish(
    current: &mut Option<RawRequest>,
    body_lines: &mut Vec<&str>,
    raws: &mut Vec<RawRequest>,
) {
    let Some(mut req) = current.take() else {
        body_lines.clear();
        return;
    };
    // 前後の空行を取り除く
    while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
        body_lines.pop();
    }
    let start = body_lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(body_lines.len());
    let lines = &body_lines[start..];
    req.body = match lines {
        [only] if only.trim_start().starts_with('<') => {
            let rest = only.trim_start()[1..].trim_start();
            match rest.strip_prefix('@') {
                Some(path) => Body::File {
                    path: path.trim().to_string(),
                    expand: true,
                },
                None => Body::File {
                    path: rest.trim().to_string(),
                    expand: false,
                },
            }
        }
        _ => Body::Text(lines.join("\n")),
    };
    body_lines.clear();
    raws.push(req);
}

/// `#` / `//` で始まるコメント行なら、記号を除いた中身を返す。
fn strip_comment(line: &str) -> Option<&str> {
    line.strip_prefix("//")
        .or_else(|| line.strip_prefix('#'))
        .map(str::trim)
}

/// JetBrains のスクリプトの開始行 (`< {%` / `> {%`)。
fn is_script_start(line: &str) -> bool {
    ["<", ">"].iter().any(|p| {
        line.strip_prefix(p)
            .is_some_and(|rest| rest.trim_start().starts_with("{%"))
    })
}

/// レスポンスの扱いを指定する行 (`> handler.js` / `>> file` / `>>! file` / `<> file`)。
fn is_response_directive(line: &str) -> bool {
    if line.starts_with(">>") || line.starts_with("<>") {
        return true;
    }
    line.strip_prefix('>').is_some_and(|rest| {
        let rest = rest.trim();
        !rest.contains(char::is_whitespace) && rest.ends_with(".js")
    })
}

/// `METHOD URL [HTTP/1.1]` (メソッド省略時は GET) を読む。
fn parse_request_line(line: &str, line_no: usize) -> anyhow::Result<(HttpMethod, String)> {
    let mut rest = line;
    // 末尾の HTTP バージョン
    if let Some((before, version)) = rest.rsplit_once(char::is_whitespace)
        && version.to_ascii_uppercase().starts_with("HTTP/")
    {
        rest = before.trim_end();
    }
    let (first, after) = match rest.split_once(char::is_whitespace) {
        Some((m, u)) => (m, u.trim()),
        None => (rest, ""),
    };
    if after.is_empty() {
        // URL だけの行
        return Ok((HttpMethod::Get, first.to_string()));
    }
    match HttpMethod::ALL
        .iter()
        .find(|m| m.as_str().eq_ignore_ascii_case(first))
    {
        Some(m) => Ok((*m, after.to_string())),
        None => {
            let supported: Vec<_> = HttpMethod::ALL.iter().map(|m| m.as_str()).collect();
            bail!(crate::tf!(
                "line {line_no}: unsupported method `{first}` (supported: {s})",
                "{line_no} 行目: 対応していないメソッドです `{first}` (対応: {s})",
                s = supported.join(", ")
            ))
        }
    }
}

/// 変数の値に含まれる `{{var}}` を展開しておく。
fn resolve_vars(mut vars: HashMap<String, String>) -> HashMap<String, String> {
    // 循環参照で止まらないよう回数を区切る
    for _ in 0..10 {
        let snapshot = vars.clone();
        let mut changed = false;
        for value in vars.values_mut() {
            let expanded = expand(value, &snapshot);
            if *value != expanded {
                *value = expanded;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    vars
}

/// `{{name}}` を変数の値に置き換える。未定義の変数やシステム変数 (`{{$guid}}`) はそのまま残す。
fn expand(text: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = after[..end].trim();
                match vars.get(key) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&rest[start..start + 2 + end + 2]),
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// コマンドライン引数を、コレクションファイルと取り込む `.http` ファイルに分ける。
/// コレクションファイルが 2 つ以上あればエラー。
pub fn split_args(args: &[String]) -> anyhow::Result<(Option<PathBuf>, Vec<PathBuf>)> {
    let mut collection: Option<PathBuf> = None;
    let mut imports = Vec::new();
    for arg in args {
        let path = PathBuf::from(arg);
        if is_http_file(&path) {
            imports.push(path);
        } else if let Some(prev) = &collection {
            bail!(crate::tf!(
                "only one collection file can be given ({a} and {b})",
                "コレクションファイルは 1 つだけ指定できます ({a} と {b})",
                a = prev.display(),
                b = path.display()
            ));
        } else {
            collection = Some(path);
        }
    }
    Ok((collection, imports))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(text: &str) -> Vec<Request> {
        parse(text, Path::new(".")).unwrap()
    }

    #[test]
    fn parses_multiple_requests_with_names_headers_and_bodies() {
        let text = "\
@host = https://example.com
@api = {{host}}/api

### List users
GET {{api}}/users?page=1 HTTP/1.1
    &limit=10
Accept: application/json
# Commented: header

###
# @name create
POST {{api}}/users
Content-Type: application/json

{
  \"name\": \"taro\"
}


### URL only
example.com/ping

###
HEAD http://a/
";
        let reqs = parse_ok(text);
        assert_eq!(reqs.len(), 4);

        assert_eq!(reqs[0].name, "List users");
        assert_eq!(reqs[0].method, HttpMethod::Get);
        assert_eq!(reqs[0].url, "https://example.com/api/users?page=1&limit=10");
        assert_eq!(
            reqs[0].headers,
            vec![KeyValue::new("Accept", "application/json")]
        );
        assert_eq!(reqs[0].body, "");

        assert_eq!(reqs[1].name, "create");
        assert_eq!(reqs[1].method, HttpMethod::Post);
        assert_eq!(reqs[1].url, "https://example.com/api/users");
        assert_eq!(reqs[1].body, "{\n  \"name\": \"taro\"\n}");

        assert_eq!(reqs[2].name, "URL only");
        assert_eq!(reqs[2].method, HttpMethod::Get);
        assert_eq!(reqs[2].url, "example.com/ping");
        // 名前が無ければメソッドと URL から付ける
        assert_eq!(reqs[3].name, "HEAD http://a/");
    }

    #[test]
    fn variables_can_be_defined_after_use_and_unknown_ones_are_kept() {
        let reqs = parse_ok(
            "GET {{base}}/x?id={{$guid}}&u={{nope}}\nX-Token: {{token}}\n\n###\n@base = http://localhost\n@token = abc\n",
        );
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, "http://localhost/x?id={{$guid}}&u={{nope}}");
        assert_eq!(reqs[0].headers, vec![KeyValue::new("X-Token", "abc")]);
    }

    #[test]
    fn method_is_case_insensitive_and_unknown_methods_fail() {
        let reqs = parse_ok("delete http://a/1");
        assert_eq!(reqs[0].method, HttpMethod::Delete);
        let err = parse("TRACE http://a/", Path::new(".")).unwrap_err();
        assert!(format!("{err:#}").contains("TRACE"));
    }

    #[test]
    fn header_without_colon_is_an_error_with_line_number() {
        let err = parse("GET http://a/\nBroken header", Path::new(".")).unwrap_err();
        assert!(format!("{err:#}").contains('2'));
    }

    #[test]
    fn skips_jetbrains_scripts_and_response_directives() {
        let text = "\
< {%
  request.variables.set(\"x\", 1)
%}
POST http://a/items
Content-Type: text/plain

hello

> {%
  client.test(\"ok\", () => {});
%}
>> ./out.json
";
        let reqs = parse_ok(text);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].body, "hello");
    }

    #[test]
    fn body_can_come_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.json"), "{\"v\": \"{{v}}\"}").unwrap();
        let text = "@v = 1\n### raw\nPOST http://a/\n\n< ./body.json\n### expanded\nPOST http://a/\n\n<@ ./body.json\n";
        let reqs = parse(text, dir.path()).unwrap();
        assert_eq!(reqs[0].body, "{\"v\": \"{{v}}\"}");
        assert_eq!(reqs[1].body, "{\"v\": \"1\"}");
        // 存在しないファイルはエラー
        assert!(parse("POST http://a/\n\n< ./none.json", dir.path()).is_err());
    }

    #[test]
    fn blocks_without_request_line_are_ignored() {
        assert!(parse_ok("# only comments\n###\n@x = 1\n").is_empty());
    }

    #[test]
    fn load_rejects_files_without_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.http");
        std::fs::write(&path, "# nothing\n").unwrap();
        assert!(load(&path).is_err());
        std::fs::write(&path, "GET http://a/\n").unwrap();
        assert_eq!(load(&path).unwrap().len(), 1);
    }

    #[test]
    fn split_args_separates_collection_and_http_files() {
        let args: Vec<String> = ["a.http", "my.json", "b.REST"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (collection, imports) = split_args(&args).unwrap();
        assert_eq!(collection, Some(PathBuf::from("my.json")));
        assert_eq!(
            imports,
            vec![PathBuf::from("a.http"), PathBuf::from("b.REST")]
        );
        assert!(split_args(&["a.json".into(), "b.json".into()]).is_err());
    }
}
