//! Cleanup rules: what is safe to delete, and why.
//!
//! Rules are data, written in TOML, so anyone can add one without touching
//! code. The built-in set lives in `rules/builtin.toml`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scan::Node;

const BUILTIN_RULES: &str = include_str!("../rules/builtin.toml");

/// How safe it is to delete what a rule matches. Ordered from safest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Safety {
    /// Recreated automatically by a tool; deleting it costs only time.
    Safe,
    /// Probably unneeded, but the user should decide.
    Review,
    /// Shown for information and never cleaned.
    Danger,
}

/// What kind of data a rule matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// Compiler or bundler output, such as `target/` or `node_modules/`.
    BuildArtifact,
    /// Downloaded packages kept by a package manager.
    PackageCache,
    /// Temporary files.
    Temp,
    /// Virtual machine or container disk images.
    VirtualDisk,
    /// Anything else.
    Other,
}

/// Which entries a rule applies to. Exactly one of `paths`, `suffix` or
/// `extension` is set; the other fields narrow the match further.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Matcher {
    /// Exact locations, with `~` and `${VAR}` expanded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Directories whose path ends with one of these, such as `target/debug`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suffix: Vec<String>,
    /// Paths relative to the matched directory, one of which must exist,
    /// such as `../package.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<String>,
    /// Names, one of which must exist in a directory above the match, such as
    /// `package-lock.json`. The search stops below the home directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestor_markers: Vec<String>,
    /// Directories, such as `node_modules`, below which nothing matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_inside: Vec<String>,
    /// File extensions without the dot, such as `vhdx`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension: Vec<String>,
    /// Smallest size in bytes that the rule reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_size: Option<u64>,
}

/// One cleanup rule, as written in a rule file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    /// Stable identifier, such as `node-modules`.
    pub id: String,
    /// Short human-readable name.
    pub name: String,
    /// What kind of data the rule matches.
    pub category: Category,
    /// How safe deleting a match is.
    pub safety: Safety,
    /// Whether a tool recreates the data on demand.
    pub regenerable: bool,
    /// Plain-language explanation of why the data can go.
    pub reason: String,
    /// The recommended way to clean, if better than deleting the files.
    #[serde(default)]
    pub how_to_clean: Option<String>,
    /// Which entries the rule applies to.
    #[serde(rename = "match")]
    pub matcher: Matcher,
}

/// A rule file that cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    /// The file is not valid TOML or does not have the rule shape.
    #[error(transparent)]
    Parse(#[from] toml::de::Error),
    /// A rule sets none, or more than one, of `paths`, `suffix` and
    /// `extension`. Carries the rule's id.
    #[error("rule `{0}` must set exactly one of paths, suffix or extension")]
    NoMatcher(String),
    /// A rule file could not be read.
    #[error("cannot read rule file {}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why it could not be read.
        #[source]
        source: std::io::Error,
    },
    /// A rule file was read but its contents are invalid.
    #[error("invalid rule file {}", path.display())]
    InFile {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        source: Box<Self>,
    },
}

#[derive(Deserialize)]
struct RuleFile {
    #[serde(default)]
    rule: Vec<Rule>,
}

/// Parses a TOML rule file (see `rules/builtin.toml` for the format).
///
/// # Errors
///
/// Returns [`RuleError::Parse`] for malformed TOML and
/// [`RuleError::NoMatcher`] for a rule without exactly one match kind.
pub fn parse_rules(text: &str) -> Result<Vec<Rule>, RuleError> {
    let file: RuleFile = toml::from_str(text)?;
    for rule in &file.rule {
        let m = &rule.matcher;
        let kinds = [
            !m.paths.is_empty(),
            !m.suffix.is_empty(),
            !m.extension.is_empty(),
        ];
        if kinds.iter().filter(|k| **k).count() != 1 {
            return Err(RuleError::NoMatcher(rule.id.clone()));
        }
    }
    Ok(file.rule)
}

/// The rules shipped with susuharai.
///
/// # Panics
///
/// Never in a released build: the built-in file is checked by a unit test.
pub fn builtin_rules() -> Vec<Rule> {
    parse_rules(BUILTIN_RULES).expect("built-in rules are valid")
}

/// Reads the given rule files and appends the built-in rules. Rules from the
/// files come first, so they take precedence over the built-in ones.
///
/// # Errors
///
/// Returns [`RuleError::Read`] for a file that cannot be read and
/// [`RuleError::InFile`] for one whose contents are invalid.
pub fn load_rules(files: &[PathBuf]) -> Result<Vec<Rule>, RuleError> {
    let mut rules = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(path).map_err(|source| RuleError::Read {
            path: path.clone(),
            source,
        })?;
        let parsed = parse_rules(&text).map_err(|source| RuleError::InFile {
            path: path.clone(),
            source: Box::new(source),
        })?;
        rules.extend(parsed);
    }
    rules.extend(builtin_rules());
    Ok(rules)
}

/// Values used to expand `~` and `${VAR}` in rule paths.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// The user's home directory, for `~`.
    pub home: Option<PathBuf>,
    /// Environment variables, for `${VAR}`.
    pub vars: HashMap<String, String>,
}

impl Env {
    /// Reads the home directory and environment of the current process.
    pub fn from_system() -> Self {
        Self {
            home: std::env::home_dir(),
            vars: std::env::vars().collect(),
        }
    }

    /// Expands `~` and `${VAR}`. Returns `None` when a value is missing.
    ///
    /// `~` is the home directory only as a whole first component (`~` or
    /// `~/...`); `~other/...` is left as written.
    pub fn expand(&self, pattern: &str) -> Option<PathBuf> {
        let mut out = String::new();
        let mut rest = pattern;
        if let Some(tail) = rest
            .strip_prefix('~')
            .filter(|t| t.is_empty() || t.starts_with(['/', '\\']))
        {
            out.push_str(self.home.as_ref()?.to_str()?);
            rest = tail;
        }
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let end = rest[start..].find('}')? + start;
            out.push_str(self.vars.get(&rest[start + 2..end])?);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(PathBuf::from(out))
    }
}

/// Rules with their paths resolved for one machine.
#[derive(Debug)]
pub struct RuleSet {
    rules: Vec<(Rule, Vec<PathBuf>)>,
    home: Option<PathBuf>,
    /// Rules that can match an entry with a given name (see [`name_key`]),
    /// as indices into `rules`. Trees have millions of entries, so only
    /// these few rules are tried on each.
    by_name: HashMap<String, Vec<usize>>,
    /// The same for rules on file extensions, by extension.
    by_extension: HashMap<String, Vec<usize>>,
}

impl RuleSet {
    /// Resolves the paths of `rules` with `env`. Rules are tried in order,
    /// so earlier rules take precedence.
    pub fn new(rules: Vec<Rule>, env: &Env) -> Self {
        let rules: Vec<(Rule, Vec<PathBuf>)> = rules
            .into_iter()
            .map(|rule| {
                let paths = rule
                    .matcher
                    .paths
                    .iter()
                    .filter_map(|p| env.expand(p))
                    .collect();
                (rule, paths)
            })
            .collect();

        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_extension: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, (rule, paths)) in rules.iter().enumerate() {
            let suffixes = rule.matcher.suffix.iter().map(Path::new);
            for path in paths.iter().map(PathBuf::as_path).chain(suffixes) {
                let name = normal_components(path).pop().unwrap_or_default();
                by_name.entry(name_key(&name)).or_default().push(i);
            }
            for ext in &rule.matcher.extension {
                by_extension.entry(name_key(ext)).or_default().push(i);
            }
        }
        Self {
            rules,
            home: env.home.clone(),
            by_name,
            by_extension,
        }
    }

    /// The rules, in the order they are tried.
    pub fn rules(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().map(|(r, _)| r)
    }

    /// The first rule that matches `node`, if any.
    pub fn match_node(&self, node: &Node) -> Option<&Rule> {
        let Some(name) = node.path.file_name() else {
            // A drive root, or a path ending in `..`: too rare to index.
            return self
                .rules
                .iter()
                .find(|(rule, paths)| matches(rule, paths, self.home.as_deref(), node))
                .map(|(rule, _)| rule);
        };
        let named = self.by_name.get(&name_key(&name.to_string_lossy()));
        let typed = node
            .path
            .extension()
            .and_then(|ext| self.by_extension.get(&name_key(&ext.to_string_lossy())));
        // The lowest index is the rule that comes first.
        named
            .into_iter()
            .chain(typed)
            .flatten()
            .filter(|&&i| {
                let (rule, paths) = &self.rules[i];
                matches(rule, paths, self.home.as_deref(), node)
            })
            .min()
            .map(|&i| &self.rules[i].0)
    }
}

fn matches(rule: &Rule, paths: &[PathBuf], home: Option<&Path>, node: &Node) -> bool {
    let m = &rule.matcher;
    if m.min_size.is_some_and(|min| node.size < min) {
        return false;
    }
    if !m.paths.is_empty() {
        return paths.iter().any(|p| same_path(p, &node.path));
    }
    if !m.suffix.is_empty() {
        return node.is_dir
            && m.suffix.iter().any(|s| ends_with(&node.path, s))
            && (m.markers.is_empty() || m.markers.iter().any(|mk| node.path.join(mk).exists()))
            && !is_inside(&node.path, &m.not_inside)
            && (m.ancestor_markers.is_empty()
                || has_ancestor_marker(&node.path, &m.ancestor_markers, home));
    }
    !node.is_dir
        && node.path.extension().is_some_and(|ext| {
            m.extension
                .iter()
                .any(|e| eq_name(e, &ext.to_string_lossy()))
        })
}

/// `path` made absolute, since a relative one hides the directories above
/// the scanned one.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a directory above `path` ends with one of `dirs`.
fn is_inside(path: &Path, dirs: &[String]) -> bool {
    if dirs.is_empty() {
        return false;
    }
    absolute(path)
        .ancestors()
        .skip(1)
        .any(|above| dirs.iter().any(|d| ends_with(above, d)))
}

/// Whether a directory above `path` contains one of `names`. The home
/// directory counts only when it is the direct parent: a stray file there
/// would otherwise vouch for everything below it.
fn has_ancestor_marker(path: &Path, names: &[String], home: Option<&Path>) -> bool {
    absolute(path)
        .ancestors()
        .skip(1)
        .enumerate()
        .take_while(|(i, above)| *i == 0 || home.is_none_or(|h| !same_path(h, above)))
        .any(|(_, above)| names.iter().any(|n| above.join(n).exists()))
}

/// The names along `path`, with `.` dropped and `..` removing the name
/// before it, so `a/../b` and `b` give the same list.
fn normal_components(path: &Path) -> Vec<String> {
    let mut parts = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::Prefix(p) => parts.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            Component::RootDir | Component::CurDir => {}
        }
    }
    parts
}

fn ends_with(path: &Path, suffix: &str) -> bool {
    let path = normal_components(path);
    let suffix: Vec<&str> = suffix
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    path.len() >= suffix.len()
        && path[path.len() - suffix.len()..]
            .iter()
            .zip(&suffix)
            .all(|(a, b)| eq_name(a, b))
}

/// Whether `path` is `prefix` or lies below it, comparing names the way the
/// platform's file system does.
pub(crate) fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    let (path, prefix) = (normal_components(path), normal_components(prefix));
    path.len() >= prefix.len() && path.iter().zip(&prefix).all(|(a, b)| eq_name(a, b))
}

/// A string that is equal for two paths exactly when [`same_path`] holds,
/// for use as a key.
pub(crate) fn path_key(path: &Path) -> String {
    let parts = normal_components(path);
    name_key(&parts.join("/"))
}

fn same_path(a: &Path, b: &Path) -> bool {
    let (a, b) = (normal_components(a), normal_components(b));
    a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| eq_name(x, y))
}

/// A string that is equal for two names exactly when [`eq_name`] holds.
fn name_key(name: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

/// File names compare case-insensitively on Windows and macOS defaults.
fn eq_name(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dir_node(path: PathBuf, size: u64) -> Node {
        Node {
            path,
            is_dir: true,
            size,
            file_count: 1,
            latest_modified: None,
            children: vec![],
        }
    }

    #[test]
    fn builtin_rules_parse_and_have_unique_ids() {
        let rules = builtin_rules();
        let mut ids: Vec<_> = rules.iter().map(|r| r.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), rules.len());
        assert!(rules.len() >= 5, "only {} built-in rules", rules.len());
    }

    const ONE_RULE: &str = r#"
        [[rule]]
        id = "mine"
        name = "Mine"
        category = "other"
        safety = "review"
        regenerable = false
        reason = "x"
        [rule.match]
        suffix = ["mine"]
    "#;

    #[test]
    fn rule_files_come_before_the_builtin_rules() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mine.toml");
        fs::write(&file, ONE_RULE).unwrap();

        let rules = load_rules(&[file]).unwrap();

        assert_eq!(rules[0].id, "mine");
        assert_eq!(rules.len(), builtin_rules().len() + 1);
    }

    #[test]
    fn the_first_matching_rule_wins_whatever_it_matches_on() {
        let rule = |id: &str, matcher: Matcher| Rule {
            id: id.to_owned(),
            matcher,
            ..builtin_rules().remove(0)
        };
        let by_path = rule(
            "path",
            Matcher {
                paths: vec!["/r/x/../disk.vhdx".to_owned()],
                ..Matcher::default()
            },
        );
        let by_extension = rule(
            "extension",
            Matcher {
                extension: vec!["vhdx".to_owned()],
                ..Matcher::default()
            },
        );
        let node = Node {
            is_dir: false,
            ..dir_node(PathBuf::from("/r/disk.vhdx"), 1)
        };
        let first = |rules: Vec<Rule>| {
            RuleSet::new(rules, &Env::default())
                .match_node(&node)
                .map(|r| r.id.clone())
        };

        assert_eq!(
            first(vec![by_path.clone(), by_extension.clone()]).as_deref(),
            Some("path")
        );
        assert_eq!(
            first(vec![by_extension, by_path]).as_deref(),
            Some("extension")
        );
    }

    #[test]
    fn unreadable_or_invalid_rule_files_name_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        let err = load_rules(std::slice::from_ref(&missing)).unwrap_err();
        assert!(
            matches!(&err, RuleError::Read { path, .. } if *path == missing),
            "{err:?}"
        );

        let broken = dir.path().join("broken.toml");
        fs::write(&broken, "[[rule]").unwrap();
        let err = load_rules(std::slice::from_ref(&broken)).unwrap_err();
        assert!(
            matches!(&err, RuleError::InFile { path, .. } if *path == broken),
            "{err:?}"
        );
        assert!(err.to_string().contains("broken.toml"), "{err}");
    }

    #[test]
    fn parse_errors_are_not_repeated_by_their_source() {
        let err = parse_rules("[[rule]").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("TOML parse error"), "{text}");
        assert!(
            std::error::Error::source(&err).is_none_or(|s| !text.contains(&s.to_string())),
            "the cause is already part of the message: {text}"
        );
    }

    #[test]
    fn rule_without_matcher_is_rejected() {
        let text = r#"
            [[rule]]
            id = "x"
            name = "x"
            category = "other"
            safety = "safe"
            regenerable = true
            reason = "x"
            [rule.match]
        "#;
        assert!(
            matches!(parse_rules(text), Err(RuleError::NoMatcher(id)) if id == "x"),
            "a rule without a matcher must be rejected"
        );
    }

    #[test]
    fn expand_replaces_home_and_variables() {
        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            vars: HashMap::from([("CACHE".into(), "/var/cache".into())]),
        };
        assert_eq!(env.expand("~/.npm"), Some(PathBuf::from("/home/me/.npm")));
        assert_eq!(
            env.expand("${CACHE}/x"),
            Some(PathBuf::from("/var/cache/x"))
        );
        assert_eq!(env.expand("${MISSING}/x"), None);
    }

    #[test]
    fn path_keys_resolve_parent_components() {
        assert_eq!(
            path_key(Path::new("/tmp/a/../b")),
            path_key(Path::new("/tmp/b"))
        );
        assert_ne!(
            path_key(Path::new("/tmp/a/../b")),
            path_key(Path::new("/tmp/a/b"))
        );
        assert_eq!(
            path_key(Path::new("/tmp/./b")),
            path_key(Path::new("/tmp/b"))
        );
    }

    #[test]
    fn tilde_expands_only_as_a_whole_path_component() {
        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            vars: HashMap::new(),
        };
        assert_eq!(env.expand("~"), Some(PathBuf::from("/home/me")));
        assert_eq!(env.expand(r"~\x"), Some(PathBuf::from(r"/home/me\x")));
        assert_eq!(env.expand("~other/x"), Some(PathBuf::from("~other/x")));
    }

    #[test]
    fn rust_target_matches_only_inside_a_cargo_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        fs::create_dir_all(project.join("target/debug")).unwrap();
        fs::write(project.join("Cargo.toml"), "").unwrap();
        let stray = dir.path().join("stray/target/debug");
        fs::create_dir_all(&stray).unwrap();

        let set = RuleSet::new(builtin_rules(), &Env::default());

        let hit = set.match_node(&dir_node(project.join("target/debug"), 1));
        assert_eq!(hit.map(|r| r.id.as_str()), Some("rust-target-profile"));
        assert_eq!(set.match_node(&dir_node(stray, 1)).map(|r| &r.id), None);
        assert_eq!(
            set.match_node(&dir_node(project.join("target"), 1))
                .map(|r| &r.id),
            None
        );
    }

    #[test]
    fn path_rule_matches_expanded_location() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            home: Some(dir.path().to_path_buf()),
            vars: HashMap::new(),
        };
        let set = RuleSet::new(builtin_rules(), &env);

        let hit = set.match_node(&dir_node(dir.path().join(".nuget/packages"), 1));
        assert_eq!(hit.map(|r| r.id.as_str()), Some("nuget-cache"));
    }

    /// Every location of every path rule is matched by that rule, so no
    /// earlier rule shadows it.
    #[test]
    fn every_path_rule_matches_its_own_locations() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            home: Some(dir.path().join("home")),
            vars: ["LOCALAPPDATA", "TEMP"]
                .map(|v| (v.to_owned(), dir.path().join(v).display().to_string()))
                .into(),
        };
        let set = RuleSet::new(builtin_rules(), &env);
        for rule in builtin_rules() {
            for pattern in &rule.matcher.paths {
                let path = env.expand(pattern).unwrap();
                let hit = set.match_node(&dir_node(path, u64::MAX));
                assert_eq!(hit.map(|r| &r.id), Some(&rule.id), "{pattern}");
            }
        }
    }

    #[test]
    fn new_package_caches_are_known() {
        let ids: Vec<String> = builtin_rules().into_iter().map(|r| r.id).collect();
        for id in [
            "gradle-cache",
            "maven-repository",
            "pip-cache",
            "go-module-cache",
            "go-build-cache",
            "cargo-registry",
            "yarn-cache",
            "pnpm-store",
            "xcode-derived-data",
            "xcode-device-support",
            "docker-desktop-disk",
            "docker-engine-data",
        ] {
            assert!(ids.iter().any(|i| i == id), "missing rule {id}");
        }
    }

    /// Something stops working until the user acts, or data may be lost, so
    /// these are never cleaned by default.
    #[test]
    fn data_that_is_not_restored_automatically_needs_review() {
        let rules = builtin_rules();
        for id in [
            "maven-repository",
            "node-modules",
            "nuget-cache",
            "pnpm-store",
            "python-venv",
        ] {
            let rule = rules.iter().find(|r| r.id == id).unwrap();
            assert_eq!(rule.safety, Safety::Review, "{id}");
        }
    }

    #[test]
    fn node_modules_match_only_in_projects() {
        let cases = [
            (
                &["web/package.json", "web/package-lock.json"][..],
                "web/node_modules",
                true,
            ),
            // A workspace package: the lock file is at the root.
            (
                &["mono/pnpm-lock.yaml", "mono/apps/a/package.json"],
                "mono/apps/a/node_modules",
                true,
            ),
            (
                &["repo/.git/HEAD", "repo/package.json"],
                "repo/node_modules",
                true,
            ),
            // An installed app or editor extension.
            (
                &["App/resources/app/package.json"],
                "App/resources/app/node_modules",
                false,
            ),
            // A global tool whose package ships its lock file.
            (
                &[
                    "npm/node_modules/tool/package.json",
                    "npm/node_modules/tool/yarn.lock",
                ],
                "npm/node_modules/tool/node_modules",
                false,
            ),
            // A stray lock file in the home directory.
            (
                &["package-lock.json", "App/package.json"],
                "App/node_modules",
                false,
            ),
        ];
        for (files, dir, matched) in cases {
            let id = if matched { "node-modules" } else { "" };
            assert_eq!(match_in_tree(files, dir), id, "{dir}");
        }
    }

    #[test]
    fn build_output_shipped_inside_node_modules_is_kept() {
        for (file, dir) in [
            ("Cargo.toml", "target/release"),
            ("build.gradle", "build"),
            ("pom.xml", "target"),
            ("package.json", ".next"),
        ] {
            let package = "app/node_modules/pkg";
            let files = [format!("{package}/{file}"), format!("{package}/yarn.lock")];
            let files = files.each_ref().map(String::as_str);
            assert_eq!(
                match_in_tree(&files, &format!("{package}/{dir}")),
                "",
                "{dir}"
            );
        }
    }

    #[test]
    fn browser_caches_kept_apart_from_the_profile_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env {
            home: Some(dir.path().to_path_buf()),
            vars: HashMap::new(),
        };
        let set = RuleSet::new(builtin_rules(), &env);
        for cache in [".cache/google-chrome", "Library/Caches/Google/Chrome"] {
            let hit = set.match_node(&dir_node(dir.path().join(cache), 1));
            assert_eq!(
                hit.map(|r| r.id.as_str()),
                Some("browser-cache-dir"),
                "{cache}"
            );
        }
    }

    /// Creates `files` under a temp dir and returns the id of the rule that
    /// matches `dir`, or an empty string.
    fn match_in_tree(files: &[&str], dir: &str) -> String {
        let root = tempfile::tempdir().unwrap();
        for f in files {
            let path = root.path().join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let path = root.path().join(dir);
        fs::create_dir_all(&path).unwrap();
        // Files above the temp dir must not influence the result.
        let env = Env {
            home: Some(root.path().to_path_buf()),
            vars: HashMap::new(),
        };
        let set = RuleSet::new(builtin_rules(), &env);
        set.match_node(&dir_node(path, 1))
            .map_or_else(String::new, |r| r.id.clone())
    }

    #[test]
    fn project_outputs_match_only_next_to_their_project_file() {
        let cases = [
            (
                &["app/build.gradle.kts"][..],
                "app/build",
                "gradle-build-output",
            ),
            (&["app/pom.xml"], "app/target", "maven-target"),
            (&["py/.venv/pyvenv.cfg"], "py/.venv", "python-venv"),
            (
                &["web/package.json", "web/yarn.lock"],
                "web/.next",
                "js-framework-cache",
            ),
            (
                &["web/package.json", "web/yarn.lock"],
                "web/.angular/cache",
                "js-framework-cache",
            ),
            (
                &["Chrome/User Data/Default/Preferences"],
                "Chrome/User Data/Default/Cache/Cache_Data",
                "chromium-cache",
            ),
            (
                &["Chrome/User Data/Profile 1/Preferences"],
                "Chrome/User Data/Profile 1/Code Cache",
                "chromium-cache",
            ),
            (
                &["Firefox/Profiles/x.default/startupCache/a"],
                "Firefox/Profiles/x.default/cache2",
                "firefox-cache",
            ),
        ];
        for (files, dir, id) in cases {
            assert_eq!(match_in_tree(files, dir), id, "{dir}");
        }
        for dir in [
            "app/build",
            "app/target",
            "py/.venv",
            "web/.next",
            "x/cache2",
        ] {
            assert_eq!(match_in_tree(&[], dir), "", "{dir} without a marker");
        }
    }

    #[test]
    fn min_size_filters_small_files() {
        let set = RuleSet::new(builtin_rules(), &Env::default());
        let mut disk = dir_node(PathBuf::from("/vm/disk.vhdx"), 1024);
        disk.is_dir = false;
        assert_eq!(set.match_node(&disk).map(|r| &r.id), None);

        disk.size = 20 * 1024 * 1024 * 1024;
        assert_eq!(
            set.match_node(&disk).map(|r| r.id.as_str()),
            Some("virtual-disk")
        );
    }
}
