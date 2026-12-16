//! History, diffs, file contents at a commit, and rollback.

use accord_core::{Error, Result};
use serde::Serialize;
use time::OffsetDateTime;

use crate::layout::ConfigFile;
use crate::{
    ACTOR_TRAILER, Actor, CREDENTIAL_TRAILER, ChangeBy, Committed, ConfigRepo, MAX_HISTORY, fsutil,
};

/// One commit of the configuration repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitInfo {
    /// Full commit id.
    pub id: String,
    /// Abbreviated commit id.
    pub short_id: String,
    /// Commit time.
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// Git author, `Name <email>`.
    pub author: String,
    /// Who made the change through Accord; `None` for hand edits, the
    /// initial commit and commits made with git directly.
    pub actor: Option<Actor>,
    /// Authenticated MCP credential when recorded.
    pub credential: Option<String>,
    /// Whether this commit records edits made outside Accord.
    pub outside_edit: bool,
    /// First line of the message.
    pub subject: String,
    /// The whole message without Accord's trailer.
    pub message: String,
    /// The files the commit added, changed or removed.
    pub files: Vec<String>,
}

/// Rejects anything but a hexadecimal commit id (4–64 digits).
fn check_commit_id(id: &str) -> Result<()> {
    if (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "commit id {id:?} must be 4 to 64 hexadecimal digits"
        )))
    }
}

fn parse_file(file: Option<&str>) -> Result<Option<ConfigFile>> {
    file.map(str::parse::<ConfigFile>).transpose()
}

const FS: char = '\u{1f}';
const RS: char = '\u{1e}';

impl ConfigRepo {
    /// Resolves a caller-supplied commit id (hex only) to a full id with
    /// `git rev-parse --verify <id>^{commit}`.
    pub(crate) fn resolve_commit(&self, id: &str) -> Result<String> {
        check_commit_id(id)?;
        let spec = format!("{id}^{{commit}}");
        match self.git().run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ]) {
            Ok(h) if !h.trim().is_empty() => Ok(h.trim().to_owned()),
            _ => Err(Error::not_found(format!("no commit {id:?}"))),
        }
    }

    /// Commits, newest first, at most `limit` (capped at
    /// [`MAX_HISTORY`]); with `file`, only commits touching that file
    /// (`plans/<name>.yaml`, `selector.yaml`, `projects.yaml`,
    /// `skills/<name>/SKILL.md`). Each lists every file it touched.
    pub fn history(&self, file: Option<&str>, limit: usize) -> Result<Vec<CommitInfo>> {
        let file = parse_file(file)?;
        let limit = limit.clamp(1, MAX_HISTORY).to_string();
        let _g = self.guard()?;
        self.sync_locked()?;
        let format = format!(
            "--format={RS}%H{FS}%h{FS}%ct{FS}%an <%ae>{FS}%(trailers:key={ACTOR_TRAILER},valueonly,separator=%x2C){FS}%(trailers:key={CREDENTIAL_TRAILER},valueonly,separator=%x2C){FS}%B{FS}"
        );
        let mut args: Vec<String> = vec![
            "log".into(),
            "-n".into(),
            limit,
            "--no-renames".into(),
            "--full-diff".into(),
            "--name-only".into(),
            format,
            "HEAD".into(),
            "--".into(),
        ];
        if let Some(f) = &file {
            args.push(f.rel_path());
        }
        let out = self.git().run(&args)?;
        let mut commits = Vec::new();
        for chunk in out.split(RS).filter(|c| !c.trim().is_empty()) {
            let parts: Vec<&str> = chunk.splitn(8, FS).collect();
            let [id, short, ts, author, actor, credential, body, names] = parts.as_slice() else {
                return Err(Error::internal(format!(
                    "configuration repository: unexpected git log output {chunk:?}"
                )));
            };
            let ts: i64 = ts.trim().parse().map_err(|_| {
                Error::internal(format!("configuration repository: bad commit time {ts:?}"))
            })?;
            let actor_value = actor.trim();
            let message: String = body
                .lines()
                .filter(|l| {
                    !l.starts_with(&format!("{ACTOR_TRAILER}:"))
                        && !l.starts_with(&format!("{CREDENTIAL_TRAILER}:"))
                })
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_owned();
            commits.push(CommitInfo {
                id: id.trim().to_owned(),
                short_id: short.trim().to_owned(),
                time: OffsetDateTime::from_unix_timestamp(ts).unwrap_or(OffsetDateTime::UNIX_EPOCH),
                author: (*author).to_owned(),
                credential: (!credential.trim().is_empty()).then(|| credential.trim().to_owned()),
                actor: Actor::parse(actor_value),
                outside_edit: actor_value == "outside",
                subject: message.lines().next().unwrap_or_default().to_owned(),
                message,
                files: names
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
        Ok(commits)
    }

    /// The unified diff of `commit` against its parent (against nothing
    /// for the first commit), optionally limited to one file.
    pub fn diff(&self, commit: &str, file: Option<&str>) -> Result<String> {
        let file = parse_file(file)?;
        let _g = self.guard()?;
        self.sync_locked()?;
        let id = self.resolve_commit(commit)?;
        let mut args: Vec<String> = [
            "show",
            "--format=",
            "--patch",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &id,
            "--",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        if let Some(f) = &file {
            args.push(f.rel_path());
        }
        Ok(self.git().run(&args)?.trim_start_matches('\n').to_owned())
    }

    pub(crate) fn content_at(&self, id: &str, rel: &str) -> Result<Option<Vec<u8>>> {
        let spec = format!("{id}:{rel}");
        let blob = match self.git().run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ]) {
            Ok(b) if !b.trim().is_empty() => b.trim().to_owned(),
            _ => return Ok(None),
        };
        let kind = self.git().run(&["cat-file", "-t", &blob])?;
        if kind.trim() != "blob" {
            return Ok(None);
        }
        Ok(Some(self.git().run_bytes(&["cat-file", "blob", &blob])?))
    }

    /// The content of `file` at `commit`; `not_found` when it did not exist
    /// there.
    pub fn show(&self, commit: &str, file: &str) -> Result<String> {
        let f: ConfigFile = file.parse()?;
        let _g = self.guard()?;
        self.sync_locked()?;
        let id = self.resolve_commit(commit)?;
        match self.content_at(&id, &f.rel_path())? {
            Some(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
            None => Err(Error::not_found(format!(
                "{} does not exist at commit {commit}",
                f.rel_path()
            ))),
        }
    }

    /// Restores `file` (or, for `None`, the whole repository) to its
    /// content at `commit`, as a new commit "Roll back <file> to <short
    /// id>". A file that did not exist at `commit` is removed. Allowed even
    /// when the result is invalid (it is history); the outcome reports the
    /// problems. History is never rewritten.
    pub fn rollback(&self, commit: &str, file: Option<&str>, by: &ChangeBy) -> Result<Committed> {
        let file = parse_file(file)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let id = self.resolve_commit(commit)?;
        let short = self.short(&id)?;
        let root = self.root().to_path_buf();
        let tx = crate::IndexTransaction::begin(self)?;
        let result = match &file {
            Some(f) => {
                let rel = f.rel_path();
                let subject = format!("Roll back {rel} to {short}");
                let result = (|| {
                    let path = root.join(&rel);
                    match self.content_at(&id, &rel)? {
                        Some(bytes) => fsutil::write_atomic(&path, &bytes)
                            .map_err(|e| fsutil::io_error(&path, &e))?,
                        None => {
                            fsutil::remove_file(&path).map_err(|e| fsutil::io_error(&path, &e))?;
                            if let Some(parent) = path.parent()
                                && parent != root
                            {
                                fsutil::remove_dir_if_empty(parent);
                            }
                        }
                    }
                    tx.commit_staged(Some(std::slice::from_ref(&rel)), &subject, by)
                })();
                if result.is_err() {
                    tx.repo.restore(std::slice::from_ref(&rel))?;
                }
                result
            }
            None => {
                let subject = format!("Roll back configuration to {short}");
                tx.repo.git().run(&["read-tree", "-u", "--reset", &id])?;
                let result = (|| {
                    fsutil::privatise_tree(&root).map_err(|e| fsutil::io_error(&root, &e))?;
                    tx.commit_staged(None, &subject, by)
                })();
                if result.is_err() {
                    tx.repo.git().run(&["read-tree", "-u", "--reset", "HEAD"])?;
                    fsutil::privatise_tree(&root).map_err(|e| fsutil::io_error(&root, &e))?;
                }
                result
            }
        };
        let (new_id, changed, files, subject_full) = result?;
        let state = self.read_state()?;
        let problems = state.evaluate(&self.config()).affected(&files, &state);
        Ok(Committed {
            short_id: self.short(&new_id)?,
            commit: new_id,
            changed,
            subject: subject_full,
            files,
            problems,
            outside_edits: outside,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_ids() {
        for ok in ["abcd", "0123456789abcdef", &"a".repeat(40), &"F".repeat(64)] {
            assert!(check_commit_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "abc",
            "--help",
            "HEAD",
            "abcd~1",
            "abcd^",
            "abcd:x",
            &"a".repeat(65),
        ] {
            assert!(check_commit_id(bad).is_err(), "{bad}");
        }
    }
}
