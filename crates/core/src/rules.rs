use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scan::Node;

const BUILTIN_RULES: &str = include_str!("../rules/builtin.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Safety {
    Safe,
    Review,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    BuildArtifact,
    PackageCache,
    Temp,
    VirtualDisk,
    Other,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Matcher {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suffix: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub category: Category,
    pub safety: Safety,
    pub regenerable: bool,
    pub reason: String,
    #[serde(default)]
    pub how_to_clean: Option<String>,
    #[serde(rename = "match")]
    pub matcher: Matcher,
}

#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("invalid rule file: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("rule `{0}` must set exactly one of paths, suffix or extension")]
    NoMatcher(String),
}

#[derive(Deserialize)]
struct RuleFile {
    #[serde(default)]
    rule: Vec<Rule>,
}

/// Parses a TOML rule file (see `rules/builtin.toml` for the format).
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

pub fn builtin_rules() -> Vec<Rule> {
    parse_rules(BUILTIN_RULES).expect("built-in rules are valid")
}

/// Values used to expand `~` and `${VAR}` in rule paths.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub home: Option<PathBuf>,
    pub vars: HashMap<String, String>,
}

impl Env {
    pub fn from_system() -> Self {
        Self {
            home: std::env::home_dir(),
            vars: std::env::vars().collect(),
        }
    }

    /// Expands `~` and `${VAR}`. Returns `None` when a value is missing.
    pub fn expand(&self, pattern: &str) -> Option<PathBuf> {
        let mut out = String::new();
        let mut rest = pattern;
        if let Some(tail) = rest.strip_prefix('~') {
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
pub struct RuleSet {
    rules: Vec<(Rule, Vec<PathBuf>)>,
}

impl RuleSet {
    pub fn new(rules: Vec<Rule>, env: &Env) -> Self {
        let rules = rules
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
        Self { rules }
    }

    pub fn rules(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().map(|(r, _)| r)
    }

    /// The first rule that matches `node`, if any.
    pub fn match_node(&self, node: &Node) -> Option<&Rule> {
        self.rules
            .iter()
            .find(|(rule, paths)| matches(rule, paths, node))
            .map(|(rule, _)| rule)
    }
}

fn matches(rule: &Rule, paths: &[PathBuf], node: &Node) -> bool {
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
            && (m.markers.is_empty() || m.markers.iter().any(|mk| node.path.join(mk).exists()));
    }
    !node.is_dir
        && node.path.extension().is_some_and(|ext| {
            m.extension
                .iter()
                .any(|e| eq_name(e, &ext.to_string_lossy()))
        })
}

fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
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

fn same_path(a: &Path, b: &Path) -> bool {
    let (a, b) = (normal_components(a), normal_components(b));
    a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| eq_name(x, y))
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
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), rules.len());
        assert!(rules.len() >= 5);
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
        assert!(matches!(parse_rules(text), Err(RuleError::NoMatcher(id)) if id == "x"));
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
        assert!(set.match_node(&dir_node(stray, 1)).is_none());
        assert!(
            set.match_node(&dir_node(project.join("target"), 1))
                .is_none()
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

    #[test]
    fn min_size_filters_small_files() {
        let set = RuleSet::new(builtin_rules(), &Env::default());
        let mut disk = dir_node(PathBuf::from("/vm/disk.vhdx"), 1024);
        disk.is_dir = false;
        assert!(set.match_node(&disk).is_none());

        disk.size = 20 * 1024 * 1024 * 1024;
        assert_eq!(
            set.match_node(&disk).map(|r| r.id.as_str()),
            Some("virtual-disk")
        );
    }
}
