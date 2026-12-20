# Shosai (書斎) development task runner

set shell := ["bash", "-euo", "pipefail", "-c"]

# レシピ一覧を表示
default:
    @just --list

# ローカル一括検証ゲート（フォーマット・Clippy・cargo-deny・テスト）
check: fmt-check lint deny test

# コード整形を適用
fmt:
    cargo fmt --all

# コード整形の差分検査
fmt-check:
    cargo fmt --all -- --check

# Clippy 静的解析（警告をすべてエラー扱い）
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# 依存クレートの脆弱性・ライセンス・禁止クレート検査
deny:
    cargo deny check

# 全テスト実行（nextest + doctest）
test *ARGS:
    cargo nextest run --workspace {{ARGS}}
    cargo test --workspace --doc

# ワークスペース全体をデバッグビルド
build:
    cargo build --workspace

# リリースバイナリ（target/release/shosai）をビルド
build-release:
    cargo build --release -p shosai-cli

# 静的リンクのリリースポータブルバイナリ（musl）をビルド
build-static target="x86_64-unknown-linux-musl":
    cargo build --release --target {{target}} -p shosai-cli

# cargo-binstall のマニフェスト解決を dry-run 検証
binstall-check:
    cargo binstall --manifest-path crates/shosai-cli/Cargo.toml --strategies crate-meta-data --dry-run --no-confirm shosai-cli

# shosai CLI を実行（例: just run --help）
[positional-arguments]
run *ARGS:
    cargo run -p shosai-cli -- "$@"

# ビルド成果物を削除
clean:
    cargo clean
