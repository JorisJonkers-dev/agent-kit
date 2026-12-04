//! Tests for the language servers of a run and the language guides of a brief (#1094): what a repository's root says
//! it holds, what each client is given, why a server is unavailable, and how the guides join the brief.

use super::machine::FakeProcess;
use super::scenarios::Sandbox;
use crate::adapters::fs::SystemFiles;
use crate::json::{self, Value};
use crate::lsp::{detect, opencode_with_lsp, plan, with_guides, write_claude_plugin, Language, LspPlan, LspServer, GUIDES_FILE};
use crate::ports::ProcessResult;
use crate::write_run::{Brief, BRIEF_MAX_CHARS};
use std::collections::HashMap;

/// A machine with a repository whose root holds `markers`, and the programs in `installed`.
struct Repo {
    sandbox: Sandbox,
    files: SystemFiles,
    process: FakeProcess,
}

fn repo(markers: &[&str], installed: &[&str]) -> Repo {
    let sandbox = Sandbox::new();
    let root = sandbox.text();
    for marker in markers {
        std::fs::create_dir_all(format!("{root}/repo")).expect("the repository");
        std::fs::write(format!("{root}/repo/{marker}"), "").expect("a marker");
    }
    let process = FakeProcess::default();
    installed.iter().for_each(|binary| process.install(binary));
    Repo { files: SystemFiles { cwd: root }, sandbox, process }
}

impl Repo {
    fn dir(&self) -> String {
        format!("{}/repo", self.sandbox.text())
    }

    fn env(&self, backend: &str) -> HashMap<String, String> {
        HashMap::from([("HOME".to_string(), format!("{}/home", self.sandbox.text())), ("AGENT_KIT_SANDBOX".to_string(), backend.to_string())])
    }

    fn plan(&self, client: &str) -> Option<LspPlan> {
        // An OpenCode that still runs language servers, unless a test says otherwise.
        self.process.answer("opencode", ran("opencode v1.14.2\n", 0));
        plan(&self.files, &self.process, &self.env("host"), &self.dir(), (client, "opencode"))
    }
}

fn ran(stdout: &str, exit_code: i32) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code, timed_out: false })
}

fn server(language: Language) -> LspServer {
    LspServer { language, path: format!("/usr/bin/{}", language.binary()) }
}

fn on(languages: &[Language]) -> LspPlan {
    LspPlan { languages: languages.to_vec(), servers: languages.iter().copied().map(server).collect(), reads: Vec::new(), unavailable: None }
}

fn brief(text: &str) -> Brief {
    Brief { file: "delegate-brief.md", text: text.to_string(), truncated: false }
}

#[test]
fn a_repository_root_says_which_languages_it_holds() {
    for (markers, languages) in [
        (vec!["Cargo.toml"], vec![Language::Rust]),
        (vec!["tsconfig.json"], vec![Language::TypeScript]),
        (vec!["package.json"], vec![Language::TypeScript]),
        (vec!["pyproject.toml"], vec![Language::Python]),
        (vec!["go.mod"], vec![Language::Go]),
        (vec!["Gemfile"], vec![Language::Ruby]),
        (vec!["a.gemspec"], vec![Language::Ruby]),
        (vec!["build.gradle.kts"], vec![Language::Kotlin]),
        (vec!["settings.gradle.kts"], vec![Language::Kotlin]),
        (vec!["go.mod", "Cargo.toml", "package.json", "pyproject.toml", "Gemfile", "build.gradle.kts"], vec![Language::Rust, Language::TypeScript, Language::Python, Language::Go, Language::Ruby, Language::Kotlin]),
        (vec!["README.md"], vec![]),
    ] {
        let repo = repo(&markers, &[]);
        assert_eq!(detect(&repo.files, &repo.dir()), languages, "{markers:?}");
    }
}

#[test]
fn a_groovy_gradle_build_is_kotlins_only_with_kotlin_sources_beside_it() {
    let java = repo(&["build.gradle"], &[]);
    // A Java build: the Groovy build file says nothing about Kotlin.
    assert_eq!(detect(&java.files, &java.dir()), Vec::<Language>::new());
    std::fs::create_dir_all(format!("{}/src/main/kotlin", java.dir())).expect("a source directory");
    assert_eq!(detect(&java.files, &java.dir()), [Language::Kotlin]);
    // A Kotlin file at the root says the same.
    let root_source = repo(&["build.gradle", "Main.kt"], &[]);
    assert_eq!(detect(&root_source.files, &root_source.dir()), [Language::Kotlin]);
}

#[test]
fn each_language_names_its_server_and_its_guide() {
    let servers: Vec<&str> = Language::ALL.iter().map(|language| language.binary()).collect();
    assert_eq!(servers, ["rust-analyzer", "typescript-language-server", "pyright-langserver", "gopls", "ruby-lsp", "kotlin-lsp"]);
    let names: Vec<&str> = Language::ALL.iter().map(|language| language.name()).collect();
    assert_eq!(names, ["Rust", "TypeScript", "Python", "Go", "Ruby", "Kotlin"]);
    for language in Language::ALL {
        let guide = language.guide();
        assert!(guide.lines().count() <= 40, "{} guide has {} lines", language.name(), guide.lines().count());
        assert!(guide.starts_with(&format!("## {} guide\n", language.name())), "{}", language.name());
    }
    assert!(Language::Rust.guide().contains("clippy --workspace --all-targets -- -D warnings"));
}

#[test]
fn a_repository_with_no_known_language_has_no_plan() {
    let repo = repo(&["README.md"], &["rust-analyzer"]);
    assert_eq!(repo.plan("claude"), None);
}

#[test]
fn opencode_and_claude_get_the_servers_that_are_installed() {
    let repo = repo(&["Cargo.toml", "package.json", "go.mod"], &["rust-analyzer", "gopls"]);
    for client in ["opencode", "claude", "claude-personal"] {
        let plan = repo.plan(client).expect("a plan");
        assert!(plan.is_on(), "{client}");
        assert_eq!(plan.languages, [Language::Rust, Language::TypeScript, Language::Go]);
        assert_eq!(plan.run_from(), ["/bin/rust-analyzer", "/bin/gopls"]);
        let report = plan.report().to_json();
        assert_eq!(json::compact(&report), r#"{"servers":["rust-analyzer","gopls"],"status":"on"}"#);
    }
}

#[test]
fn a_client_without_language_server_support_is_unavailable_and_nothing_else() {
    let repo = repo(&["Cargo.toml"], &["rust-analyzer"]);
    for client in ["codex", "vibe", "hermes", "agy", "unknown"] {
        let plan = repo.plan(client).expect("a plan");
        assert!(!plan.is_on());
        assert_eq!(plan.run_from(), Vec::<String>::new());
        assert_eq!(json::compact(&plan.report().to_json()), format!(r#"{{"servers":[],"status":"unavailable: {client} has no language server support"}}"#));
    }
}

#[test]
fn opencode_2_runs_no_language_servers_so_the_result_never_says_on() {
    let repo = repo(&["Cargo.toml"], &["rust-analyzer"]);
    let of = |repo: &Repo| plan(&repo.files, &repo.process, &repo.env("host"), &repo.dir(), ("opencode", "opencode")).expect("a plan");
    for (said, why) in [
        (ran("opencode v2.4.4\n", 0), "opencode 2.4.4 runs no language servers"),
        (ran("3.0.0", 0), "opencode 3.0.0 runs no language servers"),
        (ran("opencode vnext\n", 0), "opencode's version cannot be read, so it is not assumed to run language servers"),
        (ran("opencode v2.4.4\n", 1), "opencode's version cannot be read, so it is not assumed to run language servers"),
        (Err("no opencode".to_string()), "opencode's version cannot be read, so it is not assumed to run language servers"),
        (ran("opencode v1x.1\n", 0), "opencode 1x.1 runs no language servers"),
    ] {
        repo.process.answer("opencode", said);
        let plan = of(&repo);
        assert_eq!(plan.unavailable.as_deref(), Some(why));
        assert_eq!(plan.report().status, format!("unavailable: {why}"));
        assert!(plan.servers.is_empty());
    }
    repo.process.answer("opencode", ran("opencode v1.14.2\n", 0));
    assert!(of(&repo).is_on());
}

#[test]
fn a_server_that_is_not_installed_is_unavailable() {
    let repo = repo(&["Cargo.toml", "pyproject.toml"], &[]);
    let plan = repo.plan("claude").expect("a plan");
    assert_eq!(plan.unavailable.as_deref(), Some("no language server is installed (rust-analyzer, pyright-langserver)"));
    assert_eq!(plan.languages, [Language::Rust, Language::Python]);
    assert!(plan.report().status.starts_with("unavailable: no language server"));
}

#[test]
fn inside_a_docker_sandbox_only_a_linux_machines_servers_can_run() {
    let repo = repo(&["Cargo.toml"], &["rust-analyzer"]);
    let in_sbx = |repo: &Repo| plan(&repo.files, &repo.process, &repo.env("sbx"), &repo.dir(), ("claude", "claude")).expect("a plan");

    repo.process.answer("uname", ran("Linux\n", 0));
    assert!(in_sbx(&repo).is_on());

    repo.process.answer("uname", ran("Darwin\n", 0));
    assert_eq!(in_sbx(&repo).unavailable.as_deref(), Some("the sandbox runs Linux and this machine is Darwin, so its language servers cannot run there"));

    for unknown in [ran("", 1), Err("no uname".to_string())] {
        repo.process.answer("uname", unknown);
        assert_eq!(in_sbx(&repo).unavailable.as_deref(), Some("the sandbox runs Linux and this machine is an unknown system, so its language servers cannot run there"));
    }
}

#[test]
fn the_toolchain_and_caches_a_server_reads_are_granted_where_they_are() {
    let repo = repo(&["Cargo.toml", "go.mod", "package.json", "pyproject.toml"], &["rust-analyzer", "gopls", "typescript-language-server", "pyright-langserver"]);
    let root = repo.sandbox.text();
    // Nothing is granted that is not there.
    assert_eq!(repo.plan("claude").expect("a plan").reads, Vec::<String>::new());
    for dir in ["home/.rustup", "home/.cargo/registry", "home/go/pkg/mod"] {
        std::fs::create_dir_all(format!("{root}/{dir}")).expect("a directory");
    }
    assert_eq!(repo.plan("claude").expect("a plan").reads, [format!("{root}/home/.rustup"), format!("{root}/home/.cargo/registry"), format!("{root}/home/go/pkg/mod")]);
    // The variables that name them win over the home's defaults.
    std::fs::create_dir_all(format!("{root}/toolchains")).expect("a directory");
    let mut env = repo.env("host");
    env.insert("RUSTUP_HOME".to_string(), format!("{root}/toolchains"));
    env.insert("CARGO_HOME".to_string(), String::new());
    env.insert("GOMODCACHE".to_string(), format!("{root}/nowhere"));
    let plan = plan(&repo.files, &repo.process, &env, &repo.dir(), ("opencode", "opencode")).expect("a plan");
    assert_eq!(plan.reads, [format!("{root}/toolchains"), format!("{root}/home/.cargo/registry")]);
}

#[test]
fn a_ruby_and_a_kotlin_server_are_granted_their_caches_where_they_are() {
    let repo = repo(&["Gemfile", "build.gradle.kts"], &["ruby-lsp", "kotlin-lsp"]);
    let root = repo.sandbox.text();
    // Nothing is granted that is not there.
    assert_eq!(repo.plan("claude").expect("a plan").reads, Vec::<String>::new());
    for dir in ["home/.gem", "home/.bundle", "home/.gradle/caches"] {
        std::fs::create_dir_all(format!("{root}/{dir}")).expect("a directory");
    }
    assert_eq!(repo.plan("claude").expect("a plan").reads, [format!("{root}/home/.gem"), format!("{root}/home/.bundle"), format!("{root}/home/.gradle/caches")]);
    // The variables that name them win over the home's defaults.
    for dir in ["gems", "gradle/caches"] {
        std::fs::create_dir_all(format!("{root}/{dir}")).expect("a directory");
    }
    let mut env = repo.env("host");
    env.insert("GEM_HOME".to_string(), format!("{root}/gems"));
    env.insert("BUNDLE_PATH".to_string(), format!("{root}/nowhere"));
    env.insert("GRADLE_USER_HOME".to_string(), format!("{root}/gradle"));
    let plan = plan(&repo.files, &repo.process, &env, &repo.dir(), ("claude", "claude")).expect("a plan");
    assert_eq!(plan.reads, [format!("{root}/gems"), format!("{root}/gradle/caches")]);
}

#[test]
fn opencode_declares_each_server_under_lsp_and_rust_analyzer_works_offline() {
    let config = json::parse(r#"{"autoupdate":false}"#).expect("JSON");
    let changed = opencode_with_lsp(&config, &on(&Language::ALL)).expect("a config");
    let lsp = changed.as_object().expect("an object").get("lsp").expect("lsp").as_object().expect("an object").clone();
    let ids: Vec<&str> = lsp.entries().into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["rust", "typescript", "pyright", "gopls", "ruby-lsp", "kotlin-lsp"]);
    assert_eq!(
        json::compact(lsp.get("rust").expect("rust")),
        concat!(
            r#"{"command":["/usr/bin/rust-analyzer"],"extensions":[".rs"],"env":{"CARGO_NET_OFFLINE":"true"},"#,
            r#""initialization":{"cargo":{"buildScripts":{"enable":true},"extraEnv":{"CARGO_NET_OFFLINE":"true"}},"procMacro":{"enable":true}}}"#
        )
    );
    assert_eq!(
        json::compact(lsp.get("typescript").expect("typescript")),
        r#"{"command":["/usr/bin/typescript-language-server","--stdio"],"extensions":[".ts",".tsx",".js",".jsx",".mjs",".cjs"]}"#
    );
    assert_eq!(json::compact(lsp.get("gopls").expect("gopls")), r#"{"command":["/usr/bin/gopls"],"extensions":[".go"]}"#);
    assert_eq!(
        json::compact(lsp.get("ruby-lsp").expect("ruby-lsp")),
        r#"{"command":["/usr/bin/ruby-lsp"],"extensions":[".rb",".rake",".gemspec","Gemfile"]}"#
    );
    assert_eq!(json::compact(lsp.get("kotlin-lsp").expect("kotlin-lsp")), r#"{"command":["/usr/bin/kotlin-lsp","--stdio"],"extensions":[".kt",".kts"]}"#);
    // What the config held before stays.
    assert_eq!(changed.as_object().expect("an object").get("autoupdate"), Some(&Value::Bool(false)));
    assert!(opencode_with_lsp(&Value::Null, &on(&[Language::Go])).is_err());
}

#[test]
fn claude_gets_a_plugin_of_its_own_that_declares_each_server() {
    let sandbox = Sandbox::new();
    let files = SystemFiles { cwd: sandbox.text() };
    let home = format!("{}/home", sandbox.text());
    let dir = write_claude_plugin(&files, &home, &on(&[Language::Rust, Language::Python, Language::Kotlin])).expect("a plugin");
    assert_eq!(dir, format!("{home}/lsp-plugin"));
    let manifest = std::fs::read_to_string(format!("{dir}/.claude-plugin/plugin.json")).expect("the manifest");
    assert!(manifest.contains(r#""name": "gateway-lsp""#), "{manifest}");
    let servers = json::parse(&std::fs::read_to_string(format!("{dir}/.lsp.json")).expect("the servers")).expect("JSON");
    let servers = servers.as_object().expect("an object");
    assert_eq!(
        json::compact(servers.get("rust-analyzer").expect("rust-analyzer")),
        concat!(
            r#"{"command":"/usr/bin/rust-analyzer","args":[],"extensionToLanguage":{".rs":"rust"},"env":{"CARGO_NET_OFFLINE":"true"},"#,
            r#""initializationOptions":{"cargo":{"buildScripts":{"enable":true},"extraEnv":{"CARGO_NET_OFFLINE":"true"}},"procMacro":{"enable":true}}}"#
        )
    );
    assert_eq!(
        json::compact(servers.get("pyright-langserver").expect("pyright")),
        r#"{"command":"/usr/bin/pyright-langserver","args":["--stdio"],"extensionToLanguage":{".py":"python",".pyi":"python"}}"#
    );
    assert_eq!(
        json::compact(servers.get("kotlin-lsp").expect("kotlin-lsp")),
        r#"{"command":"/usr/bin/kotlin-lsp","args":["--stdio"],"extensionToLanguage":{".kt":"kotlin",".kts":"kotlin"}}"#
    );
    // A plugin that cannot be written is the file system's own words.
    std::fs::write(format!("{home}/blocker"), "").expect("a file");
    let error = write_claude_plugin(&files, &format!("{home}/blocker"), &on(&[Language::Go])).expect_err("a plugin below a file");
    assert!(error.starts_with("claude: cannot write the language server plugin "), "{error}");
}

#[test]
fn the_guides_follow_the_repositorys_own_brief() {
    let guided = with_guides(Some(brief("Run clippy pedantic.")), &[Language::Rust, Language::Go]).expect("a brief");
    assert_eq!(guided.file, "delegate-brief.md");
    assert!(guided.text.starts_with("Run clippy pedantic.\n\n## Rust guide\n"), "{}", guided.text);
    assert!(guided.text.contains("\n\n## Go guide\n") && !guided.truncated);
    assert!(guided.text.chars().count() <= BRIEF_MAX_CHARS as usize);
}

#[test]
fn with_no_brief_the_guides_are_the_brief() {
    let guided = with_guides(None, &[Language::Python]).expect("a brief");
    assert_eq!((guided.file, guided.truncated), (GUIDES_FILE, false));
    assert_eq!(guided.text, Language::Python.guide().trim_end());
    assert_eq!(with_guides(None, &[]), None);
}

#[test]
fn a_brief_that_has_its_own_guide_overrides_the_shipped_one() {
    let own = brief("intro\n\n### Rust Guide for this repository\nUse nextest.\n");
    let guided = with_guides(Some(own.clone()), &[Language::Rust, Language::TypeScript]).expect("a brief");
    assert!(!guided.text.contains("clippy --workspace"), "{}", guided.text);
    assert!(guided.text.contains("Use nextest.") && guided.text.contains("## TypeScript guide"));
    // Only a heading counts: a sentence that mentions the guide does not.
    let mention = brief("See the rust guide elsewhere.");
    assert!(with_guides(Some(mention), &[Language::Rust]).expect("a brief").text.contains("## Rust guide"));
    // Each language's own heading is its own, at any level and in any case; the other's is added.
    let kotlin = brief("#### kotlin GUIDEs\nUse gradlew.\n");
    let guided = with_guides(Some(kotlin), &[Language::Kotlin, Language::Ruby]).expect("a brief");
    assert!(guided.text.contains("Use gradlew.") && guided.text.contains("\n\n## Ruby guide\n"), "{}", guided.text);
    // Every guide overridden leaves the brief as it was.
    assert_eq!(with_guides(Some(own.clone()), &[Language::Rust]), Some(own));
}

#[test]
fn the_brief_limit_holds_for_the_brief_and_its_guides_together() {
    let big = "x".repeat(BRIEF_MAX_CHARS as usize - 100);
    let full = Brief { truncated: true, ..brief(&big) };
    // No guide fits, so the repository's brief goes as it is.
    assert_eq!(with_guides(Some(full.clone()), &[Language::Rust, Language::Go]), Some(full));
    // One that fits is added, and a later one that no longer fits is left out.
    let room = BRIEF_MAX_CHARS as usize - Language::Go.guide().trim_end().chars().count() - 2;
    let tight = brief(&"y".repeat(room));
    let guided = with_guides(Some(tight), &[Language::Rust, Language::Go]).expect("a brief");
    assert_eq!(guided.text.chars().count(), BRIEF_MAX_CHARS as usize);
    assert!(guided.text.ends_with(Language::Go.guide().trim_end()) && !guided.text.contains("## Rust guide"));
}
