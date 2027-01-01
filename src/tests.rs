//! 削除の経路を、ごみ箱の判定を差し替えて確かめる。
//! 実際に消すのは、このテストが作った疑似 target の中だけ。
//! 疑似データは `%TEMP%\scopula-tests\<pid>-<名前>` に作り、テストでは削除しない。

use super::*;
use std::fs::{self, File};
use std::time::Duration;

const DAY: u64 = 86_400;
const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n";

/// PID の再利用で前回の残りと重ならないよう、プロセスで最初に取った UNIX 時刻（ナノ秒）を名前に含める。
fn fixture(name: &str) -> PathBuf {
    static START: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    let t = START.get_or_init(|| {
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    });
    let d = std::env::temp_dir()
        .join("scopula-tests")
        .join(format!("{}-{t}-{name}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn put(path: &Path, age_secs: u64, content: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    let f = File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
        .unwrap();
}

/// 10日前の incremental（1000 バイト）を持つ target を作る。
fn make_target(base: &Path, name: &str) -> PathBuf {
    let t = base.join(name).join("target");
    put(&t.join("CACHEDIR.TAG"), 30 * DAY, CARGO_TAG.as_bytes());
    put(&t.join("debug/.cargo-lock"), 10 * DAY, b"");
    put(&t.join("debug/incremental/x/s.bin"), 10 * DAY, &[0u8; 1000]);
    t
}

fn disabled(_: &Path) -> trash::Trash {
    trash::Trash::Disabled
}
fn enabled(_: &Path) -> trash::Trash {
    trash::Trash::Enabled
}
fn unknown(_: &Path) -> trash::Trash {
    trash::Trash::Unknown("テスト".to_string())
}

fn run_all(
    base: &Path,
    targets: &[PathBuf],
    trash_of: fn(&Path) -> trash::Trash,
) -> Vec<TargetReport> {
    let cfg = &Config::default();
    let logger = Logger::new(base.join("logs"), "t".to_string());
    let ctx = Ctx {
        cfg,
        limits: cfg.limits(),
        dry_run: false,
        logger: &logger,
        trash_of,
    };
    process_all(targets, &ctx)
}

#[test]
fn ごみ箱が無効なら計画した項目だけを消す() {
    let b = fixture("main-run");
    let t = make_target(&b, "a");
    put(&t.join("debug/app.exe"), 10 * DAY, b"exe");
    put(&t.join("model/m.bin"), 10 * DAY, b"model");
    let r = &run_all(&b, std::slice::from_ref(&t), disabled)[0];
    assert!(r.skipped.is_none(), "{:?}", r.skipped);
    assert_eq!(r.deleted_bytes, 1000);
    assert_eq!((r.statuses.deleted, r.statuses.failed), (1, 0));
    assert!(r.warnings.is_empty());
    assert!(!t.join("debug/incremental/x").exists());
    for kept in ["debug/app.exe", "model/m.bin", "debug/.cargo-lock"] {
        assert!(t.join(kept).exists(), "{kept}");
    }
}

#[test]
fn ごみ箱が有効または不明なら削除せず見送る() {
    for (name, f) in [("enabled", enabled as fn(&Path) -> _), ("unknown", unknown)] {
        let b = fixture(&format!("main-trash-{name}"));
        let t = make_target(&b, "a");
        let r = &run_all(&b, std::slice::from_ref(&t), f)[0];
        let why = r.skipped.as_deref().unwrap();
        assert!(why.contains("元に戻せるか"), "{name}: {why}");
        assert_eq!(r.deleted_bytes, 0);
        assert!(t.join("debug/incremental/x/s.bin").exists());
    }
}

/// 削除を共有せずに開く（読み込み中の DLL のように、消せないファイルにする）。
fn hold(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    File::options().read(true).share_mode(1).open(path).unwrap()
}

#[test]
fn 使用中のファイルがあっても残りは消し切り_次のtargetへ進む() {
    let b = fixture("main-in-use");
    let (t1, t2) = (make_target(&b, "a"), make_target(&b, "b"));
    let x = t1.join("debug/incremental/x");
    put(&x.join("a/held.dll"), 10 * DAY, &[0u8; 300]);
    put(&x.join("a/other.bin"), 10 * DAY, &[0u8; 50]);
    put(&x.join("z/deep/f.bin"), 10 * DAY, &[0u8; 50]);
    let held = hold(&x.join("a/held.dll"));
    let reports = run_all(&b, &[t1, t2.clone()], disabled);
    drop(held);
    let r = &reports[0];
    assert_eq!((r.statuses.deleted, r.statuses.failed), (0, 1));
    assert_eq!(r.deleted_bytes, 1100, "消えた分だけを数える");
    assert!(r.warnings[0].contains("held.dll"), "{:?}", r.warnings);
    assert!(x.join("a/held.dll").exists());
    assert!(!x.join("a/other.bin").exists());
    assert!(!x.join("z").exists());
    assert!(!x.join("s.bin").exists());
    assert_eq!(reports[1].statuses.deleted, 1);
    assert!(!t2.join("debug/incremental/x").exists());
}

fn junction(link: &Path, to: &Path) {
    // mklink は `/` 区切りをスイッチと読むので `\` にそろえる。
    let win = |p: &Path| p.display().to_string().replace('/', "\\");
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J", &win(link), &win(to)])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn リンクは外すだけで先を消さない() {
    // held があると、失敗後に子ごとに消し直す経路も通る。
    for with_held in [false, true] {
        let b = fixture(&format!("remove-link-{with_held}"));
        let t = make_target(&b, "a");
        let x = t.join("debug/incremental/x");
        put(&b.join("outside/keep.txt"), 0, b"keep");
        junction(&x.join("link"), &b.join("outside"));
        let held = with_held.then(|| hold(&x.join("s.bin")));
        let r = &run_all(&b, std::slice::from_ref(&t), disabled)[0];
        drop(held);
        assert_eq!(r.statuses.failed, u64::from(with_held));
        assert!(std::fs::symlink_metadata(x.join("link")).is_err());
        assert!(b.join("outside/keep.txt").exists());
    }
}

#[test]
fn 浅い走査で読めなければpなしにせず走査エラーとして見送る() {
    let b = fixture("main-shallow-missing");
    // 探索の後に消えた target（読めない）。
    let t = b.join("gone/target");
    let reports = run_all(&b, std::slice::from_ref(&t), disabled);
    let r = &reports[0];
    assert_eq!(r.skipped.as_deref(), Some("走査エラー 1 件"));
    assert_eq!(r.scan_errors, 1);
    assert_eq!(r.unreadable, vec![t.display().to_string()]);
    assert!(r.items.is_empty());
}

#[test]
fn 更新が直近または未来のtargetは理由を分けて見送る() {
    let b = fixture("main-recent");
    let recent = make_target(&b, "recent");
    put(&recent.join("debug/build/x/f"), 600, b"x");
    let future = make_target(&b, "future");
    let f = future.join("debug/build/y/f");
    put(&f, 0, b"x");
    File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(DAY))
        .unwrap();
    let reports = run_all(&b, &[recent, future.clone()], disabled);
    assert_eq!(
        reports[0].skipped.as_deref(),
        Some("直近2時間以内に更新あり")
    );
    let why = reports[1].skipped.as_deref().unwrap();
    let dir = future.join(r"debug\build\y").display().to_string();
    assert_eq!(why, format!("未来の更新時刻のファイルあり（{dir} の下）"));
}

#[test]
fn pが1つも無いtargetは走査もr4もせず見送る() {
    let b = fixture("main-nop");
    let t = b.join("cache/target");
    put(&t.join("CACHEDIR.TAG"), 30 * DAY, CARGO_TAG.as_bytes());
    put(&t.join("tmp/old/f"), 10 * DAY, b"x");
    let reports = run_all(&b, &[t], disabled);
    assert_eq!(reports[0].skipped.as_deref(), Some("P なし"));
    assert!(reports[0].items.is_empty());
}
