use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;
use crossterm::{
    cursor::SetCursorStyle,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::supports_keyboard_enhancement,
};
use futures::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;

use curl_tui::{
    app::{Action, App, EditTarget, Embedded, Mode, PreviewState, ResponseState, TextField},
    clipboard, collection, config,
    embed::{self, EmbeddedEditor},
    http, http_file, i18n, kitty,
    model::Response,
    preview, t, tf,
};

#[tokio::main]
async fn main() -> Result<()> {
    // バージョン表示は設定の読み込みより先に処理し、余計な出力や副作用を避ける
    if matches!(std::env::args().nth(1).as_deref(), Some("-v" | "--version")) {
        println!("curl_tui {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // 表示言語は設定ファイルで決まるので、何かを表示する前に読む
    let config_path = config::default_path();
    let loaded = load_config(&config_path);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help(&config_path);
        return Ok(());
    }
    let (collection_arg, imports) = http_file::split_args(&args)?;
    let path = collection_arg.unwrap_or_else(collection::default_path);
    // 取り込みに失敗したら TUI を開く前にエラーで終える
    let mut imported = Vec::new();
    for file in &imports {
        imported.extend(http_file::load(file)?);
    }
    let requests = collection::load(&path)?;
    let mut app = App::new(requests);
    let imported_count = imported.len();
    app.import_requests(imported);
    if let Some(zoom) = std::env::var("CURL_TUI_PREVIEW_ZOOM")
        .ok()
        .and_then(|v| v.trim().trim_end_matches('%').parse::<i32>().ok())
    {
        app.set_preview_zoom(zoom);
        app.status.clear();
    }
    let loaded_ok = loaded.is_ok();
    let mut notice = None;
    match loaded {
        Ok(config) => {
            app.set_keymap(config.keymap);
            let legacy_vimrc = legacy_vimrc_path(&config_path);
            notice = startup_notice(&config.deprecated, legacy_vimrc.as_deref());
            if let Some(notice) = &notice {
                app.status = notice.clone();
            }
        }
        // 設定が壊れていても既定のキーで起動する
        Err(e) => {
            app.status = tf!(
                "Config error (starting with the default keys): {e:#}",
                "設定エラー (既定のキーで起動): {e:#}"
            )
        }
    }
    // 設定のエラーが無ければ、取り込んだ件数を知らせる (廃止の案内があれば後ろに残す)
    if imported_count > 0 && loaded_ok {
        app.status = tf!(
            "Imported {imported_count} request(s) from .http file(s) (:w to save to {p})",
            "{imported_count} 件のリクエストを .http ファイルから取り込みました (:w で {p} に保存)",
            p = path.display()
        );
        if let Some(notice) = notice {
            app.status = format!("{} / {notice}", app.status);
        }
    }
    let browser = preview::find_browser();
    app.preview_unavailable = preview_unavailable(browser.as_deref());

    // ratatui::init は raw mode / 代替画面 / パニック時の復元フックを設定する
    let mut terminal = ratatui::init();
    // パニック時もマウスキャプチャを解除してから端末を復元する
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        hook(info);
    }));
    enable_extras(enhanced())?;
    let result = run(&mut terminal, &mut app, &path, &config_path, browser).await;
    if app.preview_unavailable.is_none() {
        let mut out = std::io::stdout();
        let _ = out.write_all(kitty::free().as_bytes());
        let _ = out.flush();
    }
    disable_extras(enhanced());
    ratatui::restore();
    result
}

/// `--help` の内容を表示する。
fn print_help(config_path: &Path) {
    println!(
        "{}",
        t!(
            "Usage: curl_tui [collection-file.json] [file.http ...]\n       curl_tui -v | --version   Show version\n       curl_tui -h | --help      Show this help",
            "使い方: curl_tui [コレクションファイル.json] [ファイル.http ...]\n        curl_tui -v | --version   バージョンを表示\n        curl_tui -h | --help      このヘルプを表示"
        )
    );
    println!(
        "{}",
        tf!(
            "Default: {p}",
            "既定: {p}",
            p = collection::default_path().display()
        )
    );
    println!(
        "{}",
        tf!(
            "Config file: {p} (edit with :config)",
            "設定ファイル: {p} (:config で編集)",
            p = config_path.display()
        )
    );
    println!(
        "{}",
        t!(
            "Files ending in .http / .rest are imported into the collection (VS Code REST Client / JetBrains HTTP Client format)",
            ".http / .rest のファイルはコレクションに取り込みます (VS Code REST Client / JetBrains HTTP Client 形式)"
        )
    );
}

/// 設定ファイルを読み、表示言語を切り替えて設定を返す。キーマップなどに
/// エラーがあっても `"lang"` が読めれば言語だけは反映する (エラーもその言語で出す)。
fn load_config(path: &Path) -> Result<config::Config> {
    if let Some(lang) = config::peek_lang(path) {
        i18n::set(lang);
    }
    let config = config::load(path)?;
    i18n::set(config.lang);
    Ok(config)
}

/// HTML プレビューを表示できない理由 (表示できるなら `None`)。
fn preview_unavailable(browser: Option<&Path>) -> Option<String> {
    match (kitty::detect(), browser) {
        (Err(e), _) => Some(e),
        (Ok(()), None) => Some(
            t!(
                "no Chromium-based browser was found (set CURL_TUI_BROWSER to the executable)",
                "Chromium 系のブラウザが見つかりません (CURL_TUI_BROWSER で実行ファイルを指定できます)"
            )
            .into(),
        ),
        (Ok(()), Some(_)) => None,
    }
}

/// 通常の端末では Shift+Esc が素の Esc と区別できない。kitty keyboard protocol に
/// 対応した端末では修飾キー付きの Esc を受け取れるようにする。
fn enhanced() -> bool {
    static ENHANCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENHANCED.get_or_init(|| supports_keyboard_enhancement().unwrap_or(false))
}

/// raw mode / 代替画面以外の端末設定 (ペースト・マウス・キーボード拡張) を有効にする。
fn enable_extras(enhanced: bool) -> std::io::Result<()> {
    execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    if enhanced {
        execute!(
            std::io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(())
}

fn disable_extras(enhanced: bool) {
    if enhanced {
        let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        SetCursorStyle::DefaultUserShape
    );
}

/// 廃止された vimrc ファイルが残っていれば、その場所を返す (ファイル自体には触らない)。
fn legacy_vimrc_path(config_path: &Path) -> Option<PathBuf> {
    legacy_vimrc_path_with(config_path, std::env::var_os("CURL_TUI_VIMRC"))
}

fn legacy_vimrc_path_with(config_path: &Path, env_vimrc: Option<OsString>) -> Option<PathBuf> {
    let path = match env_vimrc.filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => config_path.with_file_name("vimrc"),
    };
    path.exists().then_some(path)
}

/// 起動時にステータス行へ出す廃止関連の案内。
fn startup_notice(deprecated: &[String], legacy_vimrc: Option<&Path>) -> Option<String> {
    match (deprecated.is_empty(), legacy_vimrc) {
        (true, None) => None,
        (false, None) => Some(tf!(
            "Config warning: skipped removed names ({names}; edit with :config)",
            "設定の警告: 廃止された名前を読み飛ばしました ({names}。:config で修正できます)",
            names = deprecated.join(", ")
        )),
        (true, Some(vimrc)) => Some(tf!(
            "vimrc has been removed; use config.jsonc (:config) instead ({p})",
            "vimrc は廃止されました。config.jsonc (:config) を使ってください ({p})",
            p = vimrc.display()
        )),
        (false, Some(_)) => Some(tf!(
            "Config warning: skipped removed names ({names}); vimrc was also removed (:config)",
            "設定の警告: 廃止された名前を読み飛ばしました ({names}) / vimrc も廃止されました (:config)",
            names = deprecated.join(", ")
        )),
    }
}

/// config.jsonc を読み直して反映する。戻り値はステータス行に出す文言。
fn reload_config(app: &mut App, path: &Path) -> String {
    match load_config(path) {
        Ok(config) => {
            let count = config.keymap.user_count();
            app.set_keymap(config.keymap);
            if config.deprecated.is_empty() {
                tf!(
                    "Config applied ({count} key bindings): {p}",
                    "設定を反映しました (キーバインド {count} 件): {p}",
                    p = path.display()
                )
            } else {
                tf!(
                    "Config applied ({count} key bindings; skipped removed: {names})",
                    "設定を反映しました (キーバインド {count} 件、廃止のため読み飛ばし: {names})",
                    names = config.deprecated.join(", ")
                )
            }
        }
        Err(e) => tf!(
            "Config error (not applied): {e:#}",
            "設定エラー (未反映): {e:#}"
        ),
    }
}

/// エディタがこの時間より早く終了して内容も変わっていなければ、`--wait` 不足の案内を出す。
const QUICK_EDITOR_EXIT: Duration = Duration::from_secs(2);

struct EditorRun {
    elapsed: Duration,
    has_wait_flag: bool,
}

fn has_wait_flag(args: &[String]) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--wait" | "-w" | "-W"))
}

fn should_hint_editor_wait(run: &EditorRun, changed: bool) -> bool {
    !changed && !run.has_wait_flag && run.elapsed < QUICK_EDITOR_EXIT
}

/// TUI を一時的に抜けて `path` をエディタ ($VISUAL / $EDITOR) で開き、閉じるまで待つ。
/// エディタを起動できなければ、ステータス行に出す文言を返す。
/// `line` (1 始まり) を渡すと、対応しているエディタではその行から開く。
fn run_editor(
    terminal: &mut DefaultTerminal,
    path: &Path,
    line: Option<usize>,
) -> Result<Result<EditorRun, String>> {
    disable_extras(enhanced());
    ratatui::restore();
    let (program, args) = config::editor_command();
    let start = Instant::now();
    let edited = std::process::Command::new(&program)
        .args(&args)
        .args(config::editor_file_args(&program, path, line))
        .status();
    let elapsed = start.elapsed();
    // 端末を作り直して全体を描き直す (Terminal::clear はカーソル位置の問い合わせで失敗しうる)
    *terminal = ratatui::init();
    enable_extras(enhanced())?;
    Ok(edited
        .map(|_| EditorRun {
            elapsed,
            has_wait_flag: has_wait_flag(&args),
        })
        .map_err(|e| cannot_launch(&program, &e)))
}

fn cannot_launch(program: &str, e: &dyn std::fmt::Display) -> String {
    tf!(
        "Cannot launch the editor `{program}` (check $EDITOR): {e}",
        "エディタ `{program}` を起動できません ($EDITOR を確認してください): {e}"
    )
}

/// エディタで開いているファイル。
struct EditedFile {
    path: PathBuf,
    /// テキスト欄の一時ファイルの置き場所。ドロップされると削除される
    _dir: Option<tempfile::TempDir>,
}

/// 埋め込みエディタを起動する。失敗したらステータス行に理由を出す。
fn start_embedded(
    app: &mut App,
    target: EditTarget,
    file: EditedFile,
    line: Option<usize>,
) -> Option<EditedFile> {
    let (program, args) = config::editor_command();
    let mut args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    args.extend(config::editor_file_args(&program, &file.path, line));
    // 正しい大きさは次の描画で決まり、そこで合わせる
    match EmbeddedEditor::spawn(&program, &args, (80, 24)) {
        Ok(editor) => {
            app.embedded = Some(Embedded { target, editor });
            app.status.clear();
            Some(file)
        }
        Err(e) => {
            app.status = cannot_launch(&program, &e);
            None
        }
    }
}

/// 埋め込みエディタが終了したあと、編集したファイルを反映する。
fn finish_embedded(app: &mut App, target: EditTarget, file: &EditedFile, browser: Option<&Path>) {
    match target {
        EditTarget::Config => apply_config(app, &file.path, browser),
        EditTarget::Field(field) => {
            apply_edited_file(app, field, &file.path);
        }
    }
}

/// 設定ファイルを読み直し、言語に依存する表示済みの文言も作り直す。
fn apply_config(app: &mut App, path: &Path, browser: Option<&Path>) {
    app.status = reload_config(app, path);
    app.preview_unavailable = preview_unavailable(browser);
}

/// 編集した一時ファイルを欄に書き戻す。内容が変わったかを返す (読めなければ `None`)。
fn apply_edited_file(app: &mut App, field: TextField, path: &Path) -> Option<bool> {
    match std::fs::read_to_string(path) {
        Ok(edited) => Some(app.apply_external_edit(field, &edited)),
        Err(e) => {
            app.status = tf!(
                "Cannot read the edited file (not applied): {e}",
                "編集したファイルを読めません (未反映): {e}"
            );
            None
        }
    }
}

/// 埋め込みエディタの出力を待つ。動いていなければ待ち続ける。
async fn update_embedded(embedded: &mut Option<Embedded>) {
    match embedded {
        Some(e) => e.editor.update().await,
        None => std::future::pending().await,
    }
}

/// TUI を一時的に抜けて設定ファイルをエディタで開き、閉じたら読み直す。
fn edit_config(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    path: &Path,
    browser: Option<&Path>,
) -> Result<()> {
    match run_editor(terminal, path, None)? {
        Err(msg) => app.status = msg,
        Ok(_) => apply_config(app, path, browser),
    }
    Ok(())
}

/// 外部エディタに渡す一時ファイルを、他ユーザーから読めない一時ディレクトリ (0700) の
/// 中に権限 0600 で作成して内容を書き込む。戻り値の `TempDir` がドロップされると
/// ディレクトリごと (エディタのバックアップやスワップも含めて) 削除される。
fn create_temp_edit_file(
    field: TextField,
    text: &str,
) -> std::io::Result<(tempfile::TempDir, PathBuf)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("curl_tui-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir()?;
    let path = dir.path().join(format!(
        "{}.{}",
        field.name().to_ascii_lowercase(),
        temp_extension(field, text)
    ));
    // 多くのエディタは最終行に改行を付けるので、こちらも付けて渡す (戻すときに 1 つ取る)
    let content = if text.is_empty() {
        String::new()
    } else {
        format!("{text}\n")
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    file.write_all(content.as_bytes())?;
    // Windows や rename 保存するエディタのためにハンドルを閉じてから渡す
    drop(file);
    Ok((dir, path))
}

/// テキスト欄の一時ファイルを、TUI を一時的に抜けてエディタで開き、閉じたら書き戻す。
fn edit_text(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    field: TextField,
    path: &Path,
    line: usize,
) -> Result<()> {
    match run_editor(terminal, path, Some(line))? {
        Err(msg) => app.status = msg,
        Ok(run) => {
            if let Some(changed) = apply_edited_file(app, field, path)
                && should_hint_editor_wait(&run, changed)
            {
                app.status = tf!(
                    "{f}: no changes (GUI editors need --wait in $EDITOR)",
                    "{f}: 変更なし (GUI エディタは $EDITOR に --wait を付けてください)",
                    f = field.name()
                );
            }
        }
    }
    Ok(())
}

/// 一時ファイルの拡張子。エディタの構文ハイライトが効くよう、Body は中身から推測する。
fn temp_extension(field: TextField, text: &str) -> &'static str {
    match field {
        TextField::Body => {
            let t = text.trim_start();
            if t.starts_with('{') || t.starts_with('[') {
                "json"
            } else if t.starts_with('<') {
                if t.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("<?xml")) {
                    "xml"
                } else {
                    "html"
                }
            } else {
                "txt"
            }
        }
        _ => "txt",
    }
}

/// 描画結果 (どのレスポンスのものか, 描画した幅のセル数, 結果)。
type PreviewResult = (u64, u16, Result<preview::Rendered, String>);

async fn run(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    path: &Path,
    config_path: &Path,
    browser: Option<PathBuf>,
) -> Result<()> {
    let client = http::build_client(Duration::from_secs(30))?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Result<Response, String>>();
    let (ptx, mut prx) = mpsc::unbounded_channel::<PreviewResult>();
    // 画像のピクセルサイズ (表示範囲の計算用) と、現在の表示位置
    let mut image_size = (0u32, 0u32);
    let mut placed: Option<kitty::Placement> = None;
    let mut events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));

    let mut cursor_style = None;
    let mut embedded_file: Option<EditedFile> = None;
    loop {
        let style = wanted_cursor_style(app);
        if cursor_style != Some(style) {
            execute!(std::io::stdout(), set_cursor_style(style))?;
            cursor_style = Some(style);
        }
        terminal.draw(|f| curl_tui::ui::draw(f, app))?;
        if let (Some(e), Some(area)) = (&mut app.embedded, app.embed_area.get()) {
            e.editor.resize(area.width, area.height);
        }
        if let Some(browser) = &browser {
            let (cell_w, cell_h) = cell_size();
            start_preview(app, browser, cell_w, cell_h, &ptx);
            update_placement(app, image_size, cell_w, cell_h, &mut placed)?;
        }

        // エディタで開くファイル (編集対象, ファイル, 開く行)
        let mut opened = None;
        let action = tokio::select! {
            maybe = events.next() => {
                let Some(event) = maybe else { break };
                let event = event?;
                if matches!(event, Event::Resize(..)) {
                    // 画面がクリアされると画像も消えるので置き直す
                    placed = None;
                }
                app.handle_event(event)
            }
            Some(res) = rx.recv() => {
                app.set_response(res);
                Action::None
            }
            Some((generation, cols, res)) = prx.recv() => {
                if generation != app.preview_generation {
                    continue; // 別のレスポンスの描画結果
                }
                match res {
                    Ok(img) => {
                        let mut out = std::io::stdout();
                        out.write_all(kitty::transmit_png(&img.png).as_bytes())?;
                        out.flush()?;
                        image_size = (img.width, img.height);
                        placed = None;
                        let (_, cell_h) = cell_size();
                        let rows = img.height.div_ceil(cell_h).min(u16::MAX as u32) as u16;
                        app.preview = PreviewState::Ready { cols, rows };
                    }
                    Err(e) => app.preview = PreviewState::Failed(e),
                }
                Action::None
            }
            () = update_embedded(&mut app.embedded) => Action::None,
            _ = ticker.tick(), if app.is_busy() => {
                app.tick();
                Action::None
            }
        };
        match action {
            Action::None => {}
            Action::Quit => break,
            Action::Send(req) => {
                let client = client.clone();
                let tx = tx.clone();
                // 送信は別タスクで行い UI をブロックしない
                tokio::spawn(async move {
                    let res = http::send(&client, &req)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(res);
                });
            }
            Action::Save(reqs) => {
                app.status = match collection::save(path, &reqs) {
                    Ok(()) => tf!("Saved: {p}", "保存しました: {p}", p = path.display()),
                    Err(e) => tf!("Failed to save: {e:#}", "保存に失敗: {e:#}"),
                };
            }
            Action::SaveAndQuit(reqs) => match collection::save(path, &reqs) {
                Ok(()) => break,
                // 保存できなければ終了しない
                Err(e) => app.status = tf!("Failed to save: {e:#}", "保存に失敗: {e:#}"),
            },
            Action::EditConfig => match config::prepare(config_path) {
                Ok(()) => {
                    let file = EditedFile {
                        path: config_path.to_path_buf(),
                        _dir: None,
                    };
                    opened = Some((EditTarget::Config, file, None));
                }
                Err(e) => {
                    app.status = tf!(
                        "Cannot prepare the config file: {e:#}",
                        "設定ファイルを用意できません: {e:#}"
                    )
                }
            },
            Action::EditText { field, text, line } => match create_temp_edit_file(field, &text) {
                Ok((dir, path)) => {
                    let file = EditedFile {
                        path,
                        _dir: Some(dir),
                    };
                    opened = Some((EditTarget::Field(field), file, Some(line)));
                }
                Err(e) => {
                    app.status = tf!(
                        "Cannot create a temporary file: {e}",
                        "一時ファイルを作れません: {e}"
                    )
                }
            },
            Action::Copy(text) => {
                if let Err(e) = clipboard::copy(&text, &mut std::io::stdout()) {
                    app.status = tf!("Failed to copy: {e}", "コピーに失敗: {e}");
                }
            }
        }
        if let Some(e) = app.embedded.take_if(|e| e.editor.exited())
            && let Some(file) = embedded_file.take()
        {
            finish_embedded(app, e.target, &file, browser.as_deref());
        }
        let Some((target, file, line)) = opened else {
            continue;
        };
        if embed::supports(&config::editor_command().0) {
            embedded_file = start_embedded(app, target, file, line);
        } else {
            // 入力の読み取りを止めてからエディタに端末を渡す (止めないとキー入力を奪い合う)
            drop(events);
            if placed.take().is_some() {
                let mut out = std::io::stdout();
                out.write_all(kitty::hide().as_bytes())?;
                out.flush()?;
            }
            let edited = match target {
                EditTarget::Config => edit_config(terminal, app, &file.path, browser.as_deref()),
                EditTarget::Field(field) => {
                    edit_text(terminal, app, field, &file.path, line.unwrap_or(1))
                }
            };
            events = EventStream::new();
            cursor_style = None;
            edited?;
        }
    }
    Ok(())
}

/// 埋め込みエディタの画面が求める形にする。それ以外では Command / Rename はバー、
/// ほかはブロックにする。
fn wanted_cursor_style(app: &App) -> vt100::CursorStyle {
    match &app.embedded {
        Some(e) => e.editor.screen().cursor_style(),
        None if matches!(app.mode, Mode::Rename | Mode::Command) => {
            vt100::CursorStyle::SteadyVerticalBar
        }
        None => vt100::CursorStyle::SteadyBlock,
    }
}

fn set_cursor_style(style: vt100::CursorStyle) -> SetCursorStyle {
    use vt100::CursorStyle as S;
    match style {
        S::Default => SetCursorStyle::DefaultUserShape,
        S::BlinkBlock => SetCursorStyle::BlinkingBlock,
        S::SteadyBlock => SetCursorStyle::SteadyBlock,
        S::BlinkUnderline => SetCursorStyle::BlinkingUnderScore,
        S::SteadyUnderline => SetCursorStyle::SteadyUnderScore,
        S::BlinkVerticalBar => SetCursorStyle::BlinkingBar,
        S::SteadyVerticalBar => SetCursorStyle::SteadyBar,
    }
}

/// 1 セルのピクセルサイズ。端末が教えてくれない場合は一般的な値を仮定する。
fn cell_size() -> (u32, u32) {
    match crossterm::terminal::window_size() {
        Ok(ws) if ws.width > 0 && ws.height > 0 && ws.columns > 0 && ws.rows > 0 => (
            (ws.width / ws.columns).max(1) as u32,
            (ws.height / ws.rows).max(1) as u32,
        ),
        _ => (10, 20),
    }
}

/// Preview タブが表示されていて未描画 (または幅が変わった) なら、描画を始める。
fn start_preview(
    app: &mut App,
    browser: &Path,
    cell_w: u32,
    cell_h: u32,
    ptx: &mpsc::UnboundedSender<PreviewResult>,
) {
    let Some(area) = app.preview_area.get() else {
        return;
    };
    let needs_render = match app.preview {
        PreviewState::Idle => true,
        PreviewState::Ready { cols, .. } => cols != area.width,
        PreviewState::Rendering | PreviewState::Failed(_) => false,
    };
    let ResponseState::Done(r) = &app.response else {
        return;
    };
    if !needs_render || area.width == 0 || area.height == 0 {
        return;
    }
    let width = area.width as u32 * cell_w;
    let viewport = area.height as u32 * cell_h;
    // 1 画面分だけでなく、スクロールして読めるよう数画面分を撮っておく
    let job = preview::Job {
        html: r.body.clone(),
        base_url: r.url.clone(),
        width,
        height: (viewport * 4).clamp(viewport, preview::MAX_HEIGHT.max(viewport)),
        // 高解像度の画面でも端末の文字と同程度の大きさになるよう、セルの大きさに合わせる
        scale_percent: preview::auto_scale_percent(cell_h) * app.preview_zoom as u32 / 100,
    };
    app.preview = PreviewState::Rendering;
    app.response_scroll = 0;
    let generation = app.preview_generation;
    let cols = area.width;
    let browser = browser.to_path_buf();
    let ptx = ptx.clone();
    tokio::spawn(async move {
        let res = preview::render(&browser, &job)
            .await
            .map_err(|e| format!("{e:#}"));
        let _ = ptx.send((generation, cols, res));
    });
}

/// 画像の表示位置を描画状態に合わせる。変化がなければ何も送らない。
fn update_placement(
    app: &App,
    (image_width, image_height): (u32, u32),
    cell_w: u32,
    cell_h: u32,
    placed: &mut Option<kitty::Placement>,
) -> Result<()> {
    let want = match (app.preview_area.get(), &app.preview) {
        (Some(area), PreviewState::Ready { cols, .. })
            if *cols == area.width && area.height > 0 =>
        {
            let src_y = (app.response_scroll as u32 * cell_h).min(image_height.saturating_sub(1));
            let src_h = (area.height as u32 * cell_h).min(image_height - src_y);
            Some(kitty::Placement {
                col: area.x,
                row: area.y,
                cols: area.width,
                rows: src_h.div_ceil(cell_h) as u16,
                src_y,
                // 倍率の端数で画像の幅がペインと 1px ほどずれることがある
                src_w: (area.width as u32 * cell_w).min(image_width.max(1)),
                src_h,
            })
        }
        _ => None,
    };
    if want == *placed {
        return Ok(());
    }
    let seq = match &want {
        Some(p) => kitty::place(p),
        None => kitty::hide(),
    };
    let mut out = std::io::stdout();
    out.write_all(seq.as_bytes())?;
    out.flush()?;
    *placed = want;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_edit_file_is_private_unpredictable_and_cleaned_up() {
        let (dir1, path1) = create_temp_edit_file(TextField::Body, "{\"secret\":1}").unwrap();
        let (dir2, path2) = create_temp_edit_file(TextField::Body, "{\"secret\":1}").unwrap();
        assert_ne!(dir1.path(), dir2.path());
        assert_ne!(path1, path2);
        assert_eq!(path1.extension().and_then(|s| s.to_str()), Some("json"));
        assert_eq!(std::fs::read_to_string(&path1).unwrap(), "{\"secret\":1}\n");

        let (_dir_empty, path_empty) = create_temp_edit_file(TextField::Headers, "").unwrap();
        assert_eq!(path_empty.extension().and_then(|s| s.to_str()), Some("txt"));
        assert_eq!(std::fs::read_to_string(&path_empty).unwrap(), "");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(dir1.path()).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(&path1).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let dir1_path = dir1.path().to_path_buf();
        drop(dir1);
        assert!(!path1.exists());
        assert!(!dir1_path.exists());
    }

    #[test]
    fn legacy_vimrc_detection_finds_existing_file_without_touching_it() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.jsonc");
        assert_eq!(legacy_vimrc_path_with(&config_path, None), None);

        let vimrc_path = dir.path().join("vimrc");
        std::fs::write(&vimrc_path, "noremap 0 $\n").unwrap();
        assert_eq!(
            legacy_vimrc_path_with(&config_path, None),
            Some(vimrc_path.clone())
        );
        // ファイル自体は変更・削除しない
        assert_eq!(
            std::fs::read_to_string(&vimrc_path).unwrap(),
            "noremap 0 $\n"
        );

        // 環境変数で別パスが指定されている場合はそちらを見る
        let custom = dir.path().join("custom_vimrc");
        assert_eq!(
            legacy_vimrc_path_with(&config_path, Some(custom.as_os_str().to_owned())),
            None
        );
        std::fs::write(&custom, "nmap a b\n").unwrap();
        assert_eq!(
            legacy_vimrc_path_with(&config_path, Some(custom.as_os_str().to_owned())),
            Some(custom)
        );
    }

    #[test]
    fn startup_notice_reports_deprecated_names_and_vimrc() {
        assert_eq!(startup_notice(&[], None), None);
        let names = vec!["Insert".to_string(), "app::OpenVimrc".to_string()];
        let only_names = startup_notice(&names, None).unwrap();
        assert!(only_names.contains("Insert") && only_names.contains("app::OpenVimrc"));
        let only_vimrc = startup_notice(&[], Some(Path::new("/tmp/vimrc"))).unwrap();
        assert!(only_vimrc.contains("/tmp/vimrc"));
        let both = startup_notice(&names, Some(Path::new("/tmp/vimrc"))).unwrap();
        assert!(both.contains("app::OpenVimrc") && both.contains("vimrc"));
    }

    #[test]
    fn quick_editor_exit_without_changes_hints_wait_flag() {
        let quick = EditorRun {
            elapsed: Duration::from_millis(200),
            has_wait_flag: false,
        };
        assert!(should_hint_editor_wait(&quick, false));
        assert!(!should_hint_editor_wait(&quick, true));

        let with_wait = EditorRun {
            elapsed: Duration::from_millis(200),
            has_wait_flag: has_wait_flag(&["--wait".into()]),
        };
        assert!(!should_hint_editor_wait(&with_wait, false));
        assert!(has_wait_flag(&["-w".into()]));
        assert!(has_wait_flag(&["-W".into()]));

        let slow = EditorRun {
            elapsed: QUICK_EDITOR_EXIT,
            has_wait_flag: false,
        };
        assert!(!should_hint_editor_wait(&slow, false));
    }
}
