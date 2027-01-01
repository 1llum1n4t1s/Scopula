//! target フォルダーの探索。固定ドライブ（`--root` 指定時はそのフォルダー）の下を自分で走査する。
//! Everything は使わない（索引から target を除外する設定だと、黙って見つからなくなるため）。

use crate::config::Config;
use crate::trash::{self, Trash};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

/// `GetDriveTypeW` の固定ドライブ。
const DRIVE_FIXED: u32 = 3;
/// 走査のスレッド数の上限。
const MAX_THREADS: usize = 8;
/// 全ドライブの走査で下りないフォルダーの環境変数（OS とインストール済みのプログラム）。
const SYSTEM_DIR_VARS: [&str; 3] = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"];
/// 走査で下りないフォルダー名。
const WALK_SKIP: [&str; 3] = [".git", "node_modules", "$recycle.bin"];

/// 正規化して比べるための小文字・バックスラッシュ区切りの文字列。
/// NTFS は非 ASCII 文字の大小も区別しないため、Unicode の小文字化にそろえる。
fn norm(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// 設定の除外を、書いたままの形に加えて、`resolve` で実体へ解決できた形も含む一覧にする。
/// 候補は実体側のパスで来るため、ジャンクション・subst・8.3 短縮名で書いた除外も効かせる。
/// 書いたままの形は必ず残す（保護を弱めない）。実行ごとに1回だけ呼ぶ。
fn expand_excludes(exclude: &[String], resolve: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out = exclude.to_vec();
    out.extend(exclude.iter().filter_map(|e| resolve(e)));
    out
}

/// 除外の実体のパス。リンク自体を書くことがあるので、リンクも実体へ解決する。
/// 相対パスは作業フォルダー基準で別の場所を指すため解決しない（書いたままの形の照合だけ残る）。
fn resolve_exclude(e: &str) -> Option<String> {
    if !Path::new(e).is_absolute() {
        return None;
    }
    let real = fs::canonicalize(e).ok()?;
    Some(strip_verbatim(&real.to_string_lossy()))
}

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|r| r.starts_with('\\'))
}

/// 探索対象から外すか。`.git`・`node_modules` の下、ごみ箱、設定の除外フォルダーの下。
pub fn is_excluded(path: &Path, exclude: &[String]) -> bool {
    let p = norm(&path.to_string_lossy());
    p.contains("\\.git\\")
        || p.contains("\\node_modules\\")
        || p.contains("\\$recycle.bin\\")
        || exclude.iter().any(|e| under(&p, &norm(e)))
}

/// cargo の target か。cargo 製の `CACHEDIR.TAG` があるか、cargo の `.rustc_info.json` があって直下に
/// `.cargo-lock` を持つフォルダーがあること。cargo は target を自分で作ったときだけ `CACHEDIR.TAG` を書くので、
/// 他のツールが先に作った target には無い。`--target-dir .` などで成果物が混ざったプロジェクトのルート、
/// それらを束ねる親フォルダー、ドライブのルートは、利用者のファイルと区別できないので target としない。
///（uv などの同名ファイルや、`debug` の有無だけでは判定しない。）
pub fn is_target_dir(dir: &Path) -> bool {
    if crate::scan::file_is_cargo_tag(&dir.join("CACHEDIR.TAG")) {
        return true;
    }
    dir.parent().is_some()
        && !is_project(dir)
        && crate::scan::file_is_rustc_info(&dir.join(".rustc_info.json"))
        && has_child(dir, |c| c.join(".cargo-lock").is_file())
        && !has_child(dir, is_project)
}

/// プロジェクトのルートか。
fn is_project(dir: &Path) -> bool {
    ["Cargo.toml", ".git"].iter().any(|n| dir.join(n).exists())
}

/// 直下に、`f` に当てはまる（リンクでない）フォルダーがあるか。
fn has_child(dir: &Path, f: impl Fn(&Path) -> bool) -> bool {
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.map_while(Result::ok).any(|e| {
            e.metadata()
                .is_ok_and(|m| m.is_dir() && !crate::scan::is_link(&m))
                && f(&e.path())
        })
    })
}

/// 候補のフォルダーから、除外・重複・別の target の内側を除いて target を決める。
/// `resolve` は実体のパスへ直す（ジャンクション経由の別名を同一視するため。存在しなければ `None`）。
pub fn select_targets(
    candidates: Vec<PathBuf>,
    exclude: &[String],
    resolve: impl Fn(&Path) -> Option<PathBuf>,
    is_target: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|d| !is_excluded(d, exclude))
        .filter_map(|d| resolve(&d))
        .filter(|d| !is_excluded(d, exclude) && is_target(d))
        .collect();
    found.sort_by_key(|p| norm(&p.to_string_lossy()));
    found.dedup_by_key(|p| norm(&p.to_string_lossy()));
    let keys: Vec<String> = found.iter().map(|p| norm(&p.to_string_lossy())).collect();
    let mut out = Vec::new();
    for (p, k) in found.into_iter().zip(&keys) {
        if !keys.iter().any(|o| o != k && under(k, o)) {
            out.push(p);
        }
    }
    out
}

/// フォルダー1つを調べた結果。
enum Visit {
    Target,
    /// 次に調べる子フォルダー。
    Dirs(Vec<PathBuf>),
}

fn visit(dir: &Path) -> io::Result<Visit> {
    let mut marked = false;
    let mut dirs = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let md = e.metadata()?;
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        if !md.is_dir() {
            marked |= name == "cachedir.tag" || name == ".rustc_info.json";
        } else if !crate::scan::is_link(&md) && !WALK_SKIP.contains(&name.as_str()) {
            dirs.push(e.path());
        }
    }
    Ok(if marked && is_target_dir(dir) {
        Visit::Target
    } else {
        Visit::Dirs(dirs)
    })
}

/// 走査の結果。
#[derive(Debug, Default)]
pub struct Walked {
    pub found: Vec<PathBuf>,
    /// 読めなかったフォルダーの数（権限のないフォルダーなど）。
    pub unreadable: usize,
}

/// `roots` の下を複数スレッドで走査して target を集める。target の内側へは下りない。
pub fn find_by_walk(roots: &[PathBuf], exclude: &[String]) -> Walked {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS));
    let mut out = Walked::default();
    let mut level: Vec<PathBuf> = roots.to_vec();
    // 深さごとに、その段のフォルダーをスレッドで分け合う。
    while !level.is_empty() {
        let next = AtomicUsize::new(0);
        let work = || {
            let mut seen = Vec::new();
            while let Some(dir) = level.get(next.fetch_add(1, Ordering::Relaxed)) {
                if !is_excluded(dir, exclude) {
                    seen.push((dir, visit(dir)));
                }
            }
            seen
        };
        let seen: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("走査スレッドの panic"))
                .collect()
        });
        let mut deeper = Vec::new();
        for (dir, result) in seen {
            match result {
                Ok(Visit::Target) => out.found.push(dir.clone()),
                Ok(Visit::Dirs(dirs)) => deeper.extend(dirs),
                Err(_) => out.unreadable += 1,
            }
        }
        level = deeper;
    }
    out
}

/// 固定ドライブのルート（`C:\` など）。
fn fixed_drives() -> Vec<PathBuf> {
    // SAFETY: 引数のない Win32 の呼び出し。
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
        .filter(|root| {
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            // SAFETY: 終端付きの UTF-16 文字列を渡す。
            unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED }
        })
        .map(PathBuf::from)
        .collect()
}

/// 探索の結果。
pub struct Discovered {
    pub targets: Vec<PathBuf>,
    /// 読めずに飛ばしたフォルダーの数。
    pub unreadable: usize,
    /// 走査しなかったドライブとその理由。
    pub skipped_drives: Vec<String>,
    /// 読めなかったドライブとその理由（掃除できていないので、正常終了にしない）。
    pub failed_drives: Vec<String>,
}

/// 探索の入口。`roots` があればその下、なければ固定ドライブ（OS とプログラムの場所を除く）を走査する。
/// ごみ箱が有効なドライブは、見つけても削除しないので走査しない（クラウドの仮想ドライブなどもここで外れる）。
pub fn discover(cfg: &Config, roots: &[PathBuf]) -> Result<Discovered, String> {
    let mut exclude = expand_excludes(&cfg.exclude, resolve_exclude);
    let (mut skipped_drives, mut failed_drives) = (Vec::new(), Vec::new());
    let mut usable = Vec::new();
    if roots.is_empty() {
        exclude.extend(SYSTEM_DIR_VARS.iter().filter_map(|v| std::env::var(v).ok()));
        for d in fixed_drives() {
            if is_excluded(&d, &exclude) {
                continue;
            }
            if trash::volume_trash(&d) == Trash::Enabled {
                skipped_drives.push(format!("{}: ごみ箱が有効", d.display()));
            } else if let Err(e) = fs::read_dir(&d) {
                failed_drives.push(format!("{}: {e}", d.display()));
            } else {
                usable.push(d);
            }
        }
    } else {
        for r in roots {
            fs::read_dir(r).map_err(|e| format!("{}: {e}", r.display()))?;
        }
        usable = roots.to_vec();
    }
    let walked = find_by_walk(&usable, &exclude);
    Ok(Discovered {
        targets: select_targets(walked.found, &exclude, resolve_real, is_target_dir),
        unreadable: walked.unreadable,
        skipped_drives,
        failed_drives,
    })
}

/// 拡張長の接頭辞を外す（`\\?\C:\x` → `C:\x`、`\\?\UNC\srv\share` → `\\srv\share`）。
pub fn strip_verbatim(s: &str) -> String {
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(s).to_string(),
    }
}

/// 実体のパス。存在しない・リンクそのものなら `None`（リンクは target として扱わない）。
fn resolve_real(p: &Path) -> Option<PathBuf> {
    if crate::scan::is_link(&fs::symlink_metadata(p).ok()?) {
        return None;
    }
    let real = fs::canonicalize(p).ok()?;
    Some(PathBuf::from(strip_verbatim(&real.to_string_lossy())))
}

#[cfg(test)]
mod tests;
