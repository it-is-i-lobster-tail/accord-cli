//! Checkpoint inventory and the allowlist of portable Accord configuration.
use super::*;
use std::io::{self, Read};
use std::process::Command;

pub(super) fn small(path: &Path, limit: u64) -> Result<Vec<u8>> {
    storage::check(path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(format!("expected a bounded regular file at {}", path.display()).into());
    }
    let mut data = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err("file changed during checkpoint".into());
    }
    Ok(data)
}

pub(super) fn hashes(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut dirs = vec![root.to_owned()];
    let mut result = BTreeMap::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root)?;
            if relative == Path::new(SEAL) || relative == Path::new(MANIFEST) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                let mut hash = Sha256::new();
                let mut file = File::open(&path)?;
                io::copy(&mut file, &mut hash)?;
                result.insert(relative.to_owned(), hex::encode(hash.finalize()));
            } else {
                return Err(
                    format!("unexpected link or special file at {}", relative.display()).into(),
                );
            }
        }
    }
    Ok(result)
}

pub(super) fn git(root: &Path, args: &[&str]) -> Result<String> {
    run_git(root, args, std::process::Stdio::piped())
}

fn run_git(root: &Path, args: &[&str], stdout: std::process::Stdio) -> Result<String> {
    let result = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or("missing PATH")?)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .stdout(stdout)
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "git {} failed in {} ({})",
            args[0],
            root.display(),
            result.status
        )
        .into());
    }
    Ok(String::from_utf8(result.stdout)?
        .trim_end_matches('\n')
        .to_owned())
}

pub(super) fn save_config(home: &Path, dest: &Path) -> Result<String> {
    let repo = home.join("config");
    let git_dir = repo.join(".git");
    if !repo.symlink_metadata()?.is_dir()
        || !git_dir.symlink_metadata()?.is_dir()
        || git_dir.join("commondir").try_exists()?
        || git_dir.join("objects/info/alternates").try_exists()?
        || Path::new(&git(&repo, &["rev-parse", "--show-toplevel"])?) != repo
    {
        return Err("expected Accord's own configuration repository".into());
    }
    let mut settings = config::load(home)?;
    for profile in settings.profiles.values_mut() {
        profile.args.clear();
    }
    for provider in settings.providers.values_mut() {
        provider.args.clear();
        provider.env.clear();
    }
    for env in settings.verification_envs.values_mut() {
        env.setup.clear();
        env.env.clear();
    }
    config::save(dest, &settings)?;
    if !git(&repo, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err("commit or reconcile unsaved Accord configuration first".into());
    }
    let head = git(&repo, &["rev-parse", "--verify", "HEAD"])?;
    let paths = git(
        &repo,
        &[
            "log",
            "--format=",
            "--no-renames",
            "--name-only",
            "-z",
            "HEAD",
        ],
    )?;
    for path in paths.split('\0').filter(|s| !s.is_empty()) {
        if path != ".gitignore" && accord_config::ConfigFile::from_rel(path).is_none() {
            return Err(
                format!("configuration history contains an unmanaged path: {path:?}").into(),
            );
        }
    }
    let bundle = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dest.join("config.bundle"))?;
    run_git(&repo, &["bundle", "create", "-", "HEAD"], bundle.into())?;
    if git(&repo, &["rev-parse", "--verify", "HEAD"])? != head {
        return Err("configuration changed while creating checkpoint".into());
    }
    Ok(head)
}

pub(super) fn restore_config(src: &Path, home: &Path, commit: &str) -> Result<()> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid configuration commit".into());
    }
    let cfg = config::load(src)?;
    cfg.validate()?;
    config::save(home, &cfg)?;
    let repo = home.join("config");
    fs::DirBuilder::new().mode(0o700).create(&repo)?;
    let bundle = src.join("config.bundle");
    let bundle = bundle.to_str().ok_or("invalid bundle path")?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["bundle", "verify", bundle])?;
    git(&repo, &["bundle", "unbundle", bundle])?;
    git(&repo, &["checkout", "-q", "-b", "main", commit])?;
    Ok(())
}

pub(super) fn restore_state(
    src: &Path,
    home: &Path,
    index: &BTreeMap<PathBuf, String>,
) -> Result<()> {
    if !index.contains_key(&Path::new("state").join(config::DB_FILE)) {
        return Err("checkpoint database missing".into());
    }
    for (path, digest) in index {
        let Ok(entry) = path.strip_prefix("state") else {
            continue;
        };
        if entry != Path::new(config::DB_FILE) && !entry.starts_with(accord_store::ARTIFACTS_DIR) {
            continue;
        }
        let dest = home.join(entry);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dest.parent().ok_or("invalid restore path")?)?;
        let mut input = File::open(src.join(path))?;
        let mut out = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&dest)?;
        io::copy(&mut input, &mut out)?;
        out.sync_all()?;
        let mut hash = Sha256::new();
        io::copy(&mut File::open(&dest)?, &mut hash)?;
        if hex::encode(hash.finalize()) != *digest {
            return Err("checkpoint changed during recovery".into());
        }
    }
    Ok(())
}
