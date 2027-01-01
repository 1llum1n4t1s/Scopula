//! 計画した項目（target の中のフォルダー）の削除。ごみ箱を経由しないので元に戻せない。
//! 呼ぶのは、cargo のロックを保持し、ごみ箱が無効と確かめた後だけ。
//! リンク（ジャンクション等）は外すだけで辿らない。使用中のものがあっても、ほかは消し切る
//! （rust-analyzer が読み込んだ proc-macro の DLL が `build` に残るのは普通に起きる）。

use crate::scan::{self, is_link};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

#[derive(Debug)]
pub enum Outcome {
    Deleted,
    /// 走査の後に無くなっていた。
    Absent,
    /// 全部は消せなかった。`remaining` は残ったバイト数（数えられなければ `None`）。
    Failed {
        why: String,
        remaining: Option<u64>,
    },
}

/// target（`root`）の中のフォルダー `item` を中身ごと消す。
pub fn remove_item(root: &Path, item: &Path) -> Outcome {
    let real = match verify(root, item) {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Outcome::Absent,
        // 何も消していない。差し替わったリンクの先を数えないよう、残りは調べない。
        Err(e) => {
            return Outcome::Failed {
                why: e.to_string(),
                remaining: None,
            };
        }
    };
    match remove_tree(&real) {
        Ok(()) => Outcome::Deleted,
        Err(e) => failed(&real, &e),
    }
}

fn failed(item: &Path, e: &io::Error) -> Outcome {
    let mut errors = scan::ScanErrors::default();
    let left = scan::scan_dir(item, 0, u32::MAX, &mut errors);
    Outcome::Failed {
        why: e.to_string(),
        remaining: (errors.count == 0).then_some(left.size),
    }
}

/// 消す直前の確認。`item` が `root` の中（`root` 自身は不可）の実フォルダーで、途中がリンクへ
/// 差し替わっていないことを、実体のパスで確かめて返す。
fn verify(root: &Path, item: &Path) -> io::Result<PathBuf> {
    let refuse = |why: &str| io::Error::new(ErrorKind::InvalidInput, why.to_string());
    let rel = item
        .strip_prefix(root)
        .map_err(|_| refuse("target の外のパスです"))?;
    let inside = rel.components().all(|c| matches!(c, Component::Normal(_)));
    if rel.as_os_str().is_empty() || !inside {
        return Err(refuse("target の中のパスではありません"));
    }
    let md = fs::symlink_metadata(item)?;
    if is_link(&md) || !md.is_dir() {
        return Err(refuse("実フォルダーではありません"));
    }
    let real = fs::canonicalize(item)?;
    if real != fs::canonicalize(root)?.join(rel) {
        return Err(refuse("実体のパスが走査時と違います"));
    }
    Ok(real)
}

/// `dir` を消す。途中で失敗したら子ごとに消し直し、消せるものを消し切って最初のエラーを返す。
/// `remove_dir_all` はハンドル基点で消すため、リンクの先には入らない。
fn remove_tree(dir: &Path) -> io::Result<()> {
    if ignore_missing(fs::remove_dir_all(dir)).is_ok() {
        return Ok(());
    }
    let mut first: Option<io::Error> = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let result = entry.metadata().and_then(|md| {
            let is_dir = md.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
            match (is_dir, is_link(&md)) {
                (true, false) => remove_tree(&path),
                (true, true) => fs::remove_dir(&path),
                (false, _) => fs::remove_file(&path)
                    .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
            }
        });
        if let Err(e) = ignore_missing(result) {
            first.get_or_insert(e);
        }
    }
    match first {
        Some(e) => Err(e),
        None => ignore_missing(fs::remove_dir(dir)),
    }
}

fn ignore_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        r => r,
    }
}
