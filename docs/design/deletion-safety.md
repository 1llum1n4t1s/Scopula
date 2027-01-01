# 削除の安全境界

- ごみ箱判定（`trash.rs`）: ポリシー `NoRecycleFiles` を優先し、なければボリュームの `NukeOnDelete` を見る。無効（`Trash::Disabled`）だけが削除可。有効・判定不能は理由つきで見送る。無効なボリュームの削除は戻せない。
- ロック（`scan::acquire_locks`）: P ごとの `.cargo-lock`・`.cargo-build-lock`・`.cargo-artifact-lock` を `File::try_lock` で取る。ファイルは作らず、共有モードを0にしない（cargo を止めない）。取れなければ見送る。
- 直近更新: 直近2時間以内に更新があった target は触らない。
- 削除（`remove.rs`）: 消す直前に、項目が target の中（target 自身は不可）の実フォルダーで、実体のパスが走査時と同じことを確かめ、違えば消さない。標準の `remove_dir_all`（ハンドル基点で、リンクの先に入らない）で消し、失敗したら子ごとに消し直して、使用中のもの以外を消し切る。rust-analyzer が `build` の proc-macro の DLL を掴んでいることがあるため。残りを数え直し、消えた分だけを削除量に入れる。失敗は再試行せず、次の項目・target へ進み、終了コード 3 にする。次回の実行で改めて対象になる。
- テスト: 削除の経路は `trash_of` を注入した単体テスト（`src/tests.rs`）と `tests/cli.rs` で、`%TEMP%\scopula-tests` の疑似 target だけを使って確かめる。実データへは `--dry-run` だけを向ける。
