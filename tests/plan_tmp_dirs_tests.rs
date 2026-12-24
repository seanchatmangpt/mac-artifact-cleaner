//! CLI and domain admission regression tests for G11 temp-root cargo build
//! discovery, liveness/idle gating, and plan-bound execution re-checks.
//!
//! Every CLI invocation pins `OCLNR_TMP_ROOTS` to a private `tempfile::tempdir`
//! and passes an explicit `--root` so the test never scans or touches the real
//! `/private/tmp`, `/private/var/tmp`, `$TMPDIR`, or `$HOME`.

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};

use osx_clnr::domain::{
    dcm::Reversibility,
    delete::{DeletionPlanAdjudicator, PlanSafetyWitness},
    plan::{DeletionPlan, PlanItem, PlanItemKind},
    tmp_roots::TMP_BUILD_REASON,
};
use wasm4pm_compat::{admission::Admit, evidence::Evidence, state::Raw};

const TEST_SECRET: &str = "plan-tmp-dirs-test-secret-stays-in-process";

const REAL_CARGO_CACHEDIR_TAG: &str = "\
Signature: 8a477f597d28d172789f06886806bc55
# This file is a cache directory tag created by cargo.
# For information about cache directory tags see https://bford.info/cachedir/
";

/// Drop guard that ensures any helper child process is terminated even on panic.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn oclnr_cmd(home: &Path, tmp_root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oclnr"));
    cmd.env("HOME", home)
        .env("OCLNR_TMP_ROOTS", tmp_root)
        .env("OCLNR_APPROVAL_SECRET", TEST_SECRET);
    cmd
}

/// Recursively backdates `path` and every file/directory inside it to 2020-01-01
/// (children first, then parents so directory mtimes stay backdated too).
fn backdate_tree(path: &Path) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let meta = fs::symlink_metadata(&cur).expect("symlink_metadata");
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            dirs.push(cur.clone());
            for entry in fs::read_dir(&cur).expect("read_dir") {
                stack.push(entry.expect("dir entry").path());
            }
        } else {
            files.push(cur);
        }
    }

    for f in &files {
        touch_old(f);
    }
    for d in dirs.iter().rev() {
        touch_old(d);
    }
}

fn touch_old(path: &Path) {
    let status = Command::new("/usr/bin/touch")
        .args(["-t", "202001010000"])
        .arg(path)
        .status()
        .expect("run /usr/bin/touch");
    assert!(status.success(), "touch failed on {}", path.display());
}

/// Creates a content-complete cargo target dir `<root>/<name>` with a real
/// `CACHEDIR.TAG`, `.rustc_info.json`, and `debug/` artifacts. When `backdate`
/// is true, every entry in the subtree is aged to 2020-01-01.
fn cargo_dir(root: &Path, name: &str, backdate: bool) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("debug/deps")).expect("mkdir debug/deps");
    fs::write(dir.join("CACHEDIR.TAG"), REAL_CARGO_CACHEDIR_TAG).expect("write CACHEDIR.TAG");
    fs::write(dir.join(".rustc_info.json"), r#"{"rustc_fingerprint":1}"#)
        .expect("write .rustc_info.json");
    fs::write(dir.join("debug/deps/a.rlib"), vec![b'a'; 4096]).expect("write a.rlib");
    fs::write(dir.join("debug/app"), vec![b'b'; 4096]).expect("write app");
    if backdate {
        backdate_tree(&dir);
    }
    dir
}

/// Fixture workspace with isolated `home`, `scoped` project root, and `tmp_root`.
struct Fixture {
    _guard: tempfile::TempDir,
    home: PathBuf,
    scoped: PathBuf,
    tmp_root: PathBuf,
    plan_path: PathBuf,
    receipt_path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let guard = tempfile::tempdir().expect("tempdir");
        let base = fs::canonicalize(guard.path()).expect("canonicalize tempdir");
        let home = base.join("home");
        let scoped = base.join("scoped");
        let tmp_root = base.join("tmp-root");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&scoped).expect("mkdir scoped");
        fs::create_dir_all(&tmp_root).expect("mkdir tmp_root");
        let plan_path = base.join("plan.json");
        let receipt_path = base.join("receipt.jsonocel");
        Self { _guard: guard, home, scoped, tmp_root, plan_path, receipt_path }
    }

    fn build_plan(&self, extra_args: &[&str]) -> DeletionPlan {
        let mut cmd = oclnr_cmd(&self.home, &self.tmp_root);
        cmd.args([
            "plan",
            "build",
            "--root",
            self.scoped.to_str().unwrap(),
            "--output",
            self.plan_path.to_str().unwrap(),
        ]);
        cmd.args(extra_args);
        let output = cmd.output().expect("run oclnr plan build");
        assert!(
            output.status.success(),
            "plan build failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let raw = fs::read_to_string(&self.plan_path).expect("read plan");
        serde_json::from_str(&raw).expect("parse DeletionPlan")
    }
}

#[test]
fn idle_cargo_dir_under_temp_root_is_nominated() {
    let fx = Fixture::new();
    let dir = cargo_dir(&fx.tmp_root, "pl-b12", true);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    let item = plan.items.iter().find(|i| i.path == dir).unwrap_or_else(|| {
        panic!("expected {} to be nominated; got {:?}", dir.display(), plan.items)
    });
    assert_eq!(item.reason, TMP_BUILD_REASON);
    assert_eq!(item.reversibility, Reversibility::Reversible);
    assert!(
        plan.roots.contains(&fx.tmp_root),
        "plan.roots must record canonical temp root {}, got {:?}",
        fx.tmp_root.display(),
        plan.roots
    );

    // Confirm wire JSON serializes reversibility as `"reversible"`.
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fx.plan_path).unwrap()).unwrap();
    let json_item = raw["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["path"].as_str() == Some(dir.to_str().unwrap()))
        .expect("json item");
    assert_eq!(json_item["reversibility"].as_str(), Some("reversible"));
}

#[test]
fn no_tmp_dirs_flag_suppresses_nomination() {
    let fx = Fixture::new();
    let _dir = cargo_dir(&fx.tmp_root, "pl-b12", true);

    let plan = fx.build_plan(&["--include-tmp-dirs", "--no-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path.starts_with(&fx.tmp_root)),
        "--no-tmp-dirs must suppress temp-root items; got {:?}",
        plan.items
    );
}

#[test]
fn scoped_root_does_not_scan_temp_dirs_by_default() {
    let fx = Fixture::new();
    let _dir = cargo_dir(&fx.tmp_root, "pl-b12", true);

    let plan = fx.build_plan(&[]);

    assert!(
        !plan.items.iter().any(|i| i.path.starts_with(&fx.tmp_root)),
        "scoped --root build without --include-tmp-dirs must stay scoped; got {:?}",
        plan.items
    );
}

#[test]
fn fresh_cargo_dir_is_not_nominated() {
    let fx = Fixture::new();
    let _dir = cargo_dir(&fx.tmp_root, "fresh-lane", false);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path.starts_with(&fx.tmp_root)),
        "fresh cargo target dir must not be nominated; got {:?}",
        plan.items
    );
}

#[test]
fn non_cargo_cachedir_tag_is_refused() {
    let fx = Fixture::new();
    let dir = fx.tmp_root.join("bazel-cache");
    fs::create_dir_all(dir.join("debug")).expect("mkdir debug");
    fs::write(
        dir.join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n# created by bazel\n",
    )
    .expect("write bazel CACHEDIR.TAG");
    fs::write(dir.join("debug/artifact"), b"payload").expect("write artifact");
    backdate_tree(&dir);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path == dir),
        "non-cargo CACHEDIR.TAG must be refused; got {:?}",
        plan.items
    );
}

#[test]
fn symlinked_dir_is_refused() {
    let fx = Fixture::new();
    let elsewhere = fx.home.join("real-cargo-target");
    fs::create_dir_all(&elsewhere).expect("mkdir elsewhere");
    let real_dir = cargo_dir(&elsewhere, "target-real", true);
    let link_path = fx.tmp_root.join("link");
    symlink(&real_dir, &link_path).expect("create symlink");

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path == link_path || i.path == real_dir),
        "symlinked dir under temp root must never be nominated; got {:?}",
        plan.items
    );
}

#[test]
fn plain_dir_named_target_is_refused() {
    let fx = Fixture::new();
    let dir = fx.tmp_root.join("target");
    fs::create_dir_all(&dir).expect("mkdir target");
    fs::write(dir.join("notes.txt"), b"not a cargo target dir").expect("write notes");
    backdate_tree(&dir);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path == dir),
        "plain directory named target without cargo markers must be refused; got {:?}",
        plan.items
    );
}

#[test]
fn live_cwd_process_blocks_nomination() {
    let fx = Fixture::new();
    let dir = cargo_dir(&fx.tmp_root, "busy-lane", true);

    let _child = ChildGuard(
        Command::new("/bin/sleep")
            .arg("30")
            .current_dir(&dir)
            .spawn()
            .expect("spawn sleep inside cargo dir"),
    );

    let plan = fx.build_plan(&["--include-tmp-dirs"]);

    assert!(
        !plan.items.iter().any(|i| i.path == dir),
        "live process with cwd inside temp build dir must block nomination; got {:?}",
        plan.items
    );
}

#[test]
fn end_to_end_approve_execute_verify() {
    let fx = Fixture::new();
    let dir = cargo_dir(&fx.tmp_root, "e2e-lane", true);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);
    assert!(plan.items.iter().any(|i| i.path == dir), "fixture dir must be nominated");

    let approve = oclnr_cmd(&fx.home, &fx.tmp_root)
        .args([
            "plan",
            "approve",
            "--plan",
            fx.plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
        ])
        .output()
        .expect("run plan approve");
    assert!(
        approve.status.success(),
        "plan approve failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&approve.stdout),
        String::from_utf8_lossy(&approve.stderr)
    );

    let exec = oclnr_cmd(&fx.home, &fx.tmp_root)
        .args([
            "delete",
            "execute",
            "--plan",
            fx.plan_path.to_str().unwrap(),
            "--receipt",
            fx.receipt_path.to_str().unwrap(),
            "--yes",
        ])
        .output()
        .expect("run delete execute");
    assert!(
        exec.status.success(),
        "delete execute failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&exec.stdout),
        String::from_utf8_lossy(&exec.stderr)
    );

    assert!(!dir.exists(), "approved idle temp build dir must be deleted from disk");

    let verify = oclnr_cmd(&fx.home, &fx.tmp_root)
        .args([
            "receipt",
            "verify",
            "--receipt",
            fx.receipt_path.to_str().unwrap(),
            "--plan",
            fx.plan_path.to_str().unwrap(),
        ])
        .output()
        .expect("run receipt verify");
    assert!(
        verify.status.success(),
        "receipt verify failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
}

#[test]
fn execute_refuses_dir_written_after_plan_build() {
    let fx = Fixture::new();
    let dir = cargo_dir(&fx.tmp_root, "raced-lane", true);

    let plan = fx.build_plan(&["--include-tmp-dirs"]);
    assert!(plan.items.iter().any(|i| i.path == dir), "fixture dir must be nominated");

    // Advance past `plan.created_unix` (whole seconds) before writing a fresh file.
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(dir.join("debug/post-plan.rlib"), b"active build output")
        .expect("write post-plan file");

    let approve = oclnr_cmd(&fx.home, &fx.tmp_root)
        .args([
            "plan",
            "approve",
            "--plan",
            fx.plan_path.to_str().unwrap(),
            "--reason",
            "test",
            "--yes",
        ])
        .output()
        .expect("run plan approve");
    assert!(
        approve.status.success(),
        "plan approve failed: {}",
        String::from_utf8_lossy(&approve.stderr)
    );

    let exec = oclnr_cmd(&fx.home, &fx.tmp_root)
        .args([
            "delete",
            "execute",
            "--plan",
            fx.plan_path.to_str().unwrap(),
            "--receipt",
            fx.receipt_path.to_str().unwrap(),
            "--yes",
        ])
        .output()
        .expect("run delete execute");
    assert!(
        exec.status.success(),
        "delete execute should complete and record refusal:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&exec.stdout),
        String::from_utf8_lossy(&exec.stderr)
    );

    assert!(dir.exists(), "dir modified after plan build must remain on disk");
    let receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fx.receipt_path).expect("read receipt"))
            .expect("parse receipt");
    let results = receipt["execution_record"]["results"].as_array().expect("results array");
    let entry =
        results.iter().find(|r| r["path"].as_str() == Some(dir.to_str().unwrap())).unwrap_or_else(
            || panic!("expected receipt entry for {}; got {:?}", dir.display(), results),
        );
    assert_eq!(entry["status"].as_str(), Some("refused"), "entry={entry:?}");
}

#[test]
fn admit_refuses_tmp_item_without_recorded_root() {
    let missing_root_plan = DeletionPlan::new(
        vec![PathBuf::from("/Users/user")],
        false,
        false,
        vec![PlanItem {
            path: PathBuf::from("/private/tmp/pl-b12"),
            kind: PlanItemKind::Dir,
            reason: TMP_BUILD_REASON.to_string(),
            bytes: 1024,
            reversibility: Reversibility::Reversible,
            retention_class: Default::default(),
        }],
        vec![],
    );
    assert!(
        DeletionPlanAdjudicator::admit(Evidence::<_, Raw, PlanSafetyWitness>::raw(
            missing_root_plan
        ))
        .is_err(),
        "tmp item whose temp root is not in plan.roots must be refused"
    );

    let traversal_plan = DeletionPlan::new(
        vec![PathBuf::from("/private/tmp")],
        false,
        false,
        vec![PlanItem {
            path: PathBuf::from("/private/tmp/../Users/user/x"),
            kind: PlanItemKind::Dir,
            reason: TMP_BUILD_REASON.to_string(),
            bytes: 1024,
            reversibility: Reversibility::Reversible,
            retention_class: Default::default(),
        }],
        vec![],
    );
    assert!(
        DeletionPlanAdjudicator::admit(Evidence::<_, Raw, PlanSafetyWitness>::raw(traversal_plan))
            .is_err(),
        "parent traversal escaping temp root must be refused"
    );

    let admitted_plan = DeletionPlan::new(
        vec![PathBuf::from("/Users/user"), PathBuf::from("/private/tmp")],
        false,
        false,
        vec![PlanItem {
            path: PathBuf::from("/private/tmp/pl-b12"),
            kind: PlanItemKind::Dir,
            reason: TMP_BUILD_REASON.to_string(),
            bytes: 1024,
            reversibility: Reversibility::Reversible,
            retention_class: Default::default(),
        }],
        vec![],
    );
    assert!(
        DeletionPlanAdjudicator::admit(Evidence::<_, Raw, PlanSafetyWitness>::raw(admitted_plan))
            .is_ok(),
        "tmp item under a recorded temp root must be admitted"
    );
}

#[test]
fn admit_refuses_relative_and_parent_paths() {
    for bad in ["relative/x", "/a/../b"] {
        let plan = DeletionPlan::new(
            vec![PathBuf::from("/Users/user")],
            false,
            false,
            vec![PlanItem {
                path: PathBuf::from(bad),
                kind: PlanItemKind::Dir,
                reason: "rust target".to_string(),
                bytes: 0,
                reversibility: Reversibility::Reversible,
                retention_class: Default::default(),
            }],
            vec![],
        );
        assert!(
            DeletionPlanAdjudicator::admit(Evidence::<_, Raw, PlanSafetyWitness>::raw(plan))
                .is_err(),
            "unsafe path {bad} must be refused by DeletionPlanAdjudicator::admit"
        );
    }
}
