# Shosai（書斎）

**Shosai（`shosai`）** は、OKF（Open Knowledge Format）v0.3 に準拠した Obsidian Vault / Markdown ナレッジベースを運用・検査・探索するための Rust 製 CLI ツールです。

単一のバイナリと階層的な `shosai.toml` によって、仕事用・個人用など異なる運用ルールを持つ Vault を同じワークフローで管理できます。CLI を経由せず Obsidian 等で直接手書きしたノートも後から安全に整備でき、鮮度管理と Visibility ゲートによって「古い・廃止済みの情報を現行扱いしない」探索体験を提供します。

> **詳細ドキュメント**: 各サブコマンドの詳細仕様・JSON 出力スキーマ・`shosai.toml` の実践設定例・`jq` 連携や鮮度レビューのワークフローについては [詳細利用ガイド（`docs/usage.md`）](docs/usage.md) を参照してください。

---

## 主な特徴

- **単一 CLI・階層設定駆動**: Vault ルートから対象ディレクトリまで経路上の `shosai.toml` を順に適用します。ディレクトリ単位でスキーマや鮮度ルールを上書きでき、`shosai config explain` で各設定値と定義元を追跡できます。
- **事後整備ファースト & 安全な修復**: フロントマター未付与・オフセット付き日時・項目欠落のある手書きノートを `shosai lint --fix` で決定論的かつ冪等に修復します。YAML 構文破損（`OKF001`）のファイルは一切変更せず、型違反や enum 範囲外の既存値も既定値で上書きしません。全書き込みに TOCTOU 検知付きのアトミックリネームを使用します。
- **3軸の独立判定**:
  1. **OKF 適合性（`OKF0xx`）**: YAML 1.2 構造、予約ファイル（`index.md` / `log.md`）、OKF 標準メタデータ形式の検証。
  2. **Vault 固有スキーマ（`SHS1xx`）**: `shosai.toml` で定義された必須項目・型・未定義キーの検証。
  3. **鮮度・現行表示可否（`SHS201` / Visibility ゲート）**: `status` と `stale_after` による現行情報のフィルタリング。
- **鮮度の非暗黙延長**: `lint --fix` や `fmt` では既存の `stale_after` を延長しません。期限の延長は、人間またはエージェントが内容の現行性を再確認したうえで `shosai renew` を実行した場合のみ行われます。
- **サイレント死角を防ぐ探索と JSON 出力**: `list` / `read` / `search` は既定で期限切れ・`deprecated`・非対象ステータスのノートを除外します。除外対象を `read` した場合は終了コード `3` と `superseded_by` 後継パスを通知し、`search` では除外ヒット件数と転送先を末尾にサマリ表示します。全コマンドが `--json` 出力に対応し、`jq` や AI エージェントから機械的に扱えます。

---

## インストール / ビルド

### `cargo-binstall` でインストール

GitHub Releases のビルド済みバイナリを `cargo-binstall` 経由で直接インストールできます（crates.io 未公開のため `--git` を指定します）。

```bash
cargo binstall --git https://github.com/meltedsoysouce/shosai shosai-cli
```

※ プライベートリポジトリとして運用している場合は `GITHUB_TOKEN` を設定して実行してください。

### リリースバイナリ（GitHub Releases）

GitHub Actions により、以下のターゲット向けアーカイブと `SHA256SUMS` がリリース時に生成されます。

- `x86_64-unknown-linux-musl`（静的リンクバイナリ / `.tar.gz`）
- `aarch64-unknown-linux-musl`（静的リンクバイナリ / `.tar.gz`）
- `aarch64-apple-darwin`（`.tar.gz`）
- `x86_64-apple-darwin`（`.tar.gz`）
- `x86_64-pc-windows-msvc`（静的 CRT / `.zip`）

展開した `shosai`（Windows は `shosai.exe`）を `PATH` の通ったディレクトリへ配置してください。

### ソースからビルド

Rust `1.100.1`（Edition 2024、`rust-toolchain.toml` で指定）が必要です。

```bash
# リリースビルド（target/release/shosai を生成）
cargo build --release -p shosai-cli

# ローカルへインストール
cargo install --path crates/shosai-cli
```

### Nix Flake + just を利用する場合

`flake.nix` に Rust ツールチェーン・`just`・`cargo-deny`・`cargo-nextest`・`jq`・`ripgrep`・（Linux 環境では `clang` + `mold` および musl ターゲット）が定義されています。

```bash
nix develop

# リリースビルド
just build-release

# Linux 向け静的リンク（musl）ビルド
just build-static
```

---

## クイックスタート

### 新規 Vault を始める

```bash
# 1. shosai.toml・ルート index.md・log.md を生成
shosai init ./my-vault
cd ./my-vault

# 2. ノートを作成（.md 拡張子は省略可。保存前にスキーマ検証を実行）
shosai new notes/first-note --title "最初のノート" --type "Note"

# 3. 3軸検査を実行
shosai lint

# 4. 現行ノートを一覧・検索・閲覧
shosai list
shosai search "最初のノート"
shosai read notes/first-note
```

### 既存の Obsidian Vault / Markdown 群へ導入する

```bash
# 1. 既存の index.md / log.md を変更せず shosai.toml のみ配置
shosai init --config-only

# 2. 既存ノートのフロントマター実態（キー・型・未定義・出現箇所）を棚卸し
shosai inspect fields --verbose

# 3. 現状の OKF 適合性・スキーマ違反・鮮度を確認
shosai lint

# 4. 安全に修復できる項目を自動整備（既存 stale_after の延長や破損 YAML の変更は行わない）
shosai lint --fix

# 5. 実効設定と出所を確認
shosai config explain projects/
```

---

## コマンドリファレンス

各コマンドの詳細な実行例・JSON 出力構造・エッジケースは [docs/usage.md](docs/usage.md#3-サブコマンド詳細リファレンス) にまとめています。

### グローバルオプション

全サブコマンドで共通して指定できます。

| オプション | 説明 |
| :--- | :--- |
| `--vault <DIR>` | Vault ルートまたは探索起点ディレクトリを指定（省略時はカレントディレクトリから親方向へ `[vault] root = true` の `shosai.toml` を探索） |
| `--now <RFC3339>` | 現在時刻を外部注入（例: `2026-12-19T12:00:00Z`）。テスト・再現検証用 |
| `--json` | 機械可読な安定 JSON を標準出力へ出力 |

### 終了コード規約

| コード | 意味 |
| :---: | :--- |
| `0` | 正常完了（`lint` で `error` 0 件、`search` で可視マッチ 1 件以上） |
| `1` | `lint` で `error` 1 件以上（`--fail-on-stale` 指定時の期限到達含む）、`fmt --check` で差分あり、`search` で可視マッチ 0 件 |
| `2` | `shosai.toml` 設定エラー、Vault ルート不在、CLI 引数不正、ファイル競合（TOCTOU）・I/O エラー |
| `3` | `read` において対象ノートが非現行（期限切れ・`deprecated`・非対象 `status`）のためブロックされた |

### サブコマンド一覧

#### 初期化・設定追跡

```bash
# 新規 Vault 初期化（--config-only で shosai.toml のみ生成）
shosai init [dir] [--config-only]

# 指定パスにカスケード適用された実効設定と各キーの定義元を表示
shosai config explain [target-path] [--json]
```

#### 作成・検査・修復・鮮度更新・棚卸し

```bash
# ノート作成（.md 省略可。error があればファイルを作成せず終了コード 1）
shosai new <vault-rel-path> [--title <str>] [--type <str>] [--field <KEY=VALUE>...] [--body-file <path>]

# 3軸検査（OKF / Vault スキーマ / 鮮度）。--fix で決定論的な安全修復
shosai lint [paths...] [--fix] [--fail-on-stale] [--json]

# 有効な YAML フロントマターの正規化整形のみ（欠落項目の補完はしない）
shosai fmt [paths...] [--check]

# 内容再確認後の明示的な期限延長（stale_after = now + ttl）
shosai renew <paths...> [--ttl <duration>]

# 全通常ノートのトップレベルフロントマターキーを集計（Visibility フィルタなし）
shosai inspect fields [dir] [--verbose] [--json]
```

- `new` の `title` 決定優先順位: `--title` ＞ `--body-file` の先頭 ATX H1 ＞ ファイル名（`.md` 除く）。
- `lint --fix` による `stale_after` 補完（欠落・空欄かつ `required != "off"` の場合のみ）: 有効な `created_at` があれば `created_at + ttl`、なければ `now + fallback_ttl`。既存の `stale_after` は延長しません。
- `lint --fix` による `title` 補完: 本文先頭の ATX H1（コードブロック外） ＞ ファイル名（`.md` 除く）。

#### 探索（読み取り専用・Visibility ゲート付き）

```bash
# 現行ノートをパス辞書順で列挙（--json で frontmatter 全フィールドを取得可能）
shosai list [dir] [--include-stale] [--include-deprecated] [--all] [--json]

# ノート本文または特定見出しセクションを取得（.md 省略可）
shosai read <vault-rel-path> [--section <heading>] [--include-stale] [--include-deprecated] [--all] [--json]

# 全文検索（実ファイル行番号付き。除外ヒットと superseded_by を末尾にサマリ通知）
shosai search <pattern> [dir] [-i] [-F] [-C <lines>] [--include-stale] [--include-deprecated] [--all] [--json]
```

#### Visibility ゲートと解除フラグ

- `--include-stale` と `--include-deprecated` は**独立**しています。たとえば `status: deprecated` かつ期限内のノートは `--include-stale` だけでは表示されず、`--include-deprecated`（または `--all`）が必要です。
- `read` で非現行ノートがブロックされた場合（終了コード `3`）、`superseded_by` が設定されていれば標準エラー（`--json` 時はエラーオブジェクトの `superseded_by`）に後継パスが出力されます。解除フラグ付きで閲覧した場合は先頭に `# [WARNING: ...]` バナー（`--json` 時は `warnings` 配列）が付与されます。
- 高度なメタデータ絞り込みは `shosai list --json | jq ...` のように `jq` と組み合わせて行います。

---

## 設定ファイル（`shosai.toml`）

未知の設定キーや型不正のある `shosai.toml` は即座に設定エラー（終了コード `2`）となります。

### 設定例

```toml
# ルートの shosai.toml のみ root = true が必須。
# サブディレクトリの shosai.toml では省略または false（true を置くとエラー 2）。
[vault]
root = true

[exclude]
# この shosai.toml が置かれたディレクトリ基準の glob パターン
paths = ["templates/**", "inbox/README.md"]

[lint]
unknown_fields = "warn"            # "allow" | "warn" | "error"（既定: "allow"）
okf_conformance = true             # OKF v0.3 適合性検査（既定: true）
allow_okf_standard_fields = true   # OKF 標準キーを未定義扱いしない（既定: true）

[freshness]
ttl = "30d"                        # 書式: <非負整数><d|h|m|s>（既定: "30d"）
fallback_ttl = "0d"                # created_at 欠落時の初回 fix 猶予（既定: "0d"）

[search]
active_statuses = ["draft", "stable"] # 現行扱いとする status（既定: ["draft", "stable"]）
allow_missing_status = false          # status 未指定を現行に含めるか（既定: true）

# --- フロントマター フィールド定義 ---
[frontmatter.fields.type]
type = "string"                    # string | integer | float | boolean | date | datetime | enum | array
required = "error"                 # "error" | "warn" | "off"（既定: "off"）
default = "Note"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated"]
required = "warn"
default = "draft"

[frontmatter.fields.title]
type = "string"
required = "error"

[frontmatter.fields.description]
type = "string"
required = "warn"
default = ""

[frontmatter.fields.created_at]
type = "datetime"
required = "warn"

[frontmatter.fields.stale_after]
type = "datetime"
required = "error"

[frontmatter.fields.tags]
type = "array"
item_type = "string"               # 省略時は任意スカラー要素の配列を許容
required = "off"
```

### カスケード（階層マージ）規則

Vault ルートから対象ノートの親ディレクトリまで、経路上の `shosai.toml` が浅い順に適用されます。

- **スカラー項目**: 子で明示されたキーのみ上書きし、未記述キーは親を継承します。
- **配列項目**（`exclude.paths`, `search.active_statuses`, `values`）: 子で明示された場合は親配列とマージせず**置換**します。
- **フィールド定義（`[frontmatter.fields.<name>]`）**: 子で指定されたプロパティのみ部分上書きします。`type` を変更した場合は親の `default` / `values` / `item_type` を一旦クリアして子の定義を採用します。

### 型と日時の正規化規則

- `date`: `YYYY-MM-DD` 形式の実在暦日。正規化時は `"YYYY-MM-DD"` にクォート統一します。
- `datetime`: オフセット付き RFC 3339 日時文字列（例: `+09:00`, `Z`）。`fix` / `fmt` 時に同一瞬間の UTC（`"YYYY-MM-DDTHH:MM:SSZ"`）へ正規化します。日付のみの文字列は時刻復元できないため暗黙変換せず `SHS102` エラーとなります。
- 既存のネストした YAML 値や未定義フィールド（OKF 標準メタデータ `sources`, `generated`, `verified` 等を含む）は、`lint --fix` / `fmt` / `renew` でも構造・値を保持します。

### 走査対象と OKF 予約ファイル

以下は通常ノートの走査対象から除外されます。

1. `.` で始まる隠しパス（`.obsidian/`, `.git/` 等）
2. シンボリックリンク（Vault 外脱出防止のため v0.1 では対象外）
3. `[exclude].paths` に一致するパス
4. 拡張子が `.md`（小文字）以外のファイル
5. **OKF 予約ファイル**: ルートおよび全サブディレクトリの `index.md`、ルートの `log.md`（通常ノートの修復・一覧・検索からは除外されますが、`shosai lint` の `OKF002` 検査対象には含まれます）

---

## 診断コード一覧

| コード | 軸 | 既定重大度 | 内容 |
| :--- | :--- | :--- | :--- |
| `OKF001` | `okf` | `error` | YAML 1.2 構文エラー、閉じ `---` 欠落、非マッピングルート、重複キー（`lint --fix` / `fmt` でもファイル不変） |
| `OKF002` | `okf` | `error` | 予約ファイル違反（ルート `index.md` のフロントマター / `okf_version` 欠落、サブ `index.md` や `log.md` へのフロントマター付与、`log.md` の非 `YYYY-MM-DD` H2 見出し） |
| `OKF003` | `okf` | `error` | OKF 標準フィールド形式違反（`stale_after` の RFC 3339 不適合、`generated.by` / `verified[].by`・`at` / `sources[].resource` 欠落、`superseded_by` の Vault 外参照） |
| `OKF004` | `okf` | `warn` | 通常ノートに YAML フロントマター自体が存在しない（`lint --fix` で先頭に挿入可能） |
| `OKF005` | `okf` | `warn` | ファイル先頭に UTF-8 BOM が含まれている（`lint --fix` / `fmt` で除去） |
| `SHS101` | `vault` | 設定値（`error` / `warn`） | `required` 指定フィールドの欠落、`null`、または空文字 `""` |
| `SHS102` | `vault` | `error` | フィールド型不一致、`enum` 許容値外、`array` 要素型不一致 |
| `SHS103` | `vault` | 設定値（`warn` / `error`） | `frontmatter.fields` 未定義のトップレベルキーが存在する |
| `SHS201` | `freshness` | `info` | `status != "deprecated"` かつ `now >= stale_after`（期限到達。通常 `lint` の終了コードは `0`、`--fail-on-stale` 指定時は `1`） |

---

## アーキテクチャと開発

### 3 クレート Workspace DAG

依存方向は `shosai-cli -> shosai-store -> shosai-core` の一方向 DAG として設計され、`crates/shosai-cli/tests/workspace_dag.rs` で自動検証されます。

| クレート | 主なモジュール | 責務と静的境界制約 |
| :--- | :--- | :--- |
| `shosai-core` | `path`, `time`, `config`, `init`, `frontmatter`, `markdown`, `lint`, `fix`, `visibility` | 純粋ドメイン層。`clippy.toml` で `std::path::Path`/`PathBuf`、ファイルシステム I/O、`SystemTime::now` / `jiff::Timestamp::now`、`std::env` の呼び出しをコンパイル禁止。 |
| `shosai-store` | `error`, `atomic`, `vault`, `scan`, `search` | ファイルシステム境界層。Vault ルート探索、階層 `shosai.toml` ロード、走査・除外、TOCTOU 検知付きアトミック書き込み、`grep-regex`/`grep-searcher` による全文検索。 |
| `shosai-cli` | `main`, `common`, `cmd_write`, `cmd_explore` | CLI アダプタ層。`clap` 引数解析、全 10 サブコマンド、人間向け / `--json` 出力、終了コード `0`〜`3`、パイプ切断（`BrokenPipe`）耐性。 |

また、`Cargo.toml` の `[workspace.lints]` で `unsafe_code = "forbid"` や `unwrap_used` / `expect_used` / `panic` / `print_stdout` / `print_stderr` を `deny` にし、`deny.toml`（`cargo-deny`）で非推奨の YAML 1.1 パーサー（`serde_yaml` 等）や `openssl-sys` の混入を禁止しています。

### 主な採用ライブラリ

- **CLI**: `clap`
- **YAML 1.2**: `saphyr` / `saphyr-parser`（順序保持 DOM、行番号取得、重複キー検出、ネスト構造保持）
- **Markdown**: `pulldown-cmark`（先頭 H1 抽出、`--section` 切り出し、`log.md` H2 検査）
- **時刻・期間**: `jiff`
- **検索 / パス / 書込**: `grep-regex`, `grep-searcher`, `camino`, `globset`, `tempfile`, `toml`, `serde`, `serde_json`, `indexmap`

### 開発・品質ゲートコマンド

```bash
# ローカル一括検証（フォーマット・Clippy・cargo-deny・nextest + doctest）
just check

# 個別実行
just fmt-check
just lint
just deny
just test
just run --help
```

### v0.1 で対象外としている機能

- ファイルシステム常時監視デーモン（watch）
- LLM による `description` や本文の自動補完（外部エージェント／スキルの責務）
- `shosai.toml` でのネストしたオブジェクト型スキーマ定義およびフィールド間の依存条件（既存ノート内のネストした YAML 値は保持されます）
- `generated` / `verified` の自動更新
- `list` / `search` における独自クエリ言語（`--json` と `jq` の組み合わせで対応）

---

## ライセンス

`MIT OR Apache-2.0` のデュアルライセンスで提供されます（`Cargo.toml` の `workspace.package.license` 定義に準拠）。
