//! Local, read-only plumbing unless the caller selects a quarantine or new checkout.
use super::*;
use std::process::{Command, Stdio};

pub(super) fn run(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_os_str().as_bytes().starts_with(b"GIT_") {
            cmd.env_remove(key);
        }
    }
    // Plumbing never runs user filters, textconv, replacement refs, lazy fetch,
    // maintenance, hooks or a pager. The source index must not be refreshed.
    cmd.envs(crate::GIT_ENV.iter().copied())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(crate::BASE_ARGS)
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.protectHFS=true",
            "-c",
            "core.protectNTFS=true",
        ])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::git_output(cmd, args.iter().map(|s| s.to_string()).collect(), input)
}

pub(super) fn string(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(utf8(&run(dir, args, None)?)?
        .trim_end_matches('\n')
        .to_owned())
}

pub(super) fn strpath(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| invalid("non-UTF-8 paths are unsupported"))
}

pub(super) fn utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| invalid("non-UTF-8 paths or metadata are unsupported"))
}

pub(super) fn oid(s: &str) -> Result<()> {
    if !matches!(s.len(), 40 | 64) || !s.bytes().all(|b| matches!(b,b'0'..=b'9' | b'a'..=b'f')) {
        return Err(invalid("expected a full lowercase Git object ID"));
    }
    Ok(())
}

pub(super) fn path(s: &str) -> Result<&str> {
    // The same relative name must be safe on both supported filesystems.
    if s.contains(['\0','\\','\r','\n']) || s.split('/').any(|part| {
        part.is_empty() || part == "." || part == ".." || part.ends_with([' ', '.'])
            || part.eq_ignore_ascii_case(".git") || part.to_ascii_lowercase().starts_with("git~")
            || part.chars().any(|c| c.is_control() || matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'))
    }) {
        return Err(invalid(format!("unsafe or unsupported checkout path {s:?}")));
    }
    Ok(s)
}

fn mode(s: &str) -> Result<u32> {
    match s {
        "100644" => Ok(0o100644),
        "100755" => Ok(0o100755),
        _ => Err(invalid(format!(
            "unsupported Git file mode {s} (links and submodules need separate recovery)"
        ))),
    }
}

pub(super) fn tree(dir: &Path, tip: &str) -> Result<Index> {
    let mut map = Index::new();
    for line in utf8(&run(dir, &["ls-tree", "-r", "-z", tip], None)?)?.split_terminator('\0') {
        let (info, name) = line
            .split_once('\t')
            .ok_or_else(|| invalid("invalid Git tree record"))?;
        let fields: Vec<_> = info.split(' ').collect();
        let [m, "blob", id] = fields.as_slice() else {
            return Err(invalid(
                "unsupported Git tree entry (submodules need separate recovery)",
            ));
        };
        oid(id)?;
        map.insert(
            path(name)?.into(),
            vec![Stage {
                mode: mode(m)?,
                id: id.to_string(),
                stage: 0,
            }],
        );
    }
    Ok(map)
}

pub(super) fn index(dir: &Path) -> Result<Index> {
    let data = run(dir, &["ls-files", "--stage", "--debug", "-z"], None)?;
    let mut remaining = utf8(&data)?;
    let mut map = Index::new();
    while !remaining.is_empty() {
        let (line, details) = remaining
            .split_once('\0')
            .ok_or_else(|| invalid("invalid Git index"))?;
        let (_, tail) = details
            .split_once("\tflags: ")
            .ok_or_else(|| invalid("unsupported Git index flags"))?;
        let (flags, next) = tail
            .split_once('\n')
            .ok_or_else(|| invalid("invalid Git index flags"))?;
        remaining = next;
        let f = u32::from_str_radix(flags, 16).map_err(|_| invalid("invalid Git index flags"))?;
        if f & !0x3000 != 0 {
            return Err(invalid(
                "unsupported extended index flags (including sparse or intent-to-add entries)",
            ));
        }
        let (info, name) = line
            .split_once('\t')
            .ok_or_else(|| invalid("invalid Git index record"))?;
        let parts: Vec<_> = info.split(' ').collect();
        let [m, id, n] = parts.as_slice() else {
            return Err(invalid("invalid Git index metadata"));
        };
        oid(id)?;
        let stage: u8 = n.parse().map_err(|_| invalid("invalid index stage"))?;
        map.entry(path(name)?.to_owned()).or_default().push(Stage {
            mode: mode(m)?,
            id: id.to_string(),
            stage,
        });
    }
    Ok(map)
}

pub(super) fn object(dir: &Path, kind: &str, id: &str) -> Result<Vec<u8>> {
    oid(id)?;
    let size = string(dir, &["cat-file", "-s", id])?
        .parse::<u64>()
        .map_err(|_| invalid("invalid object size"))?;
    if size > MAX_FILE {
        return Err(invalid(format!(
            "object {id} exceeds the active-work file limit"
        )));
    }
    run(dir, &["cat-file", kind, id], None)
}

pub(super) fn check_history(dir: &Path, spec: &Spec) -> Result<BTreeSet<String>> {
    let mut args = vec!["rev-list", "--parents"];
    for id in spec
        .bases
        .iter()
        .chain(&spec.dependencies)
        .chain(&spec.merge_tips)
        .chain([&spec.tip])
    {
        oid(id)?;
        if string(dir, &["cat-file", "-t", id])? != "commit" {
            return Err(invalid(format!("missing base or commit {id}")));
        }
    }
    run(
        dir,
        &["merge-base", "--is-ancestor", &spec.bases[0], &spec.tip],
        None,
    )
    .map_err(|_| invalid("the checkout tip does not descend from its starting commit"))?;
    let mut walk: Vec<&str> = std::iter::once(spec.tip.as_str())
        .chain(
            spec.dependencies
                .iter()
                .chain(&spec.merge_tips)
                .map(String::as_str),
        )
        .collect();
    walk.push("--not");
    walk.extend(spec.bases.iter().map(String::as_str));
    args.extend(&walk);
    // Each captured lineage must descend from a pinned external base. Every
    // extra parent of an owned merge must itself have been authorized.
    let allowed: BTreeSet<_> = spec
        .bases
        .iter()
        .chain(&spec.dependencies)
        .chain(&spec.merge_tips)
        .map(String::as_str)
        .collect();
    let mut commits = BTreeSet::new();
    let listing = string(dir, &args)?;
    for line in listing.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[2..].iter().any(|p| !allowed.contains(p)) {
            return Err(invalid(
                "owned history has an unpinned root or merge parent",
            ));
        }
        commits.insert(fields[0]);
    }
    for line in listing.lines() {
        let parent = line
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| invalid("missing commit parent"))?;
        if !commits.contains(parent) && !spec.bases.iter().any(|b| b == parent) {
            return Err(invalid(
                "owned history does not start at a pinned external base",
            ));
        }
    }
    for tip in std::iter::once(&spec.tip)
        .chain(&spec.dependencies)
        .chain(&spec.merge_tips)
    {
        if !commits.contains(tip.as_str()) && !spec.bases.contains(tip) {
            return Err(invalid("pinned tip precedes the supplied base"));
        }
    }
    let mut args = vec!["rev-list", "--objects", "--no-object-names"];
    args.extend(walk);
    Ok(string(dir, &args)?.lines().map(str::to_owned).collect())
}
