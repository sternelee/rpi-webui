//! Supplement ordinary v1 inventories, which omit disable-model-invocation.
//! The host selects the winners. Never search directories or return file contents.
use super::{native_agent_dir, owned_project, Service};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

/// Identity supplied by the native get_context_inventory response.
pub struct LoadedSkillSource {
    pub path: PathBuf,
    pub name: String,
    pub description: String,
}

/// Capture only missing invocation flags for an owned, non-profiled session.
/// Shared, socket and frozen hosts own their files and their visibility rules.
pub async fn local_hidden_skills(
    state: &Service,
    id: &str,
    skills: Vec<LoadedSkillSource>,
) -> HashSet<String> {
    let options = &state.native_startup;
    if skills.is_empty() || skills.len() > 640 || options.no_skills {
        return HashSet::new();
    }
    let Some((root, allowed)) = owned_project(state, id).await else {
        return HashSet::new();
    };
    let agent = (!options.project_only).then(native_agent_dir).flatten();
    let explicit = options.skills.clone();
    tokio::task::spawn_blocking(move || {
        let roots = skill_roots(&root, allowed, agent, &explicit);
        skills
            .into_iter()
            .filter(|s| s.hidden(&roots))
            .map(|s| s.name)
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn regular_file(path: &Path) -> Option<File> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn configured_dirs(path: &Path, base: &Path) -> Option<Vec<PathBuf>> {
    #[derive(Deserialize)]
    struct Settings {
        #[serde(rename = "skillDirs", alias = "skills")]
        dirs: Vec<String>,
    }
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Vec::new();
    regular_file(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > LIMIT {
        return None;
    }
    let settings: Settings = serde_json::from_slice(&data).ok()?;
    Some(
        settings
            .dirs
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .take(640)
            .map(|s| base.join(s))
            .collect(),
    )
}

fn skill_roots(
    root: &Path,
    allowed: bool,
    agent: Option<PathBuf>,
    explicit: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots: Vec<_> = explicit.iter().map(|p| root.join(p)).collect();
    if allowed {
        roots.push(root.join(".rpi/skills"));
        roots.push(root.join(".rpi/packages"));
        roots.extend(configured_dirs(&root.join(".rpi/settings.json"), root).unwrap_or_default());
    }
    if let Some(home) = agent {
        let skills = home.join("skills");
        roots.extend(configured_dirs(&home.join("settings.json"), &skills).unwrap_or_default());
        roots.push(skills);
    }
    roots
        .into_iter()
        .filter_map(|p| p.canonicalize().ok())
        .collect()
}

impl LoadedSkillSource {
    fn hidden(&self, roots: &[PathBuf]) -> bool {
        if !self.path.is_absolute()
            || !self
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            return false;
        }
        let Ok(path) = self.path.canonicalize() else {
            return false;
        };
        if !roots.iter().any(|root| path.starts_with(root)) {
            return false;
        }
        let Some(file) = regular_file(&path) else {
            return false;
        };
        let mut bytes = Vec::new();
        if file.take(16 * 1024).read_to_end(&mut bytes).is_err() {
            return false;
        }
        let prefix = String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let Some((yaml, _)) = prefix
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---"))
        else {
            return false;
        };
        let Some(header) = parse_header(yaml) else {
            return false;
        };
        let name = header
            .name
            .as_deref()
            .or_else(|| self.path.parent()?.file_name()?.to_str());
        header.hidden
            && name == Some(&self.name)
            && header
                .description
                .chars()
                .take(240)
                .eq(self.description.chars())
    }
}

#[derive(Deserialize)]
struct Header {
    name: Option<String>,
    description: String,
    #[serde(rename = "disable-model-invocation", default)]
    hidden: bool,
}

fn parse_header(yaml: &str) -> Option<Header> {
    if let Ok(header) = yaml_serde::from_str(yaml) {
        return Some(header);
    }
    // The native loader also accepts legacy unquoted top-level descriptions
    // containing a colon followed by a space.
    let line = yaml.lines().find(|l| l.starts_with("description:"))?;
    let value = line.strip_prefix("description:")?.trim();
    if !value.contains(": ") || value.starts_with(['"', '\'', '[', '{', '|', '>']) {
        return None;
    }
    let quoted = format!("description: {}", serde_json::to_string(value).ok()?);
    yaml_serde::from_str(&yaml.replacen(line, &quoted, 1)).ok()
}

/// List invocable skills for the slash palette, mirroring the native
/// `/skill:<name>` command surface. Hidden skills are never advertised.
pub async fn list_available_skills(state: &Service, id: &str) -> Vec<serde_json::Value> {
    if state.native_startup.no_skills {
        return Vec::new();
    }
    let Some((root, allowed)) = owned_project(state, id).await else {
        return Vec::new();
    };
    let agent = (!state.native_startup.project_only)
        .then(native_agent_dir)
        .flatten();
    let explicit = state.native_startup.skills.clone();
    tokio::task::spawn_blocking(move || {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for dir in skill_roots(&root, allowed, agent, &explicit) {
            collect_skill_dir(&dir, &mut seen, &mut out);
        }
        out.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["name"].as_str().unwrap_or_default())
        });
        out
    })
    .await
    .unwrap_or_default()
}

fn collect_skill_dir(root: &Path, seen: &mut HashSet<String>, out: &mut Vec<serde_json::Value>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten().take(640) {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let file = path.join("SKILL.md");
        let Some(handle) = regular_file(&file) else {
            continue;
        };
        let mut bytes = Vec::new();
        if handle.take(16 * 1024).read_to_end(&mut bytes).is_err() {
            continue;
        }
        let prefix = String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let Some((yaml, _)) = prefix
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---"))
        else {
            continue;
        };
        let Some(header) = parse_header(yaml) else {
            continue;
        };
        if header.hidden {
            continue;
        }
        let name = header
            .name
            .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()));
        let Some(name) = name.filter(|n| is_valid_skill_name(n)) else {
            continue;
        };
        if seen.insert(name.clone()) {
            out.push(serde_json::json!({
                "name": name,
                "description": header.description,
                "command": format!("/skill:{name}"),
            }));
        }
    }
}

fn is_valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn source(path: PathBuf) -> LoadedSkillSource {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "---\r\ndescription: Example: details\r\ndisable-model-invocation: true\r\n---\r\n",
        )
        .unwrap();
        LoadedSkillSource {
            name: "sample".into(),
            description: "Example: details".into(),
            path,
        }
    }

    #[test]
    fn only_selected_skill_files_in_admitted_roots_are_eligible() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let project = source(root.join(".rpi/skills/sample/SKILL.md"));
        let custom = source(root.join("local/sample/SKILL.md"));
        let home = source(root.join("agent/skills/sample/SKILL.md"));
        let extra = source(root.join("extra/sample/SKILL.md"));
        fs::write(
            root.join(".rpi/settings.json"),
            r#"{"skillDirs":["local"]}"#,
        )
        .unwrap();
        for approved in [true, false] {
            let roots = skill_roots(root, approved, Some(root.join("agent")), &["extra".into()]);
            assert_eq!(project.hidden(&roots), approved);
            assert_eq!(custom.hidden(&roots), approved);
            assert!(home.hidden(&roots));
            assert!(extra.hidden(&roots));
        }
        let roots = skill_roots(root, true, None, &[]);
        assert!(!home.hidden(&roots));
        assert!(!extra.hidden(&roots));
        #[cfg(unix)]
        {
            let link = project.path.with_file_name("link.md");
            std::os::unix::fs::symlink(&extra.path, &link).unwrap();
            assert!(!LoadedSkillSource {
                path: link,
                ..extra
            }
            .hidden(&roots));
        }
    }

    #[test]
    fn hidden_flag_needs_a_bounded_matching_header_and_boolean() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = vec![tmp.path().canonicalize().unwrap()];
        let skill = source(tmp.path().join("sample/SKILL.md"));
        assert!(skill.hidden(&roots));
        for (name, description, flag) in [
            ("other", "Example: details", "true"),
            ("sample", "Different description", "true"),
            ("sample", "Example: details", "\"true\""),
            ("sample", "Example: details", "false"),
        ] {
            fs::write(&skill.path, format!("---\nname: {name}\ndescription: '{description}'\ndisable-model-invocation: {flag}\n---\n")).unwrap();
            assert!(!skill.hidden(&roots));
        }
        let flag = "disable-model-invocation: true";
        for suffix in [
            format!("---\n{flag}"),
            format!("meta:\n  {flag}\n---"),
            format!("{flag}\n#{}\n---", " ".repeat(16384)),
        ] {
            fs::write(
                &skill.path,
                format!("---\ndescription: 'Example: details'\n{suffix}\n"),
            )
            .unwrap();
            assert!(!skill.hidden(&roots));
        }
    }
}
