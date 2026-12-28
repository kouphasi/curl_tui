//! ペインに埋め込むエディタ (vi / vim / nvim)。
//!
//! 擬似端末 (PTY) の中でエディタを動かし、出力を端末エミュレータ (`vt100`) で解釈して
//! 画面の状態を持つ。描画は `ui`、キー入力の変換は `embed::keys` が受け持つ。

pub mod keys;

use std::{
    ffi::OsString,
    io::{Read, Write},
    num::NonZeroU16,
    path::Path,
    sync::mpsc as std_mpsc,
    thread,
};

use anyhow::{Context, Result};
use crossterm::event::{KeyEvent, MouseEvent};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::layout::Rect;
use tokio::sync::mpsc;

/// 外側の端末を示す環境変数。エディタの直接の端末はこのアプリなので引き継がない
/// (引き継ぐと、kitty の画像表示など `vt100` が解釈できない機能を使おうとする)。
const HOST_TERMINAL_VARS: &[&str] = &[
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "VTE_VERSION",
    "XTERM_VERSION",
    "KITTY_WINDOW_ID",
    "ITERM_SESSION_ID",
    "WEZTERM_PANE",
    "GHOSTTY_RESOURCES_DIR",
    "KONSOLE_VERSION",
];

/// ペインに埋め込めるエディタか。ほかのエディタは TUI を抜けて全画面で開く。
pub fn supports(program: &str) -> bool {
    let name = Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(name.as_str(), "vi" | "vim" | "nvim")
}

enum Output {
    Data(Vec<u8>),
    Exited,
}

/// `vt100` が返答しない、エディタから端末への問い合わせに答える。
#[derive(Default)]
struct Responder {
    replies: Vec<u8>,
}

impl vt100::Callbacks for Responder {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, c, first) {
            // DA1: VT220 相当 + カラー
            (None, 'c', 0) => self.replies.extend(b"\x1b[?62;22c"),
            (None, 'n', 5) => self.replies.extend(b"\x1b[0n"),
            (None, 'n', 6) => {
                let (row, col) = screen.cursor_position();
                self.replies
                    .extend(format!("\x1b[{};{}R", row + 1, col + 1).bytes());
            }
            _ => {}
        }
    }
}

pub struct EmbeddedEditor {
    parser: vt100::Parser<Responder>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    input: std_mpsc::Sender<Vec<u8>>,
    output: mpsc::UnboundedReceiver<Output>,
    exited: bool,
}

impl EmbeddedEditor {
    /// `program` を指定した大きさ (幅, 高さ) の擬似端末で起動する。
    pub fn spawn(program: &str, args: &[OsString], (width, height): (u16, u16)) -> Result<Self> {
        let size = pty_size(width, height);
        let pair = native_pty_system().openpty(size)?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        // 指定しないとホームディレクトリで起動してしまう
        cmd.cwd(std::env::current_dir()?);
        cmd.env("TERM", "xterm-256color");
        for name in HOST_TERMINAL_VARS {
            cmd.env_remove(name);
        }
        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer().context("PTY writer")?;

        // エディタの応答を待つ間も UI を止めないよう、読み書きは専用スレッドで行う
        let (output_tx, output) = mpsc::unbounded_channel();
        let data_tx = output_tx.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                if data_tx.send(Output::Data(buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        });
        // エディタが残したプロセスが PTY を開いたままでも終了に気付けるよう、本体を待つ
        thread::spawn(move || {
            let _ = child.wait();
            let _ = output_tx.send(Output::Exited);
        });
        let (input, input_rx) = std_mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            for bytes in input_rx {
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });

        Ok(Self {
            parser: vt100::Parser::new_with_callbacks(
                non_zero(size.rows),
                non_zero(size.cols),
                0,
                Responder::default(),
            ),
            master: pair.master,
            killer,
            input,
            output,
            exited: false,
        })
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    /// 次の出力を待ち、届いている分をまとめて画面に反映する。
    pub async fn update(&mut self) {
        // 途中で中断されても、受け取った出力は失われない (await はここだけ)
        let mut next = Some(self.output.recv().await.unwrap_or(Output::Exited));
        while let Some(output) = next {
            match output {
                Output::Data(bytes) => self.parser.process(&bytes),
                Output::Exited => {
                    self.exited = true;
                    break;
                }
            }
            next = self.output.try_recv().ok();
        }
        let replies = std::mem::take(&mut self.parser.callbacks_mut().replies);
        self.send(replies);
    }

    /// 表示領域に合わせて端末の大きさを変える (変わらなければ何もしない)。
    /// 変えたときは `true` を返す。
    pub fn resize(&mut self, width: u16, height: u16) -> bool {
        let size = pty_size(width, height);
        let (rows, cols) = (non_zero(size.rows), non_zero(size.cols));
        if width == 0 || height == 0 || self.screen().size() == (rows, cols) {
            return false;
        }
        self.parser.set_size(rows, cols);
        let _ = self.master.resize(size);
        true
    }

    pub fn send_key(&self, key: KeyEvent) {
        if let Some(bytes) = keys::encode_key(key, self.screen().application_cursor()) {
            self.send(bytes);
        }
    }

    pub fn send_paste(&self, text: &str) {
        self.send(keys::encode_paste(text, self.screen().bracketed_paste()));
    }

    /// `area` はエディタを描いている領域。領域の外の操作は無視する。
    pub fn send_mouse(&self, mouse: MouseEvent, area: Rect) {
        let screen = self.screen();
        if let Some(bytes) = keys::encode_mouse(
            mouse,
            area,
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding(),
        ) {
            self.send(bytes);
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            // 送信の失敗はエディタの終了を意味し、`update` 側で検知する
            let _ = self.input.send(bytes);
        }
    }
}

impl Drop for EmbeddedEditor {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.killer.kill();
        }
    }
}

fn non_zero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn pty_size(width: u16, height: u16) -> PtySize {
    PtySize {
        // 極端に小さいと vt100 とエディタの双方が想定外の動きをする
        rows: height.max(2),
        cols: width.max(2),
        pixel_width: 0,
        pixel_height: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_only_vi_family() {
        for program in ["vi", "vim", "/opt/homebrew/bin/nvim", "nvim"] {
            assert!(supports(program), "{program}");
        }
        for program in ["code", "gvim", "nano", "notepad", ""] {
            assert!(!supports(program), "{program}");
        }
    }

    #[test]
    fn answers_terminal_queries() {
        let mut parser =
            vt100::Parser::new_with_callbacks(non_zero(5), non_zero(10), 0, Responder::default());
        parser.process(b"\x1b[2;3H\x1b[6n\x1b[c");
        assert_eq!(parser.callbacks().replies, b"\x1b[2;3R\x1b[?62;22c");
    }
}
