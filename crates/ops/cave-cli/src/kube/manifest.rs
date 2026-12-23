// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Files with objects of Kubernetes, in YAML or JSON.

use super::kinds::Kind;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};

/// An object of a manifest, and where it belongs.
#[derive(Debug)]
pub struct Manifest {
    pub kind: &'static Kind,
    /// `default` where it names none; empty for a kind that is in none.
    pub namespace: String,
    pub name: String,
    pub object: Value,
}

impl Manifest {
    /// `deployment.apps/web`
    pub fn title(&self) -> String {
        format!("{}/{}", self.kind.singular(), self.name)
    }

    pub fn path(&self) -> String {
        self.kind.path_of(&self.namespace, &self.name)
    }
}

/// The objects in the files: `-` is the standard input, and of a directory it
/// is every file that ends with `.yaml`, `.yml` or `.json`.
///
/// `namespace` is the one of the command line. An object may not name another.
pub fn read(filenames: &[String], namespace: Option<&str>) -> Result<Vec<Manifest>> {
    let mut found = Vec::new();
    for filename in filenames {
        for (name, text) in texts(filename)? {
            let objects = parse(&text).with_context(|| name.clone())?;
            for object in objects {
                found.push(place(object, namespace).with_context(|| name.clone())?);
            }
        }
    }
    if found.is_empty() {
        bail!("no objects in {}", filenames.join(", "));
    }
    Ok(found)
}

/// The names and the texts of the files `filename` stands for.
fn texts(filename: &str) -> Result<Vec<(String, String)>> {
    if filename == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("cannot read the standard input")?;
        return Ok(vec![("standard input".into(), text)]);
    }
    let path = Path::new(filename);
    let mut paths = vec![path.to_path_buf()];
    if path.is_dir() {
        let is_manifest = |path: &PathBuf| {
            let end = path.extension().and_then(|end| end.to_str());
            path.is_file() && matches!(end, Some("yaml" | "yml" | "json"))
        };
        let entries = std::fs::read_dir(path).with_context(|| format!("cannot read {filename}"))?;
        let entries: std::io::Result<Vec<_>> = entries.map(|entry| Ok(entry?.path())).collect();
        paths = entries?;
        paths.retain(is_manifest);
        paths.sort();
    }
    let read = |path: PathBuf| {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {name}"))?;
        Ok((name, text))
    };
    paths.into_iter().map(read).collect()
}

/// The objects of the documents in a text; the ones of a list each by itself.
fn parse(text: &str) -> Result<Vec<Value>> {
    let mut objects = Vec::new();
    for document in serde_yaml::Deserializer::from_str(text) {
        let mut value = serde_yaml::Value::deserialize(document)?;
        value.apply_merge()?;
        let mut object = serde_json::to_value(value)?;
        let is_list = object["kind"]
            .as_str()
            .is_some_and(|it| it.ends_with("List"));
        match object.get_mut("items").map(Value::take) {
            Some(Value::Array(items)) if is_list => objects.extend(items),
            _ if object.is_null() => {}
            _ => objects.push(object),
        }
    }
    Ok(objects)
}

fn place(object: Value, wanted: Option<&str>) -> Result<Manifest> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let (api_version, kind) = (text(&object["apiVersion"]), text(&object["kind"]));
    if api_version.is_empty() || kind.is_empty() {
        bail!("an object without apiVersion or kind");
    }
    let kind = Kind::of(&api_version, &kind)?;
    let name = text(&object["metadata"]["name"]);
    if name.is_empty() {
        bail!("an object of the kind {} without metadata.name", kind.kind);
    }
    let own = text(&object["metadata"]["namespace"]);
    let namespace = match wanted {
        _ if !kind.namespaced => String::new(),
        Some(wanted) if !own.is_empty() && own != wanted => bail!(
            "{}/{name} names the namespace \"{own}\", and --namespace is \"{wanted}\"",
            kind.singular()
        ),
        Some(wanted) => wanted.into(),
        None if own.is_empty() => "default".into(),
        None => own,
    };
    Ok(Manifest {
        kind,
        namespace,
        name,
        object,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_has_documents_and_lists() {
        let text = "# nothing\n---\napiVersion: v1\nkind: List\nitems:\n- {kind: A}\n- {kind: B}\n---\nkind: C\n---\n";
        let kinds: Vec<Value> = parse(text)
            .unwrap()
            .iter()
            .map(|o| o["kind"].clone())
            .collect();
        assert_eq!(kinds, ["A", "B", "C"]);
        assert_eq!(parse(r#"{"kind": "A"}"#).unwrap().len(), 1);
    }

    #[test]
    fn the_namespace_is_the_one_of_the_object_or_of_the_command_line() {
        let map = |namespace: Option<&str>, wanted| {
            let object = serde_json::json!({
                "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": { "name": "a", "namespace": namespace },
            });
            place(object, wanted).map(|it| it.namespace)
        };
        assert_eq!(map(None, None).unwrap(), "default");
        assert_eq!(map(Some("shop"), None).unwrap(), "shop");
        assert_eq!(map(None, Some("shop")).unwrap(), "shop");
        assert!(map(Some("shop"), Some("other")).is_err());
    }
}
