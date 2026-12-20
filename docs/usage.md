# Shosai（書斎）詳細利用ガイド

本ドキュメントは、`shosai` CLI の全サブコマンド・設定カスケード・JSON スキーマ・実践的な運用ワークフローを網羅した詳細リファレンスです。概要やインストール手順は [README.md](../README.md) を参照してください。

## 目次

- [1. 基本概念と Vault の構造](#1-基本概念と-vault-の構造)
- [2. 共通オプション・終了コード・エラー形式](#2-共通オプション終了コードエラー形式)
- [3. サブコマンド詳細リファレンス](#3-サブコマンド詳細リファレンス)
  - [3.1 `shosai init`](#31-shosai-init)
  - [3.2 `shosai config explain`](#32-shosai-config-explain)
  - [3.3 `shosai new`](#33-shosai-new)
  - [3.4 `shosai lint`](#34-shosai-lint)
  - [3.5 `shosai fmt`](#35-shosai-fmt)
  - [3.6 `shosai renew`](#36-shosai-renew)
  - [3.7 `shosai inspect fields`](#37-shosai-inspect-fields)
  - [3.8 `shosai list`](#38-shosai-list)
  - [3.9 `shosai read`](#39-shosai-read)
  - [3.10 `shosai search`](#310-shosai-search)
- [4. `shosai.toml` 徹底ガイド](#4-shosaitoml-徹底ガイド)
- [5. 実践ワークフロー集](#5-実践ワークフロー集)
- [6. 診断コード詳細とトラブルシューティング](#6-診断コード詳細とトラブルシューティング)

---

## 1. 基本概念と Vault の構造

### 1.1 Vault ルートの探索とパス解決

`shosai` は、探索起点から親ディレクトリ方向へ遡り、`[vault]` セクションに `root = true` が記述された `shosai.toml` を持つディレクトリを **Vault ルート** として認識します。

- `--vault <DIR>` を指定した場合：
  - `<DIR>` から親方向へ Vault ルートを探索します。
  - 各サブコマンドに渡す**相対パスは Vault ルート基準**で解決されます。
- `--vault` を省略した場合：
  - 引数の対象パス（無指定時はカレントディレクトリ）から親方向へ Vault ルートを探索します。
  - 各サブコマンドに渡す**相対パスはカレントディレクトリ基準**で解決されます。
- Vault ルート配下のサブディレクトリに別の `root = true` を含む `shosai.toml` が存在する場合（`[exclude].paths` で除外されていない限り）、入れ子 Vault の設定エラー（終了コード `2`）となります。

### 1.2 通常ノートと OKF 予約ファイル

Vault 内の `.md` ファイルは次の 2 種類に区別されます。

| 種別 | 対象ファイル | `lint` | `lint --fix` / `fmt` / `renew` / `list` / `search` / `inspect fields` |
| :--- | :--- | :---: | :---: |
| **通常ノート** | 下記以外の `.md` ファイル | 3軸検査の対象 | 対象 |
| **OKF 予約ファイル** | ルート `index.md`、各サブディレクトリの `index.md`、ルート `log.md` | `OKF002` 専用検査の対象 | 対象外（自動書き換えしない） |

予約ファイルの OKF v0.3 ルール（`OKF002`）：
- **ルート `index.md`**: YAML フロントマターと空でない文字列の `okf_version`（例: `okf_version: "0.3"`）が必須。
- **サブディレクトリの `index.md`**: YAML フロントマターを付与してはいけません。
- **ルート `log.md`**: YAML フロントマターを付与してはいけません。また、コードブロック外のトップレベル `##`（H2）見出しは実在暦日の `YYYY-MM-DD` 形式である必要があります。

### 1.3 自動除外されるパス

以下は通常ノートの走査対象から自動的に除外されます。

1. `.` で始まる隠しファイル・隠しディレクトリ（`.obsidian/`, `.git/`, `.trash/` 等）
2. シンボリックリンク（Vault 外への意図しない脱出を防ぐため v0.1 では対象外）
3. `shosai.toml` の `[exclude].paths` に一致するパス
4. 拡張子が `.md`（小文字）以外のファイル

### 1.4 3 軸独立判定と安全原則

1. **OKF 適合性（`OKF001`〜`OKF005`）**: フォーマット上の正しさ（YAML 1.2 構文・重複キー・BOM・予約ファイル・OKF 標準メタデータ）。
2. **Vault 固有スキーマ（`SHS101`〜`SHS103`）**: `shosai.toml` に定義した運用ルール（必須項目・型・enum・未定義キー）。
3. **現行表示可否（Visibility ゲート / `SHS201`）**: 探索時に古い情報・廃止済み情報を隠すフィルタ。

安全原則：
- **鮮度の非暗黙延長**: `lint --fix` や `fmt` では既存の `stale_after` を一切延長しません。期限更新は必ず人間またはエージェントが内容を確認したうえで `shosai renew` を実行します。
- **破損 YAML・不正値の保護**: `OKF001`（構文破損・重複キー・閉じ `---` 欠落）のファイルは自動修復や整形でも 1 バイトも変更しません。型違反・enum 範囲外の既存値も既定値で潰しません。
- **アトミック書き込み & TOCTOU 検知**: すべての書き込みは対象ファイルと同一ディレクトリの一時ファイルへ出力後にアトミックリネームします。`lint --fix` / `fmt` / `renew` は読み取り時点と書き込み直前の内容を照合し、Obsidian Sync 等による外部変更が割り込んでいた場合は上書きせず終了コード `2`（`concurrent_modification`）で中断します。

---

## 2. 共通オプション・終了コード・エラー形式

### 2.1 グローバルオプション

すべてのサブコマンドの前・後ろどちらにも指定できます。

```bash
shosai [--vault <DIR>] [--now <RFC3339>] [--json] <SUBCOMMAND> ...
```

| オプション | 説明 | 例 |
| :--- | :--- | :--- |
| `--vault <DIR>` | Vault ルートまたは探索起点ディレクトリを指定 | `--vault ~/vaults/notes` |
| `--now <RFC3339>` | 現在時刻を明示注入（オフセット付き RFC 3339 必須） | `--now 2026-12-20T09:00:00+09:00` |
| `--json` | 安定した JSON を標準出力へ出力 | `--json` |

### 2.2 終了コード規約

| コード | 発生条件 |
| :---: | :--- |
| `0` | 正常完了（`lint` で未修復 `error` 0 件、`search` で可視ヒット 1 件以上、`list` は 0 件でも `0`） |
| `1` | `new` の保存前検証で `error` 発生、`lint` で未修復 `error` 1 件以上（`--fail-on-stale` 時の `SHS201` 含む）、`fmt --check` で整形差分あり、`search` で可視ヒット 0 件 |
| `2` | 設定エラー、Vault ルート不在、CLI 引数不正、既存ファイル衝突、存在しない `--section`、ファイル競合（TOCTOU）、I/O エラー |
| `3` | `read` において対象ノートが非現行（`stale` / `deprecated` / 非対象 `status` / フロントマター欠落・破損）のためブロックされた |

### 2.3 エラー出力形式

通常モードでは標準エラー出力に `error: ...`（`read` の廃止ブロック時は `superseded_by: ...` 行も併記）を出力します。

`--json` 指定時は、エラーも機械可読な JSON として**標準出力**へ返されます。

```json
{
  "error": {
    "code": "visibility_blocked",
    "message": "note 'archive/old-spec.md' is hidden: status is deprecated (pass --include-deprecated or --all to read)",
    "superseded_by": "specs/current-spec.md"
  }
}
```

主な `error.code` の値：
- `visibility_blocked`（exit `3`）: `read` が非現行ノートをブロック
- `vault_root_not_found`, `outside_vault`, `config_error`, `already_exists`, `concurrent_modification`, `invalid_search_pattern`, `invalid_path`, `non_utf8_path`, `io_error`（exit `2`）
- `invalid_argument`, `section_not_found`, `renew_failed`（exit `2`）

---

## 3. サブコマンド詳細リファレンス

### 3.1 `shosai init`

Vault の初期化を行います。

```bash
shosai init [dir] [--config-only]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `[dir]` | 初期化対象ディレクトリ（省略時は `--vault` 指定先、それも未指定ならカレントディレクトリ） |
| `--config-only` | `shosai.toml` のみを生成し、`index.md` や `log.md` は生成しない |

**挙動と注意点**：
- `[dir]/shosai.toml` が既に存在する場合は上書きせず終了コード `2`（`already_exists`）で終了します。
- `--config-only` 未指定時は、未存在の場合に限り `index.md`（`okf_version: "0.3"` 付き）と `log.md`（当日の `## YYYY-MM-DD` 見出し付き）を生成します。既に `index.md` / `log.md` がある場合はスキップされます。

**実行例**：

```bash
# 新規 Vault の作成
shosai init ./knowledge

# 既存の Obsidian Vault に設定ファイルだけ導入
shosai init ./existing-vault --config-only
```

---

### 3.2 `shosai config explain`

指定したディレクトリまたはノートパスに対してカスケード適用された**実効設定**と、各設定値・フィールドプロパティがどの `shosai.toml`（または `<built-in>` エンジン既定値）に由来するかを表示します。

```bash
shosai config explain [target-path] [--json]
```

**実行例**：

```bash
shosai config explain projects/api/design.md
```

**出力例**：

```text
vault_root: /path/to/my-vault
target: projects/api/design.md
config_dir: projects/api
layers: [shosai.toml, projects/shosai.toml]

[exclude]
  paths = ["templates/**"]  # shosai.toml

[lint]
  unknown_fields = "warn"  # shosai.toml
  okf_conformance = true  # <built-in>
  allow_okf_standard_fields = true  # <built-in>

[freshness]
  ttl = "90d"  # projects/shosai.toml
  fallback_ttl = "0d"  # <built-in>
...
```

設定を変更した直後は `shosai config explain <path>` で意図どおりに上書き・継承されているか確認するのが確実です。

---

### 3.3 `shosai new`

対象ディレクトリのカスケード設定に従って新規ノートを作成します。保存前にメモリ上で `lint` を実行し、`error` が 1 件でもあればファイルを作成せず終了コード `1` を返します（`warn` のみであれば作成成功・終了コード `0`）。

```bash
shosai new <vault-rel-path> \
  [--title <str>] \
  [--type <str>] \
  [--field <KEY=VALUE>...] \
  [--body-file <path>] \
  [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `<vault-rel-path>` | 作成先パス。`.md` 拡張子は省略可能（`notes/idea` → `notes/idea.md`）。親ディレクトリが無ければ自動作成 |
| `--title <str>` | `title` を明示指定 |
| `--type <str>` | `type` を明示指定 |
| `--field <KEY=VALUE>` | 任意のトップレベルフロントマター値を指定（複数回指定可） |
| `--body-file <path>` | 初期 Markdown 本文を指定ファイルから読み込む |

**自動値の決定規則**：
- `title`: `--title` ＞ `--field title=...` ＞ `--body-file` の先頭 ATX H1（コードブロック外） ＞ ファイル名（`.md` 除く）
- `type`: `--type` ＞ `--field type=...` ＞ 設定の `default`
- `created_at`: フィールド定義がある場合、現在時刻（`type = "date"` なら `YYYY-MM-DD`、それ以外は UTC RFC 3339）を自動設定
- `stale_after`: フィールド定義がある場合、`now + [freshness].ttl` を自動設定
- その他定義済みフィールド: `--field` 指定値 ＞ 設定の `default`

**`--field KEY=VALUE` の型別指定方法**：
- `string` / `enum` / `date`: そのまま文字列として設定（例: `--field status=stable`）
- `datetime`: RFC 3339 日時は自動的に UTC `Z` 秒精度へ正規化（例: `--field created_at=2026-12-20T18:00:00+09:00` → `"2026-12-20T09:00:00Z"`）
- `integer` / `float` / `boolean`: スキーマ型に従ってパース（`boolean` は `true` / `false` のみ）
- `array`: 以下 3 通りすべてに対応
  - カンマ区切り: `--field tags=rust,cli,okf`
  - 複数回指定: `--field tags=rust --field tags=cli`
  - YAML インライン配列: `--field 'tags=["rust", "cli"]'`

**制約**：
- 既存ファイルがある場合は上書きせず終了コード `2`（`already_exists`）。
- OKF 予約ファイル（`index.md` / `log.md`）は `shosai new` では作成できません（終了コード `2`）。

**実行例**：

```bash
shosai new projects/api/rfc-001 \
  --title "API v2 認証設計" \
  --type "RFC" \
  --field status=draft \
  --field tags=api,auth \
  --field description="OAuth2 PKCE への移行設計" \
  --body-file ./draft-body.md
```

---

### 3.4 `shosai lint`

Vault 全体または指定パスに対し、3 軸検査（OKF 適合性・Vault スキーマ・鮮度）を実行します。

```bash
shosai lint [paths...] [--fix] [--fail-on-stale] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `[paths...]` | 検査対象のファイルまたはディレクトリ（複数指定可。省略時は Vault 全体） |
| `--fix` | 安全かつ決定論的な修復をインプレース適用 |
| `--fail-on-stale` | `SHS201`（期限到達）が 1 件以上ある場合も終了コード `1` を返す |

**`--fix` が行うこと・行わないこと**：

| 対象 | `--fix` の挙動 |
| :--- | :--- |
| UTF-8 BOM（`OKF005`） | 先頭 BOM を除去し、改行を LF に統一 |
| フロントマターなし（`OKF004`） | 先頭に新規フロントマターブロックを挿入して必須/既定項目を補完 |
| `title` 欠落・空白のみ | ①本文先頭 ATX H1（コードブロック外） ＞ ②ファイル名（`.md` 除く）で補完 |
| `stale_after` 欠落・空欄（`required != "off"` 時） | ①有効な `created_at` あり → `created_at + ttl`、②なし → `now + fallback_ttl` で補完 |
| 既存 `stale_after`（有効な日時） | **延長しない**（オフセット付き日時の UTC `Z` 正規化のみ） |
| `created_at` 欠落 | **補完しない**（既存の有効日時があれば UTC `Z` 正規化のみ） |
| その他定義項目の欠落・`null`・空文字（非空 `default` あり） | 設定の `default` で補完 |
| YAML 破損（`OKF001`） | **ファイルを一切変更しない** |
| 型違反・enum 許容値外（`SHS102`） | **既存値を上書きしない**（同一ファイル内の他項目は修復し、残存エラーとして終了コード `1` を返す） |
| 未定義キー・ネストした YAML 値 | **キー・構造・値を完全保持** |

**YAML キーの再出力順序（`new` / `lint --fix` / `fmt` / `renew` 共通）**：
1. 有効な `shosai.toml` の `frontmatter.fields` 定義順（親の定義順 → 子で新規追加された順）
2. `frontmatter.fields` に未定義の OKF 標準キー（元の出現順）
3. その他の未定義キー（元の出現順）

※ YAML コメントの保持は保証されません。2 回目以降の `lint --fix` は冪等（差分 0）です。

**`--json` 出力例**：

```json
{
  "ok": false,
  "summary": {
    "files_checked": 12,
    "files_fixed": 1,
    "errors": 1,
    "warnings": 2,
    "stale": 1
  },
  "diagnostics": [
    {
      "code": "SHS102",
      "axis": "vault",
      "severity": "error",
      "path": "notes/sample.md",
      "field": "status",
      "line": 3,
      "message": "invalid enum value 'wip' for field 'status'",
      "fixed": false
    }
  ]
}
```

---

### 3.5 `shosai fmt`

有効な YAML 1.2 フロントマターを持つ通常ノートに対し、**正規化整形のみ**を行います。欠落フィールドの補完やフロントマターの新規挿入は行いません。

```bash
shosai fmt [paths...] [--check] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `[paths...]` | 対象のファイルまたはディレクトリ（省略時は Vault 全体） |
| `--check` | 書き込みを行わず、差分があるファイル一覧を出力して終了コード `1` を返す |

**整形内容**：
- トップレベルキー順序の正規化（`shosai.toml` 定義順 → OKF 標準 → その他）
- 2 スペースインデント、LF 改行統一、先頭 UTF-8 BOM の除去
- 有効な RFC 3339 日時（`datetime` 型定義フィールドおよび `created_at` / `stale_after`）の UTC `Z` 表記統一
- フロントマター未付与・YAML 破損ファイルはスキップ（変更しない）

**`lint --fix` との使い分け**：
- 欠落メタデータの補完・手書きノートの取り込み整備 → `shosai lint --fix`
- CI / pre-commit でのスタイル統一チェック → `shosai fmt --check`

---

### 3.6 `shosai renew`

内容の現行性を人間またはエージェントが再確認したあと、対象ノートの `stale_after` を明示的に `now + ttl`（UTC RFC 3339）へ更新します。

```bash
shosai renew <paths...> [--ttl <duration>] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `<paths...>` | 更新対象のノートファイルまたはディレクトリ（1 つ以上必須。単一ノート指定時は `.md` 省略可） |
| `--ttl <duration>` | `[freshness].ttl` を一時上書きする期間指定（例: `90d`, `12h`, `30m`, `0d`） |

**挙動と注意点**：
- ディレクトリを指定した場合、その配下の全通常ノートが更新対象になります（予約ファイル・除外パスは対象外）。
- 書き込み前に全対象ファイルを検証し、1 件でも YAML 破損（`OKF001`）が含まれていれば全ファイルを変更せず終了コード `2`（`renew_failed`）で中断します。
- フロントマターが無いノートに `renew` を実行した場合は、`stale_after` のみを持つフロントマターが付与されます。

**実行例**：

```bash
# 設定値の ttl で単一ノートを更新（.md 省略可）
shosai renew guides/deploy

# 複数ファイルに 180 日間の期限を設定
shosai renew guides/deploy guides/backup --ttl 180d
```

---

### 3.7 `shosai inspect fields`

Vault 内（または指定ディレクトリ配下）の全通常ノートを走査し、トップレベルフロントマターキーの棚卸しを行います。Visibility フィルタは掛からず、`stale` や `deprecated` を含む全通常ノートが集計対象です。

```bash
shosai inspect fields [dir] [--verbose] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `[dir]` | 集計対象ディレクトリ（省略時は Vault 全体） |
| `--verbose` | 各キーの出現ファイルパス・行番号・検出型・空/null 状態まで詳細表示 |

**`definition_status` の分類**：
- `defined`: 対象ノートの有効な `shosai.toml` の `[frontmatter.fields]` に定義あり
- `okf_standard`: 未定義だが OKF v0.3 標準既知キーに該当
- `undefined`: いずれにも該当しない（タイポや独自キーの検出に有用）

**実行例**：

```bash
# 既存 Vault のメタデータ実態を把握
shosai inspect fields --verbose

# 未定義キーだけ抽出
shosai inspect fields --json | jq '.fields[] | select(.definition_status == "undefined")'
```

---

### 3.8 `shosai list`

Visibility ゲートを通過したノートをパス辞書順で列挙します。

```bash
shosai list [dir] [--include-stale] [--include-deprecated] [--all] [--json]
```

**通常出力形式（タブ区切り TSV）**：

```text
<path>\t<type>\t<status>\t<stale_after>\t<title>
```

（値が存在しない列は `-` が出力されます。）

**`--json` 出力要素の主なフィールド**：

```json
[
  {
    "path": "projects/api/rfc-001.md",
    "title": "API v2 認証設計",
    "description": "OAuth2 PKCE への移行設計",
    "type": "RFC",
    "status": "draft",
    "stale_after": "2027-03-20T00:00:00Z",
    "freshness": "fresh",
    "warnings": [],
    "frontmatter": {
      "type": "RFC",
      "status": "draft",
      "title": "API v2 認証設計",
      "description": "OAuth2 PKCE への移行設計",
      "tags": ["api", "auth"],
      "stale_after": "2027-03-20T00:00:00Z"
    }
  }
]
```

`freshness` の取りうる値：
- `"fresh"`: 有効な `stale_after` があり `now < stale_after`
- `"stale"`: 有効な `stale_after` があり `now >= stale_after`
- `"evergreen"`: `stale_after` の `required == "off"` かつ `stale_after` 未指定（恒久ノート）
- `"unknown"`: `stale_after` が必要なのに欠落・日時形式不正、またはフロントマター破損/未付与

---

### 3.9 `shosai read`

ノート本文または特定の見出しセクションを取得します。非現行ノートへのアクセスは既定でブロックされます。

```bash
shosai read <vault-rel-path> [--section <heading>] [--include-stale] [--include-deprecated] [--all] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `<vault-rel-path>` | ノートパス（`.md` 省略可） |
| `--section <heading>` | 一致する ATX 見出し（`#` を除いた見出しテキスト）から、同レベル以上の次見出し直前までを抽出 |
| `--include-stale` | 期限切れ・鮮度不明ノートの閲覧を許可 |
| `--include-deprecated` | `status: deprecated` ノートの閲覧を許可 |
| `--all` | すべての Visibility 制約を解除（フロントマター未付与・破損や非対象 `status` を含む） |

**`--section` の仕様**：
- トップレベルの ATX 見出し（`# 見出し`, `## 見出し` 等）の見出しテキストと**完全一致**で検索します（前後の空白はトリムされます）。
- コードブロック（```` ``` ```` / `~~~` / インデント）内の `#` 行は見出しとして誤認されません。
- 見出しが見つからない場合は終了コード `2`（`section_not_found`）を返します。

**ブロック時・解除時の挙動**：
- 非現行ノートを解除フラグなしで `read` すると本文を出力せず**終了コード `3`**で終了します。`deprecated` ノートに `superseded_by` があれば後継パスが表示されます。
- 解除フラグ付きで非現行ノートを閲覧した場合、通常出力では本文先頭に `# [WARNING: ...]` バナーが挿入され、`--json` 出力では `warnings` 配列に警告が入ります。

**実行例**：

```bash
# 通常閲覧（.md 省略可）
shosai read projects/api/rfc-001

# 特定セクションだけ抽出（例: `## 3. 認証フロー`）
shosai read projects/api/rfc-001 --section "3. 認証フロー"

# 廃止ノートを明示的に履歴参照
shosai read archive/legacy-auth --include-deprecated
```

---

### 3.10 `shosai search`

Visibility ゲートを通過したノートの本文（フロントマター外の全行）を実ファイル行番号付きで全文検索します。

```bash
shosai search <pattern> [dir] [-i] [-F] [-C <lines>] [--include-stale] [--include-deprecated] [--all] [--json]
```

| 引数 / オプション | 説明 |
| :--- | :--- |
| `<pattern>` | 正規表現パターン（`-F` 指定時は固定文字列） |
| `[dir]` | 検索対象ディレクトリ（省略時は Vault 全体） |
| `-i`, `--ignore-case` | 大文字・小文字を区別しない |
| `-F`, `--fixed-strings` | パターンを正規表現ではなくリテラル文字列として扱う |
| `-C`, `--context <LINES>` | 一致行の前後 `<LINES>` 行をコンテキスト表示（一致行は `:`、コンテキスト行は `-`） |
| `--include-stale` / `--include-deprecated` / `--all` | Visibility ゲートの解除フラグ |

**サイレント死角防止サマリ**：
- 現行ノートに一致しなくても、除外された `stale` / `deprecated` ノートに一致があった場合は、本文を漏らさず末尾に `skipped:` 行（理由・対象パス・`superseded_by` 転送先・解除に必要なフラグ）を出力します。
- 可視ノートの一致が **0 件** の場合、除外ヒットの有無にかかわらず**終了コード `1`**を返します（エラーではなく「現行ヒットなし」の合図）。

**通常出力例**：

```text
projects/api/rfc-001.md [type=RFC | status=draft | stale_after=2027-03-20T00:00:00Z]
  18: PKCE を必須とし、Implicit Flow は廃止する。
---
skipped: 1 deprecated note matched ("archive/oauth-v1.md" -> "projects/api/rfc-001.md"; pass --include-deprecated to view)
```

**`--json` 出力構造**：

```json
{
  "query": {
    "pattern": "PKCE",
    "dir": null,
    "ignore_case": false,
    "fixed_strings": false,
    "context": 0
  },
  "hits": [
    {
      "path": "projects/api/rfc-001.md",
      "type": "RFC",
      "status": "draft",
      "stale_after": "2027-03-20T00:00:00Z",
      "freshness": "fresh",
      "warnings": [],
      "matches": [
        { "line_number": 18, "text": "PKCE を必須とし、Implicit Flow は廃止する。", "is_context": false }
      ]
    }
  ],
  "skipped": [
    {
      "path": "archive/oauth-v1.md",
      "reason": "deprecated",
      "reasons": [{ "kind": "deprecated", "superseded_by": "projects/api/rfc-001.md" }],
      "superseded_by": "projects/api/rfc-001.md",
      "unlock_flag": "--include-deprecated"
    }
  ],
  "redirects": [
    {
      "from": "archive/oauth-v1.md",
      "to": "projects/api/rfc-001.md",
      "reason": "deprecated"
    }
  ]
}
```

---

## 4. `shosai.toml` 徹底ガイド

### 4.1 エンジン組込既定値（OKF 最小構成）

ルート `shosai.toml` に `[vault] root = true` のみを記述した場合の既定値です。

| セクション・キー | 既定値 |
| :--- | :--- |
| `exclude.paths` | `[]` |
| `lint.unknown_fields` | `"allow"` |
| `lint.okf_conformance` | `true` |
| `lint.allow_okf_standard_fields` | `true` |
| `freshness.ttl` | `"30d"` |
| `freshness.fallback_ttl` | `"0d"` |
| `search.active_statuses` | `["draft", "stable"]` |
| `search.allow_missing_status` | `true` |
| `frontmatter.fields.type` | `type = "string"`, `required = "warn"`, `default = "Note"` |
| `frontmatter.fields.title` | `type = "string"`, `required = "off"` |
| `frontmatter.fields.description` | `type = "string"`, `required = "off"` |
| `frontmatter.fields.status` | `type = "enum"`, `values = ["draft", "stable", "deprecated"]`, `required = "off"` |
| `frontmatter.fields.stale_after` | `type = "datetime"`, `required = "off"` |

### 4.2 `[freshness]` の期間指定と `fallback_ttl`

- `ttl` / `fallback_ttl` の書式は `<非負整数><単位>` です（単位: `d` 日、`h` 時間、`m` 分、`s` 秒）。例: `"30d"`, `"90d"`, `"12h"`, `"0d"`。
- `fallback_ttl` は、`created_at` が無い既存ノートへ `lint --fix` で初めて `stale_after` を補完するときの猶予期間です。既定の `"0d"` は「古い情報を勝手に現行扱いするより、まず再確認対象（即期限到達）として表面化させる」ための安全な初期値です。

### 4.3 フィールド型と検査・正規化ルール

| `type` | 許容する YAML 値 | `fix` / `fmt` での正規化 | 追加プロパティ |
| :--- | :--- | :--- | :--- |
| `string` | YAML 文字列 | 保持（必要時クォート） | `default` |
| `integer` | 整数（文字列 `"42"` は不可） | 10 進整数リテラル | `default` |
| `float` | 整数または浮動小数点数 | 数値リテラル | `default` |
| `boolean` | `true` / `false`（`yes`/`no` 不可） | `true` / `false` | `default` |
| `date` | 実在暦日の `YYYY-MM-DD` 文字列 | `"YYYY-MM-DD"` に統一 | `default` |
| `datetime` | オフセット付き RFC 3339 文字列 | 同一瞬間の UTC `"YYYY-MM-DDTHH:MM:SSZ"` に変換 | `default` |
| `enum` | `values` に含まれる文字列 | 保持（許容値外は上書きせずエラー） | `values`（必須）, `default` |
| `array` | YAML シーケンス | 要素順序を維持して整形 | `item_type`（任意）, `values`（`item_type = "enum"` 時必須）, `default` |

`lint.allow_okf_standard_fields = true`（既定）のとき、以下の 15 個の OKF v0.3 標準キーは `frontmatter.fields` に未記載でも `SHS103` になりません：
`okf_version`, `type`, `title`, `description`, `tags`, `status`, `superseded_by`, `stale_after`, `generated`, `verified`, `sources`, `parameters`, `runtime`, `computation`, `usage_window`。

### 4.4 階層カスケードの具体例

```text
my-vault/
├── shosai.toml            # 全社/全体ルール（ttl = "30d", stale_after required = "error"）
├── notes/
│   └── ...                # ルートの設定をそのまま適用
├── specs/
│   ├── shosai.toml        # 設計書向け上書き（ttl = "90d", owner フィールド追加）
│   └── api-v2.md
└── evergreen/
    ├── shosai.toml        # 恒久リファレンス向け上書き（stale_after required = "off"）
    └── glossary.md
```

**`specs/shosai.toml` の例（`[vault] root = true` は書かない）**：

```toml
[freshness]
ttl = "90d"

[frontmatter.fields.owner]
type = "string"
required = "warn"
```

**`evergreen/shosai.toml` の例**：

```toml
# 親の type = "datetime" はそのまま継承し、required だけ "off" に上書き
[frontmatter.fields.stale_after]
required = "off"
```

**マージの重要ポイント**：
- 配列（`exclude.paths`, `search.active_statuses`, `values`）は子で指定すると**親配列を置換**します（結合されません）。
- `[frontmatter.fields.<name>]` で `type` を変更すると、親の `default` / `values` / `item_type` は一度クリアされ、子の指定のみが有効になります。

### 4.5 実践設定パターン

#### パターン A: 個人用ナレッジベース（気軽な記述重視）

```toml
[vault]
root = true

[exclude]
paths = ["templates/**", "attachments/**"]

[lint]
unknown_fields = "allow"

[freshness]
ttl = "90d"
fallback_ttl = "14d"

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = true

[frontmatter.fields.type]
type = "string"
required = "warn"
default = "Note"

[frontmatter.fields.title]
type = "string"
required = "warn"

[frontmatter.fields.status]
type = "enum"
values = ["draft", "stable", "deprecated"]
required = "off"

[frontmatter.fields.stale_after]
type = "datetime"
required = "off"
```

#### パターン B: 厳格な技術・運用ナレッジベース（鮮度・ステータス必須）

```toml
[vault]
root = true

[exclude]
paths = ["templates/**", "inbox/README.md"]

[lint]
unknown_fields = "warn"
okf_conformance = true
allow_okf_standard_fields = true

[freshness]
ttl = "30d"
fallback_ttl = "0d"

[search]
active_statuses = ["draft", "stable"]
allow_missing_status = false

[frontmatter.fields.type]
type = "string"
required = "error"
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
item_type = "string"
required = "off"
```

---

## 5. 実践ワークフロー集

### 5.1 既存 Obsidian Vault への段階的導入

1. **最小設定を配置**（既存 `index.md` / `log.md` に触れない）
   ```bash
   shosai init --config-only
   ```
2. **既存フィールドを棚卸し**
   ```bash
   shosai inspect fields --verbose
   ```
3. **現状の問題点を把握**
   ```bash
   shosai lint
   ```
4. **運用に合わせて `shosai.toml`（およびサブディレクトリ `shosai.toml`）を調整**し、実効値を確認
   ```bash
   shosai config explain projects/
   ```
5. **安全に直せる項目を一括整備**（必要に応じて Git で事前コミットしておくと差分確認が容易）
   ```bash
   shosai lint --fix
   git diff
   ```
6. **現行ノートの見え方を確認**
   ```bash
   shosai list
   shosai search -i "設計"
   ```

### 5.2 ノートの廃止（`deprecated` 化）と後継誘導

古い仕様書や手順書を削除せず履歴として残す場合：

1. 後継ノートを `shosai new` 等で作成する。
2. 旧ノートのフロントマターに `status: deprecated` と `superseded_by`（Vault 相対パス）を設定する。
   ```yaml
   status: deprecated
   superseded_by: specs/auth-v2.md
   ```
3. `shosai lint` で `superseded_by` に Vault 外パス（`../` 等）が混入していないか確認する（`OKF003`）。
4. 以降、`shosai list` / `shosai search` の通常結果から旧ノートは自動除外され、検索ヒット時や `shosai read` ブロック時には後継パス `specs/auth-v2.md` が自動的に案内されます。

### 5.3 鮮度レビュー棚卸しと `renew`

期限切れ（`stale`）の非廃止ノートだけを抽出して確認し、内容がまだ有効なものだけ期限延長します。

```bash
# 期限切れノート一覧を抽出（deprecated を除く）
shosai list --include-stale --json \
  | jq -r '.[] | select(.freshness == "stale") | "\(.stale_after)\t\(.path)\t\(.title)"'

# 内容を確認したうえで個別に期限延長
shosai read guides/network-setup --include-stale
shosai renew guides/network-setup --ttl 90d
```

### 5.4 `jq` 連携・AI エージェント／スクリプト活用レシピ

```bash
# 特定タグを持つ現行ノートだけを一覧表示
shosai list --json \
  | jq -r '.[] | select((.frontmatter.tags // []) | index("security")) | .path'

# status が stable のノートだけを抽出
shosai list --json \
  | jq -r '.[] | select(.status == "stable") | "\(.path): \(.description)"'

# read の終了コード 3 を検知して superseded_by へ自動フォールバックする例
out=$(shosai --json read archive/old-doc)
rc=$?
if [ "$rc" -eq 3 ]; then
  next=$(printf '%s' "$out" | jq -r '.error.superseded_by // empty')
  if [ -n "$next" ]; then
    shosai read "$next"
  fi
fi
```

### 5.5 Git pre-commit / CI での検証ゲート

```bash
# 1. スキーマ・OKF 適合性チェック（error があれば exit 1）
shosai lint

# 2. フロントマター整形チェック（未整形ファイルがあれば exit 1）
shosai fmt --check

# 3. 鮮度切れも CI で失敗させたい場合
shosai lint --fail-on-stale
```

---

## 6. 診断コード詳細とトラブルシューティング

### 6.1 診断コード別の原因と対処

| コード | 軸 | 既定重大度 | 主な原因 | 対処方法 |
| :--- | :--- | :--- | :--- | :--- |
| `OKF001` | `okf` | `error` | 閉じ `---` 欠落、YAML 1.2 構文エラー、ルートがマッピング以外、同一マッピング内の重複キー | `lint --fix` では書き換えないため、該当ファイルのフロントマターを手動修正する |
| `OKF002` | `okf` | `error` | ルート `index.md` のフロントマター / `okf_version` 欠落、サブ `index.md` や `log.md` へのフロントマター付与、`log.md` の不正な `##` 日付見出し | 予約ファイルの規約に合わせて手動修正する（サブ `index.md` と `log.md` はフロントマターを削除） |
| `OKF003` | `okf` | `error` | `stale_after` が RFC 3339 不適合、`generated.by` / `verified[].by`・`at` / `sources[].resource` 欠落、`superseded_by` の Vault 外参照（`../` 等） | 該当 OKF 標準フィールドの形式またはパスを手動修正する |
| `OKF004` | `okf` | `warn` | 通常ノートに YAML フロントマターが存在しない | `shosai lint --fix <path>` で先頭にフロントマターを挿入する |
| `OKF005` | `okf` | `warn` | ファイル先頭に UTF-8 BOM がある | `shosai lint --fix <path>` または `shosai fmt <path>` で自動除去する |
| `SHS101` | `vault` | 設定値 | `required` 指定フィールドが欠落、`null`、または空文字 `""` | `default` がある項目や `title`/`stale_after` は `lint --fix` で補完可能。それ以外は値を記入 |
| `SHS102` | `vault` | `error` | 型不一致、`enum` 許容値外、`array` 要素型不一致（例: `datetime` に日付のみ `YYYY-MM-DD` を記載） | 不正値は保護のため自動上書きされないため、正しい型・値へ手動修正する |
| `SHS103` | `vault` | 設定値 | `frontmatter.fields` に未定義のトップレベルキーがある | タイポなら修正。正規のキーなら `shosai.toml` へフィールド定義を追加する |
| `SHS201` | `freshness` | `info` | `status != "deprecated"` かつ `now >= stale_after` | ノート内容を確認し、現行なら `shosai renew <path>`、古いなら更新または `deprecated` 化する |

### 6.2 よくあるエラーと対処

- **`vault_root_not_found`（exit `2`）**:
  - 現在のディレクトリから親方向に `[vault] root = true` を持つ `shosai.toml` が見つかりません。`--vault <DIR>` を指定するか、Vault ルートで `shosai init --config-only` を実行してください。
- **`config_error`（exit `2`）**:
  - `shosai.toml` に未知のキー、型不正、サブディレクトリでの `root = true`、`enum` の `values` 欠落、`default` の型不一致などがあります。エラーメッセージのファイル名・キー名を確認して修正してください。
- **`concurrent_modification`（exit `2`）**:
  - `lint --fix` / `fmt` / `renew` の実行中に、Obsidian や同期ツール等によって対象ファイルが外部から書き換えられました。データ消失を防ぐため書き込みを中断しています。ファイル状態を確認のうえ再実行してください。
- **`read` が終了コード `3` を返す**:
  - 対象ノートが `stale` / `deprecated` / 非対象 `status` のため、誤って古い情報を参照しないようブロックされています。`superseded_by` が示されていれば後継ノートを参照し、履歴調査が必要な場合のみ `--include-stale` / `--include-deprecated` / `--all` を付けて再実行してください。
