//! アプリ本体を擬似端末で動かし、ペインに埋め込んだエディタで編集できることを確かめる。
//! vim / nvim が入っていない環境では、そのエディタの確認を飛ばす。
#![cfg(unix)]

use std::{path::Path, time::Duration};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use curl_tui::{collection, embed::EmbeddedEditor, model::Request};

const SIZE: (u16, u16) = (110, 34);

/// 擬似端末で動いている curl_tui。
struct Tui {
    term: EmbeddedEditor,
    dir: tempfile::TempDir,
}

impl Tui {
    async fn start(editor: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.jsonc");
        std::fs::write(&config, "{ \"lang\": \"en\" }\n").unwrap();
        let collection_path = dir.path().join("collection.json");
        let request = Request {
            name: "Demo".into(),
            url: "https://example.com/users".into(),
            ..Default::default()
        };
        collection::save(&collection_path, &[request]).unwrap();
        // env コマンドを挟んで、この端末だけの環境変数を渡す
        let args = [
            format!("CURL_TUI_CONFIG={}", config.display()),
            format!("VISUAL={editor}"),
            env!("CARGO_BIN_EXE_curl_tui").to_string(),
            collection_path.display().to_string(),
        ];
        let term = EmbeddedEditor::spawn("env", &args.map(Into::into), SIZE).unwrap();
        let mut tui = Self { term, dir };
        tui.wait_for("NORMAL").await;
        tui
    }

    fn screen(&self) -> String {
        self.term.screen().contents()
    }

    async fn wait_until(&mut self, what: &str, cond: impl Fn(&str) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !cond(&self.screen()) {
            let update = tokio::time::timeout_at(deadline, self.term.update()).await;
            assert!(
                update.is_ok() && !self.term.exited(),
                "waiting for {what}:\n{}",
                self.screen()
            );
        }
    }

    async fn wait_for(&mut self, text: &str) {
        self.wait_until(text, |s| s.contains(text)).await;
    }

    fn keys(&self, text: &str) {
        for c in text.chars() {
            let (code, mods) = match c {
                '\n' => (KeyCode::Enter, KeyModifiers::NONE),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                '\x1b' => (KeyCode::Esc, KeyModifiers::NONE),
                '\x17' => (KeyCode::Char('w'), KeyModifiers::CONTROL),
                c => (KeyCode::Char(c), KeyModifiers::NONE),
            };
            self.term.send_key(KeyEvent::new(code, mods));
        }
    }

    /// エディタを開き、画面に `ready` が出るのを待つ。
    async fn open(&mut self, keys: &str, ready: &str) {
        self.keys(keys);
        self.wait_for(" EDIT ").await;
        self.wait_for(ready).await;
    }

    /// 挿入モードで打った直後の Esc が、次のキーと合わせて Alt と解釈されるのを防ぐ。
    async fn escape(&self) {
        self.keys("\x1b");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    async fn close(&mut self, command: &str) {
        self.keys(command);
        self.wait_for("NORMAL").await;
    }
}

fn installed(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| Path::new(&dir).join(program).is_file())
    })
}

async fn edits_every_field(editor: &str) {
    let mut tui = Tui::start(editor).await;

    // URL: 周りのペインは見えたまま
    tui.open("2i", "~").await;
    for pane in ["[1] Collection", "[3] Request", "[4] Response"] {
        assert!(tui.screen().contains(pane), "{pane}:\n{}", tui.screen());
    }
    tui.keys("A/42?q=1");
    tui.escape().await;
    tui.close(":wq\n").await;
    tui.wait_for("https://example.com/users/42?q=1").await;

    // Params / Headers / Body
    tui.open("3i", "~").await;
    tui.wait_for("q").await;
    tui.keys("Gopage: 2");
    tui.escape().await;
    tui.close(":wq\n").await;
    tui.wait_for("page").await;
    tui.open("\ti", "~").await;
    tui.keys("ggOX-Name: 日本語");
    tui.escape().await;
    tui.wait_for("X-Name: 日本語").await;
    tui.close(":wq\n").await;
    tui.wait_for("X-Name: 日本語").await;

    // :q! は変更を捨てる
    tui.open("i", "~").await;
    tui.keys("ggOX-Discarded: 1");
    tui.escape().await;
    tui.wait_for("X-Discarded").await;
    tui.close(":q!\n").await;
    tui.wait_until("discard", |s| !s.contains("X-Discarded"))
        .await;

    tui.open("\ti", "~").await;
    tui.keys("i{\"id\": 7}");
    tui.escape().await;
    tui.close(":wq\n").await;
    tui.wait_for("{\"id\": 7}").await;
    // Headers に戻る
    tui.term
        .send_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    tui.wait_for("X-Name").await;

    // 全画面表示のまま編集し、大きさを変えても追従する
    tui.keys("\x17z");
    tui.wait_until("zoom", |s| !s.contains("[1] Collection"))
        .await;
    tui.open("i", "X-Name").await;
    tui.term.resize(SIZE.0 - 30, SIZE.1 - 10);
    tui.wait_until("resize", |s| s.lines().count() <= 24 && s.contains(":wq"))
        .await;
    tui.close(":q!\n").await;

    // 設定ファイル
    tui.keys("\x17z");
    tui.wait_for("[1] Collection").await;
    tui.open(":config\n", " Config ").await;
    tui.wait_for("lang").await;
    tui.keys(":%s/\"en\"/\"ja\"/\n");
    tui.keys(":wq\n");
    tui.wait_for("設定を反映しました").await;
    let config = std::fs::read_to_string(tui.dir.path().join("config.jsonc")).unwrap();
    assert!(config.contains("\"ja\""), "{config}");
}

#[tokio::test]
async fn edits_in_pane_with_nvim() {
    if installed("nvim") {
        edits_every_field("nvim --clean").await;
    }
}

#[tokio::test]
async fn edits_in_pane_with_vim() {
    if installed("vim") {
        edits_every_field("vim --clean").await;
    }
}

#[tokio::test]
async fn missing_editor_is_reported() {
    let mut tui = Tui::start("/nonexistent/nvim").await;
    tui.keys("2i");
    tui.wait_for("Cannot launch the editor").await;
    assert!(tui.screen().contains("NORMAL"));
}
