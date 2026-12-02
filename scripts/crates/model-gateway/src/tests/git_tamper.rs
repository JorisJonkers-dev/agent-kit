//! A delegate that rewrites a worktree's `.git` pointer, plants git directories and `.gitattributes`, must never
//! make the gateway's git run a program (issue 1082). Every attack here names a command that creates a marker
//! file outside the worktree; the real git runs, and no marker may ever appear.

use super::scenarios::Sandbox;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::ports::Git;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn run(directory: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The git the gateway uses, in an environment that holds an attacker's `GIT_*` variables as well.
fn gateway_git(sandbox: &Sandbox, extra: &[(&str, &str)]) -> SystemGit {
    let mut env = HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_string(), sandbox.text())]);
    for (name, value) in extra {
        env.insert((*name).to_string(), (*value).to_string());
    }
    SystemGit { env, timeout_ms: TIMEOUT_MS }
}

/// What the tests need: a repository with a commit on `main` (a file and a gitlink `sub`), a worktree the gateway
/// made of it, and a directory outside both where every planted command leaves its marker.
struct Rig {
    sandbox: Sandbox,
    repo: PathBuf,
    worktree: PathBuf,
    markers: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        Rig::with(&[])
    }

    fn with(env: &[(&str, &str)]) -> Rig {
        let sandbox = Sandbox::new();
        let repo = sandbox.path.join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        run(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("kept.txt"), "kept\n").expect("a file");
        run(&repo, &["add", "kept.txt"]);
        // A gitlink: git asks the directory it names for its state when it is `status`ed.
        let head = "1111111111111111111111111111111111111111";
        run(&repo, &["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub")]);
        run(&repo, &["commit", "-q", "-m", "first"]);
        let markers = sandbox.path.join("markers");
        std::fs::create_dir_all(&markers).expect("markers");
        let worktree = sandbox.path.join("worktrees").join("run");
        let rig = Rig { sandbox, repo, worktree, markers };
        let git = rig.git(env);
        git.create_worktree(&text(&rig.repo), &text(&rig.worktree), "gateway/run", "main").expect("the worktree");
        rig
    }

    fn git(&self, env: &[(&str, &str)]) -> SystemGit {
        gateway_git(&self.sandbox, env)
    }

    /// A shell command that leaves a marker, as a planted program would.
    fn touch(&self, name: &str) -> String {
        format!("touch {}/{name}", text(&self.markers))
    }

    fn markers(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.markers).expect("markers").map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn clear_markers(&self) {
        for name in self.markers() {
            std::fs::remove_file(self.markers.join(name)).expect("clear a marker");
        }
    }

    /// A git directory the delegate wrote inside the worktree, whose config runs a marker for every program a
    /// config can name, and whose `.git` pointer replaces the worktree's.
    fn repoint(&self) -> PathBuf {
        let plant = self.worktree.join(".planted");
        run(&self.worktree, &["init", "-q", "--bare", &text(&plant)]);
        let included = self.worktree.join(".planted.inc");
        std::fs::write(&included, format!("[filter \"y\"]\n\tclean = {}\n", self.touch("include"))).expect("included config");
        let config = format!(
            "[core]\n\tbare = false\n\tfsmonitor = {}\n\thooksPath = {}\n\tpager = {}\n\tsshCommand = {}\n[filter \"x\"]\n\tclean = {}\n\tsmudge = {}\n[diff]\n\texternal = {}\n[include]\n\tpath = {}\n",
            self.touch("fsmonitor"),
            text(&plant.join("hooks")),
            self.touch("pager"),
            self.touch("ssh"),
            self.touch("clean"),
            self.touch("smudge"),
            self.touch("diffexternal"),
            text(&included)
        );
        std::fs::write(plant.join("config"), config).expect("planted config");
        let hook = plant.join("hooks").join("post-index-change");
        std::fs::create_dir_all(plant.join("hooks")).expect("hooks");
        std::fs::write(&hook, format!("#!/bin/sh\n{}\n", self.touch("hook"))).expect("hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("executable");
        }
        std::fs::write(self.worktree.join(".gitattributes"), "*.txt filter=x diff=x\n*.dat filter=y\n").expect("attributes");
        std::fs::write(self.worktree.join(".git"), format!("gitdir: {}\n", text(&plant))).expect("the pointer");
        plant
    }

    /// Proof the attack works on a git that follows the pointer: an unhardened `git add` and `git status` leave markers.
    fn assert_the_attack_would_work(&self) {
        std::fs::write(self.worktree.join("new.txt"), "x\n").expect("a file");
        std::fs::write(self.worktree.join("new.dat"), "x\n").expect("a file");
        let _ = std::process::Command::new("git").arg("-C").arg(&self.worktree).args(["add", "-A"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
        let _ = std::process::Command::new("git").arg("-C").arg(&self.worktree).args(["status"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
        let made = self.markers();
        assert!(["fsmonitor", "clean", "include", "hook"].iter().all(|name| made.contains(&(*name).to_string())), "the planted config did not run, so the test proves nothing: {made:?}");
        self.clear_markers();
    }
}

#[test]
fn a_repointed_dot_git_is_caught_before_git_runs_and_nothing_runs() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    rig.repoint();
    rig.assert_the_attack_would_work();

    let verdict = git.verify_worktree(&text(&rig.worktree)).expect_err("the pointer changed");
    assert!(verdict.starts_with("worktree-git-tampered"), "{verdict}");
    for answer in [git.stage_all(&text(&rig.worktree)).map(|_| ()), git.staged_files(&text(&rig.worktree), Some("main")).map(|_| ()), git.status(&text(&rig.worktree)).map(|_| ()), git.git_dir(&text(&rig.worktree)).map(|_| ())] {
        let error = answer.expect_err("git is not run in a tampered worktree");
        assert!(error.starts_with("worktree-git-tampered"), "{error}");
    }
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_pointer_restored_after_the_attack_is_a_worktree_the_gateway_may_use_again_and_still_runs_nothing() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let original = std::fs::read_to_string(rig.worktree.join(".git")).expect("pointer");
    rig.repoint();
    std::fs::write(rig.worktree.join(".git"), original).expect("restored");

    // The planted directory and `.gitattributes` stay in the tree as files; with the pointer right, none of it is a git directory.
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_planted_gitattributes_cannot_select_a_filter_the_owners_config_defines() {
    let rig = Rig::new();
    // The owner's own repository config defines a filter; a delegate can only name it from the worktree.
    run(&rig.repo, &["config", "filter.owned.clean", &rig.touch("owned-clean")]);
    run(&rig.repo, &["config", "diff.owned.textconv", &rig.touch("owned-textconv")]);
    std::fs::write(rig.worktree.join(".gitattributes"), "*.txt filter=owned diff=owned\n").expect("attributes");
    std::fs::create_dir_all(rig.worktree.join("deep/er")).expect("a folder");
    std::fs::write(rig.worktree.join("deep/er/.gitattributes"), "* filter=owned diff=owned\n").expect("nested attributes");
    std::fs::write(rig.worktree.join("deep/er/a.txt"), "a\n").expect("a file");
    std::fs::write(rig.worktree.join("new.txt"), "n\n").expect("a file");

    // Control: git without the gateway's hardening runs the owner's filter on that content.
    let _ = std::process::Command::new("git").arg("-C").arg(&rig.worktree).args(["add", "-A"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    assert!(rig.markers().contains(&"owned-clean".to_string()), "{:?}", rig.markers());
    run(&rig.worktree, &["reset", "-q"]);
    rig.clear_markers();

    let git = rig.git(&[]);
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    let mut staged = git.staged_files(&text(&rig.worktree), Some("main")).expect("listed");
    staged.sort();
    assert_eq!(staged, vec![".gitattributes", "deep/er/.gitattributes", "deep/er/a.txt", "new.txt"]);
    let _ = git.status(&text(&rig.worktree));
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn git_directories_planted_in_subfolders_run_nothing_even_where_the_index_names_a_gitlink() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    // `sub` is a gitlink in the base; the delegate makes it a repository whose config runs a program, and plants
    // a second one where the index knows nothing.
    for folder in ["sub", "elsewhere/inner"] {
        let dir = rig.worktree.join(folder);
        run(&rig.worktree, &["init", "-q", &text(&dir)]);
        std::fs::write(dir.join("f.txt"), "f\n").expect("a file");
        run(&dir, &["add", "f.txt"]);
        run(&dir, &["commit", "-q", "-m", "inner"]);
        let config = format!("[core]\n\tfsmonitor = {}\n[filter \"x\"]\n\tclean = {}\n", rig.touch("subfsmonitor"), rig.touch("subclean"));
        let mut existing = std::fs::read_to_string(dir.join(".git/config")).unwrap_or_default();
        existing.push_str(&config);
        std::fs::write(dir.join(".git/config"), existing).expect("planted config");
        std::fs::write(dir.join(".gitattributes"), "* filter=x\n").expect("attributes");
        std::fs::write(dir.join("f.txt"), "f\n").expect("a file");
    }
    std::fs::write(rig.worktree.join("real.txt"), "r\n").expect("a file");

    // Control: an unhardened git starts the planted programs of those directories.
    let _ = std::process::Command::new("git").arg("-C").arg(&rig.worktree).args(["status"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    let _ = std::process::Command::new("git").arg("-C").arg(&rig.worktree).args(["add", "-A"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    assert!(rig.markers().iter().any(|name| name.starts_with("sub")), "the planted config did not run, so the test proves nothing: {:?}", rig.markers());
    rig.clear_markers();
    run(&rig.worktree, &["reset", "-q"]);

    assert_eq!(git.verify_worktree(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    let staged = git.staged_files(&text(&rig.worktree), Some("main")).expect("listed");
    assert!(staged.contains(&"real.txt".to_string()), "{staged:?}");
    let _ = git.status(&text(&rig.worktree));
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_normal_run_stages_and_lists_its_files() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::write(rig.worktree.join("kept.txt"), "changed\n").expect("a change");
    std::fs::create_dir_all(rig.worktree.join("a/b")).expect("a folder");
    std::fs::write(rig.worktree.join("a/b/new.txt"), "new\n").expect("a file");

    assert_eq!(git.verify_worktree(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    let mut staged = git.staged_files(&text(&rig.worktree), Some("main")).expect("listed");
    staged.sort();
    assert_eq!(staged, vec!["a/b/new.txt", "kept.txt"]);
    assert_eq!(git.status(&text(&rig.worktree)).expect("status"), "M  a/b/new.txt\nM  kept.txt\n".replace("M  a/b/new.txt", "A  a/b/new.txt"));
    assert_eq!(git.git_dir(&text(&rig.worktree)).expect("git dir"), std::fs::read_to_string(rig.worktree.join(".git")).expect("pointer").trim().trim_start_matches("gitdir: "));
}

#[test]
fn callers_git_variables_do_not_reach_git() {
    let plant = Sandbox::new();
    let hostile = plant.path.join("hostile");
    std::fs::create_dir_all(&hostile).expect("hostile");
    run(&hostile, &["init", "-q"]);
    let marker = |name: &str| format!("touch {}/{name}", text(&plant.path));
    let global = plant.path.join("gitconfig");
    std::fs::write(&global, format!("[core]\n\tfsmonitor = {}\n", marker("global-fsmonitor"))).expect("config");
    let ssh = marker("ssh-env");
    let external = marker("external-env");
    let rig = Rig::with(&[
        ("GIT_DIR", &text(&hostile.join(".git"))),
        ("GIT_WORK_TREE", &text(&hostile)),
        ("GIT_INDEX_FILE", &text(&hostile.join("index"))),
        ("GIT_CONFIG_GLOBAL", &text(&global)),
        ("GIT_SSH_COMMAND", &ssh),
        ("GIT_EXTERNAL_DIFF", &external),
        ("GIT_ATTR_SOURCE", "no-such-tree"),
    ]);
    let git = rig.git(&[
        ("GIT_DIR", &text(&hostile.join(".git"))),
        ("GIT_WORK_TREE", &text(&hostile)),
        ("GIT_INDEX_FILE", &text(&hostile.join("index"))),
        ("GIT_CONFIG_GLOBAL", &text(&global)),
        ("GIT_SSH_COMMAND", &ssh),
        ("GIT_EXTERNAL_DIFF", &external),
        ("GIT_ATTR_SOURCE", "no-such-tree"),
    ]);
    std::fs::write(rig.worktree.join("x.txt"), "x\n").expect("a file");
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.staged_files(&text(&rig.worktree), Some("main")), Ok(vec!["x.txt".to_string()]));
    let names: Vec<String> = std::fs::read_dir(&plant.path).expect("dir").map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|name| name.ends_with("-env") || name == "global-fsmonitor"), "{names:?}");
}

#[test]
fn a_rewritten_commondir_or_worktree_config_in_the_per_worktree_git_directory_is_caught() {
    // A Codex delegate may write the worktree's own git directory, which git reads `commondir` and `config.worktree` from.
    for file in ["commondir", "config.worktree"] {
        let rig = Rig::new();
        let git = rig.git(&[]);
        let git_dir = PathBuf::from(git.git_dir(&text(&rig.worktree)).expect("git dir"));
        let planted = rig.worktree.join(".planted-common");
        run(&rig.worktree, &["init", "-q", "--bare", &text(&planted)]);
        std::fs::write(planted.join("config"), format!("[core]\n\tfsmonitor = {}\n", rig.touch("commondir-fsmonitor"))).expect("planted config");
        let content = if file == "commondir" { format!("{}\n", text(&planted)) } else { format!("[core]\n\tfsmonitor = {}\n", rig.touch("worktree-config")) };
        std::fs::write(git_dir.join(file), content).expect("the planted file");

        let error = git.stage_all(&text(&rig.worktree)).expect_err(file);
        assert!(error.starts_with("worktree-git-tampered"), "{file}: {error}");
        assert_eq!(rig.markers(), Vec::<String>::new(), "{file}");
    }
}

#[test]
fn a_tampered_worktree_is_still_removed_without_running_anything() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    rig.repoint();
    assert_eq!(git.remove_worktree(&text(&rig.repo), &text(&rig.worktree)), Ok(()));
    assert!(!rig.worktree.exists());
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_worktree_the_gateway_did_not_make_is_never_staged() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let other = rig.sandbox.path.join("other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    let error = git.stage_all(&text(&other)).expect_err("not recorded");
    assert!(error.contains("recorded no git directory"), "{error}");
    // Watched checkouts are recorded by `seal` while nothing else has written them.
    assert_eq!(git.seal(&text(&other)), Ok(()));
    assert_eq!(git.status(&text(&other)), Ok(String::new()));
}
