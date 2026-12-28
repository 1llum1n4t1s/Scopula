// Scopula をビルドし、自分で作った疑似 target だけに `sweep --dry-run` を実行して照合する。
// 使い方: bun --no-env-file .claude/skills/run-scopula/smoke.mjs
// 安全: 常に --dry-run と --root（疑似 target のみ）を付け、Prunlet は存在しないパスにする。
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../../", import.meta.url));
// AGENTS.md の指定どおり、target はリポジトリの外に置く。
const targetDir = join(tmpdir(), "scopula-build", "target");
const build = spawnSync("cargo", ["build", "--locked"], {
  cwd: root,
  stdio: "inherit",
  env: { ...process.env, CARGO_TARGET_DIR: targetDir },
});
if (build.status !== 0) process.exit(build.status ?? 1);
const exe = join(targetDir, "debug", "scopula.exe");

const base = mkdtempSync(join(tmpdir(), "scopula-smoke-"));
const DAY = 86400;
function put(rel, ageSecs, content = "x") {
  const p = join(base, rel);
  mkdirSync(dirname(p), { recursive: true });
  writeFileSync(p, content);
  const t = Date.now() / 1000 - ageSecs;
  utimesSync(p, t, t);
  return p;
}
const tag = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n";
function makeTarget(name) {
  put(`${name}/target/CACHEDIR.TAG`, 30 * DAY, tag);
  put(`${name}/target/debug/.cargo-lock`, 10 * DAY, "");
  return put(`${name}/target/debug/incremental/x/s.bin`, 10 * DAY, "0".repeat(1000));
}
const oldFile = makeTarget("old");
makeTarget("busy");
put("busy/target/debug/build/fresh/f", 600);
put("home/config.toml", 0, `prunlet_exe = '${join(base, "no-such-prunlet.exe")}'\n`);

let failed = 0;
function run(label, args, code, test) {
  const r = spawnSync(exe, args, { encoding: "utf8", timeout: 120000 });
  let ok = r.status === code;
  try {
    ok &&= test(r.stdout, r.stderr);
  } catch {
    ok = false;
  }
  if (!ok) failed++;
  console.log(`\n${ok ? "OK" : "NG"} ${label} -> exit ${r.status} (期待 ${code})\n${`${r.stdout}${r.stderr}`.trimEnd()}`);
}

run("--version", ["--version"], 0, (o) => /^scopula \d/.test(o));
const sweep = ["sweep", "--dry-run", "--home", join(base, "home"), "--root", join(base, "old"), join(base, "busy")];
run("sweep --dry-run --json", [...sweep, "--json"], 0, (o) => {
  const j = JSON.parse(o);
  const find = (n) => j.targets.find((t) => t.path.endsWith(`${n}\\target`));
  const old = find("old");
  // ごみ箱が有効なボリュームでは、削除予定を出さずに見送るのが正しい。
  const oldOk = old.skipped ? old.skipped.includes("元に戻せるか") : old.planned_bytes === 1000;
  return j.dry_run && j.targets.length === 2 && oldOk && find("busy").skipped?.includes("以内に更新");
});
run("sweep --dry-run", sweep, 0, (o) => o.length > 0);

const kept = existsSync(oldFile);
if (!kept) failed++;
console.log(`\n${kept ? "OK" : "NG"} dry-run 後も疑似ファイルが残っている`);
// 成功したら自分で作った作業フォルダーだけを消し、失敗したら調査用に残す。
if (failed) console.log(`作業フォルダー: ${base}`);
else rmSync(base, { recursive: true });
process.exit(failed ? 1 : 0);
