//! Read-only user skill discovery. Only a selected plan's Markdown enters Git.
use crate::{ConfigFile, ConfigRepo, IndexTransaction, MAX_SKILL_BYTES, fsutil};
use accord_core::{Error, Result};
use accord_plan::files;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub(crate) struct Installed {
    pub source: &'static str,
    pub path: PathBuf,
    pub bytes: u64,
}

impl Installed {
    pub fn text(&self) -> Result<String> {
        let mut text = String::new();
        let file = fs::File::open(&self.path).map_err(|e| fsutil::io_error(&self.path, &e))?;
        file.take(MAX_SKILL_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|_| Error::invalid("Cannot read installed skill as UTF-8"))?;
        if !crate::state::skill_problems(&text).is_empty() {
            return Err(Error::invalid("Installed skill is empty or too large"));
        }
        Ok(text)
    }
}

pub(crate) type Catalog = BTreeMap<String, Installed>;

fn scan(dir: &Path, source: &'static str, depth: usize, out: &mut Catalog) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') && !(source == "Codex" && name == ".system") {
            continue;
        }
        let path = entry.path().join(files::SKILL_FILE);
        if let Ok(meta) = path.symlink_metadata() {
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SKILL_BYTES as u64 {
                continue;
            }
            let mut key = format!("{source}-{name}").to_ascii_lowercase();
            if !files::is_valid_name(&key) {
                let hash = accord_core::ids::sha256_hex(&key);
                key = key
                    .chars()
                    .take(50)
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                key.push_str(&format!("-{}", &hash[..10]));
            }
            out.entry(key).or_insert(Installed {
                source,
                path,
                bytes: meta.len(),
            });
        } else if depth > 1 {
            scan(&entry.path(), source, depth - 1, out);
        }
    }
}

pub(crate) fn discover(roots: &[(&'static str, PathBuf)]) -> Catalog {
    let mut out = Catalog::new();
    for (source, root) in roots {
        if root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            scan(root, source, 3, &mut out);
        }
    }
    out
}

pub(crate) fn roots(data: &Path) -> Vec<(&'static str, PathBuf)> {
    if data != accord_core::config::data_dir() {
        return Vec::new();
    }
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    let root = |var: &str, default: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(default))
            .join("skills")
    };
    vec![
        ("Claude", root("CLAUDE_CONFIG_DIR", ".claude")),
        ("Codex", home.join(".agents/skills")),
        ("Codex", root("CODEX_HOME", ".codex")),
        ("Hermes", root("HERMES_HOME", ".hermes")),
    ]
}

/// A discovered skill, without reading its instructions.
pub struct InstalledSkill {
    /// The app managing the skill.
    pub source: &'static str,
    /// Qualified plan reference.
    pub name: String,
    /// Size of the Markdown file.
    pub bytes: u64,
    /// Plans referencing the skill.
    pub used_by: Vec<String>,
}

impl ConfigRepo {
    /// Build a private, reachable snapshot without changing the worktree, index
    /// or HEAD. Native skills already present at the plan revision win.
    pub fn pin_skills(&self, commit: &str, names: &BTreeSet<&str>) -> Result<String> {
        if names.is_empty() || self.inner.roots.is_empty() {
            return Ok(commit.to_owned());
        }
        let _guard = self.guard()?;
        let id = self.resolve_commit(commit)?;
        let installed = discover(&self.inner.roots);
        let mut extra = Vec::new();
        for name in names {
            files::check_name("skill", name)?;
            let rel = ConfigFile::Skill((*name).into()).rel_path();
            if self.content_at(&id, &rel)?.is_some() {
                continue;
            }
            let skill = installed
                .get(*name)
                .ok_or_else(|| Error::invalid(format!("Skill {name} unavailable")))?;
            extra.push((rel, skill.text()?));
        }
        if extra.is_empty() {
            return Ok(id);
        }
        let tx = IndexTransaction::begin(self)?;
        let git = tx.repo.git();
        git.run(&["read-tree", &id])?;
        for (path, text) in extra {
            let dir = tx.dir.path();
            let mut tmp =
                tempfile::NamedTempFile::new_in(dir).map_err(|e| fsutil::io_error(dir, &e))?;
            tmp.write_all(text.as_bytes())
                .map_err(|e| fsutil::io_error(dir, &e))?;
            let blob = git.run(&[
                "hash-object",
                "-w",
                "--",
                tmp.path()
                    .to_str()
                    .ok_or_else(|| Error::invalid("Invalid skill snapshot path"))?,
            ])?;
            git.run(&[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                blob.trim(),
                &path,
            ])?;
        }
        let tree = git.run(&["write-tree"])?;
        let pinned = git
            .run(&[
                "commit-tree",
                tree.trim(),
                "-p",
                &id,
                "-m",
                "Pin installed skills for Accord",
            ])?
            .trim()
            .to_owned();
        git.run(&[
            "update-ref",
            &format!("refs/accord/skills/{pinned}"),
            &pinned,
        ])?;
        Ok(pinned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Actor, ChangeBy};
    use std::sync::Arc;

    #[test]
    fn snapshot_is_private_stable_and_limited_to_selected_skills() {
        let dir = tempfile::tempdir().unwrap();
        let mut repo = ConfigRepo::open(
            dir.path(),
            &accord_core::Config::default(),
            Arc::new(accord_core::TestClock::default()),
        )
        .unwrap();
        let mut roots = Vec::new();
        for (app, sub) in [
            ("Claude", "synced/team/docs"),
            ("Codex", ".system/docs"),
            ("Hermes", "office/docs"),
        ] {
            let root = dir.path().join(app);
            let folder = root.join(sub);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("SKILL.md"), app).unwrap();
            roots.push((app, root));
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            dir.path().join("Hermes/office/docs"),
            dir.path().join("Claude/link"),
        )
        .unwrap();
        Arc::get_mut(&mut repo.inner).unwrap().roots = roots;
        let head = repo.head().unwrap();
        assert_eq!(repo.installed_skills().unwrap().len(), 3);
        assert_eq!(repo.head().unwrap(), head);
        assert!(
            repo.save_skill("claude-docs", "edit", &ChangeBy::new(Actor::User))
                .is_err()
        );
        let plan = "version: 1\nname: example\nacceptance: none\nagents:\n  writer: {profile: claude, skills: [claude-docs]}\nphases:\n  - {id: implement, kind: implement, agent: writer}\n";
        repo.save_plan("example", plan, &ChangeBy::new(Actor::User))
            .unwrap();
        let head = repo.head().unwrap();
        let selected = BTreeSet::from(["claude-docs"]);
        let pin = repo.pin_skills(&head, &selected).unwrap();
        assert_ne!(pin, head);
        assert!(repo.show(&pin, "skills/hermes-docs/SKILL.md").is_err());
        assert!(repo.show(&pin, "skills/codex-docs/SKILL.md").is_err());
        fs::write(dir.path().join("Claude/synced/team/docs/SKILL.md"), "new").unwrap();
        assert_eq!(
            repo.show(&pin, "skills/claude-docs/SKILL.md").unwrap(),
            "Claude"
        );
        let later = repo.pin_skills(&head, &selected).unwrap();
        assert_eq!(
            repo.show(&later, "skills/claude-docs/SKILL.md").unwrap(),
            "new"
        );
        assert_eq!(repo.head().unwrap(), head);
        assert!(!repo.root().join("skills/claude-docs").exists());
        assert!(
            repo.git()
                .run(&["status", "--porcelain"])
                .unwrap()
                .is_empty()
        );
    }
}
