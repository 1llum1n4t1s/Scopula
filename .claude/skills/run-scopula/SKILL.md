---
name: run-scopula
description: Scopula（Rust の target を掃除する Windows 専用 CLI）のビルド・起動・実行・テスト・動作確認・dry-run。sweep の挙動を実データに触れずに確かめるときに使う。
---

Windows の CLI（画面なし）。`smoke.mjs` がビルドし、一時フォルダーに作る疑似 target だけへ
`sweep --dry-run` を実行して照合する。パスはリポジトリ直下から。

**実データへ `sweep` を向けない。** 削除は元に戻せない。手で実行するときも必ず `--dry-run`・`--home`・`--root` を付ける
（`--root` を省くと全ドライブの target が対象、`--home` を省くと本人の設定とログを使う）。
`scripts/Install-Scopula.ps1` はタスク登録をするので実行しない。

## 実行（driver）

```bash
bun --no-env-file .claude/skills/run-scopula/smoke.mjs
```

すべて `OK` で終了コード0。10日前の `incremental` を持つ target は「削除予定 1000 B」（R2）、直近に更新した target は「見送り」になる。
ごみ箱が有効なボリュームでは、前者も「元に戻せるか確認できないため見送り」になる（これも合格）。
成功すると作業フォルダー（`%TEMP%\scopula-smoke-*`）は消え、失敗すると残る。

## 単発の実行

ビルド先は AGENTS.md の指定で `%TEMP%\scopula-build\target`（driver も同じ場所を使う）。

```bash
CARGO_TARGET_DIR="$TEMP/scopula-build/target" cargo build --locked
"$TEMP/scopula-build/target/debug/scopula.exe" --help
```

## テスト（1モジュールだけ）

```bash
CARGO_TARGET_DIR="$TEMP/scopula-build/target" cargo test --locked discover::
```

`4 passed`。疑似データは `%TEMP%\scopula-tests` に残る（片付け方は AGENTS.md）。
