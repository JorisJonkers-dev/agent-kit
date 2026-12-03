//! A delegate that rewrites a worktree's `.git` pointer, plants git directories and `.gitattributes`, must never
//! make the gateway's git run a program (issue 1082). Every attack here names a command that creates a marker
//! file outside the worktree; the real git runs, and no marker may ever appear.

use super::scenarios::Sandbox;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::adapters::git_seal::{forget, record, Parts};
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
    assert_eq!(git.seal(&text(&rig.repo), &text(&other)), Ok(()));
    assert_eq!(git.status(&text(&other)), Ok(String::new()));
}

/// The worktree's own git directory, as the gateway names it to a delegate's sandbox.
fn real_git_dir(rig: &Rig, git: &SystemGit) -> PathBuf {
    PathBuf::from(git.git_dir(&text(&rig.worktree)).expect("git dir"))
}

/// A directory with a `git` that does what `before` says (a shell fragment, given the arguments) and then runs
/// the real git, and the PATH that finds it first.
fn wrapped_git(rig: &Rig, name: &str, before: &str) -> String {
    let real = std::process::Command::new("sh").args(["-c", "command -v git"]).output().expect("which git");
    let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
    let bin = rig.sandbox.path.join(name);
    std::fs::create_dir_all(&bin).expect("bin");
    let script = bin.join("git");
    std::fs::write(&script, format!("#!/bin/sh\n{before}\nexec {real} \"$@\"\n")).expect("wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("executable");
    }
    format!("{}:{}", text(&bin), std::env::var("PATH").unwrap_or_default())
}

fn with_path(rig: &Rig, path: &str) -> SystemGit {
    SystemGit { env: HashMap::from([("PATH".to_string(), path.to_string()), ("HOME".to_string(), rig.sandbox.text())]), timeout_ms: TIMEOUT_MS }
}

#[test]
fn an_attribute_filter_chosen_by_info_attributes_in_the_worktrees_git_directory_runs_nothing() {
    let rig = Rig::new();
    run(&rig.repo, &["config", "filter.owned.clean", &rig.touch("owned-clean")]);
    let git = rig.git(&[]);
    let admin = real_git_dir(&rig, &git);
    std::fs::create_dir_all(admin.join("info")).expect("info");
    std::fs::write(admin.join("info/attributes"), "* filter=owned diff=owned\n").expect("info attributes");
    std::fs::write(rig.worktree.join("new.txt"), "n\n").expect("a file");

    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.staged_files(&text(&rig.worktree), Some("main")), Ok(vec!["new.txt".to_string()]));
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_config_worktree_written_after_the_check_runs_nothing_and_is_caught() {
    let rig = Rig::new();
    run(&rig.repo, &["config", "extensions.worktreeConfig", "true"]);
    let git = rig.git(&[]);
    let admin = real_git_dir(&rig, &git);
    let planted = format!(
        "[core]\n\tattributesFile = {work}/attrs\n\tfsmonitor = {fsm}\n[filter \"x\"]\n\tclean = {clean}\n",
        work = text(&rig.worktree),
        fsm = rig.touch("race-fsmonitor"),
        clean = rig.touch("race-clean")
    );
    std::fs::write(rig.worktree.join("attrs"), "* filter=x\n").expect("attributes");
    std::fs::write(rig.worktree.join("new.txt"), "n\n").expect("a file");

    // Control: git run in the worktree by the book follows the real git directory's `config.worktree`.
    std::fs::write(admin.join("config.worktree"), &planted).expect("config.worktree");
    let _ = std::process::Command::new("git").arg("-C").arg(&rig.worktree).args(["add", "-A"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output();
    assert!(rig.markers().contains(&"race-clean".to_string()), "the planted config did not run, so the test proves nothing: {:?}", rig.markers());
    run(&rig.worktree, &["reset", "-q"]);
    std::fs::remove_file(admin.join("config.worktree")).expect("removed");
    rig.clear_markers();

    // The race: the file appears after the gateway's check and before its git reads anything.
    let path = wrapped_git(&rig, "race", &format!("case \"$*\" in *\"add -A\"*) printf '%s' '{}' > {}/config.worktree;; esac", planted.replace('\'', ""), text(&admin)));
    let racing = with_path(&rig, &path);
    racing.seal(&text(&rig.repo), &text(&rig.worktree)).expect("the record is kept");
    let error = racing.stage_all(&text(&rig.worktree)).expect_err("the change is noticed");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_delegate_that_moves_the_owners_main_changes_neither_the_base_nor_what_is_listed() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::write(rig.worktree.join("kept.txt"), "changed\n").expect("a change");
    // As a Codex delegate with write access to the refs would: commit on its branch, then move the owner's `main` onto it.
    run(&rig.worktree, &["add", "kept.txt"]);
    run(&rig.worktree, &["commit", "-q", "-m", "delegate"]);
    run(&rig.worktree, &["update-ref", "refs/heads/main", "HEAD"]);
    std::fs::write(rig.worktree.join("extra.txt"), "extra\n").expect("a second file");

    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    let mut staged = git.staged_files(&text(&rig.worktree), Some("main")).expect("listed");
    staged.sort();
    assert_eq!(staged, vec!["extra.txt", "kept.txt"]);
}

#[test]
fn a_delegate_that_commits_and_leaves_nothing_to_stage_is_still_listed() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::write(rig.worktree.join("committed.txt"), "c\n").expect("a file");
    run(&rig.worktree, &["add", "committed.txt"]);
    run(&rig.worktree, &["commit", "-q", "-m", "delegate"]);
    // The commit is reset out of the worktree's files, as a delegate hiding it would: the branch still carries it.
    std::fs::remove_file(rig.worktree.join("committed.txt")).expect("removed");

    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.staged_files(&text(&rig.worktree), Some("main")), Ok(vec!["committed.txt".to_string()]));
}

#[test]
fn a_branch_rewritten_off_the_base_is_tampering_and_a_deleted_one_too() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let tree = std::process::Command::new("git").arg("-C").arg(&rig.worktree).args(["write-tree"]).env("GIT_CONFIG_GLOBAL", "/dev/null").output().expect("tree");
    let tree = String::from_utf8_lossy(&tree.stdout).trim().to_string();
    let orphan = std::process::Command::new("git")
        .arg("-C")
        .arg(&rig.worktree)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "commit-tree", &tree, "-m", "unrelated"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("orphan");
    let orphan = String::from_utf8_lossy(&orphan.stdout).trim().to_string();
    run(&rig.worktree, &["update-ref", "refs/heads/gateway/run", &orphan]);

    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    let error = git.staged_files(&text(&rig.worktree), Some("main")).expect_err("history rewritten");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");

    run(&rig.worktree, &["update-ref", "-d", "refs/heads/gateway/run"]);
    let error = git.staged_files(&text(&rig.worktree), Some("main")).expect_err("branch gone");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");
}

#[test]
fn a_worktree_with_no_record_is_refused_by_every_call_that_reads_it() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let other = rig.sandbox.path.join("other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    let path = text(&other);
    for answer in [
        git.stage_all(&path).map(|()| String::new()),
        git.staged_files(&path, Some("main")).map(|_| String::new()),
        git.added_files(&path, "main").map(|_| String::new()),
        git.status(&path),
        git.verify_worktree(&path).map(|()| String::new()),
    ] {
        let error = answer.expect_err("no record");
        assert!(error.contains("worktree-git-unrecorded"), "{error}");
    }
    assert_eq!(rig.markers(), Vec::<String>::new());
}

#[test]
fn a_git_older_than_2_40_is_refused_before_a_worktree_is_made() {
    let rig = Rig::new();
    let old = wrapped_git(&rig, "old", "case \"$*\" in *--version*) echo 'git version 2.39.5'; exit 0;; esac");
    let git = with_path(&rig, &old);
    let target = rig.sandbox.path.join("worktrees").join("old");

    let error = git.create_worktree(&text(&rig.repo), &text(&target), "gateway/old", "main").expect_err("too old");
    assert!(error.starts_with("git-too-old"), "{error}");
    assert!(!target.exists());
    let branches = std::process::Command::new("git").arg("-C").arg(&rig.repo).args(["branch", "--list", "gateway/old"]).output().expect("branches");
    assert!(branches.stdout.is_empty(), "no branch is left behind");
    assert!(git.add_worktree(&text(&rig.repo), &text(&target)).expect_err("too old").starts_with("git-too-old"));
    let other = rig.sandbox.path.join("other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    assert!(git.seal(&text(&rig.repo), &text(&other)).expect_err("too old").starts_with("git-too-old"));

    let odd = wrapped_git(&rig, "odd", "case \"$*\" in *--version*) echo 'not a version'; exit 0;; esac");
    assert!(with_path(&rig, &odd).seal(&text(&rig.repo), &text(&other)).expect_err("unreadable").starts_with("git-too-old"));
}

#[test]
fn every_git_call_carries_the_protocol_submodule_and_attribute_settings() {
    let rig = Rig::new();
    let dump = rig.sandbox.path.join("env.txt");
    let path = wrapped_git(&rig, "dump", &format!("case \"$*\" in *\"add -A\"*) env > {};; esac", text(&dump)));
    let git = with_path(&rig, &path);
    git.seal(&text(&rig.repo), &text(&rig.worktree)).expect("recorded");
    git.stage_all(&text(&rig.worktree)).expect("staged");
    let env = std::fs::read_to_string(&dump).expect("the environment git was given");
    let pairs: Vec<(String, String)> = (0..40)
        .filter_map(|index| Some((env.lines().find_map(|line| line.strip_prefix(&format!("GIT_CONFIG_KEY_{index}=")))?.to_string(), env.lines().find_map(|line| line.strip_prefix(&format!("GIT_CONFIG_VALUE_{index}=")))?.to_string())))
        .collect();
    for (key, value) in [
        ("protocol.allow", "never"),
        ("protocol.file.allow", "never"),
        ("protocol.git.allow", "never"),
        ("protocol.http.allow", "never"),
        ("protocol.https.allow", "never"),
        ("protocol.ssh.allow", "never"),
        ("protocol.ext.allow", "never"),
        ("submodule.recurse", "false"),
        ("diff.ignoreSubmodules", "dirty"),
        ("core.attributesFile", "/dev/null"),
    ] {
        assert!(pairs.contains(&(key.to_string(), value.to_string())), "{key}={value} missing from {pairs:?}");
    }
    assert!(env.lines().any(|line| line == "GIT_ATTR_NOSYSTEM=1"), "{env}");
    assert!(env.lines().any(|line| line == "GIT_ALLOW_PROTOCOL=none"), "{env}");
    assert!(!env.lines().any(|line| line.starts_with("GIT_COMMON_DIR=")), "the common directory is a file of the copy, never an inherited variable");
}

#[test]
fn a_watched_checkout_whose_pointer_was_rewritten_before_it_was_recorded_is_not_trusted() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let other = rig.sandbox.path.join("other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    // The checkout's `.git` now names a git directory somebody wrote, whose config runs a program.
    let plant = other.join(".planted");
    run(&other, &["init", "-q", "--bare", &text(&plant)]);
    std::fs::write(plant.join("config"), format!("[core]\n\tbare = false\n\tfsmonitor = {}\n", rig.touch("foreign-fsmonitor"))).expect("config");
    std::fs::write(other.join(".git"), format!("gitdir: {}\n", text(&plant))).expect("repointed");

    let error = git.seal(&text(&rig.repo), &text(&other)).expect_err("not the registered git directory");
    assert!(error.contains("registers") || error.contains("not a worktree the repository"), "{error}");
    assert!(git.status(&text(&other)).expect_err("nothing recorded").contains("worktree-git-unrecorded"));
    assert_eq!(rig.markers(), Vec::<String>::new());

    // Pointing it at another worktree's registered directory is no better.
    let admin = real_git_dir(&rig, &git);
    std::fs::write(other.join(".git"), format!("gitdir: {}\n", text(&admin))).expect("repointed");
    let error = git.seal(&text(&rig.repo), &text(&other)).expect_err("another worktree's directory");
    assert!(error.contains("registers"), "{error}");
}

#[test]
fn a_recorded_worktree_is_never_recorded_again_from_what_it_holds_now() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let before = std::fs::read_to_string(rig.worktree.join(".git")).expect("pointer");
    rig.repoint();
    let error = git.seal(&text(&rig.repo), &text(&rig.worktree)).expect_err("checked, not re-recorded");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");
    std::fs::write(rig.worktree.join(".git"), before).expect("restored");
    assert_eq!(git.seal(&text(&rig.repo), &text(&rig.worktree)), Ok(()));
}

#[test]
fn a_fifo_or_an_unreadable_file_in_the_git_directory_neither_hangs_nor_hides() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let admin = real_git_dir(&rig, &git);
    let fifo = admin.join("config.worktree");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(made.success());
    let error = git.verify_worktree(&text(&rig.worktree)).expect_err("a FIFO is not what was recorded");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");
    std::fs::remove_file(&fifo).expect("removed");

    let hidden = admin.join("commondir");
    let original = std::fs::read_to_string(&hidden).expect("commondir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).expect("unreadable");
        let error = git.verify_worktree(&text(&rig.worktree)).expect_err("unreadable is not unchanged");
        assert!(error.starts_with("worktree-git-tampered"), "{error}");
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o644)).expect("readable");
    }
    assert_eq!(std::fs::read_to_string(&hidden).expect("commondir"), original);
    assert_eq!(git.verify_worktree(&text(&rig.worktree)), Ok(()));
}

#[test]
fn an_alternates_file_planted_in_the_object_store_is_caught() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    std::fs::write(common.join("objects/info/alternates"), "/somewhere/else/objects\n").expect("alternates");
    let error = git.stage_all(&text(&rig.worktree)).expect_err("alternates appeared");
    assert!(error.starts_with("worktree-git-tampered"), "{error}");
}

#[test]
fn the_copy_of_the_git_directory_is_private_and_outside_everything_a_sandbox_is_given() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    let seals = common.join("model-gateway/git-seals");
    let copies: Vec<PathBuf> = std::fs::read_dir(&seals).expect("seals").map(|entry| entry.expect("entry").path()).collect();
    assert_eq!(copies.len(), 1);
    let admin = real_git_dir(&rig, &git);
    assert!(!copies[0].starts_with(&admin) && !copies[0].starts_with(&rig.worktree) && !copies[0].starts_with(common.join("objects")) && !copies[0].starts_with(common.join("refs")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&copies[0]).expect("copy").permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&seals).expect("seals").permissions().mode() & 0o777, 0o700);
    }
    let mut held: Vec<String> = std::fs::read_dir(&copies[0]).expect("copy").map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    held.sort();
    assert_eq!(held, vec!["HEAD", "commondir", "index"]);
    // Removing the worktree removes the copy.
    assert_eq!(git.remove_worktree(&text(&rig.repo), &text(&rig.worktree)), Ok(()));
    assert!(!copies[0].exists());
}

#[test]
fn files_a_gitignore_hides_are_not_the_delegates_changes_but_the_gitignore_itself_is_listed() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::write(rig.worktree.join("payload.sh"), "echo\n").expect("payload");
    std::fs::write(rig.worktree.join(".gitignore"), "payload.sh\n").expect("ignore");

    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));
    assert_eq!(git.staged_files(&text(&rig.worktree), Some("main")), Ok(vec![".gitignore".to_string()]));
}

/// The path of a worktree beside the rig's, which does not exist yet.
fn beside(rig: &Rig, name: &str) -> PathBuf {
    rig.sandbox.path.join("worktrees").join(name)
}

/// Every worktree the repository lists, as the paths git prints them.
fn listed(rig: &Rig) -> String {
    let output = std::process::Command::new("git").arg("-C").arg(&rig.repo).args(["worktree", "list", "--porcelain"]).output().expect("worktree list");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A worktree git refused to make leaves nothing behind: no directory and no registry entry.
#[test]
fn a_worktree_git_refuses_to_add_leaves_no_directory_and_no_registration() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let second = beside(&rig, "second");

    // The branch of the rig's worktree exists already.
    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/run", "main").expect_err("the branch exists");
    assert!(error.contains("gateway/run"), "{error}");
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
}

#[test]
fn a_worktree_that_cannot_be_recorded_is_removed_again_with_its_directory() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    // A file where the gateway's own directory belongs: no copy of a git directory can be made.
    std::fs::remove_dir_all(common.join("model-gateway")).expect("the seals");
    std::fs::write(common.join("model-gateway"), "in the way\n").expect("a file");
    let second = beside(&rig, "second");

    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("no copy can be made");
    assert!(!error.is_empty());
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
    assert!(!common.join("worktrees/second").exists());
}

/// A git that answers like the real one, except where `before` stops it.
fn racing_with(rig: &Rig, name: &str, before: &str) -> SystemGit {
    let path = wrapped_git(rig, name, before);
    with_path(rig, &path)
}

#[test]
fn a_git_that_cannot_name_the_empty_tree_leaves_no_worktree() {
    let rig = Rig::new();
    let git = racing_with(&rig, "no-empty-tree", "case \"$*\" in *hash-object*) echo 'no hash today' >&2; exit 1;; esac");
    let second = beside(&rig, "second");

    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("no empty tree");
    assert!(error.contains("no hash today"), "{error}");
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
}

#[test]
fn a_git_that_cannot_name_the_common_directory_leaves_no_worktree() {
    let rig = Rig::new();
    let git = racing_with(&rig, "no-common", "case \"$*\" in *--git-common-dir*) echo 'no common today' >&2; exit 1;; esac");
    let second = beside(&rig, "second");

    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("no common directory");
    assert!(error.contains("no common today"), "{error}");
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
}

#[test]
fn a_base_git_cannot_turn_into_a_commit_is_named_in_the_refusal_whatever_git_says() {
    let rig = Rig::new();
    let second = beside(&rig, "second");

    let git = racing_with(&rig, "odd-failure", "case \"$*\" in *\"rev-parse --verify\"*) echo 'odd failure' >&2; exit 128;; esac");
    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("git fails oddly");
    assert_eq!(error, "main: odd failure");

    let git = racing_with(&rig, "no-answer", "case \"$*\" in *\"rev-parse --verify\"*) exit 0;; esac");
    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("git answers nothing");
    assert_eq!(error, "main: git exited 0");
    assert!(!second.exists());
}

#[test]
fn a_repository_git_cannot_list_the_worktrees_of_is_refused() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let nowhere = rig.sandbox.path.join("not-a-repository");
    std::fs::create_dir_all(&nowhere).expect("a directory");

    let error = git.list_worktrees(&text(&nowhere)).expect_err("not a repository");
    assert!(error.contains("not a git repository"), "{error}");
}

#[test]
fn a_git_that_cannot_stage_diff_or_read_the_status_says_so() {
    let rig = Rig::new();
    let staging = racing_with(&rig, "no-add", "case \"$*\" in *\"add -A\"*) echo 'no room' >&2; exit 1;; esac");
    assert_eq!(staging.stage_all(&text(&rig.worktree)), Err("no room".to_string()));

    std::fs::write(rig.worktree.join("committed.txt"), "c\n").expect("a file");
    run(&rig.worktree, &["add", "committed.txt"]);
    run(&rig.worktree, &["commit", "-q", "-m", "delegate"]);
    let diffing = racing_with(&rig, "no-diff", "case \"$*\" in *\"diff --name-only\"*) echo 'no diff today' >&2; exit 1;; esac");
    assert_eq!(diffing.staged_files(&text(&rig.worktree), Some("main")), Err("no diff today".to_string()));

    let reading = racing_with(&rig, "no-status", "case \"$*\" in *\"status --porcelain\"*) echo 'no status today' >&2; exit 1;; esac");
    assert_eq!(reading.status(&text(&rig.worktree)), Err("no status today".to_string()));
}

#[test]
fn a_record_whose_attribute_source_is_empty_is_never_run_against() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let pinned = rig.sandbox.path.join("pinned");
    std::fs::create_dir_all(pinned.join(".git")).expect("a repository directory");
    let admin = real_git_dir(&rig, &git);
    let parts = Parts { git_dir: text(&admin), real_git_dir: text(&admin), common_dir: text(&rig.sandbox.path.join("elsewhere")), empty_tree: String::new(), base_oid: None, branch: None, copy: None };
    record(&text(&pinned), parts).expect("recorded");

    let error = git.stage_all(&text(&pinned)).expect_err("nothing to pin attributes to");
    assert!(error.starts_with("worktree-git-tampered") && error.contains("no attribute source"), "{error}");
    forget(&text(&pinned));
}

#[test]
fn a_git_pointer_that_is_a_symlink_is_no_pointer_to_trust_or_record() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let other = beside(&rig, "other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    let pointer = other.join(".git");
    let target = rig.sandbox.path.join("pointer-target");
    std::fs::rename(&pointer, &target).expect("moved");
    std::os::unix::fs::symlink(&target, &pointer).expect("a symlink");

    let error = git.seal(&text(&rig.repo), &text(&other)).expect_err("a symlink");
    assert!(error.contains("neither a file nor a directory the gateway can read"), "{error}");

    let admin = real_git_dir(&rig, &git);
    let parts = Parts { git_dir: text(&admin), real_git_dir: text(&admin), common_dir: text(&rig.repo.join(".git")), empty_tree: "x".to_string(), base_oid: None, branch: None, copy: None };
    let error = record(&text(&other), parts).expect_err("a symlink is not recorded");
    assert!(error.contains("neither a file nor a directory (a symlink)"), "{error}");

    // The pointer file of a checkout that is gone is no pointer either.
    std::fs::remove_file(&pointer).expect("removed");
    let parts = Parts { git_dir: text(&admin), real_git_dir: text(&admin), common_dir: text(&rig.repo.join(".git")), empty_tree: "x".to_string(), base_oid: None, branch: None, copy: None };
    assert!(record(&text(&other), parts).expect_err("no pointer").contains("/.git:"));
}

#[test]
fn a_checkout_the_repository_does_not_register_is_not_sealed_whatever_it_registers_beside_it() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    let stranger = rig.sandbox.path.join("stranger");
    std::fs::create_dir_all(&stranger).expect("a directory");
    std::fs::write(stranger.join(".git"), "gitdir: /nowhere/at/all\n").expect("a pointer");

    let error = git.seal(&text(&rig.repo), &text(&stranger)).expect_err("not registered");
    assert!(error.contains("is not a worktree the repository"), "{error}");

    // A repository that has made no worktree has no registry to look in.
    let lonely = rig.sandbox.path.join("lonely");
    std::fs::create_dir_all(&lonely).expect("a directory");
    run(&lonely, &["init", "-q", "-b", "main"]);
    let error = git.seal(&text(&lonely), &text(&stranger)).expect_err("registers nothing");
    assert!(error.contains("is not a worktree the repository"), "{error}");

    // A registry entry that holds no `gitdir` file is passed over, not trusted and not fatal.
    let other = beside(&rig, "other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    std::fs::remove_file(common.join("worktrees/other/gitdir")).expect("no gitdir");
    let error = git.seal(&text(&rig.repo), &text(&other)).expect_err("its entry is unreadable");
    assert!(error.contains("is not a worktree the repository"), "{error}");
}

/// A git that, when it is asked its version once the worktree `name` is registered, does `action` to that
/// worktree's git directory first: the moment between git making it and the gateway copying it.
fn tampering_after_add(rig: &Rig, name: &str, action: &str) -> SystemGit {
    let admin = rig.repo.join(".git/worktrees").join(name);
    racing_with(rig, &format!("bin-{name}"), &format!("case \"$*\" in *--version*) if [ -d {admin} ]; then {action}; fi;; esac", admin = text(&admin)))
}

#[test]
fn a_git_directory_that_loses_its_head_or_index_before_it_is_copied_is_refused_or_copied_without() {
    let rig = Rig::new();
    let admin = |name: &str| text(&rig.repo.join(".git/worktrees").join(name));

    let git = tampering_after_add(&rig, "headless", &format!("rm -f {}/HEAD", admin("headless")));
    let error = git.create_worktree(&text(&rig.repo), &text(&beside(&rig, "headless")), "gateway/headless", "main").expect_err("no HEAD");
    assert!(error.contains("HEAD cannot be read"), "{error}");
    assert!(!beside(&rig, "headless").exists());

    let git = tampering_after_add(&rig, "odd-index", &format!("rm -f {a}/index; mkdir {a}/index", a = admin("odd-index")));
    let error = git.create_worktree(&text(&rig.repo), &text(&beside(&rig, "odd-index")), "gateway/odd-index", "main").expect_err("a directory is no index");
    assert!(error.contains("index is not a regular file"), "{error}");
    assert!(!beside(&rig, "odd-index").exists());

    // A worktree git made with no index yet is still a worktree: the copy simply holds none.
    let git = tampering_after_add(&rig, "no-index", &format!("rm -f {}/index", admin("no-index")));
    assert_eq!(git.create_worktree(&text(&rig.repo), &text(&beside(&rig, "no-index")), "gateway/no-index", "main"), Ok(()));
    assert!(beside(&rig, "no-index").exists());
}

#[test]
fn a_watched_file_that_is_not_text_cannot_be_recorded() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    let other = beside(&rig, "other");
    run(&rig.repo, &["worktree", "add", "-q", "--detach", &text(&other), "main"]);
    // Not UTF-8: the gateway cannot read it as the text it keeps to compare, so it cannot say it is unchanged.
    std::fs::create_dir_all(common.join("objects/info")).expect("info");
    std::fs::write(common.join("objects/info/alternates"), [0xff, 0xfe, 0x00]).expect("binary alternates");
    let error = git.seal(&text(&rig.repo), &text(&other)).expect_err("cannot be recorded");
    assert!(error.contains("cannot be recorded") && error.contains("cannot read"), "{error}");
}

#[test]
fn a_path_below_a_file_and_a_symlink_are_not_files_to_read() {
    use crate::adapters::git_seal::{read_state, FileState};
    let rig = Rig::new();
    let file = rig.sandbox.path.join("plain");
    std::fs::write(&file, "text").expect("a file");
    assert!(matches!(read_state(&text(&file.join("below"))), FileState::Other(why) if why.contains("cannot inspect")));
    let link = rig.sandbox.path.join("link");
    std::os::unix::fs::symlink(&file, &link).expect("a symlink");
    assert_eq!(read_state(&text(&link)), FileState::Other("a symlink".to_string()));
    assert_eq!(read_state(&text(&file)), FileState::Text("text".to_string()));
}

#[test]
fn a_common_directory_git_names_that_is_not_there_leaves_no_worktree() {
    let rig = Rig::new();
    let git = racing_with(&rig, "ghost-common", "case \"$*\" in *--git-common-dir*) echo /nowhere/at/all; exit 0;; esac");
    let second = beside(&rig, "second");

    let error = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main").expect_err("no such directory");
    assert!(error.starts_with("/nowhere/at/all: "), "{error}");
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
}

#[test]
fn a_directory_that_is_no_checkout_is_not_sealed_whatever_it_holds() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    let nothing = rig.sandbox.path.join("not-there");
    let error = git.seal(&text(&rig.repo), &text(&nothing)).expect_err("no such directory");
    assert!(error.starts_with(&format!("{}: ", text(&nothing))), "{error}");

    let bare = rig.sandbox.path.join("no-pointer");
    std::fs::create_dir_all(&bare).expect("a directory");
    let error = git.seal(&text(&rig.repo), &text(&bare)).expect_err("no .git at all");
    assert!(error.starts_with(&format!("{}/.git: ", text(&bare))), "{error}");

    std::fs::write(bare.join(".git"), "not a pointer\n").expect("junk");
    let error = git.seal(&text(&rig.repo), &text(&bare)).expect_err("a pointer that names nothing");
    assert!(error.contains("does not name a git directory"), "{error}");
}

#[test]
fn a_worktree_whose_pointer_is_gone_since_it_was_recorded_is_tampered() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::remove_file(rig.worktree.join(".git")).expect("removed");

    let error = git.verify_worktree(&text(&rig.worktree)).expect_err("no pointer any more");
    assert!(error.starts_with("worktree-git-tampered") && error.contains("changed"), "{error}");
}

#[test]
fn a_path_below_a_file_is_an_error_to_look_at_and_a_missing_one_is_not_there() {
    let rig = Rig::new();
    let file = rig.sandbox.path.join("plain");
    std::fs::write(&file, "text").expect("a file");

    assert!(crate::adapters::git::present(&text(&file.join("below"))).expect_err("not a directory").starts_with(&format!("{}: ", text(&file.join("below")))));
    assert!(crate::adapters::git::present(&text(&rig.sandbox.path.join("missing"))).expect("fine").is_none());
    assert!(crate::adapters::git::present(&text(&file)).expect("fine").is_some_and(|kind| kind.is_file()));
}

/// Where the gateway may not make its own directory, the worktree git made is taken away again.
#[cfg(unix)]
#[test]
fn a_repository_the_gateway_may_not_write_its_directory_in_gets_no_worktree() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    let git = rig.git(&[]);
    let common = PathBuf::from(git.common_dir(&text(&rig.worktree)).expect("common"));
    std::fs::remove_dir_all(common.join("model-gateway")).expect("the seals");
    let second = beside(&rig, "second");
    std::fs::set_permissions(&common, std::fs::Permissions::from_mode(0o555)).expect("read-only");

    let result = git.create_worktree(&text(&rig.repo), &text(&second), "gateway/second", "main");
    std::fs::set_permissions(&common, std::fs::Permissions::from_mode(0o755)).expect("writable again");

    let error = result.expect_err("no directory can be made");
    assert!(error.contains("model-gateway"), "{error}");
    assert!(!second.exists());
    assert!(!listed(&rig).contains("second"));
}

#[test]
fn the_files_a_change_adds_are_the_new_ones_it_staged_and_no_file_it_only_changed() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    // One file changed, one added, and one added and committed on the run's own branch.
    std::fs::write(rig.worktree.join("kept.txt"), "changed\n").expect("a change");
    std::fs::create_dir_all(rig.worktree.join("a/b")).expect("a folder");
    std::fs::write(rig.worktree.join("a/b/new.txt"), "new\n").expect("a file");
    std::fs::write(rig.worktree.join("committed.txt"), "c\n").expect("a file");
    run(&rig.worktree, &["add", "committed.txt"]);
    run(&rig.worktree, &["commit", "-q", "-m", "delegate"]);
    std::fs::write(rig.worktree.join("later.txt"), "later\n").expect("a file nobody staged yet");
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));

    assert_eq!(
        git.added_files(&text(&rig.worktree), "main"),
        Ok(vec!["a/b/new.txt".to_string(), "committed.txt".to_string(), "later.txt".to_string()])
    );
}

#[test]
fn a_new_file_a_delegate_committed_and_then_removed_from_the_worktree_is_still_one_it_added() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    std::fs::write(rig.worktree.join("committed.txt"), "c\n").expect("a file");
    run(&rig.worktree, &["add", "committed.txt"]);
    run(&rig.worktree, &["commit", "-q", "-m", "delegate"]);
    // The commit is reset out of the worktree's files, as a delegate hiding it would: the branch still carries it.
    std::fs::remove_file(rig.worktree.join("committed.txt")).expect("removed");
    assert_eq!(git.stage_all(&text(&rig.worktree)), Ok(()));

    assert_eq!(git.added_files(&text(&rig.worktree), "main"), Ok(vec!["committed.txt".to_string()]));
}

#[test]
fn a_checkout_the_gateway_only_watches_lists_the_new_files_staged_against_the_base_it_is_given() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    // No commit of the run's own and no branch: only what is staged counts, compared with the given base.
    let repo = text(&rig.repo);
    git.seal(&repo, &repo).expect("the checkout is recorded");
    std::fs::write(rig.repo.join("fresh.txt"), "fresh\n").expect("a file");
    run(&rig.repo, &["add", "fresh.txt"]);

    assert_eq!(git.added_files(&repo, "HEAD"), Ok(vec!["fresh.txt".to_string()]));
}

#[test]
fn a_listing_of_what_a_change_adds_needs_a_base_git_can_compare_with() {
    let rig = Rig::new();
    let git = rig.git(&[]);
    // A checkout the gateway only watches has no commit of its own to compare with, so it takes the base it is given;
    // one git cannot read is an error, never an empty list that would read as a change that adds nothing.
    let repo = text(&rig.repo);
    git.seal(&repo, &repo).expect("the checkout is recorded");

    let error = git.added_files(&repo, "no-such-ref").expect_err("git cannot compare");

    assert!(error.contains("no-such-ref"), "{error}");
}
