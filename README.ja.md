# gitwink

[English](README.md) · [한국어](README.ko.md) · **日本語**

[![Release](https://img.shields.io/github/v/release/var-gg/gitwink)](https://github.com/var-gg/gitwink/releases/latest)
[![Microsoft Store](https://img.shields.io/badge/Microsoft%20Store-Available-0078D4?logo=microsoftstore&logoColor=white)](https://apps.microsoft.com/detail/9P0S21GJD53F)

> AIエージェント時代のための、トレイ常駐・読み取り専用 git glance。

**ステータス:** 継続開発中で、日常利用できる段階。

![gitwink](docs/images/hero.gif)

gitwink はシステムトレイに常駐する。クリックすると、**すべて**のローカル
リポジトリの最近のコミット活動をひと目で確認できる。git **クライアント
ではない** — commit・push・merge・変更、いずれもできない。設計上、
読み取り専用。

## ダウンロード

**Windows — [Microsoft Store](https://apps.microsoft.com/detail/9P0S21GJD53F):**

[**Microsoft Store で gitwink を入手 →**](https://apps.microsoft.com/detail/9P0S21GJD53F)

または [WinGet](https://github.com/microsoft/winget-cli) で:

```sh
winget install gitwink
```

Store ビルドは認証時に Microsoft が自動的に署名するため、SmartScreen の
警告は表示されない。アップデートの正本は Microsoft Store のまま、認証済み
パッケージがこの端末で利用可能になると、gitwink 内から Store のネイティブ
更新サービスでダウンロード・インストールできる。

**Windows — [Scoop](https://scoop.sh):**

```sh
scoop bucket add var-gg https://github.com/var-gg/scoop-bucket
scoop install gitwink
```

以降のアップデートは `scoop update gitwink`。Scoop はビルドを展開して
インストールするため、SmartScreen の警告は表示されない。

**または直接ダウンロード:**

[**最新リリースをダウンロード →**](https://github.com/var-gg/gitwink/releases/latest)

- **Windows** — `.exe`（NSIS インストーラ）または `.msi`
- **macOS** — `.dmg`（universal）

直接ダウンロードのビルドは現時点で署名されていないため、初回起動時に
Windows SmartScreen / macOS Gatekeeper が警告を出す — 回避手順はリリース
ノートに記載。自分でビルドしたい場合は [開発](#開発) を参照。

## コード署名

インストール経路ごとに信頼パスが異なる:

- **Microsoft Store** — 認証時に Microsoft が自動再署名。SmartScreen は出ない。
- **Scoop** — 展開方式のインストールなので、SmartScreen は出ない。
- **直接ダウンロード**（`.exe` / `.msi`）— 現時点で未署名。gitwink は
  オープンソース向けの [SignPath Foundation](https://signpath.org/) 無償
  コード署名プログラムに参加している（[コード署名ポリシー](CODE_SIGNING_POLICY.md)
  参照）; 承認され次第、SignPath 証明書がこれらの成果物に署名する。

## なぜ作ったか

以前は VS Code に GitLens を常駐させて生活していた。ブランチグラフ、
ヒートマップ化された blame、lens のアノテーション — それが *私の* git
ワークフローだった。そして 2025 年が来た。Cursor、Claude Code、Codex が
実際の編集をこなすようになり、エディタそのものが任意の存在になった。
それでも私を VS Code に引き戻す唯一の理由が GitLens だった。

それは無駄に思えた — コミット履歴をちょっと覗くためだけに IDE を丸ごと
起動するのが。git コマンドはもうエージェントが打つ。私はたまに、何かが
おかしく見えたときだけ、結果をざっと確認したいだけだ。gitwink は *その*
ループに合わせた、可能な限り最小のツールだ — トレイアイコンが展開して
ひと目を提供し、コミットを AI コンテキストとして渡し、そして退く。

commit なし。push なし。merge なし。git の手術が必要なら、エージェント
に頼む。

この設計の背後にあるより長い論考 — エージェントがコードを書く時代に
git ツールは *何であるべきか* — はエッセイ
[The agent writes the code now — what should a git tool be?](https://var.gg/en/blog/git-tools-in-the-agent-era)
（英語）にまとめている。

## ループ

0.5 秒の確認ループ:

```
エージェントがコミット  →  トレイをクリック  →  インライン展開  →  "Copy as AI context"
                                                   →  Claude/Codex に貼り付け
                                                   →  「エージェントは正しくやったか?」
```

## 機能

- システムトレイアイコン（Windows トレイ / macOS メニューバー）。
  クリックでトグル、右クリックで 更新を確認 / 設定 / パネル位置を
  リセット / 終了。
- グローバルホットキー `Ctrl+Shift+G`（Windows）/ `Cmd+Shift+G`
  （macOS）でどこからでもパネルを呼び出し・解除。設定 → ショート
  カットで、対応する修飾キーと通常キーの組み合わせに変更すると
  すぐに反映される。
- 初回起動時にデフォルトのユーザーディレクトリを探索（`source`、
  `Documents`、`Projects`、`Code`、`Dev`、`repos`、`Desktop`、Windows
  ではすべての非システムドライブ / macOS では `~/Projects`、`~/Code`、
  `~/Documents`、`~/Developer`）。結果は
  `%APPDATA%\gg.var.gitwink\cache.db` の SQLite にキャッシュされ、以後
  パネルを呼び出すたびに学習済みのワークスペースルートを再確認するため、
  トレイプロセスの起動中に作成したリポジトリも再起動なしで表示される。
- すべてのリポジトリを横断する統合コミットタイムライン。Repo、期間、
  作成者、単一リポジトリモードのブランチを組み合わせて絞り込める。
  検索も別画面にはならず、現在のフィルタ組み合わせの中で動作する。
  検索中に期間を変更すると、タイムラインの表示上限を超えたローカルの
  コミットも検索する。未確認の範囲があれば件数は暫定表示になる。
  **全履歴で確認**を押すと、期間とフィルターを保ったままローカルの全履歴を確認できる。
- 行ごとのマーカー — `●` コミット · `◆` マージ · `★` タグ付き。現在
  チェックアウト中のブランチに無いコミットにはブランチラベルバッジ。
- 単一リポジトリモード: リポジトリを 1 つ選ぶとパネルがブランチ別
  ビューに切り替わる。カスタム SVG DAG レーン描画（8 色パレット、
  ブランチ名からハッシュ生成。main / master / develop はニュートラル色）。
- すべての辺と角からパネルをリサイズし、デフォルト / ワイドのプリセット
  を選ぶか、深く読むときは最大化できる。通常時の好みのサイズは UI
  スケールとは独立して記憶される。
- クリックでインライン展開: コミットメッセージ本文 + 変更ファイル
  一覧（NEW/MOD/REN/DEL バッジ、`+/−` 行数、バイナリは `bin` +
  サイズ、GitLens スタイルのファイル名強調）。
- 変更ファイル横の時計ボタンからそのファイルの履歴を開き、ファイルを
  変更したコミット間を移動し、任意のリビジョンを展開して diff で開ける。
- コンテキストメニューからフォルダに触れずリポジトリを gitwink の対象外
  にし、既存の設定を保ったまま設定画面から後で復元できる。
- 独立した diff ウィンドウ（シングルトン、再利用、位置・サイズ +
  最大化状態を永続化）でフル表示: ファイルサイドバー + 横スクロール
  同期の side-by-side diff。PNG / JPG / GIF / WebP / SVG の画像
  プレビュー内蔵（チェッカー背景、before / after）。ローカルの
  Git LFS オブジェクトは自動で参照。見つからない場合はインラインで
  説明。
- Copy as AI context — `c` キーまたはボタン — コミット、ファイル
  一覧、（十分小さければ）diff 全体を Markdown ブロックとして出力。
  Claude / Codex / Cursor にそのまま貼り付け可能。
- 初期画面は引き続き **タイムライン**。初めてパネルを開くと、次回の
  開き方を案内する。フォルダーを選ぶか、パスを貼り付けるか、検出済みの
  リポジトリから選択する。最新のコミット、現在の変更、指定範囲の差分を
  確認してから、必要なときにレビューの起点を保存できる。
- **レビュー待ち** では選択したリポジトリを日付の制限なしで確認できる。
  数字は現在のブランチが保存した起点から進んだ作業ツリーの数。
  項目を開くとその間の最終差分が表示される。ほかのブランチやリンクした
  作業ツリーの起点は変わらない。Esc キーでタイムラインに戻る。
- 作業レビュー — 2つのコミット間の最終差分、前回の確認以降の変更、
  ステージ済み・未ステージ・未追跡のファイルを一つのウィンドウで確認。
  リポジトリを選び、**作業をレビュー**を開く。保存した基準から現在の HEAD
  までを比較すると確認済みにできる。一部だけを比較した場合は、保存した
  基準から見直すか、別途確認して基準を移動する。範囲を編集したら、
  比較を適用してからコピーまたは確認済みの操作を行う。
- レビューでコピーするのは、ファイルフィルターに一致し、チェックした項目のみ。
  一括選択の対象は追跡済みのファイル。未追跡ファイルは個別に開いて読み、
  コピーには個別にチェックする。同じ範囲を更新しても追跡済みファイルの選択解除は
  保持され、未追跡ファイルのチェックはリセットされる。
- 選択ファイルの AI コンテキストは完全なコミットハッシュ、パス、
  スナップショット識別子、省略の説明を含めて 64 KiB 以内。
  AI サービスへの自動送信は行わない。
- エージェント制御サーフェス — `gitwinkctl capabilities --json`、正確な
  コミット、単一ファイル履歴、コミット範囲、現在の変更を表示。読み取り専用で、
  MCP や特定ベンダーのスキルを必須にしない。詳細は
  [Agent control](docs/agent-control.md) を参照。

## Diff ウィンドウ

*「待って、エージェントは本当にそれをやった?」* と思った瞬間のために。
コミットを展開して変更ファイルを選ぶと独立したウィンドウが開く — フルの
ファイルサイドバー、横スクロール同期の side-by-side diff、バイナリ
アセットのインライン画像プレビュー、そして位置・サイズ・最大化状態を
記憶するシングルトンインスタンス。

![diff window](docs/images/diff.png)

## 技術スタック

Tauri 2 · Rust · React + TypeScript · `git2` · SQLite · カスタム SVG
DAG 描画 · 読み取り専用(merge・push・書き換えなし) · テレメトリ・
アナリティクスなし — ネットワーク利用は最小限: アプリ更新確認(直接配布 /
Scoop は GitHub、Store 版は Microsoft Store)と表示中リポジトリの `origin`
fetch — パネルを開いたとき自動(既定でオン、オフ可能)、または ↻ ボタンで
明示的に。

## 開発

```bash
pnpm install
pnpm tauri dev
```

必要環境: Node 20+、Rust stable（Windows では msvc ツールチェーン）、
Visual C++ Build Tools（Windows）または Xcode CLT（macOS）。

## プラットフォーム

- Windows 10/11 — 主要ターゲット、開発機で検証済み
- macOS 13+ — 動作するはず、検証は少なめ
- Linux — 後日

## ライセンス

[MIT](LICENSE)
