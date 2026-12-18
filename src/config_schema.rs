use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde_json::{Map, Value, json};
use url::Url;

use crate::config::{
    CodeContrast, CodeTheme, EDITOR_LINE_HEIGHT_RANGE, EDITOR_TAB_SIZE_RANGE, FONT_SIZE_MAX,
    FONT_SIZE_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, UI_SCALE_DEFAULT, UI_SCALE_MAX,
    UI_SCALE_MIN,
};

const WORKTREE_SCHEMA_URL: &str = "stroll://schemas/worktree.schema.json";
const LSP_SCHEMA_URL: &str = "stroll://schemas/lsp.schema.json";

const COMMON_LANGUAGE_KEYS: &[&str] = &[
    "bash",
    "c",
    "cmake",
    "cpp",
    "csharp",
    "css",
    "go",
    "html",
    "java",
    "javascript",
    "javascriptreact",
    "json",
    "jsonc",
    "jsx",
    "kotlin",
    "lean4",
    "less",
    "lua",
    "makefile",
    "markdown",
    "nix",
    "objective-c",
    "objective-cpp",
    "php",
    "python",
    "ruby",
    "rust",
    "scss",
    "sql",
    "swift",
    "toml",
    "tsx",
    "typescript",
    "typescriptreact",
    "vue",
    "xml",
    "yaml",
    "zig",
];

/// Builds the JSON Schema for Stroll's `config.toml`.
pub fn config_toml_schema() -> Value {
    let mut code_themes: Vec<Value> = CodeTheme::ALL
        .into_iter()
        .map(|theme| json!(theme.config_value()))
        .collect();
    code_themes.push(json!("default"));
    let code_contrasts: Vec<Value> = CodeContrast::ALL
        .into_iter()
        .map(|contrast| json!(contrast.config_value()))
        .collect();

    let mut language_properties = Map::new();
    for language in COMMON_LANGUAGE_KEYS {
        language_properties.insert(
            (*language).to_owned(),
            json!({ "$ref": "#/$defs/languageEditorSettings" }),
        );
    }

    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Stroll Configuration",
        "description": "Configuration schema for Stroll desktop application (config.toml).",
        "type": "object",
        "additionalProperties": false,
        "$defs": {
            "languageEditorSettings": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "tab_size": {
                        "type": "integer",
                        "minimum": *EDITOR_TAB_SIZE_RANGE.start(),
                        "maximum": *EDITOR_TAB_SIZE_RANGE.end(),
                        "description": "Tab width in spaces for this language."
                    },
                    "hard_tabs": {
                        "type": "boolean",
                        "description": "Indent using hard tab characters for this language."
                    },
                    "detect_indentation": {
                        "type": "boolean",
                        "description": "Auto-detect indentation from file contents for this language."
                    },
                    "soft_wrap": {
                        "type": "boolean",
                        "description": "Wrap long lines visually for this language."
                    }
                }
            },
            "lspServer": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "command": {
                        "type": "string",
                        "default": "",
                        "description": "Custom launch command line for this language server."
                    }
                }
            },
            "agentProfile": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Optional profile identifier (defaults to the table key)."
                    },
                    "label": {
                        "type": "string",
                        "description": "Display label for this agent profile."
                    },
                    "protocol": {
                        "type": "string",
                        "enum": ["pi_rpc", "acp"],
                        "default": "pi_rpc",
                        "description": "Agent communication protocol."
                    },
                    "command": {
                        "type": "string",
                        "description": "Executable name on PATH or absolute path to the agent binary."
                    },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Additional command-line arguments passed to the agent."
                    },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Extra environment variables for the agent process."
                    }
                }
            }
        },
        "properties": {
            "version": {
                "type": "integer",
                "enum": [1],
                "default": 1,
                "description": "Configuration file format version."
            },
            "appearance": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "theme": {
                        "type": "string",
                        "enum": ["system", "light", "dark"],
                        "default": "system"
                    },
                    "gradient_title_bar": {
                        "type": "boolean",
                        "default": false
                    },
                    "code_theme": {
                        "type": "string",
                        "enum": code_themes,
                        "default": "prism"
                    },
                    "code_contrast": {
                        "type": "string",
                        "enum": code_contrasts,
                        "default": "enhanced"
                    },
                    "language": {
                        "type": "string",
                        "enum": ["system", "en", "zh-CN"],
                        "default": "system"
                    },
                    "ui_font_family": {
                        "type": "string",
                        "default": ""
                    },
                    "ui_font_size": {
                        "type": "number",
                        "minimum": UI_FONT_SIZE_MIN,
                        "maximum": UI_FONT_SIZE_MAX,
                        "default": 13.0
                    },
                    "ui_scale_percent": {
                        "type": "integer",
                        "minimum": UI_SCALE_MIN,
                        "maximum": UI_SCALE_MAX,
                        "default": UI_SCALE_DEFAULT
                    },
                    "fallback_font_family": {
                        "type": "string",
                        "default": ""
                    },
                    "smooth_scroll": {
                        "type": "boolean",
                        "default": true
                    },
                    "throttle_inactive_windows": {
                        "type": "boolean",
                        "default": true
                    },
                    "file_tree_sticky_scroll": {
                        "type": "boolean",
                        "default": true
                    },
                    "file_tree_horizontal_scroll": {
                        "type": "boolean",
                        "default": false
                    },
                    "text_rendering": {
                        "type": "string",
                        "enum": ["auto", "pixel_aligned", "high_precision"],
                        "default": "auto"
                    }
                }
            },
            "docs": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "body_font_size": {
                        "type": "number",
                        "minimum": FONT_SIZE_MIN,
                        "maximum": FONT_SIZE_MAX,
                        "default": 16.0
                    },
                    "code_block_font_size": {
                        "type": "number",
                        "minimum": FONT_SIZE_MIN,
                        "maximum": FONT_SIZE_MAX,
                        "default": 13.5
                    },
                    "heading_numbers": {
                        "type": "boolean",
                        "default": false
                    }
                }
            },
            "editor": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "font_family": {
                        "type": "string",
                        "default": ""
                    },
                    "ligatures": {
                        "type": "boolean",
                        "default": false
                    },
                    "font_size": {
                        "type": "number",
                        "minimum": FONT_SIZE_MIN,
                        "maximum": FONT_SIZE_MAX,
                        "default": 13.5
                    },
                    "line_height": {
                        "type": "number",
                        "minimum": *EDITOR_LINE_HEIGHT_RANGE.start(),
                        "maximum": *EDITOR_LINE_HEIGHT_RANGE.end(),
                        "default": 1.5
                    },
                    "line_numbers": {
                        "type": "boolean",
                        "default": true
                    },
                    "soft_wrap": {
                        "type": "boolean",
                        "default": true
                    },
                    "inlay_hints": {
                        "type": "boolean",
                        "default": false
                    },
                    "selection_highlight": {
                        "type": "boolean",
                        "default": true
                    },
                    "rainbow_brackets": {
                        "type": "boolean",
                        "default": false
                    },
                    "render_whitespace": {
                        "type": "string",
                        "enum": ["none", "selection", "boundary", "trailing", "all"],
                        "default": "none"
                    },
                    "auto_save": {
                        "type": "string",
                        "enum": ["off", "after_delay", "on_focus_change"],
                        "default": "off"
                    },
                    "format_on_save": {
                        "type": "boolean",
                        "default": false
                    },
                    "tab_size": {
                        "type": "integer",
                        "minimum": *EDITOR_TAB_SIZE_RANGE.start(),
                        "maximum": *EDITOR_TAB_SIZE_RANGE.end(),
                        "default": 4
                    },
                    "hard_tabs": {
                        "type": "boolean",
                        "default": false
                    },
                    "detect_indentation": {
                        "type": "boolean",
                        "default": true
                    },
                    "languages": {
                        "type": "object",
                        "properties": language_properties,
                        "additionalProperties": { "$ref": "#/$defs/languageEditorSettings" }
                    }
                }
            },
            "keyboard": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "vim_mode": {
                        "type": "boolean",
                        "default": false
                    },
                    "shortcuts": {
                        "type": "object",
                        "additionalProperties": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    }
                }
            },
            "files": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "associations": {
                        "type": "object",
                        "additionalProperties": { "type": "string" }
                    }
                }
            },
            "git": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "diff_layout": {
                        "type": "string",
                        "enum": ["unified", "split"],
                        "default": "unified"
                    },
                    "soft_wrap": {
                        "type": "boolean",
                        "default": true
                    },
                    "ignore_whitespace": {
                        "type": "boolean",
                        "default": false
                    }
                }
            },
            "terminal": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "shell": {
                        "type": "string",
                        "default": ""
                    },
                    "font_family": {
                        "type": "string",
                        "default": ""
                    },
                    "font_size": {
                        "type": "number",
                        "minimum": FONT_SIZE_MIN,
                        "maximum": FONT_SIZE_MAX,
                        "default": 13.0
                    },
                    "restore_scrollback": {
                        "type": "boolean",
                        "default": false
                    },
                    "ligatures": {
                        "type": "boolean",
                        "default": false
                    }
                }
            },
            "lsp": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "enabled": {
                        "type": "boolean",
                        "default": true
                    },
                    "rust": { "$ref": "#/$defs/lspServer" },
                    "clangd": { "$ref": "#/$defs/lspServer" },
                    "typescript": { "$ref": "#/$defs/lspServer" },
                    "python": { "$ref": "#/$defs/lspServer" },
                    "vue": { "$ref": "#/$defs/lspServer" },
                    "html": { "$ref": "#/$defs/lspServer" },
                    "json": { "$ref": "#/$defs/lspServer" },
                    "tombi": { "$ref": "#/$defs/lspServer" },
                    "yaml": { "$ref": "#/$defs/lspServer" },
                    "marksman": { "$ref": "#/$defs/lspServer" },
                    "lean": { "$ref": "#/$defs/lspServer" }
                }
            },
            "ai": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "base_url": {
                        "type": "string",
                        "default": ""
                    },
                    "model": {
                        "type": "string",
                        "default": ""
                    },
                    "auto_translate": {
                        "type": "boolean",
                        "default": true
                    },
                    "credential": {
                        "type": "string",
                        "default": ""
                    }
                }
            },
            "agent": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "default": {
                        "type": "string",
                        "default": "pi",
                        "description": "Default agent profile identifier."
                    },
                    "font_size": {
                        "type": "number",
                        "minimum": FONT_SIZE_MIN,
                        "maximum": FONT_SIZE_MAX,
                        "default": 13.0,
                        "description": "Font size in pixels for Agent messages and composer input."
                    },
                    "profiles": {
                        "type": "object",
                        "additionalProperties": { "$ref": "#/$defs/agentProfile" },
                        "description": "Configured coding agent profiles."
                    }
                }
            },
            "translation": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "document": {
                        "type": "boolean",
                        "default": false
                    },
                    "editor": {
                        "type": "boolean",
                        "default": false
                    }
                }
            },
            "notifications": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "do_not_disturb": {
                        "type": "boolean",
                        "default": false
                    }
                }
            }
        }
    })
}

/// Builds the JSON Schema for repository-local `.stroll.json` configuration.
pub fn worktree_json_schema() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "Stroll Worktree Configuration",
        "description": "Repository-local language extensions and LSP configuration (.stroll.json).",
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "$schema": {
                "type": "string"
            },
            "languageExtensionPaths": {
                "type": "array",
                "items": { "type": "string", "minLength": 1 },
                "description": "Relative paths to VS Code-style language packs inside the repository."
            },
            "lsp": {
                "type": "array",
                "items": external_lsp_entry_schema(true),
                "description": "Per-worktree language server overrides or definitions."
            }
        }
    })
}

/// Builds the JSON Schema for user-level `lsp.json` external LSP definitions.
pub fn external_lsp_json_schema() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "Stroll External Language Servers",
        "description": "User-level external language server configuration (lsp.json).",
        "type": "array",
        "items": external_lsp_entry_schema(false)
    })
}

fn external_lsp_entry_schema(include_paths: bool) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "id".into(),
        json!({
            "type": "string",
            "minLength": 1,
            "description": "Unique language server identifier."
        }),
    );
    properties.insert(
        "languages".into(),
        json!({
            "type": "object",
            "propertyNames": { "pattern": "^\\.[^/\\\\]+$" },
            "additionalProperties": { "type": "string", "minLength": 1 },
            "description": "Mapping from file suffix (for example, '.zig') to LSP language ID."
        }),
    );
    properties.insert(
        "rootMarkers".into(),
        json!({
            "type": "array",
            "items": { "type": "string", "minLength": 1 },
            "description": "Relative filenames or glob patterns identifying the project root."
        }),
    );
    if include_paths {
        properties.insert(
            "paths".into(),
            json!({
                "type": "array",
                "items": { "type": "string", "minLength": 1 },
                "description": "Worktree-relative glob patterns restricting where this server applies."
            }),
        );
    }
    properties.insert(
        "disabled".into(),
        json!({
            "type": "boolean",
            "default": false,
            "description": "Disable this language server."
        }),
    );
    properties.insert("server".into(), external_server_command_schema());

    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["id"],
        "properties": properties
    })
}

fn external_server_command_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "command": {
                "type": "string",
                "description": "Executable name on PATH or absolute path to the language server."
            },
            "args": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Command-line arguments passed to the language server."
            },
            "env": {
                "type": "object",
                "additionalProperties": { "type": "string" },
                "description": "Extra environment variables for the server process."
            },
            "initializationOptions": {
                "description": "JSON value sent as LSP initializationOptions."
            },
            "workspaceSettings": {
                "type": ["object", "null"],
                "description": "JSON object sent via workspace/didChangeConfiguration."
            }
        }
    })
}

/// Writes `config_toml_schema()` when changed and returns a `tombi/associateSchema`
/// startup notification for the Tombi language server.
pub fn tombi_schema_notification(
    config_path: Option<&Path>,
    server_root: &Path,
) -> Option<(String, Value)> {
    let bytes = serde_json::to_vec_pretty(&config_toml_schema()).ok()?;
    let ensure_schema_file = |path: &Path| -> Option<()> {
        if fs::read(path).ok().as_deref() != Some(bytes.as_slice()) {
            let parent = path.parent()?;
            fs::create_dir_all(parent).ok()?;
            crate::repository::atomic_write(path, &bytes).ok()?;
        }
        Some(())
    };
    let fallback_path = std::env::temp_dir().join("stroll-schemas/stroll-config.schema.json");
    let schema_path = match crate::language::language_home()
        .map(|home| home.join("schemas/stroll-config.schema.json"))
    {
        Some(primary) if ensure_schema_file(&primary).is_some() => primary,
        _ => {
            ensure_schema_file(&fallback_path)?;
            fallback_path
        }
    };

    let uri = Url::from_file_path(&schema_path).ok()?.to_string();
    let mut file_matches = vec![
        "**/stroll/config.toml".to_owned(),
        "stroll/config.toml".to_owned(),
    ];
    if let Some(config_path) = config_path
        && let Some(parent) = config_path.parent()
        && normalize_dir(parent) == normalize_dir(server_root)
        && let Some(name) = config_path.file_name().and_then(|name| name.to_str())
        && !file_matches.iter().any(|existing| existing == name)
    {
        file_matches.push(name.to_owned());
    }

    Some((
        "tombi/associateSchema".to_owned(),
        json!({
            "title": "Stroll Configuration",
            "description": "Stroll desktop application configuration",
            "uri": uri,
            "fileMatch": file_matches,
        }),
    ))
}

/// Merges Stroll's `.stroll.json` and `lsp.json` inline schemas into
/// `vscode-json-language-server` workspace settings without duplicating entries.
pub fn merge_json_schemas(existing: Option<Value>, lsp_config_path: Option<&Path>) -> Value {
    let mut root = match existing {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let mut json_section = match root.remove("json") {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let mut schemas = match json_section.remove("schemas") {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter(|entry| {
                !matches!(
                    entry.get("url").and_then(Value::as_str),
                    Some(WORKTREE_SCHEMA_URL | LSP_SCHEMA_URL)
                )
            })
            .collect(),
        _ => Vec::new(),
    };

    let mut lsp_matches = vec![
        "/.stroll/lsp.json".to_owned(),
        "**/.stroll/lsp.json".to_owned(),
    ];
    if let Some(path) = lsp_config_path {
        if let Some(normalized) = file_match_path(path)
            && !lsp_matches.iter().any(|existing| existing == &normalized)
        {
            lsp_matches.push(normalized);
        }
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && name != "lsp.json"
        {
            let wildcard = format!("**/{name}");
            if !lsp_matches.iter().any(|existing| existing == &wildcard) {
                lsp_matches.push(wildcard);
            }
        }
    }

    schemas.push(json!({
        "fileMatch": ["/.stroll.json", "**/.stroll.json"],
        "url": WORKTREE_SCHEMA_URL,
        "schema": worktree_json_schema(),
    }));
    schemas.push(json!({
        "fileMatch": lsp_matches,
        "url": LSP_SCHEMA_URL,
        "schema": external_lsp_json_schema(),
    }));

    json_section.insert("schemas".into(), Value::Array(schemas));
    root.insert("json".into(), Value::Object(json_section));
    Value::Object(root)
}

fn normalize_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .map(|resolved| crate::paths::simplified(&resolved))
        .unwrap_or_else(|_| lexical_normalize(path))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let simplified = crate::paths::simplified(&abs);
    let mut out = PathBuf::new();
    for component in simplified.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            _ => out.push(component),
        }
    }
    out
}

fn file_match_path(path: &Path) -> Option<String> {
    if let Ok(url) = Url::from_file_path(path) {
        return Some(url.path().to_owned());
    }
    path.to_str().map(|text| text.replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_schema_describes_new_editor_and_language_settings() {
        let schema = config_toml_schema();
        let editor = &schema["properties"]["editor"]["properties"];
        assert_eq!(editor["tab_size"]["minimum"], 1);
        assert_eq!(editor["tab_size"]["maximum"], 16);
        assert_eq!(editor["tab_size"]["default"], 4);
        assert_eq!(editor["hard_tabs"]["default"], false);
        assert_eq!(editor["detect_indentation"]["default"], true);
        assert_eq!(editor["auto_save"]["default"], "off");
        assert_eq!(
            editor["auto_save"]["enum"],
            json!(["off", "after_delay", "on_focus_change"])
        );
        assert_eq!(editor["format_on_save"]["default"], false);
        assert_eq!(editor["render_whitespace"]["default"], "none");
        assert_eq!(
            editor["render_whitespace"]["enum"],
            json!(["none", "selection", "boundary", "trailing", "all"])
        );
        assert_eq!(
            editor["languages"]["properties"]["rust"]["$ref"],
            "#/$defs/languageEditorSettings"
        );
        let lang_def = &schema["$defs"]["languageEditorSettings"]["properties"];
        assert_eq!(lang_def["tab_size"]["minimum"], 1);
        assert_eq!(lang_def["tab_size"]["maximum"], 16);
        assert!(lang_def.get("soft_wrap").is_some());
        assert!(lang_def.get("detect_indentation").is_some());
        assert!(lang_def.get("hard_tabs").is_some());
        assert!(schema["properties"]["ai"]["properties"]["auto_translate"].is_object());
        assert_eq!(
            schema["properties"]["agent"]["properties"]["default"]["default"],
            "pi"
        );
        assert_eq!(
            schema["properties"]["agent"]["properties"]["font_size"]["default"],
            13.0
        );
        assert_eq!(
            schema["properties"]["agent"]["properties"]["font_size"]["minimum"],
            FONT_SIZE_MIN
        );
        assert_eq!(
            schema["properties"]["agent"]["properties"]["font_size"]["maximum"],
            FONT_SIZE_MAX
        );
        assert_eq!(
            schema["$defs"]["agentProfile"]["properties"]["protocol"]["enum"],
            json!(["pi_rpc", "acp"])
        );
        assert!(schema["properties"]["translation"]["properties"]["editor"].is_object());
        assert!(schema["properties"]["notifications"]["properties"]["do_not_disturb"].is_object());
    }

    #[test]
    fn worktree_and_external_lsp_schemas_match_expected_shapes() {
        let worktree = worktree_json_schema();
        assert_eq!(worktree["type"], "object");
        assert!(worktree["properties"]["languageExtensionPaths"].is_object());
        let lsp_item = &worktree["properties"]["lsp"]["items"];
        assert_eq!(lsp_item["required"], json!(["id"]));
        assert!(lsp_item["properties"]["paths"].is_object());
        assert!(lsp_item["properties"]["server"]["properties"]["workspaceSettings"].is_object());

        let external = external_lsp_json_schema();
        assert_eq!(external["type"], "array");
        assert!(external["items"]["properties"]["paths"].is_null());
        assert_eq!(external["items"]["required"], json!(["id"]));
    }

    #[test]
    fn tombi_schema_notification_scopes_bare_filename_only_to_matching_dir() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("custom.toml");

        let (method, matched) = tombi_schema_notification(Some(&config_path), dir.path()).unwrap();
        assert_eq!(method, "tombi/associateSchema");
        let matches = matched["fileMatch"].as_array().unwrap();
        assert!(matches.contains(&json!("**/stroll/config.toml")));
        assert!(matches.contains(&json!("stroll/config.toml")));
        assert!(matches.contains(&json!("custom.toml")));
        assert!(matched["uri"].as_str().unwrap().starts_with("file://"));

        // Unrelated server_root must not receive a bare filename match.
        let (_, unrelated) =
            tombi_schema_notification(Some(&dir.path().join("config.toml")), other.path()).unwrap();
        let unrelated_matches = unrelated["fileMatch"].as_array().unwrap();
        assert!(!unrelated_matches.contains(&json!("config.toml")));
        assert!(unrelated_matches.contains(&json!("**/stroll/config.toml")));
    }

    #[test]
    fn merge_json_schemas_preserves_existing_settings_and_avoids_duplicates() {
        let existing = json!({
            "json": {
                "format": { "enable": true },
                "schemas": [
                    { "fileMatch": ["package.json"], "url": "https://example.com/pkg.json" },
                    { "fileMatch": ["/.stroll.json"], "url": WORKTREE_SCHEMA_URL }
                ]
            },
            "other": 42
        });
        let custom_lsp = Path::new("/tmp/custom-lsp.json");
        let merged = merge_json_schemas(Some(existing), Some(custom_lsp));
        assert_eq!(merged["other"], 42);
        assert_eq!(merged["json"]["format"]["enable"], true);

        let schemas = merged["json"]["schemas"].as_array().unwrap();
        assert_eq!(schemas.len(), 3);
        assert_eq!(schemas[0]["url"], "https://example.com/pkg.json");
        assert_eq!(schemas[1]["url"], WORKTREE_SCHEMA_URL);
        assert_eq!(schemas[2]["url"], LSP_SCHEMA_URL);
        let lsp_matches = schemas[2]["fileMatch"].as_array().unwrap();
        assert!(lsp_matches.contains(&json!("**/.stroll/lsp.json")));
        assert!(lsp_matches.contains(&json!("**/custom-lsp.json")));

        // Merging a second time remains idempotent.
        let merged_again = merge_json_schemas(Some(merged), Some(custom_lsp));
        assert_eq!(merged_again["json"]["schemas"].as_array().unwrap().len(), 3);
    }
}
