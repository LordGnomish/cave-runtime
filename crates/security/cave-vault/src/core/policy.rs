// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use crate::error::{VaultError, VaultResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    Create,
    Read,
    Update,
    Delete,
    List,
    Sudo,
    Deny,
    Patch,
}

impl Capability {
    /// As it is written in a policy.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Read => "read",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::List => "list",
            Self::Sudo => "sudo",
            Self::Deny => "deny",
            Self::Patch => "patch",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "create" => Some(Self::Create),
            "read" => Some(Self::Read),
            "update" => Some(Self::Update),
            "delete" => Some(Self::Delete),
            "list" => Some(Self::List),
            "sudo" => Some(Self::Sudo),
            "deny" => Some(Self::Deny),
            "patch" => Some(Self::Patch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PolicyRule {
    pub path: String,
    pub capabilities: Vec<Capability>,
    /// Cite: openbao `vault/policy.go:139` (`AllowedParametersHCL`).
    /// Whitelist of request body parameters; if non-empty, only these
    /// keys may appear in a write.
    #[serde(default)]
    pub allowed_parameters: Vec<String>,
    /// Cite: openbao `vault/policy.go:140` (`DeniedParametersHCL`).
    /// Blacklist of request body parameters; takes precedence over
    /// `allowed_parameters`.
    #[serde(default)]
    pub denied_parameters: Vec<String>,
    /// Cite: openbao `vault/policy.go:141` (`RequiredParametersHCL`).
    /// Mandatory request body parameters.
    #[serde(default)]
    pub required_parameters: Vec<String>,
    /// Cite: openbao `vault/policy.go:137` (`MinWrappingTTLHCL`).
    /// Minimum response-wrap TTL in seconds for matching paths.
    #[serde(default)]
    pub min_wrapping_ttl_seconds: i64,
}

impl PolicyRule {
    /// Whether the rule is about `path`. A `*` at the end stands for any rest,
    /// a `+` between slashes for one name.
    pub fn matches(&self, path: &str) -> bool {
        let (pattern, any_rest) = match self.path.strip_suffix('*') {
            Some(pattern) => (pattern, true),
            None => (self.path.as_str(), false),
        };
        if !pattern.split('/').any(|name| name == "+") {
            return if any_rest {
                path.starts_with(pattern)
            } else {
                path == pattern
            };
        }
        let mut names = path.split('/');
        let mut wanted = pattern.split('/').peekable();
        while let Some(want) = wanted.next() {
            let Some(name) = names.next() else {
                return false;
            };
            let fits = if any_rest && wanted.peek().is_none() {
                return name.starts_with(want) || want == "+";
            } else {
                want == "+" || want == name
            };
            if !fits {
                return false;
            }
        }
        names.next().is_none()
    }

    /// The order of the rules that match one path: the greatest decides. The
    /// rule for just that path comes first, then the one whose first `*` or
    /// `+` is furthest to the right.
    fn closeness(&self) -> (bool, usize, bool, std::cmp::Reverse<usize>, usize, &str) {
        let any_rest = self.path.ends_with('*');
        let mut wild = None;
        let mut start = 0;
        let mut any_names = 0;
        for name in self.path.split('/') {
            if name == "+" {
                any_names += 1;
                wild = wild.or(Some(start));
            }
            start += name.len() + 1;
        }
        let wild = wild.or(any_rest.then(|| self.path.len() - 1));
        (
            wild.is_none(),
            wild.unwrap_or(self.path.len()),
            !any_rest,
            std::cmp::Reverse(any_names),
            self.path.len(),
            &self.path,
        )
    }

    /// Whether the rule says nothing about the request but its path.
    pub fn is_unconstrained(&self) -> bool {
        self.allowed_parameters.is_empty()
            && self.denied_parameters.is_empty()
            && self.required_parameters.is_empty()
            && self.min_wrapping_ttl_seconds == 0
    }

    pub fn allows(&self, cap: &Capability) -> bool {
        if self.capabilities.contains(&Capability::Deny) {
            return false;
        }
        self.capabilities.contains(cap)
    }

    /// Cite: openbao `vault/acl.go::AllowOperation` parameter check —
    /// the request body keys are validated against `required` /
    /// `allowed` / `denied`. Returns `Ok(())` when allowed, otherwise
    /// `Err(reason)` describing the first failure.
    pub fn check_parameters<I>(&self, body_keys: I) -> Result<(), String>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let keys: Vec<String> = body_keys
            .into_iter()
            .map(|s| s.as_ref().to_string())
            .collect();

        // Required: every required key must be present.
        for req in &self.required_parameters {
            if !keys.iter().any(|k| k == req) {
                return Err(format!("missing required parameter: {}", req));
            }
        }

        for k in &keys {
            // Denied takes precedence over allowed.
            if self.denied_parameters.iter().any(|d| d == k || d == "*") {
                return Err(format!("parameter '{}' is denied", k));
            }
        }

        if !self.allowed_parameters.is_empty() && !self.allowed_parameters.iter().any(|a| a == "*")
        {
            for k in &keys {
                if !self.allowed_parameters.iter().any(|a| a == k) {
                    return Err(format!("parameter '{}' is not in allowed_parameters", k));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Policy {
    pub name: String,
    pub rules: Vec<PolicyRule>,
    pub raw: String,
}

impl Policy {
    /// Parse HCL ACL policy. Mirrors openbao
    /// `vault/policy.go:253` (ParseACLPolicy) + `:302` (parsePaths). Strips
    /// `# …` and `// …` line comments before regex extraction so reviewer-
    /// friendly policies parse cleanly.
    pub fn parse(name: &str, hcl: &str) -> VaultResult<Self> {
        let stripped = strip_hcl_comments(hcl);
        let mut rules = Vec::new();
        let cap_re = regex::Regex::new(r#"capabilities\s*=\s*\[([^\]]*)\]"#)
            .map_err(|e| VaultError::Internal(e.to_string()))?;
        let required_re = regex::Regex::new(r#"required_parameters\s*=\s*\[([^\]]*)\]"#)
            .map_err(|e| VaultError::Internal(e.to_string()))?;
        let min_wrap_re = regex::Regex::new(r#"min_wrapping_ttl\s*=\s*"?([0-9]+)([smhd]?)"?"#)
            .map_err(|e| VaultError::Internal(e.to_string()))?;

        let comment_re = regex::Regex::new(r#"\bcomment\s*=\s*"[^"]*""#)
            .map_err(|e| VaultError::Internal(e.to_string()))?;

        for (path, body) in extract_path_blocks(name, &stripped)? {
            let body = comment_re.replace_all(&body, "");
            let body = &*body;
            for setting in settings(body) {
                if !SETTINGS.contains(&setting) {
                    return Err(VaultError::InvalidRequest(format!(
                        "policy `{name}`: `{path}`: this server does not know `{setting}`"
                    )));
                }
            }
            let mut capabilities = Vec::new();
            if let Some(cap_match) = cap_re.captures(body) {
                for cap_str in split_csv_keep_quoted(&cap_match[1]) {
                    let cap_str = cap_str.trim().trim_matches('"').trim();
                    if cap_str.is_empty() {
                        continue;
                    }
                    let Some(cap) = Capability::from_str(cap_str) else {
                        return Err(VaultError::InvalidRequest(format!(
                            "policy `{name}`: there is no capability `{cap_str}`"
                        )));
                    };
                    capabilities.push(cap);
                }
            } else {
                return Err(VaultError::InvalidRequest(format!(
                    "policy `{name}`: `{path}` has no list of capabilities"
                )));
            }

            let allowed_parameters = extract_inner_block(body, "allowed_parameters")
                .map(|inner| extract_param_keys(name, &inner))
                .transpose()?
                .unwrap_or_default();
            let denied_parameters = extract_inner_block(body, "denied_parameters")
                .map(|inner| extract_param_keys(name, &inner))
                .transpose()?
                .unwrap_or_default();
            let required_parameters = required_re
                .captures(body)
                .map(|m| {
                    split_csv_keep_quoted(&m[1])
                        .into_iter()
                        .map(|s| s.trim().trim_matches('"').trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let min_wrapping_ttl_seconds = min_wrap_re
                .captures(body)
                .map(|m| {
                    let n: i64 = m[1].parse().unwrap_or(0);
                    let unit = m.get(2).map(|x| x.as_str()).unwrap_or("");
                    match unit {
                        "m" => n * 60,
                        "h" => n * 3600,
                        "d" => n * 86_400,
                        _ => n,
                    }
                })
                .unwrap_or(0);

            rules.push(PolicyRule {
                path,
                capabilities,
                allowed_parameters,
                denied_parameters,
                required_parameters,
                min_wrapping_ttl_seconds,
            });
        }
        Ok(Policy {
            name: name.to_string(),
            rules,
            raw: hcl.to_string(),
        })
    }

    /// Refuses a policy that this server would not keep as it is written, for
    /// when somebody writes it.
    pub fn refuse_what_is_not_kept(&self) -> VaultResult<()> {
        for rule in &self.rules {
            let reason = if rule.min_wrapping_ttl_seconds > 0 {
                "this server does not wrap its answers, so there is no `min_wrapping_ttl`"
            } else if rule.path.contains("{{") {
                "this server fills in no templates"
            } else if rule.path.contains("+*") {
                "`+*` is not a pattern"
            } else {
                continue;
            };
            return Err(VaultError::InvalidRequest(format!(
                "policy `{}`: `{}`: {reason}",
                self.name, rule.path
            )));
        }
        Ok(())
    }

    pub fn allows(&self, path: &str, cap: &Capability) -> bool {
        !deciding(self.rules.iter(), path, cap).is_empty()
    }
}

/// The rules that allow `cap` on `path`: those with the closest path of all
/// that match, unless one of them has `deny`. For a list, `path` and `path/`
/// are the same.
fn deciding<'a>(
    rules: impl Iterator<Item = &'a PolicyRule>,
    path: &str,
    cap: &Capability,
) -> Vec<&'a PolicyRule> {
    let directory = (*cap == Capability::List && !path.ends_with('/')).then(|| format!("{path}/"));
    let is_about = |rule: &&PolicyRule| {
        rule.matches(path) || directory.as_ref().is_some_and(|path| rule.matches(path))
    };
    let mut closest: Vec<&PolicyRule> = Vec::new();
    for rule in rules.filter(is_about) {
        match closest
            .first()
            .map(|known| rule.closeness().cmp(&known.closeness()))
        {
            Some(std::cmp::Ordering::Less) => {}
            Some(std::cmp::Ordering::Equal) => closest.push(rule),
            Some(std::cmp::Ordering::Greater) | None => closest = vec![rule],
        }
    }
    let is_shut = |rule: &&PolicyRule| rule.capabilities.contains(&Capability::Deny);
    if closest.iter().any(is_shut) {
        return Vec::new();
    }
    closest.retain(|rule| rule.allows(cap));
    closest
}

#[derive(Default)]
pub struct PolicyStore {
    policies: HashMap<String, Policy>,
}

impl PolicyStore {
    pub fn new() -> Self {
        let mut store = Self::default();
        store.policies.insert("root".to_string(), Policy {
            name: "root".to_string(),
            rules: vec![PolicyRule {
                path: "*".to_string(),
                capabilities: vec![Capability::Create, Capability::Read, Capability::Update,
                    Capability::Delete, Capability::List, Capability::Sudo],
                ..Default::default()
            }],
            raw: r#"path "*" { capabilities = ["create", "read", "update", "delete", "list", "sudo"] }"#.to_string(),
        });
        store.policies.insert(
            "default".to_string(),
            Policy {
                name: "default".to_string(),
                rules: vec![
                    PolicyRule {
                        path: "auth/token/lookup-self".to_string(),
                        capabilities: vec![Capability::Read],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "auth/token/renew-self".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "auth/token/revoke-self".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/capabilities-self".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/wrapping/*".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "cubbyhole/*".to_string(),
                        capabilities: vec![
                            Capability::Create,
                            Capability::Read,
                            Capability::Update,
                            Capability::Delete,
                            Capability::List,
                        ],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/leases/lookup".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/leases/renew".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/renew".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/tools/hash".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "sys/tools/random/*".to_string(),
                        capabilities: vec![Capability::Update],
                        ..Default::default()
                    },
                    PolicyRule {
                        path: "identity/oidc/provider/+/userinfo".to_string(),
                        capabilities: vec![Capability::Read, Capability::Update],
                        ..Default::default()
                    },
                ],
                raw: String::new(),
            },
        );
        store
    }

    pub fn get(&self, name: &str) -> Option<&Policy> {
        self.policies.get(name)
    }

    pub fn put(&mut self, policy: Policy) {
        self.policies.insert(policy.name.clone(), policy);
    }

    pub fn delete(&mut self, name: &str) -> bool {
        if name == "root" || name == "default" {
            return false;
        }
        self.policies.remove(name).is_some()
    }

    pub fn list(&self) -> Vec<String> {
        let mut names: Vec<String> = self.policies.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn check(&self, policy_names: &[String], path: &str, cap: &Capability) -> bool {
        if policy_names.contains(&"root".to_string()) {
            return true;
        }
        !self.rules_for(policy_names, path, cap).is_empty()
    }

    /// The rules of all these policies that allow `cap` on `path`. Empty: none
    /// does. The policy `root` allows everything and has the rule for it.
    pub fn rules_for(
        &self,
        policy_names: &[String],
        path: &str,
        cap: &Capability,
    ) -> Vec<&PolicyRule> {
        if policy_names.iter().any(|name| name == "root") {
            let root = self.policies.get("root");
            return root.map_or_else(Vec::new, |root| root.rules.iter().collect());
        }
        let held = policy_names
            .iter()
            .filter_map(|name| self.policies.get(name));
        deciding(held.flat_map(|policy| &policy.rules), path, cap)
    }
}

/// What a rule can have.
const SETTINGS: [&str; 5] = [
    "allowed_parameters",
    "capabilities",
    "denied_parameters",
    "min_wrapping_ttl",
    "required_parameters",
];

/// The names in the body of a rule that have a value or a block, as they are
/// written: with their quotation marks, if they have some.
fn settings(body: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let (mut depth, mut start, mut in_text) = (0, None, false);
    let mut last = None;
    for (i, c) in body.char_indices() {
        let is_part = in_text || c == '"' || c == '_' || c == '-' || c.is_alphanumeric();
        if c == '"' {
            in_text = !in_text;
        }
        if is_part {
            start = start.or(Some(i));
            continue;
        }
        if let Some(start) = start.take() {
            last = Some(&body[start..i]);
        }
        let begins_a_value = matches!(c, '=' | '{');
        if begins_a_value && depth == 0 {
            // `name = {` has one name, and nothing is between the two signs.
            found.extend(last.take());
        }
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                last = None;
            }
            _ => {}
        }
    }
    found
}

/// Walk an HCL document and yield `(path, body)` for every
/// `path "<x>" { … }` block. Brace-aware so nested `{ … }` blocks
/// (e.g. `denied_parameters = { … }`) don't truncate the body.
///
/// Anything else in the document is an error: a rule that is left out is
/// missed by nobody until it was needed.
fn extract_path_blocks(name: &str, hcl: &str) -> VaultResult<Vec<(String, String)>> {
    let not_read = || {
        VaultError::InvalidRequest(format!(
            "policy `{name}`: only `path \"…\" {{ … }}` is understood"
        ))
    };
    let path_header = regex::Regex::new(r#"path\s+"([^"]+)"\s*\{"#).expect("static regex");
    let mut out = Vec::new();
    let bytes = hcl.as_bytes();
    let mut cursor = 0usize;
    while let Some(m) = path_header.find_at(hcl, cursor) {
        if !hcl[cursor..m.start()].trim().is_empty() {
            return Err(not_read());
        }
        let header_end = m.end();
        let path = path_header
            .captures(&hcl[m.start()..])
            .and_then(|c| c.get(1))
            .map(|g| g.as_str().to_string())
            .unwrap_or_default();

        // Walk forward from header_end balancing braces. The header_end
        // is positioned right after the opening `{` of the path block.
        let mut depth: i32 = 1;
        let mut idx = header_end;
        while idx < bytes.len() && depth > 0 {
            match bytes[idx] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            idx += 1;
        }
        if depth == 0 {
            // body is exclusive of the closing brace
            let body = &hcl[header_end..idx - 1];
            out.push((path, body.to_string()));
            cursor = idx;
        } else {
            return Err(not_read());
        }
    }
    if !hcl[cursor..].trim().is_empty() {
        return Err(not_read());
    }
    Ok(out)
}

/// Locate `<key> = { … }` inside a path body and return the inner text.
/// Brace-aware so further nested blocks don't truncate.
fn extract_inner_block(body: &str, key: &str) -> Option<String> {
    let header =
        regex::Regex::new(&format!(r#"{key}\s*=\s*\{{"#, key = regex::escape(key))).ok()?;
    let m = header.find(body)?;
    let header_end = m.end();
    let bytes = body.as_bytes();
    let mut depth: i32 = 1;
    let mut idx = header_end;
    while idx < bytes.len() && depth > 0 {
        match bytes[idx] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        idx += 1;
    }
    if depth == 0 {
        Some(body[header_end..idx - 1].to_string())
    } else {
        None
    }
}

/// Strip `# …` and `// …` line comments from an HCL document. Preserves
/// in-string `#` characters by toggling on `"` boundaries.
fn strip_hcl_comments(hcl: &str) -> String {
    let mut out = String::with_capacity(hcl.len());
    let mut in_string = false;
    let mut prev = '\0';
    let mut iter = hcl.chars().peekable();
    while let Some(c) = iter.next() {
        if c == '"' && prev != '\\' {
            in_string = !in_string;
            out.push(c);
            prev = c;
            continue;
        }
        if !in_string {
            if c == '#' {
                while let Some(&n) = iter.peek() {
                    if n == '\n' {
                        break;
                    }
                    iter.next();
                }
                continue;
            }
            if c == '/' && iter.peek() == Some(&'/') {
                iter.next();
                while let Some(&n) = iter.peek() {
                    if n == '\n' {
                        break;
                    }
                    iter.next();
                }
                continue;
            }
        }
        out.push(c);
        prev = c;
    }
    out
}

/// Split a CSV-style HCL list, respecting `"…"` quoting (so values
/// containing commas don't split incorrectly).
fn split_csv_keep_quoted(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in input.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            ',' if !in_quotes => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Extract parameter keys from an HCL map body. Each entry has the form
/// `"key" = []`. A list of values is refused: the values are not compared.
fn extract_param_keys(name: &str, body: &str) -> VaultResult<Vec<String>> {
    let key_re = regex::Regex::new(r#""([^"]+)"\s*=\s*\[([^\]]*)\]"#).expect("static regex");
    key_re
        .captures_iter(body)
        .map(|c| {
            if c[2].trim().is_empty() {
                Ok(c[1].to_string())
            } else {
                Err(VaultError::InvalidRequest(format!(
                    "policy `{name}`: the values of the parameter `{}` cannot be limited",
                    &c[1]
                )))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_policy_parse() {
        let hcl = r#"
path "secret/*" {
  capabilities = ["read", "list"]
}
path "secret/admin/*" {
  capabilities = ["create", "read", "update", "delete", "list"]
}
"#;
        let policy = Policy::parse("test", hcl).unwrap();
        assert_eq!(policy.rules.len(), 2);
        assert!(policy.allows("secret/foo", &Capability::Read));
        assert!(policy.allows("secret/foo", &Capability::List));
        assert!(!policy.allows("secret/foo", &Capability::Create));
        assert!(policy.allows("secret/admin/foo", &Capability::Create));
    }

    #[test]
    fn test_policy_store_root_allows_all() {
        let store = PolicyStore::new();
        let policies = vec!["root".to_string()];
        assert!(store.check(&policies, "anything/path", &Capability::Delete));
        assert!(store.check(&policies, "sys/seal", &Capability::Sudo));
    }

    #[test]
    fn test_policy_deny() {
        let policy = Policy {
            name: "test".to_string(),
            rules: vec![PolicyRule {
                path: "secret/forbidden".to_string(),
                capabilities: vec![Capability::Deny],
                ..Default::default()
            }],
            raw: String::new(),
        };
        assert!(!policy.allows("secret/forbidden", &Capability::Read));
    }

    #[test]
    fn test_policy_allows_matching_path() {
        let policy = Policy {
            name: "p".into(),
            rules: vec![PolicyRule {
                path: "secret/data/myapp".into(),
                capabilities: vec![Capability::Read, Capability::Update],
                ..Default::default()
            }],
            raw: String::new(),
        };
        assert!(policy.allows("secret/data/myapp", &Capability::Read));
        assert!(policy.allows("secret/data/myapp", &Capability::Update));
        assert!(!policy.allows("secret/data/myapp", &Capability::Delete));
        assert!(!policy.allows("secret/data/other", &Capability::Read));
    }

    #[test]
    fn test_policy_deny_overrides() {
        // A rule with Deny in capabilities must reject all caps regardless of others.
        let r = PolicyRule {
            path: "secret/x".into(),
            capabilities: vec![Capability::Read, Capability::Deny],
            ..Default::default()
        };
        assert!(!r.allows(&Capability::Read));
        assert!(!r.allows(&Capability::Update));
    }

    #[test]
    fn test_root_policy_allows_all() {
        let store = PolicyStore::new();
        let names = vec!["root".to_string()];
        // Any path, any cap should be allowed for the root policy.
        assert!(store.check(&names, "v1/secret/data/anything", &Capability::Delete));
        assert!(store.check(&names, "sys/seal", &Capability::Sudo));
        assert!(store.check(&names, "auth/token/revoke", &Capability::Update));
    }

    #[test]
    fn test_policy_glob_suffix_match() {
        let r = PolicyRule {
            path: "kv/data/*".into(),
            capabilities: vec![Capability::Read],
            ..Default::default()
        };
        assert!(r.matches("kv/data/foo"));
        assert!(r.matches("kv/data/foo/bar"));
        assert!(!r.matches("kv/metadata/foo"));
    }

    #[test]
    fn test_policy_plus_segment_match() {
        // `+` matches a single segment without slashes.
        let r = PolicyRule {
            path: "kv/data/+".into(),
            capabilities: vec![Capability::Read],
            ..Default::default()
        };
        assert!(r.matches("kv/data/foo"));
        assert!(!r.matches("kv/data/foo/bar"));
    }

    #[test]
    fn test_policy_check_required_parameters() {
        let r = PolicyRule {
            path: "auth/x".into(),
            capabilities: vec![Capability::Update],
            required_parameters: vec!["username".into()],
            ..Default::default()
        };
        assert!(r.check_parameters(["username"]).is_ok());
        assert!(r.check_parameters(["password"]).is_err());
    }

    #[test]
    fn test_policy_store_default_includes_default() {
        let store = PolicyStore::new();
        let names = store.list();
        assert!(names.contains(&"root".to_string()));
        assert!(names.contains(&"default".to_string()));
    }

    #[test]
    fn test_policy_store_root_default_undeletable() {
        let mut store = PolicyStore::new();
        assert!(!store.delete("root"));
        assert!(!store.delete("default"));
    }

    #[test]
    fn test_policy_capability_from_str_all_variants() {
        for s in [
            "create", "read", "update", "delete", "list", "sudo", "deny", "patch",
        ] {
            assert!(Capability::from_str(s).is_some(), "missing {s}");
        }
        assert!(Capability::from_str("invalid").is_none());
    }
}
