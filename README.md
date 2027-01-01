# Scopula

Rust の `target` に溜まる古い成果物を定期的に掃除する Windows 専用の CLI です。全ドライブの target を探し、使われていない古い世代だけを消します。

## 導入

配布バイナリはありません。PowerShell 7 でリポジトリの導入スクリプトを実行します。

```powershell
.\scripts\Install-Scopula.ps1 -DryRun   # 内容だけを表示
.\scripts\Install-Scopula.ps1           # ビルド・複製・設定の雛形・タスク登録
```

- `-InstallDirectory`（既定 `%USERPROFILE%\.local\Scopula`）に exe・`config.toml`・`logs` を置き、`-CargoTargetDirectory`（既定 `%TEMP%\scopula-build\target`）でビルドします。既存の `config.toml` は上書きしません。
- タスク `Scopula` を毎日 04:00（逃した回は次の機会）に本人の通常権限で登録します。上限2時間です。
- 解除は `Unregister-ScheduledTask -TaskName Scopula -Confirm:$false`、フォルダーは手で削除します。
- CI は `windows-latest` で fmt・clippy・test を流します。手でビルドするときは `CARGO_TARGET_DIR` をリポジトリ外に置きます。

## 使い方

```powershell
scopula sweep --dry-run          # 削除予定と見送り理由だけを表示
scopula sweep                    # 掃除
scopula sweep --root D:\work     # 指定フォルダーの下だけを走査
scopula sweep --dry-run --json   # JSON で出力
scopula sweep --home D:\x        # 設定・ログの置き場（既定 %LOCALAPPDATA%\Scopula）
```

- target は全固定ドライブを走査して探します（Everything は使いません）。cargo 製の `CACHEDIR.TAG` か、cargo の `.rustc_info.json` と `.cargo-lock` を持つフォルダー（`Cargo.toml`・`.git` のあるプロジェクトのルートと、それを直下に持つフォルダーは除く）が目印です。ごみ箱が有効なドライブは走査しません。`.git`・`node_modules`・ごみ箱・リンクの下と、`--root` を付けないときの Windows・Program Files は対象外です。
- 窓を出さないため、手で実行するときは `| more` か `Start-Process -Wait -NoNewWindow` で終了を待ってください。

## 何を消すか

`.cargo-lock` を持つフォルダー（P）ごとに判定します。R1 旧配置（7日）、R2 `incremental`（7日）、R3 使用中でない `build\<pkg>\<hash>`（7日）、R4 `target\tmp`（3日。`CACHEDIR.TAG` のある target だけ）、R5 80GiB 超過時の `incremental`・`build`、R6 30日古い P です。R3 は指紋の `deps` を最近のユニットから推移的にたどり、届くものを使用中とします。P 直下の exe・pdb・dll などは消しません。

次の target はその回見送ります: P なし、ごみ箱が有効・判定不能、cargo が使用中、読めない項目がある、2時間以内（または未来）の更新がある。

## 戻せるか（重要）

ごみ箱を経由せず直接消します。**消したものは戻せません**。そのため、利用者がごみ箱を無効（`NukeOnDelete=1` か `NoRecycleFiles=1`）にしたボリュームでだけ動きます。リンクは外すだけで、中は辿りません。使用中のファイル（rust-analyzer が読み込んだ DLL など）は残し、ほかは消し切ります。

## 設定・記録

`<home>\config.toml` で `recent_hours`・`*_days`・`cap_gib`・`warn_gib`・`exclude`（絶対パス）・`log_keep_days` を上書きできます。未知の項目はエラーです。

ログは `<home>\logs\scopula-YYYY-MM-DD.log` です。終了コードは `0` 正常 / `1` 掃除後も `warn_gib` を超える target がある / `2` 実行できなかった、または読めないドライブがある / `3` 消せなかった項目がある（`1`・`2` より優先。ログの「消し切れません」に理由）、です。

設計は [DESIGN.md](DESIGN.md)、変更履歴は [CHANGELOG.md](CHANGELOG.md)、開発の規則は [AGENTS.md](AGENTS.md)。ライセンスは MIT（[LICENSE](LICENSE)）。
