use super::{MAX_MODELS, Model, local_model_name, operation_from_name};
use std::path::{Path, PathBuf};

pub(super) fn ollama_models_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OLLAMA_MODELS").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".ollama/models"))
}

pub(super) fn ollama_manifest_models(models_dir: &Path) -> Vec<Model> {
    let mut names = Vec::new();
    collect_manifests(&models_dir.join("manifests"), &mut names);
    collect_manifests(&models_dir.join("manifests-v2"), &mut names);
    names.sort();
    names.dedup();
    names.truncate(MAX_MODELS);
    names
        .into_iter()
        .filter(|name| local_model_name(name))
        .map(|name| Model {
            operation: operation_from_name(&name),
            name,
        })
        .collect()
}

fn collect_manifests(root: &Path, names: &mut Vec<String>) {
    for host in entries(root, std::fs::FileType::is_dir) {
        for namespace in entries(&host.path(), std::fs::FileType::is_dir) {
            for model in entries(&namespace.path(), std::fs::FileType::is_dir) {
                for tag in entries(&model.path(), std::fs::FileType::is_file) {
                    if names.len() >= MAX_MODELS {
                        return;
                    }
                    names.push(manifest_name(
                        &host.file_name().to_string_lossy(),
                        &namespace.file_name().to_string_lossy(),
                        &model.file_name().to_string_lossy(),
                        &tag.file_name().to_string_lossy(),
                    ));
                }
            }
        }
    }
}

fn entries(
    path: &Path,
    matches: fn(&std::fs::FileType) -> bool,
) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |entry| entry.file_type().as_ref().is_ok_and(matches))
        .take(MAX_MODELS)
}

fn manifest_name(host: &str, namespace: &str, model: &str, tag: &str) -> String {
    let host = host.replace("%3A", ":").replace("%3a", ":");
    let default_host = host == "registry.ollama.ai" || host == "ollama.com";
    if default_host && namespace == "library" {
        format!("{model}:{tag}")
    } else if default_host {
        format!("{namespace}/{model}:{tag}")
    } else {
        format!("{host}/{namespace}/{model}:{tag}")
    }
}
