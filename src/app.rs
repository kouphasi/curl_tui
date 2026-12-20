//! アプリケーション状態とキー入力処理。
//!
//! I/O を持たない純粋な状態機械にしておき、テストしやすくしている。
//! 実際の送信や保存は [`Action`] として呼び出し側 (main) に返す。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::Instant;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use crate::curl;
use crate::editor::TextEditor;
use crate::keymap::{Command, ContextSet, Ctx, KeyStroke, Keymap, Lookup};
use crate::model::{self, HttpMethod, Request, Response};
use crate::validate::{self, Diagnostic, Severity};
use crate::vimrc::{MapMode, Vimrc};
use crate::{t, tf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Collection,
    Url,
    Request,
    Response,
}

impl Focus {
    const ORDER: [Focus; 4] = [
        Focus::Collection,
        Focus::Url,
        Focus::Request,
        Focus::Response,
    ];

    fn next(self) -> Self {
        let i = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(i + 1) % Self::ORDER.len()]
    }

    fn prev(self) -> Self {
        let i = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(i + Self::ORDER.len() - 1) % Self::ORDER.len()]
    }

    /// 右側の列 (URL / Request / Response) で 1 つ下のペイン。
    fn below(self) -> Option<Self> {
        match self {
            Focus::Url => Some(Focus::Request),
            Focus::Request => Some(Focus::Response),
            _ => None,
        }
    }

    fn above(self) -> Option<Self> {
        match self {
            Focus::Request => Some(Focus::Url),
            Focus::Response => Some(Focus::Request),
            _ => None,
        }
    }
}

/// Vim のオペレータ (読み取り専用ビューのヤンクのみ)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    Yank,
}

/// カーソル移動。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordForward,
    WordBackward,
    WordEnd,
    LineStart,
    FirstNonBlank,
    LineEnd,
    Top,
    Bottom,
}

impl Motion {
    fn linewise(self) -> bool {
        matches!(
            self,
            Motion::Up | Motion::Down | Motion::Top | Motion::Bottom
        )
    }

    /// 移動先の文字も範囲に含むか (e, $)。
    fn inclusive(self) -> bool {
        matches!(self, Motion::WordEnd | Motion::LineEnd)
    }
}

/// ヤンクしたテキスト。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Register {
    pub text: String,
    pub linewise: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestTab {
    Params,
    Headers,
    Body,
    Curl,
}

impl RequestTab {
    pub const ALL: [RequestTab; 4] = [
        RequestTab::Params,
        RequestTab::Headers,
        RequestTab::Body,
        RequestTab::Curl,
    ];

    pub fn title(self) -> &'static str {
        match self {
            RequestTab::Params => "Params",
            RequestTab::Headers => "Headers",
            RequestTab::Body => "Body",
            RequestTab::Curl => "cURL",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    fn cycle(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        Self::ALL[((self.index() as isize + delta).rem_euclid(len)) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseTab {
    Body,
    Headers,
    /// HTML をブラウザで描画した画像 (HTML のレスポンスのときだけ選べる)
    Preview,
}

impl ResponseTab {
    pub fn index(self) -> usize {
        match self {
            ResponseTab::Body => 0,
            ResponseTab::Headers => 1,
            ResponseTab::Preview => 2,
        }
    }
}

/// プレビューの表示倍率 (%) の既定値・範囲・`+` / `-` での増減幅。
pub const PREVIEW_ZOOM_DEFAULT: u16 = 100;
pub const PREVIEW_ZOOM_MIN: u16 = 25;
pub const PREVIEW_ZOOM_MAX: u16 = 400;
pub const PREVIEW_ZOOM_STEP: u16 = 25;

/// HTML プレビューの描画状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewState {
    /// まだ描画していない (Preview タブを開くと描画を始める)
    Idle,
    Rendering,
    /// 描画済み。`cols` は描画した幅 (セル数)、`rows` は画像の高さ (セル数)
    Ready {
        cols: u16,
        rows: u16,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// 文字を選択中 (Vim の Visual モード)。`y` でクリップボードにコピーする
    Visual,
    /// `:` コマンドライン入力中
    Command,
    /// リクエスト名の変更中
    Rename,
    /// ヘルプ表示中
    Help,
}

/// 外部エディタ ($EDITOR) で編集できるテキスト欄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    Url,
    Params,
    Headers,
    Body,
}

impl TextField {
    pub fn name(self) -> &'static str {
        match self {
            TextField::Url => "URL",
            TextField::Params => "Params",
            TextField::Headers => "Headers",
            TextField::Body => "Body",
        }
    }

    fn index(self) -> usize {
        match self {
            TextField::Url => 0,
            TextField::Params => 1,
            TextField::Headers => 2,
            TextField::Body => 3,
        }
    }
}

/// main ループに実行してほしい副作用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    Send(Request),
    Save(Vec<Request>),
    /// `:wq` 保存してから終了
    SaveAndQuit(Vec<Request>),
    /// 設定ファイルをエディタで開き、閉じたら読み直す
    EditConfig,
    /// vimrc ファイルをエディタで開き、閉じたら読み直す
    EditVimrc,
    /// テキストをクリップボードにコピーする
    Copy(String),
    /// テキスト欄の内容を外部エディタ ($EDITOR) で開き、閉じたら
    /// [`App::apply_external_edit`] で書き戻す
    EditText {
        field: TextField,
        text: String,
        /// カーソルのある行 (1 始まり)。対応しているエディタではこの行から開く
        line: usize,
    },
}

/// Visual モードの選択状態 (選択を始めた位置と、行単位かどうか)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Visual {
    pub anchor: (usize, usize),
    pub linewise: bool,
}

/// 選択範囲。`start` から `end` まで (`end` の文字も含む)。位置は (行, 文字単位の列)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub linewise: bool,
}

impl Selection {
    pub fn contains(&self, row: usize, col: usize) -> bool {
        if row < self.start.0 || row > self.end.0 {
            return false;
        }
        self.linewise || ((row, col) >= self.start && (row, col) <= self.end)
    }
}

/// 読み取り専用のテキスト (カーソル移動と選択・コピーだけできる)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewId {
    Curl,
    ResponseBody,
    ResponseHeaders,
}

/// 直近の送信結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseState {
    Empty,
    Loading,
    Done(Response),
    Failed(String),
}

/// 読み取り専用ビューの表示領域とスクロール量 (クリック位置をカーソル位置に変換するのに使う)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EditorRegion {
    pub area: Rect,
    pub scroll_y: u16,
    /// 折り返して表示しているか (読み取り専用ビュー)。`scroll_y` は折り返し後の行数
    pub wrap: bool,
}

/// 直近の描画での各ペインの位置。マウスのクリック先を判定するために ui が記録する。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Regions {
    pub collection: Rect,
    /// Collection の一覧部分 (枠の内側) と、先頭に表示している項目の番号
    pub collection_list: Rect,
    pub collection_offset: usize,
    /// Method と URL を合わせた領域
    pub url: Rect,
    pub request: Rect,
    pub request_tabs: Vec<Rect>,
    /// cURL タブの本文部分 (読み取り専用ビュー)
    pub request_editor: Option<EditorRegion>,
    pub response: Rect,
    pub response_tabs: Vec<Rect>,
    /// Response の Body / Headers タブの本文部分
    pub response_editor: Option<EditorRegion>,
}

/// マウスホイール 1 目盛りでスクロールする行数。
const WHEEL_LINES: i32 = 3;

pub const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub struct App {
    pub collection: Vec<Request>,
    pub selected: usize,
    pub method: HttpMethod,
    pub url: TextEditor,
    pub params: TextEditor,
    /// 前回同期した時点の URL / Params テキスト (どちらが編集されたかを判定する)
    last_synced_url: String,
    last_synced_params: String,
    pub headers: TextEditor,
    pub body: TextEditor,
    /// Request ペインのテキスト欄 (Params / Headers / Body) の縦スクロール位置 (折り返し後の行数)
    pub field_scroll: Cell<u16>,
    /// 直近の描画での Request テキスト欄の表示幅 (折り返し計算に使う。0 なら折り返さない)
    pub field_width: Cell<u16>,
    /// 直近の描画での Request テキスト欄の表示高さ (Ctrl+D などのページ送りに使う)
    pub field_height: Cell<u16>,
    /// 各テキスト欄で検出された書式エラー / 警告の行番号 (0 始まり)。
    /// スクロールしても保持し、その欄の編集が反映されたときに消す
    problem_lines: [Option<usize>; 4],
    pub rename: TextEditor,
    /// cURL タブの表示内容 (読み取り専用)。キー入力のたびにリクエストから作り直す
    pub curl_view: TextEditor,
    /// `curl_view` の元になった curl コマンド
    curl_text: String,
    pub curl_scroll: u16,
    /// Response の Body / Headers タブの表示内容 (読み取り専用)
    pub response_body_view: TextEditor,
    pub response_headers_view: TextEditor,
    pub focus: Focus,
    /// フォーカス中のペインを全画面表示しているか (Shift+Esc / Ctrl+W z で切り替え)
    pub zoomed: bool,
    pub mode: Mode,
    pub request_tab: RequestTab,
    pub response_tab: ResponseTab,
    pub response: ResponseState,
    pub response_scroll: u16,
    /// 直近の描画でのレスポンス表示領域の高さ (Ctrl+D などのページ送りに使う)
    pub response_height: Cell<u16>,
    pub preview: PreviewState,
    /// レスポンスごとに増える番号。古いレスポンスの描画結果を捨てるのに使う
    pub preview_generation: u64,
    /// プレビューの表示倍率 (%)。100 で端末の文字と同程度の大きさ
    pub preview_zoom: u16,
    /// プレビューが使えない理由 (端末やブラウザが未対応)。main が起動時に設定する
    pub preview_unavailable: Option<String>,
    /// 直近の描画で Preview タブを表示した領域 (ポップアップ表示中などは None)
    pub preview_area: Cell<Option<Rect>>,
    /// 直近の描画での各ペインの位置 (マウス操作用)
    pub regions: RefCell<Regions>,
    pub spinner: usize,
    pub status: String,
    pub keymap: Keymap,
    /// 入力途中のキー列 (`g` / `Ctrl+W` など、続きのキーを待っている)
    keys: Vec<KeyStroke>,
    /// モーション待ちのオペレータと、それを呼び出したキーの表示
    operator: Option<(Operator, String)>,
    pub command: TextEditor,
    /// テキスト欄でヤンクした内容
    pub register: Register,
    /// Collection でヤンク (yy / dd) したリクエスト
    pub request_register: Option<Request>,
    /// Visual モードの選択状態 (`mode` が Visual のときだけ意味を持つ)
    pub visual: Visual,
    /// 今回のキー入力でクリップボードにコピーするテキスト
    clipboard: Option<String>,
    /// Collection から Ctrl+L で戻る先
    last_right_focus: Focus,
    /// 設定ファイルの "vimrc" (キー → キーのマッピング)
    vimrc: Vimrc,
    /// まだ処理していないキー (Vim の typeahead)。マッピングの続きを待っているか、
    /// マッピングを展開した結果のキー
    typeahead: VecDeque<Queued>,
    /// マッピングの続きのキーを待ち始めた時刻 (待っていないときは None)
    waiting_since: Option<Instant>,
    /// 検査でエラーが出て送信を止めたときの入力内容。同じ内容でもう一度送信すると、そのまま送る
    send_anyway: Option<Draft>,
    /// 送信時に出た警告。レスポンスが届いたらステータスに添える
    send_warning: Option<String>,
}

/// 送信前の入力内容 (メソッドと各欄のテキスト)。`Request` に変換すると消える行
/// (キーが空の Params など) の変更も見分けられるよう、テキストのまま比べる。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Draft(HttpMethod, [String; 4]);

/// typeahead の 1 キー。
#[derive(Debug, Clone, Copy)]
struct Queued {
    event: KeyEvent,
    /// マッピングを適用してよいか (noremap の展開結果は false)
    remap: bool,
}

/// マッピングの展開を繰り返せる回数 (Vim の maxmapdepth)。
const MAX_MAP_DEPTH: usize = 1000;

impl App {
    pub fn new(mut collection: Vec<Request>) -> Self {
        if collection.is_empty() {
            collection.push(Request::default());
        }
        let mut app = Self {
            collection,
            selected: 0,
            method: HttpMethod::Get,
            url: TextEditor::single_line(""),
            params: TextEditor::multi_line(""),
            last_synced_url: String::new(),
            last_synced_params: String::new(),
            headers: TextEditor::multi_line(""),
            body: TextEditor::multi_line(""),
            field_scroll: Cell::new(0),
            field_width: Cell::new(0),
            field_height: Cell::new(0),
            problem_lines: [None; 4],
            rename: TextEditor::single_line(""),
            curl_view: TextEditor::multi_line(""),
            curl_text: String::new(),
            curl_scroll: 0,
            response_body_view: TextEditor::multi_line(""),
            response_headers_view: TextEditor::multi_line(""),
            focus: Focus::Url,
            zoomed: false,
            mode: Mode::Normal,
            request_tab: RequestTab::Params,
            response_tab: ResponseTab::Body,
            response: ResponseState::Empty,
            response_scroll: 0,
            response_height: Cell::new(0),
            preview: PreviewState::Idle,
            preview_generation: 0,
            preview_zoom: PREVIEW_ZOOM_DEFAULT,
            preview_unavailable: None,
            preview_area: Cell::new(None),
            regions: RefCell::new(Regions::default()),
            spinner: 0,
            status: t!(
                "? for help / Ctrl+R to send / 1-4 or Ctrl+H/J/K/L to move panes",
                "? でヘルプ / Ctrl+R で送信 / 1-4・Ctrl+H/J/K/L でペイン移動"
            )
            .to_string(),
            keymap: Keymap::default(),
            keys: Vec::new(),
            operator: None,
            command: TextEditor::single_line(""),
            register: Register::default(),
            request_register: None,
            visual: Visual::default(),
            clipboard: None,
            last_right_focus: Focus::Url,
            vimrc: Vimrc::default(),
            typeahead: VecDeque::new(),
            waiting_since: None,
            send_anyway: None,
            send_warning: None,
        };
        app.load_selected();
        app.sync_curl_view();
        app
    }

    /// エディタの内容から現在のリクエストを組み立てる。
    pub fn current_request(&self) -> Request {
        Request {
            name: self.collection[self.selected].name.clone(),
            method: self.method,
            url: model::strip_url_query(self.url.text().trim()),
            params: model::parse_params(&self.params.text()),
            headers: model::parse_headers(&self.headers.text()),
            body: self.body.text(),
        }
    }

    /// URL 欄と Params 欄のクエリパラメータを双方向に同期する。
    fn sync_url_params(&mut self) {
        let url_now = self.url.text();
        let params_now = self.params.text();
        let url_changed = url_now != self.last_synced_url;
        let params_changed = params_now != self.last_synced_params;

        if url_changed && !params_changed {
            let (_, query, _) = model::split_url_query(&url_now);
            if let Some(new_params) = model::merge_query_into_params_text(&params_now, query) {
                self.params.set_text(&new_params);
                self.params.set_cursor(0, 0);
                self.problem_lines[TextField::Params.index()] = None;
            }
        } else if params_changed && !url_changed {
            let before_enabled: Vec<_> = model::parse_params(&self.last_synced_params)
                .into_iter()
                .filter(|p| p.enabled)
                .collect();
            let parsed = model::parse_params(&params_now);
            let after_enabled: Vec<_> = parsed.iter().filter(|p| p.enabled).cloned().collect();
            if before_enabled != after_enabled {
                let new_url = model::compose_url(&url_now, &parsed);
                if new_url != url_now {
                    self.url.set_text(&new_url);
                    self.url.set_cursor(0, 0);
                }
            }
        }

        self.last_synced_url = self.url.text();
        self.last_synced_params = self.params.text();
    }

    /// エディタの内容をコレクションに書き戻す。
    pub fn commit(&mut self) {
        self.sync_url_params();
        let req = self.current_request();
        self.collection[self.selected] = req;
    }

    fn load_selected(&mut self) {
        let req = self.collection[self.selected].clone();
        self.method = req.method;
        let (base, url_query, fragment) = model::split_url_query(&req.url);
        let mut merged_params = url_query.map(model::parse_query).unwrap_or_default();
        merged_params.extend(req.params);
        let composed_url = model::compose_url(&format!("{base}{fragment}"), &merged_params);
        self.url.set_text(&composed_url);
        self.params.set_text(&model::params_to_text(&merged_params));
        self.headers.set_text(&model::headers_to_text(&req.headers));
        self.body.set_text(&req.body);
        for ed in [
            &mut self.url,
            &mut self.params,
            &mut self.headers,
            &mut self.body,
        ] {
            ed.set_cursor(0, 0);
        }
        self.field_scroll.set(0);
        self.problem_lines = [None; 4];
        self.last_synced_url = self.url.text();
        self.last_synced_params = self.params.text();
    }

    fn select(&mut self, index: usize) {
        if index == self.selected || index >= self.collection.len() {
            return;
        }
        self.commit();
        self.selected = index;
        self.load_selected();
        if self.response != ResponseState::Loading {
            self.response = ResponseState::Empty;
            self.reset_preview();
        }
        self.response_scroll = 0;
    }

    /// Request ペインで表示中のテキスト欄 (cURL タブでは None)。
    fn request_field(&self) -> Option<&TextEditor> {
        match self.request_tab {
            RequestTab::Params => Some(&self.params),
            RequestTab::Headers => Some(&self.headers),
            RequestTab::Body => Some(&self.body),
            RequestTab::Curl => None,
        }
    }

    fn set_request_tab(&mut self, tab: RequestTab) {
        if self.request_tab != tab {
            self.request_tab = tab;
            self.field_scroll.set(0);
        }
    }

    /// Response で表示中の読み取り専用ビュー (レスポンスが無いときや Preview タブでは None)。
    fn response_view_id(&self) -> Option<ViewId> {
        if !matches!(self.response, ResponseState::Done(_)) {
            return None;
        }
        match self.response_tab {
            ResponseTab::Body => Some(ViewId::ResponseBody),
            ResponseTab::Headers => Some(ViewId::ResponseHeaders),
            ResponseTab::Preview => None,
        }
    }

    /// フォーカス中の読み取り専用ビュー。
    fn focused_view(&self) -> Option<ViewId> {
        match self.focus {
            Focus::Request if self.request_tab == RequestTab::Curl => Some(ViewId::Curl),
            Focus::Response => self.response_view_id(),
            _ => None,
        }
    }

    fn view(&self, id: ViewId) -> &TextEditor {
        match id {
            ViewId::Curl => &self.curl_view,
            ViewId::ResponseBody => &self.response_body_view,
            ViewId::ResponseHeaders => &self.response_headers_view,
        }
    }

    /// ビューと、そのスクロール位置 (折り返し後の行数)。
    fn view_mut(&mut self, id: ViewId) -> (&mut TextEditor, &mut u16) {
        match id {
            ViewId::Curl => (&mut self.curl_view, &mut self.curl_scroll),
            ViewId::ResponseBody => (&mut self.response_body_view, &mut self.response_scroll),
            ViewId::ResponseHeaders => (&mut self.response_headers_view, &mut self.response_scroll),
        }
    }

    /// Response で表示中のテキスト (描画用)。
    pub fn response_view(&self) -> Option<&TextEditor> {
        self.response_view_id().map(|id| self.view(id))
    }

    /// カーソルを置けるテキスト (読み取り専用ビューのみ)。
    fn active_text(&mut self) -> Option<&mut TextEditor> {
        self.focused_view().map(|id| self.view_mut(id).0)
    }

    fn active_text_ref(&self) -> Option<&TextEditor> {
        self.focused_view().map(|id| self.view(id))
    }

    /// Visual モードで選択中の範囲。
    pub fn selection(&self) -> Option<Selection> {
        if self.mode != Mode::Visual {
            return None;
        }
        let text = self.active_text_ref()?;
        let cursor = text.cursor();
        // タブの切り替えなどで別のテキストになっていても範囲外を指さないようにする
        let row = self.visual.anchor.0.min(text.line_count() - 1);
        let anchor = (row, self.visual.anchor.1.min(text.line_len(row)));
        Some(Selection {
            start: anchor.min(cursor),
            end: anchor.max(cursor),
            linewise: self.visual.linewise,
        })
    }

    /// cURL タブの内容を現在のリクエストに合わせる。
    fn sync_curl_view(&mut self) {
        let text = curl::to_curl(&self.current_request());
        if text == self.curl_text {
            return;
        }
        self.curl_view.set_text(&text);
        self.curl_view.set_cursor(0, 0);
        self.curl_text = text;
        self.curl_scroll = 0;
        if self.mode == Mode::Visual && self.focused_view() == Some(ViewId::Curl) {
            self.mode = Mode::Normal;
        }
    }

    /// 直近の描画でのビューの (幅, 高さ)。まだ描画していなければ幅 0 (折り返さない)。
    fn view_size(&self, id: ViewId) -> (usize, usize) {
        let regions = self.regions.borrow();
        let region = match id {
            ViewId::Curl => regions.request_editor,
            ViewId::ResponseBody | ViewId::ResponseHeaders => regions.response_editor,
        };
        let (width, height) = region
            .filter(|r| r.wrap)
            .map(|r| (r.area.width as usize, r.area.height as usize))
            .unwrap_or((0, 0));
        let height = if height == 0 && id != ViewId::Curl {
            self.response_height.get() as usize
        } else {
            height
        };
        (width, height.max(1))
    }

    /// フォーカス中のビューを、カーソルが見える位置までスクロールする。
    fn follow_cursor(&mut self) {
        let Some(id) = self.focused_view() else {
            return;
        };
        let (width, height) = self.view_size(id);
        let (ed, scroll) = self.view_mut(id);
        let row = ed.cursor_visual_row(width);
        let top = *scroll as usize;
        let top = if row < top {
            row
        } else if row >= top + height {
            row + 1 - height
        } else {
            top
        };
        *scroll = top.min(u16::MAX as usize) as u16;
    }

    /// ビューをスクロールする。カーソルが画面外に出るなら画面内に引き戻す (Vim と同じ)。
    fn scroll_view(&mut self, id: ViewId, delta: i32) {
        let (width, height) = self.view_size(id);
        let (ed, scroll) = self.view_mut(id);
        let max = ed
            .visual_rows(width)
            .saturating_sub(1)
            .min(u16::MAX as usize) as i32;
        let top = (*scroll as i32 + delta).clamp(0, max) as usize;
        *scroll = top as u16;
        let row = ed.cursor_visual_row(width);
        let target = if row < top {
            top
        } else if row >= top + height {
            top + height - 1
        } else {
            return;
        };
        let (row, col) = ed.pos_at_visual(target, ed.cursor_visual_col(width), width);
        ed.set_cursor(row, col);
        ed.clamp_normal();
    }

    pub fn is_loading(&self) -> bool {
        self.response == ResponseState::Loading
    }

    /// スピナーを回す必要があるか。
    pub fn is_busy(&self) -> bool {
        self.is_loading() || self.preview == PreviewState::Rendering
    }

    /// 表示中のレスポンスが HTML か。
    pub fn response_is_html(&self) -> bool {
        matches!(&self.response, ResponseState::Done(r) if r.is_html())
    }

    /// 選択できるレスポンスタブ (Preview は HTML のときだけ)。
    pub fn response_tabs(&self) -> &'static [ResponseTab] {
        if self.response_is_html() {
            &[
                ResponseTab::Body,
                ResponseTab::Headers,
                ResponseTab::Preview,
            ]
        } else {
            &[ResponseTab::Body, ResponseTab::Headers]
        }
    }

    fn set_response_tab(&mut self, tab: ResponseTab) {
        if self.response_tabs().contains(&tab) {
            self.response_tab = tab;
            self.response_scroll = 0;
            self.follow_cursor();
        }
    }

    pub fn tick(&mut self) {
        self.spinner = (self.spinner + 1) % SPINNER.len();
    }

    /// 送信結果を反映する。
    pub fn set_response(&mut self, result: Result<Response, String>) {
        // 選択中のテキストが置き換わるので Visual モードは抜ける
        if self.mode == Mode::Visual && self.focus == Focus::Response {
            self.mode = Mode::Normal;
        }
        self.response_scroll = 0;
        self.reset_preview();
        let (body, headers) = match &result {
            Ok(r) => (
                r.body.as_str(),
                r.headers
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(_) => ("", String::new()),
        };
        self.response_body_view.set_text(body);
        self.response_body_view.set_cursor(0, 0);
        self.response_headers_view.set_text(&headers);
        self.response_headers_view.set_cursor(0, 0);
        match result {
            Ok(r) => {
                self.status = format!("{} {} ({} ms)", r.status, r.status_text, r.elapsed_ms);
                if let Some(w) = self.send_warning.take() {
                    self.status = format!("{} — ⚠ {w}", self.status);
                }
                self.response = ResponseState::Done(r);
            }
            Err(e) => {
                self.send_warning = None;
                self.status = t!("Request failed", "送信に失敗しました").to_string();
                self.response = ResponseState::Failed(e);
            }
        }
        // HTML 以外では Preview タブは選べない
        if !self.response_tabs().contains(&self.response_tab) {
            self.response_tab = ResponseTab::Body;
        }
    }

    fn reset_preview(&mut self) {
        self.preview = PreviewState::Idle;
        self.preview_generation += 1;
    }

    /// プレビューの表示倍率を変えて描き直す。
    pub fn set_preview_zoom(&mut self, percent: i32) {
        let zoom = percent.clamp(PREVIEW_ZOOM_MIN as i32, PREVIEW_ZOOM_MAX as i32) as u16;
        self.status = tf!("Preview zoom {zoom}%", "プレビュー倍率 {zoom}%");
        if zoom != self.preview_zoom {
            self.preview_zoom = zoom;
            self.response_scroll = 0;
            self.reset_preview();
        }
    }

    pub fn handle_event(&mut self, event: Event) -> Action {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.handle_key(key),
            Event::Paste(text) => {
                match self.mode {
                    Mode::Rename => self.rename.insert_str(&text),
                    Mode::Command => self.command.insert_str(&text),
                    _ => {}
                }
                Action::None
            }
            Event::Mouse(mouse) => {
                self.handle_mouse(mouse);
                Action::None
            }
            _ => Action::None,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.click(mouse.column, mouse.row),
            MouseEventKind::ScrollDown => self.wheel(mouse.column, mouse.row, WHEEL_LINES),
            MouseEventKind::ScrollUp => self.wheel(mouse.column, mouse.row, -WHEEL_LINES),
            _ => {}
        }
        self.sync_curl_view();
    }

    /// 左クリック: ペイン / リクエスト / タブを選び、読み取り専用ビューならカーソルを置く。
    fn click(&mut self, x: u16, y: u16) {
        match self.mode {
            Mode::Help => {
                self.mode = Mode::Normal;
                return;
            }
            Mode::Rename | Mode::Command => return,
            // クリックで選択を解除する
            Mode::Visual => self.mode = Mode::Normal,
            Mode::Normal => {}
        }
        let regions = self.regions.borrow().clone();
        let pos = Position::new(x, y);
        let (target, editor) = if regions.collection.contains(pos) {
            (Focus::Collection, None)
        } else if regions.url.contains(pos) {
            (Focus::Url, None)
        } else if regions.request.contains(pos) {
            (Focus::Request, regions.request_editor)
        } else if regions.response.contains(pos) {
            (Focus::Response, regions.response_editor)
        } else {
            return;
        };
        let editor = editor.filter(|e| e.area.contains(pos));
        self.clear_pending();
        self.set_focus(target);

        match target {
            Focus::Collection => {
                let list = regions.collection_list;
                if list.contains(pos) {
                    self.select(regions.collection_offset + (y - list.y) as usize);
                }
            }
            Focus::Request => {
                if let Some(i) = regions.request_tabs.iter().position(|r| r.contains(pos)) {
                    self.set_request_tab(RequestTab::ALL[i]);
                }
            }
            Focus::Response => {
                if let Some(i) = regions.response_tabs.iter().position(|r| r.contains(pos))
                    && let Some(tab) = self.response_tabs().get(i)
                {
                    self.set_response_tab(*tab);
                }
            }
            Focus::Url => {}
        }

        if let Some(region) = editor
            && let Some(ed) = self.active_text()
        {
            let dx = (x - region.area.x) as usize;
            let dy = (y - region.area.y) as usize;
            let width = region.area.width as usize;
            let (row, col) = ed.pos_at_visual(dy + region.scroll_y as usize, dx, width);
            ed.set_cursor(row, col);
            ed.clamp_normal();
        }
    }

    /// ホイール: Response / Request の上ならフォーカスに関係なくスクロールする。
    fn wheel(&mut self, x: u16, y: u16, delta: i32) {
        if !matches!(self.mode, Mode::Normal | Mode::Visual) {
            return;
        }
        let pos = Position::new(x, y);
        let (on_response, on_request) = {
            let regions = self.regions.borrow();
            (
                regions.response.contains(pos),
                regions.request.contains(pos),
            )
        };
        if on_response {
            self.scroll_response_by(delta);
        } else if on_request {
            if self.request_tab == RequestTab::Curl {
                self.scroll_view(ViewId::Curl, delta);
            } else {
                self.scroll_field_by(delta);
            }
        }
    }

    /// いま有効なコンテキスト (キーバインドの "context" と照らし合わせる)。
    pub fn contexts(&self) -> ContextSet {
        let set = ContextSet::default();
        let pane = match self.focus {
            Focus::Collection => Ctx::Collection,
            Focus::Url => Ctx::Url,
            Focus::Request => Ctx::Request,
            Focus::Response => Ctx::Response,
        };
        match self.mode {
            Mode::Help => set.with(Ctx::Help),
            Mode::Rename => set.with(Ctx::Rename).with(Ctx::TextInput),
            Mode::Command => set.with(Ctx::Command).with(Ctx::TextInput),
            Mode::Visual => {
                let set = set.with(Ctx::Visual).with(pane);
                if self.focused_view().is_some() {
                    set.with(Ctx::TextView)
                } else {
                    set
                }
            }
            Mode::Normal => {
                let mut set = set.with(Ctx::Normal).with(pane);
                if self.focused_view().is_some() {
                    set = set.with(Ctx::TextView);
                }
                if self.focus == Focus::Response && self.preview_shown() {
                    set = set.with(Ctx::Preview);
                }
                if self.editable() {
                    set = set.with(Ctx::Editor);
                }
                if self.operator.is_some() {
                    set = set.with(Ctx::Operator);
                }
                set
            }
        }
    }

    /// Preview タブを表示していて、プレビューが使えるか。
    fn preview_shown(&self) -> bool {
        self.response_tab == ResponseTab::Preview && self.preview_unavailable.is_none()
    }

    /// フォーカス中の編集できるテキスト欄。
    fn focused_field(&self) -> Option<TextField> {
        match self.focus {
            Focus::Url => Some(TextField::Url),
            Focus::Request => match self.request_tab {
                RequestTab::Params => Some(TextField::Params),
                RequestTab::Headers => Some(TextField::Headers),
                RequestTab::Body => Some(TextField::Body),
                RequestTab::Curl => None,
            },
            _ => None,
        }
    }

    fn field(&self, field: TextField) -> &TextEditor {
        match field {
            TextField::Url => &self.url,
            TextField::Params => &self.params,
            TextField::Headers => &self.headers,
            TextField::Body => &self.body,
        }
    }

    fn field_mut(&mut self, field: TextField) -> &mut TextEditor {
        match field {
            TextField::Url => &mut self.url,
            TextField::Params => &mut self.params,
            TextField::Headers => &mut self.headers,
            TextField::Body => &mut self.body,
        }
    }

    /// フォーカス中のテキスト欄を外部エディタで開く (lazygit の `e` と同じ考え方)。
    fn open_external(&mut self) -> Action {
        self.back_to_normal();
        let Some(field) = self.focused_field() else {
            self.status = t!(
                "Focus URL / Params / Headers / Body to open it in the editor",
                "URL / Params / Headers / Body を選んでからエディタで開いてください"
            )
            .to_string();
            return Action::None;
        };
        let text = self.field(field).text();
        let line = if let Some(row) = self.problem_lines[field.index()] {
            row + 1
        } else if field != TextField::Url {
            let top = (self.field_scroll.get() as usize).min(self.max_field_scroll() as usize);
            let width = self.field_width.get() as usize;
            self.field(field).pos_at_visual(top, 0, width).0 + 1
        } else {
            1
        };
        Action::EditText { field, text, line }
    }

    /// フォーカス中のテキスト欄の全文をクリップボードにコピーする。
    fn copy_field(&mut self) -> Action {
        let Some(field) = self.focused_field() else {
            return Action::None;
        };
        let text = self.field_mut(field).text();
        if text.is_empty() {
            self.status = tf!("{f} is empty", "{f} は空です", f = field.name());
            return Action::None;
        }
        self.status = tf!(
            "Copied {f} to the clipboard",
            "{f} をコピーしました",
            f = field.name()
        );
        Action::Copy(text)
    }

    /// 外部エディタで編集した内容を書き戻す。
    pub fn apply_external_edit(&mut self, field: TextField, text: &str) {
        // エディタは末尾に改行を足すことが多いので 1 つだけ取り除く
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        self.problem_lines[field.index()] = None;
        let ed = self.field_mut(field);
        if ed.text() == text {
            self.status = tf!("{f}: no changes", "{f}: 変更なし", f = field.name());
            self.report_edit_problems(field);
            return;
        }
        ed.set_text(text);
        ed.set_cursor(0, 0);
        self.commit();
        self.sync_curl_view();
        self.field_scroll
            .set(self.field_scroll.get().min(self.max_field_scroll()));
        self.status = tf!(
            "{f}: applied the edit",
            "{f}: 編集内容を反映しました",
            f = field.name()
        );
        self.report_edit_problems(field);
    }

    /// 外部エディタで編集した欄を検査し、問題があれば最初の行を覚えて
    /// その行が見えるようにスクロールする。次の `:edit` で該当行から開ける。
    fn report_edit_problems(&mut self, field: TextField) {
        let diags = self.diagnostics(field);
        let Some(first) = diags.first() else {
            return;
        };
        let msg = describe_problem(field, first, diags.len() - 1);
        let line = first.line;
        self.problem_lines[field.index()] = Some(line);
        let ed = self.field_mut(field);
        ed.set_cursor(line, first.col);
        ed.clamp_normal();
        self.scroll_field_to_show(field, line, first.col);
        self.status = if first.severity == Severity::Error {
            tf!("{msg} — :edit to fix it", "{msg} — :edit で直せます")
        } else {
            format!("⚠ {msg}")
        };
    }

    /// 欄の内容を検査する。エラーを警告より先に、同じ重さなら上の行から並べる。
    pub fn diagnostics(&self, field: TextField) -> Vec<Diagnostic> {
        let mut diags = match field {
            TextField::Url => Vec::new(),
            TextField::Params => validate::check_params(&self.params.text()),
            TextField::Headers => validate::check_headers(&self.headers.text()),
            TextField::Body => validate::check_body(
                &self.body.text(),
                validate::content_type(&self.headers.text()).as_deref(),
                self.method,
            ),
        };
        diags.sort_by_key(|d| (d.severity, d.line, d.col));
        diags
    }

    fn draft(&self) -> Draft {
        Draft(
            self.method,
            [
                self.url.text(),
                self.params.text(),
                self.headers.text(),
                self.body.text(),
            ],
        )
    }

    /// Params / Headers / Body の問題点を、エラーを先にしてまとめて返す。
    fn request_problems(&self) -> Vec<(TextField, Diagnostic)> {
        let mut all: Vec<_> = [TextField::Params, TextField::Headers, TextField::Body]
            .into_iter()
            .flat_map(|f| self.diagnostics(f).into_iter().map(move |d| (f, d)))
            .collect();
        all.sort_by_key(|(_, d)| d.severity);
        all
    }

    /// 問題のある欄のタブを開き、その位置に内部カーソルを置いて見えるようにスクロールする。
    fn jump_to_problem(&mut self, field: TextField, d: &Diagnostic) {
        self.back_to_normal();
        let tab = match field {
            TextField::Url => {
                self.set_focus(Focus::Url);
                return;
            }
            TextField::Params => RequestTab::Params,
            TextField::Headers => RequestTab::Headers,
            TextField::Body => RequestTab::Body,
        };
        self.set_request_tab(tab);
        self.set_focus(Focus::Request);
        self.problem_lines[field.index()] = Some(d.line);
        let ed = self.field_mut(field);
        ed.set_cursor(d.line, d.col);
        ed.clamp_normal();
        self.scroll_field_to_show(field, d.line, d.col);
    }

    /// フォーカス中のペインが編集できるテキスト欄か。
    fn editable(&self) -> bool {
        match self.focus {
            Focus::Url => true,
            Focus::Request => self.request_tab != RequestTab::Curl,
            _ => false,
        }
    }

    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
        self.clear_pending();
    }

    /// Vim 形式のマッピング (設定ファイルの "vimrc") を設定する。
    pub fn set_vimrc(&mut self, vimrc: Vimrc) {
        self.vimrc = vimrc;
        self.clear_typeahead();
    }

    fn clear_typeahead(&mut self) {
        self.typeahead.clear();
        self.waiting_since = None;
    }

    /// マッピングの続きを待つのをやめる時刻 (待っていなければ None)。
    pub fn key_deadline(&self) -> Option<Instant> {
        Some(self.waiting_since? + self.vimrc.timeout?)
    }

    /// 続きのキーが来なかった: 待っていたキーを、当てはまる短いマッピング
    /// (なければそのままのキー) として処理する。
    pub fn key_timeout(&mut self) -> Action {
        self.run_typeahead(true)
    }

    /// 処理を中断した (Action を返した) キーが残っているか。残っていれば
    /// [`App::resume_keys`] で続きを処理する。
    pub fn has_queued_keys(&self) -> bool {
        self.waiting_since.is_none() && !self.typeahead.is_empty()
    }

    pub fn resume_keys(&mut self) -> Action {
        self.run_typeahead(false)
    }

    /// いまのモードに対応する Vim の map モード。マッピングを使わないときは None。
    fn map_mode(&self) -> Option<MapMode> {
        match self.mode {
            Mode::Normal if self.operator.is_some() => Some(MapMode::OperatorPending),
            Mode::Normal => Some(MapMode::Normal),
            Mode::Visual => Some(MapMode::Visual),
            Mode::Command | Mode::Rename => Some(MapMode::CmdLine),
            Mode::Help => None,
        }
    }

    /// typeahead のキーを、マッピングを適用しながら順に処理する。main に返す Action が
    /// 出たらそこで止める (残りは [`App::resume_keys`] で処理する)。`flush` は
    /// タイムアウト: マッピングの続きを待たない。
    fn run_typeahead(&mut self, flush: bool) -> Action {
        let mut depth = 0;
        loop {
            if self.typeahead.front().is_some_and(|q| q.remap)
                && !self.vimrc.is_empty()
                && let Some(mode) = self.map_mode()
            {
                let seq: Vec<KeyStroke> = self
                    .typeahead
                    .iter()
                    .take_while(|q| q.remap)
                    .map(|q| KeyStroke::from_event(&q.event))
                    .collect();
                let found = self.vimrc.find(mode, &seq);
                // 続きのキーが来るかもしれない (typeahead の最後まで一致している)
                let can_grow = found.longer && seq.len() == self.typeahead.len();
                let nowait = found
                    .exact
                    .is_some_and(|m| m.nowait && m.lhs.len() == seq.len());
                if can_grow && !flush && !nowait {
                    self.waiting_since = Some(Instant::now());
                    return Action::None;
                }
                if let Some(m) = found.exact {
                    depth += 1;
                    if depth > MAX_MAP_DEPTH {
                        self.clear_typeahead();
                        self.status = t!(
                            "Recursive mapping (check :vimrc; use noremap)",
                            "マッピングが再帰しています (:vimrc を確認してください。noremap を使えます)"
                        )
                        .to_string();
                        return Action::None;
                    }
                    self.typeahead.drain(..m.lhs.len());
                    // 右辺が左辺で始まるときは、その最初のキーはマッピングしない (Vim と同じ)
                    let starts_with_lhs = m.rhs.starts_with(&m.lhs);
                    for (i, k) in m.rhs.iter().enumerate().rev() {
                        self.typeahead.push_front(Queued {
                            event: KeyEvent::new(k.code, k.mods),
                            remap: !m.noremap && !(i == 0 && starts_with_lhs),
                        });
                    }
                    continue;
                }
            }
            self.waiting_since = None;
            let Some(q) = self.typeahead.pop_front() else {
                return Action::None;
            };
            let action = self.process_key(q.event);
            self.sync_url_params();
            self.sync_curl_view();
            let action = match (action, self.clipboard.take()) {
                (Action::None, Some(text)) => Action::Copy(text),
                (action, _) => action,
            };
            if matches!(
                action,
                Action::EditConfig | Action::EditVimrc | Action::EditText { .. }
            ) {
                // エディタを開くときは残りのキーを捨てる (設定や内容が変わるため)
                self.clear_typeahead();
            }
            if action != Action::None {
                return action;
            }
        }
    }

    fn clear_pending(&mut self) {
        self.keys.clear();
        self.operator = None;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        self.typeahead.push_back(Queued {
            event: key,
            remap: true,
        });
        self.run_typeahead(false)
    }

    fn process_key(&mut self, key: KeyEvent) -> Action {
        let stroke = KeyStroke::from_event(&key);
        self.keys.push(stroke);
        match self.keymap.lookup(self.contexts(), &self.keys) {
            Lookup::Pending => Action::None,
            Lookup::Found { command, global } => {
                let keys = std::mem::take(&mut self.keys);
                self.dispatch(command, global, &keys)
            }
            Lookup::None => {
                let keys = std::mem::take(&mut self.keys);
                self.unbound(&keys, key)
            }
        }
    }

    /// コンテキストなし (どこでも有効) のバインドだけを対象に 1 打鍵を実行する。
    fn run_global(&mut self, stroke: KeyStroke) -> Action {
        match self.keymap.lookup(self.contexts(), &[stroke]) {
            Lookup::Found {
                command,
                global: true,
            } => self.run(command, &[stroke]),
            _ => Action::None,
        }
    }

    /// 割り当てのないキー列。
    fn unbound(&mut self, keys: &[KeyStroke], key: KeyEvent) -> Action {
        let Some((last, head)) = keys.split_last() else {
            return Action::None;
        };
        match self.mode {
            Mode::Rename | Mode::Command => {
                if head.is_empty() {
                    if let KeyCode::Char(c) = key.code
                        && !key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        self.insert_char(c);
                    }
                    return Action::None;
                }
                // 途中まで押したキーは文字として入力し、最後のキーを改めて処理する
                for k in head {
                    if let KeyCode::Char(c) = k.code
                        && !k.mods.contains(KeyModifiers::CONTROL)
                    {
                        self.insert_char(c);
                    }
                }
                self.process_key(key)
            }
            Mode::Help => {
                self.mode = Mode::Normal;
                Action::None
            }
            Mode::Normal | Mode::Visual => {
                self.operator = None;
                if head.is_empty() {
                    Action::None
                } else {
                    // `g` などの後でも Ctrl+C などは効くようにする
                    self.run_global(*last)
                }
            }
        }
    }

    fn dispatch(&mut self, command: Command, global: bool, keys: &[KeyStroke]) -> Action {
        // オペレータ (d / c / y) の後はモーションか、同じオペレータ (dd) だけを受け付ける
        if !global && let Some((op, _)) = self.operator.take() {
            if let Some(motion) = motion_of(command) {
                self.operate(op, motion);
            } else if operator_of(command) == Some(op) {
                self.operate_lines(op, None);
            }
            return Action::None;
        }
        self.run(command, keys)
    }

    /// コマンドを実行する。`keys` はそのコマンドを呼び出したキー列。
    fn run(&mut self, command: Command, keys: &[KeyStroke]) -> Action {
        use Command as C;
        match command {
            C::AppQuit => return Action::Quit,
            C::AppSend => return self.send(),
            C::AppSave => return self.save(),
            C::AppSaveAndQuit => {
                self.commit();
                return Action::SaveAndQuit(self.collection.clone());
            }
            C::AppOpenConfig => {
                self.back_to_normal();
                return Action::EditConfig;
            }
            C::AppOpenVimrc => {
                self.back_to_normal();
                return Action::EditVimrc;
            }
            C::EditorOpenExternal => return self.open_external(),
            C::EditorCopyField => return self.copy_field(),
            C::EditorScrollDown if self.focus == Focus::Request => self.scroll_field_by(1),
            C::EditorScrollUp if self.focus == Focus::Request => self.scroll_field_by(-1),
            C::EditorHalfPageDown if self.focus == Focus::Request => {
                self.scroll_field_by(self.field_page_size(true) as i32);
            }
            C::EditorHalfPageUp if self.focus == Focus::Request => {
                self.scroll_field_by(-(self.field_page_size(true) as i32));
            }
            C::EditorPageDown if self.focus == Focus::Request => {
                self.scroll_field_by(self.field_page_size(false) as i32);
            }
            C::EditorPageUp if self.focus == Focus::Request => {
                self.scroll_field_by(-(self.field_page_size(false) as i32));
            }
            C::EditorScrollToTop if self.focus == Focus::Request => {
                self.field_scroll.set(0);
            }
            C::EditorScrollToBottom if self.focus == Focus::Request => {
                self.field_scroll.set(self.max_field_scroll());
            }
            C::EditorScrollDown
            | C::EditorScrollUp
            | C::EditorHalfPageDown
            | C::EditorHalfPageUp
            | C::EditorPageDown
            | C::EditorPageUp
            | C::EditorScrollToTop
            | C::EditorScrollToBottom => {}
            C::AppShowHelp => {
                self.back_to_normal();
                self.mode = Mode::Help;
            }
            C::AppOpenCommandLine => {
                self.back_to_normal();
                self.command = TextEditor::single_line("");
                self.mode = Mode::Command;
            }

            C::PaneFocusLeft => self.move_focus('h'),
            C::PaneFocusDown => self.move_focus('j'),
            C::PaneFocusUp => self.move_focus('k'),
            C::PaneFocusRight => self.move_focus('l'),
            C::PaneFocusNext => self.focus_pane(self.focus.next()),
            C::PaneFocusPrev => self.focus_pane(self.focus.prev()),
            C::PaneFocusCollection => self.focus_pane(Focus::Collection),
            C::PaneFocusUrl => self.focus_pane(Focus::Url),
            C::PaneFocusRequest => self.focus_pane(Focus::Request),
            C::PaneFocusResponse => self.focus_pane(Focus::Response),
            C::PaneToggleZoom => self.toggle_zoom(),

            C::RequestNextMethod => self.method = self.method.next(),
            C::RequestPrevMethod => self.method = self.method.prev(),

            C::TabNext => self.cycle_tab(1),
            C::TabPrev => self.cycle_tab(-1),
            C::TabSelect1 => self.select_tab(0),
            C::TabSelect2 => self.select_tab(1),
            C::TabSelect3 => self.select_tab(2),
            C::TabSelect4 => self.select_tab(3),

            C::CollectionSelectNext => self.select(self.selected + 1),
            C::CollectionSelectPrev => {
                if self.selected > 0 {
                    self.select(self.selected - 1);
                }
            }
            C::CollectionSelectFirst => self.select(0),
            C::CollectionSelectLast => self.select(self.collection.len() - 1),
            C::CollectionNewBelow => {
                self.commit();
                self.collection
                    .insert(self.selected + 1, Request::default());
                self.select(self.selected + 1);
                self.status =
                    t!("Added a new request", "新しいリクエストを追加しました").to_string();
            }
            C::CollectionNewAbove => {
                self.commit();
                self.collection.insert(self.selected, Request::default());
                // select() は同じ index だと何もしないので直接読み込む
                self.load_selected();
                self.status =
                    t!("Added a new request", "新しいリクエストを追加しました").to_string();
            }
            C::CollectionYank => {
                self.commit();
                self.request_register = Some(self.collection[self.selected].clone());
                self.status = tf!(
                    "Yanked \"{name}\" (p to paste)",
                    "「{name}」をヤンクしました (p で貼り付け)",
                    name = self.collection[self.selected].name
                );
            }
            C::CollectionDelete => {
                self.commit();
                let removed = self.collection.remove(self.selected);
                if self.collection.is_empty() {
                    self.collection.push(Request::default());
                }
                self.selected = self.selected.min(self.collection.len() - 1);
                self.load_selected();
                self.status = tf!(
                    "Deleted \"{name}\" (p to paste)",
                    "「{name}」を削除しました (p で貼り付け)",
                    name = removed.name
                );
                self.request_register = Some(removed);
            }
            C::CollectionPasteAfter | C::CollectionPasteBefore => {
                let Some(mut req) = self.request_register.clone() else {
                    self.status = t!(
                        "No yanked request (yy to yank)",
                        "ヤンクしたリクエストがありません (yy でヤンク)"
                    )
                    .to_string();
                    return Action::None;
                };
                self.commit();
                let at = if command == C::CollectionPasteAfter {
                    self.selected + 1
                } else {
                    self.selected
                };
                if self.collection.iter().any(|r| r.name == req.name) {
                    req.name = format!("{} (copy)", req.name);
                }
                self.collection.insert(at, req);
                self.selected = at;
                self.load_selected();
                self.status = t!("Pasted the request", "リクエストを貼り付けました").to_string();
            }
            C::CollectionRename => {
                self.back_to_normal();
                self.rename = TextEditor::single_line(&self.collection[self.selected].name);
                self.mode = Mode::Rename;
            }

            C::ResponseScrollDown => self.scroll_response_by(1),
            C::ResponseScrollUp => self.scroll_response_by(-1),
            C::ResponseHalfPageDown => self.scroll_response_by(self.page_size(true) as i32),
            C::ResponseHalfPageUp => self.scroll_response_by(-(self.page_size(true) as i32)),
            C::ResponsePageDown => self.scroll_response_by(self.page_size(false) as i32),
            C::ResponsePageUp => self.scroll_response_by(-(self.page_size(false) as i32)),
            // Body / Headers タブではカーソルごと移動する
            C::ResponseScrollToTop | C::ResponseScrollToBottom
                if self.response_view_id().is_some() =>
            {
                if self.focus == Focus::Response {
                    self.move_cursor(if command == C::ResponseScrollToTop {
                        Motion::Top
                    } else {
                        Motion::Bottom
                    });
                }
            }
            C::ResponseScrollToTop => self.response_scroll = 0,
            C::ResponseScrollToBottom => self.response_scroll = self.max_scroll(),

            C::PreviewZoomIn | C::PreviewZoomOut | C::PreviewZoomReset => {
                if self.preview_shown() {
                    let step = PREVIEW_ZOOM_STEP as i32;
                    self.set_preview_zoom(match command {
                        C::PreviewZoomIn => self.preview_zoom as i32 + step,
                        C::PreviewZoomOut => self.preview_zoom as i32 - step,
                        _ => PREVIEW_ZOOM_DEFAULT as i32,
                    });
                }
            }

            C::VimMoveLeft
            | C::VimMoveRight
            | C::VimMoveUp
            | C::VimMoveDown
            | C::VimMoveWordForward
            | C::VimMoveWordBackward
            | C::VimMoveWordEnd
            | C::VimMoveToLineStart
            | C::VimMoveToFirstNonBlank
            | C::VimMoveToLineEnd
            | C::VimMoveToTop
            | C::VimMoveToBottom
            | C::VimYankLine
            | C::VimYank
            | C::VimVisual
            | C::VimVisualLine
            | C::VimVisualSwapEnds => self.run_vim(command, keys),
            C::VimNormalMode => {
                if self.mode == Mode::Visual {
                    self.mode = Mode::Normal;
                }
            }

            C::EditorBackspace
            | C::EditorDelete
            | C::EditorDeleteWordBefore
            | C::EditorMoveLeft
            | C::EditorMoveRight
            | C::EditorMoveUp
            | C::EditorMoveDown
            | C::EditorMoveToLineStart
            | C::EditorMoveToLineEnd
            | C::EditorKillToLineEnd
            | C::EditorClear => self.run_input(command),

            C::CommandCancel => {
                if self.mode == Mode::Command {
                    self.mode = Mode::Normal;
                }
            }
            C::CommandExecute => {
                if self.mode == Mode::Command {
                    self.mode = Mode::Normal;
                    let cmd = self.command.text();
                    return self.run_command(cmd.trim());
                }
            }
            C::RenameCancel => {
                if self.mode == Mode::Rename {
                    self.mode = Mode::Normal;
                }
            }
            C::RenameConfirm => {
                if self.mode == Mode::Rename {
                    let name = self.rename.text().trim().to_string();
                    if !name.is_empty() {
                        self.collection[self.selected].name = name;
                    }
                    self.mode = Mode::Normal;
                }
            }
        }
        Action::None
    }

    fn send(&mut self) -> Action {
        if self.is_loading() {
            self.status = t!("Already sending…", "送信中です…").to_string();
            return Action::None;
        }
        if self.mode == Mode::Visual {
            self.mode = Mode::Normal;
        }
        self.commit();
        let req = self.current_request();
        if let Err(e) = req.full_url() {
            self.status = e.to_string();
            return Action::None;
        }
        let problems = self.request_problems();
        let errors = problems
            .iter()
            .filter(|(_, d)| d.severity == Severity::Error)
            .count();
        if let Some((field, first)) = problems.first()
            && first.severity == Severity::Error
            && self.send_anyway.as_ref() != Some(&self.draft())
        {
            // 同じ内容でもう一度送信されたら、エラーがあってもそのまま送る
            let msg = describe_problem(*field, first, errors - 1);
            let (field, first) = (*field, first.clone());
            self.send_anyway = Some(self.draft());
            self.jump_to_problem(field, &first);
            self.status = tf!(
                "Not sent: {msg} — fix it, or send again to send anyway",
                "送信を止めました: {msg} — 直すか、もう一度送信するとそのまま送ります"
            );
            return Action::None;
        }
        self.send_anyway = None;
        let warnings: Vec<_> = problems
            .iter()
            .filter(|(_, d)| d.severity == Severity::Warning)
            .collect();
        self.send_warning = warnings
            .first()
            .map(|(f, d)| describe_problem(*f, d, warnings.len() - 1));
        self.response = ResponseState::Loading;
        self.response_scroll = 0;
        self.status = tf!(
            "Sending {method} {url}…",
            "{method} {url} を送信中…",
            method = req.method,
            url = self.url.text().trim()
        );
        Action::Send(req)
    }

    fn save(&mut self) -> Action {
        self.commit();
        Action::Save(self.collection.clone())
    }

    /// 文字入力中のエディタ (Command / Rename の 1 行入力欄のみ)。
    fn input_editor(&mut self) -> Option<&mut TextEditor> {
        match self.mode {
            Mode::Rename => Some(&mut self.rename),
            Mode::Command => Some(&mut self.command),
            Mode::Normal | Mode::Visual | Mode::Help => None,
        }
    }

    fn insert_char(&mut self, c: char) {
        match self.input_editor() {
            Some(ed) => ed.insert_char(c),
            None => self.mode = Mode::Normal,
        }
    }

    /// 文字入力中の編集操作 (コマンドライン / 名前変更)。
    fn run_input(&mut self, command: Command) {
        use Command as C;
        // 空のコマンドラインでの Backspace はキャンセル
        if self.mode == Mode::Command && command == C::EditorBackspace && self.command.is_empty() {
            self.mode = Mode::Normal;
            return;
        }
        let Some(ed) = self.input_editor() else {
            return;
        };
        match command {
            C::EditorBackspace => ed.backspace(),
            C::EditorDelete => ed.delete(),
            C::EditorDeleteWordBefore => ed.delete_word_before(),
            C::EditorMoveLeft => ed.move_left(),
            C::EditorMoveRight => ed.move_right(),
            C::EditorMoveUp => ed.move_up(),
            C::EditorMoveDown => ed.move_down(),
            C::EditorMoveToLineStart => ed.move_home(),
            C::EditorMoveToLineEnd => ed.move_end(),
            C::EditorKillToLineEnd => ed.kill_to_end(),
            C::EditorClear => ed.clear(),
            _ => {}
        }
    }

    /// どのモードからでも Normal に戻す。
    fn back_to_normal(&mut self) {
        self.mode = Mode::Normal;
    }

    fn toggle_zoom(&mut self) {
        self.zoomed = !self.zoomed;
        self.status = if self.zoomed {
            t!(
                "Zoomed (Shift+Esc / Ctrl+W z to restore)",
                "全画面表示 (Shift+Esc / Ctrl+W z で戻る)"
            )
        } else {
            t!("Zoom restored", "全画面表示を解除しました")
        }
        .to_string();
    }

    fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
        if focus != Focus::Collection {
            self.last_right_focus = focus;
        }
    }

    /// キー操作でのペイン移動 (Normal モード時のみ)。
    fn focus_pane(&mut self, focus: Focus) {
        if self.mode != Mode::Normal {
            return;
        }
        self.set_focus(focus);
    }

    /// Vim のウィンドウ移動 (Ctrl+H/J/K/L, Ctrl+W h/j/k/l)。
    fn move_focus(&mut self, dir: char) {
        let target = match dir {
            'h' => (self.focus != Focus::Collection).then_some(Focus::Collection),
            'l' => (self.focus == Focus::Collection).then_some(self.last_right_focus),
            'j' => self.focus.below(),
            'k' => self.focus.above(),
            _ => None,
        };
        if let Some(f) = target {
            self.focus_pane(f);
        }
    }

    /// `:` コマンドを実行する。
    fn run_command(&mut self, cmd: &str) -> Action {
        match cmd {
            "" => Action::None,
            "w" | "write" => self.save(),
            "q" | "q!" | "quit" | "qa" | "qa!" => Action::Quit,
            "wq" | "x" | "xa" | "wqa" => {
                self.commit();
                Action::SaveAndQuit(self.collection.clone())
            }
            "send" | "s" => self.send(),
            "h" | "help" => {
                self.mode = Mode::Help;
                Action::None
            }
            "config" | "keymap" => Action::EditConfig,
            "vimrc" => Action::EditVimrc,
            "e" | "edit" => self.open_external(),
            _ => {
                self.status = tf!("Unknown command: :{cmd}", "不明なコマンド: :{cmd}");
                Action::None
            }
        }
    }

    /// Request テキスト欄の 1 ページ (half なら半ページ) 分の行数。
    fn field_page_size(&self, half: bool) -> u16 {
        let h = self.field_height.get().max(2);
        if half { h / 2 } else { h }
    }

    /// Request テキスト欄 (Params / Headers / Body) の最大スクロール量 (折り返し後の行数)。
    fn max_field_scroll(&self) -> u16 {
        let Some(ed) = self.request_field() else {
            return 0;
        };
        let width = self.field_width.get() as usize;
        let height = self.field_height.get().max(1) as usize;
        ed.visual_rows(width)
            .saturating_sub(height)
            .min(u16::MAX as usize) as u16
    }

    fn scroll_field_by(&mut self, delta: i32) {
        let max = self.max_field_scroll() as i32;
        let current = (self.field_scroll.get() as i32).min(max);
        let next = (current + delta).clamp(0, max);
        self.field_scroll.set(next as u16);
    }

    /// `field` の `(line, col)` (0 始まり) が見えるように `field_scroll` を合わせる。
    fn scroll_field_to_show(&mut self, field: TextField, line: usize, col: usize) {
        let shown = matches!(
            (field, self.request_tab),
            (TextField::Params, RequestTab::Params)
                | (TextField::Headers, RequestTab::Headers)
                | (TextField::Body, RequestTab::Body)
        );
        if !shown {
            return;
        }
        let vrow = self
            .field(field)
            .visual_row_at(line, col, self.field_width.get() as usize);
        let height = self.field_height.get().max(1) as usize;
        let max = self.max_field_scroll() as usize;
        let top = (self.field_scroll.get() as usize).min(max);
        let top = if vrow < top {
            vrow
        } else if vrow >= top + height {
            vrow + 1 - height
        } else {
            top
        };
        self.field_scroll.set(top.min(max) as u16);
    }

    /// 1 ページ (half なら半ページ) 分の行数。
    fn page_size(&self, half: bool) -> u16 {
        let h = self.response_height.get().max(2);
        if half { h / 2 } else { h }
    }

    fn cycle_tab(&mut self, delta: isize) {
        match self.focus {
            Focus::Request => self.set_request_tab(self.request_tab.cycle(delta)),
            Focus::Response => {
                let tabs = self.response_tabs();
                let len = tabs.len() as isize;
                let cur = tabs
                    .iter()
                    .position(|t| *t == self.response_tab)
                    .unwrap_or(0) as isize;
                self.set_response_tab(tabs[(cur + delta).rem_euclid(len) as usize]);
            }
            _ => {}
        }
    }

    /// フォーカス中のペインの `index` 番目 (0 始まり) のタブを選ぶ。
    fn select_tab(&mut self, index: usize) {
        match self.focus {
            Focus::Request => {
                if let Some(tab) = RequestTab::ALL.get(index) {
                    self.set_request_tab(*tab);
                }
            }
            Focus::Response => {
                let tabs = [
                    ResponseTab::Body,
                    ResponseTab::Headers,
                    ResponseTab::Preview,
                ];
                if let Some(tab) = tabs.get(index) {
                    self.set_response_tab(*tab);
                }
            }
            _ => {}
        }
    }

    fn scroll_response_by(&mut self, delta: i32) {
        if let Some(id) = self.response_view_id() {
            self.scroll_view(id, delta);
            return;
        }
        let next = (self.response_scroll as i32 + delta).clamp(0, self.max_scroll() as i32);
        self.response_scroll = next as u16;
    }

    /// Visual モードに入る (`v` / `V`)。
    fn enter_visual(&mut self, linewise: bool) {
        if let Some(ed) = self.active_text() {
            let anchor = ed.cursor();
            self.visual = Visual { anchor, linewise };
            self.mode = Mode::Visual;
        }
    }

    /// 選択範囲をヤンクしてクリップボードにコピーし、Normal モードに戻る。
    fn yank_selection(&mut self) {
        let selection = self.selection();
        self.mode = Mode::Normal;
        let Some(sel) = selection else {
            return;
        };
        let Some(ed) = self.active_text() else {
            return;
        };
        let text = if sel.linewise {
            ed.lines_text(sel.start.0, sel.end.0)
        } else {
            let end = (sel.end.0, (sel.end.1 + 1).min(ed.line_len(sel.end.0)));
            ed.text_range(sel.start, end)
        };
        ed.set_cursor(sel.start.0, sel.start.1);
        ed.clamp_normal();
        self.register = Register {
            text,
            linewise: sel.linewise,
        };
        self.follow_cursor();
        self.copy_register();
    }

    /// ヤンクした内容をクリップボードにコピーする (実際の書き込みは main が行う)。
    fn copy_register(&mut self) {
        let text = &self.register.text;
        if text.is_empty() {
            self.status = t!("Nothing to copy", "コピーする文字がありません").to_string();
            return;
        }
        self.status = if self.register.linewise {
            let n = text.split('\n').count();
            let s = if n == 1 { "" } else { "s" };
            tf!(
                "Copied {n} line{s} to the clipboard",
                "{n} 行をクリップボードにコピーしました"
            )
        } else {
            let n = text.chars().count();
            let s = if n == 1 { "" } else { "s" };
            tf!(
                "Copied {n} character{s} to the clipboard",
                "{n} 文字をクリップボードにコピーしました"
            )
        };
        self.clipboard = Some(text.clone());
    }

    /// カーソルを動かす (読み取り専用ビューではスクロールも合わせる)。
    fn move_cursor(&mut self, motion: Motion) {
        if let Some(ed) = self.active_text() {
            apply_motion(ed, motion);
        }
        self.follow_cursor();
    }

    /// オペレータの対象 (読み取り専用ビューのヤンクのみ)。
    fn operand(&mut self, op: Operator) -> Option<&mut TextEditor> {
        match op {
            Operator::Yank => self.active_text(),
        }
    }

    /// Visual モードでのコマンド。カーソル移動で範囲を決め、ヤンクでコピーする。
    /// 文字列を変えるコマンドは受け付けない。
    fn run_visual(&mut self, command: Command) {
        use Command as C;
        if self.active_text().is_none() {
            self.mode = Mode::Normal;
            return;
        }
        if let Some(motion) = motion_of(command) {
            self.move_cursor(motion);
            return;
        }
        match command {
            C::VimVisual if self.visual.linewise => self.visual.linewise = false,
            C::VimVisualLine if !self.visual.linewise => self.visual.linewise = true,
            C::VimVisual | C::VimVisualLine => self.mode = Mode::Normal,
            // 選択の反対側の端にカーソルを移す
            C::VimVisualSwapEnds => {
                let anchor = self.visual.anchor;
                if let Some(ed) = self.active_text() {
                    let cursor = ed.cursor();
                    ed.set_cursor(anchor.0, anchor.1);
                    ed.clamp_normal();
                    self.visual.anchor = cursor;
                }
                self.follow_cursor();
            }
            C::VimYank => self.yank_selection(),
            _ => {}
        }
    }

    /// 読み取り専用ビュー (cURL / Response) での Normal / Visual モード操作。
    fn run_vim(&mut self, command: Command, keys: &[KeyStroke]) {
        use Command as C;
        if self.mode == Mode::Visual {
            self.run_visual(command);
            return;
        }
        if self.mode != Mode::Normal || self.focused_view().is_none() {
            return;
        }
        if let Some(motion) = motion_of(command) {
            self.move_cursor(motion);
            return;
        }
        let shown: String = keys.iter().map(|k| k.short()).collect();
        match command {
            C::VimVisual | C::VimVisualLine => self.enter_visual(command == C::VimVisualLine),
            C::VimYankLine => self.operate_lines(Operator::Yank, None),
            C::VimYank => self.operator = Some((Operator::Yank, shown)),
            _ => {}
        }
    }

    /// 行単位のヤンク (yy、または j / k / gg / G と組み合わせたとき)。
    /// `to` が None なら現在行のみ。
    fn operate_lines(&mut self, op: Operator, to: Option<usize>) {
        let Some(ed) = self.operand(op) else {
            return;
        };
        let row = ed.cursor().0;
        let to = to.unwrap_or(row);
        let (first, last) = (row.min(to), row.max(to));
        let text = ed.lines_text(first, last);
        ed.set_cursor(first, ed.cursor().1);
        ed.clamp_normal();
        self.register = Register {
            text,
            linewise: true,
        };
        self.follow_cursor();
        self.copy_register();
    }

    /// オペレータ + モーション (yw / y$ / ye など)。
    fn operate(&mut self, op: Operator, motion: Motion) {
        let Some(ed) = self.operand(op) else {
            return;
        };
        if motion.linewise() {
            let target = motion_target(ed, motion).0;
            self.operate_lines(op, Some(target));
            return;
        }
        let cur = ed.cursor();
        let mut target = motion_target(ed, motion);
        if motion == Motion::WordForward && target.0 > cur.0 {
            target = (cur.0, ed.line_len(cur.0));
        }
        if motion.inclusive() && target >= cur {
            target.1 = (target.1 + 1).min(ed.line_len(target.0));
        }
        let (start, end) = if target < cur {
            (target, cur)
        } else {
            (cur, target)
        };
        if start == end {
            return;
        }
        let text = ed.text_range(start, end);
        ed.set_cursor(start.0, start.1);
        ed.clamp_normal();
        self.register = Register {
            text,
            linewise: false,
        };
        self.follow_cursor();
        self.copy_register();
    }

    /// ステータス行に表示する入力途中のキー。
    pub fn pending_keys(&self) -> String {
        let mut shown = String::new();
        if let Some((_, keys)) = &self.operator {
            shown.push_str(keys);
        }
        for key in &self.keys {
            shown.push_str(&key.short());
        }
        if self.waiting_since.is_some() {
            for q in &self.typeahead {
                shown.push_str(&KeyStroke::from_event(&q.event).short());
            }
        }
        shown
    }

    /// Preview タブでスクロールできる行数 (画像は最後まで表示したところで止める)。
    fn max_scroll(&self) -> u16 {
        match (&self.response, self.response_tab, &self.preview) {
            (ResponseState::Done(_), ResponseTab::Preview, PreviewState::Ready { rows, .. }) => {
                rows.saturating_sub(self.response_height.get())
            }
            _ => 0,
        }
    }
}

/// モーションの移動先。
/// ステータス行に出す問題点の説明: `Headers line 2: ... (+1 more)`。
fn describe_problem(field: TextField, d: &Diagnostic, more: usize) -> String {
    let more = if more == 0 {
        String::new()
    } else {
        tf!(" (+{more} more)", " (他 {more} 件)")
    };
    tf!(
        "{f} line {l}: {m}{more}",
        "{f} {l} 行目: {m}{more}",
        f = field.name(),
        l = d.line + 1,
        m = d.message
    )
}

fn motion_target(ed: &TextEditor, motion: Motion) -> (usize, usize) {
    let (row, col) = ed.cursor();
    let last_row = ed.line_count() - 1;
    match motion {
        Motion::Left => (row, col.saturating_sub(1)),
        Motion::Right => (row, (col + 1).min(ed.line_len(row))),
        Motion::Up => (row.saturating_sub(1), col),
        Motion::Down => ((row + 1).min(last_row), col),
        Motion::WordForward => ed.word_forward_pos(),
        Motion::WordBackward => ed.word_backward_pos(),
        Motion::WordEnd => ed.word_end_pos(),
        Motion::LineStart => (row, 0),
        Motion::FirstNonBlank => (row, ed.first_non_blank_col(row)),
        Motion::LineEnd => (row, ed.line_len(row).saturating_sub(1)),
        Motion::Top => (0, ed.first_non_blank_col(0)),
        Motion::Bottom => (last_row, ed.first_non_blank_col(last_row)),
    }
}

/// Normal モードでのカーソル移動。
fn apply_motion(ed: &mut TextEditor, motion: Motion) {
    match motion {
        Motion::Left => ed.move_left_in_line(),
        Motion::Right => ed.move_right_normal(),
        _ => {
            let (row, col) = motion_target(ed, motion);
            ed.set_cursor(row, col);
        }
    }
    ed.clamp_normal();
}

/// モーションのコマンドなら、その移動。
fn motion_of(command: Command) -> Option<Motion> {
    Some(match command {
        Command::VimMoveLeft => Motion::Left,
        Command::VimMoveRight => Motion::Right,
        Command::VimMoveUp => Motion::Up,
        Command::VimMoveDown => Motion::Down,
        Command::VimMoveWordForward => Motion::WordForward,
        Command::VimMoveWordBackward => Motion::WordBackward,
        Command::VimMoveWordEnd => Motion::WordEnd,
        Command::VimMoveToLineStart => Motion::LineStart,
        Command::VimMoveToFirstNonBlank => Motion::FirstNonBlank,
        Command::VimMoveToLineEnd => Motion::LineEnd,
        Command::VimMoveToTop => Motion::Top,
        Command::VimMoveToBottom => Motion::Bottom,
        _ => return None,
    })
}

fn operator_of(command: Command) -> Option<Operator> {
    match command {
        Command::VimYank => Some(Operator::Yank),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::KeyValue;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
    }

    fn sample_response(body: &str) -> Response {
        Response {
            status: 200,
            status_text: "OK".into(),
            elapsed_ms: 5,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.into(),
            size: body.len(),
            ..Default::default()
        }
    }

    #[test]
    fn new_app_loads_first_request() {
        let app = App::new(vec![Request {
            url: "http://a".into(),
            headers: vec![KeyValue::new("X", "1")],
            ..Default::default()
        }]);
        assert_eq!(app.url.text(), "http://a");
        assert_eq!(app.headers.text(), "X: 1");
        assert_eq!(app.focus, Focus::Url);
    }

    #[test]
    fn empty_collection_gets_default() {
        let app = App::new(vec![]);
        assert_eq!(app.collection.len(), 1);
    }

    #[test]
    fn shift_esc_toggles_zoom_in_any_mode() {
        let shift_esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT);
        let mut app = App::new(vec![]);
        assert!(!app.zoomed);
        app.handle_key(shift_esc);
        assert!(app.zoomed);
        // 素の Esc では解除されない
        app.handle_key(key(KeyCode::Esc));
        assert!(app.zoomed);
        // Command モード中でもモードを変えずに切り替わる
        app.handle_key(key(KeyCode::Char(':')));
        app.handle_key(shift_esc);
        assert!(!app.zoomed);
        assert_eq!(app.mode, Mode::Command);
        app.handle_key(key(KeyCode::Esc));
        // Shift+Esc が届かない端末向けの Ctrl+W z
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('z')));
        assert!(app.zoomed);
        // 全画面のままペインを移動できる
        app.handle_key(ctrl('j'));
        assert_eq!(app.focus, Focus::Request);
        assert!(app.zoomed);
    }

    #[test]
    fn ctrl_w_cycles_focus_and_tab_does_not() {
        let mut app = App::new(vec![]);
        // Tab / Shift+Tab ではペイン移動しない
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Url);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Url);

        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(app.focus, Focus::Request);
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(app.focus, Focus::Collection);
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('W')));
        assert_eq!(app.focus, Focus::Response);
    }

    #[test]
    fn q_quits_in_normal_but_types_in_command_and_rename() {
        let mut app = App::new(vec![]);
        app.handle_key(key(KeyCode::Char(':')));
        assert_eq!(app.mode, Mode::Command);
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::None);
        assert_eq!(app.command.text(), "q");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::Quit);
        assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
    }

    #[test]
    fn edit_url_and_send_produces_request() {
        let mut app = App::new(vec![]);
        app.apply_external_edit(TextField::Url, "localhost:8080/items\n");
        app.handle_key(key(KeyCode::Char('m')));

        let action = app.handle_key(ctrl('r'));
        let Action::Send(req) = action else {
            panic!("expected Send, got {action:?}");
        };
        assert_eq!(req.method, HttpMethod::Post);
        assert_eq!(req.url, "localhost:8080/items");
        assert!(app.is_loading());
        // 送信中の二重送信は無視される
        assert_eq!(app.handle_key(key(KeyCode::F(5))), Action::None);
    }

    #[test]
    fn send_with_empty_url_is_rejected() {
        let mut app = App::new(vec![Request {
            url: String::new(),
            ..Default::default()
        }]);
        assert_eq!(app.handle_key(ctrl('r')), Action::None);
        assert!(app.status.contains("URL"));
        assert_eq!(app.response, ResponseState::Empty);
    }

    #[test]
    fn editing_headers_and_body_via_tabs() {
        let mut app = App::new(vec![]);
        app.handle_key(ctrl('j')); // Request
        app.handle_key(key(KeyCode::Tab)); // Headers
        assert_eq!(app.request_tab, RequestTab::Headers);
        app.apply_external_edit(
            TextField::Headers,
            "Content-Type: application/json\n# X-Off: 1\n",
        );

        app.handle_key(key(KeyCode::Tab)); // Body
        assert_eq!(app.request_tab, RequestTab::Body);
        app.apply_external_edit(TextField::Body, "{\"a\":1}\n");

        let req = app.current_request();
        assert_eq!(
            req.headers,
            vec![
                KeyValue::new("Content-Type", "application/json"),
                KeyValue::disabled("X-Off", "1")
            ]
        );
        assert_eq!(req.body, "{\"a\":1}");
        assert_eq!(app.collection[0], req);
    }

    #[test]
    fn curl_tab_is_not_editable() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Request;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.request_tab, RequestTab::Curl);
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.handle_key(key(KeyCode::Char('i'))), Action::None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn request_tabs_wrap_around() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Request;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.request_tab, RequestTab::Curl);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.request_tab, RequestTab::Params);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.request_tab, RequestTab::Headers);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.request_tab, RequestTab::Params);
        // H / L / gt / gT は既定ではタブを切り替えない (1-4 はペイン移動)
        for keys in ["H", "L", "gt", "gT"] {
            type_str(&mut app, keys);
            assert_eq!(app.request_tab, RequestTab::Params, "{keys}");
        }
    }

    #[test]
    fn collection_switch_preserves_edits() {
        let mut app = App::new(vec![
            Request {
                name: "one".into(),
                url: "http://one".into(),
                ..Default::default()
            },
            Request {
                name: "two".into(),
                url: "http://two".into(),
                ..Default::default()
            },
        ]);
        app.apply_external_edit(TextField::Url, "http://one/edited\n");

        app.focus = Focus::Collection;
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected, 1);
        assert_eq!(app.url.text(), "http://two");
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.url.text(), "http://one/edited");
        // 範囲外には移動しない
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn collection_new_duplicate_delete() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Collection;
        app.handle_key(key(KeyCode::Char('o')));
        assert_eq!(app.collection.len(), 2);
        assert_eq!(app.selected, 1);

        // yy でヤンク、p で直後に貼り付け (= 複製)
        type_str(&mut app, "yyp");
        assert_eq!(app.collection.len(), 3);
        assert_eq!(app.collection[2].name, "New Request (copy)");
        assert_eq!(app.selected, 2);

        // d 1 回では消えない
        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.collection.len(), 3);

        type_str(&mut app, "dddddd");
        // 最後の 1 件を消しても空にはならない
        assert_eq!(app.collection.len(), 1);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn rename_request() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Collection;
        app.handle_key(key(KeyCode::Char('r')));
        assert_eq!(app.mode, Mode::Rename);
        app.handle_key(ctrl('u'));
        type_str(&mut app, "Get users");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.collection[0].name, "Get users");

        // 空文字やEscでは変わらない
        app.handle_key(key(KeyCode::Char('r')));
        app.handle_key(ctrl('u'));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.collection[0].name, "Get users");
        app.handle_key(key(KeyCode::Char('r')));
        type_str(&mut app, "zzz");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.collection[0].name, "Get users");
    }

    #[test]
    fn save_returns_committed_collection() {
        let mut app = App::new(vec![]);
        app.handle_key(key(KeyCode::Char('m')));
        let Action::Save(reqs) = app.handle_key(ctrl('s')) else {
            panic!("expected Save");
        };
        assert_eq!(reqs[0].method, HttpMethod::Post);
    }

    fn html_response() -> Response {
        Response {
            status: 200,
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            body: "<html><body>hi</body></html>".into(),
            ..Default::default()
        }
    }

    #[test]
    fn preview_tab_only_for_html() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Response;
        // JSON では Preview タブは選べない (Body <-> Headers の 2 つ)
        app.set_response(Ok(sample_response("{}")));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.response_tab, ResponseTab::Headers);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.response_tab, ResponseTab::Body);

        // HTML なら選べる (Body -> Headers -> Preview)
        app.set_response(Ok(html_response()));
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.response_tab, ResponseTab::Preview);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.response_tab, ResponseTab::Body);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.response_tab, ResponseTab::Preview);

        // 次のレスポンスが JSON なら Body に戻る
        let generation = app.preview_generation;
        app.set_response(Ok(sample_response("{}")));
        assert_eq!(app.response_tab, ResponseTab::Body);
        assert_eq!(app.preview, PreviewState::Idle);
        assert!(app.preview_generation > generation);
    }

    #[test]
    fn preview_scroll_is_limited_to_image_height() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Response;
        app.set_response(Ok(html_response()));
        app.handle_key(key(KeyCode::BackTab));
        app.response_height.set(10);
        app.preview = PreviewState::Ready { cols: 80, rows: 25 };
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.response_scroll, 15);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.response_scroll, 15);
    }

    #[test]
    fn preview_zoom_keys_rerender() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Response;
        app.set_response(Ok(html_response()));
        // Preview タブ以外では効かない
        app.handle_key(key(KeyCode::Char('+')));
        assert_eq!(app.preview_zoom, 100);

        app.handle_key(key(KeyCode::BackTab));
        app.preview = PreviewState::Ready { cols: 80, rows: 25 };
        app.response_scroll = 5;
        let generation = app.preview_generation;
        app.handle_key(key(KeyCode::Char('+')));
        assert_eq!(app.preview_zoom, 125);
        assert_eq!(app.preview, PreviewState::Idle);
        assert_eq!(app.response_scroll, 0);
        assert!(app.preview_generation > generation);
        assert!(app.status.contains("125%"));

        app.handle_key(key(KeyCode::Char('-')));
        app.handle_key(key(KeyCode::Char('-')));
        assert_eq!(app.preview_zoom, 75);
        app.handle_key(key(KeyCode::Char('0')));
        assert_eq!(app.preview_zoom, 100);

        // 範囲外には出ない
        for _ in 0..30 {
            app.handle_key(key(KeyCode::Char('-')));
        }
        assert_eq!(app.preview_zoom, PREVIEW_ZOOM_MIN);
        for _ in 0..30 {
            app.handle_key(key(KeyCode::Char('=')));
        }
        assert_eq!(app.preview_zoom, PREVIEW_ZOOM_MAX);
    }

    #[test]
    fn response_scroll_is_clamped() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("a\nb\nc")));
        app.focus = Focus::Response;
        for _ in 0..10 {
            app.handle_key(key(KeyCode::Char('j')));
        }
        assert_eq!(app.response_scroll, 2);
        app.handle_key(key(KeyCode::Char('k')));
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.response_scroll, 2);
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.response_scroll, 2);
        app.handle_key(key(KeyCode::Char('g')));
        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.response_scroll, 0);
        app.handle_key(key(KeyCode::Char('G')));
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.response_scroll, 1);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.response_tab, ResponseTab::Headers);
        assert_eq!(app.response_scroll, 0);
    }

    #[test]
    fn set_response_updates_state_and_status() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("{}")));
        assert!(matches!(app.response, ResponseState::Done(_)));
        assert!(app.status.starts_with("200 OK"));
        app.set_response(Err("boom".into()));
        assert_eq!(app.response, ResponseState::Failed("boom".into()));
    }

    #[test]
    fn paste_goes_to_command_and_rename_only() {
        let mut app = App::new(vec![]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        app.handle_event(Event::Paste("ignored".into()));
        assert!(app.body.is_empty());

        app.handle_key(key(KeyCode::Char(':')));
        app.handle_event(Event::Paste("edit".into()));
        assert_eq!(app.command.text(), "edit");
        app.handle_key(key(KeyCode::Esc));

        app.focus = Focus::Collection;
        app.handle_key(key(KeyCode::Char('r')));
        app.handle_key(ctrl('u'));
        app.handle_event(Event::Paste("Pasted Name".into()));
        assert_eq!(app.rename.text(), "Pasted Name");
    }

    #[test]
    fn help_closes_on_any_key() {
        let mut app = App::new(vec![]);
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.mode, Mode::Help);
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn method_cycles_only_from_url_focus() {
        let mut app = App::new(vec![]);
        app.handle_key(key(KeyCode::Char('m')));
        assert_eq!(app.method, HttpMethod::Post);
        app.handle_key(key(KeyCode::Char('M')));
        app.handle_key(key(KeyCode::Char('M')));
        assert_eq!(app.method, HttpMethod::Options);

        // URL 以外のペインでは m / M はメソッドを変えない
        for focus in [Focus::Collection, Focus::Request, Focus::Response] {
            app.focus = focus;
            app.handle_key(key(KeyCode::Char('m')));
            app.handle_key(key(KeyCode::Char('M')));
            assert_eq!(app.method, HttpMethod::Options, "{focus:?}");
        }
    }

    #[test]
    fn ctrl_hjkl_moves_between_panes() {
        let mut app = App::new(vec![]);
        assert_eq!(app.focus, Focus::Url);
        app.handle_key(ctrl('j'));
        assert_eq!(app.focus, Focus::Request);
        app.handle_key(ctrl('j'));
        assert_eq!(app.focus, Focus::Response);
        // 一番下より下には行かない
        app.handle_key(ctrl('j'));
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(ctrl('h'));
        assert_eq!(app.focus, Focus::Collection);
        // Collection から右へ戻ると直前のペインに戻る
        app.handle_key(ctrl('l'));
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(ctrl('k'));
        assert_eq!(app.focus, Focus::Request);
        // Ctrl+W 系
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.focus, Focus::Url);
        app.handle_key(ctrl('w'));
        app.handle_key(key(KeyCode::Char('h')));
        assert_eq!(app.focus, Focus::Collection);
        app.handle_key(ctrl('w'));
        app.handle_key(ctrl('w'));
        assert_eq!(app.focus, Focus::Url);
    }

    #[test]
    fn number_keys_focus_panes() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(Response {
            status: 200,
            headers: vec![("content-type".into(), "text/html".into())],
            body: "<html>hello world</html>".into(),
            ..Default::default()
        }));

        // 1〜4 で任意のペインへ直接移動できる
        app.handle_key(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Focus::Collection);
        app.handle_key(key(KeyCode::Char('4')));
        assert_eq!(app.focus, Focus::Response);
        // Response (TextView) からも 1〜3 で移動でき、0 は行頭移動のまま
        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.response_body_view.cursor(), (0, 1));
        app.handle_key(key(KeyCode::Char('0')));
        assert_eq!(app.focus, Focus::Response);
        assert_eq!(app.response_body_view.cursor(), (0, 0));
        // Preview タブからも 1〜3 で移動でき、0 は倍率リセットのまま
        app.set_response_tab(ResponseTab::Preview);
        app.handle_key(key(KeyCode::Char('+')));
        assert_eq!(app.preview_zoom, 125);
        app.handle_key(key(KeyCode::Char('0')));
        assert_eq!(app.preview_zoom, 100);
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Focus::Request);
        // cURL タブ (TextView) からも移動できる
        app.set_request_tab(RequestTab::Curl);
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.focus, Focus::Url);

        // 直接移動した後も Collection から Ctrl+L で直前の右側ペインに戻れる
        app.handle_key(key(KeyCode::Char('4')));
        app.handle_key(key(KeyCode::Char('1')));
        app.handle_key(ctrl('l'));
        assert_eq!(app.focus, Focus::Response);

        // 全画面表示中でも 1〜4 でペイン移動できる
        app.zoomed = true;
        app.handle_key(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Focus::Collection);
        assert!(app.zoomed);
        app.zoomed = false;

        // Visual モード中は移動しない
        app.set_response_tab(ResponseTab::Body);
        app.handle_key(key(KeyCode::Char('4')));
        app.handle_key(key(KeyCode::Char('v')));
        assert_eq!(app.mode, Mode::Visual);
        app.handle_key(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(key(KeyCode::Esc));

        // Command / Rename モードでは文字として入力される
        app.handle_key(key(KeyCode::Char(':')));
        type_str(&mut app, "1234");
        assert_eq!(app.command.text(), "1234");
        assert_eq!(app.focus, Focus::Response);
        app.handle_key(key(KeyCode::Esc));

        app.handle_key(key(KeyCode::Char('1')));
        app.handle_key(key(KeyCode::Char('r')));
        assert_eq!(app.mode, Mode::Rename);
        app.handle_key(key(KeyCode::Char('2')));
        assert!(app.rename.text().ends_with('2'));
        assert_eq!(app.focus, Focus::Collection);
        app.handle_key(key(KeyCode::Esc));
    }

    #[test]
    fn colon_commands() {
        let mut app = App::new(vec![]);
        type_str(&mut app, ":w");
        assert_eq!(app.mode, Mode::Command);
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::Save(_)
        ));
        assert_eq!(app.mode, Mode::Normal);

        type_str(&mut app, ":wq");
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::SaveAndQuit(_)
        ));
        type_str(&mut app, ":q");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Quit);

        type_str(&mut app, ":foo");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(app.status.contains("Unknown command"));

        // Esc / 空での Backspace でキャンセル
        type_str(&mut app, ":q");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Normal);
        type_str(&mut app, ":");
        app.handle_key(key(KeyCode::Backspace));
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn response_page_scroll() {
        let mut app = App::new(vec![]);
        let body: Vec<String> = (0..100).map(|i| i.to_string()).collect();
        app.set_response(Ok(sample_response(&body.join("\n"))));
        app.focus = Focus::Response;
        app.response_height.set(20);
        app.handle_key(ctrl('d'));
        assert_eq!(app.response_scroll, 10);
        app.handle_key(ctrl('f'));
        assert_eq!(app.response_scroll, 30);
        app.handle_key(ctrl('u'));
        assert_eq!(app.response_scroll, 20);
        app.handle_key(ctrl('b'));
        assert_eq!(app.response_scroll, 0);
        app.handle_key(ctrl('b'));
        assert_eq!(app.response_scroll, 0);
    }

    #[test]
    fn pending_key_is_cancelled_by_esc() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("hello world")));
        app.focus = Focus::Response;
        type_str(&mut app, "y");
        assert_eq!(app.pending_keys(), "y");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.pending_keys(), "");
        // オペレータ待ちの q は終了しない
        type_str(&mut app, "y");
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::None);
    }

    fn app_with_config(config: &str) -> App {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            ..Default::default()
        }]);
        app.set_keymap(crate::config::parse(config).unwrap().keymap);
        app
    }

    #[test]
    fn config_command_requests_editor() {
        let mut app = App::new(vec![]);
        type_str(&mut app, ":config");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::EditConfig);
        assert_eq!(app.mode, Mode::Normal);
        type_str(&mut app, ":vimrc");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::EditVimrc);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn edit_keys_open_focused_field_in_external_editor() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            body: "{\"a\":1}".into(),
            ..Default::default()
        }]);
        for ev in [
            key(KeyCode::Char('i')),
            key(KeyCode::Char('a')),
            key(KeyCode::Char('I')),
            key(KeyCode::Char('A')),
            key(KeyCode::Enter),
            key(KeyCode::Char('o')),
            key(KeyCode::Char('O')),
            key(KeyCode::Char('s')),
            key(KeyCode::Char('S')),
            key(KeyCode::Char('c')),
            key(KeyCode::Char('C')),
            ctrl('g'),
        ] {
            assert_eq!(
                app.handle_key(ev),
                Action::EditText {
                    field: TextField::Url,
                    text: "http://a".into(),
                    line: 1,
                },
                "{ev:?}"
            );
        }
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        for ev in [
            key(KeyCode::Char('i')),
            key(KeyCode::Enter),
            key(KeyCode::Char('o')),
            ctrl('g'),
        ] {
            assert_eq!(
                app.handle_key(ev),
                Action::EditText {
                    field: TextField::Body,
                    text: "{\"a\":1}".into(),
                    line: 1,
                },
                "{ev:?}"
            );
        }
        type_str(&mut app, ":edit");
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::EditText {
                field: TextField::Body,
                ..
            }
        ));
        // cURL タブは読み取り専用なので開かない
        app.request_tab = RequestTab::Curl;
        type_str(&mut app, ":e");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    }

    #[test]
    fn y_copies_whole_text_field() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            body: "{\n  \"a\": 1\n}".into(),
            ..Default::default()
        }]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Action::Copy("http://a".into())
        );
        assert!(app.status.contains("URL"), "{}", app.status);

        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Action::Copy("{\n  \"a\": 1\n}".into())
        );
        assert!(app.status.contains("Body"), "{}", app.status);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('Y'))),
            Action::Copy("{\n  \"a\": 1\n}".into())
        );

        // 空の欄ではコピーしない
        app.request_tab = RequestTab::Headers;
        assert_eq!(app.handle_key(key(KeyCode::Char('y'))), Action::None);
        assert!(app.status.contains("Headers"), "{}", app.status);
    }

    #[test]
    fn field_scroll_moves_opens_at_top_line_and_resets() {
        let lines: Vec<String> = (1..=30).map(|i| format!("line{i}")).collect();
        let mut app = App::new(vec![
            Request {
                url: "http://a".into(),
                body: lines.join("\n"),
                ..Default::default()
            },
            Request {
                url: "http://b".into(),
                ..Default::default()
            },
        ]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        app.field_height.set(10);

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.field_scroll.get(), 1);
        app.handle_key(ctrl('d'));
        assert_eq!(app.field_scroll.get(), 6);
        app.handle_key(ctrl('f'));
        assert_eq!(app.field_scroll.get(), 16);
        // 表示中の先頭行から外部エディタを開く
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText {
                field: TextField::Body,
                line: 17,
                ..
            }
        ));
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.field_scroll.get(), 20);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.field_scroll.get(), 20);
        type_str(&mut app, "gg");
        assert_eq!(app.field_scroll.get(), 0);

        // タブを変えると 0 に戻る
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.field_scroll.get(), 20);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.field_scroll.get(), 0);

        // リクエストを変えると 0 に戻る
        app.handle_key(key(KeyCode::BackTab));
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.field_scroll.get(), 20);
        app.focus = Focus::Collection;
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.field_scroll.get(), 0);
    }

    #[test]
    fn external_edit_is_applied() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Headers;
        app.apply_external_edit(TextField::Headers, "Accept: */*\n# X-Debug: 1\n");
        // エディタが足した末尾の改行は 1 つだけ取り除く
        assert_eq!(app.headers.text(), "Accept: */*\n# X-Debug: 1");
        let req = &app.collection[0];
        assert_eq!(req.headers.len(), 2);
        assert!(!req.headers[1].enabled);
        assert!(app.curl_text.contains("Accept: */*"));

        app.apply_external_edit(TextField::Url, "http://b\n");
        assert_eq!(app.url.text(), "http://b");
        assert_eq!(app.current_request().url, "http://b");
    }

    #[test]
    fn external_edit_reports_problems_and_moves_the_cursor() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Headers;
        app.apply_external_edit(
            TextField::Headers,
            "Accept: */*\nContent-Type application/json\n",
        );
        assert!(app.status.contains("Headers line 2"), "{}", app.status);
        assert!(app.status.contains(":edit"));
        assert_eq!(app.headers.cursor().0, 1);
        // 問題の行が EditText.line に入る
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText { line: 2, .. }
        ));
        assert!(matches!(
            app.handle_key(ctrl('g')),
            Action::EditText { line: 2, .. }
        ));

        // 変更がなくても問題は知らせる
        app.apply_external_edit(
            TextField::Headers,
            "Accept: */*\nContent-Type application/json",
        );
        assert!(app.status.contains("Headers line 2"));

        // 問題がなければ普通に反映した旨だけ
        app.apply_external_edit(TextField::Headers, "Content-Type: application/json");
        assert!(app.status.contains("applied"), "{}", app.status);

        // JSON の Body は壊れた位置を知らせ、見えるようにスクロールする
        app.request_tab = RequestTab::Body;
        app.field_height.set(3);
        app.apply_external_edit(
            TextField::Body,
            "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3,\n  \"d\": 4,\n}\n",
        );
        assert!(app.status.contains("Body line 6"), "{}", app.status);
        assert_eq!(app.body.cursor().0, 5);
        assert_eq!(app.field_scroll.get(), 3);
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::EditText {
                field: TextField::Body,
                line: 6,
                ..
            }
        ));
    }

    #[test]
    fn problem_line_survives_scrolling_until_edit_is_applied() {
        let mut app = App::new(vec![Request {
            method: HttpMethod::Post,
            url: "http://a".into(),
            headers: vec![KeyValue::new("Content-Type", "application/json")],
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        app.field_height.set(3);
        app.apply_external_edit(
            TextField::Body,
            "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3,\n  \"d\": 4,\n}\n",
        );
        assert_eq!(app.field_scroll.get(), 3);

        // j / k / gg / G でスクロールしてもエラー行 (6 行目) を覚えている
        app.handle_key(key(KeyCode::Char('j')));
        type_str(&mut app, "gg");
        assert_eq!(app.field_scroll.get(), 0);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText {
                field: TextField::Body,
                line: 6,
                ..
            }
        ));
        app.handle_key(key(KeyCode::Char('G')));
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)),
            Action::EditText {
                field: TextField::Body,
                line: 6,
                ..
            }
        ));

        // 1 行目のエラーでも末尾までスクロールした後に 1 行目から開く
        app.apply_external_edit(
            TextField::Headers,
            "BadHeader\nA: 1\nB: 2\nC: 3\nD: 4\nE: 5\n",
        );
        app.request_tab = RequestTab::Headers;
        app.handle_key(key(KeyCode::Char('G')));
        assert!(app.field_scroll.get() > 0);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText {
                field: TextField::Headers,
                line: 1,
                ..
            }
        ));

        // 編集でエラーを直したらエラー行は消え、表示中の先頭行から開く
        app.apply_external_edit(
            TextField::Headers,
            "Good: 1\nA: 1\nB: 2\nC: 3\nD: 4\nE: 5\n",
        );
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.field_scroll.get(), 3);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText {
                field: TextField::Headers,
                line: 4,
                ..
            }
        ));
    }

    #[test]
    fn wrapped_field_scroll_opens_editor_at_visible_logical_line() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            // 幅 10 で 1 行目が 3 表示行、2 行目が 1 表示行、3 行目が 1 表示行 (計 5 表示行)
            body: format!("{}\nsecond\nthird", "x".repeat(25)),
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.request_tab = RequestTab::Body;
        app.field_width.set(10);
        app.field_height.set(2);

        // 1 表示行下へ送ってもまだ論理 1 行目の途中
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.field_scroll.get(), 1);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText { line: 1, .. }
        ));
        // 末尾 (5 - 2 = 3 表示行目) は論理 2 行目の先頭
        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.field_scroll.get(), 3);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('i'))),
            Action::EditText { line: 2, .. }
        ));
    }

    #[test]
    fn send_is_blocked_on_errors_until_sent_again() {
        let mut app = App::new(vec![Request {
            method: HttpMethod::Post,
            url: "http://a".into(),
            headers: vec![KeyValue::new("Content-Type", "application/json")],
            body: "{\"a\": }".into(),
            ..Default::default()
        }]);
        assert_eq!(app.handle_key(ctrl('r')), Action::None);
        assert!(app.status.contains("Body line 1"), "{}", app.status);
        assert_eq!(app.response, ResponseState::Empty);
        // 問題のある欄に移動している
        assert_eq!(app.focus, Focus::Request);
        assert_eq!(app.request_tab, RequestTab::Body);
        assert_eq!(app.body.cursor(), (0, 6));
        // もう一度送信するとそのまま送る
        assert!(matches!(app.handle_key(ctrl('r')), Action::Send(_)));
    }

    #[test]
    fn send_is_blocked_again_after_an_edit() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            ..Default::default()
        }]);
        app.params.set_text("=x");
        assert_eq!(app.handle_key(ctrl('r')), Action::None);
        assert_eq!(app.request_tab, RequestTab::Params);
        // 中身を変えたら、また止める
        app.params.set_text("=y");
        assert_eq!(app.handle_key(ctrl('r')), Action::None);
        assert!(app.status.contains("Params line 1"), "{}", app.status);
        // 直せば送れる
        app.params.set_text("a=y");
        assert!(matches!(app.handle_key(ctrl('r')), Action::Send(_)));
    }

    #[test]
    fn warnings_do_not_block_sending_and_show_after_the_response() {
        let mut app = App::new(vec![Request {
            method: HttpMethod::Post,
            url: "http://a".into(),
            body: "{\"a\": 1}".into(),
            ..Default::default()
        }]);
        assert!(matches!(app.handle_key(ctrl('r')), Action::Send(_)));
        app.set_response(Ok(Response {
            status: 200,
            status_text: "OK".into(),
            ..Default::default()
        }));
        assert!(app.status.starts_with("200 OK"), "{}", app.status);
        assert!(app.status.contains("Content-Type"), "{}", app.status);
    }

    #[test]
    fn custom_bindings_add_override_and_disable() {
        let mut app = app_with_config(
            r#"{ "keymap": [
                { "context": "Normal", "bindings": {
                    "q": null,
                    "space w": "app::Save",
                    "ctrl-g": "app::Send",
                    "f2": "app::OpenConfig"
                } },
                { "context": "Normal && Collection", "bindings": { "x": "collection::Delete" } }
            ] }"#,
        );
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::None);
        // 既定のキーは残る
        assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.pending_keys(), "<space>");
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('w'))),
            Action::Save(_)
        ));
        // Space はキー列の 1 打鍵目として使われた
        assert_eq!(app.handle_key(key(KeyCode::F(2))), Action::EditConfig);
        assert!(matches!(app.handle_key(ctrl('g')), Action::Send(_)));

        // コンテキストが合うときだけ効く: URL では x は何もしない
        app.handle_key(key(KeyCode::Char('x')));
        assert_eq!(app.url.text(), "http://a");
        assert_eq!(app.collection.len(), 1);
        app.handle_key(ctrl('h'));
        app.handle_key(key(KeyCode::Char('o')));
        assert_eq!(app.collection.len(), 2);
        app.handle_key(key(KeyCode::Char('x')));
        assert_eq!(app.collection.len(), 1);
    }

    #[test]
    fn custom_sequence_in_command_mode() {
        let mut app = app_with_config(
            r#"{ "keymap": [ { "context": "Command", "bindings": { "j k": "command::Cancel" } } ] }"#,
        );
        app.handle_key(key(KeyCode::Char(':')));
        type_str(&mut app, "jxjjk");
        // 続きが来なかった j は普通の文字として入力される
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.command.text(), "jxj");
    }

    fn app_with_vimrc(lines: &[&str]) -> App {
        let mut app = app_with_config("{}");
        app.set_vimrc(crate::vimrc::parse(lines).unwrap());
        app
    }

    #[test]
    fn vimrc_cmap_and_ignored_imap() {
        let mut app = app_with_vimrc(&["imap jj <Esc>", "cmap jj <Esc>"]);
        type_str(&mut app, ":x");
        assert_eq!(app.command.text(), "x");
        // 1 つ目の j は続きを待つ
        type_str(&mut app, "j");
        assert_eq!(app.command.text(), "x");
        assert_eq!(app.pending_keys(), "j");
        assert!(app.key_deadline().is_some());
        type_str(&mut app, "j");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.command.text(), "x");
        assert_eq!(app.key_deadline(), None);

        // 続きが別のキーなら j はそのまま入力される
        type_str(&mut app, ":jkj");
        assert_eq!(app.command.text(), "jk");
        assert_eq!(app.mode, Mode::Command);
        // タイムアウトでも j として入力される
        assert_eq!(app.key_timeout(), Action::None);
        assert_eq!(app.command.text(), "jkj");
        assert_eq!(app.pending_keys(), "");
        // Normal モードでは j はマッピングされない
        app.handle_key(key(KeyCode::Esc));
        type_str(&mut app, "jj");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.key_deadline(), None);
    }

    #[test]
    fn vimrc_leader_runs_command_line() {
        let mut app = app_with_vimrc(&[
            "let mapleader = ' '",
            "nnoremap <Leader>w :w<CR>",
            "nnoremap <Leader>q :wq<CR>",
            "nnoremap q <Nop>",
        ]);
        app.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(app.pending_keys(), "<space>");
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('w'))),
            Action::Save(_)
        ));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), Action::None);
        // Space の後のタイムアウトは Response ビューで既定の Space (右へ) として動く
        app.set_response(Ok(sample_response("hello")));
        app.focus = Focus::Response;
        type_str(&mut app, "0 ");
        app.key_timeout();
        assert_eq!(app.response_body_view.cursor(), (0, 1));
        app.handle_key(key(KeyCode::Char(' ')));
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('q'))),
            Action::SaveAndQuit(_)
        ));
    }

    #[test]
    fn vimrc_recursive_and_noremap() {
        // map は展開後のキーにもマッピングを適用し、noremap は適用しない
        let mut app = app_with_vimrc(&["nmap X Y", "nmap Y $", "nnoremap Z X"]);
        app.set_response(Ok(sample_response("hello world")));
        app.focus = Focus::Response;
        type_str(&mut app, "X");
        assert_eq!(app.response_body_view.cursor(), (0, 10));
        type_str(&mut app, "0Z");
        // Z → X (マッピングしない) → X は未割り当てなので動かない
        assert_eq!(app.response_body_view.cursor(), (0, 0));

        // 右辺が左辺で始まるときは、最初のキーを再びマッピングしない
        let mut app = app_with_vimrc(&["nmap l lj"]);
        app.set_response(Ok(sample_response("hello\nworld")));
        app.focus = Focus::Response;
        type_str(&mut app, "0l");
        assert_eq!(app.response_body_view.cursor(), (1, 1));

        // 無限に再帰するマッピングは止める
        let mut app = app_with_vimrc(&["nmap a b", "nmap b a"]);
        type_str(&mut app, "a");
        assert!(app.status.contains("Recursive"), "{}", app.status);
        assert!(!app.has_queued_keys());
    }

    #[test]
    fn vimrc_multiple_actions_are_resumed() {
        // 1 つのマッピングで保存と送信: 最初の Action で止まり、残りは resume_keys で
        let mut app = app_with_vimrc(&["nnoremap S :w<CR><C-r>"]);
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('S'))),
            Action::Save(_)
        ));
        assert!(app.has_queued_keys());
        assert!(matches!(app.resume_keys(), Action::Send(_)));
        assert!(!app.has_queued_keys());
    }

    #[test]
    fn vimrc_modes() {
        let mut app = app_with_vimrc(&[
            "vnoremap Y y",
            "onoremap L $",
            "cnoremap <C-a> config",
            "map! <C-l> !",
            "set notimeout",
        ]);
        app.set_response(Ok(sample_response("http://a")));
        app.focus = Focus::Response;
        // オペレータの後: yL で行末までヤンク
        type_str(&mut app, "0wy");
        assert_eq!(copied(app.handle_key(key(KeyCode::Char('L')))), "://a");
        // : コマンドライン (cnoremap / map! の両方が効く)
        type_str(&mut app, ":");
        app.handle_key(ctrl('a'));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::EditConfig);
        type_str(&mut app, ":q");
        app.handle_key(ctrl('l'));
        assert_eq!(app.command.text(), "q!");
        app.handle_key(key(KeyCode::Esc));
        // Visual
        type_str(&mut app, "0vl");
        assert_eq!(copied(app.handle_key(key(KeyCode::Char('Y')))), "ht");
        // notimeout: 待ち時間なし (続きのキーが無いマッピングでは待たない)
        assert_eq!(app.key_deadline(), None);
    }

    #[test]
    fn operators_follow_rebound_keys() {
        // y を無効にして x をヤンクオペレータに、L を行末へのモーションにする
        let mut app = app_with_config(
            r#"{ "keymap": [ { "context": "Normal && TextView", "bindings": {
                "y": null,
                "x": "vim::Yank",
                "shift-l": "vim::MoveToLineEnd"
            } } ] }"#,
        );
        app.set_response(Ok(sample_response("http://a")));
        app.focus = Focus::Response;
        type_str(&mut app, "0wy");
        assert_eq!(app.pending_keys(), "");
        type_str(&mut app, "x");
        assert_eq!(app.pending_keys(), "x");
        assert_eq!(copied(app.handle_key(key(KeyCode::Char('L')))), "://a");
        type_str(&mut app, "x");
        assert_eq!(copied(app.handle_key(key(KeyCode::Char('x')))), "http://a");
        // g の途中でも Ctrl+C は効く
        type_str(&mut app, "g");
        assert_eq!(app.handle_key(ctrl('c')), Action::Quit);
    }

    fn copied(action: Action) -> String {
        match action {
            Action::Copy(text) => text,
            other => panic!("Copy ではない: {other:?}"),
        }
    }

    #[test]
    fn visual_yank_in_response_copies_to_clipboard() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("hello world\nsecond line")));
        app.focus = Focus::Response;
        assert_eq!(app.response_body_view.cursor(), (0, 0));

        // 文字単位: w で world の先頭、v e で world を選択
        type_str(&mut app, "wve");
        assert_eq!(app.mode, Mode::Visual);
        let sel = app.selection().unwrap();
        assert_eq!((sel.start, sel.end, sel.linewise), ((0, 6), (0, 10), false));
        assert!(sel.contains(0, 6) && sel.contains(0, 10) && !sel.contains(0, 5));
        let action = app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(copied(action), "world");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.response_body_view.cursor(), (0, 6));
        assert!(app.status.contains("5 characters"));

        // 行単位: V j で 2 行
        type_str(&mut app, "Vj");
        assert!(app.selection().unwrap().linewise);
        let action = app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(copied(action), "hello world\nsecond line");

        // 行をまたぐ文字単位の選択と、o で反対側の端へ
        type_str(&mut app, "ggwvj0o");
        assert_eq!(app.response_body_view.cursor(), (0, 6));
        let action = app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(copied(action), "world\ns");

        // Esc や v で選択を解除できる
        type_str(&mut app, "v");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Normal);
        type_str(&mut app, "vv");
        assert_eq!(app.mode, Mode::Normal);
        type_str(&mut app, "vV");
        assert!(app.selection().unwrap().linewise);
        type_str(&mut app, "V");
        assert_eq!(app.mode, Mode::Normal);

        // Headers タブ: yy / yw などのヤンクもクリップボードに入る
        app.handle_key(key(KeyCode::Tab));
        type_str(&mut app, "y");
        let action = app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(copied(action), "content-type: application/json");
        type_str(&mut app, "y");
        let action = app.handle_key(key(KeyCode::Char('e')));
        assert_eq!(copied(action), "content");
    }

    #[test]
    fn read_only_views_cannot_be_modified() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("hello world\nsecond line")));
        let curl = app.curl_view.text();
        assert!(curl.contains("'https://httpbin.org/get'"));

        for (focus, setup) in [
            (Focus::Response, ResponseTab::Body as u8),
            (Focus::Response, ResponseTab::Headers as u8),
            (Focus::Request, 2),
        ] {
            app.focus = focus;
            match (focus, setup) {
                (Focus::Response, 0) => app.response_tab = ResponseTab::Body,
                (Focus::Response, _) => app.response_tab = ResponseTab::Headers,
                _ => app.request_tab = RequestTab::Curl,
            }
            // Normal モードの編集キー、Visual モード中の編集キーのどちらも効かない
            for keys in [
                "x", "X", "dd", "dw", "D", "cc", "cw", "C", "s", "S", "rZ", "p", "P",
            ] {
                type_str(&mut app, keys);
                assert_eq!(app.mode, Mode::Normal, "{keys}");
            }
            for keys in ["i", "a", "I", "A", "o", "O"] {
                type_str(&mut app, keys);
                type_str(&mut app, "zz");
                assert_eq!(app.mode, Mode::Normal, "{keys}");
            }
            for keys in ["x", "d", "c", "s", "rZ", "p", "i", "A", "J"] {
                type_str(&mut app, "v");
                type_str(&mut app, keys);
                assert_eq!(app.mode, Mode::Visual, "{keys}");
                app.handle_key(key(KeyCode::Esc));
            }
            app.handle_event(Event::Paste("pasted".into()));
            assert_eq!(app.response_body_view.text(), "hello world\nsecond line");
            assert_eq!(
                app.response_headers_view.text(),
                "content-type: application/json"
            );
            assert_eq!(app.curl_view.text(), curl);
        }
        assert_eq!(app.url.text(), "https://httpbin.org/get");
        assert_eq!(app.body.text(), "");
    }

    #[test]
    fn curl_tab_selects_and_copies_whole_command() {
        let mut app = App::new(vec![Request {
            url: "http://a".into(),
            headers: vec![KeyValue::new("X", "1")],
            ..Default::default()
        }]);
        app.focus = Focus::Request;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.request_tab, RequestTab::Curl);
        let curl = curl::to_curl(&app.current_request());
        assert!(curl.lines().count() > 1);
        type_str(&mut app, "ggVG");
        let action = app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(copied(action), curl);

        // リクエストが変わると表示も追従し、カーソルは先頭に戻る
        type_str(&mut app, "G");
        app.handle_key(ctrl('k')); // URL ペインでメソッドを変更
        app.handle_key(key(KeyCode::Char('m')));
        assert!(app.curl_view.text().contains("-X POST"));
        assert_eq!(app.curl_view.cursor(), (0, 0));
    }

    #[test]
    fn visual_mode_ends_when_response_is_replaced() {
        let mut app = App::new(vec![]);
        app.set_response(Ok(sample_response("abc")));
        app.focus = Focus::Response;
        type_str(&mut app, "v");
        assert_eq!(app.mode, Mode::Visual);
        app.set_response(Ok(sample_response("xyz")));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.selection(), None);
        // レスポンスが無いときは Visual モードに入れない
        app.set_response(Err("boom".into()));
        type_str(&mut app, "v");
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn params_edits_sync_to_url_and_support_toggle() {
        let mut app = App::new(vec![Request {
            url: "https://example.com/search#top".into(),
            ..Default::default()
        }]);
        app.handle_key(ctrl('j')); // Request (Params)
        assert_eq!(app.request_tab, RequestTab::Params);
        app.apply_external_edit(TextField::Params, "q=hello world\nlang=日本\n");

        assert_eq!(
            app.url.text(),
            "https://example.com/search?q=hello+world&lang=%E6%97%A5%E6%9C%AC#top"
        );
        assert!(
            app.curl_view
                .text()
                .contains("https://example.com/search?q=hello+world&lang=%E6%97%A5%E6%9C%AC#top")
        );

        // 先頭に # を付けて 2 行目を無効化すると URL からも外れる
        app.apply_external_edit(TextField::Params, "q=hello world\n# lang=日本\n");
        assert_eq!(
            app.url.text(),
            "https://example.com/search?q=hello+world#top"
        );

        // 2 行目を再度有効化すると URL にも戻る
        app.apply_external_edit(TextField::Params, "q=hello world\nlang=日本\n");
        assert_eq!(
            app.url.text(),
            "https://example.com/search?q=hello+world&lang=%E6%97%A5%E6%9C%AC#top"
        );

        // 送信・保存される Request はクエリを重複させない
        let Action::Send(req) = app.handle_key(ctrl('r')) else {
            panic!("expected Send");
        };
        assert_eq!(req.url, "https://example.com/search#top");
        assert_eq!(
            req.full_url().unwrap().as_str(),
            "https://example.com/search?q=hello+world&lang=%E6%97%A5%E6%9C%AC#top"
        );
        assert!(app.status.contains("q=hello+world"), "{}", app.status);
    }

    #[test]
    fn url_edits_sync_to_params_preserving_disabled_lines() {
        let mut app = App::new(vec![Request {
            url: "https://example.com/search".into(),
            params: vec![KeyValue::new("q", "rust"), KeyValue::disabled("page", "2")],
            ..Default::default()
        }]);
        // 読み込み時点で URL 欄にも有効な Params が反映されている
        assert_eq!(app.url.text(), "https://example.com/search?q=rust");
        assert_eq!(app.params.text(), "q=rust\n# page=2");

        // URL 欄にクエリを追記すると Params 欄にも反映され、# page=2 は残る
        app.apply_external_edit(
            TextField::Url,
            "https://example.com/search?q=rust&lang=%E6%97%A5%E6%9C%AC\n",
        );
        assert_eq!(app.params.text(), "q=rust\n# page=2\nlang=日本");

        // ベース URL だけ編集しても Params 欄の空行や書式を壊さない
        app.params.set_text("q = rust\n\n# page=2\nlang=日本");
        app.last_synced_params = app.params.text();
        app.apply_external_edit(
            TextField::Url,
            "http://example.com/search?q=rust&lang=%E6%97%A5%E6%9C%AC\n",
        );
        assert_eq!(app.params.text(), "q = rust\n\n# page=2\nlang=日本");

        // URL を丸ごと差し替えると Params 欄に展開され、無効行は残る
        app.apply_external_edit(
            TextField::Url,
            "https://api.example.com/v2?a=1&b=hello%20world\n",
        );
        assert_eq!(app.params.text(), "a=1\n# page=2\nb=hello world");
    }

    #[test]
    fn load_selected_and_external_edit_sync_url_and_params() {
        // 既存データに URL クエリと Params の両方がある場合も統合して重複させない
        let mut app = App::new(vec![Request {
            url: "https://example.com/search?x=1".into(),
            params: vec![KeyValue::new("q", "rust"), KeyValue::disabled("off", "1")],
            ..Default::default()
        }]);
        assert_eq!(app.url.text(), "https://example.com/search?x=1&q=rust");
        assert_eq!(app.params.text(), "x=1\nq=rust\n# off=1");
        assert_eq!(
            app.current_request().full_url().unwrap().as_str(),
            "https://example.com/search?x=1&q=rust"
        );

        // 外部エディタで URL を更新すると Params にも反映される
        app.apply_external_edit(TextField::Url, "https://example.com/search?k=v\n");
        assert_eq!(app.params.text(), "k=v\n# off=1");
        assert_eq!(app.collection[0].url, "https://example.com/search");
        assert_eq!(app.collection[0].params.len(), 2);

        // 外部エディタで Params を更新すると URL にも反映される
        app.apply_external_edit(TextField::Params, "k=v2\n# off=1\nextra=3\n");
        assert_eq!(app.url.text(), "https://example.com/search?k=v2&extra=3");
        assert_eq!(
            app.collection[0].full_url().unwrap().as_str(),
            "https://example.com/search?k=v2&extra=3"
        );
    }
}
