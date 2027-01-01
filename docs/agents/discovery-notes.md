# 探索（target の見つけ方）の設計メモ

- 固定ドライブを自分で走査する（深さの段ごとに最大8スレッド）。Everythingは、索引の除外設定でtargetが見えなくなるので使わない。ごみ箱が有効なドライブ（Google Driveの仮想ドライブも固定ドライブとして見える）は走査しない。読めないドライブがあれば、残りを処理して終了コード2にする。`--root`なしでは`%SystemRoot%`とProgram Filesへ下りない。読めないフォルダーは飛ばし、件数だけログに書く。`--root`自体が読めなければ終了コード2。
- target判定は`CACHEDIR.TAG`の本文（cargo製）、または`.rustc_info.json`（先頭が`{"rustc_fingerprint":`）と直下のP。cargoはtargetを自分で作ったときだけ`CACHEDIR.TAG`を書くため、他のツールが先に作ったtargetには無い。`--target-dir .`などで成果物が混ざったプロジェクトのルート（`Cargo.toml`・`.git`がある）、それを直下に持つ親フォルダー、ドライブのルートはtargetとせず、タグの無いtargetではR4も動かさない（利用者の`tmp`を消さないため）。P判定は直下の`.cargo-lock`の有無で、cargo製の`CACHEDIR.TAG`を持つtriple（`<triple>\debug`など）の子も見る。
- 探索結果は`fs::canonicalize`で実体のパスにそろえ（`\\?\`・`\\?\UNC\`は外す）、ジャンクション経由の重複を除く。別のtargetの内側にあるtargetは除く。
- 走査エラーが1件でもあるtargetは見送る（先頭10件を記録）。
- Pが1つも無いtarget（cargoのregistry・gitキャッシュなど、署名入りのCACHEDIR.TAGだけを持つもの）は、走査もR4もせず「P なし」で見送る。
