//! Language servers for the runs that read or write a repository, and the short language guides a writing run's
//! brief carries (#1094).
//!
//! A worker or critic that sees compile errors only after its check takes rounds a language server saves: it gives
//! diagnostics, go-to-definition and references while the client works. What each client really has:
//!
//! - OpenCode 1 reads an `lsp` member of its config: a server per id, with its `command`, the `extensions` it serves,
//!   its `env` and `initialization` options. The run's own config declares the servers found installed. OpenCode 2
//!   (the version on the owner's machine) accepts the member and runs no server, so its runs report
//!   `unavailable: opencode <version> runs no language servers`.
//! - Claude Code loads language servers from plugins (`.lsp.json` at the plugin's root). The run writes a plugin of
//!   its own into its home and names it with `--plugin-dir`, so the owner's plugins and settings stay out.
//! - Codex, Vibe, Hermes and Antigravity have no language server support: the result says
//!   `unavailable: <client> has no language server support` and the run goes on.
//!
//! Every client runs in a Docker Sandbox (a Linux microVM) that mounts the grants at the same paths, so a server
//! is a program of this machine the sandbox runs from its grant (`--run-from`), with its toolchain and caches
//! read-only and no network: rust-analyzer's build scripts and proc macros read the cargo cache only. A server
//! binary of a host that is not Linux cannot run there, and one that is not installed is not there to run: both are
//! reported as unavailable, never a failed run.
//!
//! The languages come from the repository's root (`Cargo.toml`, `tsconfig.json` or `package.json`,
//! `pyproject.toml`, `go.mod`, `Gemfile` or a `*.gemspec`, `build.gradle.kts` or `settings.gradle.kts`, and a Groovy
//! `build.gradle` only with Kotlin sources beside it). The guides are `guide-<language>.md` of the model-gateway
//! skill folder, appended to the repository's own brief within the brief's size limit; a brief that carries its own
//! `<Language> guide` heading overrides the shipped one.

use crate::json::{self, Value};
use crate::ports::{Files, Process};
use crate::run::RunClient;
use crate::sandbox::SandboxBackend;
use crate::text::join;
use crate::write_run::{Brief, BRIEF_MAX_CHARS};
use std::collections::HashMap;

/// The file name of a language's guide in the model-gateway skill folder is `guide-<language>.md`.
const GUIDE_RUST: &str = include_str!("../../../../skills/workstation/model-gateway/guide-rust.md");
const GUIDE_TYPESCRIPT: &str = include_str!("../../../../skills/workstation/model-gateway/guide-typescript.md");
const GUIDE_PYTHON: &str = include_str!("../../../../skills/workstation/model-gateway/guide-python.md");
const GUIDE_GO: &str = include_str!("../../../../skills/workstation/model-gateway/guide-go.md");
const GUIDE_RUBY: &str = include_str!("../../../../skills/workstation/model-gateway/guide-ruby.md");
const GUIDE_KOTLIN: &str = include_str!("../../../../skills/workstation/model-gateway/guide-kotlin.md");

/// The file a brief made of the guides alone is reported under.
pub const GUIDES_FILE: &str = "language-guides";

/// The name of the plugin a Claude Code run loads its language servers from, and the directory it is written in.
pub const CLAUDE_PLUGIN: &str = "lsp-plugin";

/// A language the gateway knows a server and a guide for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Rust,
    TypeScript,
    Python,
    Go,
    Ruby,
    Kotlin,
}

impl Language {
    pub const ALL: [Language; 6] = [Language::Rust, Language::TypeScript, Language::Python, Language::Go, Language::Ruby, Language::Kotlin];

    pub fn name(self) -> &'static str {
        match self {
            Language::Rust => "Rust",
            Language::TypeScript => "TypeScript",
            Language::Python => "Python",
            Language::Go => "Go",
            Language::Ruby => "Ruby",
            Language::Kotlin => "Kotlin",
        }
    }

    /// The files at a repository's root that say it holds this language.
    fn markers(self) -> &'static [&'static str] {
        match self {
            Language::Rust => &["Cargo.toml"],
            Language::TypeScript => &["tsconfig.json", "package.json"],
            Language::Python => &["pyproject.toml"],
            Language::Go => &["go.mod"],
            Language::Ruby => &["Gemfile"],
            Language::Kotlin => &["build.gradle.kts", "settings.gradle.kts"],
        }
    }

    /// Whether a repository at `dir` says it holds this language: one of its markers at the root, a marker whose
    /// name the repository chooses (`*.gemspec`), or a build file that is only this language's with its sources.
    fn holds(self, files: &dyn Files, dir: &str) -> bool {
        let there = |path: &str| files.exists(&join(&[dir, path])).unwrap_or(false);
        let named = || self.markers().iter().any(|marker| there(marker));
        let named_like = |suffix: &str| files.list_dir(dir).unwrap_or_default().iter().any(|name| name.ends_with(suffix));
        match self {
            // A gem names itself in its `.gemspec`, whatever it calls it.
            Language::Ruby => named() || named_like(".gemspec"),
            // A Groovy `build.gradle` is a Java build too: it is Kotlin's only when Kotlin sources sit beside it.
            Language::Kotlin => named() || (there("build.gradle") && holds_kotlin_sources(files, dir)),
            _ => named(),
        }
    }

    /// The language server's program, as the estate's setup installs it.
    pub fn binary(self) -> &'static str {
        match self {
            Language::Rust => "rust-analyzer",
            Language::TypeScript => "typescript-language-server",
            Language::Python => "pyright-langserver",
            Language::Go => "gopls",
            Language::Ruby => "ruby-lsp",
            Language::Kotlin => "kotlin-lsp",
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Language::Rust | Language::Go | Language::Ruby => &[],
            Language::TypeScript | Language::Python | Language::Kotlin => &["--stdio"],
        }
    }

    /// The extensions the server serves, with the LSP language id of each; a file a language names without an
    /// extension (`Gemfile`) stands with them.
    fn extensions(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Language::Rust => &[(".rs", "rust")],
            Language::TypeScript => &[(".ts", "typescript"), (".tsx", "typescriptreact"), (".js", "javascript"), (".jsx", "javascriptreact"), (".mjs", "javascript"), (".cjs", "javascript")],
            Language::Python => &[(".py", "python"), (".pyi", "python")],
            Language::Go => &[(".go", "go")],
            Language::Ruby => &[(".rb", "ruby"), (".rake", "ruby"), (".gemspec", "ruby"), ("Gemfile", "ruby")],
            Language::Kotlin => &[(".kt", "kotlin"), (".kts", "kotlin")],
        }
    }

    /// The id OpenCode knows the server by.
    fn opencode_id(self) -> &'static str {
        match self {
            Language::Rust => "rust",
            Language::TypeScript => "typescript",
            Language::Python => "pyright",
            Language::Go => "gopls",
            Language::Ruby => "ruby-lsp",
            Language::Kotlin => "kotlin-lsp",
        }
    }

    /// The guide the model-gateway skill folder ships for the language.
    pub fn guide(self) -> &'static str {
        match self {
            Language::Rust => GUIDE_RUST,
            Language::TypeScript => GUIDE_TYPESCRIPT,
            Language::Python => GUIDE_PYTHON,
            Language::Go => GUIDE_GO,
            Language::Ruby => GUIDE_RUBY,
            Language::Kotlin => GUIDE_KOTLIN,
        }
    }

    /// The server's own settings, offline: rust-analyzer runs build scripts and proc macros from the cargo cache
    /// and fetches nothing.
    fn initialization(self) -> Option<Value> {
        match self {
            Language::Rust => Some(json::object(vec![(
                "cargo",
                json::object(vec![
                    ("buildScripts", json::object(vec![("enable", Value::Bool(true))])),
                    ("extraEnv", json::object(vec![("CARGO_NET_OFFLINE", Value::str("true"))])),
                ]),
            ), ("procMacro", json::object(vec![("enable", Value::Bool(true))]))])),
            _ => None,
        }
    }

    /// The server's process environment: no fetching, whatever the toolchain's own config says.
    fn env(self) -> Option<Value> {
        (self == Language::Rust).then(|| json::object(vec![("CARGO_NET_OFFLINE", Value::str("true"))]))
    }

    /// The toolchain and caches a server reads, where they are on this machine; granted read-only.
    fn toolchain_reads(self, files: &dyn Files, env: &HashMap<String, String>) -> Vec<String> {
        let home = env.get("HOME").map_or("", String::as_str);
        let named = |variable: &str, fallback: &[&str]| match env.get(variable).filter(|dir| !dir.is_empty()) {
            Some(dir) => dir.clone(),
            None => join(&std::iter::once(home).chain(fallback.iter().copied()).collect::<Vec<_>>()),
        };
        let candidates = match self {
            Language::Rust => vec![named("RUSTUP_HOME", &[".rustup"]), join(&[&named("CARGO_HOME", &[".cargo"]), "registry"])],
            Language::Go => vec![named("GOMODCACHE", &["go", "pkg", "mod"])],
            Language::Ruby => vec![named("GEM_HOME", &[".gem"]), named("BUNDLE_PATH", &[".bundle"])],
            Language::Kotlin => vec![join(&[&named("GRADLE_USER_HOME", &[".gradle"]), "caches"])],
            Language::TypeScript | Language::Python => Vec::new(),
        };
        candidates.into_iter().filter(|path| files.exists(path).unwrap_or(false)).collect()
    }
}

/// Whether Kotlin sources sit in the repository at `dir`: a Kotlin source directory, or a Kotlin file at its root.
fn holds_kotlin_sources(files: &dyn Files, dir: &str) -> bool {
    ["src/main/kotlin", "src/test/kotlin"].iter().any(|sources| files.exists(&join(&[dir, sources])).unwrap_or(false))
        || files.list_dir(dir).unwrap_or_default().iter().any(|name| name.ends_with(".kt"))
}

/// The languages a repository's root says it holds, in the order of `Language::ALL`.
pub fn detect(files: &dyn Files, dir: &str) -> Vec<Language> {
    Language::ALL.into_iter().filter(|language| language.holds(files, dir)).collect()
}

/// One language server a run turns on: the language, and where its program is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspServer {
    pub language: Language,
    pub path: String,
}

impl LspServer {
    fn command(&self) -> Vec<Value> {
        std::iter::once(self.path.as_str()).chain(self.language.args().iter().copied()).map(Value::str).collect()
    }
}

/// What a run does about language servers: the languages it found, the servers it turns on, what they are granted,
/// and why none is on when none is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspPlan {
    pub languages: Vec<Language>,
    pub servers: Vec<LspServer>,
    /// The toolchain and cache directories the servers read, read-only.
    pub reads: Vec<String>,
    /// Why no server is on; `None` when at least one is.
    pub unavailable: Option<String>,
}

/// How a result names the language servers of a run: `{"servers": [...], "status": "on" | "unavailable: <why>"}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspReport {
    pub servers: Vec<String>,
    pub status: String,
}

impl LspReport {
    pub fn to_json(&self) -> Value {
        json::object(vec![("servers", Value::Arr(self.servers.iter().map(|server| Value::str(server)).collect())), ("status", Value::str(&self.status))])
    }
}

/// What the run's language servers come to for `client` in the repository at `dir`, or `None` when the repository
/// holds no language the gateway knows. Nothing here fails the run: a client without support, a sandbox that cannot
/// run the machine's programs and a server that is not installed are each a reason the result carries.
pub fn plan(files: &dyn Files, process: &dyn Process, env: &HashMap<String, String>, dir: &str, (client, binary): (&str, &str)) -> Option<LspPlan> {
    let languages = detect(files, dir);
    if languages.is_empty() {
        return None;
    }
    let unavailable = |why: String| Some(LspPlan { languages: languages.clone(), servers: Vec::new(), reads: Vec::new(), unavailable: Some(why) });
    if !RunClient::parse(client).is_some_and(supports) {
        return unavailable(format!("{client} has no language server support"));
    }
    if RunClient::parse(client) == Some(RunClient::Opencode) {
        if let Some(why) = opencode_blocker(process, binary) {
            return unavailable(why);
        }
    }
    if matches!(SandboxBackend::select(env), Ok(SandboxBackend::Sbx)) {
        let host = process.exec("uname", &["-s"], Some(5_000)).ok().filter(|ran| ran.exit_code == 0).map(|ran| ran.stdout.trim().to_string());
        if host.as_deref() != Some("Linux") {
            let host = host.unwrap_or_else(|| "an unknown system".to_string());
            return unavailable(format!("the sandbox runs Linux and this machine is {host}, so its language servers cannot run there"));
        }
    }
    let servers: Vec<LspServer> = languages.iter().filter_map(|language| process.resolve(language.binary()).map(|path| LspServer { language: *language, path })).collect();
    if servers.is_empty() {
        let looked: Vec<&str> = languages.iter().map(|language| language.binary()).collect();
        return unavailable(format!("no language server is installed ({})", looked.join(", ")));
    }
    let mut reads: Vec<String> = servers.iter().flat_map(|server| server.language.toolchain_reads(files, env)).collect();
    reads.dedup();
    Some(LspPlan { languages, servers, reads, unavailable: None })
}

/// Why the installed OpenCode runs no language server, or `None` when it does. OpenCode 2 accepts the `lsp` config and
/// runs no server, offers no language server tool and gives no diagnostics (its migration guide says so), so only
/// a version below 2 is given servers; a version that cannot be read is not assumed to run them.
fn opencode_blocker(process: &dyn Process, binary: &str) -> Option<String> {
    let said = process.exec(binary, &["--version"], Some(5_000)).ok().filter(|ran| ran.exit_code == 0).map(|ran| ran.stdout);
    let version = said.as_deref().and_then(|text| text.split_whitespace().map(|word| word.trim_start_matches('v')).find(|word| word.starts_with(|c: char| c.is_ascii_digit())));
    match version {
        None => Some("opencode's version cannot be read, so it is not assumed to run language servers".to_string()),
        Some(version) if version.split('.').next().and_then(|major| major.parse::<u32>().ok()).is_none_or(|major| major >= 2) => Some(format!("opencode {version} runs no language servers")),
        Some(_) => None,
    }
}

/// Whether the client has language server support the gateway can turn on: OpenCode's `lsp` config and Claude
/// Code's plugins. The others have none.
fn supports(client: RunClient) -> bool {
    client == RunClient::Opencode || client.is_claude()
}

impl LspPlan {
    pub fn is_on(&self) -> bool {
        self.unavailable.is_none()
    }

    pub fn report(&self) -> LspReport {
        LspReport {
            servers: self.servers.iter().map(|server| server.language.binary().to_string()).collect(),
            status: self.unavailable.as_ref().map_or_else(|| "on".to_string(), |why| format!("unavailable: {why}")),
        }
    }

    /// The programs the sandbox may run besides the client's own.
    pub fn run_from(&self) -> Vec<String> {
        self.servers.iter().map(|server| server.path.clone()).collect()
    }

    /// OpenCode's `lsp` member: each server at its own id, with its command, extensions and offline settings.
    fn opencode_entries(&self) -> Value {
        json::object(
            self.servers
                .iter()
                .map(|server| {
                    let language = server.language;
                    let mut entry = vec![
                        ("command", Value::Arr(server.command())),
                        ("extensions", Value::Arr(language.extensions().iter().map(|(extension, _)| Value::str(extension)).collect())),
                    ];
                    entry.extend(language.env().map(|env| ("env", env)));
                    entry.extend(language.initialization().map(|options| ("initialization", options)));
                    (language.opencode_id(), json::object(entry))
                })
                .collect(),
        )
    }

    /// Claude Code's `.lsp.json`: each server at its own name, with the language id of each extension it serves.
    fn claude_servers(&self) -> Value {
        json::object(
            self.servers
                .iter()
                .map(|server| {
                    let language = server.language;
                    let mut entry = vec![
                        ("command", Value::str(&server.path)),
                        ("args", Value::Arr(language.args().iter().map(|arg| Value::str(arg)).collect())),
                        ("extensionToLanguage", json::object(language.extensions().iter().map(|(extension, id)| (*extension, Value::str(id))).collect())),
                    ];
                    entry.extend(language.env().map(|env| ("env", env)));
                    entry.extend(language.initialization().map(|options| ("initializationOptions", options)));
                    (language.binary(), json::object(entry))
                })
                .collect(),
        )
    }
}

/// The text of an OpenCode config with the plan's servers declared under `lsp`. A config that is not an object is an
/// error: written back unchanged it would turn on no server.
pub fn opencode_with_lsp(config: &Value, plan: &LspPlan) -> Result<Value, String> {
    let Value::Obj(object) = config else {
        return Err("the OpenCode config is not an object".to_string());
    };
    let mut changed = object.clone();
    changed.set("lsp", plan.opencode_entries());
    Ok(Value::Obj(changed))
}

/// The variables that turn on OpenCode's language server tool for a run whose config declares servers, and keep it
/// from downloading any.
pub const OPENCODE_LSP_ENV: [(&str, &str); 2] = [("OPENCODE_EXPERIMENTAL_LSP_TOOL", "true"), ("OPENCODE_DISABLE_LSP_DOWNLOAD", "true")];

/// Writes the plugin a Claude Code run loads its language servers from, in the run's home, and returns its
/// directory (what `--plugin-dir` names).
pub fn write_claude_plugin(files: &dyn Files, home: &str, plan: &LspPlan) -> Result<String, String> {
    let dir = join(&[home, CLAUDE_PLUGIN]);
    let manifest = json::object(vec![
        ("name", Value::str("gateway-lsp")),
        ("version", Value::str("1.0.0")),
        ("description", Value::str("The language servers of this run.")),
    ]);
    for (path, text) in [(join(&[&dir, ".claude-plugin", "plugin.json"]), manifest), (join(&[&dir, ".lsp.json"]), plan.claude_servers())] {
        files.write_private(&path, &format!("{}\n", json::pretty(&text))).map_err(|error| format!("claude: cannot write the language server plugin {path}: {}", error.message))?;
    }
    Ok(dir)
}

/// Whether the brief already carries its own guide for the language: a Markdown heading naming `<language> guide`.
fn has_own_guide(brief: &str, language: Language) -> bool {
    let wanted = format!("{} guide", language.name().to_lowercase());
    brief.lines().map(str::trim_start).any(|line| line.starts_with('#') && line.to_lowercase().contains(&wanted))
}

/// The brief with the guides of the repository's languages after it. The repository's own brief always comes first
/// and whole; a language the brief has its own guide for keeps that one; a guide is added only when all of it fits
/// under the brief limit, so the limit holds for the whole. With no brief the guides alone are the brief.
pub fn with_guides(brief: Option<Brief>, languages: &[Language]) -> Option<Brief> {
    let own = brief.as_ref().map_or("", |brief| brief.text.as_str());
    let mut used = own.chars().count();
    let mut text = own.to_string();
    let mut added = false;
    for language in languages.iter().copied().filter(|language| !has_own_guide(own, *language)) {
        let guide = language.guide().trim_end();
        let cost = guide.chars().count() + if text.is_empty() { 0 } else { 2 };
        if used + cost > BRIEF_MAX_CHARS as usize {
            continue;
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(guide);
        used += cost;
        added = true;
    }
    match brief {
        Some(brief) if !added => Some(brief),
        Some(brief) => Some(Brief { text, ..brief }),
        None if added => Some(Brief { file: GUIDES_FILE, text, truncated: false }),
        None => None,
    }
}
