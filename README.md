# curl_tui

Rust で作った Postman 風の TUI HTTP クライアントです。

- TUI: [Ratatui](https://ratatui.rs)
- Backend: crossterm
- Async Runtime: Tokio (HTTP は reqwest + rustls)

## 機能

- メソッド切り替え (GET / POST / PUT / PATCH / DELETE / HEAD / OPTIONS)
- URL・クエリパラメータ・ヘッダ・ボディを `$EDITOR` で編集 (vi / vim / nvim はペイン内に埋め込んで表示。`i` / `Enter` / `Ctrl+G` / `:edit` で開き、保存して閉じると反映。`#` で始まる行は無効化、URL 欄と Params 欄のクエリは双方向に自動同期)
- Params / Headers / Body の書式チェック (エディタを閉じた後と送信前。壊れた JSON や `:` のないヘッダ行などを行番号付きで知らせる)
- 非同期送信 (UI をブロックしない / スピナー表示 / 30 秒タイムアウト)
- レスポンスのステータス・所要時間・サイズ・ヘッダ表示、JSON の自動整形
- HTML レスポンスのプレビュー (Preview タブ。ヘッドレス Chromium で描画し、kitty graphics protocol で端末に表示)
- リクエストに対応する curl コマンドの表示 (cURL タブ、bash / zsh / sh 向け)
- クリップボードへのコピー (テキスト欄は `y` で全文コピー、cURL タブとレスポンスの Body / Headers は Visual モード `v` / `V` → `y` や `yy` などで選択コピー)
- コレクション管理 (新規 / 複製 / 削除 / 名前変更) と JSON ファイルへの保存
- `.http` / `.rest` ファイル (VS Code REST Client / JetBrains HTTP Client 形式) の取り込み (`curl_tui api.http`)
- キーバインドのカスタマイズ (JSONC の設定ファイル。`:config` でエディタが開き (vi / vim / nvim は埋め込み)、保存して閉じると反映)
- 表示言語は英語 (既定) / 日本語 (設定ファイルに `"lang": "ja"`)
- マウス操作 (クリックでペイン / リクエスト / タブを選択、cURL / Response ビューではカーソル位置を選択、ホイールでスクロール)
- ブラケットペースト対応、日本語などの全角文字の入力に対応 (`:` コマンドライン・リクエスト名の入力)

## インストール

[Releases](https://github.com/kouphasi/curl_tui/releases) から OS に合ったファイルをダウンロードして展開し、
中の `curl_tui` (Windows は `curl_tui.exe`) を PATH の通った場所に置いてください。

| OS | ファイル |
| --- | --- |
| Linux (x86_64) | `curl_tui-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux (ARM64) | `curl_tui-<version>-aarch64-unknown-linux-musl.tar.gz` |
| macOS (Apple Silicon) | `curl_tui-<version>-aarch64-apple-darwin.tar.gz` |
| macOS (Intel) | `curl_tui-<version>-x86_64-apple-darwin.tar.gz` |
| Windows (x86_64) | `curl_tui-<version>-x86_64-pc-windows-msvc.zip` |

```sh
tar xzf curl_tui-0.2.1-x86_64-unknown-linux-musl.tar.gz
sudo mv curl_tui-0.2.1-x86_64-unknown-linux-musl/curl_tui /usr/local/bin/
```

Linux 版は musl で静的リンクしているので、glibc のバージョンに関係なく動きます。
macOS でダウンロードしたバイナリが「開発元を検証できない」とブロックされる場合は
`xattr -d com.apple.quarantine curl_tui` を実行してください。

ソースからビルドする場合は `cargo install --path .` でインストールできます。

### ダウンロードしたファイルの検証

0.3.1 より後のリリースには、GitHub Actions でビルドしたことを証明する attestation が付いています。
[GitHub CLI](https://cli.github.com/) があれば、checksum を控えておかなくても検証できます。

```sh
gh attestation verify curl_tui-<version>-x86_64-unknown-linux-musl.tar.gz \
  --repo kouphasi/curl_tui \
  --signer-workflow kouphasi/curl_tui/.github/workflows/release.yml \
  --source-ref refs/tags/<version>
```

`--source-ref` で、そのバージョンのタグからビルドされたことまで確認します。
検証の対象は配布している `.tar.gz` / `.zip` で、展開後のバイナリではありません。

## 使い方

```sh
cargo run --release                   # 既定: ~/.config/curl_tui/collection.json
cargo run --release -- my_api.json    # 保存先ファイルを指定
cargo run --release -- api.http       # .http ファイルのリクエストを取り込んで起動
cargo run --release -- my_api.json a.http b.rest  # 指定したコレクションに複数ファイルを取り込む
```

### `.http` ファイルの取り込み

拡張子が `.http` / `.rest` のファイルを引数に渡すと、中のリクエストをコレクションの末尾に追加し、
取り込んだ最初のリクエストを選択した状態で起動します (コレクションが初期状態なら置き換えます)。
取り込んだだけではファイルに保存されないので、残したい場合は `:w` で保存してください。

```http
@host = https://httpbin.org

### Get with query
GET {{host}}/get?q=rust HTTP/1.1
Accept: application/json

### Create item
POST {{host}}/post
Content-Type: application/json

{"name": "taro"}
```

- `###` でリクエストを区切り、後ろの文字列がリクエスト名になります (`# @name xxx` / `// @name xxx` でも可)
- `@name = value` のファイル変数を `{{name}}` で参照できます (`{{$guid}}` などのシステム変数や未定義の変数はそのまま残ります)
- リクエスト行は `METHOD URL [HTTP/1.1]`。メソッドを省略すると GET。`?` / `&` で始まる次の行はクエリの続きとして扱います
- ボディを `< ./file.json` と書くとファイルの中身を読み込みます (`<@ ./file.json` なら変数も展開)。パスは `.http` ファイルからの相対パス
- `#` / `//` のコメント行、JetBrains のスクリプト (`< {% %}` / `> {% %}`) や出力先指定 (`>> file`) は読み飛ばします
- 対応していないメソッド (TRACE など) や書式の誤りがあれば、行番号付きのエラーを表示して起動しません

### キー操作

Vim 風の操作感になっています。テキスト欄 (URL / Params / Headers / Body) の編集はすべて `$EDITOR` で行い、vi / vim / nvim ならペイン内に埋め込んで表示します。モードは **NORMAL** / **VISUAL** (cURL・Response 用) / **COMMAND** / **EDIT** (埋め込んだエディタの操作中) で、コマンドラインとリクエスト名入力はバーカーソル、それ以外はブロックカーソルで表示されます (**EDIT** ではエディタの指定に従います)。

#### 全体

| キー | 動作 |
| --- | --- |
| `1` / `2` / `3` / `4` | ペインへ移動 (`[1]` Collection / `[2]` URL / `[3]` Request / `[4]` Response) |
| `Ctrl+H` / `Ctrl+J` / `Ctrl+K` / `Ctrl+L` | ペイン移動 (左 / 下 / 上 / 右) |
| `Ctrl+W` `h`/`j`/`k`/`l` | ペイン移動 (`Ctrl+W w` / `W` で順送り / 逆送り) |
| `Shift+Esc` / `Ctrl+W z` | 選択中のペインを全画面表示 / 元に戻す |
| `Ctrl+R` / `F5` / `:send` | 送信 |
| `:w` / `:q` / `:wq` (`:x`) | 保存 / 終了 / 保存して終了 (`Ctrl+S` でも保存) |
| `m` / `M` | (URL ペイン) メソッド切り替え |
| `Tab` / `Shift+Tab` | タブ切り替え (Request / Response ペイン) |
| `?` | ヘルプ |
| `i` / `Enter` / `Ctrl+G` / `:edit` (`:e`) | 選択中のテキスト欄 (URL / Params / Headers / Body) を `$EDITOR` で開き、保存して閉じると反映 |
| `:config` | キーバインドの設定ファイルをエディタで開く |
| `q` / `Ctrl+C` | 終了 |

#### マウス

| 操作 | 動作 |
| --- | --- |
| ペインをクリック | そのペインにフォーカス |
| Collection のリクエストをクリック | リクエストを選択 |
| タブ (Params / Headers / Body / cURL、Body / Headers / Preview) をクリック | タブ切り替え |
| cURL タブ・Response の Body / Headers をクリック | クリックした位置にカーソルを移動 |
| Request / Response 上でホイール | スクロール |

マウス操作を受け取るため、端末の文字選択 (コピー) は `Shift` を押しながらドラッグしてください
(端末によっては `Option` / `Alt`)。

ペインは左に Collection、右に上から URL → Request → Response と並んでいます。
Collection から `Ctrl+L` で戻ると、直前にいた右側のペインに戻ります。

`Shift+Esc` は kitty keyboard protocol に対応した端末 (kitty / Ghostty / WezTerm / foot など) で使えます。
それ以外の端末では `Shift+Esc` が `Esc` と区別できないため、`Ctrl+W z` を使ってください。
全画面表示中もペイン移動はでき、移動先のペインが全画面で表示されます。

#### テキスト欄 (URL / Params / Headers / Body)

テキスト欄にはカーソルを表示せず、編集はすべて `$EDITOR` で行います。

| キー | 動作 |
| --- | --- |
| `i` `a` `I` `A` `o` `O` `s` `S` `c` `C` `Enter` `Ctrl+G` / `:edit` | 欄の内容を `$EDITOR` で開く。保存して閉じると反映。Body は中身に応じて `.json` / `.html` / `.xml` の一時ファイルになるのでハイライトが効く |
| `y` / `Y` | 欄の全文をクリップボードにコピー |
| `j` `k` / `↓` `↑` / `Ctrl+E` `Ctrl+Y` | (Params / Headers / Body) 1 行スクロール |
| `Ctrl+D` / `Ctrl+U`, `Ctrl+F` / `Ctrl+B` (`PgDn` / `PgUp`) | (Params / Headers / Body) 半ページ / 1 ページ送り |
| `gg` / `G` (`Home` / `End`) | (Params / Headers / Body) 先頭 / 末尾へ |

- `$VISUAL` / `$EDITOR` が vi / vim / nvim なら、エディタは編集する欄のペインの中で動きます。普段の設定やプラグインもそのまま使えます。それ以外のエディタは TUI を一時的に抜けて開きます。
- 埋め込んだエディタの操作中はキー入力をすべてエディタに渡します。`:wq` で反映して閉じ、`:q!` で変更を捨てて閉じます。例外は `Shift+Esc` で、ペインの全画面表示を切り替えます (`Shift+Esc` を使えない端末では、エディタを開く前に `Ctrl+W z` で全画面にしてください)。
- URL 欄は編集している間だけペインが高くなります。
- URL 欄は 1 行のため先頭から表示し、はみ出した部分は切り捨てます (全文は `$EDITOR` か cURL タブで確認できます)。
- Params / Headers / Body をスクロールした状態で `$EDITOR` を開くと、表示中の先頭行から開きます (書式エラーがある場合はエラーの行から開きます)。

#### 選択とコピー (Visual モード: cURL / Response)

編集できない cURL タブと Response の Body / Headers タブで使えます。

| キー | 動作 |
| --- | --- |
| `v` / `V` | 文字単位 / 行単位の選択を始める (もう一度押すと解除、`v` ⇔ `V` で切り替え) |
| `h` `j` `k` `l`, `w` `b` `e`, `0` `^` `$`, `gg` `G` | 選択範囲を伸縮 |
| `o` | 選択範囲の反対側の端へカーソルを移す |
| `y` | 選択範囲をクリップボードにコピーして Normal に戻る |
| `Esc` | 選択を解除 |

- キーは設定ファイルで変えられます (コンテキスト `Visual` / `TextView`、コマンド `vim::Visual` / `vim::VisualLine` / `vim::VisualSwapEnds` / `vim::Yank`)。
- Normal モードの `yy` `yw` `y$` `Y` などのヤンクもクリップボードにコピーされます。
- コピーは OS のコピーコマンド (macOS: `pbcopy`、Wayland: `wl-copy`、X11: `xclip` / `xsel`) と、
  端末への OSC 52 エスケープシーケンスの両方で行います。SSH 越しや Windows では OSC 52 に対応した端末
  (kitty / Ghostty / WezTerm / iTerm2 / Windows Terminal など) が必要です。tmux では `set -g set-clipboard on` にしてください。

#### Collection / Response

| キー | 動作 |
| --- | --- |
| `j` / `k`, `gg` / `G` | (Collection) 選択移動 |
| `o` (`n`) / `O` | (Collection) 下 / 上に新規作成 |
| `yy` / `dd` / `p` / `P` | (Collection) ヤンク / 削除 / 貼り付け (`yyp` で複製) |
| `r`, `Enter` / `l` | (Collection) 名前変更、URL ペインへ |
| `h` `j` `k` `l`, `w` `b` `e`, `0` `^` `$`, `gg` `G` | (Response の Body / Headers) カーソル移動 (画面端でスクロール) |
| `v` / `V` → `y`, `yy` など | (Response の Body / Headers) 選択 / クリップボードにコピー |
| `Ctrl+E` / `Ctrl+Y` | (Response) 1 行スクロール |
| `Ctrl+D` / `Ctrl+U`, `Ctrl+F` / `Ctrl+B` | (Response) 半ページ / 1 ページ送り |
| `j` / `k`, `gg` / `G` | (Preview タブ) スクロール、先頭 / 末尾 |
| `Tab` / `Shift+Tab` | (Response) Body / Headers / Preview タブ切り替え (Preview は HTML のときだけ) |
| `+` / `-` / `0` | (Preview タブ) 拡大 / 縮小 / 倍率リセット |

入力途中のキー (`y`, `g`, `^W` など) はヘッダ行の右端に表示されます。`Esc` で取り消せます。

## 表示言語

画面やメッセージの言語は英語 (既定) と日本語から選べます。設定ファイル
`~/.config/curl_tui/config.jsonc` (`XDG_CONFIG_HOME` があればその下。`:config` で開けます) に
`"lang"` を書いてください。

```jsonc
{
  "lang": "ja"   // "en" (既定) または "ja"
}
```

保存してエディタを終了すると、その場で切り替わります。設定ファイル後半のリファレンス (コメント) も、
次に `:config` で開いたときにその言語で書き直されます。

## キーバインドの設定

キーバインドは `~/.config/curl_tui/config.jsonc` (`XDG_CONFIG_HOME` があればその下) で変更できます。
何も書かなければ上の表の既定のキーのままです。

1. TUI で `:config` を実行する (`app::OpenConfig` をキーに割り当てることもできます)
2. `$VISUAL` / `$EDITOR` (未設定なら `vi`) で設定ファイルが開く。vi / vim / nvim なら Collection 以外のペインに重ねて表示される。初回は雛形が作られます
3. 編集して保存し、エディタを終了すると、その場で反映される

GUI のエディタを使う場合は、`EDITOR="code --wait"` のように閉じるまで待つオプションを付けてください。
設定にエラーがあるとステータス行に表示され、それまでのキーバインドがそのまま使われます。

書式は [Zed のキーマップ](https://zed.dev/docs/key-bindings) にならっています。
「どの環境 (コンテキスト) で」「どのキーを押すと」「どのコマンドが動くか」を並べます。

```jsonc
{
  "keymap": [
    {
      "context": "Normal",
      "bindings": {
        "space w": "app::Save",  // Space → w で保存
        "q": null                // q では終了しない
      }
    }
  ]
}
```

- 設定は既定のキーバインドに追加・上書きされます。同じキーが複数当てはまるときは後に書いたものが優先です
- `null` を指定すると、そのキーの割り当てを無効にできます
- `"context"` は `Normal` / `Visual` / `Collection` / `Url` / `Request` / `Response` / `Editor` / `TextView` などの名前を
  `&&` `||` `!` `( )` で組み合わせて書きます (例: `"Normal && Collection"`)。省略するとどこでも有効です
- キーは `ctrl-r` / `shift-g` / `escape` / `f5` のように書き、続けて押すキーは `"g g"` のように空白で区切ります

> **0.4.0 の破壊的変更**:
> - TUI 内の Insert モードとテキスト欄の Vim 編集を廃止し、編集を外部エディタ (`$EDITOR`) に一本化しました。これに伴い、コンテキスト `Insert` とコマンド `vim::Insert*` / `vim::Append*` / `vim::OpenLine*` / `vim::Delete*` / `vim::Change*` / `vim::Substitute*` / `vim::Paste*` / `vim::Undo` / `vim::ReplaceChar` / `editor::Newline` / `editor::InsertTab` を削除しています。
> - Vim 形式のキーマッピング (`vimrc` / `:vimrc` / `CURL_TUI_VIMRC` / `app::OpenVimrc`) を廃止し、キーバインドの設定を `config.jsonc` に一本化しました。既存の `vimrc` ファイルは読み込まれず、起動時に廃止の案内が表示されます。
> - `config.jsonc` に削除されたコンテキストやコマンドが残っている場合、その項目は警告を出して読み飛ばされ、残りのキーバインドは有効になります。不要な記述は `:config` から削除してください。

コンテキスト・コマンド名とその動作・既定のキーバインドの一覧は、設定ファイルの後半にコメントで入っています
(`:config` で開くたびに最新の内容に更新されます)。既定のキーバインドは設定と同じ書式なので、
必要な行をコピーして `"keymap"` に貼り付ければそのまま使えます。

| 環境変数 | 意味 |
| --- | --- |
| `CURL_TUI_CONFIG` | 設定ファイルの場所を変える |
| `VISUAL` / `EDITOR` | `:config` / `:edit` (`Ctrl+G`) で使うエディタ (未設定なら `vi`) |

## HTML プレビュー (Preview タブ)

レスポンスの `Content-Type` が `text/html` (または `application/xhtml+xml`) のときだけ、
Response に **Preview** タブが出ます。JSON などそれ以外のレスポンスでは出ません。

Preview タブを開くと、ヘッドレス Chromium で HTML を Response ペインの幅に合わせて描画し、
その画像を [kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) で
ペイン内に表示します。`j` / `k` / `Ctrl+D` などでスクロールできます。

- 静止画のプレビューです。リンクのクリックやフォーム入力などの操作はできません
- `<base href>` を差し込むので、相対パスの画像や CSS はレスポンスの URL 基準で読み込まれます
- 撮影する高さはペインの 4 画面分 (最大 8000px) までです。それより長いページは切れます
- 端末の幅を変えると描き直します
- 文字の大きさは端末のセルの大きさに合わせて自動で決めます (Retina などの高解像度画面では拡大して描画)。
  `+` / `-` で 25% 刻み (25%〜400%) に拡大・縮小でき、`0` で 100% に戻ります。
  拡大するとページ側のレイアウト幅がその分狭くなります (ブラウザのズームと同じ)

必要なもの:

- kitty graphics protocol 対応端末 (kitty / Ghostty / WezTerm など)。tmux 内では使えません
- Chromium 系ブラウザ (`chrome-headless-shell` / `chromium` / `google-chrome` / Microsoft Edge / Brave を自動で探します)

| 環境変数 | 意味 |
| --- | --- |
| `CURL_TUI_BROWSER` | 使うブラウザの実行ファイル (例: `/usr/bin/chromium`) |
| `CURL_TUI_PREVIEW_ZOOM` | プレビュー倍率の初期値 (%)。例: `150` |
| `CURL_TUI_GRAPHICS` | `kitty` で端末判定を飛ばして強制有効化、`none` で無効化 |

## 書式チェック

Params / Headers / Body の中身は、エディタで編集して閉じた後と、送信する直前に検査します。
`#` で始まる行 (無効にした行) は検査しません。

| 欄 | エラー (送信を止める) | 警告 (送信はする) |
| --- | --- | --- |
| Params | キーが空 (`=x`。この行は送られない) | `=` がない (値が空として送る) |
| Headers | `:` がない、ヘッダ名に空白や記号がある、値に制御文字がある | `Content-Type` が複数ある、`Content-Length` / `Host` を手で書いている、値に日本語など ASCII 以外の文字がある |
| Body | `Content-Type` が JSON (`application/json` や `+json`) なのに JSON として読めない | `Content-Type` がなく、`{` / `[` で始まる (JSON として壊れていればその位置も)、form (`application/x-www-form-urlencoded`) のキーが空・空白がエンコードされていない、GET / HEAD に Body がある |

- **エディタを閉じた後**: 最初の問題の行と内容をステータス行に出し、その行が見える位置までスクロールします。
  そのまま `i` / `Ctrl+G` / `:edit` で開き直すと、その行から開きます
  (vi / vim / nvim / nano / emacs / micro / kak / VS Code (`code`) / Cursor / Sublime Text (`subl`) / Helix (`hx`) / Zed などに対応)
- **送信前**: エラーがあると送信せず、問題のある欄のタブを開いて該当行までスクロールします。
  内容を変えずにもう一度送信すると、エラーを無視してそのまま送ります。
  警告だけなら送信し、レスポンスのステータスの後ろに `⚠` 付きで添えます

## cURL タブについて

出力は bash / zsh / sh 向けです。値は `'…'` で囲み、中の `'` は `'\''` に置き換えています。
fish・PowerShell・コマンドプロンプトはクォートの規則が違うため、そのまま貼ると正しく動かないことがあります。

コマンド全体をコピーするには、cURL タブで `ggVGy` と入力します。

## 構成

```
src/
├── main.rs        # Tokio のイベントループ (キー入力 / HTTP 結果 / tick を select!)
├── app.rs         # アプリ状態と Vim 風キー処理 (I/O を持たない状態機械)
├── keymap.rs      # コマンド名 / コンテキスト / 既定のキーバインド
├── config.rs      # 設定ファイル (JSONC) の読み込みと雛形の生成
├── i18n.rs        # 表示言語 (英語 / 日本語) の切り替え
├── ui.rs          # Ratatui による描画
├── editor.rs      # 単一行入力・読み取り専用ビュー向けのテキストバッファ (単語移動・折り返し)
├── embed.rs       # ペインに埋め込むエディタ (擬似端末 + 端末エミュレータ)
├── embed/keys.rs  # キー・ペースト・マウスを端末のバイト列に変換
├── clipboard.rs   # クリップボードへのコピー (コピーコマンド / OSC 52)
├── curl.rs        # curl コマンド生成 (bash / zsh / sh 向け)
├── model.rs       # Request / Response / ヘッダ・パラメータのパース、curl 生成
├── validate.rs    # Params / Headers / Body の書式チェック
├── http.rs        # reqwest による送信、JSON 整形
├── preview.rs     # HTML をヘッドレス Chromium で PNG に描画
├── kitty.rs       # kitty graphics protocol のエスケープシーケンス生成・対応端末の判定
└── collection.rs  # コレクションの保存 / 読み込み
tests/
├── http_integration.rs  # ローカルのモック HTTP サーバに実際に送信する結合テスト
├── embedded_editor.rs   # アプリを擬似端末で動かし、埋め込んだ vim / nvim で編集するテスト
├── curl_shells.rs       # 生成した curl コマンドを実際のシェルで解釈させるテスト
└── preview_render.rs    # 実際のブラウザで HTML を描画するテスト (CURL_TUI_BROWSER 指定時のみ)
```

## テスト

```sh
cargo test
```

- ユニットテスト: モデル・エディタ・キー操作・保存処理・描画 (`ratatui::backend::TestBackend`)
- 結合テスト: Tokio で立てたモックサーバへの送信、タイムアウト、接続エラー、キー入力から送信までの流れ
- シェルテスト: 生成した curl コマンドを bash / sh / dash / zsh で実行し、curl が受け取る引数が一致するか確認 (未インストールのシェルはスキップ)
- 埋め込みエディタのテスト: アプリ本体を擬似端末で起動し、vim / nvim で各欄と設定ファイルを編集して反映を確認 (未インストールのエディタはスキップ)

## リリース手順

`Cargo.toml` の `version` を更新してコミットし、バージョン番号のタグ (例: `0.2.1`。先頭に `v` は付けない) を push すると
GitHub Actions (`.github/workflows/release.yml`) が各 OS 向けにビルドし、Release にバイナリを添付します。

```sh
git tag 0.2.1
git push origin 0.2.1
```

タグを push し直さずにワークフローを手動で実行するときは、タグを ref に指定します (`gh workflow run release.yml --ref 0.2.1`)。

リポジトリ設定の Releases で「Enable release immutability」を有効にしておくと、公開後のファイルとタグは変更できなくなります。
公開したリリースに問題があった場合は、同じタグを使い回さず新しいバージョンを出してください。
