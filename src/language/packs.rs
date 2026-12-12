use std::{
    collections::BTreeMap,
    fs::File,
    io::Read as _,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::remote::Bytes;

pub(crate) const JSON_LIMIT: usize = 256 * 1024;
pub(crate) const MAX_EXTENSIONS: usize = 32;
pub(crate) const MAX_CONTRIBUTIONS: usize = 128;
const MAX_TOTAL_PACK_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RemoteLanguagePack {
    pub name: String,
    pub manifest: Bytes,
    pub files: BTreeMap<String, Bytes>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Manifest {
    contributes: Contributions,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Contributions {
    languages: Vec<Value>,
    grammars: Vec<Value>,
}

#[derive(Deserialize)]
struct LanguageRef {
    configuration: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrammarRef {
    path: PathBuf,
    inject_to: Option<Value>,
}

pub(crate) fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

pub(crate) fn normalize_relative(path: &Path) -> Result<String> {
    ensure!(relative(path), "Invalid extension resource path");
    let mut parts = Vec::new();
    for component in path.components() {
        let Component::Normal(segment) = component else {
            continue;
        };
        let segment = segment
            .to_str()
            .context("Extension resource path is not valid UTF-8")?;
        ensure!(
            !segment.is_empty() && !segment.contains(['/', '\\', '\0']),
            "Invalid extension resource path"
        );
        parts.push(segment);
    }
    ensure!(!parts.is_empty(), "Invalid extension resource path");
    Ok(parts.join("/"))
}

pub(crate) fn read_local(path: &Path, size: usize) -> Result<Vec<u8>> {
    ensure!(path.is_file(), "Expected a regular language resource file");
    let file = File::open(path).with_context(|| format!("Could not open {path:?}"))?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular language resource file"
    );
    let mut bytes = Vec::new();
    file.take(size as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= size, "Language resource exceeds size limit");
    Ok(bytes)
}

pub(crate) fn read_contained(root: &Path, path: &Path, size: usize) -> Result<Vec<u8>> {
    ensure!(relative(path), "Invalid extension resource path");
    let root = root.canonicalize()?;
    let path = root.join(path).canonicalize()?;
    ensure!(
        path.starts_with(&root),
        "Extension resource escapes its directory"
    );
    read_local(&path, size)
}

pub(crate) fn decode_jsonc<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let text = std::str::from_utf8(bytes)?.trim_start_matches('\u{feff}');
    Ok(jsonc_parser::parse_to_serde_value(
        text,
        &Default::default(),
    )?)
}

pub(crate) fn load_installed() -> Vec<RemoteLanguagePack> {
    load_from_home(super::language_home().as_deref())
}

pub(crate) fn load_from_home(home: Option<&Path>) -> Vec<RemoteLanguagePack> {
    let Some(home) = home else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(home.join("language-packs")) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();

    let mut packs = Vec::new();
    let mut total_bytes = 0usize;
    for dir in paths
        .into_iter()
        .filter(|path| path.is_dir())
        .take(MAX_EXTENSIONS)
    {
        let Some(pack) = load_pack(&dir) else {
            continue;
        };
        let pack_bytes = pack.manifest.0.len()
            + pack
                .files
                .values()
                .map(|bytes| bytes.0.len())
                .sum::<usize>();
        if total_bytes.saturating_add(pack_bytes) > MAX_TOTAL_PACK_BYTES {
            eprintln!("Skipping language pack {dir:?}: remote pack payload exceeds size limit");
            continue;
        }
        total_bytes += pack_bytes;
        packs.push(pack);
    }
    packs
}

fn load_pack(dir: &Path) -> Option<RemoteLanguagePack> {
    let manifest_bytes = match read_contained(dir, Path::new("package.json"), JSON_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("Could not load language extension {dir:?}: {error:#}");
            return None;
        }
    };
    let manifest: Manifest = match decode_jsonc(&manifest_bytes) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("Could not load language extension {dir:?}: {error:#}");
            return None;
        }
    };

    let mut files = BTreeMap::new();
    let mut add_file = |path: &Path| {
        let key = match normalize_relative(path) {
            Ok(key) => key,
            Err(error) => {
                eprintln!("Could not load a language resource from {dir:?}: {error:#}");
                return;
            }
        };
        if files.contains_key(&key) {
            return;
        }
        match read_contained(dir, path, JSON_LIMIT) {
            Ok(bytes) => {
                files.insert(key, Bytes(bytes));
            }
            Err(error) => {
                eprintln!("Could not load a language resource from {dir:?}: {error:#}");
            }
        }
    };

    for entry in manifest
        .contributes
        .languages
        .into_iter()
        .take(MAX_CONTRIBUTIONS)
    {
        match serde_json::from_value::<LanguageRef>(entry) {
            Ok(language) => {
                if let Some(path) = language.configuration {
                    add_file(&path);
                }
            }
            Err(error) => {
                eprintln!("Could not load a language from {dir:?}: {error:#}");
            }
        }
    }

    for entry in manifest
        .contributes
        .grammars
        .into_iter()
        .take(MAX_CONTRIBUTIONS)
    {
        match serde_json::from_value::<GrammarRef>(entry) {
            Ok(grammar) => {
                if grammar.inject_to.is_some() {
                    continue;
                }
                if !grammar.path.extension().is_some_and(|ext| ext == "json") {
                    continue;
                }
                add_file(&grammar.path);
            }
            Err(error) => {
                eprintln!("Could not load a TextMate grammar from {dir:?}: {error:#}");
            }
        }
    }

    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(RemoteLanguagePack {
        name,
        manifest: Bytes(manifest_bytes),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn loads_packs_in_sorted_order_with_normalization_and_filtering() -> Result<()> {
        let home = tempfile::tempdir()?;
        let packs_dir = home.path().join("language-packs");
        let alpha = packs_dir.join("alpha");
        let beta = packs_dir.join("beta");
        std::fs::create_dir_all(alpha.join("syntaxes"))?;
        std::fs::create_dir_all(beta.join("syntaxes"))?;
        std::fs::write(alpha.join("extra.txt"), "ignored")?;
        std::fs::write(
            alpha.join("package.json"),
            format!(
                "\u{feff}// jsonc comment\n{}",
                json!({
                    "contributes": {
                        "languages": [
                            {"id": "alpha", "extensions": [".alpha"], "configuration": "./language-configuration.json"},
                            {"id": "broken-ref", "extensions": [".broken"], "configuration": "./missing.json"},
                            {"id": "escape-ref", "extensions": [".escape"], "configuration": "../secret.json"}
                        ],
                        "grammars": [
                            {"language": "alpha", "scopeName": "source.alpha", "path": "./syntaxes/alpha.tmLanguage.json"},
                            {"scopeName": "source.alpha.embedded", "path": "./syntaxes/embedded.tmLanguage.json"},
                            {"language": "alpha", "scopeName": "text.inject", "path": "./syntaxes/inject.tmLanguage.json", "injectTo": ["source.js"]},
                            {"language": "alpha", "scopeName": "source.plist", "path": "./syntaxes/alpha.tmLanguage"}
                        ]
                    }
                })
            ),
        )?;
        std::fs::write(
            alpha.join("language-configuration.json"),
            r##"{"comments":{"lineComment":"#"}}"##,
        )?;
        std::fs::write(
            alpha.join("syntaxes/alpha.tmLanguage.json"),
            r#"{"scopeName":"source.alpha","patterns":[]}"#,
        )?;
        std::fs::write(
            alpha.join("syntaxes/embedded.tmLanguage.json"),
            r#"{"scopeName":"source.alpha.embedded","patterns":[]}"#,
        )?;
        std::fs::write(
            alpha.join("syntaxes/inject.tmLanguage.json"),
            r#"{"scopeName":"text.inject","patterns":[]}"#,
        )?;
        std::fs::write(alpha.join("syntaxes/alpha.tmLanguage"), "<plist/>")?;

        std::fs::write(
            beta.join("package.json"),
            json!({
                "contributes": {
                    "languages": [{"id": "beta", "extensions": [".beta"]}],
                    "grammars": [{"language": "beta", "scopeName": "source.beta", "path": "syntaxes/beta.tmLanguage.json"}]
                }
            })
            .to_string(),
        )?;
        std::fs::write(
            beta.join("syntaxes/beta.tmLanguage.json"),
            r#"{"scopeName":"source.beta","patterns":[]}"#,
        )?;

        let loaded = load_from_home(Some(home.path()));
        assert_eq!(
            loaded
                .iter()
                .map(|pack| pack.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        let alpha_pack = &loaded[0];
        assert!(alpha_pack.files.contains_key("language-configuration.json"));
        assert!(
            alpha_pack
                .files
                .contains_key("syntaxes/alpha.tmLanguage.json")
        );
        assert!(
            alpha_pack
                .files
                .contains_key("syntaxes/embedded.tmLanguage.json")
        );
        assert!(
            !alpha_pack
                .files
                .contains_key("syntaxes/inject.tmLanguage.json")
        );
        assert!(!alpha_pack.files.contains_key("syntaxes/alpha.tmLanguage"));
        assert!(!alpha_pack.files.contains_key("extra.txt"));
        assert_eq!(
            normalize_relative(Path::new("./syntaxes/alpha.tmLanguage.json"))?,
            "syntaxes/alpha.tmLanguage.json"
        );
        assert!(normalize_relative(Path::new("../secret.json")).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn supports_symlinked_pack_directory_and_rejects_escaping_or_oversized_resources() -> Result<()>
    {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let packs_dir = home.join("language-packs");
        std::fs::create_dir_all(&packs_dir)?;

        let target_pack = root.path().join("real-pack");
        std::fs::create_dir_all(&target_pack)?;
        let outside_secret = root.path().join("secret.json");
        std::fs::write(
            &outside_secret,
            r#"{"scopeName":"source.secret","patterns":[]}"#,
        )?;
        symlink(&outside_secret, target_pack.join("escape.tmLanguage.json"))?;
        std::fs::write(
            target_pack.join("oversized.tmLanguage.json"),
            vec![b' '; JSON_LIMIT + 1],
        )?;
        std::fs::write(
            target_pack.join("valid.tmLanguage.json"),
            r#"{"scopeName":"source.valid","patterns":[]}"#,
        )?;
        std::fs::write(
            target_pack.join("package.json"),
            json!({
                "contributes": {
                    "languages": [{"id": "valid", "extensions": [".valid"]}],
                    "grammars": [
                        {"language": "valid", "scopeName": "source.valid", "path": "./valid.tmLanguage.json"},
                        {"language": "escape", "scopeName": "source.escape", "path": "./escape.tmLanguage.json"},
                        {"language": "big", "scopeName": "source.big", "path": "./oversized.tmLanguage.json"}
                    ]
                }
            })
            .to_string(),
        )?;
        symlink(&target_pack, packs_dir.join("linked-pack"))?;

        let loaded = load_from_home(Some(&home));
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].files.contains_key("valid.tmLanguage.json"));
        assert!(!loaded[0].files.contains_key("escape.tmLanguage.json"));
        assert!(!loaded[0].files.contains_key("oversized.tmLanguage.json"));
        Ok(())
    }

    #[test]
    fn enforces_total_pack_payload_budget() -> Result<()> {
        let home = tempfile::tempdir()?;
        let packs_dir = home.path().join("language-packs");
        let chunk = format!(
            "{{\"scopeName\":\"source.big\",\"patterns\":[],\"pad\":\"{}\"}}",
            "a".repeat(200 * 1024)
        );
        // 16 MiB / ~200 KiB ~= 80 files; use 2 packs with 60 grammars each so the 2nd exceeds 16 MiB.
        for (pack_name, grammar_count) in [("pack-a", 60), ("pack-b", 60)] {
            let dir = packs_dir.join(pack_name);
            std::fs::create_dir_all(&dir)?;
            let mut grammars = Vec::new();
            for index in 0..grammar_count {
                let filename = format!("g{index}.tmLanguage.json");
                std::fs::write(dir.join(&filename), &chunk)?;
                grammars.push(json!({
                    "scopeName": format!("source.big.{pack_name}.{index}"),
                    "path": filename
                }));
            }
            std::fs::write(
                dir.join("package.json"),
                json!({"contributes": {"grammars": grammars}}).to_string(),
            )?;
        }

        let loaded = load_from_home(Some(home.path()));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "pack-a");
        Ok(())
    }
}
