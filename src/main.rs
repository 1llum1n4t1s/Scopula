//! Scopula: Rust の `target` フォルダーに溜まる古い成果物を定期的に掃除する CLI。
//!
//! 目的:
//!   Cargo は古い成果物を消さず、target の自動 GC も無い。toolchain 更新や Cargo.lock の変更のたびに
//!   ハッシュ世代が溜まり、全ドライブで数百 GiB に達するため、定期実行で古いものだけを消す。
//!
//! 設計:
//!   - 探索は固定ドライブ（`--root` ならその下）を自分で走査する。
//!   - target ごとに「全 P の cargo ロックを保持 → 走査し直し → 計画 → 削除 → 解放」を順に行う。
//!     走査エラーがある・直近2時間に更新がある・ロックが取れない・ごみ箱が有効な target は見送る。
//!   - 判定は走査済みの木と指紋だけから行う（plan）。削除は remove が行い、元に戻せない。
//!   - 終了コード: 0 正常 / 1 掃除後も警告上限を超える target がある / 2 実行できなかった、または読めないドライブがある /
//!     3 消せなかった項目がある（1・2 より優先）。
//!   - 窓を出さない GUI サブシステム。コンソールから起動したときだけ親のコンソールへ出力する。

#![windows_subsystem = "windows"]

mod config;
mod console;
mod discover;
mod log;
mod plan;
mod remove;
mod scan;
mod trash;

#[cfg(test)]
mod tests;

use clap::{Parser, Subcommand};
use config::{Config, Limits};
use log::{Logger, fmt_size};
use plan::Rule;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

#[derive(Parser)]
#[command(
    name = "scopula",
    version,
    about = "Rust の target フォルダーの古い成果物を掃除する"
)]
struct Cli {
    /// 設定（config.toml）とログの置き場。既定は `%LOCALAPPDATA%\Scopula`。
    /// タスクスケジューラーから動かすときは絶対パスで指定する。
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// target を探して古い成果物を削除する（元に戻せない）。
    Sweep(SweepArgs),
}

#[derive(clap::Args)]
struct SweepArgs {
    /// 何も削除せず、削除予定だけを表示・記録する（古いログも消さない）。
    #[arg(long)]
    dry_run: bool,
    /// 全固定ドライブの代わりに、このフォルダーの下だけを走査して target を探す（複数指定可）。
    #[arg(long, num_args = 1.., action = clap::ArgAction::Append)]
    root: Vec<PathBuf>,
    /// 結果を JSON で標準出力へ出す。
    #[arg(long)]
    json: bool,
}

#[derive(Serialize)]
struct ItemReport {
    rule: Rule,
    path: String,
    bytes: u64,
}

#[derive(Serialize)]
struct RuleCount {
    rule: Rule,
    count: u64,
    bytes: u64,
}

/// 削除の結果ごとの件数。
#[derive(Serialize, Default, Clone)]
struct Statuses {
    deleted: u64,
    already_absent: u64,
    failed: u64,
}

impl Statuses {
    fn add(&mut self, other: &Statuses) {
        self.deleted += other.deleted;
        self.already_absent += other.already_absent;
        self.failed += other.failed;
    }
}

#[derive(Serialize)]
struct TargetReport {
    path: String,
    total_bytes: u64,
    /// 掃除しなかった理由。
    skipped: Option<String>,
    planned_bytes: u64,
    /// 実行では消せた量（一部だけ消せた項目は、消えた分）、`--dry-run` では削除予定量。
    deleted_bytes: u64,
    remaining_bytes: u64,
    scan_errors: u64,
    /// 読めなかったパスの先頭の数件。
    unreadable: Vec<String>,
    warnings: Vec<String>,
    statuses: Statuses,
    rules: Vec<RuleCount>,
    items: Vec<ItemReport>,
}

#[derive(Serialize)]
struct Summary {
    run_id: String,
    dry_run: bool,
    total_bytes: u64,
    planned_bytes: u64,
    deleted_bytes: u64,
    statuses: Statuses,
    over_warn: Vec<String>,
    targets: Vec<TargetReport>,
}

fn empty_report(path: &Path, total: u64) -> TargetReport {
    TargetReport {
        path: path.display().to_string(),
        total_bytes: total,
        skipped: None,
        planned_bytes: 0,
        deleted_bytes: 0,
        remaining_bytes: total,
        scan_errors: 0,
        unreadable: Vec::new(),
        warnings: Vec::new(),
        statuses: Statuses::default(),
        rules: Vec::new(),
        items: Vec::new(),
    }
}

fn skipped(path: &Path, total: u64, why: String) -> TargetReport {
    TargetReport {
        skipped: Some(why),
        ..empty_report(path, total)
    }
}

/// 走査で読めない項目があった target の見送り（読めなかったパスの先頭を残す）。
fn scan_error_skip(path: &Path, total: u64, errors: &scan::ScanErrors) -> TargetReport {
    let mut r = skipped(path, total, format!("走査エラー {} 件", errors.count));
    r.scan_errors = errors.count;
    r.unreadable = errors
        .first
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    r
}

fn rule_counts(items: &[plan::Item]) -> Vec<RuleCount> {
    [Rule::R1, Rule::R2, Rule::R3, Rule::R4, Rule::R5, Rule::R6]
        .into_iter()
        .filter_map(|rule| {
            let of: Vec<&plan::Item> = items.iter().filter(|i| i.rule == rule).collect();
            (!of.is_empty()).then(|| RuleCount {
                rule,
                count: of.len() as u64,
                bytes: of.iter().map(|i| i.bytes).sum(),
            })
        })
        .collect()
}

/// 実行全体で共有するもの。
struct Ctx<'a> {
    cfg: &'a Config,
    limits: Limits,
    dry_run: bool,
    logger: &'a Logger,
    /// ボリュームのごみ箱の判定（テストで差し替える。本番は `trash::volume_trash`）。
    trash_of: fn(&Path) -> trash::Trash,
}

/// target 1つ分: ロック保持 → 走査し直し → 計画 → 削除 → 解放。
/// ロックは関数の終わり（エラー・panic を含む）で解放される。
fn process_target(path: &Path, ctx: &Ctx) -> TargetReport {
    // P を見つけるための浅い走査（サイズは要らない）で、全 P のロックを取る。
    let mut shallow_errors = scan::ScanErrors::default();
    let shallow = scan::scan_dir(path, 0, 2, &mut shallow_errors);
    if shallow_errors.count > 0 {
        // 読めない所に P があるかもしれない（ロックを取れない P が計画に入り得る）ので、
        // 「P なし」とせず見送る。浅い走査のサイズは一部だけなので合計は 0 とする。
        return scan_error_skip(path, 0, &shallow_errors);
    }
    if plan::profile_dirs(&shallow).is_empty() {
        // cargo の registry・git キャッシュなど、P を持たない target は走査も R4 もしない。
        return skipped(path, 0, "P なし".to_string());
    }
    let _locks = match scan::acquire_locks(&plan::lock_paths(&shallow)) {
        Ok(l) => l,
        Err(who) => return skipped(path, 0, format!("cargo が使用中 ({who})")),
    };
    let now = SystemTime::now();
    // ロックを持ったまま走査し直す（走査してからロックするまでの間の変更を取りこぼさない）。
    let mut errors = scan::ScanErrors::default();
    let root = scan::scan_dir(path, 0, u32::MAX, &mut errors);
    if errors.count > 0 {
        return scan_error_skip(path, root.size, &errors);
    }
    if plan::is_recent(&root, now, &ctx.limits) {
        // 未来の時刻のファイルは、その時刻まで毎回見送られる。原因を探せるよう理由を分ける。
        let why = match plan::future_dir(&root, now) {
            Some(dir) => format!("未来の更新時刻のファイルあり（{} の下）", dir.display()),
            None => format!("直近{}時間以内に更新あり", ctx.limits.recent_secs / 3600),
        };
        return skipped(path, root.size, why);
    }
    let trash = (ctx.trash_of)(path);
    if !trash.may_delete() {
        return skipped(
            path,
            root.size,
            format!("{}（元に戻せるか確認できないため見送り）", trash.describe()),
        );
    }
    let units: Vec<scan::ProfileUnits> = plan::profile_dirs(&root)
        .into_iter()
        .map(scan::read_profile_units)
        .collect();
    let planned = plan::plan_target(&root, &units, now, &ctx.limits);
    let mut r = empty_report(path, root.size);
    r.warnings = planned.warnings;
    r.rules = rule_counts(&planned.items);
    r.planned_bytes = planned.items.iter().map(|i| i.bytes).sum();
    r.items = planned
        .items
        .iter()
        .map(|i| ItemReport {
            rule: i.rule,
            path: i.path.display().to_string(),
            bytes: i.bytes,
        })
        .collect();
    if ctx.dry_run {
        r.deleted_bytes = r.planned_bytes;
    } else if !planned.items.is_empty() {
        apply(&mut r, path, &planned.items);
    }
    r.remaining_bytes = r.total_bytes.saturating_sub(r.deleted_bytes);
    r
}

/// 計画した項目を削除し、結果を削除量と件数へ反映する（ロック保持中）。
/// 1件の失敗では止めず、残りも消す。パスは計画の `PathBuf` をそのまま使う。
fn apply(r: &mut TargetReport, root: &Path, items: &[plan::Item]) {
    for i in items {
        match remove::remove_item(root, &i.path) {
            remove::Outcome::Deleted => {
                r.statuses.deleted += 1;
                r.deleted_bytes += i.bytes;
            }
            remove::Outcome::Absent => r.statuses.already_absent += 1,
            remove::Outcome::Failed { why, remaining } => {
                r.statuses.failed += 1;
                // 残りを数えられなければ、消えた量を 0 とみなす。
                r.deleted_bytes += i.bytes.saturating_sub(remaining.unwrap_or(i.bytes));
                r.warnings
                    .push(format!("消し切れません: {}: {why}", i.path.display()));
            }
        }
    }
}

fn log_target(logger: &Logger, r: &TargetReport, dry_run: bool, warn: u64) {
    let verb = if dry_run { "削除予定" } else { "削除" };
    let reason = r
        .skipped
        .as_deref()
        .map(|s| format!(" 見送り={s}"))
        .unwrap_or_default();
    let over = if r.remaining_bytes > warn {
        " 警告超過"
    } else {
        ""
    };
    logger.line(&format!(
        "target {} 合計={} {verb}={} 残り={} 項目={}{reason}{over}",
        r.path,
        fmt_size(r.total_bytes),
        fmt_size(r.deleted_bytes),
        fmt_size(r.remaining_bytes),
        r.items.len(),
    ));
    for w in &r.warnings {
        logger.line(&format!("  警告: {w}"));
    }
    for p in &r.unreadable {
        logger.line(&format!("  読めなかったパス: {p}"));
    }
    if !dry_run && r.skipped.is_none() {
        let s = &r.statuses;
        logger.line(&format!(
            "  結果: deleted={} already_absent={} failed={}",
            s.deleted, s.already_absent, s.failed
        ));
    }
    // dry-run は項目の一覧を標準出力（--json）で見られるので、ログには残さない。
    for i in r.items.iter().filter(|_| !dry_run) {
        logger.line(&format!("  {:?} {} {}", i.rule, fmt_size(i.bytes), i.path));
    }
}

fn sweep(args: &SweepArgs, home_override: Option<&Path>) -> ExitCode {
    let home = config::home_dir(home_override);
    let run_id = log::new_run_id();
    // 窓なしで起動されると標準エラーは残らないので、設定より先にロガーを作り、読み込みの失敗もログへ書く。
    let logger = Logger::new(home.join("logs"), run_id.clone());
    let cfg = match Config::load(&home.join("config.toml")) {
        Ok(c) => c,
        Err(e) => {
            logger.line(&format!("設定を読めません: {e}"));
            eprintln!("設定を読めません: {e}");
            return ExitCode::from(2);
        }
    };
    let mode = if args.dry_run { "dry-run" } else { "実行" };
    logger.line(&format!("開始 ({mode})"));
    for w in cfg.warnings() {
        logger.line(&format!("警告: {w}"));
        eprintln!("警告: {w}");
    }
    let code = run_sweep(args, &cfg, &logger, &run_id);
    if !args.dry_run {
        for p in logger.expired_logs(cfg.log_keep_days) {
            if let Err(e) = std::fs::remove_file(&p) {
                logger.line(&format!("古いログを消せません: {}: {e}", p.display()));
            }
        }
    }
    code
}

/// target を順に処理する。途中で強制終了されても記録が残るよう、1つ終えるたびにログへ書く。
fn process_all(targets: &[PathBuf], ctx: &Ctx) -> Vec<TargetReport> {
    let warn = ctx.cfg.warn_bytes();
    targets
        .iter()
        .map(|t| {
            let r = process_target(t, ctx);
            log_target(ctx.logger, &r, ctx.dry_run, warn);
            r
        })
        .collect()
}

fn run_sweep(args: &SweepArgs, cfg: &Config, logger: &Logger, run_id: &str) -> ExitCode {
    let found = match discover::discover(cfg, &args.root) {
        Ok(t) => t,
        Err(e) => {
            logger.line(&format!("target を探せません: {e}"));
            eprintln!("target を探せません: {e}");
            return ExitCode::from(2);
        }
    };
    logger.line(&format!(
        "target {} 件（読めずに飛ばしたフォルダー {} 件）",
        found.targets.len(),
        found.unreadable
    ));
    for d in &found.skipped_drives {
        logger.line(&format!("走査しないドライブ: {d}"));
        eprintln!("走査しないドライブ: {d}");
    }
    for d in &found.failed_drives {
        logger.line(&format!("読めないドライブ: {d}"));
        eprintln!("読めないドライブ: {d}");
    }
    if found.targets.is_empty() {
        logger.line("警告: target が1つも見つかりません");
        eprintln!("警告: target が1つも見つかりません");
    }
    let ctx = Ctx {
        cfg,
        limits: cfg.limits(),
        dry_run: args.dry_run,
        logger,
        trash_of: trash::volume_trash,
    };
    let warn = cfg.warn_bytes();
    let reports = process_all(&found.targets, &ctx);
    let mut statuses = Statuses::default();
    reports.iter().for_each(|r| statuses.add(&r.statuses));
    let over_warn: Vec<String> = reports
        .iter()
        .filter(|r| r.remaining_bytes > warn)
        .map(|r| r.path.clone())
        .collect();
    let summary = Summary {
        run_id: run_id.to_string(),
        dry_run: args.dry_run,
        total_bytes: reports.iter().map(|r| r.total_bytes).sum(),
        planned_bytes: reports.iter().map(|r| r.planned_bytes).sum(),
        deleted_bytes: reports.iter().map(|r| r.deleted_bytes).sum(),
        statuses,
        over_warn,
        targets: reports,
    };
    logger.line(&format!(
        "終了 target={} 合計={} 削除{}={} deleted={} failed={} 警告超過={}",
        summary.targets.len(),
        fmt_size(summary.total_bytes),
        if args.dry_run { "予定" } else { "" },
        fmt_size(summary.deleted_bytes),
        summary.statuses.deleted,
        summary.statuses.failed,
        summary.over_warn.len()
    ));
    print_summary(&summary, args.json);
    if summary.statuses.failed > 0 {
        ExitCode::from(3)
    } else if !found.failed_drives.is_empty() {
        ExitCode::from(2)
    } else if summary.over_warn.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn rule_line(r: &TargetReport) -> String {
    r.rules
        .iter()
        .map(|c| format!("{:?}={}件/{}", c.rule, c.count, fmt_size(c.bytes)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn print_summary(s: &Summary, json: bool) {
    if json {
        match serde_json::to_string_pretty(s) {
            Ok(t) => println!("{t}"),
            Err(e) => eprintln!("JSON を作れません: {e}"),
        }
        return;
    }
    let verb = if s.dry_run { "削除予定" } else { "削除" };
    for r in &s.targets {
        let reason = r
            .skipped
            .as_deref()
            .map(|x| format!("  [見送り: {x}]"))
            .unwrap_or_default();
        println!(
            "{:>10}  {verb} {:>10}  {}{reason}",
            fmt_size(r.total_bytes),
            fmt_size(r.deleted_bytes),
            r.path
        );
        let detail = rule_line(r);
        if !detail.is_empty() {
            println!("{:>10}  {detail}", "");
        }
        for w in &r.warnings {
            println!("{:>10}  警告: {w}", "");
        }
    }
    println!(
        "合計 {}  {verb} {}  target {} 件（サイズはハードリンクを二重に数えるため、実際に空く量より大きい）",
        fmt_size(s.total_bytes),
        fmt_size(s.deleted_bytes),
        s.targets.len()
    );
    for p in &s.over_warn {
        println!("警告: 掃除後も上限を超えています: {p}");
    }
}

fn main() -> ExitCode {
    console::attach_parent_console();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Sweep(args) => sweep(&args, cli.home.as_deref()),
    }
}
