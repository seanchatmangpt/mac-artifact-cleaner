//! Artifact and project classification for developer environments.
//!
//! This module classifies files and directories to identify rebuildable
//! developer artifacts and dependency trees safely.
//!
//! **Domain purity rule**: This module contains zero `std::fs` calls.
//! All filesystem evidence arrives as inert DTOs (`EntrySnapshot`, `DirSnapshot`).
//! The integration layer is responsible for reading the filesystem and
//! constructing these snapshots before calling domain functions.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

// ── DTOs ──────────────────────────────────────────────────────────────────────

/// The kind of a filesystem entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
}

/// An inert snapshot of a single filesystem entry.
///
/// Constructed by the integration layer from `std::fs::DirEntry` +
/// `std::fs::Metadata`. Domain functions never receive live OS handles.
#[derive(Debug, Clone)]
pub struct EntrySnapshot {
    /// Absolute path.
    pub path: PathBuf,
    /// The file/directory name component only.
    pub file_name: String,
    /// Extension (lowercase), if any.
    pub extension: Option<String>,
    /// Whether the entry is a file or directory.
    pub kind: EntryKind,
}

impl EntrySnapshot {
    /// Construct an `EntrySnapshot` from its components.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// // Positive case: a Rust source file entry.
    /// let snap = EntrySnapshot::new(
    ///     PathBuf::from("/project/src/main.rs"),
    ///     "main.rs".to_string(),
    ///     Some("rs".to_string()),
    ///     EntryKind::File,
    /// );
    /// assert_eq!(snap.file_name, "main.rs");
    /// assert_eq!(snap.extension.as_deref(), Some("rs"));
    ///
    /// // Negative case: a directory has no extension.
    /// let dir = EntrySnapshot::new(
    ///     PathBuf::from("/project/src"),
    ///     "src".to_string(),
    ///     None,
    ///     EntryKind::Dir,
    /// );
    /// assert_eq!(dir.extension, None);
    /// ```
    pub fn new(
        path: PathBuf,
        file_name: String,
        extension: Option<String>,
        kind: EntryKind,
    ) -> Self {
        Self { path, file_name, extension, kind }
    }

    /// Returns `true` if this entry is a directory.
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{EntryKind, EntrySnapshot};
    /// use std::path::PathBuf;
    ///
    /// let dir = EntrySnapshot::new(PathBuf::from("/p/src"), "src".into(), None, EntryKind::Dir);
    /// assert!(dir.is_dir());
    ///
    /// let file = EntrySnapshot::new(PathBuf::from("/p/main.rs"), "main.rs".into(), Some("rs".into()), EntryKind::File);
    /// assert!(!file.is_dir());
    /// ```
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }

    /// Returns `true` if this entry is a file.
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{EntryKind, EntrySnapshot};
    /// use std::path::PathBuf;
    ///
    /// let file = EntrySnapshot::new(PathBuf::from("/p/main.rs"), "main.rs".into(), Some("rs".into()), EntryKind::File);
    /// assert!(file.is_file());
    ///
    /// let dir = EntrySnapshot::new(PathBuf::from("/p/src"), "src".into(), None, EntryKind::Dir);
    /// assert!(!dir.is_file());
    /// ```
    pub fn is_file(&self) -> bool {
        self.kind == EntryKind::File
    }
}

/// An inert snapshot of the immediate children of a single directory.
///
/// The integration layer reads one directory level and packages the entries
/// into this struct before invoking domain functions.
#[derive(Debug, Clone, Default)]
pub struct DirSnapshot {
    /// All immediate children (files and dirs) of the directory.
    pub children: Vec<EntrySnapshot>,
}

impl DirSnapshot {
    /// Returns `true` if any child is a file with the given name.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/Cargo.toml"), "Cargo.toml".into(), Some("toml".into()), EntryKind::File),
    ///     ],
    /// };
    ///
    /// // Positive case
    /// assert!(snap.has_file("Cargo.toml"));
    ///
    /// // Negative case
    /// assert!(!snap.has_file("package.json"));
    /// ```
    pub fn has_file(&self, name: &str) -> bool {
        self.children.iter().any(|e| e.is_file() && e.file_name == name)
    }

    /// Returns `true` if any child is a directory with the given name.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/target"), "target".into(), None, EntryKind::Dir),
    ///     ],
    /// };
    ///
    /// // Positive case
    /// assert!(snap.has_dir("target"));
    ///
    /// // Negative case
    /// assert!(!snap.has_dir("src"));
    /// ```
    pub fn has_dir(&self, name: &str) -> bool {
        self.children.iter().any(|e| e.is_dir() && e.file_name == name)
    }

    /// Returns `true` if any child file has the given extension.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/App.csproj"), "App.csproj".into(), Some("csproj".into()), EntryKind::File),
    ///     ],
    /// };
    ///
    /// // Positive case
    /// assert!(snap.has_file_ext("csproj"));
    ///
    /// // Negative case
    /// assert!(!snap.has_file_ext("rs"));
    /// ```
    pub fn has_file_ext(&self, ext: &str) -> bool {
        self.children
            .iter()
            .any(|e| e.is_file() && e.extension.as_deref().map(|x| x == ext).unwrap_or(false))
    }

    /// Returns names of all child directories whose names end with the given suffix.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/mylib.egg-info"), "mylib.egg-info".into(), None, EntryKind::Dir),
    ///         EntrySnapshot::new(PathBuf::from("/p/src"), "src".into(), None, EntryKind::Dir),
    ///     ],
    /// };
    ///
    /// let results: Vec<_> = snap.dirs_with_suffix(".egg-info").collect();
    /// assert_eq!(results.len(), 1);
    /// assert_eq!(results[0].file_name, "mylib.egg-info");
    /// ```
    pub fn dirs_with_suffix<'a>(
        &'a self,
        suffix: &'a str,
    ) -> impl Iterator<Item = &'a EntrySnapshot> {
        self.children.iter().filter(move |e| e.is_dir() && e.file_name.ends_with(suffix))
    }

    /// Returns names of all child directories whose names start with the given prefix.
    ///
    /// # Examples
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntrySnapshot, EntryKind};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/cmake-build-debug"), "cmake-build-debug".into(), None, EntryKind::Dir),
    ///         EntrySnapshot::new(PathBuf::from("/p/src"), "src".into(), None, EntryKind::Dir),
    ///     ],
    /// };
    ///
    /// let results: Vec<_> = snap.dirs_with_prefix("cmake-build-").collect();
    /// assert_eq!(results.len(), 1);
    /// assert_eq!(results[0].file_name, "cmake-build-debug");
    /// ```
    pub fn dirs_with_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = &'a EntrySnapshot> {
        self.children.iter().filter(move |e| e.is_dir() && e.file_name.starts_with(prefix))
    }

    /// Returns names of all child files whose extension matches the given one.
    ///
    /// ```
    /// use osx_clnr::domain::artifact::{DirSnapshot, EntryKind, EntrySnapshot};
    /// use std::path::PathBuf;
    ///
    /// let snap = DirSnapshot {
    ///     children: vec![
    ///         EntrySnapshot::new(PathBuf::from("/p/main.rs"), "main.rs".into(), Some("rs".into()), EntryKind::File),
    ///         EntrySnapshot::new(PathBuf::from("/p/lib.rs"), "lib.rs".into(), Some("rs".into()), EntryKind::File),
    ///         EntrySnapshot::new(PathBuf::from("/p/README.md"), "README.md".into(), Some("md".into()), EntryKind::File),
    ///     ],
    /// };
    ///
    /// // Positive case
    /// let rs_files: Vec<_> = snap.files_with_ext("rs").collect();
    /// assert_eq!(rs_files.len(), 2);
    ///
    /// // Negative case: no matches for an unseen extension
    /// assert_eq!(snap.files_with_ext("toml").count(), 0);
    /// ```
    pub fn files_with_ext<'a>(&'a self, ext: &'a str) -> impl Iterator<Item = &'a EntrySnapshot> {
        self.children.iter().filter(move |e| {
            e.is_file() && e.extension.as_ref().map(|e_ext| e_ext == ext).unwrap_or(false)
        })
    }
}

// ── Domain types ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Candidate {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug)]
pub struct ProjectKind {
    pub names: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub struct ArgsSnapshot {
    pub deps: bool,
    pub aggressive: bool,
    pub verbose: bool,
    pub tool_roots: bool,
    pub ignore_recent_hours: u64,
    /// When true, the walk is allowed to cross onto other filesystems/APFS
    /// volumes reachable from the scan root (e.g. from `/` onto the System
    /// volume, or other mounted volumes). Default false: `scan_root` pins
    /// `same_file_system(true)` so a home-directory or `/` scan never
    /// silently wanders onto network mounts or other users' volumes.
    pub all_filesystems: bool,
}

// ── Scan cache (pure) ──────────────────────────────────────────────────────────

/// Revision of the candidate-classification ruleset. Bump whenever
/// `artifact_candidates_from_snapshot`, project detection, or any other rule
/// that decides *which* paths become candidates changes meaning — the scan
/// cache replays stored candidates verbatim, so a cache written under an older
/// ruleset would otherwise keep re-nominating paths the current rules refuse.
/// v4 (2026-10-07): added same-checkout fan-out lane build roots
/// (`_build-lane*` for Elixir `MIX_BUILD_ROOT`, `target-lane*` for Rust
/// `CARGO_TARGET_DIR`) as barrier/leaf names and as wholesale candidates.
/// v5 (2026-10-07, W651c): lane-root recency gate refined — a lane root is
/// judged by its OWN directory mtime, not interior-file freshness (bulk-copy
/// interior mtimes are not activity; project-root interior walks suppressed
/// every lane under an actively-worked repo).
/// v7 (2026-10-08): disk-scan-derived classes from the 15-lane nomination
/// corpus — repo-root `erl_crash.dump`, `ios/build`+`ios/Pods` behind
/// `Podfile.lock`, tmp lane build roots, and the new build-tool caches
/// (`dotslash`, `BytecodeAlliance.wasmtime`, `node-gyp`, `pyinstaller`,
/// `*-updater`, `.terraform/providers`). Full class set (including
/// operator-call nominate-only classes) lives in `domain::disk_scan`.
/// v8 (2026-10-22): Cargo fan-out roots that are not spelled `target-lane*`
/// (`target-m10`, `target-shared`, `doctor-target`, `_t-fix`) are the same
/// kind of lease. The integration layer still requires a cargo
/// `CACHEDIR.TAG` before those extended names are nominated.
/// v9 (2026-12-02): cargo build dirs under the recognised temp roots
/// (`/private/tmp`, `/private/var/tmp`, `$TMPDIR`, `~/tmp`, `~/.tmp`) are
/// nominated by CONTENT (`domain::tmp_roots`) — a name-based ruleset cannot
/// see them, so r8 scan caches must be dropped, not replayed.
pub const CLASSIFIER_REVISION: u32 = 9;

/// Namespace for the persistent scan cache: every input that changes what a
/// directory's cached `candidates_list` would contain.
///
/// The cache stores *classified candidates*, not raw listings, so a hit is only
/// sound when the classifier revision, crate version, and the flags that gate
/// nomination (`deps`, `aggressive`, `tool_roots`) all match the run that wrote
/// it. This happened for real: a cache written before the `logs`/`tmp` rules
/// were removed kept replaying `…/opentelemetry_sdk-0.31.0/src/logs` (crate
/// *source*) as "ai tool logs" into fresh plans weeks after the rule was gone.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{scan_cache_fingerprint, ArgsSnapshot};
///
/// let base = ArgsSnapshot { deps: false, aggressive: false, verbose: false, tool_roots: false, ignore_recent_hours: 24, all_filesystems: false };
///
/// // Positive: identical nomination inputs share a namespace, even when
/// // non-nominating flags (verbose, recency window) differ.
/// let noisy = ArgsSnapshot { verbose: true, ignore_recent_hours: 1, ..base };
/// assert_eq!(scan_cache_fingerprint(&base), scan_cache_fingerprint(&noisy));
///
/// // Negative: any nomination-gating flag splits the namespace.
/// let deps = ArgsSnapshot { deps: true, ..base };
/// let aggr = ArgsSnapshot { aggressive: true, ..base };
/// let tools = ArgsSnapshot { tool_roots: true, ..base };
/// assert_ne!(scan_cache_fingerprint(&base), scan_cache_fingerprint(&deps));
/// assert_ne!(scan_cache_fingerprint(&base), scan_cache_fingerprint(&aggr));
/// assert_ne!(scan_cache_fingerprint(&base), scan_cache_fingerprint(&tools));
///
/// // Refusal: the fingerprint always carries the current revision prefix, so
/// // a legacy/unversioned namespace can never be mistaken for a current one.
/// assert!(scan_cache_fingerprint(&base).starts_with(&osx_clnr::domain::artifact::scan_cache_revision_prefix()));
/// ```
pub fn scan_cache_fingerprint(args: &ArgsSnapshot) -> String {
    format!(
        "{}d{}a{}t{}",
        scan_cache_revision_prefix(),
        u8::from(args.deps),
        u8::from(args.aggressive),
        u8::from(args.tool_roots)
    )
}

/// The ruleset-identity prefix shared by every current scan-cache namespace.
/// Namespaces not starting with this prefix were written by an older
/// classifier and are safe to drop wholesale.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::scan_cache_revision_prefix;
///
/// let prefix = scan_cache_revision_prefix();
///
/// // Positive: carries the classifier revision and the crate version.
/// assert!(prefix.starts_with("scan-r"));
/// assert!(prefix.contains(&format!("-v{}-", env!("CARGO_PKG_VERSION"))));
/// assert!(prefix.ends_with('-'));
///
/// // Negative: a legacy, unversioned namespace does not carry the prefix.
/// assert!(!"d0a0t0".starts_with(&prefix));
/// assert!(!"scan-r0-v0.0.0-d0a0t0".starts_with(&prefix));
///
/// // Refusal: the prefix is deterministic, so a namespace written by the
/// // current ruleset is always recognised as current.
/// assert_eq!(prefix, scan_cache_revision_prefix());
/// assert!(format!("{prefix}d0a0t0").starts_with(&scan_cache_revision_prefix()));
/// ```
pub fn scan_cache_revision_prefix() -> String {
    format!("scan-r{}-v{}-", CLASSIFIER_REVISION, env!("CARGO_PKG_VERSION"))
}

/// Returns true when `path` lies inside a package manager's unpacked store or
/// an application bundle — trees whose contents are *someone else's shipped
/// artifact*, not a local project's build output.
///
/// Project detection fires inside these stores (an unpacked crate has a
/// `Cargo.toml`, a wheel in `site-packages` has a `.agents/` dir, an `.app`
/// bundle ships a `node_modules/`), but deleting a sub-path corrupts the store
/// entry rather than reclaiming a rebuildable cache: `…/opentelemetry_sdk-0.31.0/src/logs`
/// is library source, `ZCode.app/Contents/Resources/…/node_modules` is part of
/// a signed app. The *whole* store may still be nominated as a unit by
/// `global_cache_candidates`; only piecemeal sub-path nominations are refused.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_inside_package_store;
/// use std::path::Path;
///
/// // Positive: sub-paths of unpacked package stores and app bundles.
/// assert!(is_inside_package_store(Path::new("/h/j/.cargo/registry/src/index.crates.io-1/otel-0.31.0/src/logs")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cargo/git/checkouts/foo-1/abc/target")));
/// assert!(is_inside_package_store(Path::new("/h/j/go/pkg/mod/github.com/x/y@v1/logs")));
/// assert!(is_inside_package_store(Path::new("/h/j/proj/.venv/lib/python3.13/site-packages/fastapi/.agents")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cache/uv/archive-v0/abc/typer/.agents")));
/// assert!(is_inside_package_store(Path::new("/h/j/x/toolchain/uv-cache/archive-v0/abc/fastapi/.agents")));
/// assert!(is_inside_package_store(Path::new("/h/j/Applications/Z.app/Contents/Resources/p/node_modules")));
/// assert!(is_inside_package_store(Path::new("/h/j/.vscode/extensions/antfu.slidev-53.0.0/dist")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cursor/extensions/vitest.explorer-1.52.0/dist")));
/// assert!(is_inside_package_store(Path::new("/h/j/.zcode/cli/plugins/cache/official/computer-use/0.5.14/node_modules")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cache/.bun/install/cache/yaml@2.9.0@@@1/dist")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cache/pre-commit/repoabc/build")));
/// assert!(is_inside_package_store(Path::new("/h/j/.cache/act/actions-cache@v6/dist")));
/// assert!(is_inside_package_store(Path::new("/h/j/.npm/_npx/bf675e4b8f9df2c5/node_modules")));
///
/// // Negative: ordinary project build outputs and scratch runs.
/// assert!(!is_inside_package_store(Path::new("/h/j/wasm4pm/target")));
/// assert!(!is_inside_package_store(Path::new("/h/j/.cache/tmp/base-2/runs/x/_build")));
/// assert!(!is_inside_package_store(Path::new("/h/j/my.application/target")));
/// // A project that merely has an `extensions/` source dir is not a store.
/// assert!(!is_inside_package_store(Path::new("/h/j/proj/extensions/foo/dist")));
///
/// // Refusal boundary: the store roots themselves are not "inside" — whole-store
/// // nomination stays the job of `global_cache_candidates`.
/// assert!(!is_inside_package_store(Path::new("/h/j/.cargo/registry/src")));
/// assert!(!is_inside_package_store(Path::new("/h/j/go/pkg/mod")));
/// assert!(!is_inside_package_store(Path::new("/h/j/.npm/_npx")));
/// // A project that merely has an `_npx` dir outside `.npm` is not a store.
/// assert!(!is_inside_package_store(Path::new("/h/j/proj/_npx/node_modules")));
/// ```
pub fn is_inside_package_store(path: &Path) -> bool {
    let comps: Vec<&str> = path.components().filter_map(|c| c.as_os_str().to_str()).collect();
    let n = comps.len();
    for i in 0..n {
        let rest = n - i - 1; // components strictly below index i
        let c = comps[i];
        let next = comps.get(i + 1).copied();
        // Depth of the store root below `comps[i]`; only strictly deeper
        // paths are "inside" the store.
        let matched_depth = match (c, next) {
            (".cargo", Some("registry" | "git")) => Some(2),
            ("go", Some("pkg")) if comps.get(i + 2) == Some(&"mod") => Some(2),
            ("site-packages" | "uv-cache", _) => Some(0),
            (".cache", Some("uv" | "pre-commit" | "act")) => Some(1),
            (".bun", Some("install")) => Some(2),
            // npx's per-invocation package cache: ~/.npm/_npx/<hash>/node_modules.
            (".npm", Some("_npx")) => Some(1),
            // Installed editor extensions: ~/.vscode/extensions, ~/.cursor/extensions, …
            (dot, Some("extensions")) if dot.starts_with('.') => Some(1),
            // Installed plugin caches: ~/.zcode/cli/plugins/cache, ~/.claude/plugins/cache, …
            ("plugins", Some("cache")) => Some(1),
            (app, Some("Contents")) if app.ends_with(".app") => Some(1),
            _ => None,
        };
        if let Some(depth) = matched_depth {
            if rest > depth {
                return true;
            }
        }
    }
    false
}

/// A cached record of a previously-scanned directory, used to skip re-descending
/// into unchanged subtrees on repeat scans.
///
/// Every aggregate field (`files`, `bytes`, `dirs`, `candidates`,
/// `candidates_list`) is a **true recursive total for the entire subtree**
/// rooted at this directory — not just its immediate children — so that
/// pruning a cache-hit subtree during a walk (see
/// `crate::integration::fs::scan_root`) can fold in exactly the counts a
/// fresh, full re-scan of that subtree would have produced, and can
/// re-materialize every candidate that lives anywhere underneath it.
///
/// This struct carries only primitives and the pure `Candidate` DTO — no
/// `sled` or other integration-layer types — so it can be constructed and
/// compared entirely within the domain layer. The integration layer
/// (`src/integration/scan_cache.rs`) owns serialization and the on-disk
/// `sled::Db` handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedDirEntry {
    /// Directory mtime (`st_mtime`) at the time this entry was cached.
    pub mtime: i64,
    /// Hash of the sorted `(name, kind)` pairs of the directory's immediate
    /// children — the early-cutoff signal. Two scans of a directory whose
    /// mtime changed but whose children are identical (e.g. a benign `atime`
    /// touch or backup-tool `utimes` call) still hash equal.
    pub child_names_hash: u64,
    /// Recursive file count for the entire subtree rooted at this directory
    /// (this directory's own files plus every file in every visited
    /// descendant directory). Files inside pruned artifact/barrier leaves
    /// (e.g. `node_modules`) are not walked and so are not counted here —
    /// those leaves are accounted for via `candidates` instead.
    pub files: u64,
    /// Recursive physical byte count for the entire subtree rooted at this
    /// directory, mirroring `files`.
    pub bytes: u64,
    /// Recursive count of directories, including this one, in the subtree
    /// (i.e. `1 + sum(descendant dirs)`).
    pub dirs: u64,
    /// Recursive count of artifact candidates discovered anywhere within
    /// this subtree. Always equal to `candidates_list.len()`.
    pub candidates: u64,
    /// Every artifact candidate discovered anywhere within this subtree.
    /// On a cache hit, `scan_root` re-inserts each of these into the live
    /// candidates set, exactly as if the subtree had been freshly scanned.
    pub candidates_list: Vec<Candidate>,
}

/// Decides whether a previously-cached directory entry is still valid for
/// `current_mtime`/`current_children_hash`, following a Salsa-style
/// early-cutoff: an mtime change alone does not invalidate the cache if the
/// child listing hashes identically.
///
/// This function is pure: it takes only primitives and makes no filesystem
/// or OS calls.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{cache_hit, CachedDirEntry};
///
/// let prev = CachedDirEntry {
///     mtime: 1000,
///     child_names_hash: 42,
///     files: 3,
///     bytes: 4096,
///     dirs: 1,
///     candidates: 1,
///     candidates_list: vec![],
/// };
///
/// // Positive case: mtime and hash both match -> cache hit.
/// assert!(cache_hit(&prev, 1000, 42));
///
/// // Negative case: mtime differs and the hash differs too -> real change, miss.
/// assert!(!cache_hit(&prev, 1001, 99));
///
/// // Early-cutoff case: mtime differs (e.g. atime-only touch or backup tool)
/// // but the child listing hash is unchanged -> still a hit.
/// assert!(cache_hit(&prev, 1001, 42));
/// ```
pub fn cache_hit(prev: &CachedDirEntry, current_mtime: i64, current_children_hash: u64) -> bool {
    prev.mtime == current_mtime || prev.child_names_hash == current_children_hash
}

// ── Classification predicates ──────────────────────────────────────────────────

/// Returns true when a directory path represents a system/macOS directory
/// that must never be traversed or deleted.
/// Drops any candidate whose path is the currently-running executable, or an
/// ancestor directory of it (e.g. a project `target/` dir that happens to
/// contain the exe this very process is running from).
///
/// Exists because `plan build` is itself an ordinary rust project's build
/// output when run via the MCP server: `oclnr-mcp` shells out to a `oclnr`
/// binary co-located under `target/`, and with no exclusion that `target/`
/// dir is indistinguishable from any other rust project's build cache — a
/// plan can nominate, and `delete execute` can then remove, the very binary
/// serving the request. This happened for real: cleaning up `osx-clnr`'s own
/// checkout deleted `osx-clnr/target`, which took down every subsequent MCP
/// call in the session until the binary was rebuilt by hand. `exe_path` is
/// `None` when the caller couldn't resolve `std::env::current_exe()` (e.g. in
/// a sandboxed test) — pure passthrough in that case, since there is nothing
/// to protect against.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{exclude_self_binary_ancestors, Candidate};
/// use std::path::{Path, PathBuf};
///
/// let candidates = vec![
///     Candidate { path: PathBuf::from("/Users/user/osx-clnr/target"), reason: "rust target".into() },
///     Candidate { path: PathBuf::from("/Users/user/other-project/target"), reason: "rust target".into() },
/// ];
///
/// // Positive case: the candidate containing the running exe is dropped.
/// let exe = Path::new("/Users/user/osx-clnr/target/release/oclnr-mcp");
/// let filtered = exclude_self_binary_ancestors(candidates.clone(), Some(exe));
/// assert_eq!(filtered.len(), 1);
/// assert_eq!(filtered[0].path, PathBuf::from("/Users/user/other-project/target"));
///
/// // Negative case: no exe path means nothing is excluded.
/// let unfiltered = exclude_self_binary_ancestors(candidates, None);
/// assert_eq!(unfiltered.len(), 2);
/// ```
pub fn exclude_self_binary_ancestors(
    candidates: Vec<Candidate>,
    exe_path: Option<&Path>,
) -> Vec<Candidate> {
    let Some(exe) = exe_path else {
        return candidates;
    };
    candidates.into_iter().filter(|c| !exe.starts_with(&c.path)).collect()
}

///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_macos_os_dir;
/// use std::path::Path;
///
/// // Positive case: macOS/system paths are identified.
/// assert!(is_macos_os_dir(Path::new("/System")));
/// assert!(is_macos_os_dir(Path::new("/usr")));
///
/// // Positive case: iCloud Drive is blocked — its placeholder files trigger
/// // blocking on-demand download, which has hung real scans for many
/// // minutes. This path is `Library/Mobile Documents/com~apple~CloudDocs`,
/// // not `Library/Application Support/CloudDocs` (a different, unrelated
/// // string a prior version of this check mistakenly tested for).
/// assert!(is_macos_os_dir(Path::new(
///     "/Users/user/Library/Mobile Documents/com~apple~CloudDocs/Documents/notes.txt"
/// )));
///
/// // Positive case: Photo library bundles are TCC-protected — walking into
/// // one makes macOS raise a privacy prompt an unattended run can never
/// // answer (observed live: the launchd autoclean's scan blocked on a
/// // Photos permission request). They are matched by their package
/// // extension wherever they live, so renamed libraries are covered too.
/// assert!(is_macos_os_dir(Path::new(
///     "/Users/user/Pictures/Photos Library.photoslibrary/originals/xx"
/// )));
/// assert!(is_macos_os_dir(Path::new("/Users/user/Pictures/Sean.photoslibrary")));
///
/// // Positive case: per-app sandbox containers are TCC-protected the same
/// // way (walking `Library/Containers/com.apple.photolibraryd` — the Photos
/// // daemon's container — produced plan items the scan had no business
/// // reaching). The bare `Library/Containers` directory itself is NOT
/// // fenced, so the walk can descend and reach the Docker container below.
/// assert!(is_macos_os_dir(Path::new(
///     "/Users/user/Library/Containers/com.apple.mediaanalysisd/Data/tmp"
/// )));
/// assert!(!is_macos_os_dir(Path::new("/Users/user/Library/Containers")));
///
/// // Negative case: the Docker Desktop container stays scannable (tool-root
/// // accounting and the Docker.raw host footprint read it).
/// assert!(!is_macos_os_dir(Path::new(
///     "/Users/user/Library/Containers/com.docker.docker/Data/vms/0/data"
/// )));
///
/// // Negative case: a plain Pictures directory (not a library bundle) and
/// // typical user project folders are not marked.
/// assert!(!is_macos_os_dir(Path::new("/Users/user/Pictures")));
/// assert!(!is_macos_os_dir(Path::new("/Users/user/projects")));
/// ```
pub fn is_macos_os_dir(path: &Path) -> bool {
    let s = path.to_string_lossy();

    // Explicitly allow scanning of temporary directories even if they are in /private
    if s == "/tmp" || s == "/private/tmp" || s == "private/tmp" || s.contains(".antigravitycli") {
        return false;
    }

    // Allow everything inside the user's home directory (e.g. /Users/example/Library/...)
    // but block a few specific, noisy/sensitive/dangerous-to-walk subtrees.
    if s.starts_with("/Users/") {
        // `Library/Mobile Documents/com~apple~CloudDocs` is iCloud Drive. Its
        // files can be lazy placeholders that macOS materializes on first
        // access — a `stat`/`read_dir` inside it can block for minutes
        // waiting on a network fetch (confirmed: a real scan hung 12+
        // minutes with an open fd into a CloudDocs subdirectory). No
        // cleanup candidate legitimately lives there, so it's excluded
        // outright rather than merely deprioritized.
        //
        // `Library/Containers/<bundle>` (except Docker Desktop's, a
        // deliberate tool-root target) and any `.photoslibrary` bundle are
        // TCC-protected: a scan that touches them raises a macOS privacy
        // prompt — observed live when the launchd autoclean's plan build
        // hit the Photos library — that an unattended run can never
        // answer, and the items found there were pure misclassifications.
        // The trailing slash keeps the bare `Library/Containers` directory
        // itself walkable so the scan can still descend to the Docker
        // container. These fences apply to scans, nominations, and plan
        // validation alike, so a candidate inside them can never be
        // deleted either.
        if s.contains("/Library/Mobile Documents")
            || s.contains("/Library/Mail")
            || s.contains("/Library/Messages")
            || (s.contains("/Library/Containers/")
                && !s.contains("/Library/Containers/com.docker.docker"))
            || s.contains(".photoslibrary")
        {
            return true;
        }
        return false;
    }

    s == "/System"
        || s == "/Library"
        || s == "/Applications"
        || s == "/Volumes"
        || s == "/Network"
        || s == "/private"
        || s == "/usr"
        || s == "/bin"
        || s == "/sbin"
        || s == "/etc"
        || s == "/var"
        || s == "/opt"
        || s == "/Library/Application Support"
        || s == "/Library/Caches"
        || s == "/Library/Developer"
        || s == "/Library/Containers"
        || s == "/Library/Group Containers"
}

/// Returns true when a path represents a global package or tool cache directory.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_global_cache;
/// use std::path::Path;
///
/// // Positive case: global cache paths are identified.
/// assert!(is_global_cache(Path::new("/Users/user/.pnpm-store")));
///
/// // Negative case: typical user project folders are not marked.
/// assert!(!is_global_cache(Path::new("/Users/user/dev/project")));
/// ```
pub fn is_global_cache(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let global_caches =
        ["/.pnpm-store", "/.rustup", "/.asdf", "/.pyenv", "/.rbenv", "/.mix", "/.hex", "/.osa"];

    global_caches.iter().any(|cache| s.contains(cache))
}

/// Returns the curated set of user-level regenerable caches (path + reason),
/// resolved against `home`.
///
/// These live outside project roots, so the normal per-project scanner never
/// nominates them — yet they are usually the biggest reclaimable wins on a
/// developer machine. Every entry is rebuilt on demand by its tool, so deletion
/// is safe. This is a pure path construction (no filesystem access); the caller
/// is responsible for checking existence and sizing.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::global_cache_candidates;
/// use std::path::Path;
///
/// let cands = global_cache_candidates(Path::new("/Users/john"));
///
/// // Positive case: a specific, named compiler cache is nominated, under home.
/// assert!(cands.iter().any(|(p, _)| p == Path::new("/Users/john/Library/Caches/Mozilla.sccache")));
///
/// // Positive case: the package-manager caches that actually dominate a real
/// // macOS ~/Library/Caches are individually named (measured on a real
/// // developer machine: Homebrew 3 GB, go-build 2 GB, ms-playwright 2 GB —
/// // none of which the earlier allowlist covered).
/// assert!(cands.iter().any(|(p, _)| p == Path::new("/Users/john/Library/Caches/Homebrew")));
/// assert!(cands.iter().any(|(p, _)| p == Path::new("/Users/john/Library/Caches/go-build")));
/// assert!(cands.iter().any(|(p, _)| p == Path::new("/Users/john/Library/Caches/ms-playwright")));
/// // `uv` caches under ~/Library/Caches on macOS (not ~/.cache/uv as on Linux).
/// assert!(cands.iter().any(|(p, _)| p == Path::new("/Users/john/Library/Caches/uv")));
///
/// // Refusal case: nothing system-level (outside home) is ever nominated.
/// assert!(cands.iter().all(|(p, _)| p.starts_with("/Users/john")));
///
/// // Refusal case: the wholesale ~/Library/Caches directory itself is never
/// // nominated in one shot — only specific named subdirectories inside it.
/// assert!(cands.iter().all(|(p, _)| p != Path::new("/Users/john/Library/Caches")));
/// ```
pub fn global_cache_candidates(home: &Path) -> Vec<(std::path::PathBuf, String)> {
    [
        // Deliberately NOT a wholesale "Library/Caches" entry — per standing
        // policy, never nominate all of ~/Library/Caches in one shot (it holds
        // app state alongside real caches; some subdirs are not safe to blanket
        // -delete). Instead, name specific, well-known, always-rebuildable
        // compiler/package caches individually so each is auditable on its own
        // line in a plan, not buried inside one opaque multi-GB directory.
        ("Library/Caches/Mozilla.sccache", "sccache compiler cache"),
        // r7 (2026-10-08 disk-scan corpus): dotslash materializes signed .app
        // contents — callers must skip unreadable subpaths and report partial.
        (
            "Library/Caches/dotslash",
            "dotslash materialization cache (skip unreadable subpaths, report partial)",
        ),
        ("Library/Caches/BytecodeAlliance.wasmtime", "wasmtime build cache"),
        ("Library/Caches/node-gyp", "node-gyp headers/toolchain cache"),
        ("Library/Caches/pyinstaller", "pyinstaller bootloader cache"),
        (".terraform/providers", "terraform provider cache"),
        ("Library/Caches/Homebrew", "Homebrew downloaded-bottle cache"),
        ("Library/Caches/go-build", "Go build cache"),
        ("Library/Caches/ms-playwright", "Playwright downloaded browsers"),
        ("Library/Caches/pip", "pip download/wheel cache"),
        ("Library/Caches/uv", "uv package cache"),
        ("Library/Caches/org.swift.swiftpm", "SwiftPM dependency cache"),
        ("Library/Caches/JetBrains", "JetBrains IDE indexes/caches"),
        ("Library/Caches/trivy", "trivy vulnerability-db cache"),
        ("Library/Caches/Google", "Chrome browser cache"),
        ("Library/pnpm/store", "pnpm content-addressable store"),
        ("Library/Developer/Xcode/DerivedData", "Xcode derived data"),
        ("Library/Developer/CoreSimulator/Caches", "CoreSimulator cache"),
        (".cache", "generic user cache"),
        (".cargo/registry/cache", "cargo registry cache (.crate)"),
        (".cargo/registry/src", "cargo registry unpacked sources"),
        (".npm/_cacache", "npm content cache"),
        (".npm/_npx", "npx package cache (regenerated on demand)"),
        ("go/pkg/mod/cache", "go module download cache"),
    ]
    .iter()
    .map(|(rel, reason)| (home.join(rel), reason.to_string()))
    .collect()
}

/// Merges curated global-cache nominations into the scanned candidate set with
/// **ancestor preference**: when a global cache directory contains one or more
/// already-scanned candidates, the *ancestor* (the whole cache directory) is
/// kept and the strictly-smaller scanned candidates inside it are dropped —
/// not the other way around.
///
/// This inverts the historical overlap rule, which skipped a global-cache
/// nomination whenever it overlapped *any* known candidate path in either
/// direction. That rule was written to avoid ancestor/descendant pairs racing
/// under the parallel delete executor, but its descendant-suppresses-ancestor
/// half had the priorities backwards: a 0-byte scanned sub-item (e.g. an
/// `lz4/build` dir project-detection found inside an unpacked cargo crate at
/// `~/.cargo/registry/src/index.crates.io-…/oxrocksdb-sys-0.5.11/lz4/build`)
/// vetoed the multi-GB curated nomination of `~/.cargo/registry/src` itself.
/// On the machine this was diagnosed on, that single inversion lost ~9.5 GB of
/// `~/.cache` (suppressed by `.cache/tmp/*/deps` scan hits) and ~2 GB of the
/// cargo registry per plan.
///
/// The remaining directions keep their original semantics:
/// - an exact-equality duplicate is skipped (dedup), and
/// - a known candidate that is a *proper ancestor* of the global path still
///   suppresses the global nomination (the ancestor covers strictly more).
///
/// Pure: no filesystem access.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{merge_global_cache_candidates, Candidate};
/// use std::path::PathBuf;
///
/// // Ancestor preference: a scanned candidate INSIDE the cache dir is
/// // swallowed by the cache-dir nomination, not vice versa.
/// let known = vec![
///     Candidate { path: PathBuf::from("/h/.cache/tmp/e2e/deps"), reason: "elixir dependencies".into() },
/// ];
/// let global = vec![(PathBuf::from("/h/.cache"), "generic user cache".to_string())];
/// let merged = merge_global_cache_candidates(known, global);
/// assert_eq!(merged.len(), 1);
/// assert_eq!(merged[0].path, PathBuf::from("/h/.cache"));
///
/// // Proper ancestor still wins: a known candidate that CONTAINS the global
/// // path suppresses it (deleting the ancestor frees the cache too).
/// let known = vec![Candidate { path: PathBuf::from("/h/dev"), reason: "project".into() }];
/// let global = vec![(PathBuf::from("/h/dev/.cache"), "cache".to_string())];
/// let merged = merge_global_cache_candidates(known, global);
/// assert_eq!(merged.len(), 1);
/// assert_eq!(merged[0].path, PathBuf::from("/h/dev"));
///
/// // Exact equality dedups (scanned reason is preserved, no duplicate row).
/// let known = vec![Candidate { path: PathBuf::from("/h/.npm/_cacache"), reason: "node dependencies".into() }];
/// let global = vec![(PathBuf::from("/h/.npm/_cacache"), "npm content cache".to_string())];
/// let merged = merge_global_cache_candidates(known, global);
/// assert_eq!(merged.len(), 1);
///
/// // Disjoint paths are a plain union.
/// let known = vec![Candidate { path: PathBuf::from("/h/dev/app/target"), reason: "rust target".into() }];
/// let global = vec![(PathBuf::from("/h/.cache"), "generic user cache".to_string())];
/// let merged = merge_global_cache_candidates(known, global);
/// assert_eq!(merged.len(), 2);
/// ```
pub fn merge_global_cache_candidates(
    known: Vec<Candidate>,
    global: Vec<(PathBuf, String)>,
) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = known;

    for (path, reason) in global {
        // Proper ancestor of the global path already present → it covers the
        // cache dir; nominating both would be the nested-race pair the
        // original rule existed to prevent.
        let covered_by_ancestor = out.iter().any(|k| k.path != path && path.starts_with(&k.path));
        if covered_by_ancestor {
            continue;
        }
        if out.iter().any(|k| k.path == path) {
            continue;
        }
        // Ancestor preference: drop strictly-smaller scanned candidates that
        // live inside the cache dir — deleting the cache dir removes them and
        // also captures every byte the scanner never nominated.
        out.retain(|k| !(k.path != path && k.path.starts_with(&path)));
        out.push(Candidate { path, reason });
    }

    out.sort();
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Returns true when a directory name is a per-lane build-root lease created
/// by same-checkout agent fan-out: `_build-lane*` (Elixir `MIX_BUILD_ROOT`
/// convention, e.g. `_build-laneW984dj`) or `target-lane*` (Rust
/// `CARGO_TARGET_DIR` convention, e.g. `target-laneW622`).
///
/// These roots are LEASES, not permanent artifacts: a live lane's build root
/// must not be deleted mid-run. The classifier itself is pure and carries no
/// mtime, so the age gate is applied by the caller: the standard
/// `ignore_recent_hours` recency window (the fan-out cleanup law's 60-minute
/// stale gate corresponds to `ignore_recent_hours = 1`) suppresses recently
/// active roots at the scan/plan layer.
///
/// Plain `_build` / `target` directories *inside* a lane root need no rule of
/// their own: the whole lane root is nominated (and treated as a traversal
/// barrier, so the walker never descends), which covers the inner content by
/// containment.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_lane_build_root_name;
///
/// // Positive cases: both conventions, with any lane suffix.
/// assert!(is_lane_build_root_name("_build-laneW984dj"));
/// assert!(is_lane_build_root_name("_build-lane1"));
/// assert!(is_lane_build_root_name("target-laneW622"));
///
/// // Negative cases: the plain, unqualified build dirs keep their own rules.
/// assert!(!is_lane_build_root_name("_build"));
/// assert!(!is_lane_build_root_name("target"));
/// assert!(!is_lane_build_root_name("target_wasm32"));
/// assert!(!is_lane_build_root_name("target-m10"));
/// assert!(!is_lane_build_root_name("src"));
/// ```
pub fn is_lane_build_root_name(name: &str) -> bool {
    name.starts_with("_build-lane") || name.starts_with("target-lane")
}

/// A Cargo `CARGO_TARGET_DIR` whose name starts with `target-`.
///
/// Covers the historical `target-lane*` lease and the names actually used
/// on this machine (`target-m10`, `target-q1`, `target-shared`,
/// `target-countgate`). Plain `target` and `target_*` stay on their own
/// rules. Names other than `target-lane*` still need a cargo `CACHEDIR.TAG`
/// before the integration layer will nominate them.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_rust_fanout_target_name;
///
/// assert!(is_rust_fanout_target_name("target-laneW622"));
/// assert!(is_rust_fanout_target_name("target-m10"));
/// assert!(is_rust_fanout_target_name("target-shared"));
/// assert!(is_rust_fanout_target_name("target-q1"));
///
/// assert!(!is_rust_fanout_target_name("target"));
/// assert!(!is_rust_fanout_target_name("target_wasm"));
/// assert!(!is_rust_fanout_target_name("target-"));
/// assert!(!is_rust_fanout_target_name("doctor-target"));
/// ```
pub fn is_rust_fanout_target_name(name: &str) -> bool {
    name.starts_with("target-") && name.len() > "target-".len()
}

/// Cargo build-root spellings that do not start with `target-`.
///
/// Witnessed next to real `CACHEDIR.TAG` files: `doctor-target`, `_t-fix`,
/// `_t-gh`, `_t-u5`. The integration layer refuses these unless that tag
/// says cargo created the directory.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_extended_cargo_target_name;
///
/// assert!(is_extended_cargo_target_name("doctor-target"));
/// assert!(is_extended_cargo_target_name("_t-fix"));
/// assert!(is_extended_cargo_target_name("_t-gh"));
///
/// assert!(!is_extended_cargo_target_name("target"));
/// assert!(!is_extended_cargo_target_name("target-m10"));
/// assert!(!is_extended_cargo_target_name("_t-"));
/// assert!(!is_extended_cargo_target_name("_t"));
/// assert!(!is_extended_cargo_target_name("src"));
/// ```
pub fn is_extended_cargo_target_name(name: &str) -> bool {
    let suffix_target =
        name.ends_with("-target") && !name.starts_with("target") && name.len() > "-target".len();
    let scratch = name.starts_with("_t-") && name.len() > "_t-".len();
    suffix_target || scratch
}

/// Returns true when a directory name should be treated as a rebuildable
/// artifact/dependency leaf during scanning.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::is_artifact_leaf_name;
///
/// // Positive cases
/// assert!(is_artifact_leaf_name("node_modules"));
/// assert!(is_artifact_leaf_name("_build-laneW984dj"));
/// assert!(is_artifact_leaf_name("_build"));
/// assert!(is_artifact_leaf_name(".venv"));
///
/// // Negative case
/// assert!(!is_artifact_leaf_name("src"));
/// ```
pub fn is_artifact_leaf_name(name: &str) -> bool {
    if is_lane_build_root_name(name)
        || is_rust_fanout_target_name(name)
        || is_extended_cargo_target_name(name)
    {
        return true;
    }
    if name.starts_with("target_") {
        return true;
    }
    matches!(
        name,
        "node_modules"
            | "target"
            | "Binaries"
            | "Intermediate"
            | "DerivedDataCache"
            | ".next"
            | ".nuxt"
            | ".output"
            | ".vercel"
            | ".turbo"
            | ".vite"
            | ".parcel-cache"
            | ".venv"
            | "venv"
            | "env"
            | "_build"
            | "deps"
            | ".elixir_ls"
            | ".gradle"
            | "vendor"
            | ".bundle"
            | "build"
            | "dist"
            | "coverage"
            | "htmlcov"
            | "CMakeFiles"
            | "bin"
            | "obj"
    )
}

/// Returns true if the given directory name represents a traversal barrier.
/// This includes standard barrier names and custom prefix barriers (e.g. `target_`).
///
/// ```
/// use osx_clnr::domain::artifact::{is_lane_build_root_name, is_traversal_barrier_name};
///
/// // Positive cases
/// assert!(is_traversal_barrier_name("node_modules"));
/// assert!(is_traversal_barrier_name("target_wasm32"));
/// assert!(is_traversal_barrier_name("_build-laneW984dj"));
/// assert!(is_traversal_barrier_name("target-laneW622"));
///
/// // Negative case: the plain, lane-unqualified build dirs are unchanged.
/// assert!(!is_lane_build_root_name("_build"));
/// assert!(!is_traversal_barrier_name("src"));
/// ```
pub fn is_traversal_barrier_name(name: &str) -> bool {
    if is_lane_build_root_name(name) {
        return true;
    }
    if name.starts_with("target_") {
        return true;
    }
    traversal_barrier_names().contains(name)
}

/// Returns a set of default traversal barrier directory names.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::traversal_barrier_names;
///
/// let barriers = traversal_barrier_names();
///
/// // Positive case
/// assert!(barriers.contains(".git"));
/// assert!(barriers.contains("node_modules"));
/// assert!(barriers.contains("Binaries"));
/// assert!(barriers.contains("Intermediate"));
/// assert!(barriers.contains("DerivedDataCache"));
///
/// // Negative case
/// assert!(!barriers.contains("src"));
/// ```
pub fn traversal_barrier_names() -> HashSet<&'static str> {
    HashSet::from([
        ".git",
        ".hg",
        ".svn",
        "node_modules",
        ".next",
        ".nuxt",
        ".output",
        ".vercel",
        ".turbo",
        ".vite",
        ".parcel-cache",
        "target",
        "Binaries",
        "Intermediate",
        "DerivedDataCache",
        ".venv",
        "venv",
        "env",
        ".tox",
        ".nox",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        "__pycache__",
        "_build",
        "deps",
        ".elixir_ls",
        "build",
        "dist",
        "coverage",
        "htmlcov",
        "CMakeFiles",
        "bin",
        "obj",
        "vendor",
        ".bundle",
        ".Trash",
        ".Spotlight-V100",
        ".fseventsd",
        ".DocumentRevisions-V100",
        ".TemporaryItems",
        ".Trashes",
        ".MobileBackups",
    ])
}

// ── Pure classification ────────────────────────────────────────────────────────

/// Detects project kinds based on an inert snapshot of the directory's children.
///
/// This function is pure: it reads no filesystem state and makes no OS calls.
/// The integration layer constructs `DirSnapshot` from `std::fs::read_dir`.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{
///     detect_project_from_snapshot, DirSnapshot, EntrySnapshot, EntryKind
/// };
/// use std::path::PathBuf;
///
/// // Positive case: Cargo.toml marker → rust project.
/// let snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new(PathBuf::from("/p/Cargo.toml"), "Cargo.toml".into(), Some("toml".into()), EntryKind::File),
///     ],
/// };
/// let project = detect_project_from_snapshot(&snap).unwrap();
/// assert!(project.names.contains(&"rust"));
///
/// // Positive case: a .uproject file marker → unreal project.
/// let unreal_snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new(PathBuf::from("/p/MyGame.uproject"), "MyGame.uproject".into(), Some("uproject".into()), EntryKind::File),
///     ],
/// };
/// let unreal_project = detect_project_from_snapshot(&unreal_snap).unwrap();
/// assert!(unreal_project.names.contains(&"unreal"));
///
/// // Positive case: an engine checkout's Engine/ dir (Source+Shaders+Build siblings) → unreal project.
/// let engine_snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new(PathBuf::from("/p/Engine/Source"), "Source".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/p/Engine/Shaders"), "Shaders".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/p/Engine/Build"), "Build".into(), None, EntryKind::Dir),
///     ],
/// };
/// let engine_project = detect_project_from_snapshot(&engine_snap).unwrap();
/// assert!(engine_project.names.contains(&"unreal"));
///
/// // Negative case: no recognized markers → None.
/// let empty = DirSnapshot::default();
/// assert!(detect_project_from_snapshot(&empty).is_none());
/// ```
pub fn detect_project_from_snapshot(snap: &DirSnapshot) -> Option<ProjectKind> {
    let mut names = Vec::new();

    if snap.has_file("package.json") {
        names.push("node");
    }

    if snap.has_file("next.config.js")
        || snap.has_file("next.config.mjs")
        || snap.has_file("next.config.ts")
    {
        names.push("next");
    }

    if snap.has_file("nuxt.config.js")
        || snap.has_file("nuxt.config.ts")
        || snap.has_file("nuxt.config.mjs")
    {
        names.push("nuxt");
    }

    if snap.has_file("pyproject.toml")
        || snap.has_file("setup.py")
        || snap.has_file("setup.cfg")
        || snap.has_file("requirements.txt")
        || snap.has_file("poetry.lock")
        || snap.has_file("Pipfile")
        || snap.has_file("uv.lock")
    {
        names.push("python");
    }

    if snap.has_file("pom.xml") {
        names.push("maven");
    }

    if snap.has_file("build.gradle")
        || snap.has_file("build.gradle.kts")
        || snap.has_file("settings.gradle")
        || snap.has_file("settings.gradle.kts")
        || snap.has_file("gradlew")
    {
        names.push("gradle");
    }

    if snap.has_file("Cargo.toml") {
        names.push("rust");
    }

    if snap.has_file("lakefile.lean") || snap.has_file("lakefile.toml") {
        names.push("lean");
    }

    // Only genuine AI-tool marker directories are sufficient signal on their own.
    // Bare, generic names like `tmp`/`logs`/`chats`/`agents` at a project root are
    // NOT used here: any ordinary project can legitimately have a `logs/` dir (app
    // logging) or an `agents/` dir (e.g. hand-authored multi-agent source), and using
    // directory name alone as signal produced real false positives in production
    // scans (mmdio/.agents, ferroplan/plugins/chatman-ecosystem/{agents,logs}).
    // `.claude` is deliberately excluded too: it's also used by Claude Code itself
    // for legitimate project config, so its mere presence should not be treated as
    // "this project is AI-tool scratch space."
    if snap.has_dir(".agents") || snap.has_dir(".gemini") || snap.has_dir(".claude") {
        names.push("ai_project");
    }

    if snap.has_dir("tmp") && (snap.has_file("Cargo.toml") || snap.has_dir(".gemini")) {
        names.push("session_logs");
    }

    if snap.has_file("go.mod") {
        names.push("go");
    }

    if snap.has_file("mix.exs") {
        names.push("elixir");
    }

    if snap.has_file("rebar.config") || snap.has_file("erlang.mk") {
        names.push("erlang");
    }

    if snap.has_file("composer.json") {
        names.push("php");
    }

    if snap.has_file("Gemfile") {
        names.push("ruby");
    }

    if snap.has_file("Package.swift") {
        names.push("swift");
    }

    if snap.has_file("CMakeLists.txt") || snap.has_file("Makefile") {
        names.push("native");
    }

    if snap.has_file_ext("csproj") || snap.has_file_ext("fsproj") || snap.has_file_ext("sln") {
        names.push("dotnet");
    }

    // `.uproject`/`.uplugin` mark a game project or plugin root, where
    // `Binaries`/`Intermediate`/`Saved` are direct siblings. An engine
    // checkout has no marker *file* of its own at the `Engine/` level, but
    // its `Source`+`Shaders`+`Build` combination is a distinctive enough
    // fingerprint of Epic's own directory layout (this fires on the
    // `Engine/` directory itself, where `Binaries`/`Intermediate` are
    // siblings of `Source`, rather than on the repo root above it).
    if snap.has_file_ext("uproject")
        || snap.has_file_ext("uplugin")
        || (snap.has_dir("Source") && snap.has_dir("Shaders") && snap.has_dir("Build"))
    {
        names.push("unreal");
    }

    if names.is_empty() {
        None
    } else {
        Some(ProjectKind { names })
    }
}

/// Identifies cleanup candidates for a given project from a directory snapshot.
///
/// This function is pure: it reads no filesystem state. The integration layer
/// provides the `DirSnapshot` from `std::fs::read_dir`.
///
/// # Examples
///
/// ```
/// use osx_clnr::domain::artifact::{
///     artifact_candidates_from_snapshot, DirSnapshot, EntrySnapshot, EntryKind,
///     ProjectKind, ArgsSnapshot,
/// };
/// use std::path::{Path, PathBuf};
///
/// let root = Path::new("/project");
/// let project = ProjectKind { names: vec!["rust"] };
/// let args = ArgsSnapshot { deps: true, aggressive: true, verbose: false, tool_roots: false, ignore_recent_hours: 1, all_filesystems: false };
///
/// // Positive case: "target" dir in snapshot → candidate.
/// let snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new("/project/target".into(), "target".into(), None, EntryKind::Dir),
///     ],
/// };
/// let candidates = artifact_candidates_from_snapshot(root, &project, &args, &snap);
/// assert!(!candidates.is_empty());
/// assert!(candidates.iter().any(|c| c.path.ends_with("target")));
///
/// // Negative case: empty snapshot → no candidates.
/// let empty = DirSnapshot::default();
/// let none = artifact_candidates_from_snapshot(root, &project, &args, &empty);
/// assert!(none.is_empty());
///
/// // Positive case: unreal project → Intermediate/DerivedDataCache/Saved always,
/// // Binaries only under `--aggressive` (it's a build output, like dist/build elsewhere).
/// let unreal_project = ProjectKind { names: vec!["unreal"] };
/// let unreal_snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new(PathBuf::from("/project/Intermediate"), "Intermediate".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/project/DerivedDataCache"), "DerivedDataCache".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/project/Saved"), "Saved".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/project/Binaries"), "Binaries".into(), None, EntryKind::Dir),
///         EntrySnapshot::new(PathBuf::from("/project/Source"), "Source".into(), None, EntryKind::Dir),
///     ],
/// };
/// let unreal_candidates = artifact_candidates_from_snapshot(root, &unreal_project, &args, &unreal_snap);
/// assert!(unreal_candidates.iter().any(|c| c.path.ends_with("Intermediate")));
/// assert!(unreal_candidates.iter().any(|c| c.path.ends_with("DerivedDataCache")));
/// assert!(unreal_candidates.iter().any(|c| c.path.ends_with("Saved")));
/// assert!(unreal_candidates.iter().any(|c| c.path.ends_with("Binaries")));
///
/// // Refusal case: Source is never nominated, aggressive or not.
/// assert!(!unreal_candidates.iter().any(|c| c.path.ends_with("Source")));
///
/// let mild_args = ArgsSnapshot { deps: true, aggressive: false, verbose: false, tool_roots: false, ignore_recent_hours: 1, all_filesystems: false };
/// let mild_candidates = artifact_candidates_from_snapshot(root, &unreal_project, &mild_args, &unreal_snap);
/// assert!(!mild_candidates.iter().any(|c| c.path.ends_with("Binaries")));
///
/// // Positive case: Lean4/lake project → `.lake` is a candidate, always (no
/// // --deps gate needed, matching rust's "whole cache dir" treatment).
/// let lean_project = ProjectKind { names: vec!["lean"] };
/// let lean_snap = DirSnapshot {
///     children: vec![
///         EntrySnapshot::new(PathBuf::from("/project/.lake"), ".lake".into(), None, EntryKind::Dir),
///     ],
/// };
/// let lean_candidates = artifact_candidates_from_snapshot(root, &lean_project, &args, &lean_snap);
/// assert!(lean_candidates.iter().any(|c| c.path.ends_with(".lake")));
///
/// // Negative case: no .lake dir present → no candidate, even for a lean project.
/// let lean_empty = DirSnapshot::default();
/// let lean_none = artifact_candidates_from_snapshot(root, &lean_project, &args, &lean_empty);
/// assert!(lean_none.is_empty());
/// ```
pub fn artifact_candidates_from_snapshot(
    root: &Path,
    project: &ProjectKind,
    args: &ArgsSnapshot,
    snap: &DirSnapshot,
) -> Vec<Candidate> {
    let mut out = Vec::new();

    for name in &project.names {
        match *name {
            "node" => {
                add_dir(&mut out, root, ".turbo", "node turbo cache", snap);
                add_dir(&mut out, root, ".parcel-cache", "node parcel cache", snap);
                add_dir(&mut out, root, ".vite", "node vite cache", snap);
                add_dir(&mut out, root, "coverage", "node coverage", snap);
                add_file(&mut out, root, ".eslintcache", "eslint cache", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "dist", "node dist output", snap);
                    add_dir(&mut out, root, "build", "node build output", snap);
                }

                if args.deps {
                    add_dir(&mut out, root, "node_modules", "node dependencies", snap);
                }
            }

            "next" => {
                add_dir(&mut out, root, ".next", "next build output", snap);
                add_dir(&mut out, root, "out", "next static export", snap);
            }

            "nuxt" => {
                add_dir(&mut out, root, ".nuxt", "nuxt build cache", snap);
                add_dir(&mut out, root, ".output", "nuxt output", snap);
                add_dir(&mut out, root, "dist", "nuxt dist output", snap);
            }

            "python" => {
                add_dir(&mut out, root, ".pytest_cache", "python pytest cache", snap);
                add_dir(&mut out, root, ".mypy_cache", "python mypy cache", snap);
                add_dir(&mut out, root, ".ruff_cache", "python ruff cache", snap);
                add_dir(&mut out, root, ".tox", "python tox", snap);
                add_dir(&mut out, root, ".nox", "python nox", snap);
                add_dir(&mut out, root, "htmlcov", "python coverage html", snap);
                add_file(&mut out, root, ".coverage", "python coverage db", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "build", "python build output", snap);
                    add_dir(&mut out, root, "dist", "python dist output", snap);
                }

                if args.deps {
                    add_dir(&mut out, root, ".venv", "python virtualenv", snap);
                    add_dir(&mut out, root, "venv", "python virtualenv", snap);
                    add_dir(&mut out, root, "env", "python virtualenv", snap);
                }

                for e in snap.dirs_with_suffix(".egg-info") {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: "python egg-info".to_string(),
                    });
                }
            }

            "maven" => {
                add_dir(&mut out, root, "target", "maven target", snap);
            }

            "gradle" => {
                add_dir(&mut out, root, "build", "gradle build output", snap);
                add_dir(&mut out, root, ".gradle", "gradle cache", snap);
            }

            "lean" => {
                // Lean4/lake build output. Rebuildable via `lake build` given the
                // `lakefile.lean`/`lakefile.toml` + `lake-manifest.json` that gate
                // this detector; `.lake` holds both the build cache and fetched
                // dependency sources, mirroring `rust target`'s "whole cache dir,
                // no --deps gate" treatment since lake has no separate deps-only
                // subdirectory to split out.
                add_dir(&mut out, root, ".lake", "lean lake build", snap);
            }

            "rust" => {
                add_dir(&mut out, root, "target", "rust target", snap);
                for e in snap.dirs_with_prefix("target_") {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: format!("rust target ({})", e.file_name),
                    });
                }
                // Same-checkout fan-out lane leases (CARGO_TARGET_DIR
                // convention). Covered as whole roots: the barrier/leaf rules
                // keep the walker from descending, so an inner `target/` is
                // reclaimed by containment, not by its own nomination.
                for e in snap.children.iter().filter(|e| {
                    e.is_dir()
                        && (is_rust_fanout_target_name(&e.file_name)
                            || is_extended_cargo_target_name(&e.file_name))
                }) {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: "rust lane target root (fan-out lease)".to_string(),
                    });
                }
            }

            "go" => {
                add_file(&mut out, root, "coverage.out", "go coverage", snap);
                add_file(&mut out, root, "cover.out", "go coverage", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "bin", "go local bin", snap);
                    add_dir(&mut out, root, "dist", "go dist output", snap);
                }
            }

            "elixir" => {
                add_dir(&mut out, root, "_build", "elixir build", snap);
                add_dir(&mut out, root, ".elixir_ls", "elixir ls cache", snap);
                // Same-checkout fan-out lane leases (MIX_BUILD_ROOT
                // convention). Whole-root nomination: the barrier/leaf rules
                // stop the walker descending, so an inner `_build/` inside a
                // lane root is reclaimed by containment.
                for e in snap.dirs_with_prefix("_build-lane") {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: "elixir lane build root (fan-out lease)".to_string(),
                    });
                }

                if args.deps {
                    add_dir(&mut out, root, "deps", "elixir dependencies", snap);
                }
            }

            "erlang" => {
                add_dir(&mut out, root, "_build", "erlang build", snap);
                for e in snap.dirs_with_prefix("_build-lane") {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: "erlang lane build root (fan-out lease)".to_string(),
                    });
                }
                add_dir(&mut out, root, "ebin", "erlang beam output", snap);
                add_file(&mut out, root, "erl_crash.dump", "erlang crash dump", snap);

                if args.deps {
                    add_dir(&mut out, root, "deps", "erlang dependencies", snap);
                }
            }

            "php" => {
                add_dir(&mut out, root, "var/cache", "php cache", snap);
                add_dir(&mut out, root, "cache", "php cache", snap);

                if args.deps {
                    add_dir(&mut out, root, "vendor", "php composer vendor", snap);
                }
            }

            "ruby" => {
                add_dir(&mut out, root, ".bundle", "ruby bundle cache", snap);
                add_dir(&mut out, root, "coverage", "ruby coverage", snap);

                if args.deps {
                    add_dir(&mut out, root, "vendor/bundle", "ruby bundled gems", snap);
                }
            }

            "swift" => {
                add_dir(&mut out, root, ".build", "swift package build", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "build", "swift build output", snap);
                }
            }

            "native" => {
                add_dir(&mut out, root, "CMakeFiles", "cmake files", snap);
                add_file(&mut out, root, "CMakeCache.txt", "cmake cache", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "build", "native build dir", snap);
                    for e in snap.dirs_with_prefix("cmake-build-") {
                        out.push(Candidate {
                            path: e.path.clone(),
                            reason: "cmake build dir".to_string(),
                        });
                    }
                }
            }

            "ai_project" => {
                // Only truly tool-internal paths are nominated here. Bare, generic
                // root dirs (`agents`, `logs`, `tmp`, `chats`) are deliberately NOT
                // nominated — they are too generic (any project can have a `logs/`
                // or `agents/` dir holding real authored/log content) and directory
                // name alone is not sufficient signal. See the false positives this
                // caused in production scans (mmdio/.agents,
                // ferroplan/plugins/chatman-ecosystem/{agents,logs}).
                add_dir(&mut out, root, ".agents", "ai agents dir", snap);
                add_dir(&mut out, root, ".gemini/tmp", "gemini temp artifacts", snap);
                add_dir(&mut out, root, ".claude/tmp", "claude temp artifacts", snap);
            }

            "session_logs" if snap.has_dir("tmp") => {
                // This specifically targets massive session files seen in lsp-max and .gemini
                for e in snap.files_with_ext("jsonl") {
                    out.push(Candidate {
                        path: e.path.clone(),
                        reason: "massive ai session logs".to_string(),
                    });
                }
                // Also check for logs in tmp/
                let tmp_path = root.join("tmp");
                out.push(Candidate {
                    path: tmp_path,
                    reason: "temporary session logs".to_string(),
                });
            }

            "dotnet" => {
                add_dir(&mut out, root, "bin", "dotnet bin", snap);
                add_dir(&mut out, root, "obj", "dotnet obj", snap);
            }

            "unreal" => {
                add_dir(&mut out, root, "Intermediate", "unreal intermediate build cache", snap);
                add_dir(
                    &mut out,
                    root,
                    "DerivedDataCache",
                    "unreal shader derived data cache",
                    snap,
                );
                add_dir(&mut out, root, "Saved", "unreal saved logs/config", snap);

                if args.aggressive {
                    add_dir(&mut out, root, "Binaries", "unreal compiled binaries", snap);
                }
            }

            _ => {}
        }
    }

    // ── r7 disk-scan-derived classes (domain::disk_scan) ────────────────────
    // Repo-root erlang crash dump (any project kind — erlmcp-style roots
    // accumulate them outside `_build/`).
    if let Some(c) = crate::domain::disk_scan::erl_crash_dump_candidate(root, snap) {
        out.push(c);
    }
    // iOS build + Pods behind a Podfile.lock (witnessed: zoela, 6.8 GB).
    out.extend(crate::domain::disk_scan::ios_build_pods_candidates(root, snap));

    // Project detection legitimately fires inside unpacked package stores and
    // app bundles; a sub-path nomination there corrupts the store instead of
    // reclaiming a rebuildable cache. See `is_inside_package_store`.
    out.retain(|c| !is_inside_package_store(&c.path));
    out
}

// ── Private pure helpers ───────────────────────────────────────────────────────

fn add_dir(out: &mut Vec<Candidate>, root: &Path, rel: &str, reason: &str, snap: &DirSnapshot) {
    // For nested paths like "var/cache" we check the first component against
    // the snapshot and construct the full path without touching the filesystem.
    let first = rel.split('/').next().unwrap_or(rel);
    if snap.has_dir(first) {
        out.push(Candidate { path: root.join(rel), reason: reason.to_string() });
    }
}

fn add_file(out: &mut Vec<Candidate>, root: &Path, rel: &str, reason: &str, snap: &DirSnapshot) {
    if snap.has_file(rel) {
        out.push(Candidate { path: root.join(rel), reason: reason.to_string() });
    }
}

#[cfg(test)]
mod ai_project_false_positive_tests {
    use std::path::PathBuf;

    use super::*;

    /// Negative case (regression for the false-positive bug): a plain Rust
    /// project with a root-level `logs/` dir and no genuine AI-tool markers
    /// (`.agents`, `.gemini`, `.claude`) must NOT be classified `ai_project`
    /// and must NOT produce "ai tool logs" / "ai agents dir" candidates.
    /// Mirrors real false positives seen on
    /// `/Users/<user>/ferroplan/plugins/chatman-ecosystem/{agents,logs}` and
    /// `/Users/<user>/mmdio/.agents` (that one *does* have `.agents`, see the
    /// positive test below — the point is bare `logs`/`agents` alone must not
    /// trigger it).
    #[test]
    fn bare_logs_and_agents_dirs_are_not_flagged_as_ai_project() {
        let root = Path::new("/project");
        let snap = DirSnapshot {
            children: vec![
                EntrySnapshot::new(
                    PathBuf::from("/project/Cargo.toml"),
                    "Cargo.toml".into(),
                    None,
                    EntryKind::File,
                ),
                EntrySnapshot::new(
                    PathBuf::from("/project/logs"),
                    "logs".into(),
                    None,
                    EntryKind::Dir,
                ),
                EntrySnapshot::new(
                    PathBuf::from("/project/agents"),
                    "agents".into(),
                    None,
                    EntryKind::Dir,
                ),
            ],
        };

        let project = detect_project_from_snapshot(&snap).expect("Cargo.toml detected as rust");
        assert!(
            !project.names.contains(&"ai_project"),
            "bare logs/agents dirs must not classify project as ai_project: {:?}",
            project.names
        );

        let args = ArgsSnapshot {
            deps: true,
            aggressive: true,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 1,
            all_filesystems: false,
        };
        let candidates = artifact_candidates_from_snapshot(root, &project, &args, &snap);
        assert!(
            !candidates.iter().any(|c| c.reason == "ai tool logs"),
            "must not nominate bare logs dir: {:?}",
            candidates
        );
        assert!(
            !candidates.iter().any(|c| c.reason == "ai agents dir"
                && c.path.ends_with("agents")
                && !c.path.ends_with(".agents")),
            "must not nominate bare agents dir: {:?}",
            candidates
        );
    }

    /// Positive case: genuine AI-tool markers (`.agents`, `.claude/tmp`) still
    /// get detected and nominated — the fix narrows false positives without
    /// regressing real detection.
    #[test]
    fn genuine_ai_tool_markers_are_still_detected_and_nominated() {
        let root = Path::new("/project");
        let snap = DirSnapshot {
            children: vec![
                EntrySnapshot::new(
                    PathBuf::from("/project/.agents"),
                    ".agents".into(),
                    None,
                    EntryKind::Dir,
                ),
                EntrySnapshot::new(
                    PathBuf::from("/project/.claude"),
                    ".claude".into(),
                    None,
                    EntryKind::Dir,
                ),
            ],
        };

        let project = detect_project_from_snapshot(&snap).expect("ai markers detected");
        assert!(project.names.contains(&"ai_project"));

        let args = ArgsSnapshot {
            deps: true,
            aggressive: true,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 1,
            all_filesystems: false,
        };
        let candidates = artifact_candidates_from_snapshot(root, &project, &args, &snap);
        assert!(
            candidates.iter().any(|c| c.path.ends_with(".agents") && c.reason == "ai agents dir"),
            "genuine .agents dir must still be nominated: {:?}",
            candidates
        );
        assert!(
            candidates.iter().any(|c| c.path.ends_with(".claude/tmp")),
            "claude tmp marker path must still be nominated: {:?}",
            candidates
        );
    }
}

#[cfg(test)]
mod lane_build_root_tests {
    use super::*;

    fn args(aggressive: bool) -> ArgsSnapshot {
        ArgsSnapshot {
            deps: true,
            aggressive,
            verbose: false,
            tool_roots: false,
            ignore_recent_hours: 1,
            all_filesystems: false,
        }
    }

    /// Positive: `_build-lane*` (MIX_BUILD_ROOT convention) is recognized as a
    /// lane lease and as a traversal barrier / artifact leaf.
    #[test]
    fn elixir_lane_build_root_matches() {
        assert!(is_lane_build_root_name("_build-laneW984dj"));
        assert!(is_artifact_leaf_name("_build-laneW984dj"));
        assert!(is_traversal_barrier_name("_build-laneW984dj"));
    }

    /// Positive: `target-lane*` (CARGO_TARGET_DIR convention) is recognized.
    #[test]
    fn rust_lane_target_root_matches() {
        assert!(is_lane_build_root_name("target-laneW622"));
        assert!(is_artifact_leaf_name("target-laneW622"));
        assert!(is_traversal_barrier_name("target-laneW622"));
    }

    /// Negative: plain, lane-unqualified `_build` / `target` keep their
    /// existing rules — the lane prefix must be present. `_build` stays a
    /// leaf/barrier through its own exact-name rule, but is NOT a lane lease.
    #[test]
    fn plain_build_and_target_are_not_lane_roots() {
        assert!(!is_lane_build_root_name("_build"));
        assert!(!is_lane_build_root_name("target"));
        assert!(!is_lane_build_root_name("target_wasm32"));
        assert!(is_lane_build_root_name("_build-laneboogus")); // any suffix after the prefix matches
        assert!(!is_lane_build_root_name("build-laneX"));
        assert!(!is_lane_build_root_name("_build_laneX"));
        assert!(!is_lane_build_root_name("target-m10"));
        assert!(is_rust_fanout_target_name("target-m10"));
        assert!(is_extended_cargo_target_name("doctor-target"));
        assert!(is_artifact_leaf_name("target-m10"));
        assert!(is_artifact_leaf_name("_t-fix"));
    }

    /// An elixir project root with a `_build-laneW984dj` sibling dir gets the
    /// whole lane root nominated as a single wholesale candidate; the plain
    /// `_build` rule still fires alongside it. Inner content is covered by
    /// containment (the root is a traversal barrier, so the walker never
    /// descends into it and never needs inner nominations).
    #[test]
    fn elixir_project_nominates_lane_build_root_wholesale() {
        let root = Path::new("/project");
        let snap = DirSnapshot {
            children: vec![
                EntrySnapshot::new(
                    PathBuf::from("/project/mix.exs"),
                    "mix.exs".into(),
                    Some("exs".into()),
                    EntryKind::File,
                ),
                EntrySnapshot::new("/project/_build".into(), "_build".into(), None, EntryKind::Dir),
                EntrySnapshot::new(
                    "/project/_build-laneW984dj".into(),
                    "_build-laneW984dj".into(),
                    None,
                    EntryKind::Dir,
                ),
            ],
        };
        let project = detect_project_from_snapshot(&snap).expect("mix.exs detected as elixir");
        let candidates = artifact_candidates_from_snapshot(root, &project, &args(false), &snap);

        let lane = candidates
            .iter()
            .find(|c| c.path.as_path() == Path::new("/project/_build-laneW984dj"))
            .expect("lane build root must be nominated");
        assert_eq!(lane.reason, "elixir lane build root (fan-out lease)");
        assert!(candidates.iter().any(|c| c.path.as_path() == Path::new("/project/_build")));
    }

    /// A rust project root with `target-laneW622` gets the wholesale lane
    /// candidate alongside the plain `target` rule.
    #[test]
    fn rust_project_nominates_lane_target_root_wholesale() {
        let root = Path::new("/project");
        let snap = DirSnapshot {
            children: vec![
                EntrySnapshot::new(
                    PathBuf::from("/project/Cargo.toml"),
                    "Cargo.toml".into(),
                    Some("toml".into()),
                    EntryKind::File,
                ),
                EntrySnapshot::new("/project/target".into(), "target".into(), None, EntryKind::Dir),
                EntrySnapshot::new(
                    "/project/target-laneW622".into(),
                    "target-laneW622".into(),
                    None,
                    EntryKind::Dir,
                ),
            ],
        };
        let project = detect_project_from_snapshot(&snap).expect("Cargo.toml detected as rust");
        let candidates = artifact_candidates_from_snapshot(root, &project, &args(false), &snap);

        let lane = candidates
            .iter()
            .find(|c| c.path.as_path() == Path::new("/project/target-laneW622"))
            .expect("lane target root must be nominated");
        assert_eq!(lane.reason, "rust lane target root (fan-out lease)");
        assert!(candidates.iter().any(|c| c.path.as_path() == Path::new("/project/target")));
    }

    /// Alternate Cargo target spellings are nominated as the same lease.
    #[test]
    fn rust_project_nominates_alternate_cargo_target_dirs() {
        let root = Path::new("/project");
        let snap = DirSnapshot {
            children: vec![
                EntrySnapshot::new(
                    PathBuf::from("/project/Cargo.toml"),
                    "Cargo.toml".into(),
                    Some("toml".into()),
                    EntryKind::File,
                ),
                EntrySnapshot::new(
                    "/project/target-m10".into(),
                    "target-m10".into(),
                    None,
                    EntryKind::Dir,
                ),
                EntrySnapshot::new(
                    "/project/doctor-target".into(),
                    "doctor-target".into(),
                    None,
                    EntryKind::Dir,
                ),
                EntrySnapshot::new("/project/_t-fix".into(), "_t-fix".into(), None, EntryKind::Dir),
                EntrySnapshot::new("/project/src".into(), "src".into(), None, EntryKind::Dir),
            ],
        };
        let project = detect_project_from_snapshot(&snap).expect("Cargo.toml detected as rust");
        let candidates = artifact_candidates_from_snapshot(root, &project, &args(false), &snap);
        for name in ["target-m10", "doctor-target", "_t-fix"] {
            let item = candidates
                .iter()
                .find(|c| c.path.file_name().and_then(|n| n.to_str()) == Some(name))
                .unwrap_or_else(|| panic!("{name} must be nominated"));
            assert_eq!(item.reason, "rust lane target root (fan-out lease)");
        }
        assert!(candidates
            .iter()
            .all(|c| c.path.file_name().and_then(|n| n.to_str()) != Some("src")));
    }

    /// The ruleset revision was bumped to 9 when cargo build dirs under the
    /// recognised temp roots became content-recognised candidates, so an
    /// r8 scan cache cannot hide them.
    #[test]
    fn classifier_revision_is_9() {
        assert_eq!(CLASSIFIER_REVISION, 9);
        assert!(scan_cache_revision_prefix().starts_with("scan-r9-"));
    }
}
