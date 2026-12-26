//! Ratatui による描画。

use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};

use crate::app::{
    App, EditTarget, EditorRegion, Focus, Mode, PREVIEW_ZOOM_DEFAULT, PreviewState, Regions,
    RequestTab, ResponseState, ResponseTab, SPINNER, Selection, TextField,
};
use crate::editor::TextEditor;
use crate::model::{HttpMethod, format_size};
use crate::{t, tf};

pub fn method_color(m: HttpMethod) -> Color {
    match m {
        HttpMethod::Get => Color::Green,
        HttpMethod::Post => Color::Yellow,
        HttpMethod::Put => Color::Blue,
        HttpMethod::Patch => Color::Magenta,
        HttpMethod::Delete => Color::Red,
        HttpMethod::Head | HttpMethod::Options => Color::Cyan,
    }
}

fn status_color(status: u16) -> Color {
    match status {
        200..=299 => Color::Green,
        300..=399 => Color::Cyan,
        400..=499 => Color::Yellow,
        _ => Color::Red,
    }
}

fn block<'a>(app: &App, focus: Focus, title: impl Into<Line<'a>>) -> Block<'a> {
    let focused = app.focus == focus;
    let color = if focused {
        Color::Yellow
    } else {
        Color::DarkGray
    };
    Block::bordered()
        .border_type(if focused {
            BorderType::Thick
        } else {
            BorderType::Rounded
        })
        .border_style(Style::new().fg(color))
        .title(title)
}

/// エディタを埋め込んでいる間の URL ペインの高さ (枠を含む)。
const EMBED_URL_HEIGHT: u16 = 10;

fn embed_target(app: &App) -> Option<EditTarget> {
    app.embedded.as_ref().map(|e| e.target)
}

fn editing(app: &App, field: TextField) -> bool {
    embed_target(app) == Some(EditTarget::Field(field))
}

pub fn draw(frame: &mut Frame, app: &App) {
    app.preview_area.set(None);
    app.embed_area.set(None);
    *app.regions.borrow_mut() = Regions::default();
    let [header, main, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    draw_header(frame, app, header);
    draw_footer(frame, app, footer);

    let config_area = if app.zoomed {
        // 全画面表示: フォーカス中のペインだけを描く
        match app.focus {
            Focus::Collection => draw_collection(frame, app, main),
            Focus::Url => draw_url(frame, app, main),
            Focus::Request => draw_request(frame, app, main),
            Focus::Response => draw_response(frame, app, main),
        }
        main
    } else {
        let [sidebar, content] =
            Layout::horizontal([Constraint::Length(28), Constraint::Min(20)]).areas(main);
        draw_collection(frame, app, sidebar);

        // URL 欄は 1 行しかないので、エディタを埋め込む間だけ広げる
        let url_height = if editing(app, TextField::Url) {
            EMBED_URL_HEIGHT.min(content.height / 2).max(3)
        } else {
            3
        };
        let [url_row, request, response] = Layout::vertical([
            Constraint::Length(url_height),
            Constraint::Percentage(40),
            Constraint::Min(5),
        ])
        .areas(content);
        draw_url(frame, app, url_row);
        draw_request(frame, app, request);
        draw_response(frame, app, response);
        content
    };
    if embed_target(app) == Some(EditTarget::Config) {
        draw_config_editor(frame, app, config_area);
    }

    match app.mode {
        Mode::Help => draw_help(frame),
        Mode::Rename => draw_rename(frame, app),
        _ => {}
    }
    // 画像は文字より手前に描かれるため、ポップアップ表示中は画像を隠す
    if matches!(app.mode, Mode::Help | Mode::Rename) {
        app.preview_area.set(None);
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let mode = match app.mode {
        _ if app.embedded.is_some() => Span::raw(" EDIT ").black().on_green(),
        Mode::Normal => Span::raw(" NORMAL ").black().on_blue(),
        Mode::Visual if app.visual.linewise => Span::raw(" V-LINE ").black().on_light_magenta(),
        Mode::Visual => Span::raw(" VISUAL ").black().on_light_magenta(),
        Mode::Command => Span::raw(" COMMAND ").black().on_yellow(),
        Mode::Rename => Span::raw(" RENAME ").black().on_magenta(),
        Mode::Help => Span::raw(" HELP ").black().on_cyan(),
    };
    let line = Line::from(vec![
        Span::raw(" curl_tui ").bold().fg(Color::Cyan),
        mode,
        if app.zoomed {
            Span::raw(" ZOOM ").black().on_yellow()
        } else {
            Span::raw("")
        },
        Span::raw("  "),
        Span::raw(app.status.clone()).fg(Color::Gray),
    ]);
    frame.render_widget(Paragraph::new(line), area);
    // 入力途中のキー (Vim の showcmd 相当) を右端に出す
    let pending = app.pending_keys();
    if !pending.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::raw(format!("{pending} ")).bold().fg(Color::Yellow))
                .right_aligned(),
            area,
        );
    }
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    if app.mode == Mode::Command {
        let [colon, input] =
            Layout::horizontal([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        frame.render_widget(Paragraph::new(":"), colon);
        draw_input(frame, &app.command, Block::new(), input);
        return;
    }
    if app.embedded.is_some() {
        let mut hints = vec![
            (":wq", t!("Apply and close", "反映して閉じる")),
            (":q!", t!("Discard and close", "破棄して閉じる")),
        ];
        hints.push((
            "Shift+Esc",
            if app.zoomed {
                t!("Unzoom", "全画面解除")
            } else {
                t!("Zoom", "全画面")
            },
        ));
        let spans: Vec<Span> = hints
            .into_iter()
            .flat_map(|(k, desc)| hint_spans(k, desc))
            .collect();
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }
    let editor_focused = editor_focused(app);
    let hints: &[(&str, &str, &str)] = match (app.mode, app.focus) {
        (Mode::Visual, _) => &[
            ("hjkl/w/b/e", "Extend", "範囲"),
            ("y", "Copy", "コピー"),
            ("v/V", "Char/Line", "文字/行"),
            ("Esc", "Cancel", "解除"),
        ],
        (Mode::Rename, _) => &[
            ("Enter", "Confirm", "確定"),
            ("Esc", "Cancel", "キャンセル"),
        ],
        (_, Focus::Collection) => &[
            ("j/k", "Select", "選択"),
            ("o", "New", "新規"),
            ("yy/p", "Duplicate", "複製"),
            ("dd", "Delete", "削除"),
            ("r", "Rename", "名前変更"),
            (":w", "Save", "保存"),
        ],
        (_, Focus::Url) => &[
            ("i/Enter", "$EDITOR", "$EDITOR で編集"),
            ("y", "Copy", "コピー"),
            ("m/M", "Method", "メソッド"),
            ("Ctrl+R", "Send", "送信"),
        ],
        (_, Focus::Request) if editor_focused => &[
            ("i/Enter", "$EDITOR", "$EDITOR で編集"),
            ("y", "Copy", "コピー"),
            ("j/k", "Scroll", "スクロール"),
            ("Tab/S-Tab", "Tabs", "タブ"),
            ("Ctrl+R", "Send", "送信"),
        ],
        (_, Focus::Request) => &[
            ("v/V", "Select", "選択"),
            ("y", "Copy", "コピー"),
            ("Tab/S-Tab", "Tabs", "タブ"),
            ("Ctrl+R", "Send", "送信"),
        ],
        (_, Focus::Response)
            if app.response_tab == ResponseTab::Preview && app.preview_unavailable.is_none() =>
        {
            &[
                ("j/k", "Scroll", "スクロール"),
                ("+/-/0", "Zoom in/out/reset", "拡大/縮小/リセット"),
                ("gg/G", "Top/Bottom", "先頭/末尾"),
                ("Tab/S-Tab", "Tabs", "タブ"),
            ]
        }
        (_, Focus::Response) => &[
            ("hjkl/w/b", "Move", "移動"),
            ("v/V", "Select", "選択"),
            ("y", "Copy", "コピー"),
            ("Ctrl+D/U", "Half page", "半ページ"),
            ("Tab/S-Tab", "Tabs", "タブ"),
        ],
    };
    let mut spans = Vec::new();
    let common = [
        ("1-4/Ctrl+HJKL", "Panes", "ペイン移動"),
        (
            "Shift+Esc",
            if app.zoomed { "Unzoom" } else { "Zoom" },
            if app.zoomed {
                "全画面解除"
            } else {
                "全画面"
            },
        ),
        ("?", "Help", "ヘルプ"),
        (":q", "Quit", "終了"),
    ];
    for (k, en, ja) in hints.iter().chain(common.iter()) {
        let desc = t!(en, ja);
        spans.extend(hint_spans(k, desc));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn hint_spans(key: &str, desc: &str) -> [Span<'static>; 2] {
    // 背景色に依存せず、どのテーマでも読みやすいよう前景色のみで強調する
    [
        Span::raw(format!(" {key}")).fg(Color::Cyan).bold(),
        Span::raw(format!(" {desc}  ")).fg(Color::Gray),
    ]
}

/// フォーカス中のペインが編集可能なテキスト欄か。
fn editor_focused(app: &App) -> bool {
    match app.focus {
        Focus::Url => true,
        Focus::Request => app.request_tab != RequestTab::Curl,
        _ => false,
    }
}

/// 読み取り専用ビューにカーソルを表示するか (Normal / Visual で表示する)。
fn show_cursor(app: &App, focus: Focus) -> bool {
    app.embedded.is_none() && app.focus == focus && matches!(app.mode, Mode::Normal | Mode::Visual)
}

/// `focus` のペインで選択中の範囲 (Visual モード)。
fn selection(app: &App, focus: Focus) -> Option<Selection> {
    app.selection().filter(|_| app.focus == focus)
}

fn draw_collection(frame: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = app
        .collection
        .iter()
        .enumerate()
        .map(|(i, r)| {
            // 選択中のリクエストは編集中のメソッドを表示する
            let method = if i == app.selected {
                app.method
            } else {
                r.method
            };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{:<7}", method.as_str()))
                    .fg(method_color(method))
                    .bold(),
                Span::raw(r.name.clone()),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(block(app, Focus::Collection, " [1] Collection "))
        .highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, area, &mut state);
    let mut regions = app.regions.borrow_mut();
    regions.collection = area;
    regions.collection_list = Block::bordered().inner(area);
    regions.collection_offset = state.offset();
}

fn draw_url(frame: &mut Frame, app: &App, area: Rect) {
    let [method_area, url_area] =
        Layout::horizontal([Constraint::Length(11), Constraint::Min(10)]).areas(area);
    let method = Paragraph::new(Line::from(
        Span::raw(app.method.as_str())
            .bold()
            .fg(method_color(app.method)),
    ))
    .centered()
    .block(block(app, Focus::Url, " Method "));
    frame.render_widget(method, method_area);

    let title = format!(" [2] URL  [{}] ", app.collection[app.selected].name);
    let blk = block(app, Focus::Url, title);
    if editing(app, TextField::Url) {
        let inner = blk.inner(url_area);
        frame.render_widget(blk, url_area);
        draw_embedded(frame, app, inner);
    } else {
        let _ = draw_field(frame, &app.url, blk, url_area, 0, "https://...");
    }
    app.regions.borrow_mut().url = area;
}

fn draw_request(frame: &mut Frame, app: &App, area: Rect) {
    let titles: Vec<Line> = RequestTab::ALL
        .iter()
        .map(|t| Line::from(t.title()))
        .collect();
    let tab_widths: Vec<usize> = titles.iter().map(Line::width).collect();
    let tabs = Tabs::new(titles)
        .select(app.request_tab.index())
        .highlight_style(Style::new().fg(Color::Yellow).bold().underlined())
        .divider("│");
    let blk = block(app, Focus::Request, " [3] Request ");
    let inner = blk.inner(area);
    frame.render_widget(blk, area);
    let [tab_area, body_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    frame.render_widget(tabs, tab_area);
    app.field_width.set(body_area.width);
    app.field_height.set(body_area.height);

    let editor = match app.request_tab {
        _ if matches!(
            embed_target(app),
            Some(EditTarget::Field(
                TextField::Params | TextField::Headers | TextField::Body
            ))
        ) =>
        {
            draw_embedded(frame, app, body_area);
            None
        }
        RequestTab::Params => {
            let scroll = draw_field(
                frame,
                &app.params,
                Block::new(),
                body_area,
                app.field_scroll.get(),
                t!(
                    "key=value  (one per line / # to disable)",
                    "key=value  (1 行 1 件 / # で無効化)"
                ),
            );
            app.field_scroll.set(scroll);
            None
        }
        RequestTab::Headers => {
            let scroll = draw_field(
                frame,
                &app.headers,
                Block::new(),
                body_area,
                app.field_scroll.get(),
                t!(
                    "Header-Name: value  (one per line / # to disable)",
                    "Header-Name: value  (1 行 1 件 / # で無効化)"
                ),
            );
            app.field_scroll.set(scroll);
            None
        }
        RequestTab::Body => {
            let scroll = draw_field(
                frame,
                &app.body,
                Block::new(),
                body_area,
                app.field_scroll.get(),
                t!("Request body", "リクエストボディ"),
            );
            app.field_scroll.set(scroll);
            None
        }
        RequestTab::Curl => Some(draw_view(
            frame,
            &app.curl_view,
            body_area,
            app.curl_scroll,
            show_cursor(app, Focus::Request),
            selection(app, Focus::Request),
            ViewStyle::Plain(Style::new().fg(Color::Cyan)),
        )),
    };
    let mut regions = app.regions.borrow_mut();
    regions.request = area;
    regions.request_tabs = tab_rects(tab_area, &tab_widths);
    regions.request_editor = editor;
}

/// `Tabs` が各タイトルを描く位置 (前後の空白 1 つずつを含む)。クリック判定に使う。
fn tab_rects(area: Rect, widths: &[usize]) -> Vec<Rect> {
    let mut x = area.x;
    widths
        .iter()
        .map(|w| {
            // 空白 + タイトル + 空白、その後ろに区切り線 1 つ
            let width = (*w as u16).saturating_add(2);
            let start = x.min(area.right());
            let rect = Rect::new(
                start,
                area.y,
                width.min(area.right() - start),
                area.height.min(1),
            );
            x = x.saturating_add(width).saturating_add(1);
            rect
        })
        .collect()
}

/// テキスト欄 (URL / Params / Headers / Body) を折り返して描画する。
/// カーソルは表示せず、縦スクロール位置 (`scroll_y`, 折り返し後の行数) で表示範囲を決める。
/// 実際に描画したスクロール位置 (範囲内に丸めた値) を返す。
fn draw_field(
    frame: &mut Frame,
    editor: &TextEditor,
    blk: Block,
    area: Rect,
    scroll_y: u16,
    placeholder: &str,
) -> u16 {
    let inner = blk.inner(area);
    frame.render_widget(blk, area);
    let (width, height) = (inner.width as usize, inner.height as usize);
    if width == 0 || height == 0 {
        return scroll_y;
    }
    if editor.is_empty() {
        frame.render_widget(
            Paragraph::new(
                Span::raw(placeholder.to_string())
                    .fg(Color::DarkGray)
                    .italic(),
            )
            .wrap(Wrap { trim: false }),
            inner,
        );
        return 0;
    }
    let total = editor.visual_rows(width);
    let max_scroll = total.saturating_sub(height).min(u16::MAX as usize);
    let top = (scroll_y as usize).min(max_scroll);

    let mut lines = Vec::new();
    let mut vrow = 0;
    for (row, line) in editor.lines().iter().enumerate() {
        if vrow >= top + height {
            break;
        }
        let rows = editor.wrapped_rows(row, width);
        if vrow + rows <= top {
            vrow += rows;
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let starts = editor.wrap_starts(row, width);
        for (i, start) in starts.iter().enumerate() {
            if vrow >= top && vrow < top + height {
                let end = starts.get(i + 1).copied().unwrap_or(chars.len());
                let segment: String = chars[*start..end].iter().collect();
                lines.push(Line::from(segment));
            }
            vrow += 1;
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    top as u16
}

/// 設定ファイルの編集画面。Collection 以外のペインに重ねて表示する。
fn draw_config_editor(frame: &mut Frame, app: &App, area: Rect) {
    let blk = Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(Color::Yellow))
        .title(t!(" Config ", " 設定ファイル "));
    let inner = blk.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(blk, area);
    draw_embedded(frame, app, inner);
    // 画像は文字より手前に描かれるため、重ねている間は隠す
    app.preview_area.set(None);
}

/// 埋め込みエディタの画面を `area` に写す。
fn draw_embedded(frame: &mut Frame, app: &App, area: Rect) {
    app.embed_area.set(Some(area));
    let Some(embedded) = &app.embedded else {
        return;
    };
    let screen = embedded.editor.screen();
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let buf = frame.buffer_mut();
    for row in 0..rows.min(area.height) {
        for col in 0..cols.min(area.width) {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            let target = &mut buf[(area.x + col, area.y + row)];
            target.set_style(cell_style(cell));
            // 全角文字の右半分は空のまま、右端で切れる全角文字は描かない
            let cut = cell.is_wide() && col + 1 >= area.width;
            if cell.has_contents() && !cut {
                target.set_symbol(cell.contents());
            }
        }
    }
    let (row, col) = screen.cursor_position();
    if !screen.hide_cursor() && area.width > 0 && row < area.height {
        // 行末で折り返しを待っている間、カーソルは画面の 1 つ右にある
        frame.set_cursor_position((area.x + col.min(area.width - 1), area.y + row));
    }
}

fn cell_style(cell: &vt100::Cell) -> Style {
    let color = |c| match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    };
    let mut style = Style::new()
        .fg(color(cell.fgcolor()))
        .bg(color(cell.bgcolor()));
    for (on, modifier) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim(), Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    style
}

/// 1 行の入力欄 (`:` コマンドライン / リクエスト名の変更) を描画し、カーソルを置く。
fn draw_input(frame: &mut Frame, editor: &TextEditor, blk: Block, area: Rect) {
    let inner = blk.inner(area);
    let col = editor.cursor_display_col();
    let scroll_x = (col + 1).saturating_sub(inner.width as usize) as u16;
    let line = editor.lines().first().map(String::as_str).unwrap_or("");
    frame.render_widget(Paragraph::new(line).block(blk).scroll((0, scroll_x)), area);
    if inner.width > 0 && inner.height > 0 {
        let x = inner.x + (col as u16).saturating_sub(scroll_x);
        frame.set_cursor_position((x, inner.y));
    }
}

/// 1 行分の文字 (列番号つき) を、選択範囲を反転表示した `Line` にする。
fn styled_line(
    chars: impl Iterator<Item = (usize, char)>,
    row: usize,
    selection: Option<&Selection>,
    base: impl Fn(usize) -> Style,
) -> Line<'static> {
    let selected = |col| selection.is_some_and(|s| s.contains(row, col));
    let highlight = Modifier::REVERSED;
    let mut spans: Vec<Span> = Vec::new();
    let mut run = String::new();
    let mut run_style = Style::new();
    let mut empty = true;
    for (col, c) in chars {
        empty = false;
        let mut style = base(col);
        if selected(col) {
            style = style.add_modifier(highlight);
        }
        if style != run_style && !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), run_style));
        }
        run_style = style;
        run.push(c);
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, run_style));
    }
    // 空行も選択されていると分かるように 1 文字分だけ反転する
    if empty && selected(0) {
        spans.push(Span::styled(" ", Style::new().add_modifier(highlight)));
    }
    Line::from(spans)
}

/// 読み取り専用ビューの文字の色付け。
enum ViewStyle {
    Plain(Style),
    /// `Name: value` のヘッダー名に色を付ける
    HeaderKeys,
}

/// 読み取り専用のテキスト (cURL / Response) を折り返して描画する。
/// `scroll` は折り返し後の行数。カーソルを表示するときは、カーソルが見える位置に補正する。
#[must_use]
fn draw_view(
    frame: &mut Frame,
    view: &TextEditor,
    area: Rect,
    scroll: u16,
    cursor: bool,
    selection: Option<Selection>,
    style: ViewStyle,
) -> EditorRegion {
    let (width, height) = (area.width as usize, area.height as usize);
    let cursor = cursor && width > 0 && height > 0;
    let cursor_row = view.cursor_visual_row(width);
    let mut top = (scroll as usize).min(view.visual_rows(width).saturating_sub(1));
    if cursor {
        if cursor_row < top {
            top = cursor_row;
        } else if cursor_row >= top + height {
            top = cursor_row + 1 - height;
        }
    }

    let mut lines = Vec::new();
    let mut vrow = 0;
    for (row, line) in view.lines().iter().enumerate() {
        if vrow >= top + height {
            break;
        }
        let rows = view.wrapped_rows(row, width);
        if vrow + rows <= top {
            vrow += rows;
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let key_len = match style {
            ViewStyle::HeaderKeys => chars.iter().position(|c| *c == ':').unwrap_or(0),
            ViewStyle::Plain(_) => 0,
        };
        let base = |col: usize| match style {
            ViewStyle::Plain(s) => s,
            ViewStyle::HeaderKeys if col < key_len => Style::new().fg(Color::Cyan),
            ViewStyle::HeaderKeys => Style::new(),
        };
        let starts = view.wrap_starts(row, width);
        for (i, start) in starts.iter().enumerate() {
            if vrow >= top && vrow < top + height {
                let end = starts.get(i + 1).copied().unwrap_or(chars.len());
                let segment = chars[*start..end]
                    .iter()
                    .enumerate()
                    .map(|(j, c)| (start + j, *c));
                lines.push(styled_line(segment, row, selection.as_ref(), base));
            }
            vrow += 1;
        }
    }
    frame.render_widget(Paragraph::new(lines), area);

    if cursor {
        let x = area.x + view.cursor_visual_col(width) as u16;
        let y = area.y + (cursor_row - top) as u16;
        frame.set_cursor_position((x, y));
    }
    EditorRegion {
        area,
        scroll_y: top.min(u16::MAX as usize) as u16,
        wrap: true,
    }
}

fn draw_response(frame: &mut Frame, app: &App, area: Rect) {
    let mut title = vec![Span::raw(" [4] Response ")];
    if let ResponseState::Done(r) = &app.response {
        title.push(
            Span::raw(format!(" {} {} ", r.status, r.status_text))
                .bold()
                .black()
                .bg(status_color(r.status)),
        );
        title.push(Span::raw(format!(
            " {} ms · {} ",
            r.elapsed_ms,
            format_size(r.size)
        )));
    }
    let blk = block(app, Focus::Response, Line::from(title));
    let inner = blk.inner(area);
    frame.render_widget(blk, area);
    app.regions.borrow_mut().response = area;

    match &app.response {
        ResponseState::Empty => frame.render_widget(
            Paragraph::new(t!(
                "Press Ctrl+R (or F5) to send the request",
                "Ctrl+R (または F5) でリクエストを送信"
            ))
            .fg(Color::DarkGray)
            .centered(),
            inner,
        ),
        ResponseState::Loading => frame.render_widget(
            Paragraph::new(tf!(
                "{spinner} Sending…",
                "{spinner} 送信中…",
                spinner = SPINNER[app.spinner]
            ))
            .fg(Color::Yellow)
            .centered(),
            inner,
        ),
        ResponseState::Failed(e) => frame.render_widget(
            Paragraph::new(e.as_str())
                .fg(Color::Red)
                .wrap(Wrap { trim: false }),
            inner,
        ),
        ResponseState::Done(r) => {
            let [tab_area, body_area] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
            app.response_height.set(body_area.height);
            let titles: Vec<Line> = app
                .response_tabs()
                .iter()
                .map(|t| match t {
                    ResponseTab::Body => Line::from("Body"),
                    ResponseTab::Headers => Line::from(format!("Headers ({})", r.headers.len())),
                    ResponseTab::Preview if app.preview_zoom != PREVIEW_ZOOM_DEFAULT => {
                        Line::from(format!("Preview ({}%)", app.preview_zoom))
                    }
                    ResponseTab::Preview => Line::from("Preview"),
                })
                .collect();
            let tab_widths: Vec<usize> = titles.iter().map(Line::width).collect();
            app.regions.borrow_mut().response_tabs = tab_rects(tab_area, &tab_widths);
            let tabs = Tabs::new(titles)
                .select(app.response_tab.index())
                .highlight_style(Style::new().fg(Color::Yellow).bold().underlined())
                .divider("│");
            frame.render_widget(tabs, tab_area);

            if app.response_tab == ResponseTab::Preview {
                draw_preview(frame, app, body_area);
                return;
            }
            let Some(view) = app.response_view() else {
                return;
            };
            let style = match app.response_tab {
                ResponseTab::Headers => ViewStyle::HeaderKeys,
                _ => ViewStyle::Plain(Style::new()),
            };
            let region = draw_view(
                frame,
                view,
                body_area,
                app.response_scroll,
                show_cursor(app, Focus::Response),
                selection(app, Focus::Response),
                style,
            );
            app.regions.borrow_mut().response_editor = Some(region);
        }
    }
}

/// Preview タブ。画像そのものは main が kitty graphics protocol で上に重ねる。
fn draw_preview(frame: &mut Frame, app: &App, area: Rect) {
    if let Some(reason) = &app.preview_unavailable {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(tf!(
                    "Preview is unavailable: {reason}",
                    "プレビューを表示できません: {reason}"
                ))
                .fg(Color::Yellow),
                Line::from(t!(
                    "The HTML source is available in the Body tab",
                    "HTML のソースは Body タブで確認できます"
                ))
                .fg(Color::DarkGray),
            ])
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    // 描画済みでも幅が変われば main が描き直すので、領域は常に知らせる
    app.preview_area.set(Some(area));
    let msg = match &app.preview {
        PreviewState::Ready { .. } => return,
        PreviewState::Idle | PreviewState::Rendering => Paragraph::new(tf!(
            "{spinner} Rendering in the browser…",
            "{spinner} ブラウザで描画中…",
            spinner = SPINNER[app.spinner]
        ))
        .fg(Color::Yellow)
        .centered(),
        PreviewState::Failed(e) => Paragraph::new(e.as_str())
            .fg(Color::Red)
            .wrap(Wrap { trim: false }),
    };
    frame.render_widget(msg, area);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [v] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    let [h] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(v);
    h
}

fn draw_help(frame: &mut Frame) {
    // (キー, キー (日本語。同じなら空), 英語の説明, 日本語の説明)
    let rows: &[(&str, &str, &str, &str)] = &[
        (
            "1 / 2 / 3 / 4",
            "",
            "Jump to pane (Collection / URL / Request / Response)",
            "ペインへ移動 (Collection / URL / Request / Response)",
        ),
        (
            "Ctrl+H/J/K/L",
            "",
            "Move between panes (left / down / up / right)",
            "ペイン移動 (左 / 下 / 上 / 右)",
        ),
        (
            "Ctrl+W h/j/k/l/w",
            "",
            "Move between panes (Vim window commands)",
            "ペイン移動 (Vim のウィンドウ操作)",
        ),
        (
            "Shift+Esc / Ctrl+W z",
            "",
            "Zoom the focused pane to full screen / restore",
            "選択中のペインを全画面表示 / 元に戻す",
        ),
        (
            "Ctrl+R / F5",
            "",
            "Send the request (also :send)",
            "リクエスト送信 (:send も可)",
        ),
        (
            ":w / :q / :wq",
            "",
            "Save / quit / save and quit",
            "保存 / 終了 / 保存して終了",
        ),
        (
            "m / M",
            "",
            "(URL) Switch the HTTP method",
            "(URL) メソッド切り替え",
        ),
        (
            "Tab / Shift+Tab",
            "",
            "Switch tabs (Request / Response)",
            "タブ切り替え (Request / Response)",
        ),
        (
            "i / Enter / Ctrl+G",
            "",
            "Edit the text field in $EDITOR (also :edit)",
            "テキスト欄を $EDITOR で編集 (:edit も可)",
        ),
        (
            "y",
            "",
            "(Text field) Copy the whole field to the clipboard",
            "(テキスト欄) 欄の全文をクリップボードにコピー",
        ),
        (
            "j/k / Ctrl+D/U / G",
            "",
            "(Text field / Response) Scroll",
            "(テキスト欄 / Response) スクロール",
        ),
        (
            "hjkl wbe 0 ^ $ gg G",
            "",
            "(cURL / Response) Move the cursor",
            "(cURL / Response) カーソル移動",
        ),
        (
            "v / V → y, y+motion",
            "v / V → y, y+移動",
            "(cURL / Response) Select and copy to the clipboard",
            "(cURL / Response) 選択してクリップボードにコピー",
        ),
        (
            "Preview (Response)",
            "",
            "HTML preview tab (kitty-compatible terminals)",
            "HTML のプレビュー (kitty 対応端末)",
        ),
        (
            "+ / - / 0",
            "",
            "(Preview) Zoom in / zoom out / reset zoom",
            "(Preview) 拡大 / 縮小 / 倍率リセット",
        ),
        (
            "o / dd / yy / p / r",
            "",
            "(Collection) New / delete / yank / paste / rename",
            "(Collection) 新規 / 削除 / ヤンク / 貼付 / 名前変更",
        ),
        (
            "Ctrl+W / A/E/K/U",
            "",
            "(: command / Rename) Line editing",
            "(: コマンド / 名前変更) 1 行の入力編集",
        ),
        (
            "Click / Wheel",
            "クリック / ホイール",
            "Select pane, request, tab / scroll",
            "ペイン・リクエスト・タブの選択 / スクロール",
        ),
        (
            ":config",
            "",
            "Open the config file (keys above are defaults)",
            "キーバインドの設定ファイルを開く (上は既定のキー)",
        ),
        ("q / Ctrl+C", "", "Quit", "終了"),
    ];
    let lang = crate::i18n::current();
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, k_ja, en, ja)| {
            let k = if k_ja.is_empty() {
                k
            } else {
                lang.pick(k, k_ja)
            };
            Line::from(vec![
                // 全角文字を含むキーも右端がそろうよう、表示幅で詰める
                Span::raw(format!(
                    "{}{k}  ",
                    " ".repeat(20usize.saturating_sub(unicode_width::UnicodeWidthStr::width(k)))
                ))
                .fg(Color::Yellow),
                Span::raw(lang.pick(en, ja)),
            ])
        })
        .collect();
    let area = centered(frame.area(), 76, rows.len() as u16 + 2);
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Thick)
                .border_style(Style::new().fg(Color::Cyan))
                .title(t!(
                    " Help (press any key to close) ",
                    " Help (任意のキーで閉じる) "
                )),
        ),
        area,
    );
}

fn draw_rename(frame: &mut Frame, app: &App) {
    let area = centered(frame.area(), 50, 3);
    frame.render_widget(Clear, area);
    let blk = Block::bordered()
        .border_type(BorderType::Thick)
        .border_style(Style::new().fg(Color::Magenta))
        .title(t!(" Request name ", " リクエスト名 "));
    draw_input(frame, &app.rename, blk, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Request, Response};
    use ratatui::{Terminal, backend::TestBackend};

    fn render(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                // 全角文字の後ろのセルは埋め草なので読み飛ばす
                x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_main_panes() {
        let app = App::new(vec![Request {
            name: "Users".into(),
            url: "https://api.example.com/users".into(),
            ..Default::default()
        }]);
        let screen = render(&app);
        for s in [
            "curl_tui",
            "[1] Collection",
            "Users",
            "Method",
            "[2] URL",
            "GET",
            "https://api.example.com/users",
            "[3] Request",
            "Params",
            "Headers",
            "Body",
            "cURL",
            "[4] Response",
        ] {
            assert!(screen.contains(s), "missing {s:?}\n{screen}");
        }
    }

    #[test]
    fn zoom_shows_only_focused_pane() {
        let mut app = App::new(vec![]);
        assert!(
            render(&app)
                .lines()
                .last()
                .unwrap()
                .contains("Shift+Esc Zoom")
        );
        app.zoomed = true;
        app.focus = Focus::Response;
        let screen = render(&app);
        assert!(screen.contains("ZOOM"));
        assert!(screen.lines().last().unwrap().contains("Shift+Esc Unzoom"));
        assert!(screen.contains("Response"));
        for hidden in ["Collection", "Method", "Request "] {
            assert!(!screen.contains(hidden), "{hidden} が表示されている");
        }
        // ペインは画面の幅いっぱいに広がる
        let top = screen.lines().nth(1).unwrap();
        assert!(top.chars().filter(|c| *c == '━').count() > 100);

        for focus in [Focus::Collection, Focus::Url, Focus::Request] {
            app.focus = focus;
            render(&app);
        }
    }

    #[test]
    fn renders_response_status_and_body() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(Response {
            status: 201,
            status_text: "Created".into(),
            elapsed_ms: 42,
            headers: vec![("x-custom".into(), "yes".into())],
            body: "{\n  \"id\": 7\n}".into(),
            size: 2048,
            ..Default::default()
        }));
        let screen = render(&app);
        assert!(screen.contains("201 Created"));
        assert!(screen.contains("42 ms"));
        assert!(screen.contains("2.0 KB"));
        assert!(screen.contains("\"id\": 7"));
        assert!(screen.contains("Headers (1)"));
    }

    #[test]
    fn renders_error_and_curl_tab() {
        let mut app = App::new(vec![]);
        app.request_tab = RequestTab::Curl;
        app.set_response(Err("Connection error: refused".into()));
        let screen = render(&app);
        assert!(screen.contains("Connection error"));
        assert!(screen.contains("curl"));
        assert!(screen.contains("'https://httpbin.org/get'"));
    }

    #[test]
    fn renders_help_and_rename_popups() {
        let mut app = App::new(vec![]);
        app.mode = Mode::Help;
        assert!(render(&app).contains("Help"));
        app.mode = Mode::Rename;
        assert!(render(&app).contains("Request name"));
    }

    #[test]
    fn renders_command_line_and_pending_keys() {
        let mut app = App::new(vec![]);
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('g'),
        ));
        let screen = render(&app);
        assert!(screen.lines().next().unwrap().trim_end().ends_with('g'));
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Esc,
        ));
        for c in ":wq".chars() {
            app.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Char(c),
            ));
        }
        let screen = render(&app);
        assert!(screen.contains("COMMAND"));
        assert!(screen.lines().last().unwrap().starts_with(":wq"));
    }

    #[test]
    fn preview_tab_shows_status_and_reports_area() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(Response {
            status: 200,
            headers: vec![("content-type".into(), "text/html".into())],
            body: "<html></html>".into(),
            ..Default::default()
        }));
        let screen = render(&app);
        assert!(screen.contains("Preview"));
        assert_eq!(app.preview_area.get(), None);

        app.focus = Focus::Response;
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::BackTab,
        ));
        assert!(render(&app).contains("Rendering in the browser"));
        assert!(app.preview_area.get().is_some());

        // ヘルプ表示中は画像を出さない
        app.mode = Mode::Help;
        render(&app);
        assert_eq!(app.preview_area.get(), None);
        app.mode = Mode::Normal;

        app.preview_unavailable = Some("未対応".into());
        let screen = render(&app);
        assert!(screen.contains("Preview is unavailable: 未対応"));
        assert_eq!(app.preview_area.get(), None);
    }

    #[test]
    fn json_response_has_no_preview_tab() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(Response {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: "{}".into(),
            ..Default::default()
        }));
        assert!(!render(&app).contains("Preview"));
    }

    fn click(app: &mut App, x: u16, y: u16) {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
    }

    /// 画面上で `needle` が始まるセルの位置 (ASCII のみの行を想定)。
    fn find(screen: &str, needle: &str) -> (u16, u16) {
        for (y, line) in screen.lines().enumerate() {
            if let Some(i) = line.find(needle) {
                return (line[..i].chars().count() as u16, y as u16);
            }
        }
        panic!("{needle:?} not found\n{screen}");
    }

    fn two_requests() -> App {
        App::new(vec![
            Request {
                name: "First".into(),
                url: "http://one.example/path".into(),
                body: "line0\nline1\nline2".into(),
                ..Default::default()
            },
            Request {
                name: "Second".into(),
                url: "http://two.example".into(),
                ..Default::default()
            },
        ])
    }

    #[test]
    fn click_selects_collection_item() {
        let mut app = two_requests();
        let screen = render(&app);
        let (x, y) = find(&screen, "Second");
        click(&mut app, x, y);
        assert_eq!(app.focus, Focus::Collection);
        assert_eq!(app.selected, 1);
        assert_eq!(app.url.text(), "http://two.example");
        // 項目のない行をクリックしても選択は変わらない
        render(&app);
        click(&mut app, x, y + 5);
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn click_selects_pane_and_tab() {
        let mut app = two_requests();
        let screen = render(&app);
        let (x, y) = find(&screen, "Body");
        click(&mut app, x + 1, y);
        assert_eq!(app.focus, Focus::Request);
        assert_eq!(app.request_tab, RequestTab::Body);
        let (x, y) = find(&render(&app), "cURL");
        click(&mut app, x, y);
        assert_eq!(app.request_tab, RequestTab::Curl);
        let (x, y) = find(&render(&app), "Method");
        click(&mut app, x, y + 1);
        assert_eq!(app.focus, Focus::Url);

        app.set_response(Ok(Response {
            status: 200,
            headers: vec![("x-a".into(), "1".into())],
            body: "hello".into(),
            ..Default::default()
        }));
        let (x, y) = find(&render(&app), "Headers (1)");
        click(&mut app, x, y);
        assert_eq!(app.focus, Focus::Response);
        assert_eq!(app.response_tab, ResponseTab::Headers);
        let (x, y) = find(&render(&app), "x-a");
        click(&mut app, x, y);
        assert_eq!(app.response_tab, ResponseTab::Headers);
    }

    #[test]
    fn click_focuses_text_fields_and_wheel_scrolls_body() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let lines: Vec<String> = (0..30).map(|i| format!("line{i}")).collect();
        let mut app = App::new(vec![Request {
            name: "Long".into(),
            url: "http://one.example/path".into(),
            body: lines.join("\n"),
            ..Default::default()
        }]);
        app.request_tab = RequestTab::Body;
        let screen = render(&app);
        let (x, y) = find(&screen, "line1");
        click(&mut app, x, y);
        assert_eq!(app.focus, Focus::Request);
        // テキスト欄のクリックはペインを選ぶだけでカーソルは動かさない
        assert_eq!(app.body.cursor(), (0, 0));

        // Request 欄の上でホイールすると field_scroll が動く
        app.focus = Focus::Url;
        let area = app.regions.borrow().request;
        let wheel = |kind| MouseEvent {
            kind,
            column: area.x + 2,
            row: area.y + 3,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.field_scroll.get(), 3);
        let scrolled = render(&app);
        assert!(!scrolled.contains("line0"));
        assert!(scrolled.contains("line3"));
        app.handle_mouse(wheel(MouseEventKind::ScrollUp));
        assert_eq!(app.field_scroll.get(), 0);
    }

    #[test]
    fn click_closes_help_and_wheel_scrolls_response() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let mut app = two_requests();
        app.mode = Mode::Help;
        render(&app);
        click(&mut app, 1, 3);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.focus, Focus::Url);

        app.set_response(Ok(Response {
            status: 200,
            body: "a\nb\nc\nd\ne\nf".into(),
            ..Default::default()
        }));
        render(&app);
        let area = app.regions.borrow().response;
        let wheel = |kind, row| MouseEvent {
            kind,
            column: area.x + 2,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(wheel(MouseEventKind::ScrollDown, area.y + 3));
        assert_eq!(app.response_scroll, 3);
        app.handle_mouse(wheel(MouseEventKind::ScrollDown, area.y + 3));
        assert_eq!(app.response_scroll, 5);
        app.handle_mouse(wheel(MouseEventKind::ScrollUp, area.y + 3));
        assert_eq!(app.response_scroll, 2);
        // Response の外では何もしない
        app.handle_mouse(wheel(MouseEventKind::ScrollUp, 2));
        assert_eq!(app.response_scroll, 2);
        assert_eq!(app.focus, Focus::Url);
    }

    #[test]
    fn small_terminal_does_not_panic() {
        let app = App::new(vec![]);
        let mut terminal = Terminal::new(TestBackend::new(20, 5)).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
    }

    #[test]
    fn visual_selection_is_highlighted_and_cursor_shown_in_response() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(Response {
            status: 200,
            body: "hello world\nsecond".into(),
            ..Default::default()
        }));
        app.focus = Focus::Response;
        for c in "wve".chars() {
            app.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Char(c),
            ));
        }
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        let screen = render(&app);
        assert!(screen.contains("VISUAL"));
        let (x, y) = find(&screen, "hello world");
        let reversed = |dx: u16| {
            terminal.backend().buffer()[(x + dx, y)]
                .modifier
                .contains(Modifier::REVERSED)
        };
        assert!(!reversed(5));
        assert!(reversed(6) && reversed(10));
        assert!(!reversed(11));
        // カーソルは選択の終端 (world の d)
        let pos = terminal.get_cursor_position().unwrap();
        assert_eq!((pos.x, pos.y), (x + 10, y));
    }

    #[test]
    fn click_places_cursor_in_wrapped_read_only_views() {
        let mut app = App::new(vec![]);
        let long = "x".repeat(200);
        app.set_response(Ok(Response {
            status: 200,
            body: format!("{long}\nshort"),
            ..Default::default()
        }));
        let screen = render(&app);
        let region = app.regions.borrow().response_editor.unwrap();
        assert!(region.wrap);
        let width = region.area.width as usize;
        // 長い行は折り返され、その下に次の行が続く
        let (_, y) = find(&screen, "short");
        assert_eq!(
            y as usize,
            region.area.y as usize + 200usize.div_ceil(width)
        );
        click(&mut app, region.area.x + 3, region.area.y + 1);
        assert_eq!(app.focus, Focus::Response);
        assert_eq!(app.response_body_view.cursor(), (0, width + 3));
        render(&app);
        click(&mut app, region.area.x + 2, y);
        assert_eq!(app.response_body_view.cursor(), (1, 2));

        // cURL タブでもクリックした位置にカーソルが移る
        app.request_tab = RequestTab::Curl;
        let (x, y) = find(&render(&app), "'https://httpbin.org/get'");
        click(&mut app, x + 1, y);
        assert_eq!(app.focus, Focus::Request);
        let (row, col) = app.curl_view.cursor();
        assert_eq!(app.curl_view.lines()[row].chars().nth(col), Some('h'));
    }

    fn render_size(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn field_wraps_long_lines_and_scrolls_by_visual_rows() {
        let long_body = format!("{{\"data\":\"{}\",\"tail_marker\":true}}", "a".repeat(100));
        let mut app = App::new(vec![Request {
            url: "http://example.com".into(),
            body: long_body,
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        // 幅 60・高さ 25 (Request 本文幅 30・高さ 6) でも 1 行の長い JSON が折り返されて末尾まで見える
        let screen = render_size(&app, 60, 25);
        assert!(screen.contains("{\"data\":\"a"), "{screen}");
        assert!(screen.contains(":true}"), "{screen}");

        // 折り返し後の行数が表示高さを超える場合は G で末尾までスクロールできる
        let very_long = format!("HEAD_{}_TAIL", "x".repeat(600));
        app.apply_external_edit(crate::app::TextField::Body, &very_long);
        let top_screen = render_size(&app, 60, 20);
        assert!(top_screen.contains("HEAD_"), "{top_screen}");
        assert!(!top_screen.contains("_TAIL"), "{top_screen}");

        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('G'),
        ));
        assert!(app.field_scroll.get() > 0);
        let bottom_screen = render_size(&app, 60, 20);
        assert!(!bottom_screen.contains("HEAD_"), "{bottom_screen}");
        assert!(bottom_screen.contains("_TAIL"), "{bottom_screen}");
    }

    #[test]
    fn field_scroll_clamps_when_viewport_grows() {
        let lines: Vec<String> = (1..=30).map(|i| format!("row-{i:02}")).collect();
        let mut app = App::new(vec![Request {
            url: "http://example.com".into(),
            body: lines.join("\n"),
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;

        // 狭い画面で G を押して末尾までスクロールする
        render_size(&app, 80, 25);
        let small_h = app.field_height.get();
        assert!(small_h < 15, "small_h={small_h}");
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('G'),
        ));
        assert_eq!(app.field_scroll.get(), 30 - small_h);

        // 中くらいの高さに広げると余白が出ないように丸められ、直後の k も 1 行ずつ戻る
        render_size(&app, 80, 50);
        let mid_h = app.field_height.get();
        assert!(mid_h > small_h && mid_h < 30, "mid_h={mid_h}");
        assert_eq!(app.field_scroll.get(), 30 - mid_h);
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('k'),
        ));
        assert_eq!(app.field_scroll.get(), 30 - mid_h - 1);

        // 全行が収まる高さまで広げると field_scroll は 0 に丸められ、先頭から末尾まで表示される
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('G'),
        ));
        let large = render_size(&app, 80, 90);
        assert_eq!(app.field_scroll.get(), 0);
        assert!(large.contains("row-01"), "{large}");
        assert!(large.contains("row-30"), "{large}");
    }
}
