use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn bridge_args(command: &mut Command, tools: &Path) {
    command
        .args([
            "--input-type=commonjs",
            "-e",
            include_str!("vue_bridge.cjs"),
            "--",
        ])
        .arg(tools);
}

/// Keep TypeScript and Vue documents in the same session within a Vue package.
pub(super) fn project_root(repository: &Path, file: &Path) -> Option<PathBuf> {
    let file = repository.join(file);
    for directory in file
        .parent()?
        .ancestors()
        .take_while(|dir| dir.starts_with(repository))
    {
        if has_vue_manifest(directory) {
            return Some(directory.to_owned());
        }
    }
    None
}

#[cfg(feature = "desktop")]
pub(super) fn standalone_project_root(file: &Path) -> Option<PathBuf> {
    for directory in file.ancestors().skip(1) {
        if has_vue_manifest(directory) {
            return Some(directory.to_owned());
        }
        if directory.join(".git").exists() {
            break;
        }
    }
    None
}

fn has_vue_manifest(directory: &Path) -> bool {
    let Ok(manifest) = std::fs::read(directory.join("package.json")) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&manifest) else {
        return false;
    };
    [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ]
    .iter()
    .any(|key| {
        ["vue", "nuxt", "@nuxt/bridge"]
            .iter()
            .any(|name| manifest[key][name].is_string())
    })
}
